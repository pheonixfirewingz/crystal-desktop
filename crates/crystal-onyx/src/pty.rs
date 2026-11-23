//! PTY process session and evdev keyboard byte encoding for Onyx.

use crate::terminal::Terminal;
use crystal_sys::fd::AsFd;
use crystal_ui::event::Modifiers;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};

/// Child shell attached to a Linux/LunaOS PTY master descriptor.
pub struct Pty {
    session: crystal_sys::pty::Pty,
}

impl Pty {
    pub fn spawn(
        columns: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
        command: Option<&str>,
    ) -> io::Result<Self> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let shell = CString::new(shell)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "SHELL contains NUL"))?;
        let command = command
            .map(CString::new)
            .transpose()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "command contains NUL"))?;
        let argv = match command.as_deref() {
            Some(command) => vec![shell.as_c_str(), c"-lc", command],
            None => vec![shell.as_c_str()],
        };
        let environment = [(c"TERM", c"xterm-256color"), (c"COLORTERM", c"truecolor")];
        let mut pty = Self {
            session: crystal_sys::pty::Pty::spawn(&shell, &argv, &environment)?,
        };
        pty.resize(columns, rows, pixel_width, pixel_height)?;
        Ok(pty)
    }

    pub fn master(&self) -> &File {
        self.session.master()
    }

    pub fn resize(
        &mut self,
        columns: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> io::Result<()> {
        self.session
            .resize(columns, rows, pixel_width, pixel_height)
    }
}

/// Most PTY output read per wakeup (see `Session::pump`).
const PUMP_BUDGET: usize = 256 * 1024;

/// One terminal tab's PTY and VT state.
pub struct Session {
    pub id: u32,
    pub pty: Option<Pty>,
    pub terminal: Terminal,
}

impl Session {
    pub fn new(
        id: u32,
        columns: usize,
        rows: usize,
        pixel_width: u16,
        pixel_height: u16,
        command: Option<&str>,
    ) -> io::Result<Self> {
        Ok(Self {
            id,
            pty: Some(Pty::spawn(
                columns as u16,
                rows as u16,
                pixel_width,
                pixel_height,
                command,
            )?),
            terminal: Terminal::new(columns, rows),
        })
    }

    pub fn master_fd(&self) -> Option<crystal_sys::fd::BorrowedFd<'_>> {
        self.pty.as_ref().map(|p| p.master().as_fd())
    }

    /// Feeds up to [`PUMP_BUDGET`] bytes of PTY output into `self.terminal`.
    /// A flood (`yes`, a large `cat`) leaves the rest for the next wakeup
    /// (the descriptor stays readable), so keys such as Ctrl+C and frames
    /// still get their turn. On EOF/EIO (child exited), drops the PTY so the
    /// child is reaped and the master descriptor is removed from
    /// `App::sources()`.
    pub fn pump(&mut self) -> io::Result<bool> {
        let mut bytes = [0u8; 8192];
        let mut received = false;
        let mut exited = false;
        if let Some(pty) = self.pty.as_ref() {
            for _ in 0..PUMP_BUDGET / bytes.len() {
                match pty.master().read(&mut bytes) {
                    Ok(0) => {
                        exited = true;
                        break;
                    }
                    Ok(count) => {
                        self.terminal.feed(&bytes[..count]);
                        received = true;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    // EIO: every slave descriptor closed because the child exited.
                    Err(_) => {
                        exited = true;
                        break;
                    }
                }
            }
        }
        if exited {
            self.pty = None;
        }
        Ok(received)
    }
}

#[cfg(test)]
/// Encodes an evdev physical key code and XKB modifiers into terminal bytes.
pub fn key_bytes(code: u32, modifiers: Modifiers) -> Option<Vec<u8>> {
    key_bytes_mapped(code, modifiers, None)
}

#[cfg(test)]
/// Encodes an evdev physical key code, XKB modifiers, and optional keymap-resolved
/// character into terminal bytes (normal cursor mode).
pub fn key_bytes_mapped(code: u32, modifiers: Modifiers, mapped: Option<char>) -> Option<Vec<u8>> {
    key_bytes_for_mode(code, modifiers, mapped, false)
}

/// Encodes an evdev physical key code, XKB modifiers, optional keymap-resolved
/// character, and DECCKM application-cursor mode into terminal bytes.
pub fn key_bytes_for_mode(
    code: u32,
    modifiers: Modifiers,
    mapped: Option<char>,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    let shifted = modifiers.shift;
    let mut out = match code {
        1 => return Some(vec![0x1b]),
        14 => return Some(vec![0x7f]),
        15 => {
            return Some(if shifted {
                b"\x1b[Z".to_vec()
            } else {
                vec![b'\t']
            });
        }
        28 => return Some(vec![b'\r']),
        59 => return Some(b"\x1bOP".to_vec()),
        60 => return Some(b"\x1bOQ".to_vec()),
        61 => return Some(b"\x1bOR".to_vec()),
        62 => return Some(b"\x1bOS".to_vec()),
        63 => return Some(b"\x1b[15~".to_vec()),
        64 => return Some(b"\x1b[17~".to_vec()),
        65 => return Some(b"\x1b[18~".to_vec()),
        66 => return Some(b"\x1b[19~".to_vec()),
        67 => return Some(b"\x1b[20~".to_vec()),
        68 => return Some(b"\x1b[21~".to_vec()),
        87 => return Some(b"\x1b[23~".to_vec()),
        88 => return Some(b"\x1b[24~".to_vec()),
        102 => return Some(if app_cursor { b"\x1bOH" } else { b"\x1b[H" }.to_vec()),
        103 => return Some(if app_cursor { b"\x1bOA" } else { b"\x1b[A" }.to_vec()),
        104 => return Some(b"\x1b[5~".to_vec()),
        105 => return Some(if app_cursor { b"\x1bOD" } else { b"\x1b[D" }.to_vec()),
        106 => return Some(if app_cursor { b"\x1bOC" } else { b"\x1b[C" }.to_vec()),
        107 => return Some(if app_cursor { b"\x1bOF" } else { b"\x1b[F" }.to_vec()),
        108 => return Some(if app_cursor { b"\x1bOB" } else { b"\x1b[B" }.to_vec()),
        109 => return Some(b"\x1b[6~".to_vec()),
        110 => return Some(b"\x1b[2~".to_vec()),
        111 => return Some(b"\x1b[3~".to_vec()),
        _ => {
            if modifiers.ctrl {
                let raw = mapped.or_else(|| crystal_ui::event::key_text(code, shifted))?;
                let byte = match raw.to_ascii_lowercase() {
                    'a'..='z' => (raw.to_ascii_uppercase() as u8) & 0x1f,
                    '[' => 0x1b,
                    '\\' => 0x1c,
                    ']' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '-' => 0x1f,
                    ' ' | '@' | '2' => 0x00,
                    _ => return None,
                };
                return Some(if modifiers.alt {
                    vec![0x1b, byte]
                } else {
                    vec![byte]
                });
            }
            let ch = if let Some(ch) = mapped {
                ch
            } else {
                let mut ch = crystal_ui::event::key_text(code, shifted)?;
                if modifiers.caps_lock && ch.is_ascii_alphabetic() {
                    ch = if ch.is_ascii_uppercase() {
                        ch.to_ascii_lowercase()
                    } else {
                        ch.to_ascii_uppercase()
                    };
                }
                ch
            };
            let mut buf = [0u8; 4];
            ch.encode_utf8(&mut buf).as_bytes().to_vec()
        }
    };
    if modifiers.alt && !out.is_empty() {
        out.insert(0, 0x1b);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Duration;

    #[test]
    fn maps_evdev_keys_with_shift_ctrl_alt_and_navigation() {
        let none = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };

        assert_eq!(key_bytes(30, none), Some(vec![b'a']));
        assert_eq!(key_bytes(30, shift), Some(vec![b'A']));
        let caps = Modifiers {
            caps_lock: true,
            ..Modifiers::default()
        };
        assert_eq!(key_bytes(30, caps), Some(vec![b'A']));
        assert_eq!(key_bytes(2, caps), Some(vec![b'1']));
        assert_eq!(key_bytes(46, ctrl), Some(vec![3]));
        assert_eq!(key_bytes(103, none), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(15, shift), Some(b"\x1b[Z".to_vec()));
        assert_eq!(key_bytes(30, alt), Some(b"\x1ba".to_vec()));
        // UK keymap-resolved characters (e.g. Shift+3 -> £, key 86 -> \, Ctrl+\ -> 0x1c).
        assert_eq!(
            key_bytes_mapped(4, shift, Some('£')),
            Some("£".as_bytes().to_vec())
        );
        assert_eq!(key_bytes_mapped(43, none, Some('#')), Some(vec![b'#']));
        assert_eq!(key_bytes_mapped(86, none, Some('\\')), Some(vec![b'\\']));
        assert_eq!(key_bytes_mapped(86, ctrl, Some('\\')), Some(vec![0x1c]));
        // DECCKM application cursor keys and F1–F12 (used by htop/ncurses).
        assert_eq!(
            key_bytes_for_mode(103, none, None, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            key_bytes_for_mode(108, none, None, true),
            Some(b"\x1bOB".to_vec())
        );
        assert_eq!(
            key_bytes_for_mode(59, none, None, true),
            Some(b"\x1bOP".to_vec())
        );
        assert_eq!(
            key_bytes_for_mode(68, none, None, true),
            Some(b"\x1b[21~".to_vec())
        );
    }

    #[test]
    fn pty_runs_the_configured_shell_and_carries_output() {
        let pty = Pty::spawn(80, 24, 640, 384, None).unwrap();
        pty.master()
            .write_all(b"printf 'ONYX_PTY_OK\\n'; exit\n")
            .unwrap();
        let started = std::time::Instant::now();
        let mut output = Vec::new();
        let mut buffer = [0u8; 1024];
        while started.elapsed() < Duration::from_secs(2) {
            match pty.master().read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    output.extend_from_slice(&buffer[..count]);
                    if output.windows(11).any(|window| window == b"ONYX_PTY_OK") {
                        return;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        panic!(
            "timed out waiting for PTY output: {:?}",
            String::from_utf8_lossy(&output)
        );
    }
}
