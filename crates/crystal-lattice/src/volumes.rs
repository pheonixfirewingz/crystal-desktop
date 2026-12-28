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
//!   read from standard input) in a configuration file only the user can
//!   read, deleted once the share is mounted. A password is never put on a
//!   command line or in an environment. Lattice zeroes the copies it can
//!   reach: the prompt reply, the sent D-Bus message, the configuration
//!   text, its own strings.
//!
//! Only a Files window holds any of this; the desktop icons never do.

use crate::files::which;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::secret::SecretString;
use crystal_sys::uevent::UeventSocket;
use crystal_ui::dbus::{Bus, BusKind, Message, Value};
use crystal_ui::task::{Reply, Task};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
pub(crate) struct Drive {
    /// The UDisks2 block object.
    pub(crate) object: String,
    pub(crate) label: String,
    pub(crate) mount: Option<PathBuf>,
    /// An encrypted volume that is not unlocked yet.
    pub(crate) locked: bool,
    /// The drive object, for eject and power off.
    pub(crate) drive: Option<String>,
    pub(crate) ejectable: bool,
    /// For an unlocked filesystem: the encrypted volume to lock again.
    pub(crate) backing: Option<String>,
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
    crystal_sys::dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("crystal/mounts")
}

fn gvfs_root() -> Option<PathBuf> {
    crystal_sys::dirs::runtime_dir().map(|dir| dir.join("gvfs"))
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

/// A change to drives or shares. A password stays in a [`SecretString`],
/// zeroed when the job is done.
#[derive(Debug)]
pub enum Job {
    Mount(String),
    Unlock {
        object: String,
        password: SecretString,
    },
    Unmount(Drive),
    Eject(Drive),
    OpenPhone(Phone),
    ClosePhone(PathBuf),
    Connect {
        address: String,
        password: SecretString,
        /// An SFTP server's host keys the user agreed to trust: they go in
        /// `~/.ssh/known_hosts` before connecting.
        host_keys: Option<String>,
    },
    Disconnect(Share),
}

#[derive(Debug)]
pub enum JobResult {
    /// Mounted (or connected) here: open it.
    Opened(PathBuf),
    Done(String),
    /// The share or volume wants a password; ask and retry.
    NeedsPassword(Job, Option<String>),
    /// An SFTP server this computer has never seen: show its key
    /// fingerprints and ask before trusting it. `job` carries the keys.
    TrustHost {
        job: Job,
        host: String,
        fingerprints: Vec<String>,
    },
    Failed(String),
}

fn udisks_call(
    bus: &mut Bus,
    path: &str,
    interface: &str,
    member: &str,
    args: &[Value],
) -> Result<Message, String> {
    udisks_reply(bus.call_wait(UDISKS, path, interface, member, args, CALL_TIMEOUT))
}

/// [`udisks_call`] with a password in `args`: the sent message is zeroed.
fn udisks_call_secret(
    bus: &mut Bus,
    path: &str,
    interface: &str,
    member: &str,
    args: &[Value],
) -> Result<Message, String> {
    udisks_reply(bus.call_wait_secret(UDISKS, path, interface, member, args, CALL_TIMEOUT))
}

fn udisks_reply(reply: io::Result<Message>) -> Result<Message, String> {
    reply.map_err(|error| {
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
    execute_job(&job).unwrap_or_else(JobResult::Failed)
}

fn execute_job(job: &Job) -> Result<JobResult, String> {
    let system_bus = || Bus::open(BusKind::System).map_err(|e| e.to_string());
    match job {
        Job::Mount(object) => {
            let mut bus = system_bus()?;
            Ok(JobResult::Opened(mount_object(&mut bus, object)?))
        }
        Job::Unlock { object, password } => {
            let mut bus = system_bus()?;
            let mut args = [Value::str(password.as_str()), no_options()];
            // The encoded message is zeroed once sent, and the copy in the
            // argument here.
            let reply = udisks_call_secret(&mut bus, object, ENCRYPTED, "Unlock", &args);
            if let Value::Str(copy) = &mut args[0] {
                crystal_sys::secret::wipe_text(copy);
            }
            let reply = match reply {
                Ok(reply) => reply,
                Err(error) if error.to_lowercase().contains("passphrase") => {
                    return Ok(JobResult::NeedsPassword(
                        Job::Unlock {
                            object: object.clone(),
                            password: SecretString::default(),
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
        Job::Connect {
            address,
            password,
            host_keys,
        } => connect(address, password.as_str(), host_keys.as_deref()),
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
    }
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

/// How long `ssh-keyscan` waits for a server's keys.
const KEYSCAN_TIMEOUT_SECONDS: &str = "5";

/// The name an SFTP server goes by in `known_hosts`.
fn known_hosts_name(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

fn user_known_hosts() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join(".ssh/known_hosts"))
}

/// How long `ssh -G` may take to print the configuration (a `Match exec`
/// in it runs a command).
const SSH_CONFIG_TIMEOUT: Duration = Duration::from_secs(5);
/// The most of `ssh -G`'s output read.
const MAX_SSH_CONFIG: usize = 64 * 1024;

/// What OpenSSH's configuration says about connecting to a server.
#[derive(Debug, Default, PartialEq, Eq)]
struct SshTarget {
    /// The host ssh connects to (`HostName`) and its port.
    host: String,
    port: u16,
    /// `HostKeyAlias`: the name its keys go under instead.
    alias: Option<String>,
    /// `UserKnownHostsFile`s (new keys go in the first) and
    /// `GlobalKnownHostsFile`s.
    user_files: Vec<PathBuf>,
    global_files: Vec<PathBuf>,
}

impl SshTarget {
    /// OpenSSH's defaults, when its configuration cannot be read.
    fn fallback(host: &str, port: u16) -> Self {
        Self {
            host: host.to_owned(),
            port,
            alias: None,
            user_files: user_known_hosts().into_iter().collect(),
            global_files: vec![PathBuf::from("/etc/ssh/ssh_known_hosts")],
        }
    }

    /// Reads `ssh -G` output, which has expanded `~` and `%` tokens.
    fn parse(config: &str, host: &str, port: u16) -> Self {
        let mut target = Self {
            host: host.to_owned(),
            port,
            ..Self::default()
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let files = |value: &str| -> Vec<PathBuf> {
            value
                .split_whitespace()
                .filter(|file| !file.eq_ignore_ascii_case("none"))
                .map(|file| match (file.strip_prefix("~/"), &home) {
                    (Some(rest), Some(home)) => home.join(rest),
                    _ => PathBuf::from(file),
                })
                .collect()
        };
        for line in config.lines() {
            let Some((key, value)) = line.trim().split_once(' ') else {
                continue;
            };
            let value = value.trim();
            match key.to_ascii_lowercase().as_str() {
                "hostname" if !value.is_empty() => target.host = value.to_owned(),
                "port" => target.port = value.parse().unwrap_or(port),
                "hostkeyalias" if !value.is_empty() && value != "none" => {
                    target.alias = Some(value.to_owned());
                }
                "userknownhostsfile" => target.user_files = files(value),
                "globalknownhostsfile" => target.global_files = files(value),
                _ => {}
            }
        }
        target
    }

    /// The name the server's keys go under in `known_hosts`.
    fn known_name(&self) -> String {
        self.alias
            .clone()
            .unwrap_or_else(|| known_hosts_name(&self.host, self.port))
    }
}

/// Asks `ssh -G` how it would connect to `host`, waiting at most
/// [`SSH_CONFIG_TIMEOUT`]; the child is always reaped.
fn ssh_target(host: &str, port: u16, user: Option<&str>) -> SshTarget {
    use crystal_sys::fd::AsFd;
    use std::io::Read;
    let Some(ssh) = which("ssh") else {
        return SshTarget::fallback(host, port);
    };
    let mut command = std::process::Command::new(ssh);
    command.arg("-G").arg("-p").arg(port.to_string());
    if let Some(user) = user {
        command.arg("-l").arg(user);
    }
    command
        .arg("--")
        .arg(host)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = crystal_sys::process::spawn(&mut command) else {
        return SshTarget::fallback(host, port);
    };
    let mut output = Vec::new();
    let deadline = Instant::now() + SSH_CONFIG_TIMEOUT;
    let mut complete = false;
    if let Some(mut stdout) = child.stdout.take() {
        let mut chunk = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || output.len() >= MAX_SSH_CONFIG {
                break;
            }
            let mut fds = [crystal_sys::poll::PollFd::readable(stdout.as_fd())];
            if crystal_sys::poll::wait(&mut fds, Some(remaining)).unwrap_or(0) == 0 {
                continue;
            }
            match stdout.read(&mut chunk) {
                Ok(0) => {
                    complete = true;
                    break;
                }
                Ok(read) => output.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    if !complete {
        let _ = child.kill();
    }
    let success = child.wait().is_ok_and(|status| status.success());
    if !complete || !success {
        return SshTarget::fallback(host, port);
    }
    SshTarget::parse(&String::from_utf8_lossy(&output), host, port)
}

/// Whether OpenSSH already knows a key for `name` in one of `files`
/// (the configured user and global `known_hosts`).
fn host_known(ssh_keygen: &Path, name: &str, files: &[PathBuf]) -> bool {
    files.iter().any(|file| {
        file.is_file()
            && std::process::Command::new(ssh_keygen)
                .arg("-F")
                .arg(name)
                .arg("-f")
                .arg(file)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
    })
}

/// The `known_hosts` lines `ssh-keyscan` prints for a server.
fn host_key_lines(scan: &str) -> String {
    let mut keys = String::new();
    for line in scan.lines() {
        let line = line.trim();
        if !line.is_empty() && !line.starts_with('#') {
            keys.push_str(line);
            keys.push('\n');
        }
    }
    keys
}

/// `ssh-keygen -l` output as "ED25519 SHA256:…" lines.
fn fingerprint_lines(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            // `256 SHA256:abc… host (ED25519)`
            let mut words = line.split_whitespace();
            let fingerprint = words.nth(1)?;
            let kind = line.rsplit_once('(')?.1.trim_end_matches(')');
            Some(format!("{kind} {fingerprint}"))
        })
        .collect()
}

/// Asks the server for its host keys and fingerprints them.
fn scan_host(ssh_keygen: &Path, host: &str, port: u16) -> Result<(String, Vec<String>), String> {
    use std::io::Write;
    let keyscan = which("ssh-keyscan").ok_or("ssh-keyscan (OpenSSH) is not installed")?;
    let scan = std::process::Command::new(keyscan)
        .args([
            "-T",
            KEYSCAN_TIMEOUT_SECONDS,
            "-p",
            &port.to_string(),
            "--",
            host,
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let keys = host_key_lines(&String::from_utf8_lossy(&scan.stdout));
    if keys.is_empty() {
        return Err(format!("Could not reach {host}"));
    }
    let mut command = std::process::Command::new(ssh_keygen);
    command
        .args(["-l", "-f", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = crystal_sys::process::spawn(&mut command).map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        // A failed write shows as no fingerprints below.
        let _ = stdin.write_all(keys.as_bytes());
    }
    let listing = child.wait_with_output().map_err(|e| e.to_string())?;
    let fingerprints = fingerprint_lines(&String::from_utf8_lossy(&listing.stdout));
    if fingerprints.is_empty() {
        return Err(format!("{host} sent no host key OpenSSH can read"));
    }
    Ok((keys, fingerprints))
}

/// The keys `ssh-keyscan` printed, under `name` (a `HostKeyAlias`)
/// instead of the scanned host.
fn keys_named(keys: &str, name: &str) -> String {
    let mut named = String::new();
    for line in keys.lines() {
        if let Some((_, key)) = line.split_once(char::is_whitespace) {
            named.push_str(name);
            named.push(' ');
            named.push_str(key.trim_start());
            named.push('\n');
        }
    }
    named
}

/// Adds trusted host keys to `path` (the first `UserKnownHostsFile`),
/// making `~/.ssh` (0700) and the file (0600) when they are missing.
fn remember_host_keys(keys: &str, path: &Path) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let ssh = path.parent().ok_or("invalid path")?;
    if !ssh.is_dir() {
        crystal_sys::fs::create_private_dir(ssh).map_err(|e| e.to_string())?;
    }
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            crystal_sys::fs::create_private_file(path).map_err(|e| e.to_string())?
        }
        Err(error) => return Err(error.to_string()),
    };
    // Keep the last entry whole when the file lacks a final newline.
    let mut last = *b"\n";
    if file.seek(SeekFrom::End(-1)).is_ok() {
        let _ = file.read_exact(&mut last);
    }
    let separator = if last[0] == b'\n' { "" } else { "\n" };
    file.write_all(format!("{separator}{keys}").as_bytes())
        .map_err(|e| e.to_string())
}

/// Mounts a share, answering password prompts with `password` (empty means
/// none was given yet: a prompt then asks the user). An SFTP server whose
/// host key is unknown is not connected to until the user trusts the key
/// fingerprints: `host_keys` are the keys they agreed to.
fn connect(address: &str, password: &str, host_keys: Option<&str>) -> Result<JobResult, String> {
    let server = Server::parse(address)?;
    let ask_again = |error: Option<&str>| {
        Ok(JobResult::NeedsPassword(
            Job::Connect {
                address: address.to_owned(),
                password: SecretString::default(),
                host_keys: None,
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
        let ssh_keygen = which("ssh-keygen").ok_or("ssh-keygen (OpenSSH) is not installed")?;
        let port = server.port.unwrap_or(22);
        // The known_hosts files and names ssh (under sshfs) will check.
        let target = ssh_target(&server.host, port, server.user.as_deref());
        let files: Vec<PathBuf> = target
            .user_files
            .iter()
            .chain(&target.global_files)
            .cloned()
            .collect();
        match host_keys {
            Some(keys) => {
                let path = target
                    .user_files
                    .first()
                    .ok_or("ssh is set up with no UserKnownHostsFile to add the key to")?;
                match &target.alias {
                    Some(alias) => remember_host_keys(&keys_named(keys, alias), path)?,
                    None => remember_host_keys(keys, path)?,
                }
            }
            None if !host_known(&ssh_keygen, &target.known_name(), &files) => {
                let (keys, fingerprints) = scan_host(&ssh_keygen, &target.host, target.port)?;
                return Ok(JobResult::TrustHost {
                    job: Job::Connect {
                        address: address.to_owned(),
                        password: SecretString::new(password.to_owned()),
                        host_keys: Some(keys),
                    },
                    host: server.host.clone(),
                    fingerprints,
                });
            }
            None => {}
        }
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
        let port = port.to_string();
        let target = mount.to_str().ok_or("invalid path")?;
        let talk = crystal_ui::task::converse(
            &sshfs,
            &[
                "-o",
                // The key is in known_hosts by now; a different one is refused.
                "StrictHostKeyChecking=yes,reconnect,idmap=user",
                "-p",
                &port,
                "--",
                &remote,
                target,
            ],
            &[
                "permission denied",
                "host key verification failed",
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
fn rclone_obscure(rclone: &Path, password: &str) -> Result<SecretString, String> {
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
    let mut output = child.wait_with_output().map_err(|e| e.to_string())?;
    let obscured = SecretString::new(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    crystal_sys::secret::zeroize(&mut output.stdout);
    if output.status.success() && !obscured.is_empty() {
        Ok(obscured)
    } else {
        Err("rclone could not take the password".into())
    }
}

/// The name of the remote an [`RcloneConfig`] defines.
const RCLONE_REMOTE: &str = "crystal";

/// Configuration files this old are from a Lattice that ended mid-mount
/// (`rclone mount --daemon` gives up after a minute).
const RCLONE_CONFIG_MAX_AGE: Duration = Duration::from_secs(300);

/// Where [`RcloneConfig`]s live: a directory only the user may enter, in
/// the runtime directory (memory, cleared at logout).
fn rclone_config_dir() -> PathBuf {
    mount_root().with_file_name("rclone")
}

/// A one-mount rclone configuration: a remote of the share's backend with
/// its obscured password, in a file only the user may read. `rclone mount
/// --daemon` reads it, and so does the daemon it starts, which inherits
/// only the command line and environment (both readable by the user's
/// other processes for as long as the mount lasts). The file is deleted
/// when this is dropped, once the mount is up; rclone keeps its copy in
/// memory.
struct RcloneConfig {
    path: PathBuf,
}

impl RcloneConfig {
    fn write(dir: &Path, backend: &str, obscured: &SecretString) -> io::Result<Self> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        match crystal_sys::fs::create_private_dir(dir) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        sweep_rclone_configs(dir);
        let path = dir.join(format!(
            "{}-{}.conf",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = crystal_sys::fs::create_private_file(&path)?;
        // Deletes the file if writing fails.
        let config = Self { path };
        let parts = [
            "[",
            RCLONE_REMOTE,
            "]\ntype = ",
            backend,
            "\npass = ",
            obscured.as_str(),
            "\n",
        ];
        // Sized up front, so no reallocation leaves a copy behind.
        let mut text = String::with_capacity(parts.iter().map(|part| part.len()).sum());
        parts.iter().for_each(|part| text.push_str(part));
        let text = SecretString::new(text);
        file.write_all(text.as_bytes())?;
        Ok(config)
    }

    /// An on-the-fly `remote` (`:backend,options:path`) as the configured
    /// remote with the same options and path.
    fn remote(remote: &str) -> String {
        let rest = remote.strip_prefix(':').unwrap_or(remote);
        let options = rest.find([',', ':']).map_or(":", |at| &rest[at..]);
        format!("{RCLONE_REMOTE}{options}")
    }
}

impl Drop for RcloneConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Deletes the configuration files a Lattice that ended mid-mount left.
fn sweep_rclone_configs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten().take(64) {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > RCLONE_CONFIG_MAX_AGE);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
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
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    // The password goes in a configuration file (see [`RcloneConfig`]),
    // never in rclone's environment or on its command line.
    let config = if password.is_empty() {
        None
    } else {
        let obscured = rclone_obscure(rclone, password)?;
        Some(
            RcloneConfig::write(&rclone_config_dir(), backend, &obscured)
                .map_err(|e| format!("Could not pass the password to rclone: {e}"))?,
        )
    };
    if let Some(config) = &config {
        command.arg("--config").arg(&config.path);
    }
    command
        .arg("--")
        .arg(if config.is_some() {
            RcloneConfig::remote(&remote)
        } else {
            remote
        })
        .arg(&mount);
    let output = crystal_sys::process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .map_err(|e| e.to_string())?;
    // `mount --daemon` returns once its daemon has mounted (or failed), so
    // both have read the file.
    drop(config);
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mounted = mounts_under(&mountinfo, &mount_root())
        .iter()
        .any(|(point, kind)| *point == mount && kind == "fuse.rclone");
    if output.status.success() && mounted {
        // Some backends (WebDAV) check the password only on the first
        // read, so a wrong one still mounts. Read the root once; if that
        // fails, take the mount down so no later attempt reuses it.
        let readable = std::fs::read_dir(&mount).and_then(|mut entries| entries.next().transpose());
        if readable.is_ok() {
            return Ok(JobResult::Opened(mount));
        }
        let _ = fusermount(&mount);
        let _ = std::fs::remove_dir(&mount);
        return Ok(JobResult::NeedsPassword(
            Job::Connect {
                address: address.to_owned(),
                password: SecretString::default(),
                host_keys: None,
            },
            Some(if password.is_empty() {
                format!("{} would not show the share's files", server.host)
            } else {
                "That password is not right".to_owned()
            }),
        ));
    }
    let _ = std::fs::remove_dir(&mount);
    let reason = rclone_reason(&String::from_utf8_lossy(&output.stderr));
    match reason {
        Some(reason) if rclone_wants_password(&reason) => Ok(JobResult::NeedsPassword(
            Job::Connect {
                address: address.to_owned(),
                password: SecretString::default(),
                host_keys: None,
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

/// Jobs waiting behind the running one.
const MAX_QUEUED_JOBS: usize = 4;

/// The sidebar's devices and shares and the work on them.
pub(crate) struct Volumes {
    bus: Option<Bus>,
    pending: Option<u32>,
    /// A UDisks signal came while `pending` was out: ask once more when
    /// it answers, however many signals came.
    stale: bool,
    uevents: Option<UeventSocket>,
    job: Option<Task<JobResult>>,
    queue: std::collections::VecDeque<Job>,
    pub(crate) drives: Vec<Drive>,
    pub(crate) phones: Vec<Phone>,
    pub(crate) shares: Vec<Share>,
}

impl Volumes {
    pub(crate) fn open() -> Self {
        let mut this = Self {
            bus: None,
            pending: None,
            stale: false,
            uevents: UeventSocket::open_subsystem("usb").ok(),
            job: None,
            queue: std::collections::VecDeque::new(),
            drives: Vec::new(),
            phones: Vec::new(),
            shares: Vec::new(),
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
            self.stale = true;
            return;
        }
        self.stale = false;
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

    /// Runs `job`, or queues it behind the running one. Returns false when
    /// the queue is full and the job was dropped.
    pub fn start(&mut self, job: Job) -> bool {
        if self.job.is_some() {
            if self.queue.len() >= MAX_QUEUED_JOBS {
                return false;
            }
            self.queue.push_back(job);
            return true;
        }
        self.job = Task::spawn("lattice-volumes", move || run_job(job)).ok();
        self.job.is_some()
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
                        stale |= self.stale;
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
                if let Some(next) = self.queue.pop_front() {
                    self.start(next);
                }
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

    #[test]
    fn host_keys_and_fingerprints_parse_from_openssh_output() {
        assert_eq!(known_hosts_name("example.org", 22), "example.org");
        assert_eq!(known_hosts_name("example.org", 2222), "[example.org]:2222");
        let scan = "# example.org:22 SSH-2.0-OpenSSH_9.9\n\
                    example.org ssh-ed25519 AAAAC3Nza\n\
                    \n\
                    example.org ecdsa-sha2-nistp256 AAAAE2Vj\n";
        assert_eq!(
            host_key_lines(scan),
            "example.org ssh-ed25519 AAAAC3Nza\nexample.org ecdsa-sha2-nistp256 AAAAE2Vj\n"
        );
        let listing = "256 SHA256:abcDEF example.org (ED25519)\n\
                       256 SHA256:xyz example.org (ECDSA)\n\
                       garbage\n";
        assert_eq!(
            fingerprint_lines(listing),
            ["ED25519 SHA256:abcDEF", "ECDSA SHA256:xyz"]
        );
    }

    #[test]
    fn jobs_queue_behind_the_running_one_up_to_a_limit() {
        let mut volumes = Volumes {
            bus: None,
            pending: None,
            stale: false,
            uevents: None,
            job: None,
            queue: std::collections::VecDeque::new(),
            drives: Vec::new(),
            phones: Vec::new(),
            shares: Vec::new(),
        };
        // Each fails at once without touching anything: not an address.
        let job = || Job::Connect {
            address: "not an address".into(),
            password: SecretString::default(),
            host_keys: None,
        };
        assert!(volumes.start(job()));
        for _ in 0..MAX_QUEUED_JOBS {
            assert!(volumes.start(job()));
        }
        assert!(!volumes.start(job()), "a full queue refuses the job");
        assert_eq!(volumes.queue.len(), MAX_QUEUED_JOBS);
    }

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
    fn rclone_passwords_go_in_a_private_file_deleted_after_the_mount() {
        let dir = std::env::temp_dir().join(format!("crystal-rclone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stale = {
            crystal_sys::fs::create_private_dir(&dir).unwrap();
            let stale = dir.join("1-0.conf");
            std::fs::write(&stale, "old").unwrap();
            let old = std::time::SystemTime::now() - RCLONE_CONFIG_MAX_AGE * 2;
            std::fs::File::options()
                .write(true)
                .open(&stale)
                .unwrap()
                .set_modified(old)
                .unwrap();
            stale
        };
        let secret = SecretString::new("obscured-text".into());
        let config = RcloneConfig::write(&dir, "smb", &secret).unwrap();
        assert!(!stale.exists(), "a file left by an ended mount is swept");
        assert_eq!(
            std::fs::read_to_string(&config.path).unwrap(),
            "[crystal]\ntype = smb\npass = obscured-text\n"
        );
        let mode = crystal_sys::fs::mode_bits(&std::fs::metadata(&config.path).unwrap());
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            crystal_sys::fs::mode_bits(&std::fs::metadata(&dir).unwrap()) & 0o777,
            0o700
        );
        let path = config.path.clone();
        drop(config);
        assert!(!path.exists());
        assert_eq!(
            RcloneConfig::remote(":smb,host=nas,user=ada:media/photos"),
            "crystal,host=nas,user=ada:media/photos"
        );
        assert_eq!(
            RcloneConfig::remote(":webdav,url='https://h/dav':"),
            "crystal,url='https://h/dav':"
        );
        assert_eq!(RcloneConfig::remote(":ftp:pub"), "crystal:pub");
        let _ = std::fs::remove_dir_all(&dir);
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
    fn reads_the_known_hosts_files_and_names_ssh_uses() {
        let config = "user ada\nhostname nas.lan\nport 2222\n\
            globalknownhostsfile /etc/ssh/ssh_known_hosts /etc/ssh/ssh_known_hosts2\n\
            userknownhostsfile /home/ada/.ssh/work_hosts none\n";
        let target = SshTarget::parse(config, "nas", 22);
        assert_eq!(target.host, "nas.lan");
        assert_eq!(target.port, 2222);
        assert_eq!(
            target.user_files,
            [PathBuf::from("/home/ada/.ssh/work_hosts")]
        );
        assert_eq!(target.global_files.len(), 2);
        assert_eq!(target.known_name(), "[nas.lan]:2222");
        let aliased = SshTarget::parse("hostkeyalias storage\n", "nas", 22);
        assert_eq!(aliased.known_name(), "storage");
        assert_eq!(aliased.host, "nas");
        assert_eq!(
            keys_named("[nas.lan]:2222 ssh-ed25519 AAAA\n", "storage"),
            "storage ssh-ed25519 AAAA\n"
        );
        // Without a readable configuration, OpenSSH's defaults.
        let fallback = SshTarget::fallback("nas", 22);
        assert_eq!(fallback.known_name(), "nas");
        assert_eq!(
            fallback.global_files,
            [PathBuf::from("/etc/ssh/ssh_known_hosts")]
        );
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
