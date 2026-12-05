//! Drives, phones, and network shares in the Places sidebar.
//!
//! - **Drives** come from UDisks2 over the system bus: removable and
//!   non-system filesystems, and encrypted (LUKS) volumes to unlock. The
//!   list follows UDisks2's `InterfacesAdded`/`InterfacesRemoved`/
//!   `PropertiesChanged` signals on the same poll set, so nothing is polled.
//!   Mounting, unlocking, and ejecting are UDisks2 calls that polkit lets the
//!   active session make for removable media.
//! - **Phones** are USB devices udev tags `ID_MTP_DEVICE`, found when a USB
//!   device comes or goes (kernel uevents). They are opened through an MTP
//!   FUSE helper (`jmtpfs`, `simple-mtpfs`, or `aft-mtp-mount`) under
//!   `$XDG_RUNTIME_DIR/crystal/mounts`.
//! - **Network shares** (`sftp://`, `smb://`, `dav(s)://`, `ftp(s)://`)
//!   mount as one FUSE process per share under the same root, with no
//!   session daemon behind them: `sshfs` for SFTP, and `rclone mount` for
//!   SMB, WebDAV, and FTP. Without those, GIO (`gio mount`, GVFS) is the
//!   fallback. Passwords are typed into sshfs's or GIO's own prompt on a
//!   pseudoterminal; rclone gets its password obscured (`rclone obscure`,
//!   read from standard input) in its environment, which only the user can
//!   read. A password is never put on a command line.
//!
//! Only a Files window holds any of this; the desktop icons never do.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::uevent::UeventSocket;
use crystal_ui::dbus::{Bus, BusKind, Message, Value};
use crystal_ui::task::{Reply, Task};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const UDISKS: &str = "org.freedesktop.UDisks2";
const UDISKS_PATH: &str = "/org/freedesktop/UDisks2";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const FILESYSTEM: &str = "org.freedesktop.UDisks2.Filesystem";
const ENCRYPTED: &str = "org.freedesktop.UDisks2.Encrypted";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_VOLUMES: usize = 16;
pub const MAX_SHARES: usize = 16;

/// A filesystem, or a locked encrypted volume, UDisks2 offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// The UDisks2 block object.
    pub object: String,
    pub label: String,
    pub size: u64,
    pub mount: Option<PathBuf>,
    /// An encrypted volume that is not unlocked yet.
    pub locked: bool,
    /// The drive object, for eject and power off.
    pub drive: Option<String>,
    pub ejectable: bool,
    /// For an unlocked filesystem: the encrypted volume to lock again.
    pub backing: Option<String>,
}

/// A phone or media player over MTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phone {
    pub name: String,
    pub bus: u32,
    pub device: u32,
    pub mount: Option<PathBuf>,
}

/// A mounted network share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub name: String,
    pub mount: PathBuf,
    /// How to unmount it: through GIO (with its URI) or `fusermount`
    /// (sshfs and rclone).
    pub gio_uri: Option<String>,
}

fn bytes_to_string(value: &Value) -> String {
    let bytes = value.as_bytes().unwrap_or_default();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Human size: "32 GB".
pub fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if value >= 10.0 || unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Reads UDisks2's managed objects (`a{oa{sa{sv}}}`) into drives worth
/// showing: not hidden, not part of the system, with a filesystem or a
/// LUKS volume. An unlocked volume is shown as its filesystem.
pub fn parse_drives(objects: &Value) -> Vec<Drive> {
    let interfaces = |object: &Value| -> Vec<(String, Value)> {
        object
            .entries()
            .iter()
            .filter_map(|(name, props)| Some((name.as_str()?.to_owned(), props.clone())))
            .collect()
    };
    let find = |list: &[(String, Value)], name: &str| {
        list.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let drives: Vec<(String, Value)> = objects
        .entries()
        .iter()
        .filter_map(|(path, object)| {
            let list = interfaces(object);
            Some((path.as_str()?.to_owned(), find(&list, DRIVE)?))
        })
        .collect();
    // Encrypted volumes that already have a cleartext device.
    let unlocked: Vec<String> = objects
        .entries()
        .iter()
        .filter_map(|(_, object)| {
            let list = interfaces(object);
            let block = find(&list, BLOCK)?;
            let backing = block.get("CryptoBackingDevice")?.as_str()?;
            (backing != "/").then(|| backing.to_owned())
        })
        .collect();
    let mut result: Vec<Drive> = objects
        .entries()
        .iter()
        .filter_map(|(path, object)| {
            let path = path.as_str()?;
            let list = interfaces(object);
            let block = find(&list, BLOCK)?;
            let hidden = block.get("HintIgnore").and_then(Value::as_bool) == Some(true);
            let system = block.get("HintSystem").and_then(Value::as_bool) == Some(true);
            let filesystem = find(&list, FILESYSTEM);
            let encrypted = find(&list, ENCRYPTED).is_some();
            let backing = block
                .get("CryptoBackingDevice")
                .and_then(Value::as_str)
                .filter(|backing| *backing != "/")
                .map(str::to_owned);
            // The drive of an unlocked filesystem is its backing volume's.
            let drive_of = |block: &Value| {
                block
                    .get("Drive")
                    .and_then(Value::as_str)
                    .filter(|drive| *drive != "/")
                    .map(str::to_owned)
            };
            let drive = drive_of(&block).or_else(|| {
                let backing = backing.as_deref()?;
                let (_, object) = objects
                    .entries()
                    .iter()
                    .find(|(path, _)| path.as_str() == Some(backing))?;
                drive_of(&find(&interfaces(object), BLOCK)?)
            });
            let drive_props = drive
                .as_deref()
                .and_then(|drive| drives.iter().find(|(path, _)| path == drive))
                .map(|(_, props)| props);
            let removable = drive_props.is_some_and(|props| {
                props.get("Removable").and_then(Value::as_bool) == Some(true)
                    || props.get("MediaRemovable").and_then(Value::as_bool) == Some(true)
                    || matches!(
                        props.get("ConnectionBus").and_then(Value::as_str),
                        Some("usb" | "sdio" | "ieee1394")
                    )
            });
            if hidden || (system && !removable) {
                return None;
            }
            if filesystem.is_none() && !(encrypted && !unlocked.iter().any(|u| u == path)) {
                return None;
            }
            let mount = filesystem
                .as_ref()
                .and_then(|fs| fs.get("MountPoints"))
                .and_then(|points| points.items().first().map(bytes_to_string))
                .filter(|point| !point.is_empty())
                .map(PathBuf::from);
            // The system's own mounts are reached through Home.
            if mount.as_deref().is_some_and(|m| {
                m == Path::new("/") || m.starts_with("/boot") || m == Path::new("/home")
            }) {
                return None;
            }
            let size = block.get("Size").and_then(|v| match v {
                Value::U64(size) => Some(*size),
                _ => None,
            });
            let label = block
                .get("IdLabel")
                .and_then(Value::as_str)
                .filter(|label| !label.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let props = drive_props?;
                    let model = props.get("Model").and_then(Value::as_str)?.trim();
                    (!model.is_empty()).then(|| model.to_owned())
                })
                .unwrap_or_else(|| {
                    size.map_or_else(
                        || "Drive".into(),
                        |size| format!("{} drive", size_label(size)),
                    )
                });
            Some(Drive {
                object: path.to_owned(),
                label,
                size: size.unwrap_or(0),
                mount,
                locked: filesystem.is_none(),
                ejectable: drive_props.is_some_and(|props| {
                    props.get("Ejectable").and_then(Value::as_bool) == Some(true)
                        || props.get("CanPowerOff").and_then(Value::as_bool) == Some(true)
                }),
                drive,
                backing,
            })
        })
        .take(MAX_VOLUMES)
        .collect();
    result.sort_by_key(|drive| drive.label.to_lowercase());
    result
}

/// MTP devices from sysfs and the udev database.
fn read_phones(sys_usb: &Path, udev_data: &Path) -> Vec<Phone> {
    let Ok(entries) = std::fs::read_dir(sys_usb) else {
        return Vec::new();
    };
    let read = |dir: &Path, name: &str| {
        std::fs::read_to_string(dir.join(name))
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    };
    let mut phones: Vec<Phone> = entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let bus: u32 = read(&dir, "busnum").parse().ok()?;
            let device: u32 = read(&dir, "devnum").parse().ok()?;
            // USB character devices are major 189, minor (bus-1)*128 + (dev-1).
            let minor = (bus.checked_sub(1)? * 128) + device.checked_sub(1)?;
            let db = std::fs::read_to_string(udev_data.join(format!("c189:{minor}"))).ok()?;
            if !db.lines().any(|line| line == "E:ID_MTP_DEVICE=1") {
                return None;
            }
            let property = |key: &str| {
                db.lines()
                    .find_map(|line| line.strip_prefix(&format!("E:{key}=")))
                    .map(|value| value.replace('_', " "))
            };
            let name = property("ID_MODEL_FROM_DATABASE")
                .or_else(|| property("ID_MODEL"))
                .or_else(|| Some(read(&dir, "product")).filter(|p| !p.is_empty()))
                .unwrap_or_else(|| "Phone".into());
            Some(Phone {
                name,
                bus,
                device,
                mount: None,
            })
        })
        .take(4)
        .collect();
    phones.sort_by_key(|phone| (phone.bus, phone.device));
    phones
}

/// Where Crystal mounts phones and SFTP shares.
pub fn mount_root() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("crystal/mounts")
}

fn gvfs_root() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("gvfs"))
}

/// The mounts under `root` in `mountinfo` text, with their filesystem types.
pub fn mounts_under(mountinfo: &str, root: &Path) -> Vec<(PathBuf, String)> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let point = PathBuf::from(before.split(' ').nth(4)?.replace("\\040", " "));
            let kind = after.split(' ').next()?.to_owned();
            (point.parent() == Some(root)).then_some((point, kind))
        })
        .collect()
}

/// A GVFS mount directory name (`sftp:host=example.org,user=ada`) as a URI.
pub fn gvfs_uri(name: &str) -> Option<String> {
    let (scheme, rest) = name.split_once(':')?;
    let mut host = None;
    let (mut user, mut share, mut port, mut prefix) = (None, None, None, None);
    for pair in rest.split(',') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "host" | "server" => host = Some(value),
            "user" => user = Some(value),
            "share" => share = Some(value),
            "port" => port = Some(value),
            "prefix" => prefix = Some(value.replace("%2F", "/")),
            _ => {}
        }
    }
    let host = host?;
    let mut uri = format!("{scheme}://");
    if let Some(user) = user {
        uri.push_str(user);
        uri.push('@');
    }
    uri.push_str(host);
    if let Some(port) = port {
        uri.push(':');
        uri.push_str(port);
    }
    if let Some(share) = share {
        uri.push('/');
        uri.push_str(share);
    }
    if let Some(prefix) = prefix {
        uri.push_str(&prefix);
    }
    Some(uri)
}

fn read_shares() -> Vec<Share> {
    let root = mount_root();
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut shares: Vec<Share> = mounts_under(&mountinfo, &root)
        .into_iter()
        .filter(|(_, kind)| kind == "fuse.sshfs" || kind == "fuse.rclone")
        .map(|(mount, _)| Share {
            name: mount
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            mount,
            gio_uri: None,
        })
        .collect();
    if let Some(gvfs) = gvfs_root()
        && let Ok(entries) = std::fs::read_dir(gvfs)
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(uri) = gvfs_uri(&name) else {
                continue;
            };
            if uri.starts_with("mtp://") || uri.starts_with("gphoto2://") {
                continue;
            }
            shares.push(Share {
                name: uri.split("://").nth(1).unwrap_or(&uri).to_owned(),
                mount: entry.path(),
                gio_uri: Some(uri),
            });
        }
    }
    shares.truncate(MAX_SHARES);
    shares
}

/// A parsed server address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub scheme: String,
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
}

impl Server {
    /// Parses `sftp://ada@host:22/srv`, `smb://nas/share`, `davs://…`,
    /// `ftp://…`, or a bare `host` (SFTP).
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Enter a server address");
        }
        if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Addresses cannot contain spaces");
        }
        let (scheme, rest) = text.split_once("://").unwrap_or(("sftp", text));
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "ssh" | "sftp" => "sftp",
            "smb" => "smb",
            "dav" | "webdav" | "http" => "dav",
            "davs" | "webdavs" | "https" => "davs",
            "ftp" => "ftp",
            "ftps" => "ftps",
            _ => return Err("Use sftp://, smb://, dav://, davs://, or ftp://"),
        }
        .to_owned();
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(user.to_owned()), host),
            None => (None, authority),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (
                host,
                Some(
                    port.parse::<u16>()
                        .map_err(|_| "The port is not a number")?,
                ),
            ),
            _ => (host_port, None),
        };
        if host.is_empty()
            || host.starts_with('-')
            || !host.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '[' | ']' | ':')
            })
        {
            return Err("The server name is not valid");
        }
        if user
            .as_deref()
            .is_some_and(|u| u.is_empty() || u.starts_with('-'))
        {
            return Err("The user name is not valid");
        }
        Ok(Self {
            scheme,
            user,
            host: host.to_owned(),
            port,
            path: path.to_owned(),
        })
    }

    pub fn uri(&self) -> String {
        let mut uri = format!("{}://", self.scheme);
        if let Some(user) = &self.user {
            uri.push_str(user);
            uri.push('@');
        }
        uri.push_str(&self.host);
        if let Some(port) = self.port {
            uri.push_str(&format!(":{port}"));
        }
        uri.push_str(&self.path);
        uri
    }

    /// The mount directory name: `ada@host` for SFTP, else with the
    /// scheme and share (`smb ada@nas media`), so two shares on one server
    /// get two directories.
    fn mount_name(&self) -> String {
        let user = self
            .user
            .as_deref()
            .map_or_else(String::new, |u| format!("{u}@"));
        let name = if self.scheme == "sftp" {
            format!("{user}{}", self.host)
        } else {
            let path = self.path.trim_matches('/');
            let mut name = format!("{} {user}{}", self.scheme, self.host);
            if !path.is_empty() {
                name.push(' ');
                name.push_str(path);
            }
            name
        };
        name.replace('/', " ").chars().take(128).collect()
    }

    /// The rclone backend and its on-the-fly remote
    /// (`:smb,host=nas,user=ada:media/photos`); the password is not in it.
    pub fn rclone_remote(&self) -> Result<(&'static str, String), &'static str> {
        let mut options = Vec::new();
        let path = self.path.trim_start_matches('/');
        let backend = match self.scheme.as_str() {
            "smb" => {
                if path.is_empty() {
                    return Err("Add the share name: smb://server/share");
                }
                options.push(("host", self.host.clone()));
                "smb"
            }
            "dav" | "davs" => {
                let scheme = if self.scheme == "davs" {
                    "https"
                } else {
                    "http"
                };
                let port = self
                    .port
                    .map_or_else(String::new, |port| format!(":{port}"));
                options.push((
                    "url",
                    format!("{scheme}://{}{port}{}", self.host, self.path),
                ));
                "webdav"
            }
            "ftp" | "ftps" => {
                options.push(("host", self.host.clone()));
                if self.scheme == "ftps" {
                    options.push(("tls", "true".into()));
                }
                "ftp"
            }
            _ => return Err("rclone mounts only SMB, WebDAV, and FTP shares here"),
        };
        if backend != "webdav"
            && let Some(port) = self.port
        {
            options.push(("port", port.to_string()));
        }
        if let Some(user) = &self.user {
            options.push(("user", user.clone()));
        }
        let mut remote = format!(":{backend}");
        for (key, value) in options {
            remote.push(',');
            remote.push_str(key);
            remote.push('=');
            remote.push_str(&quote_option(&value));
        }
        remote.push(':');
        // The WebDAV path is part of its URL.
        if backend != "webdav" {
            remote.push_str(path);
        }
        Ok((backend, remote))
    }
}

/// Quotes an rclone connection-string value that holds `,`, `:`, or a
/// quote (`'a:b'`, with `'` doubled).
fn quote_option(value: &str) -> String {
    if value.contains([',', ':', '\'', '"']) {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        value.to_owned()
    }
}

fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && crystal_sys::fs::is_executable(&meta))
        })
}

/// A change to drives or shares.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Mount(String),
    Unlock { object: String, password: String },
    Unmount(Drive),
    Eject(Drive),
    OpenPhone(Phone),
    ClosePhone(PathBuf),
    Connect { address: String, password: String },
    Disconnect(Share),
}

#[derive(Debug)]
pub enum JobResult {
    /// Mounted (or connected) here: open it.
    Opened(PathBuf),
    Done(String),
    /// The share or volume wants a password; ask and retry.
    NeedsPassword(Job, Option<String>),
    Failed(String),
}

fn udisks_call(
    bus: &mut Bus,
    path: &str,
    interface: &str,
    member: &str,
    args: &[Value],
) -> Result<Message, String> {
    bus.call_wait(UDISKS, path, interface, member, args, CALL_TIMEOUT)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                "You are not allowed to do this with that drive".to_owned()
            } else {
                error.to_string()
            }
        })
}

fn no_options() -> Value {
    Value::properties([])
}

fn mount_object(bus: &mut Bus, object: &str) -> Result<PathBuf, String> {
    let reply = udisks_call(bus, object, FILESYSTEM, "Mount", &[no_options()])?;
    reply
        .args
        .first()
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "The drive did not report where it was mounted".into())
}

fn run_job(job: Job) -> JobResult {
    let system_bus = || Bus::open(BusKind::System).map_err(|e| e.to_string());
    let result: Result<JobResult, String> = (|| match &job {
        Job::Mount(object) => {
            let mut bus = system_bus()?;
            Ok(JobResult::Opened(mount_object(&mut bus, object)?))
        }
        Job::Unlock { object, password } => {
            let mut bus = system_bus()?;
            let reply = match udisks_call(
                &mut bus,
                object,
                ENCRYPTED,
                "Unlock",
                &[Value::str(password.as_str()), no_options()],
            ) {
                Ok(reply) => reply,
                Err(error) if error.to_lowercase().contains("passphrase") => {
                    return Ok(JobResult::NeedsPassword(
                        Job::Unlock {
                            object: object.clone(),
                            password: String::new(),
                        },
                        Some("That password is not right".into()),
                    ));
                }
                Err(error) => return Err(error),
            };
            let cleartext = reply
                .args
                .first()
                .and_then(Value::as_str)
                .ok_or("The drive did not unlock")?
                .to_owned();
            Ok(JobResult::Opened(mount_object(&mut bus, &cleartext)?))
        }
        Job::Unmount(drive) | Job::Eject(drive) => {
            let mut bus = system_bus()?;
            if drive.mount.is_some() {
                udisks_call(
                    &mut bus,
                    &drive.object,
                    FILESYSTEM,
                    "Unmount",
                    &[no_options()],
                )?;
            }
            if let Some(backing) = &drive.backing {
                udisks_call(&mut bus, backing, ENCRYPTED, "Lock", &[no_options()])?;
            }
            if matches!(job, Job::Eject(_))
                && let Some(drive_object) = &drive.drive
            {
                if udisks_call(&mut bus, drive_object, DRIVE, "Eject", &[no_options()]).is_err() {
                    udisks_call(&mut bus, drive_object, DRIVE, "PowerOff", &[no_options()])?;
                }
                return Ok(JobResult::Done(format!(
                    "{} can be removed safely.",
                    drive.label
                )));
            }
            Ok(JobResult::Done(format!("{} was unmounted.", drive.label)))
        }
        Job::OpenPhone(phone) => {
            let mount = mount_root().join(format!("phone-{}-{}", phone.bus, phone.device));
            std::fs::create_dir_all(&mount).map_err(|e| e.to_string())?;
            let target = mount.to_str().ok_or("invalid path")?;
            let device = format!("-device={},{}", phone.bus, phone.device);
            let (program, args): (PathBuf, Vec<&str>) = if let Some(path) = which("jmtpfs") {
                (path, vec![device.as_str(), target])
            } else if let Some(path) = which("simple-mtpfs") {
                (path, vec![target])
            } else if let Some(path) = which("aft-mtp-mount") {
                (path, vec![target])
            } else {
                let _ = std::fs::remove_dir(&mount);
                return Err(
                    "Install jmtpfs, simple-mtpfs, or Android File Transfer to open phones".into(),
                );
            };
            let mut command = std::process::Command::new(program);
            command
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped());
            let output = crystal_sys::process::spawn(&mut command)
                .and_then(std::process::Child::wait_with_output)
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                let _ = std::fs::remove_dir(&mount);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let reason = stderr
                    .lines()
                    .rfind(|l| !l.trim().is_empty())
                    .unwrap_or("Unlock the phone and choose File transfer in its USB notification");
                return Err(reason.trim().to_owned());
            }
            Ok(JobResult::Opened(mount))
        }
        Job::ClosePhone(mount) => {
            fusermount(mount)?;
            let _ = std::fs::remove_dir(mount);
            Ok(JobResult::Done("The phone can be unplugged.".into()))
        }
        Job::Connect { address, password } => connect(address, password),
        Job::Disconnect(share) => {
            match &share.gio_uri {
                Some(uri) => {
                    let status = std::process::Command::new("gio")
                        .args(["mount", "-u", uri.as_str()])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .map_err(|e| e.to_string())?;
                    if !status.success() {
                        return Err(format!("Could not disconnect from {}", share.name));
                    }
                }
                None => {
                    fusermount(&share.mount)?;
                    let _ = std::fs::remove_dir(&share.mount);
                }
            }
            Ok(JobResult::Done(format!(
                "Disconnected from {}.",
                share.name
            )))
        }
    })();
    result.unwrap_or_else(JobResult::Failed)
}

fn fusermount(mount: &Path) -> Result<(), String> {
    let program = which("fusermount3")
        .or_else(|| which("fusermount"))
        .ok_or("fusermount is not installed")?;
    let output = std::process::Command::new(program)
        .arg("-u")
        .arg(mount)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else if String::from_utf8_lossy(&output.stderr).contains("busy") {
        Err("It is still in use. Close the files open from it first.".into())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Mounts a share, answering password prompts with `password` (empty means
/// none was given yet: a prompt then asks the user).
fn connect(address: &str, password: &str) -> Result<JobResult, String> {
    let server = Server::parse(address)?;
    let ask_again = |error: Option<&str>| {
        Ok(JobResult::NeedsPassword(
            Job::Connect {
                address: address.to_owned(),
                password: String::new(),
            },
            error.map(str::to_owned),
        ))
    };
    let mut asked = 0;
    let mut answer = |prompt: &str| {
        if prompt.contains("password") || prompt.contains("passphrase") {
            asked += 1;
            if password.is_empty() || asked > 1 {
                return Reply::Stop("password".into());
            }
            Reply::Send(password)
        } else if prompt.contains("user") || prompt.contains("login") {
            match &server.user {
                Some(user) => Reply::Send(user),
                None => Reply::Stop("user".into()),
            }
        } else if prompt.contains("domain") {
            Reply::Send("WORKGROUP")
        } else {
            Reply::Stop(prompt.to_owned())
        }
    };
    if server.scheme == "sftp"
        && let Some(sshfs) = which("sshfs")
    {
        let mount = mount_root().join(server.mount_name());
        std::fs::create_dir_all(&mount).map_err(|e| e.to_string())?;
        let remote = format!(
            "{}{}:{}",
            server
                .user
                .as_deref()
                .map_or_else(String::new, |u| format!("{u}@")),
            server.host,
            server.path
        );
        let port = server.port.unwrap_or(22).to_string();
        let target = mount.to_str().ok_or("invalid path")?;
        let talk = crystal_ui::task::converse(
            &sshfs,
            &[
                "-o",
                "StrictHostKeyChecking=accept-new,reconnect,idmap=user",
                "-p",
                &port,
                "--",
                &remote,
                target,
            ],
            &[
                "permission denied",
                "could not resolve",
                "connection refused",
                "timed out",
            ],
            &mut answer,
        )
        .map_err(|error| error.to_string())?;
        if talk.code == 0 {
            return Ok(JobResult::Opened(mount));
        }
        let _ = std::fs::remove_dir(&mount);
        return match talk.complaint.as_deref() {
            Some("password") => {
                ask_again((!password.is_empty()).then_some("That password is not right"))
            }
            Some(complaint) if complaint.to_lowercase().contains("permission denied") => {
                ask_again(Some("That password is not right"))
            }
            Some(complaint) => Err(complaint.to_owned()),
            None => Err(format!("Could not connect to {}", server.host)),
        };
    }
    if server.scheme != "sftp"
        && let Some(rclone) = which("rclone")
    {
        return rclone_mount(&rclone, &server, address, password);
    }
    let gio =
        which("gio").ok_or("Install sshfs for SFTP, or rclone for SMB, WebDAV, and FTP shares")?;
    let uri = server.uri();
    let before: Vec<PathBuf> = gvfs_root()
        .and_then(|root| std::fs::read_dir(root).ok())
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    let talk = crystal_ui::task::converse(
        &gio,
        &["mount", "--", &uri],
        &["not supported", "failed", "error"],
        &mut answer,
    )
    .map_err(|error| error.to_string())?;
    let already = talk
        .complaint
        .as_deref()
        .is_some_and(|c| c.to_lowercase().contains("already mounted"));
    if talk.code != 0 && !already {
        return match talk.complaint.as_deref() {
            Some("password") => {
                ask_again((!password.is_empty()).then_some("That password is not right"))
            }
            Some("user") => Err("Add the user name to the address: smb://name@server/share".into()),
            Some(complaint) if complaint.to_lowercase().contains("not supported") => Err(format!(
                "{} shares need the GVFS {} backend",
                server.scheme.to_uppercase(),
                server.scheme
            )),
            Some(complaint) => Err(complaint.to_owned()),
            None => Err(format!("Could not connect to {}", server.host)),
        };
    }
    // GVFS exposes the mount through its FUSE bridge.
    let mount = gvfs_root()
        .and_then(|root| std::fs::read_dir(root).ok())
        .and_then(|entries| {
            entries.flatten().map(|e| e.path()).find(|path| {
                !before.contains(path)
                    || path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(gvfs_uri)
                        .is_some_and(|found| found.contains(&server.host))
            })
        });
    match mount {
        Some(mount) => Ok(JobResult::Opened(mount)),
        None => Ok(JobResult::Done(format!(
            "Connected to {}, but GVFS's FUSE bridge (gvfsd-fuse) is not running",
            server.host
        ))),
    }
}

/// Whether rclone's error means the server wants (another) password.
pub fn rclone_wants_password(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "logon_failure",
        "logon failure",
        "access_denied",
        "access denied",
        "401",
        "unauthorized",
        "530",
        "login incorrect",
        "authentication failed",
    ]
    .iter()
    .any(|sign| error.contains(sign))
}

/// The last thing rclone said that explains a failure.
fn rclone_reason(stderr: &str) -> Option<String> {
    let line = stderr.lines().rfind(|line| !line.trim().is_empty())?;
    // `2026/11/30 10:00:00 CRITICAL: Failed to create file system for …: reason`
    let line = line.split_once(": ").map_or(line, |(_, rest)| rest);
    Some(line.trim().chars().take(200).collect())
}

/// Obscures `password` the way rclone reads it from configuration; the
/// password goes in on standard input.
fn rclone_obscure(rclone: &Path, password: &str) -> Result<String, String> {
    let mut command = std::process::Command::new(rclone);
    command
        .args(["obscure", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = crystal_sys::process::spawn(&mut command).map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        // A failed write shows as a failed exit below.
        let _ = stdin.write_all(password.as_bytes());
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    let obscured = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && !obscured.is_empty() {
        Ok(obscured)
    } else {
        Err("rclone could not take the password".into())
    }
}

/// Mounts an SMB, WebDAV, or FTP share with `rclone mount --daemon`, which
/// returns once the mount is up. Files opened for writing are staged in
/// rclone's disk cache, so programs that write in place work. rclone has no
/// prompt: without a password it tries as a guest, and an authentication
/// failure asks for one.
fn rclone_mount(
    rclone: &Path,
    server: &Server,
    address: &str,
    password: &str,
) -> Result<JobResult, String> {
    let (backend, remote) = server.rclone_remote()?;
    let mount = mount_root().join(server.mount_name());
    std::fs::create_dir_all(&mount).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(rclone);
    command
        .args([
            "mount",
            "--daemon",
            "--log-level",
            "ERROR",
            "--vfs-cache-mode",
            "writes",
            "--vfs-cache-max-age",
            "1h",
            "--vfs-cache-max-size",
            "1G",
            // Few wakeups while the share sits idle: no change polling,
            // and the write cache is trimmed every quarter hour.
            "--poll-interval",
            "0",
            "--vfs-cache-poll-interval",
            "15m",
            "--",
            &remote,
        ])
        .arg(&mount)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    if !password.is_empty() {
        let variable = format!("RCLONE_{}_PASS", backend.to_ascii_uppercase());
        command.env(variable, rclone_obscure(rclone, password)?);
    }
    let output = crystal_sys::process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .map_err(|e| e.to_string())?;
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mounted = mounts_under(&mountinfo, &mount_root())
        .iter()
        .any(|(point, kind)| *point == mount && kind == "fuse.rclone");
    if output.status.success() && mounted {
        return Ok(JobResult::Opened(mount));
    }
    let _ = std::fs::remove_dir(&mount);
    let reason = rclone_reason(&String::from_utf8_lossy(&output.stderr));
    match reason {
        Some(reason) if rclone_wants_password(&reason) => Ok(JobResult::NeedsPassword(
            Job::Connect {
                address: address.to_owned(),
                password: String::new(),
            },
            (!password.is_empty()).then(|| "That password is not right".to_owned()),
        )),
        Some(reason) => Err(reason),
        None => Err(format!("Could not connect to {}", server.host)),
    }
}

pub const BUS_SOURCE: u32 = u32::MAX - 10;
pub const UEVENT_SOURCE: u32 = u32::MAX - 11;
pub const JOB_SOURCE: u32 = u32::MAX - 12;

/// The sidebar's devices and shares and the work on them.
pub struct Volumes {
    bus: Option<Bus>,
    pending: Option<u32>,
    uevents: Option<UeventSocket>,
    job: Option<Task<JobResult>>,
    pub drives: Vec<Drive>,
    pub phones: Vec<Phone>,
    pub shares: Vec<Share>,
    /// Whether a job is running.
    pub busy: bool,
}

impl Volumes {
    pub fn open() -> Self {
        let mut this = Self {
            bus: None,
            pending: None,
            uevents: UeventSocket::open().ok(),
            job: None,
            drives: Vec::new(),
            phones: Vec::new(),
            shares: Vec::new(),
            busy: false,
        };
        if let Ok(mut bus) = Bus::open(BusKind::System) {
            let rule = format!("type='signal',sender='{UDISKS}'");
            if bus.add_match(&rule).is_ok() {
                this.bus = Some(bus);
                this.request();
            }
        }
        this.rescan_local();
        this
    }

    fn request(&mut self) {
        if self.pending.is_some() {
            return;
        }
        if let Some(bus) = &mut self.bus {
            self.pending = bus
                .call(
                    UDISKS,
                    UDISKS_PATH,
                    OBJECT_MANAGER,
                    "GetManagedObjects",
                    &[],
                )
                .ok();
        }
    }

    fn rescan_local(&mut self) {
        let root = mount_root();
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let mounted = mounts_under(&mountinfo, &root);
        self.phones = read_phones(
            Path::new("/sys/bus/usb/devices"),
            Path::new("/run/udev/data"),
        );
        for phone in &mut self.phones {
            let path = root.join(format!("phone-{}-{}", phone.bus, phone.device));
            phone.mount = mounted.iter().any(|(m, _)| *m == path).then_some(path);
        }
        self.shares = read_shares();
    }

    pub fn sources(&self) -> Vec<(u32, BorrowedFd<'_>)> {
        let mut sources = Vec::new();
        if let Some(bus) = &self.bus {
            sources.push((BUS_SOURCE, bus.as_fd()));
        }
        if let Some(uevents) = &self.uevents {
            sources.push((UEVENT_SOURCE, uevents.as_fd()));
        }
        if let Some(job) = &self.job {
            sources.push((JOB_SOURCE, job.as_fd()));
        }
        sources
    }

    pub fn start(&mut self, job: Job) {
        if self.job.is_some() {
            return;
        }
        self.job = Task::spawn("lattice-volumes", move || run_job(job)).ok();
        self.busy = self.job.is_some();
    }

    /// Handles a ready source; returns whether the sidebar changed and a
    /// finished job's result.
    pub fn ready(&mut self, id: u32) -> (bool, Option<JobResult>) {
        match id {
            BUS_SOURCE => {
                let Some(bus) = &mut self.bus else {
                    return (false, None);
                };
                let messages = match bus.receive() {
                    Ok(messages) => messages,
                    Err(_) => {
                        self.bus = None;
                        return (true, None);
                    }
                };
                let mut changed = false;
                let mut stale = false;
                for message in messages {
                    if message.reply_serial.is_some() && message.reply_serial == self.pending {
                        self.pending = None;
                        if let Some(objects) = message.args.first() {
                            let drives = parse_drives(objects);
                            changed |= drives != self.drives;
                            self.drives = drives;
                        }
                    } else if message.kind == Some(crystal_ui::dbus::Kind::Signal) {
                        stale = true;
                    }
                }
                if stale {
                    self.request();
                }
                (changed, None)
            }
            UEVENT_SOURCE => {
                let mut usb = false;
                for _ in 0..64 {
                    match self.uevents.as_mut().map(UeventSocket::read) {
                        Some(Ok(Some(event))) => usb |= event.subsystem == "usb",
                        Some(Err(_)) => {
                            self.uevents = None;
                            break;
                        }
                        _ => break,
                    }
                }
                if usb {
                    let before = self.phones.clone();
                    self.rescan_local();
                    return (before != self.phones, None);
                }
                (false, None)
            }
            JOB_SOURCE => {
                let Some(result) = self.job.as_ref().and_then(Task::take) else {
                    return (false, None);
                };
                self.job = None;
                self.busy = false;
                self.rescan_local();
                self.request();
                (true, Some(result))
            }
            _ => (false, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(entries: Vec<(&str, Value)>) -> Value {
        Value::properties(entries)
    }

    fn object(interfaces: Vec<(&str, Value)>) -> Value {
        Value::Dict {
            key: "s".into(),
            value: "a{sv}".into(),
            entries: interfaces
                .into_iter()
                .map(|(name, value)| (Value::str(name), value))
                .collect(),
        }
    }

    fn mount_points(point: &str) -> Value {
        let mut bytes = point.as_bytes().to_vec();
        bytes.push(0);
        Value::Array {
            item: "ay".into(),
            items: if point.is_empty() {
                Vec::new()
            } else {
                vec![Value::bytes(&bytes)]
            },
        }
    }

    #[test]
    fn lists_removable_and_locked_drives_but_not_the_system() {
        let usb_drive = "/org/freedesktop/UDisks2/drives/SanDisk";
        let objects = Value::Dict {
            key: "o".into(),
            value: "a{sa{sv}}".into(),
            entries: vec![
                (
                    Value::path(usb_drive),
                    object(vec![(
                        DRIVE,
                        props(vec![
                            ("Removable", Value::Bool(true)),
                            ("Ejectable", Value::Bool(false)),
                            ("CanPowerOff", Value::Bool(true)),
                            ("Model", Value::str("Ultra Fit")),
                            ("ConnectionBus", Value::str("usb")),
                        ]),
                    )]),
                ),
                (
                    Value::path("/org/freedesktop/UDisks2/block_devices/sda1"),
                    object(vec![
                        (
                            BLOCK,
                            props(vec![
                                ("IdLabel", Value::str("PHOTOS")),
                                ("Size", Value::U64(32_000_000_000)),
                                ("Drive", Value::path(usb_drive)),
                                ("HintSystem", Value::Bool(false)),
                                ("CryptoBackingDevice", Value::path("/")),
                            ]),
                        ),
                        (
                            FILESYSTEM,
                            props(vec![("MountPoints", mount_points("/run/media/ada/PHOTOS"))]),
                        ),
                    ]),
                ),
                (
                    Value::path("/org/freedesktop/UDisks2/block_devices/sda2"),
                    object(vec![
                        (
                            BLOCK,
                            props(vec![
                                ("IdLabel", Value::str("")),
                                ("Size", Value::U64(64_000_000_000)),
                                ("Drive", Value::path(usb_drive)),
                                ("CryptoBackingDevice", Value::path("/")),
                            ]),
                        ),
                        (ENCRYPTED, props(vec![])),
                    ]),
                ),
                (
                    Value::path("/org/freedesktop/UDisks2/block_devices/nvme0n1p2"),
                    object(vec![
                        (
                            BLOCK,
                            props(vec![
                                ("HintSystem", Value::Bool(true)),
                                ("Drive", Value::path("/org/freedesktop/UDisks2/drives/nvme")),
                            ]),
                        ),
                        (FILESYSTEM, props(vec![("MountPoints", mount_points("/"))])),
                    ]),
                ),
            ],
        };
        let drives = parse_drives(&objects);
        assert_eq!(drives.len(), 2, "{drives:?}");
        let photos = drives.iter().find(|d| d.label == "PHOTOS").unwrap();
        assert_eq!(
            photos.mount.as_deref(),
            Some(Path::new("/run/media/ada/PHOTOS"))
        );
        assert!(photos.ejectable && !photos.locked);
        let locked = drives.iter().find(|d| d.locked).unwrap();
        assert_eq!(locked.label, "Ultra Fit");
    }

    #[test]
    fn parses_server_addresses() {
        let server = Server::parse("sftp://ada@example.org:2222/srv/files").unwrap();
        assert_eq!(server.user.as_deref(), Some("ada"));
        assert_eq!(server.port, Some(2222));
        assert_eq!(server.path, "/srv/files");
        assert_eq!(server.uri(), "sftp://ada@example.org:2222/srv/files");
        assert_eq!(Server::parse("nas.local").unwrap().scheme, "sftp");
        assert_eq!(
            Server::parse("https://cloud.example/dav").unwrap().scheme,
            "davs"
        );
        assert_eq!(
            Server::parse("smb://nas/share").unwrap().uri(),
            "smb://nas/share"
        );
        assert!(Server::parse("gopher://x").is_err());
        assert!(Server::parse("sftp://-oProxyCommand=x").is_err());
        assert!(Server::parse("a b").is_err());
        assert!(Server::parse("sftp://x:notaport").is_err());
    }

    #[test]
    fn builds_rclone_remotes() {
        let remote = |text: &str| Server::parse(text).unwrap().rclone_remote();
        assert_eq!(
            remote("smb://ada@nas/media/photos"),
            Ok(("smb", ":smb,host=nas,user=ada:media/photos".to_owned()))
        );
        assert!(remote("smb://nas").is_err());
        assert_eq!(
            remote("davs://ada@cloud.example.org:8443/remote.php/dav"),
            Ok((
                "webdav",
                ":webdav,url='https://cloud.example.org:8443/remote.php/dav',user=ada:".to_owned()
            ))
        );
        assert_eq!(
            remote("ftps://files.example.org:990/pub"),
            Ok((
                "ftp",
                ":ftp,host=files.example.org,tls=true,port=990:pub".to_owned()
            ))
        );
        assert!(remote("sftp://host").is_err());
        assert_eq!(quote_option("it's:here"), "'it''s:here'");
        assert_eq!(
            Server::parse("smb://ada@nas/media/photos")
                .unwrap()
                .mount_name(),
            "smb ada@nas media photos"
        );
        assert_eq!(Server::parse("ada@host").unwrap().mount_name(), "ada@host");
    }

    #[test]
    fn reads_rclone_failures() {
        let stderr = "2026/11/30 10:00:00 CRITICAL: Failed to create file system for \
                      \":smb,host=nas:media\": couldn't connect SMB: response error: \
                      The attempted logon is invalid (STATUS_LOGON_FAILURE)\n";
        let reason = rclone_reason(stderr).unwrap();
        assert!(reason.starts_with("Failed to create file system"));
        assert!(rclone_wants_password(&reason));
        assert!(!rclone_wants_password("dial tcp: lookup nas: no such host"));
        assert_eq!(rclone_reason("\n"), None);
    }

    #[test]
    fn reads_gvfs_names_and_mounts() {
        assert_eq!(
            gvfs_uri("sftp:host=example.org,user=ada").as_deref(),
            Some("sftp://ada@example.org")
        );
        assert_eq!(
            gvfs_uri("smb-share:server=nas,share=media").as_deref(),
            Some("smb-share://nas/media")
        );
        assert_eq!(gvfs_uri("nonsense"), None);
        let info = "60 46 0:50 / /run/user/1000/crystal/mounts/ada@host rw - fuse.sshfs ada@host: rw\n\
            61 46 0:51 / /mnt/other rw - ext4 /dev/sdb1 rw\n";
        let mounts = mounts_under(info, Path::new("/run/user/1000/crystal/mounts"));
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].1, "fuse.sshfs");
        assert_eq!(size_label(32_000_000_000), "32 GB");
        assert_eq!(size_label(1_500_000), "1.5 MB");
    }

    #[test]
    fn finds_mtp_phones_in_the_udev_database() {
        let root = std::env::temp_dir().join(format!("lattice-mtp-{}", std::process::id()));
        let usb = root.join("usb/1-2");
        let udev = root.join("udev");
        std::fs::create_dir_all(&usb).unwrap();
        std::fs::create_dir_all(&udev).unwrap();
        std::fs::write(usb.join("busnum"), "1\n").unwrap();
        std::fs::write(usb.join("devnum"), "5\n").unwrap();
        std::fs::write(
            udev.join("c189:4"),
            "E:ID_MTP_DEVICE=1\nE:ID_MODEL=Pixel_8\n",
        )
        .unwrap();
        let phones = read_phones(&root.join("usb"), &udev);
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].name, "Pixel 8");
        assert_eq!((phones[0].bus, phones[0].device), (1, 5));
        let _ = std::fs::remove_dir_all(&root);
    }
}
