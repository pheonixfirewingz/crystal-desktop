//! Administrator actions and background work shared by Refract's pages.
//!
//! Privileged changes run `pkexec` on Crystal's root helper
//! (`crystal-admin`, see [`HELPER`]). Polkit asks the shell's agent to
//! authenticate an administrator, so Refract never handles that password.
//! Each job runs on its own short-lived thread, wakes the UI through a
//! [`Waker`], and reaps every child it starts.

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

/// Crystal's root helper; `session/org.crystal.admin.policy` names it.
pub const HELPER: &str = "/usr/lib/crystal/crystal-admin";

/// Whether administrator changes can run: a trusted `pkexec` and a
/// root-owned helper (installed by `session/install.sh --system`).
pub fn can_elevate() -> bool {
    resolve_trusted_binary("pkexec").is_some() && is_trusted_executable(Path::new(HELPER))
}

/// Why an administrator change cannot run here.
pub const NO_HELPER: &str =
    "Administrator changes need Crystal installed system-wide (session/install.sh --system)";

/// How an administrator command ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The authentication dialog was dismissed.
    Cancelled,
    Failed(String),
}

impl Outcome {
    /// pkexec exits 126 when the dialog is dismissed and 127 when it cannot
    /// authorize at all; the helper itself exits 1 or 2.
    pub fn from_exit(code: i32, stderr: &str) -> Self {
        let last = stderr
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or_default();
        match code {
            0 => Self::Done,
            126 => Self::Cancelled,
            127 if last.to_lowercase().contains("not authorized") => {
                Self::Failed("Your account is not allowed to administer this computer.".into())
            }
            127 => Self::Failed("No administrator could be asked to approve this.".into()),
            _ if last.is_empty() => Self::Failed("The command failed".into()),
            _ => Self::Failed(last.chars().take(200).collect()),
        }
    }
}

/// `pkexec HELPER action args…`, with the environment cleared. pkexec's own
/// text agent is disabled: on a pseudoterminal it would otherwise read a
/// password meant for the helper's program.
pub fn elevated(action: &str, args: &[&str]) -> io::Result<Command> {
    if !can_elevate() {
        return Err(io::Error::new(io::ErrorKind::NotFound, NO_HELPER));
    }
    let pkexec = resolve_trusted_binary("pkexec")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "pkexec is not installed"))?;
    let mut command = Command::new(pkexec);
    command
        .args(["--disable-internal-agent", HELPER, action])
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LC_ALL", "C");
    Ok(command)
}

/// Runs a helper action as root after Polkit approves it. `input` becomes the
/// helper's stdin (a password it needs, never the administrator's).
pub fn elevate(action: &str, args: &[&str], input: Option<&SecretString>) -> io::Result<Outcome> {
    if input.is_some_and(|input| input.as_str().contains(['\n', '\r', '\0'])) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The password contains a line break",
        ));
    }
    let mut command = elevated(action, args)?;
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = crystal_sys::process::spawn(&mut command)?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let mut feed = Vec::with_capacity(input.as_str().len() + 1);
        feed.extend_from_slice(input.as_str().as_bytes());
        feed.push(b'\n');
        // pkexec closes stdin when authorization fails; that is not an error.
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
    crystal_ui::task::converse(&path, args, complaints, answer).map_err(|error| error.to_string())
}

/// [`converse`] with a helper action run as root through pkexec.
pub fn converse_elevated<'a>(
    action: &str,
    args: &[&str],
    complaints: &[&str],
    answer: impl FnMut(&str) -> Reply<'a>,
) -> Result<Conversation, String> {
    if !can_elevate() {
        return Err(NO_HELPER.into());
    }
    let mut full = vec!["--disable-internal-agent", HELPER, action];
    full.extend_from_slice(args);
    converse("pkexec", &full, complaints, answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_command_outcomes() {
        assert_eq!(Outcome::from_exit(0, ""), Outcome::Done);
        assert_eq!(
            Outcome::from_exit(
                126,
                "Error executing command as another user: Request dismissed\n"
            ),
            Outcome::Cancelled
        );
        assert_eq!(
            Outcome::from_exit(
                127,
                "Error executing command as another user: Not authorized\n"
            ),
            Outcome::Failed("Your account is not allowed to administer this computer.".into())
        );
        assert_eq!(
            Outcome::from_exit(1, "bob already exists\n"),
            Outcome::Failed("bob already exists".into())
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
