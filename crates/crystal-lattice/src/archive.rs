//! Compressing and extracting archives on a background thread, with
//! progress and cancellation.
//!
//! ZIP (DEFLATE-compressed entries) and `.tar.gz` are written and read
//! here, with [`crate::flate`]; plain `.tar` is read too. Everything else
//! (`.tar.zst`, `.tar.xz`, `.tar.bz2`, `.7z`, `.rar`, ZIP64, and encrypted
//! ZIPs) goes through libarchive's `bsdtar`, or `7z`, when installed.
//! Extraction refuses absolute paths and `..`, skips links and devices, and
//! stops when the output would outgrow the free disk space.

use crate::files::which;
use crate::flate::{self, Crc, Deflater, GzipWriter};
use crystal_sys::{
    fd::{AsFd, BorrowedFd},
    fs::{self, File, OpenOptions},
    pipe,
    poll::Waker,
};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const UTF8_DESCRIPTOR: u16 = (1 << 11) | (1 << 3);
const MAX_CENTRAL_BYTES: usize = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const PROGRESS_STEP_BYTES: u64 = 128 * 1024;
const MAX_DEPTH: usize = 64;

/// What an archive is written as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    TarGz,
    TarZst,
    TarXz,
    SevenZip,
}

impl Format {
    pub const ALL: [Self; 5] = [
        Self::Zip,
        Self::TarGz,
        Self::TarZst,
        Self::TarXz,
        Self::SevenZip,
    ];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::TarGz => ".tar.gz",
            Self::TarZst => ".tar.zst",
            Self::TarXz => ".tar.xz",
            Self::SevenZip => ".7z",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::TarGz => "tar.gz",
            Self::TarZst => "tar.zst",
            Self::TarXz => "tar.xz",
            Self::SevenZip => "7z",
        }
    }

    /// Whether Crystal writes it itself.
    fn native(self) -> bool {
        matches!(self, Self::Zip | Self::TarGz)
    }

    /// The formats this system can write.
    pub fn available() -> Vec<Self> {
        let bsdtar = which("bsdtar").is_some();
        Self::ALL
            .into_iter()
            .filter(|format| format.native() || bsdtar)
            .collect()
    }
}

/// What kind of archive a file name says it is, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Zip,
    Tar,
    TarGz,
    /// Read only through `bsdtar` or `7z`.
    External,
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let ends = |suffixes: &[&str]| suffixes.iter().any(|s| name.ends_with(s));
    if ends(&[".zip", ".jar", ".cbz", ".epub"]) {
        Some(Kind::Zip)
    } else if ends(&[".tar.gz", ".tgz"]) {
        Some(Kind::TarGz)
    } else if ends(&[".tar"]) {
        Some(Kind::Tar)
    } else if ends(&[
        ".tar.zst",
        ".tzst",
        ".tar.xz",
        ".txz",
        ".tar.bz2",
        ".tbz2",
        ".tar.lz",
        ".tar.lzma",
        ".7z",
        ".rar",
        ".cbr",
        ".cb7",
        ".iso",
        ".cpio",
        ".zst",
        ".xz",
        ".bz2",
        ".gz",
    ]) {
        Some(Kind::External)
    } else {
        None
    }
}

/// The name of an archive without its archive suffix: `photos.tar.gz` →
/// `photos`.
pub fn stem(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for suffix in [
        ".tar.gz",
        ".tar.zst",
        ".tar.xz",
        ".tar.bz2",
        ".tar.lzma",
        ".tar.lz",
        ".tgz",
        ".tzst",
        ".txz",
        ".tbz2",
        ".tar",
        ".zip",
        ".7z",
        ".rar",
        ".jar",
        ".cbz",
        ".cbr",
        ".cb7",
        ".iso",
        ".cpio",
        ".zst",
        ".xz",
        ".bz2",
        ".gz",
        ".epub",
    ] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return &name[..name.len() - suffix.len()];
        }
    }
    name
}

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
    /// Wakes a worker that waits on an external program.
    cancel_waker: Option<Waker>,
}

/// A running background archive job, woken via a non-blocking pipe.
pub struct Job {
    destination: PathBuf,
    extracting: bool,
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

    /// Whether this job extracts (otherwise it compresses).
    pub fn extracting(&self) -> bool {
        self.extracting
    }

    /// Takes the worker's wakeups and returns its progress. A worker that
    /// stopped without finishing (it panicked) reports an error, so the
    /// dialog does not wait for it forever.
    pub fn progress(&mut self) -> Snapshot {
        let mut buf = [0u8; 64];
        let mut worker_gone = false;
        loop {
            match self.read_pipe.read(&mut buf) {
                Ok(0) => {
                    worker_gone = true;
                    break;
                }
                Ok(_) => {}
                // Empty (`WouldBlock`): the worker is still running.
                Err(_) => break,
            }
        }
        let snapshot = self.snapshot();
        if worker_gone && matches!(snapshot.phase, Phase::Scanning | Phase::Writing) {
            return Snapshot {
                phase: Phase::Error("The archive job stopped unexpectedly".into()),
                ..snapshot
            };
        }
        snapshot
    }

    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
        if let Some(waker) = &self.shared.cancel_waker {
            waker.wake();
        }
    }

    /// The job's progress so far.
    pub fn snapshot(&self) -> Snapshot {
        self.shared.snapshot.lock().map_or_else(
            |_| Snapshot {
                phase: Phase::Error("The archive job stopped unexpectedly".into()),
                ..Snapshot::default()
            },
            |guard| guard.clone(),
        )
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A unique default archive filename in `source`'s parent directory.
pub fn default_archive_name(source: &Path, format: Format) -> io::Result<String> {
    let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let base = super::view::basename(source);
    let is_dir = fs::metadata(source).is_ok_and(|meta| meta.is_dir());
    let candidate = if is_dir {
        format!("{base}{}", format.extension())
    } else {
        match Path::new(&base).file_stem().and_then(|s| s.to_str()) {
            Some(stem) if !stem.is_empty() && stem != base => {
                format!("{stem}{}", format.extension())
            }
            _ => format!("{base}{}", format.extension()),
        }
    };
    let unique = super::files::unique_destination(parent, candidate.as_ref());
    Ok(super::view::basename(&unique))
}

/// Replaces a known archive suffix of `name` with `format`'s.
pub fn with_extension(name: &str, format: Format) -> String {
    let lower = name.to_ascii_lowercase();
    let base = Format::ALL
        .into_iter()
        .find(|f| lower.ends_with(f.extension()))
        .map_or(name, |f| &name[..name.len() - f.extension().len()]);
    format!("{base}{}", format.extension())
}

fn spawn_job(
    destination: PathBuf,
    extracting: bool,
    external: bool,
    work: impl FnOnce(&Shared, &mut File) -> io::Result<(u64, usize)> + Send + 'static,
) -> io::Result<Job> {
    let (read_pipe, write_pipe) = pipe::nonblocking_read_pipe()?;
    let shared = Arc::new(Shared {
        snapshot: Mutex::new(Snapshot::default()),
        cancelled: AtomicBool::new(false),
        cancel_waker: if external { Some(Waker::new()?) } else { None },
    });
    let worker = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("lattice-archive".into())
        .spawn(move || {
            let mut wake = write_pipe;
            let phase = match work(&worker, &mut wake) {
                Ok((size, skipped)) => Phase::Done { size, skipped },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => Phase::Cancelled,
                Err(error) => Phase::Error(error.to_string()),
            };
            if let Ok(mut snap) = worker.snapshot.lock() {
                if matches!(phase, Phase::Done { .. }) {
                    snap.done_bytes = snap.total_bytes;
                    snap.done_files = snap.total_files;
                }
                snap.phase = phase;
            }
            let _ = wake.write(&[1]);
        })?;
    Ok(Job {
        destination,
        extracting,
        read_pipe,
        shared,
    })
}

/// Starts compressing `source` into `destination` on a background thread.
pub fn start(source: PathBuf, destination: PathBuf, format: Format) -> io::Result<Job> {
    let dest = destination.clone();
    spawn_job(destination, false, !format.native(), move |shared, wake| {
        let result = match format {
            Format::Zip => compress_zip(&source, &dest, shared, wake),
            Format::TarGz => compress_tar_gz(&source, &dest, shared, wake),
            _ => compress_external(&source, &dest, shared, wake),
        };
        if result.is_err() {
            let _ = fs::remove_file(&dest);
        }
        let skipped = result?;
        Ok((fs::metadata(&dest).map(|m| m.len()).unwrap_or(0), skipped))
    })
}

/// Starts extracting `archive` into a new folder beside it, named after it.
pub fn start_extract(archive: PathBuf) -> io::Result<Job> {
    let kind = kind_of(&archive).ok_or_else(|| io::Error::other("Not an archive"))?;
    let parent = archive.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = super::view::basename(&archive);
    let destination = super::files::unique_destination(parent, stem(&name).as_ref());
    let dest = destination.clone();
    spawn_job(destination, true, true, move |shared, wake| {
        fs::create_dir(&dest)?;
        let limit = crystal_sys::fs::statvfs(&dest)
            .map(|space| space.available_bytes)
            .unwrap_or(u64::MAX);
        let result = match kind {
            Kind::Zip => match extract_zip(&archive, &dest, limit, shared, wake) {
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    extract_external(&archive, &dest, shared, wake)
                }
                other => other,
            },
            Kind::Tar => {
                let total = fs::metadata(&archive)?.len();
                let file = Counting::new(File::open(&archive)?);
                extract_tar(file, total, &dest, limit, shared, wake)
            }
            Kind::TarGz => extract_tar_gz(&archive, &dest, limit, shared, wake),
            Kind::External => extract_external(&archive, &dest, shared, wake),
        };
        match result {
            Ok(skipped) => Ok((super::files::directory_size(&dest), skipped)),
            Err(error) => {
                let _ = super::files::remove_path(&dest, &mut |_| Ok(()));
                Err(error)
            }
        }
    })
}

fn wake_ui(pipe: &mut File) {
    let _ = pipe.write(&[1]);
}

fn check_cancelled(shared: &Shared) -> io::Result<()> {
    if shared.cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"))
    } else {
        Ok(())
    }
}

/// Counts files and bytes under `path` (links and devices are skipped).
fn scan(
    path: &Path,
    destination: &Path,
    depth: usize,
    shared: &Shared,
    totals: &mut (usize, u64, usize),
) -> io::Result<()> {
    check_cancelled(shared)?;
    if depth > MAX_DEPTH {
        return Err(io::Error::other("The folder is nested too deeply"));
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
            scan(&child?.path(), destination, depth + 1, shared, totals)?;
        }
    } else if meta.is_file() {
        totals.0 += 1;
        totals.1 = totals.1.saturating_add(meta.len());
        if totals.0 > MAX_ENTRIES {
            return Err(io::Error::other("Too many files for one archive"));
        }
    } else if depth == 0 {
        return Err(io::Error::other("Archives hold files and folders"));
    } else {
        totals.2 += 1;
    }
    Ok(())
}

fn begin_writing(
    source: &Path,
    destination: &Path,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    let mut totals = (0, 0, 0);
    scan(source, destination, 0, shared, &mut totals)?;
    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.phase = Phase::Writing;
        snap.total_files = totals.0;
        snap.total_bytes = totals.1;
        snap.skipped = totals.2;
    }
    wake_ui(wake);
    Ok(totals.2)
}

/// Shared progress reporting for writers.
struct Progress<'a> {
    shared: &'a Shared,
    wake: &'a mut File,
    done_files: usize,
    done_bytes: u64,
    reported: u64,
}

impl<'a> Progress<'a> {
    fn new(shared: &'a Shared, wake: &'a mut File) -> Self {
        Self {
            shared,
            wake,
            done_files: 0,
            done_bytes: 0,
            reported: 0,
        }
    }

    fn publish(&mut self, current: Option<&str>) {
        if let Ok(mut snap) = self.shared.snapshot.lock() {
            snap.done_files = self.done_files;
            snap.done_bytes = self.done_bytes;
            if let Some(name) = current {
                snap.current.clear();
                snap.current.push_str(name);
            }
        }
        wake_ui(self.wake);
    }

    fn bytes(&mut self, n: usize) {
        self.done_bytes = self.done_bytes.saturating_add(n as u64);
        if self.done_bytes - self.reported >= PROGRESS_STEP_BYTES {
            self.reported = self.done_bytes;
            self.publish(None);
        }
    }
}

/// Visits files and folders under `source` in archive order, giving each
/// its archive name (`folder/`, `folder/file`).
fn walk(
    path: &Path,
    name: String,
    depth: usize,
    destination: &Path,
    shared: &Shared,
    visit: &mut dyn FnMut(&Path, &str, &std::fs::Metadata) -> io::Result<()>,
) -> io::Result<()> {
    check_cancelled(shared)?;
    if depth > MAX_DEPTH || path == destination {
        return Ok(());
    }
    let meta = if depth == 0 {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if meta.is_dir() {
        let dir_name = format!("{name}/");
        visit(path, &dir_name, &meta)?;
        let mut children: Vec<_> = fs::read_dir(path)?.collect::<Result<_, _>>()?;
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            let file_name = child.file_name();
            walk(
                &child.path(),
                format!("{dir_name}{}", file_name.to_string_lossy()),
                depth + 1,
                destination,
                shared,
                visit,
            )?;
        }
        Ok(())
    } else if meta.is_file() {
        visit(path, &name, &meta)
    } else {
        Ok(())
    }
}

/// Files already compressed gain nothing from DEFLATE; they are stored.
fn already_compressed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".zip", ".gz", ".xz", ".zst", ".bz2", ".7z", ".rar", ".jpg", ".jpeg", ".png", ".webp",
        ".gif", ".heic", ".avif", ".mp3", ".m4a", ".ogg", ".opus", ".flac", ".mp4", ".mkv",
        ".webm", ".mov", ".avi", ".pdf", ".docx", ".xlsx", ".pptx", ".odt", ".epub",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

/// Counts the bytes written through it, for ZIP's compressed sizes.
struct Counted<'a, W> {
    file: &'a mut W,
    written: u64,
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.file.write(data)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Copies a file into an archive writer, reporting it and checksumming it
/// into `crc` when given; returns the bytes copied.
fn copy_file(
    input: &mut impl Read,
    output: &mut dyn Write,
    mut crc: Option<&mut Crc>,
    progress: &mut Progress<'_>,
) -> io::Result<u64> {
    let mut buffer = vec![0u8; 32 * 1024];
    let mut size = 0u64;
    loop {
        check_cancelled(progress.shared)?;
        let n = input.read(&mut buffer)?;
        if n == 0 {
            return Ok(size);
        }
        if let Some(crc) = crc.as_deref_mut() {
            crc.update(&buffer[..n]);
        }
        output.write_all(&buffer[..n])?;
        size += n as u64;
        progress.bytes(n);
    }
}

fn zip_too_large() -> io::Error {
    io::Error::other("The archive is too large for ZIP; choose tar.gz")
}

fn compress_zip(
    source: &Path,
    destination: &Path,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    let skipped = begin_writing(source, destination, shared, wake)?;
    // DEFLATE emits its output a byte at a time: buffer it into large writes.
    let mut file = io::BufWriter::new(
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(destination)?,
    );
    let mut offset: u64 = 0;
    let mut central = Vec::new();
    let mut count: u16 = 0;
    let mut progress = Progress::new(shared, wake);
    walk(
        source,
        super::view::basename(source),
        0,
        destination,
        shared,
        &mut |path, name, meta| {
            if name.contains('\\') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Backslash in a file name",
                ));
            }
            let dir = meta.is_dir();
            let name_len = u16::try_from(name.len()).map_err(|_| zip_too_large())?;
            count = count.checked_add(1).ok_or_else(zip_too_large)?;
            if central.len() + 46 + name.len() > MAX_CENTRAL_BYTES {
                return Err(zip_too_large());
            }
            let deflate = !dir && !already_compressed(name);
            let method: u16 = if deflate { 8 } else { 0 };
            let flags = if dir { 1 << 11 } else { UTF8_DESCRIPTOR };
            let local_offset = u32::try_from(offset).map_err(|_| zip_too_large())?;
            // Version, flags, method, time and DOS date (1980-01-01).
            let common = [20u16, flags, method, 0, 33];
            let mut header = Vec::with_capacity(30 + name.len());
            header.extend(0x0403_4b50u32.to_le_bytes());
            for value in common {
                header.extend(value.to_le_bytes());
            }
            header.extend([0; 12]);
            header.extend(name_len.to_le_bytes());
            header.extend([0; 2]);
            header.extend(name.as_bytes());
            file.write_all(&header)?;
            offset += header.len() as u64;
            let (crc, compressed, size) = if dir {
                (0, 0, 0)
            } else {
                progress.publish(Some(name));
                let mut input = File::open(path)?;
                let mut crc = Crc::default();
                let mut sink = Counted {
                    file: &mut file,
                    written: 0,
                };
                let size = if deflate {
                    let mut deflater = Deflater::new(&mut sink);
                    let size = copy_file(&mut input, &mut deflater, Some(&mut crc), &mut progress)?;
                    deflater.finish()?;
                    size
                } else {
                    copy_file(&mut input, &mut sink, Some(&mut crc), &mut progress)?
                };
                let compressed = sink.written;
                let crc = crc.value();
                let size32 = u32::try_from(size).map_err(|_| zip_too_large())?;
                let compressed32 = u32::try_from(compressed).map_err(|_| zip_too_large())?;
                offset += compressed;
                let mut descriptor = Vec::with_capacity(16);
                for value in [0x0807_4b50, crc, compressed32, size32] {
                    descriptor.extend(value.to_le_bytes());
                }
                file.write_all(&descriptor)?;
                offset += 16;
                progress.done_files += 1;
                progress.publish(None);
                (crc, compressed32, size32)
            };
            if offset > u64::from(u32::MAX) {
                return Err(zip_too_large());
            }
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend((0x0300u16 | 20).to_le_bytes());
            for value in common {
                central.extend(value.to_le_bytes());
            }
            for value in [crc, compressed, size] {
                central.extend(value.to_le_bytes());
            }
            central.extend(name_len.to_le_bytes());
            central.extend([0; 8]);
            // Unix mode in the high half; MS-DOS directory bit for folders.
            let mode: u32 = if dir {
                0o040_755
            } else if crystal_sys::fs::is_executable(meta) {
                0o100_755
            } else {
                0o100_644
            };
            central.extend(((mode << 16) | (u32::from(dir) * 16)).to_le_bytes());
            central.extend(local_offset.to_le_bytes());
            central.extend(name.as_bytes());
            Ok(())
        },
    )?;
    check_cancelled(shared)?;
    let central_offset = u32::try_from(offset).map_err(|_| zip_too_large())?;
    file.write_all(&central)?;
    let mut end = Vec::with_capacity(22);
    end.extend(0x0605_4b50u32.to_le_bytes());
    end.extend([0; 4]);
    end.extend(count.to_le_bytes());
    end.extend(count.to_le_bytes());
    end.extend((central.len() as u32).to_le_bytes());
    end.extend(central_offset.to_le_bytes());
    end.extend([0; 2]);
    file.write_all(&end)?;
    file.flush()?;
    Ok(skipped)
}

/// One ustar header (and a GNU long-name record before it when needed).
fn tar_header(name: &str, size: u64, mode: u32, mtime: u64, kind: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut header = [0u8; 512];
    let octal = |field: &mut [u8], value: u64| {
        let width = field.len() - 1;
        let text = format!("{value:0width$o}");
        if text.len() <= width {
            field[..width].copy_from_slice(text.as_bytes());
        } else {
            // GNU base-256: too large for octal (sizes of 8 GiB and up).
            let bytes = value.to_be_bytes();
            let start = field.len() - bytes.len();
            field[..start].fill(0);
            field[start..].copy_from_slice(&bytes);
            field[0] |= 0x80;
        }
    };
    let bytes = name.as_bytes();
    if bytes.len() > 100 {
        let mut long = tar_header("././@LongLink", bytes.len() as u64 + 1, 0o644, 0, b'L');
        long.extend_from_slice(bytes);
        long.push(0);
        long.resize(long.len().div_ceil(512) * 512, 0);
        out.extend(long);
    }
    let short = &bytes[..bytes.len().min(100)];
    header[..short.len()].copy_from_slice(short);
    octal(&mut header[100..108], u64::from(mode));
    octal(&mut header[108..116], 0);
    octal(&mut header[116..124], 0);
    octal(&mut header[124..136], size);
    octal(&mut header[136..148], mtime);
    header[148..156].fill(b' ');
    header[156] = kind;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(text.as_bytes());
    out.extend_from_slice(&header);
    out
}

fn compress_tar_gz(
    source: &Path,
    destination: &Path,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    let skipped = begin_writing(source, destination, shared, wake)?;
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    let mut gzip = GzipWriter::new(io::BufWriter::new(file))?;
    let mut progress = Progress::new(shared, wake);
    walk(
        source,
        super::view::basename(source),
        0,
        destination,
        shared,
        &mut |path, name, meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            if meta.is_dir() {
                gzip.write_all(&tar_header(name, 0, 0o755, mtime, b'5'))?;
                return Ok(());
            }
            progress.publish(Some(name));
            let mode = if crystal_sys::fs::is_executable(meta) {
                0o755
            } else {
                0o644
            };
            let size = meta.len();
            gzip.write_all(&tar_header(name, size, mode, mtime, b'0'))?;
            let mut input = File::open(path)?.take(size);
            let written = copy_file(&mut input, &mut gzip, None, &mut progress)?;
            // A file that shrank while being read is padded to its header.
            let pad = (size - written) + (size.div_ceil(512) * 512 - size);
            io::copy(&mut io::repeat(0).take(pad), &mut gzip)?;
            progress.done_files += 1;
            progress.publish(None);
            Ok(())
        },
    )?;
    check_cancelled(shared)?;
    gzip.write_all(&[0u8; 1024])?;
    gzip.finish()?.flush()?;
    Ok(skipped)
}

/// Runs an external archiver, killing it if the job is cancelled.
fn run_external(command: &mut std::process::Command, shared: &Shared) -> io::Result<()> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = crystal_sys::process::spawn(command)?;
    let exit = crystal_sys::process::exit_notifier(&child)?;
    let stderr = child.stderr.take();
    let reader = stderr.map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = (&mut pipe).take(16 * 1024).read_to_string(&mut text);
            text
        })
    });
    loop {
        let mut fds = vec![crystal_sys::poll::PollFd::readable(exit.as_fd())];
        if let Some(waker) = &shared.cancel_waker {
            fds.push(crystal_sys::poll::PollFd::readable(waker.as_fd()));
        }
        crystal_sys::poll::wait(&mut fds, None)?;
        if fds[0].is_ready() {
            break;
        }
        if shared.cancelled.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
    }
    let status = child.wait()?;
    let stderr = reader.and_then(|r| r.join().ok()).unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        let reason = stderr
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or("The archiver failed")
            .trim()
            .to_owned();
        Err(io::Error::other(reason))
    }
}

fn compress_external(
    source: &Path,
    destination: &Path,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    let skipped = begin_writing(source, destination, shared, wake)?;
    let bsdtar = which("bsdtar").ok_or_else(|| io::Error::other("Install libarchive (bsdtar)"))?;
    let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mut command = std::process::Command::new(bsdtar);
    // -a picks the format and filter from the destination's suffix.
    command
        .arg("-acf")
        .arg(destination)
        .arg("-C")
        .arg(parent)
        .arg("--")
        .arg(name);
    run_external(&mut command, shared)?;
    Ok(skipped)
}

fn extract_external(
    archive: &Path,
    destination: &Path,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.phase = Phase::Writing;
        snap.current = super::view::basename(archive);
    }
    wake_ui(wake);
    let lower = archive.to_string_lossy().to_ascii_lowercase();
    let seven_zip = which("7z").or_else(|| which("7zz"));
    let seven_cmd = |seven: PathBuf| {
        let mut command = std::process::Command::new(seven);
        command
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", destination.display()))
            .arg("--")
            .arg(archive);
        command
    };
    let mut command = match (which("bsdtar"), seven_zip) {
        // 7z and RAR archives with features libarchive lacks open in 7z.
        (_, Some(seven)) if lower.ends_with(".7z") || lower.ends_with(".rar") => seven_cmd(seven),
        (Some(bsdtar), _) => {
            // libarchive refuses absolute paths and `..` unless told not to.
            let mut command = std::process::Command::new(bsdtar);
            command
                .arg("-xf")
                .arg(archive)
                .arg("-C")
                .arg(destination)
                .arg("--no-same-owner");
            command
        }
        (None, Some(seven)) => seven_cmd(seven),
        (None, None) => {
            return Err(io::Error::other(
                "Install libarchive (bsdtar) or 7-Zip to open this archive",
            ));
        }
    };
    run_external(&mut command, shared)?;
    Ok(0)
}

/// Joins an archive entry's name under `root`, refusing absolute paths and
/// `..`; `None` for names that would leave the folder.
pub fn safe_join(root: &Path, name: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    let mut any = false;
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => {
                path.push(part);
                any = true;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    any.then_some(path)
}

/// A reader that counts bytes read, for progress.
struct Counting<R> {
    inner: R,
    count: u64,
}

impl<R> Counting<R> {
    fn new(inner: R) -> Self {
        Self { inner, count: 0 }
    }
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count += n as u64;
        Ok(n)
    }
}

/// DEFLATE expands at most 1032 to 1 (258 bytes from every 2 bits).
const MAX_DEFLATE_RATIO: u64 = 1032;

fn damaged(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{name} is damaged in the archive"),
    )
}

fn out_of_space() -> io::Error {
    io::Error::new(
        io::ErrorKind::OutOfMemory,
        "The archive expands to more than the free disk space",
    )
}

/// Writes a file under the extraction limit, keeping the total.
struct Limited<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.remaining {
            return Err(out_of_space());
        }
        let n = self.inner.write(data)?;
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct ZipEntry {
    name: String,
    method: u16,
    flags: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
    mode: u32,
}

/// Reads the central directory of a ZIP32 archive.
fn read_central(file: &mut File) -> io::Result<Vec<ZipEntry>> {
    let length = file.seek(SeekFrom::End(0))?;
    let tail_len = length.min(65_557);
    file.seek(SeekFrom::Start(length - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)?;
    let end = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Not a ZIP archive"))?;
    let eocd = &tail[end..];
    if eocd.len() < 22 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Not a ZIP archive",
        ));
    }
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let count = u16_at(eocd, 10);
    let central_size = u32_at(eocd, 12);
    let central_offset = u32_at(eocd, 16);
    if count == 0xffff || central_offset == u32::MAX {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "ZIP64"));
    }
    if central_size as usize > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The ZIP directory is too large",
        ));
    }
    file.seek(SeekFrom::Start(u64::from(central_offset)))?;
    let mut central = vec![0u8; central_size as usize];
    file.read_exact(&mut central)?;
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 46 <= central.len() && entries.len() < MAX_ENTRIES {
        if &central[at..at + 4] != b"PK\x01\x02" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The ZIP directory is damaged",
            ));
        }
        let flags = u16_at(&central, at + 8);
        let method = u16_at(&central, at + 10);
        let crc = u32_at(&central, at + 16);
        let compressed = u32_at(&central, at + 20);
        let size = u32_at(&central, at + 24);
        let name_len = usize::from(u16_at(&central, at + 28));
        let extra_len = usize::from(u16_at(&central, at + 30));
        let comment_len = usize::from(u16_at(&central, at + 32));
        let external = u32_at(&central, at + 38);
        let offset = u32_at(&central, at + 42);
        if compressed == u32::MAX || size == u32::MAX || offset == u32::MAX {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "ZIP64"));
        }
        let name_bytes = central.get(at + 46..at + 46 + name_len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "The ZIP directory is damaged")
        })?;
        entries.push(ZipEntry {
            name: String::from_utf8_lossy(name_bytes).replace('\\', "/"),
            method,
            flags,
            crc,
            compressed: u64::from(compressed),
            size: u64::from(size),
            offset: u64::from(offset),
            mode: external >> 16,
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

fn extract_zip(
    archive: &Path,
    destination: &Path,
    limit: u64,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    let mut file = File::open(archive)?;
    let entries = read_central(&mut file)?;
    if entries
        .iter()
        .any(|entry| entry.flags & 1 != 0 || !matches!(entry.method, 0 | 8))
    {
        // Encrypted or unusual compression: libarchive or 7-Zip handle it.
        return Err(io::Error::new(io::ErrorKind::Unsupported, "encrypted"));
    }
    // Refuse a bomb before writing anything: what the entries declare must
    // fit the free space, and no entry may declare more than its method can
    // expand to. Each inflate is then held to its declared size.
    let declared = entries
        .iter()
        .fold(0u64, |sum, entry| sum.saturating_add(entry.size));
    if declared > limit {
        return Err(out_of_space());
    }
    if let Some(entry) = entries.iter().find(|entry| {
        let most = match entry.method {
            8 => entry
                .compressed
                .saturating_mul(MAX_DEFLATE_RATIO)
                .saturating_add(1024),
            _ => entry.compressed,
        };
        entry.size > most
    }) {
        return Err(damaged(&entry.name));
    }
    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.phase = Phase::Writing;
        snap.total_files = entries.iter().filter(|e| !e.name.ends_with('/')).count();
        snap.total_bytes = declared;
    }
    wake_ui(wake);
    let mut progress = Progress::new(shared, wake);
    let mut remaining = limit;
    let mut skipped = 0;
    for entry in entries {
        check_cancelled(shared)?;
        let Some(target) = safe_join(destination, &entry.name) else {
            skipped += 1;
            continue;
        };
        let kind = entry.mode & 0o170_000;
        if entry.name.ends_with('/') || kind == 0o040_000 {
            fs::create_dir_all(&target)?;
            continue;
        }
        if kind != 0 && kind != 0o100_000 {
            // Links and devices are not extracted.
            skipped += 1;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        progress.publish(Some(&entry.name));
        file.seek(SeekFrom::Start(entry.offset))?;
        let mut local = [0u8; 30];
        file.read_exact(&mut local)?;
        if &local[..4] != b"PK\x03\x04" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "A ZIP entry is damaged",
            ));
        }
        let skip = u64::from(u16::from_le_bytes([local[26], local[27]]))
            + u64::from(u16::from_le_bytes([local[28], local[29]]));
        file.seek(SeekFrom::Current(skip as i64))?;
        let output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&target)?;
        // Never more than the entry says it holds.
        let cap = entry.size.min(remaining);
        let mut writer = flate::CrcWriter {
            inner: Limited {
                inner: io::BufWriter::new(output),
                remaining: cap,
            },
            crc: Crc::default(),
        };
        let data = BufReader::new((&mut file).take(entry.compressed));
        let written = if entry.method == 8 {
            flate::inflate(data, &mut writer, cap).map_err(|error| {
                if error.kind() == io::ErrorKind::OutOfMemory {
                    damaged(&entry.name)
                } else {
                    error
                }
            })?
        } else {
            io::copy(&mut data.take(entry.compressed), &mut writer)?
        };
        writer.flush()?;
        if writer.crc.value() != entry.crc || written != entry.size {
            return Err(damaged(&entry.name));
        }
        remaining -= written;
        if entry.mode & 0o111 != 0 {
            let _ = crystal_sys::fs::set_executable(&target);
        }
        progress.done_files += 1;
        progress.bytes(written as usize);
    }
    Ok(skipped)
}

fn extract_tar_gz(
    archive: &Path,
    destination: &Path,
    limit: u64,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    let total = fs::metadata(archive)?.len();
    // Decompress on a second thread into a bounded pipe, so the tar reader
    // streams without holding the whole archive.
    let (writer, reader) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
    let path = archive.to_path_buf();
    // Allow tar headers/padding on top of the file-data limit, but stay bounded
    // against gzip bombs.
    let gunzip_limit = limit.saturating_add(MAX_ENTRIES as u64 * 1024);
    let inflater = std::thread::Builder::new()
        .name("lattice-gunzip".into())
        .spawn(move || -> io::Result<u64> {
            let input = Counting::new(File::open(&path)?);
            let mut sink = ChannelWriter {
                sender: writer,
                buffer: Vec::with_capacity(64 * 1024),
            };
            let size = flate::gunzip(BufReader::new(input), &mut sink, gunzip_limit)?;
            sink.flush()?;
            Ok(size)
        })?;
    let stream = ChannelReader {
        receiver: reader,
        current: Vec::new(),
        at: 0,
    };
    let mut counted = Counting::new(stream);
    // Progress follows the uncompressed bytes; the total is a guess.
    let result = extract_tar_from(
        &mut counted,
        total.saturating_mul(3),
        destination,
        limit,
        shared,
        wake,
    );
    drop(counted);
    let inflated = inflater
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("gunzip failed")));
    let skipped = result?;
    inflated?;
    Ok(skipped)
}

struct ChannelWriter {
    sender: std::sync::mpsc::SyncSender<Vec<u8>>,
    buffer: Vec<u8>,
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= 64 * 1024 {
            self.flush()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            let chunk = std::mem::replace(&mut self.buffer, Vec::with_capacity(64 * 1024));
            self.sender
                .send(chunk)
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "stopped"))?;
        }
        Ok(())
    }
}

struct ChannelReader {
    receiver: std::sync::mpsc::Receiver<Vec<u8>>,
    current: Vec<u8>,
    at: usize,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at >= self.current.len() {
            match self.receiver.recv() {
                Ok(chunk) => {
                    self.current = chunk;
                    self.at = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.current.len() - self.at);
        buf[..n].copy_from_slice(&self.current[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

fn extract_tar(
    mut input: Counting<File>,
    total: u64,
    destination: &Path,
    limit: u64,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    extract_tar_from(&mut input, total, destination, limit, shared, wake)
}

fn parse_octal(field: &[u8]) -> io::Result<u64> {
    // GNU base-256 for large values.
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let mut value = u64::from(field[0] & 0x7f);
        for &b in &field[1..] {
            value = value
                .checked_mul(256)
                .and_then(|v| v.checked_add(u64::from(b)))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad tar size"))?;
        }
        return Ok(value);
    }
    let text = std::str::from_utf8(field)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad tar header"))?;
    let text = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad tar header"))
}

fn c_string(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn read_block<R: Read>(input: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    while read < buf.len() {
        let n = input.read(&mut buf[read..])?;
        if n == 0 {
            return if read == 0 {
                Ok(false)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "The tar file ends early",
                ))
            };
        }
        read += n;
    }
    Ok(true)
}

/// The `path` of a pax extended header record set.
fn pax_path(records: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(records);
    text.lines()
        .filter_map(|line| line.split_once(' ').map(|(_, record)| record))
        .find_map(|record| record.strip_prefix("path=").map(str::to_owned))
}

fn extract_tar_from<R: Read>(
    input: &mut Counting<R>,
    total: u64,
    destination: &Path,
    limit: u64,
    shared: &Shared,
    wake: &mut File,
) -> io::Result<usize> {
    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.phase = Phase::Writing;
        snap.total_bytes = total;
    }
    wake_ui(wake);
    let mut remaining = limit;
    let mut skipped = 0;
    let mut long_name: Option<String> = None;
    let mut header = [0u8; 512];
    let mut done_files = 0;
    let mut entries = 0;
    loop {
        check_cancelled(shared)?;
        if !read_block(input, &mut header)? || header.iter().all(|&b| b == 0) {
            break;
        }
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err(io::Error::other("The archive has too many files"));
        }
        let size = parse_octal(&header[124..136])?;
        let kind = header[156];
        let padded = size
            .div_ceil(512)
            .checked_mul(512)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad tar size"))?;
        let mut name = long_name.take().unwrap_or_else(|| {
            let base = c_string(&header[..100]);
            let prefix = if &header[257..262] == b"ustar" {
                c_string(&header[345..500])
            } else {
                String::new()
            };
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        });
        match kind {
            b'L' | b'x' => {
                if size > 1024 * 1024 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "bad tar header"));
                }
                let mut data = vec![0u8; padded as usize];
                if !read_block(input, &mut data)? && padded > 0 {
                    return Err(ends_early());
                }
                data.truncate(size as usize);
                long_name = if kind == b'L' {
                    Some(c_string(&data))
                } else {
                    pax_path(&data)
                };
                continue;
            }
            b'g' => {
                if padded > remaining {
                    return Err(out_of_space());
                }
                remaining -= padded;
                skip_exact(input, padded, shared)?;
                continue;
            }
            _ => {}
        }
        name = name.trim_start_matches("./").to_owned();
        let target = safe_join(destination, &name);
        match (kind, target) {
            (b'5', Some(target)) => fs::create_dir_all(&target)?,
            (b'0' | 0 | b'7', Some(target)) => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                if let Ok(mut snap) = shared.snapshot.lock() {
                    snap.current = name.clone();
                    snap.done_files = done_files;
                    snap.done_bytes = input.count;
                }
                wake_ui(wake);
                let output = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&target)?;
                let mut writer = Limited {
                    inner: io::BufWriter::new(output),
                    remaining,
                };
                let copied = io::copy(&mut (&mut *input).take(size), &mut writer)?;
                writer.flush()?;
                if copied != size {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "The tar file ends early",
                    ));
                }
                remaining = writer.remaining;
                skip_exact(input, padded - size, shared)?;
                if parse_octal(&header[100..108]).unwrap_or(0) & 0o111 != 0 {
                    let _ = crystal_sys::fs::set_executable(&target);
                }
                done_files += 1;
                continue;
            }
            _ => skipped += 1,
        }
        if padded > remaining {
            return Err(out_of_space());
        }
        remaining -= padded;
        skip_exact(input, padded, shared)?;
    }
    Ok(skipped)
}

fn ends_early() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "The tar file ends early")
}

/// Discards exactly `len` bytes in chunks so cancellation is observed promptly,
/// failing if the archive ends first.
fn skip_exact<R: Read>(input: &mut R, mut len: u64, shared: &Shared) -> io::Result<()> {
    let mut buf = [0u8; 32 * 1024];
    while len > 0 {
        check_cancelled(shared)?;
        let want = (len as usize).min(buf.len());
        let n = input.read(&mut buf[..want])?;
        if n == 0 {
            return Err(ends_early());
        }
        len -= n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(job: &mut Job) -> Snapshot {
        loop {
            let snap = job.progress();
            match snap.phase {
                Phase::Scanning | Phase::Writing => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => return snap,
            }
        }
    }

    fn tree(root: &Path) -> PathBuf {
        let folder = root.join("release.v1.2");
        fs::create_dir_all(folder.join("docs")).unwrap();
        fs::write(folder.join("readme.txt"), "hello world\n".repeat(500)).unwrap();
        fs::write(
            folder.join("docs/a-very-long-name-".to_owned() + &"x".repeat(120) + ".md"),
            b"long",
        )
        .unwrap();
        fs::write(folder.join("photo.png"), [0u8, 1, 2, 3, 4]).unwrap();
        folder
    }

    fn same_tree(a: &Path, b: &Path) {
        for name in ["readme.txt", "photo.png"] {
            assert_eq!(
                fs::read(a.join(name)).unwrap(),
                fs::read(b.join(name)).unwrap(),
                "{name}"
            );
        }
        let long = "docs/a-very-long-name-".to_owned() + &"x".repeat(120) + ".md";
        assert_eq!(fs::read(b.join(&long)).unwrap(), b"long");
    }

    #[test]
    fn round_trips_zip_and_tar_gz() {
        for format in [Format::Zip, Format::TarGz] {
            let root = std::env::temp_dir().join(format!(
                "lattice-archive-{}-{}",
                std::process::id(),
                format.label()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let folder = tree(&root);
            let name = default_archive_name(&folder, format).unwrap();
            assert_eq!(name, format!("release.v1.2{}", format.extension()));
            let archive = root.join(&name);
            let mut job = start(folder.clone(), archive.clone(), format).unwrap();
            let snap = run(&mut job);
            assert!(matches!(snap.phase, Phase::Done { .. }), "{snap:?}");
            // The text compresses.
            assert!(fs::metadata(&archive).unwrap().len() < 3000);
            // Move the original away and extract.
            fs::rename(&folder, root.join("original")).unwrap();
            let mut job = start_extract(archive.clone()).unwrap();
            assert_eq!(job.destination(), root.join("release.v1.2"));
            let snap = run(&mut job);
            assert!(matches!(snap.phase, Phase::Done { .. }), "{snap:?}");
            same_tree(
                &root.join("original"),
                &root.join("release.v1.2/release.v1.2"),
            );
            fs::remove_dir_all(&root).unwrap();
        }
    }

    /// Sets the uncompressed size every header of a one-file zip declares.
    fn declare_size(zip: &mut [u8], size: u32) {
        for (magic, offset) in [(b"PK\x03\x04", 22), (b"PK\x01\x02", 24)] {
            let at = zip.windows(4).position(|w| w == magic).unwrap() + offset;
            zip[at..at + 4].copy_from_slice(&size.to_le_bytes());
        }
    }

    fn extract_direct(archive: &Path, destination: &Path, limit: u64) -> io::Result<usize> {
        let shared = Shared {
            snapshot: Mutex::new(Snapshot::default()),
            cancelled: AtomicBool::new(false),
            cancel_waker: None,
        };
        let (_read, mut wake) = pipe::nonblocking_read_pipe().unwrap();
        fs::create_dir_all(destination).unwrap();
        extract_zip(archive, destination, limit, &shared, &mut wake)
    }

    #[test]
    fn refuses_zip_bombs_before_they_fill_the_disk() {
        let root = std::env::temp_dir().join(format!("lattice-bomb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/zeros"), vec![0u8; 4 << 20]).unwrap();
        let zip = root.join("bomb.zip");
        let mut job = start(root.join("src/zeros"), zip.clone(), Format::Zip).unwrap();
        assert!(matches!(run(&mut job).phase, Phase::Done { .. }));
        let honest = fs::read(&zip).unwrap();
        // Honest, but larger than the free space: nothing is written.
        let error = extract_direct(&zip, &root.join("full"), 1 << 20).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
        assert_eq!(fs::read_dir(root.join("full")).unwrap().count(), 0);
        // Declares 10 bytes: inflating stops there.
        let mut lying = honest.clone();
        declare_size(&mut lying, 10);
        fs::write(&zip, &lying).unwrap();
        let error = extract_direct(&zip, &root.join("small"), u64::MAX).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(fs::metadata(root.join("small/zeros")).unwrap().len() <= 10);
        // Declares more than DEFLATE can expand to.
        let mut impossible = honest;
        declare_size(&mut impossible, 0x7fff_ffff);
        fs::write(&zip, &impossible).unwrap();
        let error = extract_direct(&zip, &root.join("huge"), u64::MAX).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_dir(root.join("huge")).unwrap().count(), 0);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn our_zips_open_with_system_tools() {
        let root = std::env::temp_dir().join(format!("lattice-archive-sys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let folder = tree(&root);
        let archive = root.join("out.zip");
        let mut job = start(folder.clone(), archive.clone(), Format::Zip).unwrap();
        assert!(matches!(run(&mut job).phase, Phase::Done { .. }));
        if let Some(bsdtar) = which("bsdtar") {
            let out = root.join("bsd");
            fs::create_dir_all(&out).unwrap();
            let status = std::process::Command::new(bsdtar)
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(&out)
                .status()
                .unwrap();
            assert!(status.success());
            same_tree(&folder, &out.join("release.v1.2"));
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_unsafe_names() {
        let root = Path::new("/x");
        assert_eq!(
            safe_join(root, "a/b.txt"),
            Some(PathBuf::from("/x/a/b.txt"))
        );
        assert_eq!(safe_join(root, "./a"), Some(PathBuf::from("/x/a")));
        assert_eq!(safe_join(root, "../etc/passwd"), None);
        assert_eq!(safe_join(root, "/etc/passwd"), None);
        assert_eq!(safe_join(root, "a/../../b"), None);
        assert_eq!(safe_join(root, "."), None);
    }

    #[test]
    fn names_archives() {
        assert_eq!(stem("photos.tar.gz"), "photos");
        assert_eq!(stem("Backup.ZIP"), "Backup");
        assert_eq!(stem(".zip"), ".zip");
        assert_eq!(kind_of(Path::new("a.tgz")), Some(Kind::TarGz));
        assert_eq!(kind_of(Path::new("a.tar.zst")), Some(Kind::External));
        assert_eq!(kind_of(Path::new("a.txt")), None);
        assert_eq!(with_extension("notes.zip", Format::TarGz), "notes.tar.gz");
        assert_eq!(with_extension("notes", Format::SevenZip), "notes.7z");
    }

    #[test]
    fn writes_sizes_past_8_gib_in_base_256() {
        let nine_gib = 9 << 30;
        let header = tar_header("big.iso", nine_gib, 0o644, 0, b'0');
        assert_eq!(header[124] & 0x80, 0x80);
        assert_eq!(parse_octal(&header[124..136]).unwrap(), nine_gib);
        let small = tar_header("small.txt", 1234, 0o644, 0, b'0');
        assert_eq!(&small[124..136], b"00000002322\0");
        assert_eq!(parse_octal(&small[124..136]).unwrap(), 1234);
    }

    #[test]
    fn refuses_a_tar_size_that_overflows_its_padding() {
        let root =
            std::env::temp_dir().join(format!("lattice-archive-huge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut header = [0u8; 512];
        header[0] = b'a';
        // GNU base-256 size: u64::MAX.
        header[124] = 0x80;
        header[128..136].fill(0xff);
        header[156] = b'0';
        let archive = root.join("huge.tar");
        fs::write(&archive, header).unwrap();
        let mut job = start_extract(archive).unwrap();
        assert!(matches!(run(&mut job).phase, Phase::Error(_)));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_tars_cut_inside_headers_padding_or_skipped_entries() {
        let root = std::env::temp_dir().join(format!("lattice-archive-cut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let long = tar_header("././@LongLink", 300, 0o644, 0, b'L');
        let mut padded_file = tar_header("a.txt", 3, 0o644, 0, b'0');
        padded_file.extend_from_slice(b"abc");
        let mut skipped = tar_header("fifo", 1000, 0o644, 0, b'6');
        skipped.extend_from_slice(&[0u8; 512]);
        let mut global = tar_header("pax_global_header", 600, 0o644, 0, b'g');
        global.extend_from_slice(&[0u8; 512]);
        for (index, bytes) in [long, padded_file, skipped, global].into_iter().enumerate() {
            let archive = root.join(format!("cut{index}.tar"));
            fs::write(&archive, bytes).unwrap();
            let mut job = start_extract(archive).unwrap();
            assert!(
                matches!(run(&mut job).phase, Phase::Error(_)),
                "case {index} was accepted"
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn extracts_system_tarballs() {
        let root = std::env::temp_dir().join(format!("lattice-archive-tar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let folder = tree(&root);
        let archive = root.join("sys.tar.gz");
        let made = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&root)
            .arg("release.v1.2")
            .status();
        if made.is_ok_and(|status| status.success()) {
            let mut job = start_extract(archive).unwrap();
            assert!(matches!(run(&mut job).phase, Phase::Done { .. }));
            same_tree(&folder, &root.join("sys/release.v1.2"));
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
