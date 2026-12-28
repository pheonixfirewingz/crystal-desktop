//! Thumbnails for the grid, following the freedesktop.org Thumbnail
//! Managing Standard so other file managers share the cache.
//!
//! - A thumbnail is looked up in `$XDG_CACHE_HOME/thumbnails/normal` by the
//!   MD5 of the file's URI, and used when its `Thumb::MTime` matches.
//! - Missing ones are made on one background thread, for the files on
//!   screen first and then their neighbours: PNGs are scaled here; everything else goes
//!   through the installed thumbnailers (`/usr/share/thumbnailers`, such as
//!   ffmpegthumbnailer for video, glycin for images, and papers or evince for
//!   PDFs), each given [`THUMBNAILER_TIMEOUT`] before it is killed. Failures
//!   are recorded under `fail/crystal/` so they are not retried.
//! - Thumbnailers parse untrusted files, so they run in a [`Sandbox`]:
//!   under bubblewrap, as GNOME does, with no network, no home, a read-only
//!   `/usr`, the one input file, and an empty writable `/tmp`. Without a
//!   working bubblewrap they get only resource limits, an empty environment
//!   and (where the kernel allows it) no network, and are never given files
//!   from places others put files: Downloads, Trash, other disks, removable
//!   media and network mounts.
//! - Decoded thumbnails stay only for the folder on screen, at most
//!   [`MAX_DECODED`] of them (about 36 KiB each): those on screen and the
//!   nearest around them. Scrolling moves that window; the queue then
//!   holds only its missing thumbnails, and the ones seen longest ago
//!   make room. Leaving the folder frees them and stops the worker.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use crystal_sys::process::Confinement;
use crystal_ui::dnd::file_uri;
use crystal_ui::widgets::Thumbnail;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Decoded thumbnails kept at most; also the window of files around the
/// ones on screen that are thumbnailed ahead.
pub const MAX_DECODED: usize = 128;
/// Pixels of a decoded thumbnail (2× the 48px grid image).
pub const DECODED_PIXELS: u32 = 96;
/// The `normal` cache size.
const NORMAL: u32 = 128;
const THUMBNAILER_TIMEOUT: Duration = Duration::from_secs(10);
/// Files larger than this are not thumbnailed by Crystal itself.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_THUMBNAILERS: usize = 64;
/// Largest thumbnail read back from a thumbnailer.
const MAX_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;
/// Limits for a thumbnailer (and the bubblewrap around it). The address
/// space leaves room for a video decoder's threads.
const LIMITS: Confinement = Confinement {
    memory_bytes: 2 << 30,
    cpu_seconds: 15,
    file_bytes: 64 * 1024 * 1024,
    open_files: 256,
    isolate: false,
};
/// Where the input and output appear inside the bubblewrap sandbox.
const SANDBOX_DIR: &str = "/tmp";
const SANDBOX_OUTPUT: &str = "/tmp/output.png";

// MD5 (RFC 1321), for cache file names only.
pub fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: [u32; 64] =
        std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32);
    let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut message = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_le_bytes());
    for chunk in message.chunks(64) {
        let m: [u32; 16] = std::array::from_fn(|i| {
            u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap())
        });
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let rotated = a
                .wrapping_add(f)
                .wrapping_add(k[i])
                .wrapping_add(m[g])
                .rotate_left(S[i]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(rotated);
        }
        for (value, add) in state.iter_mut().zip([a, b, c, d]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut digest = [0u8; 16];
    for (i, word) in state.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    digest
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn cache_home() -> Option<PathBuf> {
    crystal_sys::dirs::cache_home().map(|cache| cache.join("thumbnails"))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = super::flate::Crc::default();
    crc.update(data);
    crc.value()
}

/// Inserts `tEXt` chunks right after the PNG's `IHDR`.
pub(crate) fn with_text(png: &[u8], texts: &[(&str, &str)]) -> Option<Vec<u8>> {
    // Signature (8) + IHDR chunk (4 + 4 + 13 + 4).
    const AFTER_IHDR: usize = 33;
    if png.len() < AFTER_IHDR || &png[12..16] != b"IHDR" {
        return None;
    }
    let mut out = png[..AFTER_IHDR].to_vec();
    for (key, value) in texts {
        let mut chunk = b"tEXt".to_vec();
        chunk.extend_from_slice(key.as_bytes());
        chunk.push(0);
        chunk.extend_from_slice(value.as_bytes());
        out.extend_from_slice(&((chunk.len() - 4) as u32).to_be_bytes());
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&crc32(&chunk).to_be_bytes());
    }
    out.extend_from_slice(&png[AFTER_IHDR..]);
    Some(out)
}

/// The `tEXt` value for `key` in a PNG, reading only the chunks before the
/// image data.
pub fn png_text(png: &[u8], key: &str) -> Option<String> {
    let mut at = 8;
    while at + 8 <= png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().ok()?) as usize;
        let kind = &png[at + 4..at + 8];
        let data = png.get(at + 8..at + 8 + len)?;
        if kind == b"IDAT" {
            return None;
        }
        if kind == b"tEXt"
            && let Some(split) = data.iter().position(|&b| b == 0)
            && &data[..split] == key.as_bytes()
        {
            return Some(String::from_utf8_lossy(&data[split + 1..]).into_owned());
        }
        at += 12 + len;
    }
    None
}

/// The first 64 KiB of a cached thumbnail: enough for its text chunks.
fn read_head(path: &Path) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut head)
        .ok()?;
    Some(head)
}

/// An installed thumbnailer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnailer {
    exec: String,
    mime_types: Vec<String>,
}

pub fn parse_thumbnailer(text: &str) -> Option<Thumbnailer> {
    let mut in_entry = false;
    let (mut exec, mut try_exec, mut mime) = (None, None, Vec::new());
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Thumbnailer Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(value) = line.strip_prefix("Exec=") {
            exec = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("TryExec=") {
            try_exec = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("MimeType=") {
            mime = value
                .split(';')
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .collect();
        }
    }
    if let Some(program) = try_exec
        && super::files::which(&program).is_none()
    {
        return None;
    }
    Some(Thumbnailer {
        exec: exec?,
        mime_types: mime,
    })
}

fn load_thumbnailers() -> Vec<Thumbnailer> {
    let mut dirs: Vec<PathBuf> = crystal_sys::dirs::data_home().into_iter().collect();
    dirs.extend(crystal_sys::dirs::data_dirs());
    dirs.iter()
        .filter_map(|dir| std::fs::read_dir(dir.join("thumbnailers")).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "thumbnailer"))
        .take(MAX_THUMBNAILERS)
        .filter_map(|entry| parse_thumbnailer(&std::fs::read_to_string(entry.path()).ok()?))
        .collect()
}

/// Extension → MIME type from shared-mime-info's `globs2` simple patterns.
pub fn parse_globs(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut fields = line.splitn(3, ':');
        let (Some(_weight), Some(mime), Some(glob)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let glob = glob.split(':').next().unwrap_or(glob);
        if let Some(ext) = glob.strip_prefix("*.")
            && !ext.contains(['*', '?', '['])
        {
            map.entry(ext.to_ascii_lowercase())
                .or_insert_with(|| mime.to_owned());
        }
    }
    map
}

/// Expands a thumbnailer's `Exec` line (`%i`, `%o`, `%s`, `%u`, `%%`).
pub fn expand_exec(exec: &str, input: &Path, output: &Path, size: u32) -> Vec<String> {
    exec.split_whitespace()
        .map(|word| {
            let mut out = String::new();
            let mut chars = word.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    out.push(c);
                    continue;
                }
                match chars.next() {
                    Some('i') => out.push_str(&input.to_string_lossy()),
                    Some('o') => out.push_str(&output.to_string_lossy()),
                    Some('s') => out.push_str(&size.to_string()),
                    Some('u') => out.push_str(&file_uri(input)),
                    Some('%') => out.push('%'),
                    _ => {}
                }
            }
            out
        })
        .filter(|word| !word.is_empty())
        .collect()
}

fn mtime(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// How installed thumbnailers are run.
#[derive(Debug, PartialEq, Eq)]
enum Sandbox {
    /// bubblewrap, checked to start: each thumbnailer sees a read-only
    /// `/usr`, its own `/proc` and `/dev`, the one input file, and an empty
    /// `/tmp` for the output. No home, no network, no other process.
    Bubblewrap(PathBuf),
    /// No working bubblewrap: an empty environment, [`LIMITS`], no new
    /// privileges, and no network where the kernel allows it. Files from
    /// [`Trust::untrusted`] places are not thumbnailed.
    LimitsOnly,
}

/// The sandbox, found once per process by starting bubblewrap.
fn sandbox(cancel: &AtomicBool, cancel_waker: Option<&Waker>) -> &'static Sandbox {
    static SANDBOX: OnceLock<Sandbox> = OnceLock::new();
    if let Some(found) = SANDBOX.get() {
        return found;
    }
    let found = ["/usr/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .or_else(|| super::files::which("bwrap"))
        .filter(|bwrap| {
            let mut probe = bubblewrap(bwrap);
            probe.args(["--tmpfs", SANDBOX_DIR, "--", "true"]);
            run_command(probe, cancel, cancel_waker)
        })
        .map_or(Sandbox::LimitsOnly, Sandbox::Bubblewrap);
    // A cancelled probe proves nothing; try again next time.
    if cancel.load(Ordering::Relaxed) {
        return &Sandbox::LimitsOnly;
    }
    SANDBOX.get_or_init(|| found)
}

/// A bubblewrap command line up to the per-file binds, like GNOME's
/// thumbnailer script: an empty environment and every namespace new.
fn bubblewrap(bwrap: &Path) -> Command {
    let mut command = Command::new(bwrap);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", SANDBOX_DIR)
        .env("TMPDIR", SANDBOX_DIR)
        .env("GIO_USE_VFS", "local")
        .args(["--unshare-all", "--die-with-parent", "--new-session"])
        .args(["--ro-bind", "/usr", "/usr"]);
    // On merged-/usr systems these are links into /usr.
    for dir in ["/bin", "/sbin", "/lib", "/lib32", "/lib64"] {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(target) = std::fs::read_link(dir) {
                    command.arg("--symlink").arg(target).arg(dir);
                }
            }
            Ok(meta) if meta.is_dir() => {
                command.args(["--ro-bind", dir, dir]);
            }
            _ => {}
        }
    }
    for shared in [
        "/etc/ld.so.cache",
        "/etc/fonts",
        "/etc/alternatives",
        "/etc/localtime",
    ] {
        command.args(["--ro-bind-try", shared, shared]);
    }
    command.args(["--proc", "/proc", "--dev", "/dev"]);
    command
}

/// The places whose files only a sandboxed thumbnailer may read.
#[derive(Default)]
struct Trust {
    home: Option<(PathBuf, u64)>,
    /// Folders under home that others fill: Downloads, Trash.
    untrusted: Vec<PathBuf>,
}

impl Trust {
    fn load() -> Self {
        let Some(home) =
            crystal_sys::dirs::home().and_then(|home| std::fs::canonicalize(home).ok())
        else {
            return Self::default();
        };
        let Ok(meta) = std::fs::metadata(&home) else {
            return Self::default();
        };
        let mut untrusted: Vec<PathBuf> = crystal_ui::userdirs::load(&home)
            .into_iter()
            .filter(|(dir, _)| *dir == crystal_ui::userdirs::UserDir::Downloads)
            .map(|(_, path)| path)
            .chain([home.join("Downloads")])
            .chain(crystal_sys::dirs::data_home().map(|data| data.join("Trash")))
            .chain(crystal_sys::dirs::cache_home())
            .collect();
        for dir in &mut untrusted {
            if let Ok(real) = std::fs::canonicalize(&*dir) {
                *dir = real;
            }
        }
        Self {
            home: Some((home, crystal_sys::fs::device_id(&meta))),
            untrusted,
        }
    }

    /// Whether `path` may hold a file someone else made: anywhere outside
    /// home or on another disk than home (removable media, network and
    /// FUSE mounts), or in Downloads, Trash or the cache.
    fn untrusted(&self, path: &Path) -> bool {
        let Some((home, device)) = &self.home else {
            return true;
        };
        let Ok(real) = std::fs::canonicalize(path) else {
            return true;
        };
        !real.starts_with(home)
            || self.untrusted.iter().any(|dir| real.starts_with(dir))
            || std::fs::metadata(&real)
                .map_or(true, |meta| crystal_sys::fs::device_id(&meta) != *device)
    }
}

/// What the worker needs to run installed thumbnailers.
#[derive(Default)]
struct External {
    thumbnailers: Vec<Thumbnailer>,
    globs: Option<HashMap<String, String>>,
    trust: Option<Trust>,
    /// A private folder emptied around every run: bubblewrap's `/tmp`.
    work: PathBuf,
    /// The last file was not given to a thumbnailer: there is no sandbox
    /// and it comes from an untrusted place.
    skipped: bool,
}

impl External {
    fn load(work: PathBuf) -> Self {
        Self {
            thumbnailers: load_thumbnailers(),
            work,
            ..Self::default()
        }
    }

    /// Runs the thumbnailer for `path`'s type; returns the PNG it made.
    fn run(
        &mut self,
        path: &Path,
        extension: &str,
        cancel: &AtomicBool,
        cancel_waker: Option<&Waker>,
    ) -> Option<Vec<u8>> {
        self.skipped = false;
        let globs = self.globs.get_or_insert_with(|| {
            std::fs::read_to_string("/usr/share/mime/globs2")
                .map(|text| parse_globs(&text))
                .unwrap_or_default()
        });
        let mime = globs.get(extension)?;
        let thumbnailer = self
            .thumbnailers
            .iter()
            .find(|t| t.mime_types.iter().any(|m| m == mime))?;
        let sandbox = sandbox(cancel, cancel_waker);
        if *sandbox == Sandbox::LimitsOnly
            && self.trust.get_or_insert_with(Trust::load).untrusted(path)
        {
            self.skipped = true;
            return None;
        }
        let _ = std::fs::remove_dir_all(&self.work);
        if let Some(parent) = self.work.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crystal_sys::fs::create_private_dir(&self.work).ok()?;
        let output = self.work.join("output.png");
        let (command, limits) = match sandbox {
            Sandbox::Bubblewrap(bwrap) => {
                // The input keeps its extension, which some thumbnailers
                // use to tell the type.
                let suffix: String = extension
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(16)
                    .collect();
                let inside = PathBuf::from(format!("{SANDBOX_DIR}/input.{suffix}"));
                let args = expand_exec(
                    &thumbnailer.exec,
                    &inside,
                    Path::new(SANDBOX_OUTPUT),
                    NORMAL,
                );
                let mut command = bubblewrap(bwrap);
                command
                    .arg("--bind")
                    .arg(&self.work)
                    .arg(SANDBOX_DIR)
                    .arg("--ro-bind")
                    .arg(path)
                    .arg(&inside)
                    .args(["--chdir", SANDBOX_DIR, "--"])
                    .args(args);
                (command, LIMITS)
            }
            Sandbox::LimitsOnly => {
                let args = expand_exec(&thumbnailer.exec, path, &output, NORMAL);
                let (program, rest) = args.split_first()?;
                let mut command = Command::new(program);
                command
                    .args(rest)
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", &self.work)
                    .env("TMPDIR", &self.work)
                    .current_dir(&self.work);
                (
                    command,
                    Confinement {
                        isolate: true,
                        ..LIMITS
                    },
                )
            }
        };
        let made = run_confined(command, limits, cancel, cancel_waker)
            .then(|| {
                // A regular file, never a link the thumbnailer left there.
                let meta = std::fs::symlink_metadata(&output).ok()?;
                (meta.is_file() && meta.len() <= MAX_OUTPUT_BYTES)
                    .then(|| std::fs::read(&output).ok())
                    .flatten()
            })
            .flatten();
        let _ = std::fs::remove_dir_all(&self.work);
        made
    }
}

/// Runs a probe or a thumbnailer; see [`run_confined`].
fn run_command(command: Command, cancel: &AtomicBool, cancel_waker: Option<&Waker>) -> bool {
    run_confined(command, LIMITS, cancel, cancel_waker)
}

/// Runs `command` under `limits`, killing it on cancellation or after
/// [`THUMBNAILER_TIMEOUT`]. Returns whether it succeeded.
fn run_confined(
    mut command: Command,
    limits: Confinement,
    cancel: &AtomicBool,
    cancel_waker: Option<&Waker>,
) -> bool {
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = crystal_sys::process::spawn_confined(&mut command, limits) else {
        return false;
    };
    let Ok(exit) = crystal_sys::process::exit_notifier(&child) else {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    };
    let deadline = Instant::now() + THUMBNAILER_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        let exited = if let Some(waker) = cancel_waker {
            let mut fds = [
                crystal_sys::poll::PollFd::readable(exit.as_fd()),
                crystal_sys::poll::PollFd::readable(waker.as_fd()),
            ];
            let _ = crystal_sys::poll::wait(&mut fds, Some(remaining));
            fds[0].is_ready()
        } else {
            let mut fds = [crystal_sys::poll::PollFd::readable(exit.as_fd())];
            let _ = crystal_sys::poll::wait(&mut fds, Some(remaining));
            fds[0].is_ready()
        };
        if exited {
            return child.wait().is_ok_and(|status| status.success());
        }
        if cancel.load(Ordering::Relaxed) || deadline <= Instant::now() {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
    }
}

struct Shared {
    /// Files still to thumbnail, nearest the screen first. Replaced as the
    /// window moves, so work for files scrolled past is dropped.
    queue: std::collections::VecDeque<PathBuf>,
    done: Vec<(PathBuf, Option<Arc<Thumbnail>>)>,
    /// A worker thread is taking from `queue`.
    running: bool,
}

/// Creates `dir` (inside the thumbnail `cache`) and every directory
/// between them with mode 0700, as the thumbnail spec asks: thumbnails
/// show private pictures and documents. Existing ones are tightened.
fn private_dirs(cache: &Path, dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    for ancestor in dir.ancestors() {
        let _ = crystal_sys::fs::set_mode(ancestor, 0o700);
        if ancestor == cache {
            break;
        }
    }
}

/// Writes a new file only its owner can read (0600).
fn write_private(path: &Path, bytes: &[u8]) -> Option<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut file = crystal_sys::fs::create_private_file(path).ok()?;
    file.write_all(bytes).ok()
}

/// Makes or finds one thumbnail; `None` when there is none to show.
fn thumbnail(
    path: &Path,
    cache: &Path,
    external: &mut External,
    cancel: &AtomicBool,
    cancel_waker: Option<&Waker>,
) -> Option<Arc<Thumbnail>> {
    external.skipped = false;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let uri = file_uri(path);
    let name = format!("{}.png", hex(&md5(uri.as_bytes())));
    let modified = mtime(&meta).to_string();
    let normal = cache.join("normal").join(&name);
    let large = cache.join("large").join(&name);
    for cached in [&normal, &large] {
        if let Some(head) = read_head(cached)
            && png_text(&head, "Thumb::MTime").as_deref() == Some(modified.as_str())
            && let Ok(thumb) = Thumbnail::load_png(cached, DECODED_PIXELS, DECODED_PIXELS)
        {
            return Some(thumb);
        }
    }
    let failed = cache.join("fail/crystal").join(&name);
    if read_head(&failed)
        .is_some_and(|head| png_text(&head, "Thumb::MTime").as_deref() == Some(modified.as_str()))
    {
        return None;
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let texts = [
        ("Thumb::URI", uri.as_str()),
        ("Thumb::MTime", modified.as_str()),
    ];
    private_dirs(cache, &cache.join("normal"));
    let staging = cache
        .join("normal")
        .join(format!(".crystal-{}-{name}", std::process::id()));
    let made = if extension == "png" && meta.len() <= MAX_SOURCE_BYTES {
        crystal_renderer::open_png(path).ok().and_then(|image| {
            let scale =
                (f64::from(NORMAL) / f64::from(image.width.max(image.height).max(1))).min(1.0);
            let width = ((f64::from(image.width) * scale).round() as u32).max(1);
            let height = ((f64::from(image.height) * scale).round() as u32).max(1);
            let pixels = if scale < 1.0 {
                crystal_renderer::downscale_argb_box(
                    &image.pixels,
                    image.width,
                    image.height,
                    width,
                    height,
                )
            } else {
                image.pixels
            };
            let png = crystal_renderer::encode_png(width, height, &pixels).ok()?;
            write_private(&staging, &with_text(&png, &texts)?)
        })
    } else {
        external
            .run(path, &extension, cancel, cancel_waker)
            .and_then(|png| {
                // Ours come first, so they win over any the thumbnailer
                // wrote about its sandboxed copy.
                write_private(&staging, &with_text(&png, &texts)?)
            })
    };
    if made.is_some() && std::fs::rename(&staging, &normal).is_ok() {
        return Thumbnail::load_png(&normal, DECODED_PIXELS, DECODED_PIXELS).ok();
    }
    let _ = std::fs::remove_file(&staging);
    // A skipped file is not a failure: a sandbox installed later may make
    // its thumbnail.
    if !cancel.load(Ordering::Relaxed) && !external.skipped {
        // A 1×1 PNG records the failure for this version of the file.
        private_dirs(cache, &cache.join("fail/crystal"));
        if let Ok(png) = crystal_renderer::encode_png(1, 1, &[0])
            && let Some(png) = with_text(&png, &texts)
        {
            let staging = failed.with_file_name(format!(".crystal-{}-{name}", std::process::id()));
            if write_private(&staging, &png).is_none()
                || std::fs::rename(&staging, &failed).is_err()
            {
                let _ = std::fs::remove_file(&staging);
            }
        }
    }
    None
}

/// Thumbnails for the folder on screen.
pub struct Thumbs {
    folder: PathBuf,
    /// Decoded thumbnails, with when each was last in the window.
    decoded: HashMap<PathBuf, (Arc<Thumbnail>, u64)>,
    /// Files with no thumbnail, so they are not queued again.
    missing: std::collections::HashSet<PathBuf>,
    /// Counts [`Self::show`] calls that moved the window.
    tick: u64,
    /// The files and the range on screen at the last [`Self::show`].
    shown: Option<(usize, std::ops::Range<usize>)>,
    /// Paths in the current window, which are not evicted for others.
    window: std::collections::HashSet<PathBuf>,
    waker: Option<Arc<Waker>>,
    shared: Arc<Mutex<Shared>>,
    cancel: Arc<AtomicBool>,
    cancel_waker: Option<Arc<Waker>>,
}

impl Default for Thumbs {
    fn default() -> Self {
        Self {
            folder: PathBuf::new(),
            decoded: HashMap::new(),
            missing: std::collections::HashSet::default(),
            tick: 0,
            shown: None,
            window: std::collections::HashSet::default(),
            waker: None,
            shared: Arc::new(Mutex::new(Shared {
                queue: std::collections::VecDeque::new(),
                done: Vec::new(),
                running: false,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_waker: None,
        }
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(waker) = &self.cancel_waker {
            waker.wake();
        }
    }
}

/// The order in which files around `shown` (indices into `count` files)
/// get thumbnails: those on screen, then alternately the next below and
/// the next above.
fn window_order(count: usize, shown: std::ops::Range<usize>) -> impl Iterator<Item = usize> {
    let (first, end) = (shown.start.min(count), shown.end.min(count));
    let (mut below, mut above) = (end, first.min(end));
    let around = std::iter::from_fn(move || {
        let next = if below < count && (below - end <= first - above || above == 0) {
            below += 1;
            below - 1
        } else if above > 0 {
            above -= 1;
            above
        } else {
            return None;
        };
        Some(next)
    });
    (first.min(end)..end).chain(around)
}

/// Whether a file might have a thumbnail: images, video, documents.
pub fn wanted(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    matches!(
        extension.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "heic"
            | "heif"
            | "avif"
            | "jxl"
            | "svg"
            | "tif"
            | "tiff"
            | "bmp"
            | "mp4"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "m4v"
            | "ogv"
            | "wmv"
            | "pdf"
            | "epub"
            | "odt"
            | "ods"
            | "odp"
            | "docx"
            | "xlsx"
            | "pptx"
            | "mp3"
            | "flac"
            | "m4a"
            | "ogg"
            | "opus"
    )
}

impl Thumbs {
    /// Shows `folder`, whose files (in the order shown) are `files`, with
    /// `shown` of them on screen. Thumbnails of other folders are dropped
    /// and work for them stops. `changed` says the files are new or
    /// reordered; otherwise nothing is done unless `shown` moved.
    pub fn show<T>(
        &mut self,
        folder: &Path,
        files: &[T],
        path_of: impl Fn(&T) -> &Path,
        shown: std::ops::Range<usize>,
        changed: bool,
    ) {
        if self.folder != folder {
            let mut fresh = Self::default();
            fresh.folder = folder.to_path_buf();
            *self = fresh;
        }
        let key = (files.len(), shown.clone());
        if !changed && self.shown.as_ref() == Some(&key) {
            return;
        }
        self.shown = Some(key);
        self.tick += 1;
        // The window: up to MAX_DECODED files that can have a thumbnail,
        // nearest the screen first.
        let mut window = Vec::new();
        for index in window_order(files.len(), shown) {
            let path = path_of(&files[index]);
            if !wanted(path) {
                continue;
            }
            window.push(path);
            if window.len() == MAX_DECODED {
                break;
            }
        }
        self.window.clear();
        let mut queue = std::collections::VecDeque::new();
        for path in window {
            if let Some((_, seen)) = self.decoded.get_mut(path) {
                *seen = self.tick;
            } else if !self.missing.contains(path) {
                queue.push_back(path.to_path_buf());
            }
            self.window.insert(path.to_path_buf());
        }
        let start = match self.shared.lock() {
            Ok(mut shared) => {
                shared.queue = queue;
                let start = !shared.running && !shared.queue.is_empty();
                shared.running |= start;
                start
            }
            Err(_) => false,
        };
        if start {
            self.start_worker();
        }
    }

    /// Starts the thread that takes from the queue until it is empty.
    fn start_worker(&mut self) {
        let not_running = || {
            if let Ok(mut shared) = self.shared.lock() {
                shared.running = false;
            }
        };
        let Some(cache) = cache_home() else {
            return not_running();
        };
        if self.waker.is_none() {
            self.waker = Waker::new().map(Arc::new).ok();
        }
        if self.cancel_waker.is_none() {
            self.cancel_waker = Waker::new().ok().map(Arc::new);
        }
        let Some(waker) = self.waker.clone() else {
            return not_running();
        };
        let (shared, cancel, cancel_waker) = (
            Arc::clone(&self.shared),
            Arc::clone(&self.cancel),
            self.cancel_waker.clone(),
        );
        let spawned = std::thread::Builder::new()
            .name("lattice-thumbs".into())
            .spawn(move || {
                let work = crystal_sys::dirs::cache_home()
                    .unwrap_or_else(std::env::temp_dir)
                    .join(format!("crystal/thumbnailer-{}", std::process::id()));
                let mut external = External::load(work);
                loop {
                    let next = shared.lock().ok().and_then(|mut shared| {
                        let next = shared.queue.pop_front();
                        if next.is_none() || cancel.load(Ordering::Relaxed) {
                            shared.running = false;
                            return None;
                        }
                        next
                    });
                    let Some(path) = next else {
                        break;
                    };
                    let thumb = thumbnail(
                        &path,
                        &cache,
                        &mut external,
                        &cancel,
                        cancel_waker.as_deref(),
                    );
                    if let Ok(mut shared) = shared.lock() {
                        shared.done.push((path, thumb));
                    }
                    waker.wake();
                }
            });
        if spawned.is_err() {
            not_running();
        }
    }

    /// The worker's waker, once a worker has run in this folder.
    pub(crate) fn as_fd(&self) -> Option<BorrowedFd<'_>> {
        self.waker.as_ref().map(|waker| waker.as_fd())
    }

    /// Takes finished thumbnails; returns whether any arrived.
    pub(crate) fn ready(&mut self) -> bool {
        if let Some(waker) = &self.waker {
            let _ = waker.drain();
        }
        let done = self
            .shared
            .lock()
            .map(|mut shared| std::mem::take(&mut shared.done))
            .unwrap_or_default();
        let mut changed = false;
        for (path, thumb) in done {
            match thumb {
                Some(thumb) => changed |= self.keep(path, thumb),
                None => {
                    self.missing.insert(path);
                }
            }
        }
        changed
    }

    /// Keeps a decoded thumbnail, making room by dropping the one seen
    /// longest ago outside the window. One that finished after the window
    /// moved past it is kept only while there is room.
    fn keep(&mut self, path: PathBuf, thumb: Arc<Thumbnail>) -> bool {
        let in_window = self.window.contains(&path);
        if self.decoded.len() >= MAX_DECODED {
            let oldest = self
                .decoded
                .iter()
                .filter(|(path, _)| !self.window.contains(*path))
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(path, _)| path.clone());
            match oldest {
                Some(oldest) if in_window => {
                    self.decoded.remove(&oldest);
                }
                _ => return false,
            }
        }
        let seen = if in_window { self.tick } else { 0 };
        self.decoded.insert(path, (thumb, seen));
        in_window
    }

    pub(crate) fn get(&self, path: &Path) -> Option<&Arc<Thumbnail>> {
        self.decoded.get(path).map(|(thumb, _)| thumb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_starts_on_screen_and_alternates_around_it() {
        let order: Vec<usize> = window_order(10, 4..6).collect();
        assert_eq!(order, [4, 5, 6, 3, 7, 2, 8, 1, 9, 0]);
        assert_eq!(window_order(3, 0..2).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(window_order(3, 5..9).collect::<Vec<_>>(), [2, 1, 0]);
        assert_eq!(window_order(0, 0..4).count(), 0);
    }

    #[test]
    fn scrolling_keeps_the_window_decoded_and_evicts_the_oldest() {
        let image = crystal_renderer::ArgbImage {
            width: 1,
            height: 1,
            pixels: vec![0xff00_0000],
        };
        let thumb = Arc::new(Thumbnail::from_image(&image, 1, 1));
        let files: Vec<PathBuf> = (0..1000)
            .map(|i| PathBuf::from(format!("/none/f{i}.png")))
            .collect();
        let mut thumbs = Thumbs::default();
        thumbs.folder = PathBuf::from("/none");
        // A worker counted as running keeps the queue for the test to read.
        thumbs.shared.lock().unwrap().running = true;
        let show = |thumbs: &mut Thumbs, shown: std::ops::Range<usize>| {
            thumbs.show(Path::new("/none"), &files, PathBuf::as_path, shown, false);
            let queue: Vec<PathBuf> = thumbs.shared.lock().unwrap().queue.drain(..).collect();
            queue
        };
        let queue = show(&mut thumbs, 0..20);
        assert_eq!(queue.len(), MAX_DECODED);
        assert_eq!(queue[0], files[0]);
        for path in queue {
            assert!(thumbs.keep(path, Arc::clone(&thumb)));
        }
        assert_eq!(thumbs.decoded.len(), MAX_DECODED);
        // Far down: the new window is queued, and each arrival replaces
        // one of the files seen longest ago.
        let queue = show(&mut thumbs, 500..520);
        assert_eq!(queue[0], files[500]);
        for path in queue {
            assert!(thumbs.keep(path, Arc::clone(&thumb)));
        }
        assert_eq!(thumbs.decoded.len(), MAX_DECODED);
        assert!(thumbs.get(&files[510]).is_some());
        assert!(thumbs.get(&files[5]).is_none());
        // A late arrival for a file scrolled past takes no window slot.
        assert!(!thumbs.keep(files[3].clone(), Arc::clone(&thumb)));
        assert!(thumbs.get(&files[3]).is_none());
        // Back near the top: only what was evicted is queued again.
        let queue = show(&mut thumbs, 0..20);
        assert!(queue.contains(&files[0]));
        assert!(!queue.contains(&files[500]));
        // An unchanged screen queues nothing new.
        assert!(show(&mut thumbs, 0..20).is_empty());
    }

    #[test]
    fn md5_matches_rfc_1321() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            hex(&md5(b"The quick brown fox jumps over the lazy dog")),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        // Longer than one block.
        assert_eq!(hex(&md5(&[b'a'; 100])), "36a92cc94a9e0fa21f625f8bfb007adf");
    }

    #[test]
    fn builds_thumbnail_uris_and_names_like_glib() {
        let uri = file_uri(Path::new("/home/jens/photos/me.png"));
        assert_eq!(uri, "file:///home/jens/photos/me.png");
        // The example in the Thumbnail Managing Standard.
        assert_eq!(
            hex(&md5(uri.as_bytes())),
            "c6ee772d9e49320e97ec29a7eb5b1697"
        );
        assert_eq!(file_uri(Path::new("/a b/ü")), "file:///a%20b/%C3%BC");
    }

    #[test]
    fn writes_and_reads_png_text_chunks() {
        let png = crystal_renderer::encode_png(1, 1, &[0xff00_ff00]).unwrap();
        let tagged = with_text(&png, &[("Thumb::MTime", "1700000000")]).unwrap();
        assert_eq!(
            png_text(&tagged, "Thumb::MTime").as_deref(),
            Some("1700000000")
        );
        assert_eq!(png_text(&tagged, "Thumb::URI"), None);
        // Still a valid PNG.
        let image = crystal_renderer::decode_png(std::io::Cursor::new(tagged)).unwrap();
        assert_eq!((image.width, image.height), (1, 1));
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn reads_thumbnailers_and_globs() {
        let thumbnailer = parse_thumbnailer(
            "[Thumbnailer Entry]\nExec=ffmpegthumbnailer -i %i -o %o -s %s -f\n\
             MimeType=video/mp4;video/webm;\n",
        )
        .unwrap();
        assert_eq!(thumbnailer.mime_types, ["video/mp4", "video/webm"]);
        assert!(
            parse_thumbnailer("[Thumbnailer Entry]\nTryExec=/nonexistent/x\nExec=x\n").is_none()
        );
        let args = expand_exec(
            &thumbnailer.exec,
            Path::new("/v/a b.mp4"),
            Path::new("/t/o.png"),
            128,
        );
        assert_eq!(
            args,
            [
                "ffmpegthumbnailer",
                "-i",
                "/v/a b.mp4",
                "-o",
                "/t/o.png",
                "-s",
                "128",
                "-f"
            ]
        );
        let globs =
            parse_globs("80:video/mp4:*.mp4\n50:text/x-readme:README*\n60:video/webm:*.WebM:cs\n");
        assert_eq!(globs.get("mp4").map(String::as_str), Some("video/mp4"));
        assert_eq!(globs.get("webm").map(String::as_str), Some("video/webm"));
        assert_eq!(globs.len(), 2);
    }

    #[test]
    fn makes_and_reuses_png_thumbnails() {
        let root = std::env::temp_dir().join(format!("lattice-thumbs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("photo.png");
        let pixels = vec![0xff33_6699; 400 * 200];
        std::fs::write(
            &source,
            crystal_renderer::encode_png(400, 200, &pixels).unwrap(),
        )
        .unwrap();
        let cache = root.join("cache");
        let cancel = AtomicBool::new(false);
        let thumb = thumbnail(&source, &cache, &mut External::default(), &cancel, None).unwrap();
        assert_eq!((thumb.source_width, thumb.source_height), (128, 64));
        let name = format!("{}.png", hex(&md5(file_uri(&source).as_bytes())));
        assert!(cache.join("normal").join(&name).is_file());
        // A file nothing can thumbnail is remembered as failed.
        let text = root.join("notes.pdf");
        std::fs::write(&text, b"not a pdf").unwrap();
        let mut external = External {
            globs: Some(HashMap::new()),
            ..External::default()
        };
        assert!(thumbnail(&text, &cache, &mut external, &cancel, None).is_none());
        assert!(
            cache
                .join("fail/crystal")
                .read_dir()
                .unwrap()
                .next()
                .is_some()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn thumbnailers_see_only_their_input() {
        let root = std::env::temp_dir().join(format!("lattice-sandbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("picture.xyz");
        std::fs::write(&input, b"input bytes").unwrap();
        let secret = root.join("secret");
        std::fs::write(&secret, b"private").unwrap();
        let cancel = AtomicBool::new(false);
        if !matches!(sandbox(&cancel, None), Sandbox::Bubblewrap(_)) {
            eprintln!("no working bubblewrap; sandbox not tested");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let external = |exec: &str| External {
            thumbnailers: vec![Thumbnailer {
                exec: exec.to_owned(),
                mime_types: vec!["image/x-test".into()],
            }],
            globs: Some(HashMap::from([("xyz".into(), "image/x-test".into())])),
            work: root.join("work"),
            ..External::default()
        };
        // The input is readable and the output comes back.
        let made = external("cp %i %o").run(&input, "xyz", &cancel, None);
        assert_eq!(made.as_deref(), Some(&b"input bytes"[..]));
        // Nothing else of the user's is there, and the work folder goes.
        let exec = format!("cp {} %o", secret.display());
        assert_eq!(external(&exec).run(&input, "xyz", &cancel, None), None);
        assert!(!root.join("work").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn untrusted_places_are_outside_home_downloads_or_other_disks() {
        let root = std::env::temp_dir().join(format!("lattice-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/Downloads")).unwrap();
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        for file in ["home/a.pdf", "home/Downloads/b.pdf", "elsewhere/c.pdf"] {
            std::fs::write(root.join(file), b"").unwrap();
        }
        let home = std::fs::canonicalize(root.join("home")).unwrap();
        let device = crystal_sys::fs::device_id(&std::fs::metadata(&home).unwrap());
        let trust = Trust {
            untrusted: vec![home.join("Downloads")],
            home: Some((home, device)),
        };
        assert!(!trust.untrusted(&root.join("home/a.pdf")));
        assert!(trust.untrusted(&root.join("home/Downloads/b.pdf")));
        assert!(trust.untrusted(&root.join("elsewhere/c.pdf")));
        // A link into Downloads is followed.
        crystal_sys::fs::symlink(&root.join("home/Downloads"), &root.join("home/link")).unwrap();
        assert!(trust.untrusted(&root.join("home/link/b.pdf")));
        assert!(Trust::default().untrusted(&root.join("home/a.pdf")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancels_running_thumbnailer_immediately() {
        let cancel = Arc::new(AtomicBool::new(false));
        let waker = Arc::new(Waker::new().unwrap());
        let (c_bg, w_bg) = (Arc::clone(&cancel), Arc::clone(&waker));
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            c_bg.store(true, Ordering::Relaxed);
            w_bg.wake();
        });
        let started = Instant::now();
        let mut sleep = Command::new("sleep");
        sleep.arg("10");
        let ok = run_command(sleep, &cancel, Some(waker.as_ref()));
        trigger.join().unwrap();
        assert!(!ok);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn thumbnails_are_private() {
        let root = std::env::temp_dir().join(format!("lattice-thumb-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cache = root.join("thumbnails");
        private_dirs(&cache, &cache.join("fail/crystal"));
        write_private(&cache.join("fail/crystal/x.png"), b"x").unwrap();
        let mode = |p: &Path| crystal_sys::fs::mode_bits(&std::fs::metadata(p).unwrap()) & 0o777;
        assert_eq!(mode(&cache), 0o700);
        assert_eq!(mode(&cache.join("fail")), 0o700);
        assert_eq!(mode(&cache.join("fail/crystal")), 0o700);
        assert_eq!(mode(&cache.join("fail/crystal/x.png")), 0o600);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
