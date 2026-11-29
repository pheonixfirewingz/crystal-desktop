//! Background work for apps: a [`Task`] runs one job on a short-lived
//! thread and wakes the event loop through a [`Waker`] when it is done, and
//! [`converse`] answers an interactive program's prompts (passwords) on a
//! pseudoterminal. Neither polls.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long an interactive command may take before it is abandoned.
const CONVERSE_TIMEOUT: Duration = Duration::from_secs(60);

/// What to type at a prompt.
pub enum Reply<'a> {
    Send(&'a str),
    /// Give up, with the reason shown to the user.
    Stop(String),
}

/// How an interactive command ended.
pub struct Conversation {
    pub code: i32,
    /// The first output line naming one of the complaints, or the reason a
    /// [`Reply::Stop`] gave.
    pub complaint: Option<String>,
}

/// Runs a trusted system program on a pseudoterminal and answers each of
/// its prompts (output ending in `:`) with `answer`, which sees the prompt
/// in lowercase. Output lines containing a `complaints` pattern are kept,
/// and the next prompt after one ends the conversation. Secrets are written
/// straight to the terminal and the transcript is dropped afterwards.
pub fn converse<'a>(
    program: &Path,
    args: &[&str],
    complaints: &[&str],
    mut answer: impl FnMut(&str) -> Reply<'a>,
) -> Result<Conversation, String> {
    use std::ffi::CString;
    let name = program
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let to_c = |text: &[u8]| CString::new(text).map_err(|_| "invalid argument".to_owned());
    let path = to_c(program.as_os_str().as_encoded_bytes())?;
    let argv: Vec<CString> = std::iter::once(Ok(path.clone()))
        .chain(args.iter().map(|arg| to_c(arg.as_bytes())))
        .collect::<Result<_, _>>()?;
    let argv: Vec<&std::ffi::CStr> = argv.iter().map(CString::as_c_str).collect();
    let pty = crystal_sys::pty::Pty::spawn(&path, &argv, &[(c"LC_ALL", c"C")])
        .map_err(|error| format!("Could not run {name}: {error}"))?;
    let exit = pty.exit_notifier().ok();
    let mut transcript = String::new();
    let mut scanned = 0;
    let mut complaint: Option<String> = None;
    let deadline = std::time::Instant::now() + CONVERSE_TIMEOUT;
    let mut buf = [0u8; 512];
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            complaint.get_or_insert_with(|| format!("{name} did not answer"));
            break;
        }
        let mut fds = vec![crystal_sys::poll::PollFd::readable(pty.master().as_fd())];
        if let Some(exit) = &exit {
            fds.push(crystal_sys::poll::PollFd::readable(exit.as_fd()));
        }
        if crystal_sys::poll::wait(&mut fds, Some(remaining)).map_err(|e| e.to_string())? == 0 {
            continue;
        }
        let exited = fds.get(1).is_some_and(crystal_sys::poll::PollFd::is_ready);
        match pty.master().read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                if transcript.len() < 8192 {
                    transcript.push_str(&String::from_utf8_lossy(&buf[..read]));
                }
            }
            // The program exited; a daemon it started may keep the
            // terminal open, so stop once its output is read.
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && exited => break,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            // EIO: the child closed the terminal.
            Err(_) => break,
        }
        let fresh = transcript[scanned..].to_lowercase();
        if complaint.is_none() {
            complaint = transcript[scanned..]
                .lines()
                .map(str::trim)
                .find(|line| {
                    let line = line.to_lowercase();
                    complaints.iter().any(|pattern| line.contains(pattern))
                })
                .map(str::to_owned);
        }
        if !fresh.trim_end().ends_with(':') {
            continue;
        }
        scanned = transcript.len();
        if complaint.is_some() {
            break;
        }
        let secret = match answer(fresh.trim()) {
            Reply::Send(secret) => secret,
            Reply::Stop(reason) => {
                complaint = Some(reason);
                break;
            }
        };
        let mut line = secret.as_bytes().to_vec();
        line.push(b'\n');
        let written = pty.master().write_all(&line);
        line.iter_mut().for_each(|byte| *byte = 0);
        std::hint::black_box(&line);
        written.map_err(|error| error.to_string())?;
    }
    transcript.clear();
    drop(exit);
    let code = pty.wait().map_err(|error| error.to_string())?;
    Ok(Conversation { code, complaint })
}

/// One piece of background work whose result the UI picks up when the
/// waker fires. Dropping the task abandons the result; the thread finishes
/// its command (and reaps it) on its own.
pub struct Task<T> {
    waker: Arc<Waker>,
    result: Arc<Mutex<Option<T>>>,
}

impl<T: Send + 'static> Task<T> {
    pub fn spawn(name: &str, work: impl FnOnce() -> T + Send + 'static) -> io::Result<Self> {
        let waker = Arc::new(Waker::new()?);
        let result = Arc::new(Mutex::new(None));
        let (waker_bg, result_bg) = (Arc::clone(&waker), Arc::clone(&result));
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let value = work();
                if let Ok(mut slot) = result_bg.lock() {
                    *slot = Some(value);
                }
                waker_bg.wake();
            })?;
        Ok(Self { waker, result })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// The result, once the work finished.
    pub fn take(&self) -> Option<T> {
        let _ = self.waker.drain();
        self.result.lock().ok()?.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversations_end_when_the_program_exits() {
        // The background `sleep` keeps the terminal open after `sh` exits.
        let talk = converse(
            Path::new("/bin/sh"),
            &["-c", "sleep 30 & echo done"],
            &[],
            |_| Reply::Stop("unexpected prompt".into()),
        )
        .unwrap();
        assert_eq!(talk.code, 0);
        assert!(talk.complaint.is_none());
    }

    #[test]
    fn tasks_deliver_their_result() {
        let task = Task::spawn("test-task", || 7).unwrap();
        let mut ready = [crystal_sys::poll::PollFd::readable(task.as_fd())];
        crystal_sys::poll::wait(&mut ready, Some(Duration::from_secs(5))).unwrap();
        assert_eq!(task.take(), Some(7));
    }
}
