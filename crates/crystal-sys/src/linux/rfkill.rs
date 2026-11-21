//! `/dev/rfkill`: radio kill switches. Opening the device queues one event
//! per radio, so the first read yields the current state; later events
//! arrive as readability.
use crate::rfkill::{Radio, RadioKind, apply_event, block_request};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;

const O_NONBLOCK: i32 = 0o4000;

pub struct Rfkill {
    file: File,
    radios: Vec<Radio>,
}

impl AsFd for Rfkill {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Rfkill {
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NONBLOCK)
            .open("/dev/rfkill")
            .or_else(|_| {
                // Without write access the state can still be followed.
                OpenOptions::new()
                    .read(true)
                    .custom_flags(O_NONBLOCK)
                    .open("/dev/rfkill")
            })?;
        let mut rfkill = Self {
            file,
            radios: Vec::new(),
        };
        rfkill.read()?;
        Ok(rfkill)
    }

    /// Drains pending events; returns whether any radio changed.
    pub fn read(&mut self) -> io::Result<bool> {
        let mut changed = false;
        // Newer kernels append fields; reading 8 bytes asks for the
        // original layout.
        let mut event = [0u8; 8];
        for _ in 0..256 {
            match self.file.read(&mut event) {
                Ok(8) => changed |= apply_event(&mut self.radios, &event),
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(changed)
    }

    pub fn radios(&self) -> &[Radio] {
        &self.radios
    }

    /// Soft-blocks or unblocks every radio of `kind` (`None`: all radios).
    /// The change is confirmed by the events that follow.
    pub fn set_blocked(&mut self, kind: Option<RadioKind>, blocked: bool) -> io::Result<()> {
        self.file.write_all(&block_request(kind, blocked))
    }
}

#[cfg(test)]
mod tests {
    use crate::rfkill::*;

    #[test]
    fn events_track_radios_and_requests_block_by_kind() {
        let mut radios = Vec::new();
        let add = [1, 0, 0, 0, 2, OP_ADD, 1, 0];
        assert!(apply_event(&mut radios, &add));
        assert!(!apply_event(&mut radios, &add));
        assert_eq!(
            radios,
            [Radio {
                index: 1,
                kind: RadioKind::Bluetooth,
                soft_blocked: true,
                hard_blocked: false,
            }]
        );
        assert!(apply_event(&mut radios, &[1, 0, 0, 0, 2, OP_CHANGE, 0, 0]));
        assert!(!radios[0].soft_blocked);
        assert!(apply_event(&mut radios, &[1, 0, 0, 0, 2, OP_DEL, 0, 0]));
        assert!(radios.is_empty());
        assert_eq!(
            block_request(Some(RadioKind::Wlan), true),
            [0, 0, 0, 0, 1, OP_CHANGE_ALL, 1, 0]
        );
        assert_eq!(block_request(None, false)[4], 0);
    }
}
