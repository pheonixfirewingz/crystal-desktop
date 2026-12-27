use crystal_sys::fs;
use crystal_ui::dnd::percent_encode_path;
use crystal_ui::format::natural_cmp;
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

/// Called with the bytes written as a copy goes, from the file-operation
/// worker; an error (`Interrupted` when cancelled) stops the copy.
pub(crate) type Tick<'a> = &'a mut dyn FnMut(u64) -> io::Result<()>;

/// Bytes copied between two [`Tick`]s: also how soon a cancel is seen.
const COPY_CHUNK: u64 = 4 * 1024 * 1024;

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

pub(crate) fn move_path(source: &Path, destination: &Path, tick: Tick<'_>) -> io::Result<()> {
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
            move_by_copying(source, destination, destination_parent, tick)
        }
        result => result,
    }
}

/// Moves to another filesystem. The source goes only once the copy is on
/// its disk.
fn move_by_copying(
    source: &Path,
    destination: &Path,
    parent: &Path,
    tick: Tick<'_>,
) -> io::Result<()> {
    copy_tree(source, destination, 0, Keep::Everything, tick)?;
    let directory = fs::File::open(parent);
    let synced = if fs::symlink_metadata(destination)?.is_dir() {
        // One flush, not one for every file.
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
    remove_path(source, tick)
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
    let _ = remove_path(path, &mut |_| Ok(()));
}

/// Removes a file, link or folder. A folder goes one entry at a time, with a
/// [`Tick`] after each, so a large one can be stopped; each entry goes with
/// `remove_dir_all`, which never follows a link out of it.
pub(crate) fn remove_path(path: &Path, tick: Tick<'_>) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return fs::remove_file(path);
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
        tick(0)?;
    }
    std::fs::remove_dir(path)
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

fn copy_dir_entries(
    source: &Path,
    destination: &Path,
    depth: usize,
    keep: Keep,
    tick: Tick<'_>,
) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        copy_tree(
            &entry.path(),
            &destination.join(entry.file_name()),
            depth + 1,
            keep,
            tick,
        )?;
    }
    Ok(())
}

/// Copies a file's contents in chunks, reporting each to `tick`. The chunks
/// still go through `copy_file_range` (reflinks where the disk has them).
fn copy_contents(source: &mut fs::File, output: &mut fs::File, tick: Tick<'_>) -> io::Result<()> {
    loop {
        let copied = io::copy(&mut io::Read::take(&mut *source, COPY_CHUNK), output)?;
        if copied == 0 {
            return Ok(());
        }
        tick(copied)?;
    }
}

fn copy_tree(
    source: &Path,
    destination: &Path,
    depth: usize,
    keep: Keep,
    tick: Tick<'_>,
) -> io::Result<()> {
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
        let result = copy_dir_entries(source, destination, depth, keep, tick)
            .and_then(|()| fs::File::open(destination))
            .and_then(|directory| keep.apply(&metadata, &directory));
        if result.is_err() {
            discard(destination);
        }
        result
    } else if metadata.is_file() {
        let mut source = fs::File::open(source)?;
        let mut output = fs::create_private_file(destination)?;
        let mut result = copy_contents(&mut source, &mut output, tick)
            .and_then(|()| keep.apply(&metadata, &output));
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
    sort_entries(&mut entries);
    Ok(entries)
}

/// Folders first, each group in natural name order.
pub(crate) fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|left, right| {
        right
            .directory
            .cmp(&left.directory)
            .then_with(|| natural_cmp(&left.name, &right.name))
    });
}

pub(crate) fn data_home() -> io::Result<PathBuf> {
    crystal_sys::dirs::data_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG data directory"))
}

/// The Trash of the disk `path` is on, per the freedesktop.org Trash
/// specification: the home Trash for the disk that holds it; elsewhere
/// `$topdir/.Trash/$uid` when an administrator made a sticky `.Trash`, else
/// `$topdir/.Trash-$uid`. Returns the Trash and the folder `Path=` lines
/// are relative to (`None`: absolute). Never a copy to another disk.
pub(crate) fn trash_for(path: &Path, data_home: &Path) -> io::Result<(PathBuf, Option<PathBuf>)> {
    let home_trash = data_home.join("Trash");
    let parent = fs::canonicalize(path.parent().unwrap_or(Path::new(".")))?;
    let device = fs::device_id(&fs::metadata(&parent)?);
    fs::create_dir_all(&home_trash)?;
    if fs::device_id(&fs::metadata(&home_trash)?) == device {
        return Ok((home_trash, None));
    }
    // The top of the mount: the highest folder still on that disk.
    let mut top = parent.as_path();
    while let Some(up) = top.parent()
        && fs::metadata(up).is_ok_and(|meta| fs::device_id(&meta) == device)
    {
        top = up;
    }
    let uid = crystal_sys::process::user_id();
    let shared = top.join(".Trash");
    let sticky = fs::symlink_metadata(&shared)
        .is_ok_and(|meta| meta.is_dir() && fs::mode_bits(&meta) & 0o1000 != 0);
    let mut candidates = Vec::new();
    if sticky {
        candidates.push(shared.join(uid.to_string()));
    }
    candidates.push(top.join(format!(".Trash-{uid}")));
    let mut last = io::Error::new(
        io::ErrorKind::PermissionDenied,
        "This disk has no Trash. Use Delete forever instead.",
    );
    for trash in candidates {
        match own_trash_dir(&trash, uid) {
            Ok(()) => return Ok((trash, Some(top.to_path_buf()))),
            Err(error) if error.kind() == io::ErrorKind::ReadOnlyFilesystem => last = error,
            Err(_) => {}
        }
    }
    Err(last)
}

/// Makes `trash` (and its `files` and `info`) if missing, and checks it is a
/// real folder of `uid`'s, not a link someone else planted.
fn own_trash_dir(trash: &Path, uid: u32) -> io::Result<()> {
    match fs::create_private_dir(trash) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let meta = fs::symlink_metadata(trash)?;
    if !meta.is_dir() || fs::owner_id(&meta) != uid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    for part in ["files", "info"] {
        match fs::create_private_dir(&trash.join(part)) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// The `files` folders of the Trashes on other mounted disks, for the
/// Trash view and Empty Trash. Only disks (`/dev/…` sources) are looked at,
/// never network or FUSE mounts, which can hang.
pub(crate) fn other_trashes(data_home: &Path) -> Vec<PathBuf> {
    const MAX_TRASHES: usize = 32;
    let home_device = fs::metadata(data_home)
        .map(|meta| fs::device_id(&meta))
        .ok();
    let uid = crystal_sys::process::user_id();
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut found = Vec::new();
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let (Some(point), Some(source)) = (before.split(' ').nth(4), after.split(' ').nth(1))
        else {
            continue;
        };
        if !source.starts_with("/dev/") {
            continue;
        }
        let top = PathBuf::from(unescape_mount(point));
        if fs::metadata(&top).is_ok_and(|meta| Some(fs::device_id(&meta)) == home_device) {
            continue;
        }
        for trash in [
            top.join(".Trash").join(uid.to_string()),
            top.join(format!(".Trash-{uid}")),
        ] {
            let files = trash.join("files");
            if fs::symlink_metadata(&trash)
                .is_ok_and(|meta| meta.is_dir() && fs::owner_id(&meta) == uid)
                && files.is_dir()
                && !found.contains(&files)
                && found.len() < MAX_TRASHES
            {
                found.push(files);
            }
        }
    }
    found
}

/// Undoes mountinfo's octal escapes (`\040` for a space).
fn unescape_mount(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\'
            && let Some(code) = field
                .get(at + 1..at + 4)
                .and_then(|digits| u8::from_str_radix(digits, 8).ok())
        {
            out.push(code);
            at += 4;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `path` is an item in some Trash's `files` folder.
pub(crate) fn is_trashed(path: &Path) -> bool {
    trash_of(path).is_some()
}

/// The Trash folder holding the trashed item `path`, and the folder its
/// relative `Path=` lines start from.
fn trash_of(path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let files = path.parent()?;
    if files.file_name()? != "files" {
        return None;
    }
    let trash = files.parent()?;
    let name = trash.file_name()?.to_str()?;
    let uid = crystal_sys::process::user_id().to_string();
    if name == "Trash" {
        Some((trash.to_path_buf(), None))
    } else if name == format!(".Trash-{uid}") {
        Some((trash.to_path_buf(), trash.parent().map(Path::to_path_buf)))
    } else if name == uid && trash.parent()?.file_name()? == ".Trash" {
        Some((
            trash.to_path_buf(),
            trash.parent()?.parent().map(Path::to_path_buf),
        ))
    } else {
        None
    }
}

pub(crate) fn move_to_trash_at(path: &Path, data_home: &Path, tick: Tick<'_>) -> io::Result<()> {
    let (trash, top) = trash_for(path, data_home)?;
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
    // On another disk the path is relative to its top, so it still
    // restores when the disk is mounted somewhere else.
    let recorded = top
        .as_deref()
        .and_then(|top| absolute.strip_prefix(top).ok())
        .unwrap_or(&absolute);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let contents = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(recorded),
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
    if let Err(error) = move_path(path, &destination, tick) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename_noreplace(&temporary, &info_path) {
        let _ = move_path(&destination, path, &mut |_| Ok(()));
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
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

pub(crate) fn trash_info(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mut info = name.to_os_string();
    info.push(".trashinfo");
    let (trash, _) = trash_of(path).ok_or(io::ErrorKind::InvalidInput)?;
    Ok(trash.join("info").join(info))
}

pub(crate) fn original_path(path: &Path) -> io::Result<PathBuf> {
    let (_, top) = trash_of(path).ok_or(io::ErrorKind::InvalidInput)?;
    decode_origin(&fs::read_to_string(trash_info(path)?)?, top.as_deref())
}

/// The `Path=` of a `.trashinfo`; a relative one is under `top` (the
/// disk of a per-disk Trash), and may not climb out of it.
fn decode_origin(info: &str, top: Option<&Path>) -> io::Result<PathBuf> {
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
    if path.is_absolute() {
        return Ok(path);
    }
    match top {
        Some(top)
            if path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))) =>
        {
            Ok(top.join(path))
        }
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

pub fn restore(path: &Path, tick: Tick<'_>) -> io::Result<()> {
    let original = original_path(path)?;
    let parent = original.parent().ok_or(io::ErrorKind::InvalidData)?;
    fs::create_dir_all(parent)?;
    let target = unique_destination(
        parent,
        original.file_name().ok_or(io::ErrorKind::InvalidData)?,
    );
    move_path(path, &target, tick)?;
    fs::remove_file(trash_info(path)?)
}

pub fn delete_forever(path: &Path, tick: Tick<'_>) -> io::Result<()> {
    remove_path(path, tick)?;
    let Ok(info) = trash_info(path) else {
        return Ok(());
    };
    match fs::remove_file(info) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn copy_item(source: &Path, destination: &Path, tick: Tick<'_>) -> io::Result<()> {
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
    copy_tree(source, destination, 0, Keep::Permissions, tick)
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
        move_to_trash_at(&source, &data, &mut |_| Ok(())).unwrap();
        assert_eq!(
            fs::read(data.join("Trash/files/hello world.txt")).unwrap(),
            b"payload"
        );
        let info = fs::read_to_string(data.join("Trash/info/hello world.txt.trashinfo")).unwrap();
        assert!(info.contains("hello%20world.txt"));
        assert!(info.contains("DeletionDate=20"));
        assert_eq!(decode_origin(&info, None).unwrap(), source);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn trash_on_another_disk_stays_on_that_disk() {
        // Needs two filesystems: the data home on /dev/shm, the file in the
        // temporary folder.
        let data =
            std::path::PathBuf::from(format!("/dev/shm/lattice-trash-{}", std::process::id()));
        let source_dir =
            std::env::temp_dir().join(format!("lattice-xdev-trash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&source_dir);
        if fs::create_dir_all(&data).is_err() || fs::create_dir_all(&source_dir).is_err() {
            return;
        }
        let device = |path: &Path| fs::device_id(&fs::metadata(path).unwrap());
        if device(&data) == device(&source_dir) {
            let _ = fs::remove_dir_all(&data);
            let _ = fs::remove_dir_all(&source_dir);
            return;
        }
        let (trash, top) = trash_for(&source_dir.join("x"), &data).unwrap();
        let top = top.unwrap();
        assert_eq!(device(&trash), device(&source_dir));
        assert!(trash.starts_with(&top));
        let source = source_dir.join("far away.txt");
        fs::write(&source, b"payload").unwrap();
        move_to_trash_at(&source, &data, &mut |_| Ok(())).unwrap();
        let trashed = trash.join("files/far away.txt");
        assert_eq!(fs::read(&trashed).unwrap(), b"payload");
        assert!(is_trashed(&trashed));
        // Recorded relative to the disk's top, and restored from there.
        let info = fs::read_to_string(trash_info(&trashed).unwrap()).unwrap();
        assert!(!info.contains(&format!("Path={}", top.display())), "{info}");
        assert_eq!(original_path(&trashed).unwrap(), source);
        restore(&trashed, &mut |_| Ok(())).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"payload");
        // A relative path may not climb out of the disk.
        assert!(decode_origin("Path=../etc/passwd\n", Some(&top)).is_err());
        // Only what is empty goes: the Trash may have been there before.
        for dir in [trash.join("files"), trash.join("info"), trash] {
            let _ = std::fs::remove_dir(dir);
        }
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&source_dir);
    }

    #[test]
    fn reads_mountinfo_escapes() {
        assert_eq!(
            unescape_mount("/run/media/ada/MY\\040DISK"),
            "/run/media/ada/MY DISK"
        );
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
        copy_item(&source, &first, &mut |_| Ok(())).unwrap();
        let second = unique_destination(&destination, source.file_name().unwrap());
        copy_item(&source, &second, &mut |_| Ok(())).unwrap();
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
        copy_item(&source, &copy, &mut |_| Ok(())).unwrap();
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
        copy_item(&link, &source.join("src/to-src"), &mut |_| Ok(())).unwrap();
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
        copy_item(&source, &copy, &mut |_| Ok(())).unwrap();
        for (name, (mode, modified)) in paths.iter().zip(&before) {
            let copied = attributes(&copy.join(name));
            assert_eq!(&copied.0, mode, "{name}");
            assert_ne!(&copied.1, modified, "{name}");
        }

        let moved = root.join("moved");
        move_by_copying(&source, &moved, &root, &mut |_| Ok(())).unwrap();
        assert!(fs::symlink_metadata(&source).is_err());
        assert_eq!(paths.map(|name| attributes(&moved.join(name))), before);
        assert_eq!(fs::read(moved.join("sealed/note")).unwrap(), b"note");
        assert_eq!(
            fs::read_link(moved.join("link")).unwrap(),
            Path::new("run.sh")
        );
        let file = root.join("file");
        let was = attributes(&moved.join("run.sh"));
        move_by_copying(&moved.join("run.sh"), &file, &root, &mut |_| Ok(())).unwrap();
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
        assert!(move_by_copying(&source, &moved, &root, &mut |_| Ok(())).is_err());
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
        move_path(&source, &moved, &mut |_| Ok(())).unwrap();
        assert!(fs::symlink_metadata(&source).is_err());
        assert_eq!(fs::read(moved.join("payload")).unwrap(), b"moved");
        assert!(move_path(&moved, &moved.join("inside/again"), &mut |_| Ok(())).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
