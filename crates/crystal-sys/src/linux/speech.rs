//! Speech output: speech-dispatcher's SSIP socket, or espeak-ng.

use crate::net::UnixStream;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Where speech-dispatcher listens for the user: its default socket under
/// the runtime directory (`SPEECHD_ADDRESS` is not followed, so the
/// environment cannot point the reader at another listener).
pub fn dispatcher_socket(runtime_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = runtime_dir?;
    dir.is_absolute()
        .then(|| dir.join("speech-dispatcher").join("speechd.sock"))
}

pub fn connect_dispatcher() -> io::Result<UnixStream> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let path = dispatcher_socket(runtime.as_deref())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    UnixStream::connect(path)
}

pub fn start_dispatcher() -> io::Result<Child> {
    let mut command = Command::new("speech-dispatcher");
    command
        .arg("--spawn")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    super::process::spawn(&mut command)
}

pub fn start_synthesizer(rate: i32, language: Option<&str>) -> io::Result<Child> {
    // espeak-ng speaks 80–450 words a minute; 175 is its default.
    let words_per_minute = 175 + rate.clamp(-100, 100) * 3 / 2;
    let mut command = Command::new("espeak-ng");
    command
        .arg("--stdin")
        .arg("-s")
        .arg(words_per_minute.to_string());
    if let Some(language) = language.filter(|language| is_voice_name(language)) {
        command.arg("-v").arg(language);
    }
    // No text argument: espeak-ng reads the text from standard input, so
    // untrusted text never becomes an argument or an option.
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    super::process::spawn(&mut command)
}

/// An espeak-ng voice name such as `en`, `en-gb`, `pt-br`, or `en+f3` (a
/// variant after `+`).
fn is_voice_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 16
        && !name.starts_with(['-', '+'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dispatcher_socket_lives_under_an_absolute_runtime_directory() {
        assert_eq!(
            dispatcher_socket(Some(Path::new("/run/user/1000"))),
            Some(PathBuf::from(
                "/run/user/1000/speech-dispatcher/speechd.sock"
            ))
        );
        assert_eq!(dispatcher_socket(Some(Path::new("relative"))), None);
        assert_eq!(dispatcher_socket(None), None);
    }

    #[test]
    fn voice_names_cannot_become_options() {
        assert!(is_voice_name("en-gb"));
        assert!(is_voice_name("en-gb+f3"));
        assert!(!is_voice_name("+f3"));
        assert!(!is_voice_name("-w"));
        assert!(!is_voice_name("en gb"));
        assert!(!is_voice_name(""));
        assert!(!is_voice_name("../voices"));
    }
}
