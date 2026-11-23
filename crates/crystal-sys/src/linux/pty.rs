//! Linux pseudoterminal sessions (`posix_openpt` + `fork`/`execvp`).

use super::ffi;
use std::ffi::{CStr, c_char};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};

/// A child process whose controlling terminal is a new PTY. Dropping the
/// session hangs up the child and reaps it if it has already exited.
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
        // Everything the child touches is allocated before fork.
        let mut arguments: Vec<*const c_char> = argv.iter().map(|value| value.as_ptr()).collect();
        arguments.push(std::ptr::null());
        // SAFETY: this sequence follows the Linux PTY ownership contract and
        // the master descriptor is transferred into one owning `File`.
        let master =
            ffi::cvt(unsafe { ffi::posix_openpt(ffi::O_RDWR | ffi::O_NOCTTY | ffi::O_CLOEXEC) })?;
        // SAFETY: posix_openpt returned a fresh descriptor owned only here.
        let master = unsafe { File::from_raw_fd(master) };
        let raw_master = master.as_raw_fd();
        // SAFETY: grantpt/unlockpt take only the live master descriptor.
        ffi::cvt(unsafe { ffi::grantpt(raw_master) })?;
        ffi::cvt(unsafe { ffi::unlockpt(raw_master) })?;
        let mut path = [0 as c_char; 128];
        // SAFETY: path is writable for its full length.
        if unsafe { ffi::ptsname_r(raw_master, path.as_mut_ptr(), path.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fork has no preconditions; the child only calls
        // async-signal-safe functions on pre-allocated data until exec.
        let child = ffi::cvt(unsafe { ffi::fork() })?;
        if child == 0 {
            // SAFETY: we are the single-threaded child; every pointer refers
            // to memory allocated before fork.
            unsafe { exec_child(&path, raw_master, program, &arguments, environment) }
        }
        super::pipe::set_nonblocking(raw_master)?;
        Ok(Self { master, child })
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
        let size = ffi::WinSize {
            rows,
            columns,
            pixel_width,
            pixel_height,
        };
        // SAFETY: ioctl reads a valid `WinSize` for this PTY descriptor.
        ffi::cvt(unsafe { ffi::ioctl(self.master.as_raw_fd(), ffi::TIOCSWINSZ, &size) })?;
        Ok(())
    }
}

/// # Safety
/// Must run only in a freshly forked child; never returns.
unsafe fn exec_child(
    path: &[c_char],
    master: i32,
    program: &CStr,
    arguments: &[*const c_char],
    environment: &[(&CStr, &CStr)],
) -> ! {
    // SAFETY: the caller guarantees a forked child; all pointers are valid.
    unsafe {
        super::process::reset_signal_mask();
        super::process::reset_cpu_affinity();
        if ffi::setsid() < 0 {
            ffi::_exit(126);
        }
        let slave = ffi::open(path.as_ptr(), ffi::O_RDWR);
        if slave < 0 || ffi::ioctl(slave, ffi::TIOCSCTTY, 0) < 0 {
            ffi::_exit(126);
        }
        for target in 0..=2 {
            if ffi::dup2(slave, target) < 0 {
                ffi::_exit(126);
            }
        }
        if slave > 2 {
            ffi::close(slave);
        }
        ffi::close(master);
        for (name, value) in environment {
            ffi::setenv(name.as_ptr(), value.as_ptr(), 1);
        }
        ffi::execvp(program.as_ptr(), arguments.as_ptr());
        ffi::_exit(127)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let mut status = 0;
        // SAFETY: `child` is the process created and owned by this session.
        unsafe {
            ffi::kill(self.child, ffi::SIGHUP);
            ffi::waitpid(self.child, &mut status, ffi::WNOHANG);
        }
    }
}
