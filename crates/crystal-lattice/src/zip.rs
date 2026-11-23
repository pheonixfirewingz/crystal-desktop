//! Streaming ZIP32 writer with background progress and cancellation.
//! Payloads are stored and checksummed in one pass.
use crystal_sys::{
    fd::{AsFd, BorrowedFd},
    fs::{self, File, OpenOptions},
    pipe,
};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const UTF8_DESCRIPTOR: u16 = (1 << 11) | (1 << 3);
const MAX_CENTRAL_BYTES: usize = 2 * 1024 * 1024;
const PROGRESS_STEP_BYTES: u64 = 128 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Scanning,
    Writing,
    Done { size: u64, skipped: usize },
    Cancelled,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub phase: Phase,
    pub total_files: usize,
    pub done_files: usize,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub current: String,
    pub skipped: usize,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Scanning,
            total_files: 0,
            done_files: 0,
            total_bytes: 0,
            done_bytes: 0,
            current: String::new(),
            skipped: 0,
        }
    }
}

impl Snapshot {
    pub fn fraction(&self) -> f32 {
        match self.phase {
            Phase::Scanning => 0.0,
            Phase::Done { .. } => 1.0,
            Phase::Writing => {
                if self.total_bytes > 0 {
                    (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
                } else if self.total_files > 0 {
                    (self.done_files as f64 / self.total_files as f64).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                }
            }
            Phase::Cancelled | Phase::Error(_) => 0.0,
        }
    }
}

struct Shared {
    snapshot: Mutex<Snapshot>,
    cancelled: AtomicBool,
}

/// A running background ZIP compression job woken via a non-blocking pipe.
pub struct Job {
    destination: PathBuf,
    read_pipe: File,
    shared: Arc<Shared>,
}

impl Job {
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.read_pipe.as_fd()
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn drain(&mut self) {
        let mut buf = [0u8; 64];
        loop {
            match self.read_pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared
            .snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Computes a unique default `.zip` filename in `source`'s parent directory.
pub fn default_archive_name(source: &Path) -> io::Result<String> {
    let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let base = super::view::basename(source);
    let is_dir = fs::metadata(source).is_ok_and(|meta| meta.is_dir());
    let candidate = if is_dir {
        format!("{base}.zip")
    } else {
        match Path::new(&base).file_stem().and_then(|s| s.to_str()) {
            Some(stem) if !stem.is_empty() && stem != base => format!("{stem}.zip"),
            _ => format!("{base}.zip"),
        }
    };
    let unique = super::files::unique_destination(parent, candidate.as_ref());
    Ok(super::view::basename(&unique))
}

#[cfg(test)]
pub fn compress(source: &Path) -> io::Result<()> {
    let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let destination = parent.join(default_archive_name(source)?);
    let shared = Shared {
        snapshot: Mutex::new(Snapshot::default()),
        cancelled: AtomicBool::new(false),
    };
    compress_into(source, &destination, &shared, None).map(|_| ())
}

/// Starts compressing `source` into `destination` on a background thread.
pub fn start(source: PathBuf, destination: PathBuf) -> io::Result<Job> {
    let (read_pipe, write_pipe) = pipe::nonblocking_read_pipe()?;
    let shared = Arc::new(Shared {
        snapshot: Mutex::new(Snapshot::default()),
        cancelled: AtomicBool::new(false),
    });
    let worker_shared = Arc::clone(&shared);
    let worker_dest = destination.clone();
    std::thread::Builder::new()
        .name("lattice-zip".into())
        .spawn(move || {
            let mut wake = write_pipe;
            match compress_into(&source, &worker_dest, &worker_shared, Some(&mut wake)) {
                Ok((size, skipped)) => {
                    if let Ok(mut snap) = worker_shared.snapshot.lock() {
                        snap.phase = Phase::Done { size, skipped };
                        snap.done_bytes = snap.total_bytes;
                        snap.done_files = snap.total_files;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    if let Ok(mut snap) = worker_shared.snapshot.lock() {
                        snap.phase = Phase::Cancelled;
                    }
                }
                Err(error) => {
                    if let Ok(mut snap) = worker_shared.snapshot.lock() {
                        snap.phase = Phase::Error(error.to_string());
                    }
                }
            }
            let _ = wake.write(&[1]);
        })?;
    Ok(Job {
        destination,
        read_pipe,
        shared,
    })
}

fn wake_ui(pipe: &mut Option<&mut File>) {
    if let Some(file) = pipe.as_deref_mut() {
        let _ = file.write(&[1]);
    }
}

fn check_cancelled(shared: &Shared) -> io::Result<()> {
    if shared.cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"))
    } else {
        Ok(())
    }
}

fn scan(
    path: &Path,
    destination: &Path,
    depth: usize,
    shared: &Shared,
    total_files: &mut usize,
    total_bytes: &mut u64,
    skipped: &mut usize,
) -> io::Result<()> {
    check_cancelled(shared)?;
    if depth > 64 {
        return Err(too_large());
    }
    if path == destination {
        return Ok(());
    }
    let meta = if depth == 0 {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if meta.is_dir() {
        for child in fs::read_dir(path)? {
            let child = child?;
            scan(
                &child.path(),
                destination,
                depth + 1,
                shared,
                total_files,
                total_bytes,
                skipped,
            )?;
        }
    } else if meta.is_file() {
        *total_files += 1;
        *total_bytes = total_bytes.saturating_add(meta.len());
    } else if depth == 0 {
        return Err(io::Error::other("ZIP supports files and directories"));
    } else {
        *skipped += 1;
    }
    Ok(())
}

fn compress_into(
    source: &Path,
    destination: &Path,
    shared: &Shared,
    mut wake: Option<&mut File>,
) -> io::Result<(u64, usize)> {
    let mut total_files = 0usize;
    let mut total_bytes = 0u64;
    let mut skipped = 0usize;
    scan(
        source,
        destination,
        0,
        shared,
        &mut total_files,
        &mut total_bytes,
        &mut skipped,
    )?;
    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.phase = Phase::Writing;
        snap.total_files = total_files;
        snap.total_bytes = total_bytes;
        snap.skipped = skipped;
    }
    wake_ui(&mut wake);

    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    let result = (|| {
        let mut archive = Archive {
            file,
            offset: 0,
            central: Vec::new(),
            count: 0,
            destination,
            shared,
            wake,
            done_files: 0,
            done_bytes: 0,
            reported_bytes: 0,
            skipped: 0,
        };
        archive.add(source, super::view::basename(source), 0)?;
        let skipped = archive.skipped;
        archive.finish()?;
        Ok(skipped)
    })();
    match result {
        Ok(skipped) => {
            let size = fs::metadata(destination).map(|m| m.len()).unwrap_or(0);
            Ok((size, skipped))
        }
        Err(error) => {
            let _ = fs::remove_file(destination);
            Err(error)
        }
    }
}

struct Archive<'a> {
    file: File,
    offset: u32,
    central: Vec<u8>,
    count: u16,
    destination: &'a Path,
    shared: &'a Shared,
    wake: Option<&'a mut File>,
    done_files: usize,
    done_bytes: u64,
    reported_bytes: u64,
    skipped: usize,
}

impl Archive<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.offset = self
            .offset
            .checked_add(u32::try_from(data.len()).map_err(|_| too_large())?)
            .ok_or_else(too_large)?;
        self.file.write_all(data)
    }

    fn publish_progress(&mut self, current: Option<&str>) {
        if let Ok(mut snap) = self.shared.snapshot.lock() {
            snap.done_files = self.done_files;
            snap.done_bytes = self.done_bytes;
            snap.skipped = self.skipped;
            if let Some(name) = current {
                snap.current.clear();
                snap.current.push_str(name);
            }
        }
        wake_ui(&mut self.wake);
    }

    fn add(&mut self, path: &Path, mut name: String, depth: usize) -> io::Result<()> {
        check_cancelled(self.shared)?;
        if depth > 64 {
            return Err(too_large());
        }
        if path == self.destination {
            return Ok(());
        }
        let meta = if depth == 0 {
            fs::metadata(path)?
        } else {
            fs::symlink_metadata(path)?
        };
        let dir = meta.is_dir();
        if !dir && !meta.is_file() {
            if depth == 0 {
                return Err(io::Error::other("ZIP supports files and directories"));
            }
            self.skipped += 1;
            return Ok(());
        }
        if dir {
            name.push('/');
        }
        // ZIP readers treat backslash as a path separator on some platforms.
        if name.contains('\\') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Backslash in ZIP entry name",
            ));
        }
        let name_len = u16::try_from(name.len()).map_err(|_| too_large())?;
        self.count = self.count.checked_add(1).ok_or_else(too_large)?;
        if self.central.len() + 46 + name.len() > MAX_CENTRAL_BYTES {
            return Err(too_large());
        }

        if !dir {
            self.publish_progress(Some(&name));
        }

        let offset = self.offset;
        let flags = if dir { 1 << 11 } else { UTF8_DESCRIPTOR };
        // Version, flags, method (stored), time and DOS date (1980-01-01).
        let common = [20u16, flags, 0, 0, 33];
        self.write(&0x0403_4b50u32.to_le_bytes())?;
        for value in common {
            self.write(&value.to_le_bytes())?;
        }
        self.write(&[0; 12])?;
        self.write(&name_len.to_le_bytes())?;
        self.write(&[0; 2])?;
        self.write(name.as_bytes())?;

        let (crc, size) = if dir {
            (0, 0)
        } else {
            let mut file = File::open(path)?;
            let data_start = self.offset;
            let mut crc = !0u32;
            let mut buffer = [0; 32 * 1024];
            loop {
                check_cancelled(self.shared)?;
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                for &byte in &buffer[..n] {
                    crc = (crc >> 8) ^ CRC_TABLE[((crc as u8) ^ byte) as usize];
                }
                self.write(&buffer[..n])?;
                self.done_bytes = self.done_bytes.saturating_add(n as u64);
                if self.done_bytes.saturating_sub(self.reported_bytes) >= PROGRESS_STEP_BYTES {
                    self.reported_bytes = self.done_bytes;
                    self.publish_progress(None);
                }
            }
            let size = self.offset - data_start;
            let crc = !crc;
            for value in [0x0807_4b50, crc, size, size] {
                self.write(&value.to_le_bytes())?;
            }
            self.done_files += 1;
            self.reported_bytes = self.done_bytes;
            self.publish_progress(None);
            (crc, size)
        };

        let central = &mut self.central;
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes());
        for value in common {
            central.extend(value.to_le_bytes());
        }
        for value in [crc, size, size] {
            central.extend(value.to_le_bytes());
        }
        central.extend(name_len.to_le_bytes());
        central.extend([0; 8]);
        central.extend(if dir { 16u32 } else { 0 }.to_le_bytes());
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
        if dir {
            for child in fs::read_dir(path)? {
                let child = child?;
                let filename = child.file_name();
                let filename = filename.to_string_lossy();
                self.add(&child.path(), format!("{name}{filename}"), depth + 1)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        check_cancelled(self.shared)?;
        let offset = self.offset;
        let central = std::mem::take(&mut self.central);
        self.write(&central)?;
        self.write(&0x0605_4b50u32.to_le_bytes())?;
        self.write(&[0; 4])?;
        self.write(&self.count.to_le_bytes())?;
        self.write(&self.count.to_le_bytes())?;
        self.write(&(central.len() as u32).to_le_bytes())?;
        self.write(&offset.to_le_bytes())?;
        self.write(&[0; 2])?;
        self.file.flush()
    }
}

fn too_large() -> io::Error {
    io::Error::other("ZIP32 archive exceeds size or entry limits")
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_payload_and_matching_crc_in_zip_directory() {
        let directory =
            std::env::temp_dir().join(format!("crystal-lattice-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("notes.txt");
        fs::write(&source, b"123456789").unwrap();
        compress(&source).unwrap();
        let zip = fs::read(directory.join("notes.zip")).unwrap();
        assert_eq!(&zip[..4], b"PK\x03\x04");
        assert_eq!(&zip[30..39], b"notes.txt");
        assert_eq!(&zip[39..48], b"123456789");
        assert_eq!(&zip[52..56], &0xcbf4_3926u32.to_le_bytes());
        assert_eq!(&zip[64..68], b"PK\x01\x02");
        assert_eq!(&zip[80..84], &0xcbf4_3926u32.to_le_bytes());
        assert_eq!(&zip[zip.len() - 22..zip.len() - 18], b"PK\x05\x06");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn preserves_dots_in_directory_names_and_skips_special_entries() {
        let directory = PathBuf::from(format!("/tmp/clz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let folder = directory.join("release.v1.2");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("readme.txt"), b"hello").unwrap();
        let _sock = crystal_sys::net::UnixListener::bind(folder.join("s")).unwrap();

        let name = default_archive_name(&folder).unwrap();
        assert_eq!(name, "release.v1.2.zip");
        let dest = directory.join(&name);
        let mut job = start(folder.clone(), dest.clone()).unwrap();
        loop {
            let snap = job.snapshot();
            match snap.phase {
                Phase::Done { size, skipped } => {
                    assert!(size > 0);
                    assert_eq!(skipped, 1);
                    break;
                }
                Phase::Error(e) => panic!("unexpected compression error: {e}"),
                Phase::Cancelled => panic!("unexpected cancellation"),
                Phase::Scanning | Phase::Writing => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    job.drain();
                }
            }
        }
        assert!(dest.is_file());
        fs::remove_dir_all(directory).unwrap();
    }
}
