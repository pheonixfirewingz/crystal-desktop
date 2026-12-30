//! X11 display sockets held for an X server started on demand.
//!
//! A display `:N` is claimed with the lock file `/tmp/.XN-lock` (the pid,
//! right-aligned in ten columns, as X servers write it), then listened on at
//! `/tmp/.X11-unix/XN` and at the same name in the abstract namespace.

use std::io::{self, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};

/// Displays tried, from `:0` up.
const MAX_DISPLAY: u32 = 32;
const SOCKET_DIR: &str = "/tmp/.X11-unix";

#[derive(Debug)]
pub struct X11Sockets {
    display: u32,
    listeners: Vec<UnixListener>,
    lock: PathBuf,
    socket: PathBuf,
}

impl X11Sockets {
    pub fn bind() -> io::Result<Self> {
        ensure_socket_dir(Path::new(SOCKET_DIR))?;
        let mut last = io::Error::new(io::ErrorKind::AddrInUse, "no free X11 display");
        for display in 0..=MAX_DISPLAY {
            match claim(display) {
                Ok(Some(sockets)) => return Ok(sockets),
                Ok(None) => {}
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    pub fn display(&self) -> u32 {
        self.display
    }

    pub fn listeners(&self) -> &[UnixListener] {
        &self.listeners
    }

    pub fn has_clients(&self) -> io::Result<bool> {
        let table = std::fs::read("/proc/net/unix")?;
        Ok(has_connection(
            &String::from_utf8_lossy(&table),
            &self.socket.to_string_lossy(),
        ))
    }
}

/// Whether `/proc/net/unix` lists a connection to `socket`, by path or
/// abstract name. A connection has the name of the socket it was made to,
/// from before it is accepted; a listener is unconnected.
fn has_connection(table: &str, socket: &str) -> bool {
    /// `SS_UNCONNECTED` in the state column.
    const UNCONNECTED: &str = "01";
    table.lines().skip(1).any(|line| {
        let mut fields = line.split_ascii_whitespace();
        let state = fields.nth(5);
        let name = fields.nth(1).unwrap_or_default();
        name.strip_prefix('@').unwrap_or(name) == socket && state != Some(UNCONNECTED)
    })
}

impl Drop for X11Sockets {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.lock);
    }
}

/// The socket directory is shared by every user: sticky and world-writable.
///
/// An existing one is used only when it is a real directory owned by root
/// (as `tmpfiles.d/x11.conf` makes it) or by this user, and is sticky if
/// others can write to it, the rule the X transport itself applies.
/// Otherwise another local user who made it first could replace or remove
/// the sockets.
fn ensure_socket_dir(dir: &Path) -> io::Result<()> {
    match std::fs::create_dir(dir) {
        Ok(()) => return std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(dir)?;
    if socket_dir_trusted(&metadata, super::ffi::getuid()) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a sticky directory owned by root or this user",
                dir.display()
            ),
        ))
    }
}

fn socket_dir_trusted(metadata: &std::fs::Metadata, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let shared = metadata.mode() & 0o022 != 0;
    let sticky = metadata.mode() & 0o1000 != 0;
    metadata.file_type().is_dir()
        && (metadata.uid() == 0 || metadata.uid() == uid)
        && (sticky || !shared)
}

/// Takes display `display`, or `None` when another server holds it.
fn claim(display: u32) -> io::Result<Option<X11Sockets>> {
    let lock = PathBuf::from(format!("/tmp/.X{display}-lock"));
    if !take_lock(&lock)? {
        return Ok(None);
    }
    let socket = PathBuf::from(format!("{SOCKET_DIR}/X{display}"));
    let release = |error: io::Error| {
        let _ = std::fs::remove_file(&lock);
        error
    };
    // The abstract name first: it cannot be stale, so a taken one means a
    // live server without a lock file (another user's, in a container).
    let address =
        SocketAddr::from_abstract_name(socket.as_os_str().as_encoded_bytes()).map_err(release)?;
    let abstract_listener = match UnixListener::bind_addr(&address) {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            let _ = std::fs::remove_file(&lock);
            return Ok(None);
        }
        Err(error) => return Err(release(error)),
    };
    // We hold the lock, so a socket file left here is stale.
    let _ = std::fs::remove_file(&socket);
    let path_listener = UnixListener::bind(&socket).map_err(release)?;
    Ok(Some(X11Sockets {
        display,
        listeners: vec![path_listener, abstract_listener],
        lock,
        socket,
    }))
}

/// Creates the lock file, replacing one whose server is gone. `false`: a
/// running process holds it.
fn take_lock(lock: &Path) -> io::Result<bool> {
    for _ in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock)
        {
            Ok(mut file) => {
                let written = writeln!(file, "{:>10}", std::process::id())
                    .and_then(|()| file.set_permissions(std::fs::Permissions::from_mode(0o444)));
                if let Err(error) = written {
                    let _ = std::fs::remove_file(lock);
                    return Err(error);
                }
                return Ok(true);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let holder = std::fs::read_to_string(lock)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok());
                match holder {
                    Some(pid) if pid > 0 && !Path::new(&format!("/proc/{pid}")).exists() => {
                        // Stale; a failed removal (another user's file)
                        // leaves the display to its owner.
                        if std::fs::remove_file(lock).is_err() {
                            return Ok(false);
                        }
                    }
                    _ => return Ok(false),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_are_told_from_listeners_and_other_displays() {
        const HEADER: &str = "Num RefCount Protocol Flags Type St Inode Path\n";
        let table = |rows: &str| format!("{HEADER}{rows}");
        let listening = "0: 00000002 00000000 00010000 0001 01 11 /tmp/.X11-unix/X0\n\
                         0: 00000002 00000000 00010000 0001 01 12 @/tmp/.X11-unix/X0\n\
                         0: 00000003 00000000 00000000 0001 03 13\n\
                         0: 00000003 00000000 00000000 0001 03 14 @/tmp/.X11-unix/X01\n";
        let socket = "/tmp/.X11-unix/X0";
        assert!(!has_connection(&table(listening), socket));
        for name in [socket, "@/tmp/.X11-unix/X0"] {
            let connected = format!("{listening}0: 00000003 00000000 00000000 0001 03 15 {name}\n");
            assert!(has_connection(&table(&connected), socket));
        }
    }

    #[test]
    fn the_kernel_lists_a_connection_before_it_is_accepted() {
        let path = std::env::temp_dir().join(format!("crystal-x11-conn-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let connected = || {
            let table = std::fs::read("/proc/net/unix").unwrap();
            has_connection(&String::from_utf8_lossy(&table), &path.to_string_lossy())
        };
        assert!(!connected());
        let client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        assert!(connected());
        // Not checked once closed: a process another test forks meanwhile
        // holds a copy of both sockets until it execs.
        drop((client, listener));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn stale_lock_is_replaced_and_live_lock_kept() {
        let dir = std::env::temp_dir().join(format!("crystal-sys-x11-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join("lock");
        let _ = std::fs::remove_file(&lock);
        // No process has pid 0x7fff_fff0.
        std::fs::write(&lock, format!("{:>10}\n", 0x7fff_fff0u32)).unwrap();
        assert!(take_lock(&lock).unwrap());
        let text = std::fs::read_to_string(&lock).unwrap();
        assert_eq!(text, format!("{:>10}\n", std::process::id()));
        // Ours, and we are alive.
        assert!(!take_lock(&lock).unwrap());
        let _ = std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn socket_dir_must_be_sticky_and_owned_by_root_or_us() {
        let dir = std::env::temp_dir().join(format!("crystal-sys-x11-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uid = super::super::ffi::getuid();
        // Made here: world-writable and sticky.
        ensure_socket_dir(&dir).unwrap();
        let metadata = std::fs::symlink_metadata(&dir).unwrap();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o7777,
            0o1777
        );
        ensure_socket_dir(&dir).unwrap();
        // Seen from another user, a directory a non-root user owns is refused.
        if uid != 0 {
            assert!(!socket_dir_trusted(&metadata, uid + 1));
        }
        // Shared without the sticky bit is refused.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            ensure_socket_dir(&dir).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        // Private to this user is fine.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        ensure_socket_dir(&dir).unwrap();
        // A link is refused even when it points at a good directory.
        let link = dir.with_extension("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(ensure_socket_dir(&link).is_err());
        std::fs::remove_file(link).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
