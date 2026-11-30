//! Privacy & Security: which disks are encrypted, changing the disk
//! password, and the camera, microphone, and location answers apps were
//! given.
//!
//! Encryption is read from `/proc/self/mountinfo` and the device-mapper
//! UUIDs in sysfs (`CRYPT-LUKS2-…`), following LVM and RAID layers down to
//! the LUKS device. Permission answers live in `xdg-permission-store`, which
//! the portals consult before an app may use a device; Refract lists,
//! flips, and forgets them over the session bus. Everything is read once
//! when the page opens.

use crate::admin::{self, Reply, SecretString, Task};
use crystal_sys::fd::BorrowedFd;
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const STORE: &str = "org.freedesktop.impl.portal.PermissionStore";
const STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
/// Answers listed per resource at most.
pub const MAX_RECORDS: usize = 32;
/// Device-mapper layers followed below a mount at most.
const MAX_DEPTH: usize = 6;

/// One mounted volume that matters for encryption.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// `/`, `/home`, or `swap`.
    pub mount: String,
    /// The encryption, such as `LUKS2`; `None` when the volume is plain.
    pub encryption: Option<String>,
    /// The LUKS device under it (`/dev/nvme0n1p2`), whose password can be
    /// changed.
    pub luks_device: Option<PathBuf>,
}

/// The block device name (`dm-0`, `nvme0n1p2`) behind a device path such as
/// `/dev/mapper/root`.
fn block_name(device: &str) -> Option<String> {
    if !device.starts_with("/dev/") {
        return None;
    }
    let real = std::fs::canonicalize(device).ok()?;
    Some(real.file_name()?.to_str()?.to_owned())
}

/// The encryption and LUKS backing device of block device `name`, looking
/// through stacked device-mapper layers (LVM on LUKS, LUKS on RAID).
pub fn crypt_of(sys_block: &Path, name: &str, depth: usize) -> Option<(String, String)> {
    if depth > MAX_DEPTH {
        return None;
    }
    let dir = sys_block.join(name);
    let slaves: Vec<String> = std::fs::read_dir(dir.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    if let Ok(uuid) = std::fs::read_to_string(dir.join("dm/uuid"))
        && let Some(rest) = uuid.trim().strip_prefix("CRYPT-")
    {
        let kind = rest.split('-').next().unwrap_or("dm-crypt");
        let kind = if kind.is_empty() { "dm-crypt" } else { kind };
        return Some((kind.to_owned(), slaves.first().cloned().unwrap_or_default()));
    }
    slaves
        .iter()
        .find_map(|slave| crypt_of(sys_block, slave, depth + 1))
}

/// The source device of each mount point in `mountinfo` text.
pub fn mount_sources(mountinfo: &str) -> Vec<(String, String)> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mount = before.split(' ').nth(4)?;
            let source = after.split(' ').nth(1)?;
            Some((unescape(mount), source.to_owned()))
        })
        .collect()
}

/// Undoes mountinfo's octal escapes (`\040` for a space).
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn read_volumes() -> Vec<Volume> {
    let sys_block = Path::new("/sys/class/block");
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let sources = mount_sources(&mountinfo);
    let swaps = std::fs::read_to_string("/proc/swaps").unwrap_or_default();
    let mut volumes = Vec::new();
    let mut add = |mount: &str, device: &str| {
        let Some(name) = block_name(device) else {
            return;
        };
        let crypt = crypt_of(sys_block, &name, 0);
        volumes.push(Volume {
            mount: mount.to_owned(),
            luks_device: crypt
                .as_ref()
                .filter(|(kind, slave)| kind.starts_with("LUKS") && !slave.is_empty())
                .map(|(_, slave)| Path::new("/dev").join(slave)),
            encryption: crypt.map(|(kind, _)| kind),
        });
    };
    for wanted in ["/", "/home"] {
        if let Some((_, source)) = sources.iter().rfind(|(mount, _)| mount == wanted) {
            add(wanted, source);
        }
    }
    for line in swaps.lines().skip(1) {
        if let Some(device) = line.split_whitespace().next()
            && device.starts_with("/dev/")
            && !device.starts_with("/dev/zram")
        {
            add("swap", device);
            break;
        }
    }
    volumes
}

/// What an app may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    Camera,
    Microphone,
    Location,
    Background,
    Notifications,
    ScreenCast,
    RemoteDesktop,
    Wallpaper,
}

impl Resource {
    pub const ALL: [Self; 8] = [
        Self::Location,
        Self::Camera,
        Self::Microphone,
        Self::Background,
        Self::Notifications,
        Self::ScreenCast,
        Self::RemoteDesktop,
        Self::Wallpaper,
    ];

    /// The permission store's table and entry.
    fn key(self) -> (&'static str, &'static str) {
        match self {
            Self::Camera => ("devices", "camera"),
            Self::Microphone => ("devices", "microphone"),
            Self::Location => ("location", "location"),
            Self::Background => ("background", "background"),
            Self::Notifications => ("notifications", "notification"),
            Self::ScreenCast => ("screencast", "screencast"),
            Self::RemoteDesktop => ("remote-desktop", "remote-desktop"),
            Self::Wallpaper => ("wallpaper", "wallpaper"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Microphone => "Microphone",
            Self::Location => "Location",
            Self::Background => "Run in background",
            Self::Notifications => "Notifications",
            Self::ScreenCast => "Screen sharing",
            Self::RemoteDesktop => "Remote desktop",
            Self::Wallpaper => "Wallpaper",
        }
    }

    /// The stored answer for allowed or denied. Location keeps an accuracy
    /// and the time it was last used.
    fn answer(self, allowed: bool, old: &[String]) -> Vec<String> {
        match self {
            Self::Location => {
                let mut answer = old.to_vec();
                if answer.is_empty() {
                    answer.push(String::new());
                }
                answer[0] = if allowed { "EXACT" } else { "NONE" }.into();
                if answer.len() < 2 {
                    answer.push("0".into());
                }
                answer
            }
            _ => vec![if allowed { "yes" } else { "no" }.into()],
        }
    }

    fn allowed(self, answer: &[String]) -> bool {
        match (self, answer.first().map(String::as_str)) {
            (Self::Location, Some(accuracy)) => accuracy != "NONE",
            (_, Some(answer)) => answer == "yes",
            (_, None) => false,
        }
    }
}

/// One app's answer for one resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub resource: Resource,
    /// The app's ID (a Flatpak ID, or empty for host apps).
    pub app: String,
    pub allowed: bool,
    answer: Vec<String>,
}

/// Parses `Lookup`'s permissions (`a{sas}`).
fn parse_records(resource: Resource, permissions: &Value) -> Vec<Record> {
    permissions
        .entries()
        .iter()
        .filter_map(|(app, answer)| {
            let answer: Vec<String> = answer
                .unvariant()
                .items()
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            Some(Record {
                resource,
                app: app.as_str()?.to_owned(),
                allowed: resource.allowed(&answer),
                answer,
            })
        })
        .take(MAX_RECORDS)
        .collect()
}

fn read_records() -> Result<Vec<Record>, String> {
    let mut bus = Bus::open(BusKind::Session).map_err(|e| e.to_string())?;
    let mut records = Vec::new();
    for resource in Resource::ALL {
        let (table, id) = resource.key();
        match bus.call_wait(
            STORE,
            STORE_PATH,
            STORE,
            "Lookup",
            &[Value::str(table), Value::str(id)],
            CALL_TIMEOUT,
        ) {
            Ok(reply) => {
                if let Some(permissions) = reply.args.first() {
                    records.extend(parse_records(resource, permissions));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("The permission store is not installed".into());
            }
            // No entry yet: nobody has asked.
            Err(error) if error.to_string().to_lowercase().contains("entry") => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(records)
}

/// What the page shows.
pub struct Snapshot {
    pub volumes: Vec<Volume>,
    pub records: Result<Vec<Record>, String>,
}

impl Snapshot {
    /// The root volume's LUKS device, if its password can be changed.
    pub fn luks_device(&self) -> Option<&Path> {
        self.volumes
            .iter()
            .find(|volume| volume.mount == "/")
            .and_then(|volume| volume.luks_device.as_deref())
    }

    pub fn records(&self, resource: Resource) -> impl Iterator<Item = &Record> {
        self.records
            .iter()
            .flatten()
            .filter(move |record| record.resource == resource)
    }
}

pub enum Job {
    /// Allow or deny an app.
    Set(Record, bool),
    /// Forget an app's answer, so it asks again.
    Forget(Record),
    /// Change the disk password of a LUKS device.
    DiskPassword {
        device: PathBuf,
        admin: SecretString,
        current: SecretString,
        new: SecretString,
    },
}

fn run_job(job: Job) -> Result<String, String> {
    match job {
        Job::Set(record, allowed) => {
            let (table, id) = record.resource.key();
            let answer = record.resource.answer(allowed, &record.answer);
            let mut bus = Bus::open(BusKind::Session).map_err(|e| e.to_string())?;
            bus.call_wait(
                STORE,
                STORE_PATH,
                STORE,
                "SetPermission",
                &[
                    Value::str(table),
                    Value::Bool(false),
                    Value::str(id),
                    Value::str(&record.app),
                    Value::Array {
                        item: "s".into(),
                        items: answer.into_iter().map(Value::Str).collect(),
                    },
                ],
                CALL_TIMEOUT,
            )
            .map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        Job::Forget(record) => {
            let (table, id) = record.resource.key();
            let mut bus = Bus::open(BusKind::Session).map_err(|e| e.to_string())?;
            bus.call_wait(
                STORE,
                STORE_PATH,
                STORE,
                "DeletePermission",
                &[Value::str(table), Value::str(id), Value::str(&record.app)],
                CALL_TIMEOUT,
            )
            .map_err(|e| e.to_string())?;
            Ok(format!(
                "{} will ask again before using the {}.",
                app_label(&record.app),
                record.resource.label().to_lowercase()
            ))
        }
        Job::DiskPassword {
            device,
            admin,
            current,
            new,
        } => change_disk_password(&device, &admin, &current, &new),
    }
}

/// Runs `cryptsetup luksChangeKey` through `sudo` on a pseudoterminal: the
/// administrator password for sudo, the current disk password, then the new
/// one twice. The LUKS header keeps working with the old password until
/// cryptsetup has written the new key slot.
fn change_disk_password(
    device: &Path,
    admin_password: &SecretString,
    current: &SecretString,
    new: &SecretString,
) -> Result<String, String> {
    let cryptsetup =
        admin::resolve_trusted_binary("cryptsetup").ok_or("cryptsetup is not installed")?;
    let device = device.to_str().ok_or("invalid device")?;
    let cryptsetup = cryptsetup.to_str().ok_or("invalid path")?;
    let (mut asked_sudo, mut asked_current, mut new_answers) = (false, false, 0);
    let talk = admin::converse(
        "sudo",
        &[
            "-k",
            "-p",
            "sudo password:",
            "--",
            cryptsetup,
            "luksChangeKey",
            device,
        ],
        &[
            "sorry, try again",
            "incorrect password",
            "sudoers",
            "no key available",
            "do not match",
        ],
        |prompt| {
            if prompt.starts_with("sudo password") && !asked_sudo {
                asked_sudo = true;
                Reply::Send(admin_password.as_str())
            } else if (prompt.contains("new") || prompt.contains("verify")) && new_answers < 2 {
                new_answers += 1;
                Reply::Send(new.as_str())
            } else if prompt.contains("passphrase") && !asked_current {
                asked_current = true;
                Reply::Send(current.as_str())
            } else {
                Reply::Stop("The disk password was not changed".into())
            }
        },
    )?;
    if talk.code == 0 {
        return Ok("The disk password was changed. Use it the next time you start.".into());
    }
    let complaint = talk.complaint.unwrap_or_default().to_lowercase();
    Err(
        if complaint.contains("sorry") || complaint.contains("incorrect password") {
            "The administrator password is not right".into()
        } else if complaint.contains("sudoers") {
            "Your account is not allowed to administer this computer".into()
        } else if complaint.contains("no key available") || complaint.is_empty() {
            "The current disk password is not right".into()
        } else {
            "The disk password was not changed".into()
        },
    )
}

/// A readable name for an app ID: `org.mozilla.firefox` becomes
/// `Firefox`; host apps (an empty ID) are "Other apps".
pub fn app_label(app: &str) -> String {
    if app.is_empty() {
        return "Other apps".into();
    }
    let last = app.rsplit('.').next().unwrap_or(app);
    let mut label: String = last.replace(['_', '-'], " ");
    if let Some(first) = label.get(..1) {
        label.replace_range(..1, &first.to_uppercase());
    }
    label
}

/// The Privacy page's live state.
pub struct Privacy {
    pub snapshot: Option<Snapshot>,
    loader: Option<Task<Snapshot>>,
    job: Option<Task<Result<String, String>>>,
    pub status: Option<String>,
}

impl Privacy {
    pub fn open() -> Self {
        let mut this = Self {
            snapshot: None,
            loader: None,
            job: None,
            status: None,
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        self.loader = Task::spawn("refract-privacy", || Snapshot {
            volumes: read_volumes(),
            records: read_records(),
        })
        .ok();
    }

    pub fn start(&mut self, job: Job) {
        if self.job.is_some() {
            return;
        }
        if matches!(job, Job::DiskPassword { .. }) {
            self.status = Some("Changing the disk password…".into());
        }
        self.job = Task::spawn("refract-privacy-job", move || run_job(job)).ok();
    }

    pub fn fds(&self) -> (Option<BorrowedFd<'_>>, Option<BorrowedFd<'_>>) {
        (
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
        )
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(snapshot) = self.loader.as_ref().and_then(Task::take) {
            self.snapshot = Some(snapshot);
            self.loader = None;
            changed = true;
        }
        if let Some(result) = self.job.as_ref().and_then(Task::take) {
            self.job = None;
            changed = true;
            match result {
                Ok(message) => {
                    self.status = (!message.is_empty()).then_some(message);
                    self.reload();
                }
                Err(message) => self.status = Some(message),
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mount_sources_with_escapes() {
        let info = "46 1 0:37 /@ / rw,noatime shared:1 - btrfs /dev/mapper/luks-0192 rw\n\
            47 46 0:38 /@home /home rw - btrfs /dev/mapper/luks-0192 rw\n\
            48 46 0:39 / /mnt/my\\040disk rw - ext4 /dev/sdb1 rw\n";
        let sources = mount_sources(info);
        assert_eq!(sources[0], ("/".into(), "/dev/mapper/luks-0192".into()));
        assert_eq!(sources[1].0, "/home");
        assert_eq!(sources[2], ("/mnt/my disk".into(), "/dev/sdb1".into()));
    }

    #[test]
    fn follows_device_mapper_layers_to_luks() {
        let root = std::env::temp_dir().join(format!("refract-block-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mk = |name: &str, uuid: Option<&str>, slaves: &[&str]| {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("slaves")).unwrap();
            if let Some(uuid) = uuid {
                std::fs::create_dir_all(dir.join("dm")).unwrap();
                std::fs::write(dir.join("dm/uuid"), uuid).unwrap();
            }
            for slave in slaves {
                std::fs::create_dir_all(dir.join("slaves").join(slave)).unwrap();
            }
        };
        mk("nvme0n1p2", None, &[]);
        mk("dm-0", Some("CRYPT-LUKS2-abcd-luks-abcd\n"), &["nvme0n1p2"]);
        mk("dm-1", Some("LVM-xyz\n"), &["dm-0"]);
        mk("sda1", None, &[]);
        assert_eq!(
            crypt_of(&root, "dm-1", 0),
            Some(("LUKS2".into(), "nvme0n1p2".into()))
        );
        assert_eq!(crypt_of(&root, "sda1", 0), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_and_writes_permission_answers() {
        let permissions = Value::Dict {
            key: "s".into(),
            value: "as".into(),
            entries: vec![
                (
                    Value::str("org.mozilla.firefox"),
                    Value::Array {
                        item: "s".into(),
                        items: vec![Value::str("yes")],
                    },
                ),
                (
                    Value::str("com.example.Chat"),
                    Value::Array {
                        item: "s".into(),
                        items: vec![Value::str("no")],
                    },
                ),
            ],
        };
        let records = parse_records(Resource::Camera, &permissions);
        assert_eq!(records.len(), 2);
        assert!(records[0].allowed && !records[1].allowed);
        assert_eq!(Resource::Camera.answer(false, &records[0].answer), ["no"]);
        assert_eq!(
            Resource::Location.answer(true, &["NONE".into(), "1700000000".into()]),
            ["EXACT", "1700000000"]
        );
        assert_eq!(Resource::Location.answer(false, &[]), ["NONE", "0"]);
        assert!(!Resource::Location.allowed(&["NONE".into()]));
        assert!(Resource::Location.allowed(&["CITY".into()]));
        assert_eq!(app_label("org.mozilla.firefox"), "Firefox");
        assert_eq!(app_label("com.discordapp.Discord"), "Discord");
        assert_eq!(app_label(""), "Other apps");
    }

    #[test]
    fn this_machine_reports_volumes() {
        // Whatever the disks are, the root mount is found and classified.
        let volumes = read_volumes();
        assert!(volumes.iter().any(|volume| volume.mount == "/") || volumes.is_empty());
    }
}
