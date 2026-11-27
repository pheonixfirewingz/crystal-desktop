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
        ffi::ioctl_ptr(raw_master, ffi::TIOCSPTLCK, &mut unlock)?;
        let mut pty_number: u32 = 0;
        ffi::ioctl_ptr(raw_master, ffi::TIOCGPTN, &mut pty_number)?;
        let slave_path = CString::new(format!("/dev/pts/{pty_number}"))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid pts path"))?;

        let mut command = Command::new(OsStr::from_bytes(program.to_bytes()));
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
                ffi::setsid()?;
                let slave = ffi::openat(ffi::AT_FDCWD, slave_path.as_ptr(), ffi::O_RDWR, 0)?;
                ffi::ioctl_int(slave, ffi::TIOCSCTTY, 0)?;
                for target in 0..=2 {
                    ffi::dup2(slave, target)?;
                }
                if slave > 2 {
                    let _ = ffi::close(slave);
                }
                let _ = ffi::close(raw_master);
                Ok(())
            });
        }

        let child = command.spawn()?;
        super::pipe::set_nonblocking(raw_master)?;
        Ok(Self {
            master,
            child: child.id() as i32,
        })
    }

    /// The PTY master: write input to it and read terminal output from it.
    pub fn master(&self) -> &File {
        &self.master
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
        ffi::ioctl_ptr(self.master.as_raw_fd(), ffi::TIOCSWINSZ, &mut size)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let child = self.child;
        let mut status = 0;
        // SAFETY: `child` is the process created and owned by this session.
        let reaped = unsafe {
            let _ = ffi::kill(child, ffi::SIGHUP);
            ffi::wait4(child, &mut status, ffi::WNOHANG)
        };
        // A shell rarely dies in the instant after the hangup. Reap it when
        // it does, on a thread blocked in `wait4` (no wakeups), so closing a
        // tab never leaves a zombie behind.
        if matches!(reaped, Ok(0)) {
            let _ = std::thread::Builder::new()
                .name("pty-reaper".into())
                .spawn(move || {
                    let mut status = 0;
                    // SAFETY: as above; only this thread waits for `child` now.
                    let _ = unsafe { ffi::wait4(child, &mut status, 0) };
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
