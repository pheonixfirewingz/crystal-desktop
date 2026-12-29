//! Linux pseudoterminal sessions (`/dev/ptmx` ioctls + `Command::pre_exec`).

use super::ffi;
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// A child process whose controlling terminal is a new PTY. Dropping the
/// session hangs up the child; see [`Pty::hang_up`] for reaping it.
pub struct Pty {
    master: File,
    child: i32,
    /// A pidfd for `child`, opened while it could not yet have been reaped.
    exit: OwnedFd,
}

/// A hung-up PTY child that has not exited yet. Its descriptor (a pidfd)
/// becomes readable when it exits; then [`PtyChild::reap`] collects it.
/// The owner adds the descriptor to its own poll set, so no thread waits.
/// Dropping it unreaped leaves it to be collected by a later `Pty` call.
pub struct PtyChild {
    pid: i32,
    exit: OwnedFd,
}

/// Hung-up children whose owner did not keep a [`PtyChild`]. Each `Pty`
/// spawn, hang-up and drop reaps the ones that exited. Bounded: past the
/// cap a child stays a zombie until this process exits.
static ORPHANS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
const MAX_ORPHANS: usize = 64;

/// Reaps `pid` if it has exited. True when it is gone.
fn try_reap(pid: i32) -> bool {
    let mut status = 0;
    loop {
        // SAFETY: `pid` is an unreaped child of this process, so the pid
        // cannot have been reused.
        match unsafe { ffi::wait4(pid, &mut status, ffi::WNOHANG) } {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // 0: still running. An error: already reaped elsewhere.
            Ok(0) => return false,
            _ => return true,
        }
    }
}

fn sweep_orphans() {
    if let Ok(mut orphans) = ORPHANS.lock() {
        orphans.retain(|&pid| !try_reap(pid));
    }
}

fn adopt_orphan(pid: i32) {
    if let Ok(mut orphans) = ORPHANS.lock()
        && orphans.len() < MAX_ORPHANS
    {
        orphans.push(pid);
    }
}

impl PtyChild {
    /// Reaps the child when it has exited (its descriptor is readable).
    /// Returns it again while it still runs.
    pub fn reap(self) -> Option<Self> {
        let this = std::mem::ManuallyDrop::new(self);
        if try_reap(this.pid) {
            // SAFETY: `exit` is read out exactly once; `this` is never dropped.
            drop(unsafe { std::ptr::read(&this.exit) });
            None
        } else {
            Some(std::mem::ManuallyDrop::into_inner(this))
        }
    }
}

impl AsFd for PtyChild {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.exit.as_fd()
    }
}

impl Drop for PtyChild {
    fn drop(&mut self) {
        if !try_reap(self.pid) {
            adopt_orphan(self.pid);
        }
    }
}

impl Pty {
    /// Starts `argv[0]` (resolved through `PATH`) as a session leader on a new
    /// PTY with `environment` added. The master side is nonblocking.
    pub fn spawn(
        program: &CStr,
        argv: &[&CStr],
        environment: &[(&CStr, &CStr)],
    ) -> io::Result<Self> {
        Self::spawn_in_dir(program, argv, environment, None)
    }

    /// Starts `argv[0]` on a new PTY, optionally setting the child's working
    /// directory to `cwd` when it exists and is a directory.
    pub fn spawn_in_dir(
        program: &CStr,
        argv: &[&CStr],
        environment: &[(&CStr, &CStr)],
        cwd: Option<&std::path::Path>,
    ) -> io::Result<Self> {
        // SAFETY: `/dev/ptmx` is a static NUL-terminated path; `openat` returns
        // a fresh PTY master descriptor owned only here.
        let raw_master = unsafe {
            ffi::openat(
                ffi::AT_FDCWD,
                c"/dev/ptmx".as_ptr(),
                ffi::O_RDWR | ffi::O_NOCTTY | ffi::O_CLOEXEC,
                0,
            )
        }?;
        // SAFETY: `raw_master` is uniquely owned by `master`.
        let master = unsafe { File::from_raw_fd(raw_master) };
        let mut unlock: i32 = 0;
        // SAFETY: `TIOCSPTLCK` reads one `int`.
        unsafe { ffi::ioctl_ptr(raw_master, ffi::TIOCSPTLCK, &mut unlock) }?;
        let mut pty_number: u32 = 0;
        // SAFETY: `TIOCGPTN` writes one `unsigned int`.
        unsafe { ffi::ioctl_ptr(raw_master, ffi::TIOCGPTN, &mut pty_number) }?;
        let slave_path = CString::new(format!("/dev/pts/{pty_number}"))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid pts path"))?;

        let mut command = Command::new(OsStr::from_bytes(program.to_bytes()));
        if let Some(dir) = cwd
            && dir.is_dir()
        {
            command.current_dir(dir);
        }
        if let Some((first, rest)) = argv.split_first() {
            command.arg0(OsStr::from_bytes(first.to_bytes()));
            for arg in rest {
                command.arg(OsStr::from_bytes(arg.to_bytes()));
            }
        }
        for (name, value) in environment {
            command.env(
                OsStr::from_bytes(name.to_bytes()),
                OsStr::from_bytes(value.to_bytes()),
            );
        }

        // SAFETY: `pre_exec` runs only async-signal-safe direct syscalls on
        // pre-allocated `slave_path` and `raw_master`.
        unsafe {
            command.pre_exec(move || {
                super::process::reset_signal_mask();
                super::process::reset_cpu_affinity();
                super::process::reset_open_file_limit();
                let dfl = ffi::KernelSigaction {
                    sa_handler: ffi::SIG_DFL,
                    sa_flags: 0,
                    sa_restorer: 0,
                    sa_mask: 0,
                };
                for sig in [ffi::SIGHUP, ffi::SIGINT, ffi::SIGQUIT, ffi::SIGPIPE] {
                    let _ = ffi::rt_sigaction(sig, &dfl, std::ptr::null_mut());
                }
                ffi::setsid()?;
                let slave = ffi::openat(ffi::AT_FDCWD, slave_path.as_ptr(), ffi::O_RDWR, 0)?;
                // SAFETY (inside the `pre_exec` block): `TIOCSCTTY` takes its argument
                // (steal or not) by value.
                ffi::ioctl_int(slave, ffi::TIOCSCTTY, 0)?;
                for target in 0..=2 {
                    ffi::dup2(slave, target)?;
                }
                if slave > 2 {
                    let _ = ffi::close(slave);
                }
                let _ = ffi::close(raw_master);
                super::process::inherit_none_from(3);
                Ok(())
            });
        }

        super::pipe::set_nonblocking(raw_master)?;
        sweep_orphans();
        let child = command.spawn()?;
        let pid = child.id() as i32;
        // SAFETY: pidfd_open takes a pid and flags; `pid` is an unreaped child.
        let exit = match unsafe { ffi::pidfd_open(pid as u32, 0) } {
            // SAFETY: a successful pidfd_open returns a uniquely owned descriptor.
            Ok(fd) => unsafe { OwnedFd::from_raw_fd(fd) },
            Err(error) => {
                // SAFETY: as above; nothing else waits for `pid`.
                unsafe {
                    let _ = ffi::kill(pid, ffi::SIGKILL);
                    let mut status = 0;
                    let _ = ffi::wait4(pid, &mut status, 0);
                }
                return Err(error);
            }
        };
        Ok(Self {
            master,
            child: pid,
            exit,
        })
    }

    /// The PTY master: write input to it and read terminal output from it.
    pub fn master(&self) -> &File {
        &self.master
    }

    /// A descriptor that becomes readable when the child exits (a pidfd),
    /// so a caller can stop reading when daemons the child left behind
    /// still hold the terminal open.
    pub fn exit_notifier(&self) -> io::Result<OwnedFd> {
        self.exit.try_clone()
    }

    /// Hangs up the child (`SIGHUP`) and closes the master. Returns the
    /// child while it has not exited yet: the caller polls its descriptor
    /// and calls [`PtyChild::reap`], instead of a thread blocking for it.
    pub fn hang_up(self) -> Option<PtyChild> {
        let this = std::mem::ManuallyDrop::new(self);
        // SAFETY: each field is read out exactly once; `this` is never dropped.
        let (master, exit) = unsafe { (std::ptr::read(&this.master), std::ptr::read(&this.exit)) };
        // SAFETY: the pidfd names exactly this child, even if it has exited.
        let _ = unsafe { ffi::pidfd_send_signal(exit.as_raw_fd(), ffi::SIGHUP) };
        drop(master);
        sweep_orphans();
        PtyChild {
            pid: this.child,
            exit,
        }
        .reap()
    }

    /// Waits for the child to exit and returns its exit code (128 plus the
    /// signal number when a signal ended it). The master closes afterwards.
    pub fn wait(self) -> io::Result<i32> {
        let this = std::mem::ManuallyDrop::new(self);
        let child = this.child;
        // SAFETY: each field is read out exactly once; `this` is never dropped.
        let (master, exit) = unsafe { (std::ptr::read(&this.master), std::ptr::read(&this.exit)) };
        let mut status = 0;
        let result = loop {
            // SAFETY: `child` is the process created and owned by this session.
            match unsafe { ffi::wait4(child, &mut status, 0) } {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
                Ok(_) => {
                    break Ok(if status & 0x7f == 0 {
                        (status >> 8) & 0xff
                    } else {
                        128 + (status & 0x7f)
                    });
                }
            }
        };
        drop(master);
        drop(exit);
        result
    }

    /// Updates the terminal dimensions (`TIOCSWINSZ`).
    pub fn resize(
        &self,
        columns: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> io::Result<()> {
        let mut size = ffi::WinSize {
            rows,
            columns,
            pixel_width,
            pixel_height,
        };
        // SAFETY: `TIOCSWINSZ` reads one `struct winsize`, which holds no pointer.
        unsafe { ffi::ioctl_ptr(self.master.as_raw_fd(), ffi::TIOCSWINSZ, &mut size) }
    }
}

impl Drop for Pty {
    /// Hangs up the child. One that does not exit at once is reaped by a
    /// later `Pty` call; owners that keep running use [`Pty::hang_up`] and
    /// reap it from their poll set.
    fn drop(&mut self) {
        // SAFETY: the pidfd names exactly this child, even if it has exited.
        let _ = unsafe { ffi::pidfd_send_signal(self.exit.as_raw_fd(), ffi::SIGHUP) };
        sweep_orphans();
        if !try_reap(self.child) {
            adopt_orphan(self.child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_returns_the_exit_code() {
        let pty = Pty::spawn(c"sh", &[c"sh", c"-c", c"exit 3"], &[]).unwrap();
        assert_eq!(pty.wait().unwrap(), 3);
    }

    #[test]
    fn a_hung_up_shell_is_reaped_through_its_descriptor() {
        let pty = Pty::spawn(
            c"sh",
            &[c"sh", c"-c", c"trap '' HUP; echo R; sleep 0.2"],
            &[],
        )
        .unwrap();
        let mut ready = [crate::poll::PollFd::readable(pty.master().as_fd())];
        crate::poll::wait(&mut ready, Some(std::time::Duration::from_secs(5))).unwrap();
        assert!(ready[0].is_ready(), "the shell installed its HUP trap");
        let stat = format!("/proc/{}/stat", pty.child);
        // It ignores the hangup, so it is still running afterwards.
        let child = pty.hang_up().expect("the shell outlives the hangup");
        let mut fds = [crate::poll::PollFd::readable(child.as_fd())];
        crate::poll::wait(&mut fds, Some(std::time::Duration::from_secs(10))).unwrap();
        assert!(fds[0].is_ready(), "the pidfd reports the exit");
        assert!(child.reap().is_none());
        // Gone entirely: not left behind as a zombie (state `Z`).
        assert!(!std::path::Path::new(&stat).exists());
    }

    #[test]
    fn dropping_a_live_session_hangs_up_its_shell() {
        let pty = Pty::spawn(c"sh", &[c"sh", c"-c", c"sleep 30"], &[]).unwrap();
        let exit = pty.exit_notifier().unwrap();
        let pid = pty.child;
        drop(pty);
        let mut fds = [crate::poll::PollFd::readable(exit.as_fd())];
        crate::poll::wait(&mut fds, Some(std::time::Duration::from_secs(10))).unwrap();
        assert!(fds[0].is_ready(), "the hangup ended the shell");
        // The next `Pty` call reaps it.
        drop(Pty::spawn(c"true", &[c"true"], &[]).unwrap().wait());
        assert!(!std::path::Path::new(&format!("/proc/{pid}/stat")).exists());
    }
}
