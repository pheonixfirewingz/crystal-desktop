//! Running program files. A runner decides how a file starts: configured
//! runners (`config.json` `runners`, for example Wine for Windows `.exe`
//! files) match by extension and are tried first, then the built-ins: an
//! AppImage, and a native ELF executable whose execute bit is set.
//!
//! Runners that ask first (AppImages, and configured runners unless they
//! set `"confirm": false`) remember each confirmed file in
//! `$XDG_DATA_HOME/crystal/trusted-apps`. Replacing or editing the file
//! asks again.

use crystal_config::{Config, RunnerSpec};
use crystal_sys::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

/// Confirmed files remembered; the oldest drop out first.
const MAX_TRUSTED: usize = 256;

/// How a program file starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runner<'a> {
    /// A native executable, run directly.
    Native,
    /// A self-contained AppImage, run directly after its execute bit is set.
    AppImage,
    /// A configured runner.
    Custom(&'a RunnerSpec),
}

impl Runner<'_> {
    /// The name shown in the first-run question.
    pub fn name(&self) -> &str {
        match self {
            Self::Native => "Native",
            Self::AppImage => "AppImage",
            Self::Custom(spec) => &spec.name,
        }
    }

    pub fn confirms(&self) -> bool {
        match self {
            Self::Native => false,
            Self::AppImage => true,
            Self::Custom(spec) => spec.confirm,
        }
    }

    /// The command that runs `path`, started in the file's folder. A file
    /// run directly gets an execute bit first if it lacks one.
    pub fn command(&self, path: &Path) -> io::Result<Command> {
        let mut command = match self {
            Self::Native | Self::AppImage => {
                if !fs::is_executable(&fs::metadata(path)?) {
                    fs::set_executable(path)?;
                }
                Command::new(path)
            }
            Self::Custom(spec) => {
                let (program, arguments) = spec
                    .command
                    .split_first()
                    .ok_or(io::ErrorKind::InvalidInput)?;
                let mut command = Command::new(program);
                let mut placed = false;
                for argument in arguments {
                    if argument == "%f" {
                        command.arg(path);
                        placed = true;
                    } else {
                        command.arg(argument);
                    }
                }
                if !placed {
                    command.arg(path);
                }
                command
            }
        };
        if let Some(folder) = path.parent() {
            command.current_dir(folder);
        }
        Ok(command)
    }
}

/// The runner for `path`, or `None` when it is not a program. Only regular
/// files are read, so a FIFO never blocks the caller.
pub fn find<'a>(config: &'a Config, path: &Path) -> Option<Runner<'a>> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        let ext = ext.to_ascii_lowercase();
        if let Some(spec) = config
            .runners
            .iter()
            .find(|spec| spec.extensions.contains(&ext))
        {
            return Some(Runner::Custom(spec));
        }
    }
    let mut header = [0; 10];
    fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    if header[..4] != *b"\x7fELF" {
        return None;
    }
    // AppImage types 1 and 2 put "AI" and the type in the ELF padding.
    let named = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("appimage"));
    if named || header[8..10] == *b"AI" {
        Some(Runner::AppImage)
    } else {
        fs::is_executable(&metadata).then_some(Runner::Native)
    }
}

/// What opening a program file needs.
pub enum Launch {
    Ready(Command),
    /// Ask first, naming the runner; then call [`confirm`].
    Confirm(String),
}

/// Prepares `path` to run, or returns `None` when it is not a program.
pub fn prepare(config: &Config, path: &Path) -> io::Result<Option<Launch>> {
    prepare_with(config, path, &trust_store()?)
}

fn prepare_with(config: &Config, path: &Path, store: &Path) -> io::Result<Option<Launch>> {
    let Some(runner) = find(config, path) else {
        return Ok(None);
    };
    if runner.confirms() && !is_trusted(store, path) {
        return Ok(Some(Launch::Confirm(runner.name().to_owned())));
    }
    runner
        .command(path)
        .map(|command| Some(Launch::Ready(command)))
}

/// Remembers `path` as confirmed and returns its command.
pub fn confirm(config: &Config, path: &Path) -> io::Result<Command> {
    let runner = find(config, path).ok_or(io::ErrorKind::InvalidInput)?;
    trust(&trust_store()?, path)?;
    runner.command(path)
}

fn trust_store() -> io::Result<PathBuf> {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG data directory"))?;
    Ok(data_home.join("crystal/trusted-apps"))
}

/// One store line: size, modification time, and path. Paths that cannot be
/// written on one line are never remembered.
fn trust_key(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    let path = fs::canonicalize(path).ok()?;
    let path = path.to_str().filter(|path| !path.contains('\n'))?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}\t{modified}\t{path}", metadata.len()))
}

fn is_trusted(store: &Path, path: &Path) -> bool {
    let Some(key) = trust_key(path) else {
        return false;
    };
    fs::read_to_string(store).is_ok_and(|text| text.lines().any(|line| line == key))
}

/// Records `path`, replacing any older record for the same path.
fn trust(store: &Path, path: &Path) -> io::Result<()> {
    let Some(key) = trust_key(path) else {
        return Ok(());
    };
    // Sizes and times hold no tabs, so everything after the second is the path.
    let path = key.splitn(3, '\t').nth(2);
    let text = match fs::read_to_string(store) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|line| line.splitn(3, '\t').nth(2) != path)
        .collect();
    lines.push(&key);
    let skip = lines.len().saturating_sub(MAX_TRUSTED);
    let mut out = String::new();
    for line in &lines[skip..] {
        out.push_str(line);
        out.push('\n');
    }
    if let Some(parent) = store.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = store.with_extension("tmp");
    fs::write(&temporary, out)?;
    fs::rename(&temporary, store)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ELF: &[u8] = b"\x7fELF\x02\x01\x01\0\0\0\0\0";

    #[test]
    fn finds_runners_and_remembers_confirmed_files() {
        let root = std::env::temp_dir().join(format!("crystal-ui-runner-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let tool = root.join("tool");
        let image = root.join("App.AppImage");
        let marked = root.join("app");
        let setup = root.join("Setup.EXE");
        let text = root.join("notes.txt");
        fs::write(&tool, ELF).unwrap();
        fs::write(&image, ELF).unwrap();
        fs::write(&marked, b"\x7fELF\x02\x01\x01\0AI\x02\0").unwrap();
        fs::write(&setup, b"MZ").unwrap();
        fs::write(&text, b"\x7fEL").unwrap();
        let mut config = Config::default();
        let kind = |config: &Config, path: &Path| find(config, path).map(|r| r.name().to_owned());
        assert_eq!(kind(&config, &tool), None, "no execute bit");
        fs::set_executable(&tool).unwrap();
        assert_eq!(kind(&config, &tool).as_deref(), Some("Native"));
        assert_eq!(kind(&config, &image).as_deref(), Some("AppImage"));
        assert_eq!(kind(&config, &marked).as_deref(), Some("AppImage"));
        assert_eq!(kind(&config, &setup), None);
        assert_eq!(kind(&config, &text), None);
        assert_eq!(kind(&config, &root), None);
        config.runners.push(RunnerSpec {
            name: "Wine".into(),
            extensions: vec!["exe".into()],
            command: vec!["wine".into(), "start".into(), "%f".into(), "--x".into()],
            confirm: false,
        });
        let wine = find(&config, &setup).unwrap();
        assert_eq!(wine.name(), "Wine");
        let command = wine.command(&setup).unwrap();
        assert_eq!(command.get_program(), "wine");
        let arguments: Vec<_> = command.get_args().collect();
        let os = std::ffi::OsStr::new;
        assert_eq!(arguments, [os("start"), setup.as_os_str(), os("--x")]);
        assert_eq!(command.get_current_dir(), Some(root.as_path()));

        let store = root.join("state/trusted-apps");
        assert!(matches!(
            prepare_with(&config, &image, &store).unwrap(),
            Some(Launch::Confirm(name)) if name == "AppImage"
        ));
        assert!(matches!(
            prepare_with(&config, &tool, &store).unwrap(),
            Some(Launch::Ready(_))
        ));
        assert!(prepare_with(&config, &text, &store).unwrap().is_none());
        trust(&store, &image).unwrap();
        trust(&store, &marked).unwrap();
        trust(&store, &image).unwrap();
        assert_eq!(fs::read_to_string(&store).unwrap().lines().count(), 2);
        assert!(matches!(
            prepare_with(&config, &image, &store).unwrap(),
            Some(Launch::Ready(_))
        ));
        assert!(fs::is_executable(&fs::metadata(&image).unwrap()));
        assert!(is_trusted(&store, &image), "chmod keeps the record");
        fs::write(&image, [ELF, b"changed"].concat()).unwrap();
        assert!(!is_trusted(&store, &image));
        fs::remove_dir_all(&root).unwrap();
    }
}
