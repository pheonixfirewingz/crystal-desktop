use crystal_sys::fs;
use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) directory: bool,
    pub(crate) size: u64,
    pub(crate) modified: SystemTime,
}

pub(crate) fn is_directory(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Finds an executable program by path or on `PATH`.
pub(crate) fn which(program: &str) -> Option<PathBuf> {
    let is_exec = |candidate: &Path| {
        fs::metadata(candidate).is_ok_and(|meta| meta.is_file() && fs::is_executable(&meta))
    };
    if program.contains('/') {
        let path = PathBuf::from(program);
        return is_exec(&path).then_some(path);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_exec(candidate))
}

pub(crate) fn validate_filename(name: &str) -> io::Result<()> {
    let mut components = Path::new(name).components();
    if name.is_empty()
        || name.contains(['/', '\0'])
        || !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "name must be one non-empty filename",
        ));
    }
    Ok(())
}

pub(crate) fn move_path(source: &Path, destination: &Path) -> io::Result<()> {
    let destination_parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "move has no destination"))?;
    let parent_canonical = fs::canonicalize(destination_parent)?;
    if fs::symlink_metadata(source)?.is_dir()
        && parent_canonical.starts_with(fs::canonicalize(source)?)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot move a directory inside itself",
        ));
    }
    match fs::rename_noreplace(source, destination) {
        Err(error) if error.raw_os_error() == Some(18) => {
            move_by_copying(source, destination, destination_parent)
        }
        result => result,
    }
}

/// Moves to another filesystem. The source goes only once the copy is on
/// its disk.
fn move_by_copying(source: &Path, destination: &Path, parent: &Path) -> io::Result<()> {
    copy_tree(source, destination, 0, Keep::Everything)?;
    let directory = fs::File::open(parent);
    let synced = if fs::symlink_metadata(destination)?.is_dir() {
        // One flush, not one for every file: this runs on the UI thread.
        directory
            .or_else(|_| fs::File::open(destination))
            .and_then(|directory| fs::sync_filesystem(&directory))
    } else {
        // `copy_tree` synced the file itself.
        if_supported(directory.and_then(|directory| directory.sync_all()))
    };
    if let Err(error) = synced {
        discard(destination);
        return Err(error);
    }
    // Preserve the complete destination if deleting the source fails:
    // duplicate data is safer than destroying both copies.
    remove_path(source)
}

/// What a copy takes over from its source besides names and contents.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keep {
    /// Permissions (a copy): a private folder must not become readable.
    Permissions,
    /// Permissions and timestamps (a move). A single file is also synced;
    /// the mover syncs a folder at once.
    Everything,
}

impl Keep {
    /// Last, when nothing more is written under `file`: adding entries
    /// changes a folder's time, and its permissions may forbid it.
    fn apply(self, metadata: &fs::Metadata, file: &fs::File) -> io::Result<()> {
        if self == Self::Everything {
            let mut times = std::fs::FileTimes::new().set_modified(metadata.modified()?);
            if let Ok(accessed) = metadata.accessed() {
                times = times.set_accessed(accessed);
            }
            if_supported(file.set_times(times))?;
        }
        if_supported(file.set_permissions(metadata.permissions()))
    }
}

/// A filesystem without permissions or times (some FUSE and network ones)
/// refuses to set them. The copy then stays private to its owner.
fn if_supported(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::Unsupported
                    | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// Removes an unfinished copy, read-only folders in it included.
fn discard(path: &Path) {
    fn open_up(path: &Path) {
        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
            let _ = fs::set_mode(path, 0o700);
            for entry in fs::read_dir(path).into_iter().flatten().flatten() {
                open_up(&entry.path());
            }
        }
    }
    open_up(path);
    let _ = remove_path(path);
}

pub(crate) fn remove_path(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

pub(crate) fn unique_destination(directory: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let direct = directory.join(name);
    if fs::symlink_metadata(&direct).is_err() {
        return direct;
    }
    let name = Path::new(name);
    for suffix in 2u32.. {
        let mut numbered = name.file_stem().unwrap_or(name.as_os_str()).to_os_string();
        numbered.push(format!(" ({suffix})"));
        if let Some(extension) = name.extension() {
            numbered.push(".");
            numbered.push(extension);
        }
        let candidate = directory.join(numbered);
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    unreachable!()
}

fn copy_dir_entries(source: &Path, destination: &Path, depth: usize, keep: Keep) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        copy_tree(
            &entry.path(),
            &destination.join(entry.file_name()),
            depth + 1,
            keep,
        )?;
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path, depth: usize, keep: Keep) -> io::Result<()> {
    if depth > 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory nesting exceeds 64 levels",
        ));
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        // The link itself, never what it points at: a link out of the tree
        // must not pull in (or loop over) files the user did not pick.
        return fs::symlink(&fs::read_link(source)?, destination);
    }
    // Both start private and get the source's permissions last, so a
    // private one is never open to others in between.
    if metadata.is_dir() {
        fs::create_private_dir(destination)?;
        let result = copy_dir_entries(source, destination, depth, keep)
            .and_then(|()| fs::File::open(destination))
            .and_then(|directory| keep.apply(&metadata, &directory));
        if result.is_err() {
            discard(destination);
        }
        result
    } else if metadata.is_file() {
        let mut source = fs::File::open(source)?;
        let mut output = fs::create_private_file(destination)?;
        let mut result =
            io::copy(&mut source, &mut output).and_then(|_| keep.apply(&metadata, &output));
        if depth == 0 && keep == Keep::Everything {
            result = result.and_then(|()| output.sync_all());
        }
        if result.is_err() {
            let _ = fs::remove_file(destination);
        }
        result
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only regular files and directories can be copied",
        ))
    }
}

pub(crate) fn read_entries(path: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some(Entry {
                name,
                path: entry.path(),
                directory: metadata.is_dir(),
                size: metadata.len(),
                modified: metadata.modified().unwrap_or(UNIX_EPOCH),
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| match right.directory.cmp(&left.directory) {
        Ordering::Equal => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        ordering => ordering,
    });
    Ok(entries)
}

pub(crate) fn data_home() -> io::Result<PathBuf> {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG data directory"))?;
    Ok(data_home)
}

pub(crate) fn move_to_trash_at(path: &Path, data_home: &Path) -> io::Result<()> {
    let trash = data_home.join("Trash");
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot trash filesystem root"))?
        .to_os_string();
    let mut suffix = 0u32;
    let (destination, info_path) = loop {
        let mut candidate = name.clone();
        if suffix > 0 {
            candidate.push(format!(".{suffix}"));
        }
        let destination = files.join(&candidate);
        candidate.push(".trashinfo");
        let info_path = info.join(candidate);
        if fs::symlink_metadata(&destination).is_err() && fs::symlink_metadata(&info_path).is_err()
        {
            break (destination, info_path);
        }
        suffix += 1;
    };
    let absolute =
        fs::canonicalize(path.parent().unwrap_or(Path::new(".")))?.join(path.file_name().unwrap());
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let contents = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(&absolute),
        iso_utc(timestamp)
    );
    let temporary = info_path.with_extension("trashinfo.tmp");
    use std::io::Write;
    let mut info_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    if let Err(error) = info_file.write_all(contents.as_bytes()) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    drop(info_file);
    if let Err(error) = move_path(path, &destination) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename_noreplace(&temporary, &info_path) {
        let _ = move_path(&destination, path);
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn percent_encode_path(path: &Path) -> String {
    let mut encoded = String::new();
    // On Unix-family targets the encoded bytes are exactly the raw path bytes.
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub fn iso_utc(timestamp: u64) -> String {
    let days = (timestamp / 86_400) as i64;
    let seconds = timestamp % 86_400;
    let adjusted = days + 719_468;
    let era = if adjusted >= 0 {
        adjusted
    } else {
        adjusted - 146_096
    } / 146_097;
    let day_of_era = adjusted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// Total size of the files under `path` (links are not followed).
pub fn directory_size(path: &Path) -> u64 {
    fn walk(path: &Path, depth: usize) -> u64 {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return 0;
        };
        if meta.is_file() {
            return meta.len();
        }
        if !meta.is_dir() || depth > 64 {
            return 0;
        }
        fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| walk(&entry.path(), depth + 1))
            .sum()
    }
    walk(path, 0)
}

pub(crate) fn format_size(size: u64) -> String {
    if size >= 1024 * 1024 * 1024 {
        format!("{} GB", size / (1024 * 1024 * 1024))
    } else if size >= 1024 * 1024 {
        format!("{} MB", size / (1024 * 1024))
    } else if size >= 1024 {
        format!("{} KB", size / 1024)
    } else {
        format!("{size} B")
    }
}

pub(crate) fn trash_info(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mut info = name.to_os_string();
    info.push(".trashinfo");
    Ok(data_home()?.join("Trash/info").join(info))
}

pub(crate) fn original_path(path: &Path) -> io::Result<PathBuf> {
    decode_origin(&fs::read_to_string(trash_info(path)?)?)
}

fn decode_origin(info: &str) -> io::Result<PathBuf> {
    let encoded = info
        .lines()
        .find_map(|line| line.strip_prefix("Path="))
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut input = encoded.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let digit = |b: Option<u8>| {
                b.and_then(|b| (b as char).to_digit(16))
                    .ok_or(io::ErrorKind::InvalidData)
            };
            bytes.push((digit(input.next())? * 16 + digit(input.next())?) as u8);
        } else {
            bytes.push(byte);
        }
    }
    if bytes.contains(&0) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = fs::path_from_bytes(bytes);
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(path)
}

pub fn restore(path: &Path) -> io::Result<()> {
    let original = original_path(path)?;
    let parent = original.parent().ok_or(io::ErrorKind::InvalidData)?;
    fs::create_dir_all(parent)?;
    let target = unique_destination(
        parent,
        original.file_name().ok_or(io::ErrorKind::InvalidData)?,
    );
    move_path(path, &target)?;
    fs::remove_file(trash_info(path)?)
}

pub fn delete_forever(path: &Path) -> io::Result<()> {
    remove_path(path)?;
    match fs::remove_file(trash_info(path)?) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn copy_item(source: &Path, destination: &Path) -> io::Result<()> {
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    // A symbolic link is copied as a link, so only a real directory can
    // end up inside itself.
    if fs::symlink_metadata(source)?.is_dir()
        && fs::canonicalize(parent)?.starts_with(fs::canonicalize(source)?)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Cannot copy a directory inside itself",
        ));
    }
    copy_tree(source, destination, 0, Keep::Permissions)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_directories_first_and_hides_dotfiles() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-sort-{}", std::process::id()));
        fs::create_dir_all(root.join("z-dir")).unwrap();
        fs::create_dir_all(root.join(".local")).unwrap();
        fs::write(root.join("a-file"), b"a").unwrap();
        fs::write(root.join(".hidden"), b"h").unwrap();
        let entries = read_entries(&root, false).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["z-dir", "a-file"]
        );
        let with_hidden = read_entries(&root, true).unwrap();
        assert_eq!(
            with_hidden
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            [".local", "z-dir", ".hidden", "a-file"]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn trash_move_writes_encoded_info_and_preserves_payload() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-trash-{}", std::process::id()));
        let data = root.join("data");
        let source_dir = root.join("source");
        fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("hello world.txt");
        fs::write(&source, b"payload").unwrap();
        move_to_trash_at(&source, &data).unwrap();
        assert_eq!(
            fs::read(data.join("Trash/files/hello world.txt")).unwrap(),
            b"payload"
        );
        let info = fs::read_to_string(data.join("Trash/info/hello world.txt.trashinfo")).unwrap();
        assert!(info.contains("hello%20world.txt"));
        assert!(info.contains("DeletionDate=20"));
        assert_eq!(decode_origin(&info).unwrap(), source);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn formats_freedesktop_deletion_timestamp() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00");
        assert_eq!(iso_utc(1_704_067_200), "2024-01-01T00:00:00");
    }

    #[test]
    fn recursively_copies_directories_without_overwriting() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-copy-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::write(source.join("nested/file.txt"), b"copied").unwrap();
        let first = unique_destination(&destination, source.file_name().unwrap());
        copy_item(&source, &first).unwrap();
        let second = unique_destination(&destination, source.file_name().unwrap());
        copy_item(&source, &second).unwrap();
        assert_eq!(fs::read(first.join("nested/file.txt")).unwrap(), b"copied");
        assert_ne!(first, second);
        assert_eq!(second.file_name().unwrap(), "source (2)");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn copies_symbolic_links_as_links() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let source = root.join("project");
        fs::create_dir_all(source.join("src")).unwrap();
        fs::write(source.join("src/main.rs"), b"fn main() {}").unwrap();
        fs::symlink(Path::new("src/main.rs"), &source.join("entry")).unwrap();
        fs::symlink(Path::new("/nonexistent/target"), &source.join("dangling")).unwrap();
        fs::symlink(Path::new(".."), &source.join("up")).unwrap();
        let copy = root.join("copy");
        copy_item(&source, &copy).unwrap();
        assert_eq!(fs::read(copy.join("entry")).unwrap(), b"fn main() {}");
        assert_eq!(
            fs::read_link(copy.join("dangling")).unwrap(),
            Path::new("/nonexistent/target")
        );
        // The link to the parent is copied, not followed.
        assert!(
            fs::symlink_metadata(copy.join("up"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // A link to a folder can be copied into that folder.
        let link = root.join("to-src");
        fs::symlink(&source.join("src"), &link).unwrap();
        copy_item(&link, &source.join("src/to-src")).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    /// `(mode bits, mtime in seconds)`.
    fn attributes(path: &Path) -> (String, u64) {
        let metadata = fs::symlink_metadata(path).unwrap();
        let mode = format!("{:?}", metadata.permissions());
        let modified = metadata.modified().unwrap();
        (mode, modified.duration_since(UNIX_EPOCH).unwrap().as_secs())
    }

    #[test]
    fn moving_to_another_disk_keeps_modes_and_times() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-xdev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let source = root.join("private");
        fs::create_dir_all(source.join("sealed/deep")).unwrap();
        fs::write(source.join("sealed/note"), b"note").unwrap();
        fs::write(source.join("run.sh"), b"#!/bin/sh").unwrap();
        fs::symlink(Path::new("run.sh"), &source.join("link")).unwrap();
        // Innermost first, as setting a time needs no write access but
        // adding files does.
        let paths = ["sealed/deep", "sealed/note", "sealed", "run.sh", "."];
        for (index, (name, mode)) in paths
            .iter()
            .zip([0o750, 0o400, 0o700, 0o755, 0o700])
            .enumerate()
        {
            let path = source.join(name);
            let when = UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 * (index as u64 + 1));
            fs::File::open(&path).unwrap().set_modified(when).unwrap();
            fs::set_mode(&path, mode).unwrap();
        }
        let before = paths.map(|name| attributes(&source.join(name)));
        assert_eq!(before[4].1, 5_000_000);

        // A plain copy keeps the permissions and gets its own times.
        let copy = root.join("copy");
        copy_item(&source, &copy).unwrap();
        for (name, (mode, modified)) in paths.iter().zip(&before) {
            let copied = attributes(&copy.join(name));
            assert_eq!(&copied.0, mode, "{name}");
            assert_ne!(&copied.1, modified, "{name}");
        }

        let moved = root.join("moved");
        move_by_copying(&source, &moved, &root).unwrap();
        assert!(fs::symlink_metadata(&source).is_err());
        assert_eq!(paths.map(|name| attributes(&moved.join(name))), before);
        assert_eq!(fs::read(moved.join("sealed/note")).unwrap(), b"note");
        assert_eq!(
            fs::read_link(moved.join("link")).unwrap(),
            Path::new("run.sh")
        );
        let file = root.join("file");
        let was = attributes(&moved.join("run.sh"));
        move_by_copying(&moved.join("run.sh"), &file, &root).unwrap();
        assert_eq!(attributes(&file), was);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_move_to_another_disk_keeps_the_source_and_no_copy() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let source = root.join("source");
        fs::create_dir_all(source.join("a-read-only")).unwrap();
        fs::write(source.join("a-read-only/file"), b"kept").unwrap();
        fs::set_mode(&source.join("a-read-only"), 0o500).unwrap();
        // Sockets cannot be copied.
        let _socket = crystal_sys::net::UnixListener::bind(source.join("socket")).unwrap();
        let moved = root.join("moved");
        assert!(move_by_copying(&source, &moved, &root).is_err());
        assert!(fs::symlink_metadata(&moved).is_err());
        assert_eq!(fs::read(source.join("a-read-only/file")).unwrap(), b"kept");
        fs::set_mode(&source.join("a-read-only"), 0o700).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn moves_payloads_without_overwrite_and_blocks_recursive_moves() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-move-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir_all(source.join("inside")).unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::write(source.join("payload"), b"moved").unwrap();
        let moved = destination.join("source");
        move_path(&source, &moved).unwrap();
        assert!(fs::symlink_metadata(&source).is_err());
        assert_eq!(fs::read(moved.join("payload")).unwrap(), b"moved");
        assert!(move_path(&moved, &moved.join("inside/again")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
