//! Administrator actions and background work shared by Refract's pages.
//!
//! Privileged commands run only from root-owned, non-writable system
//! directories, through the trusted `sudo` with the password on stdin
//! (`sudo -S -k`). Until Crystal has a Polkit agent this is how Refract asks
//! for an administrator. Each job runs on its own short-lived thread, wakes
//! the UI through a [`Waker`], and reaps every child it starts.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TRUSTED_BIN_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Most stderr kept from a command, enough for its error message.
const MAX_STDERR: usize = 16 * 1024;

/// A password buffer that overwrites its memory with zeroes when dropped and
/// never formats its contents in `Debug`.
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString([redacted])")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.iter_mut().for_each(|byte| *byte = 0);
        std::hint::black_box(&bytes);
    }
}

/// Resolves a privileged executable strictly from root-owned, non-writable
/// system binary directories so a user-controlled `$PATH` cannot hijack
/// `sudo`, `pkexec`, or the tools they run.
pub fn resolve_trusted_binary(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    TRUSTED_BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| is_trusted_executable(candidate))
}

pub(crate) fn is_trusted_executable(path: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&canonical) else {
        return false;
    };
    if !meta.is_file() || !crystal_sys::fs::is_executable(&meta) {
        return false;
    }
    // The binary and its directory: a writable directory lets anyone swap
    // the file.
    canonical
        .parent()
        .and_then(|parent| std::fs::metadata(parent).ok())
        .is_some_and(|parent| {
            crystal_sys::fs::is_root_owned_and_protected(&meta)
                && crystal_sys::fs::is_root_owned_and_protected(&parent)
        })
}

/// Returns `true` when a trusted, root-owned `sudo` binary is available.
pub fn has_sudo() -> bool {
    resolve_trusted_binary("sudo").is_some()
}

pub fn is_sudo_auth_error(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    !lower.contains("sudoers")
        && (lower.contains("incorrect password")
            || lower.contains("sorry, try again")
            || lower.contains("a password is required")
            || lower.contains("no password was provided")
            || lower.contains("authentication failure"))
}

/// How an administrator command ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The password was wrong or missing: ask again.
    BadPassword,
    /// The user may not use `sudo` at all.
    NotAdmin,
    Failed(String),
}

impl Outcome {
    fn from_exit(code: i32, stderr: &str) -> Self {
        if code == 0 {
            Self::Done
        } else if is_sudo_auth_error(stderr) {
            Self::BadPassword
        } else if stderr.to_lowercase().contains("sudoers") {
            Self::NotAdmin
        } else {
            let message = stderr
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .unwrap_or("The command failed")
                .trim_start_matches("sudo: ");
            Self::Failed(message.chars().take(200).collect())
        }
    }
}

/// Runs `program` (a trusted system binary) as root through `sudo -S`.
/// `password` is the first stdin line; `input` follows it for the command
/// itself (for example `chpasswd`'s `user:password` line).
pub fn sudo(
    program: &str,
    args: &[&str],
    password: &SecretString,
    input: Option<&SecretString>,
) -> io::Result<Outcome> {
    if password.as_str().contains(['\n', '\r'])
        || input.is_some_and(|input| input.as_str().contains('\0'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The password contains a line break",
        ));
    }
    let sudo = resolve_trusted_binary("sudo")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "sudo is not installed"))?;
    let target = resolve_trusted_binary(program).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{program} is not installed"),
        )
    })?;
    let mut command = Command::new(sudo);
    command
        .args(["-S", "-k", "-p", "", "--"])
        .arg(target)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = crystal_sys::process::spawn(&mut command)?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut feed = Vec::with_capacity(password.as_str().len() + 2);
        feed.extend_from_slice(password.as_str().as_bytes());
        feed.push(b'\n');
        if let Some(input) = input {
            feed.extend_from_slice(input.as_str().as_bytes());
            if !input.as_str().ends_with('\n') {
                feed.push(b'\n');
            }
        }
        // A command that exits early closes its stdin; that is not an error.
        let _ = stdin.write_all(&feed);
        feed.iter_mut().for_each(|byte| *byte = 0);
        std::hint::black_box(&feed);
    }
    let mut stderr = String::new();
    if let Some(pipe) = child.stderr.take() {
        let _ = pipe.take(MAX_STDERR as u64).read_to_string(&mut stderr);
    }
    let status = child.wait()?;
    Ok(Outcome::from_exit(status.code().unwrap_or(-1), &stderr))
}

/// Runs an unprivileged command and returns its exit code, stdout, and the
/// last line of stderr.
pub fn run(program: &str, args: &[&str]) -> io::Result<(i32, String, String)> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = crystal_sys::process::spawn(&mut command)?.wait_with_output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    Ok((
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        last,
    ))
}

pub use crystal_ui::task::{Conversation, Reply, Task};

/// Runs a trusted system program on a pseudoterminal and answers its
/// prompts; see [`crystal_ui::task::converse`].
pub fn converse<'a>(
    program: &str,
    args: &[&str],
    complaints: &[&str],
    answer: impl FnMut(&str) -> Reply<'a>,
) -> Result<Conversation, String> {
    let path = resolve_trusted_binary(program).ok_or(format!("{program} is not installed"))?;
    crystal_ui::task::converse(&path, args, complaints, answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_command_outcomes() {
        assert_eq!(Outcome::from_exit(0, ""), Outcome::Done);
        assert_eq!(
            Outcome::from_exit(1, "Sorry, try again.\nsudo: 1 incorrect password attempt\n"),
            Outcome::BadPassword
        );
        assert_eq!(
            Outcome::from_exit(1, "alice is not in the sudoers file.\n"),
            Outcome::NotAdmin
        );
        assert_eq!(
            Outcome::from_exit(9, "useradd: user 'bob' already exists\n"),
            Outcome::Failed("useradd: user 'bob' already exists".into())
        );
    }

    #[test]
    fn conversations_answer_prompts_and_keep_complaints() {
        let secret = SecretString::new("hunter2".into());
        // `sh` reads one line after its prompt and echoes a verdict.
        let talk = converse(
            "sh",
            &["-c", "printf 'Password: '; read p; [ \"$p\" = hunter2 ] && echo fine || echo 'BAD PASSWORD'; exit 4"],
            &["bad password"],
            |prompt| {
                assert_eq!(prompt, "password:");
                Reply::Send(secret.as_str())
            },
        )
        .unwrap();
        assert_eq!(talk.code, 4);
        assert!(talk.complaint.is_none());
        let wrong = SecretString::new("nope".into());
        let talk = converse(
            "sh",
            &[
                "-c",
                "printf 'Password: '; read p; [ \"$p\" = hunter2 ] || echo 'BAD PASSWORD: no'",
            ],
            &["bad password"],
            |_| Reply::Send(wrong.as_str()),
        )
        .unwrap();
        assert_eq!(talk.complaint.as_deref(), Some("BAD PASSWORD: no"));
    }

    #[test]
    fn untrusted_names_never_resolve() {
        assert!(resolve_trusted_binary("../bin/sh").is_none());
        assert!(resolve_trusted_binary("").is_none());
    }
}
