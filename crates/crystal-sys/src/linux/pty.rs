//! Linux pseudoterminal sessions (`/dev/ptmx` ioctls + `Command::pre_exec`).

use super::ffi;
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// A child process whose controlling terminal is a new PTY. Dropping the
/// session hangs up the child and reaps it once it exits.
pub struct Pty {
    master: File,
    child: i32,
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
        let child = command.spawn()?;
        Ok(Self {
            master,
            child: child.id() as i32,
        })
    }

    /// The PTY master: write input to it and read terminal output from it.
    pub fn master(&self) -> &File {
        &self.master
    }

    /// A descriptor that becomes readable when the child exits (a pidfd),
    /// so a caller can stop reading when daemons the child left behind
    /// still hold the terminal open.
    pub fn exit_notifier(&self) -> io::Result<std::os::fd::OwnedFd> {
        // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor.
        let fd = unsafe { ffi::pidfd_open(self.child as u32, 0) }?;
        // SAFETY: a successful pidfd_open returns a uniquely owned descriptor.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }

    /// Waits for the child to exit and returns its exit code (128 plus the
    /// signal number when a signal ended it). The master closes afterwards.
    pub fn wait(self) -> io::Result<i32> {
        let this = std::mem::ManuallyDrop::new(self);
        let child = this.child;
        // SAFETY: `master` is read out exactly once; `this` is never dropped.
        let master = unsafe { std::ptr::read(&this.master) };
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
    fn drop(&mut self) {
        let child = self.child;
        let mut status = 0;
        // SAFETY: `child` is the process created and owned by this session.
        let reaped = unsafe {
            let _ = ffi::kill(child, ffi::SIGHUP);
            loop {
                match ffi::wait4(child, &mut status, ffi::WNOHANG) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    other => break other,
                }
            }
        };
        // A shell rarely dies in the instant after the hangup. Reap it when
        // it does, on a thread blocked in `wait4` (no wakeups), so closing a
        // tab never leaves a zombie behind.
        if matches!(reaped, Ok(0)) {
            let _ = std::thread::Builder::new()
                .name("pty-reaper".into())
                .spawn(move || {
                    let mut status = 0;
                    loop {
                        // SAFETY: as above; only this thread waits for `child` now.
                        match unsafe { ffi::wait4(child, &mut status, 0) } {
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            _ => break,
                        }
                    }
                });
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
    fn dropping_a_live_session_reaps_its_shell() {
        let pty = Pty::spawn(c"sh", &[c"sh", c"-c", c"sleep 30"], &[]).unwrap();
        let stat = format!("/proc/{}/stat", pty.child);
        assert!(std::path::Path::new(&stat).exists());
        drop(pty);
        // Gone entirely: not left behind as a zombie (state `Z`).
        for _ in 0..200 {
            if !std::path::Path::new(&stat).exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let state = std::fs::read_to_string(&stat).unwrap_or_default();
        panic!("shell not reaped: {state}");
    }
}
