//! Nonblocking wpa_supplicant control and event sockets.
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::net::UnixDatagram;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Control {
    socket: UnixDatagram,
    path: PathBuf,
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl AsFd for Control {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

impl Control {
    pub fn open() -> io::Result<(Self, PathBuf)> {
        let directory = std::env::var_os("CRYSTAL_WPA_CTRL")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/run/wpa_supplicant".into());
        for entry in std::fs::read_dir(directory)?.filter_map(Result::ok) {
            if entry
                .file_type()
                .is_ok_and(|kind| crystal_sys::fs::is_socket(&kind))
                && let Ok(socket) = Self::connect(&entry.path())
            {
                return Ok((socket, entry.path()));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No Wi-Fi control socket available",
        ))
    }

    pub fn connect(remote: &Path) -> io::Result<Self> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "crystal-wpa-{}-{sequence}.sock",
            std::process::id()
        ));
        let socket = UnixDatagram::bind(&path)?;
        let control = Self { socket, path };
        control.socket.set_nonblocking(true)?;
        control.socket.connect(remote)?;
        Ok(control)
    }

    pub fn send(&self, command: &str) -> io::Result<()> {
        self.socket.send(command.as_bytes()).map(|_| ())
    }

    pub fn receive(&self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.socket.recv(buffer) {
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub fn connected_ssid(status: &str) -> Option<String> {
    if !status.lines().any(|line| line == "wpa_state=COMPLETED") {
        return None;
    }
    Some(
        status
            .lines()
            .find_map(|line| line.strip_prefix("ssid="))
            .filter(|ssid| !ssid.is_empty())
            .unwrap_or("Wi-Fi")
            .into(),
    )
}

/// Subscribes to connection state changes without requesting scans.
pub struct Status {
    control: Control,
    pub ssid: Option<String>,
}

impl AsFd for Status {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.control.as_fd()
    }
}

impl Status {
    pub fn open() -> io::Result<Self> {
        let (control, _) = Control::open()?;
        control.send("ATTACH")?;
        control.send("STATUS")?;
        Ok(Self {
            control,
            ssid: None,
        })
    }

    pub fn set_connected(&self, enabled: bool) -> io::Result<()> {
        self.control
            .send(if enabled { "RECONNECT" } else { "DISCONNECT" })
    }

    pub fn ready(&mut self) -> io::Result<bool> {
        let mut buffer = [0; 8192];
        let mut refresh = false;
        let previous = self.ssid.clone();
        for _ in 0..32 {
            let Some(n) = self.control.receive(&mut buffer)? else {
                break;
            };
            let message = String::from_utf8_lossy(&buffer[..n]);
            if message.starts_with('<') {
                refresh |= message.contains("CTRL-EVENT-CONNECTED")
                    || message.contains("CTRL-EVENT-DISCONNECTED");
            } else if message.lines().any(|line| line.starts_with("wpa_state=")) {
                self.ssid = connected_ssid(&message);
            }
        }
        if refresh {
            self.control.send("STATUS")?;
        }
        Ok(self.ssid != previous)
    }
}
