//! PTY process session and evdev keyboard byte encoding for Onyx.

use crate::terminal::{SearchIndex, Terminal};
use crystal_sys::fd::AsFd;
use crystal_ui::event::Modifiers;
use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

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
        cwd: Option<&Path>,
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
            session: crystal_sys::pty::Pty::spawn_in_dir(&shell, &argv, &environment, cwd)?,
        };
        pty.resize(columns, rows, pixel_width, pixel_height)?;
        Ok(pty)
    }

    pub fn master(&self) -> &File {
        self.session.master()
    }

    /// Hangs up the shell; returns it while it has not exited yet, to be
    /// reaped from the poll set.
    pub fn hang_up(self) -> Option<crystal_sys::pty::PtyChild> {
        self.session.hang_up()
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
/// Bound on queued outbound bytes waiting for a non-blocking PTY to drain.
const MAX_PENDING_WRITE: usize = 1024 * 1024;

/// Printed in a tab whose shell exited, so the tab does not just stop.
pub const EXITED_NOTICE: &[u8] =
    b"\x1b[0m\r\n[The shell exited. Close this tab or open a new one.]\r\n";

/// One terminal tab's PTY and VT state.
pub struct Session {
    pub id: u32,
    pub pty: Option<Pty>,
    pub terminal: Terminal,
    /// Whether programs in this tab may set the clipboard (OSC 52):
    /// `None` until the user answers the first request.
    pub clipboard_allowed: Option<bool>,
    /// Scrollback matches of the find bar's query, kept between output
    /// batches.
    pub search: SearchIndex,
    pending_write: VecDeque<u8>,
    /// The shell after its terminal closed, until it has exited.
    exited_child: Option<crystal_sys::pty::PtyChild>,
}

impl Session {
    pub fn new(
        id: u32,
        columns: usize,
        rows: usize,
        pixel_width: u16,
        pixel_height: u16,
        command: Option<&str>,
        cwd: Option<&Path>,
    ) -> io::Result<Self> {
        Ok(Self {
            id,
            pty: Some(Pty::spawn(
                u16::try_from(columns).unwrap_or(u16::MAX),
                u16::try_from(rows).unwrap_or(u16::MAX),
                pixel_width,
                pixel_height,
                command,
                cwd,
            )?),
            terminal: Terminal::new(columns, rows),
            clipboard_allowed: None,
            search: SearchIndex::default(),
            pending_write: VecDeque::new(),
            exited_child: None,
        })
    }

    /// Hangs up the shell (closing the tab) and hands over whatever is
    /// still to be reaped.
    pub fn close(mut self) -> Option<crystal_sys::pty::PtyChild> {
        self.pty
            .take()
            .and_then(Pty::hang_up)
            .or_else(|| self.exited_child.take())
    }

    /// The shell whose terminal closed but that had not exited yet.
    pub fn take_exited_child(&mut self) -> Option<crystal_sys::pty::PtyChild> {
        self.exited_child.take()
    }

    pub fn master_fd(&self) -> Option<crystal_sys::fd::BorrowedFd<'_>> {
        self.pty.as_ref().map(|p| p.master().as_fd())
    }

    /// Whether outbound PTY bytes are still waiting to be written.
    pub fn has_pending_write(&self) -> bool {
        !self.pending_write.is_empty()
    }

    /// Writes `data` to the non-blocking PTY, queueing any remainder up to
    /// [`MAX_PENDING_WRITE`] so large pastes are not truncated on `WouldBlock`.
    /// Returns how many bytes did not fit and were dropped.
    pub fn write_bytes(&mut self, mut data: &[u8]) -> usize {
        if self.pty.is_none() || data.is_empty() {
            return 0;
        }
        if self.pending_write.is_empty()
            && let Some(pty) = self.pty.as_ref()
        {
            while !data.is_empty() {
                match pty.master().write(data) {
                    Ok(0) => return 0,
                    Ok(n) => data = &data[n..],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return 0,
                }
            }
        }
        if data.is_empty() {
            return 0;
        }
        let room = MAX_PENDING_WRITE.saturating_sub(self.pending_write.len());
        let take = data.len().min(room);
        self.pending_write.extend(&data[..take]);
        self.flush_writes();
        data.len() - take
    }

    /// Drains as many queued outbound bytes into the PTY as will fit without
    /// blocking. `App::sources` wakes Onyx for the rest once there is room.
    fn flush_writes(&mut self) {
        let Some(pty) = self.pty.as_ref() else {
            self.pending_write.clear();
            return;
        };
        while !self.pending_write.is_empty() {
            let (head, _) = self.pending_write.as_slices();
            match pty.master().write(head) {
                Ok(0) => {
                    self.pending_write.clear();
                    break;
                }
                Ok(n) => {
                    self.pending_write.drain(..n);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.pending_write.clear();
                    break;
                }
            }
        }
    }

    /// Sends queued input and feeds up to [`PUMP_BUDGET`] bytes of PTY output
    /// into `self.terminal`.
    /// A flood (`yes`, a large `cat`) leaves the rest for the next wakeup
    /// (the descriptor stays readable), so keys such as Ctrl+C and frames
    /// still get their turn. On EOF/EIO (child exited), drops the PTY so the
    /// child is reaped and the master descriptor is removed from
    /// `App::sources()`.
    pub fn pump(&mut self) -> bool {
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
        let replies = self.terminal.take_responses();
        if !replies.is_empty() {
            self.write_bytes(&replies);
        }
        self.flush_writes();
        if exited {
            self.exited_child = self.pty.take().and_then(Pty::hang_up);
            self.pending_write.clear();
            // Say so in the tab, on the main screen, below what is there.
            if self.terminal.on_alt_screen() {
                self.terminal.feed(b"\x1b[?1049l");
            }
            self.terminal.feed(EXITED_NOTICE);
            received = true;
        }
        received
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
    // Keypad keys move (Num Lock off, or Shift held) unless they type a
    // digit; keypad Enter is Enter.
    let digits = modifiers.num_lock && !shifted;
    let code = match code {
        96 => 28,
        71 if !digits => 102,
        72 if !digits => 103,
        73 if !digits => 104,
        75 if !digits => 105,
        77 if !digits => 106,
        79 if !digits => 107,
        80 if !digits => 108,
        81 if !digits => 109,
        82 if !digits => 110,
        83 if !digits => 111,
        other => other,
    };
    // xterm's modifier parameter: 1 + Shift + 2·Alt + 4·Ctrl, so shells
    // see Ctrl+Left (`ESC [1;5D`) as a word jump rather than a plain Left.
    let parameter =
        1 + u8::from(shifted) + 2 * u8::from(modifiers.alt) + 4 * u8::from(modifiers.ctrl);
    let cursor = |letter: char| -> Vec<u8> {
        if parameter > 1 {
            format!("\x1b[1;{parameter}{letter}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let function = |letter: char| -> Vec<u8> {
        if parameter > 1 {
            format!("\x1b[1;{parameter}{letter}").into_bytes()
        } else {
            format!("\x1bO{letter}").into_bytes()
        }
    };
    let tilde = |number: u8| -> Vec<u8> {
        if parameter > 1 {
            format!("\x1b[{number};{parameter}~").into_bytes()
        } else {
            format!("\x1b[{number}~").into_bytes()
        }
    };
    // Alt prefixes ESC to keys that send a single control byte.
    let alt = |byte: u8| {
        if modifiers.alt {
            vec![0x1b, byte]
        } else {
            vec![byte]
        }
    };
    let mut out = match code {
        1 => return Some(alt(0x1b)),
        // Ctrl+Backspace is ^H (word rubout in many shells), else DEL.
        14 => return Some(alt(if modifiers.ctrl { 0x08 } else { 0x7f })),
        15 => {
            return Some(if shifted {
                b"\x1b[Z".to_vec()
            } else {
                alt(b'\t')
            });
        }
        28 => return Some(alt(b'\r')),
        59 => return Some(function('P')),
        60 => return Some(function('Q')),
        61 => return Some(function('R')),
        62 => return Some(function('S')),
        63 => return Some(tilde(15)),
        64 => return Some(tilde(17)),
        65 => return Some(tilde(18)),
        66 => return Some(tilde(19)),
        67 => return Some(tilde(20)),
        68 => return Some(tilde(21)),
        87 => return Some(tilde(23)),
        88 => return Some(tilde(24)),
        102 => return Some(cursor('H')),
        103 => return Some(cursor('A')),
        104 => return Some(tilde(5)),
        105 => return Some(cursor('D')),
        106 => return Some(cursor('C')),
        107 => return Some(cursor('F')),
        108 => return Some(cursor('B')),
        109 => return Some(tilde(6)),
        110 => return Some(tilde(2)),
        111 => return Some(tilde(3)),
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
        // xterm modifier parameters: word jumps and modified editing keys.
        assert_eq!(key_bytes(105, ctrl), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(
            key_bytes_for_mode(106, ctrl, None, true),
            Some(b"\x1b[1;5C".to_vec())
        );
        assert_eq!(key_bytes(103, shift), Some(b"\x1b[1;2A".to_vec()));
        assert_eq!(key_bytes(111, ctrl), Some(b"\x1b[3;5~".to_vec()));
        assert_eq!(key_bytes(59, shift), Some(b"\x1b[1;2P".to_vec()));
        // Alt+Backspace deletes a word in readline; Ctrl+Backspace is ^H.
        assert_eq!(key_bytes(14, alt), Some(vec![0x1b, 0x7f]));
        assert_eq!(key_bytes(14, ctrl), Some(vec![0x08]));
        assert_eq!(key_bytes(28, alt), Some(vec![0x1b, b'\r']));
        // The keypad: Enter, navigation without Num Lock, digits with it.
        let num_lock = Modifiers {
            num_lock: true,
            ..Modifiers::default()
        };
        assert_eq!(key_bytes(96, none), Some(vec![b'\r']));
        assert_eq!(key_bytes(72, none), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(79, none), Some(b"\x1b[F".to_vec()));
        assert_eq!(key_bytes_mapped(72, num_lock, Some('8')), Some(vec![b'8']));
    }

    /// A child that does not read its input costs no wakeups: the PTY is not
    /// writable, so the wait times out. Once it reads, the rest is sent.
    #[test]
    fn queued_input_waits_for_the_pty_to_have_room() {
        use crystal_sys::poll::{PollFd, wait};
        const INPUT: usize = 300_000;
        let dir = std::env::temp_dir().join(format!("onyx-queued-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (script, go) = (dir.join("child.sh"), dir.join("go"));
        std::fs::write(
            &script,
            format!(
                "stty raw -echo; printf READY\n\
                 while [ ! -e '{}' ]; do sleep 0.05; done\n\
                 head -c {INPUT} | wc -c\nsleep 30\n",
                go.display()
            ),
        )
        .unwrap();
        let command = format!("exec sh '{}'", script.display());
        let mut session = Session::new(1, 80, 24, 640, 384, Some(&command), None).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let pump_until = |session: &mut Session, text: &str| {
            while !session.terminal.screen_text().contains(text) {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(!left.is_zero(), "the child never printed {text}");
                let fd = session.master_fd().expect("the child still runs");
                let mut fds = [if session.has_pending_write() {
                    PollFd::readable_or_writable(fd)
                } else {
                    PollFd::readable(fd)
                }];
                wait(&mut fds, Some(left)).unwrap();
                session.pump();
            }
        };
        pump_until(&mut session, "READY");
        session.write_bytes(&vec![b'x'; INPUT]);
        assert!(session.has_pending_write());
        // The kernel may still move the first bytes along; then nothing.
        let mut wakeups = 0;
        while wakeups < 50 {
            let mut fds = [PollFd::readable_or_writable(session.master_fd().unwrap())];
            if wait(&mut fds, Some(Duration::from_millis(300))).unwrap() == 0 {
                break;
            }
            wakeups += 1;
            session.pump();
        }
        assert!(wakeups < 50, "a full PTY keeps waking Onyx");
        assert!(session.has_pending_write());
        std::fs::write(&go, b"").unwrap();
        pump_until(&mut session, &INPUT.to_string());
        assert!(!session.has_pending_write());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pty_runs_the_configured_shell_and_carries_output() {
        let pty = Pty::spawn(80, 24, 640, 384, None, None).unwrap();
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
