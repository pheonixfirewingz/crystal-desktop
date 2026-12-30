//! `crystal-admin`: the root helper behind Refract's administrator changes.
//!
//! Refract never sees an administrator password. It runs
//! `pkexec /usr/lib/crystal/crystal-admin ACTION ARGS…`; Polkit matches the
//! action by this file's path and its first argument (the
//! `org.freedesktop.policykit.exec.argv1` annotations in
//! `session/org.crystal.admin.policy`), asks the session's agent (Crystal's
//! shell) to authenticate an administrator, and only then starts this program
//! as root.
//!
//! Every action checks its arguments itself, so an authorization for one
//! action cannot be stretched into another: account changes refuse system
//! accounts, file writes go only to Crystal's own drop-ins, and only the
//! system's package manager runs.
//!
//! ```text
//! crystal-admin set-password USER          new password on stdin
//! crystal-admin add-user USER FULL-NAME 0|1  password on stdin; 1 = administrator
//! crystal-admin remove-user USER           the home folder is kept
//! crystal-admin set-admin USER 0|1
//! crystal-admin autologin USER|none
//! crystal-admin lid ON-BATTERY PLUGGED-IN  logind HandleLidSwitch* values
//! crystal-admin hibernate-delay DELAY      30min, 1h, 2h or 3h
//! crystal-admin disk-password DEVICE       cryptsetup asks on the terminal
//! crystal-admin system-upgrade
//! crystal-admin remove-package NAME
//! crystal-admin avatar                     the caller's own PNG on stdin
//! ```

use crystal_sys::secret::SecretString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const TRUSTED_BIN_DIRS: &[&str] = &["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
const SYSTEMD_LOGIND_DROPIN: &str = "/etc/systemd/logind.conf.d/60-crystal.conf";
const SYSTEMD_SLEEP_DROPIN: &str = "/etc/systemd/sleep.conf.d/60-crystal.conf";
const ELOGIND_LOGIND_DROPIN: &str = "/etc/elogind/logind.conf.d/60-crystal.conf";
const ELOGIND_SLEEP_DROPIN: &str = "/etc/elogind/sleep.conf.d/60-crystal.conf";
const ELOGIND_PID_FILE: &str = "/run/elogind.pid";
const LID_ACTIONS: [&str; 6] = [
    "suspend",
    "suspend-then-hibernate",
    "hibernate",
    "lock",
    "poweroff",
    "ignore",
];
const HIBERNATE_DELAYS: [&str; 4] = ["30min", "1h", "2h", "3h"];
/// Where the login screen reads profile pictures (it cannot read home
/// folders). The AccountsService layout, so other login managers find them.
const AVATAR_DIR: &str = "/var/lib/AccountsService/icons";
/// Largest picture accepted, as in Refract.
const MAX_AVATAR: usize = 4 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Longest password read from stdin.
const MAX_SECRET: usize = 1024;
/// Present on Crystal Linux, whose `/usr` is a read-only image: the system
/// updates by rebuilding that image (`crystal-update.service`), and there
/// are no packages to upgrade or remove in place.
const IMAGE_UPDATER: &str = "/usr/lib/crystal-linux/crystal-update-run";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // pkexec sets PKEXEC_UID; anything else is not an authorized run.
    if std::env::var_os("PKEXEC_UID").is_none() {
        eprintln!("crystal-admin: run through pkexec");
        return ExitCode::from(2);
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err @ Error::Usage) => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
        Err(err @ Error::Failed(_)) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Error {
    Usage,
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage => f.write_str("crystal-admin: invalid arguments"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

type Result<T = ()> = std::result::Result<T, Error>;

fn run(args: &[&str]) -> Result {
    match args {
        ["set-password", user] => {
            human_account(user)?;
            let password = read_secret()?;
            chpasswd(user, &password)
        }
        ["add-user", user, full_name, admin @ ("0" | "1")] => {
            add_user(user, full_name, *admin == "1")
        }
        ["remove-user", user] => {
            human_account(user)?;
            if caller_name().as_deref() == Some(*user) {
                return Err(Error::Failed("You cannot remove your own account".into()));
            }
            tool("userdel", &["--", user], None)
        }
        ["set-admin", user, admin @ ("0" | "1")] => {
            human_account(user)?;
            let group = admin_group().ok_or_else(no_admin_group)?;
            let flag = if *admin == "1" { "-a" } else { "-d" };
            tool("gpasswd", &[flag, user, &group], None)
        }
        ["autologin", user] => autologin(user),
        ["lid", battery, plugged] => {
            if !LID_ACTIONS.contains(battery) || !LID_ACTIONS.contains(plugged) {
                return Err(Error::Usage);
            }
            let backend = LogindBackend::detect();
            write_root_file(backend.logind_dropin(), &logind_dropin(battery, plugged))?;
            // logind and elogind both reread their configuration on SIGHUP.
            reload_logind(backend)
        }
        ["hibernate-delay", delay] => {
            if !HIBERNATE_DELAYS.contains(delay) {
                return Err(Error::Usage);
            }
            let backend = LogindBackend::detect();
            write_root_file(backend.sleep_dropin(), &sleep_dropin(delay))
        }
        ["disk-password", device] => disk_password(device),
        ["system-upgrade"] => system_upgrade(),
        ["remove-package", name] => remove_package(name),
        ["avatar"] => set_avatar(),
        _ => Err(Error::Usage),
    }
}

fn add_user(user: &str, full_name: &str, is_admin: bool) -> Result {
    if !valid_user_name(user) || !valid_full_name(full_name) {
        return Err(Error::Usage);
    }
    if account(user).is_some() {
        return Err(Error::Failed(format!("{user} already exists")));
    }
    let password = read_secret()?;
    // `video` lets the session drive backlight, power modes and sleep
    // (session/90-crystal-power.rules). Input devices come from logind's
    // seat ACL for the active session instead of the `input` group, which
    // would let background sessions read keystrokes.
    let mut groups: Vec<String> = group_exists("video")
        .then(|| "video".to_owned())
        .into_iter()
        .collect();
    if is_admin {
        groups.push(admin_group().ok_or_else(no_admin_group)?);
    }
    let groups = groups.join(",");
    let mut useradd = vec!["-m", "-c", full_name];
    if !groups.is_empty() {
        useradd.extend(["-G", &groups]);
    }
    useradd.extend(["--", user]);
    tool("useradd", &useradd, None)?;
    chpasswd(user, &password)
}

fn autologin(user: &str) -> Result {
    if user != "none" {
        human_account(user)?;
    }
    let greeter = [
        "/usr/lib/crystal/crystal-greeter",
        "/usr/bin/crystal-greeter",
    ]
    .into_iter()
    .map(Path::new)
    .find(|path| path.is_file())
    .ok_or_else(|| Error::Failed("Crystal's login manager is not installed".into()))?;
    status(Command::new(greeter).args(["--set", "autologin", user]))
}

fn disk_password(device: &str) -> Result {
    let device = block_device(device)?;
    let cryptsetup = trusted("cryptsetup")?;
    let quiet = Command::new(&cryptsetup)
        .args(["isLuks", "--"])
        .arg(&device)
        .stdin(Stdio::null())
        .status()?;
    if !quiet.success() {
        return Err(Error::Failed("That disk is not encrypted".into()));
    }
    // cryptsetup asks for the current and new passwords on the
    // terminal Refract opened for this run.
    status(
        Command::new(cryptsetup)
            .args(["luksChangeKey", "--"])
            .arg(&device),
    )
}

fn system_upgrade() -> Result {
    if Path::new(IMAGE_UPDATER).is_file() {
        if Path::new("/run/systemd/system").is_dir()
            && let Ok(systemctl) = trusted("systemctl")
        {
            return status(Command::new(systemctl).args(["start", "crystal-update.service"]));
        }
        return status(&mut Command::new(IMAGE_UPDATER));
    }
    let pm = PackageManager::detect()?;
    status(
        Command::new(trusted(pm.program())?)
            .args(pm.upgrade_args())
            .env("DEBIAN_FRONTEND", "noninteractive"),
    )
}

fn remove_package(name: &str) -> Result {
    if !crystal_sys::packages::valid_name(name) {
        return Err(Error::Usage);
    }
    if Path::new(IMAGE_UPDATER).is_file() {
        return Err(Error::Failed(
            "System packages are part of the read-only system image".into(),
        ));
    }
    let pm = PackageManager::detect()?;
    status(
        Command::new(trusted(pm.program())?)
            .args(pm.remove_prefix())
            .arg(name)
            .env("DEBIAN_FRONTEND", "noninteractive"),
    )
}

fn set_avatar() -> Result {
    // Only the caller's own picture: the name never comes from an
    // argument, and the image comes from stdin, not a path root
    // would follow.
    let user = caller_name().ok_or(Error::Usage)?;
    human_account(&user)?;
    let mut image = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_AVATAR as u64 + 1)
        .read_to_end(&mut image)?;
    if !valid_avatar(&image) {
        return Err(Error::Failed(
            "The picture is not a PNG image smaller than 4 MB".into(),
        ));
    }
    write_avatar(&user, &image)
}

fn valid_avatar(image: &[u8]) -> bool {
    image.len() <= MAX_AVATAR && image.starts_with(PNG_SIGNATURE)
}

/// Replaces `AVATAR_DIR/USER` whole, readable by the login screen.
fn write_avatar(user: &str, image: &[u8]) -> Result {
    let dir = Path::new(AVATAR_DIR);
    std::fs::create_dir_all(dir)?;
    crystal_sys::fs::set_mode(dir, 0o755)?;
    Ok(crystal_sys::fs::write_atomic(
        &dir.join(user),
        image,
        Some(0o644),
    )?)
}

fn no_admin_group() -> Error {
    Error::Failed("This system has no administrators group (wheel or sudo)".into())
}

/// A system binary from a root-only directory, never from `$PATH`.
fn trusted(name: &str) -> Result<PathBuf> {
    TRUSTED_BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| Error::Failed(format!("{name} is not installed")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackageManager {
    Pacman,
    AptGet,
    Dnf,
}

impl PackageManager {
    const ALL: [Self; 3] = [Self::Pacman, Self::AptGet, Self::Dnf];

    fn detect() -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|pm| trusted(pm.program()).is_ok())
            .ok_or_else(|| Error::Failed("No supported package manager found".into()))
    }

    const fn program(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::AptGet => "apt-get",
            Self::Dnf => "dnf",
        }
    }

    const fn upgrade_args(self) -> &'static [&'static str] {
        match self {
            Self::Pacman => &["-Syu", "--noconfirm"],
            Self::AptGet | Self::Dnf => &["upgrade", "-y"],
        }
    }

    const fn remove_prefix(self) -> &'static [&'static str] {
        match self {
            Self::Pacman => &["-Rs", "--noconfirm", "--"],
            Self::AptGet | Self::Dnf => &["remove", "-y", "--"],
        }
    }
}

/// Runs a command with the helper's own stdout and stderr, which Refract
/// reads for progress and the error message.
fn status(command: &mut Command) -> Result {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Failed(format!(
            "The command failed (exit {})",
            status.code().unwrap_or(-1)
        )))
    }
}

/// Runs a trusted tool, optionally writing `input` to its stdin.
fn tool(name: &str, args: &[&str], input: Option<&[u8]>) -> Result {
    let mut command = Command::new(trusted(name)?);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null());
    let mut child = crystal_sys::process::spawn(&mut command)?;
    let write_err = if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(input).err()
    } else {
        None
    };
    let status = child.wait()?;
    if !status.success() {
        return Err(Error::Failed(format!(
            "{name} failed (exit {})",
            status.code().unwrap_or(-1)
        )));
    }
    if let Some(err) = write_err {
        return Err(err.into());
    }
    Ok(())
}

fn chpasswd(user: &str, password: &SecretString) -> Result {
    let mut line = SecretString::with_limit(user.len() + password.len() + 2);
    line.push_str(user);
    line.push(':');
    line.push_str(password.as_str());
    line.push('\n');
    tool("chpasswd", &[], Some(line.as_bytes()))
}

fn read_secret() -> Result<SecretString> {
    let line = SecretString::read_line(&mut io::stdin().lock(), MAX_SECRET)
        .map_err(|_| Error::Failed("The password is empty or too long".into()))?;
    if line.is_empty() || line.as_bytes().contains(&0) {
        return Err(Error::Failed("The password is empty or too long".into()));
    }
    Ok(line)
}

/// `user`'s UID, from the user database.
fn account(user: &str) -> Option<u32> {
    crystal_sys::users::by_name(user).ok().map(|user| user.uid)
}

fn caller_name() -> Option<String> {
    let uid = std::env::var("PKEXEC_UID").ok()?.parse().ok()?;
    crystal_sys::users::by_uid(uid).ok().map(|user| user.name)
}

/// Accepts only an existing account in the people range of
/// `/etc/login.defs`, so root and service accounts stay out of reach.
fn human_account(user: &str) -> Result {
    if !valid_user_name(user) {
        return Err(Error::Usage);
    }
    let uid = account(user).ok_or_else(|| Error::Failed(format!("{user} does not exist")))?;
    if crystal_sys::users::people_uids().contains(uid) {
        Ok(())
    } else {
        Err(Error::Failed(format!("{user} is a system account")))
    }
}

/// The group new administrators join: the first of
/// [`crystal_sys::users::ADMIN_GROUPS`] this system has.
fn admin_group() -> Option<String> {
    crystal_sys::users::admin_groups()
        .into_iter()
        .next()
        .map(|group| group.name)
}

fn group_exists(name: &str) -> bool {
    crystal_sys::users::group(name).is_ok()
}

/// The `useradd` rule: a lowercase letter or `_`, then up to 31 of
/// lowercase letters, digits, `_` and `-`.
fn valid_user_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The GECOS field: printable, without the `:` and `,` that separate fields.
fn valid_full_name(name: &str) -> bool {
    name.chars().count() <= 128 && !name.chars().any(|c| c.is_control() || c == ':' || c == ',')
}

/// A block device under `/dev`, after resolving links.
fn block_device(device: &str) -> Result<PathBuf> {
    if !device.starts_with("/dev/") {
        return Err(Error::Usage);
    }
    let real = std::fs::canonicalize(device)?;
    // A regular file under `/dev/shm` must not reach `cryptsetup`.
    let block = std::fs::metadata(&real)
        .is_ok_and(|metadata| crystal_sys::fs::is_block_device(&metadata.file_type()));
    if real.starts_with("/dev/") && block {
        Ok(real)
    } else {
        Err(Error::Usage)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogindBackend {
    Systemd,
    Elogind,
}

impl LogindBackend {
    fn detect() -> Self {
        let systemd_running = Path::new("/run/systemd/system").is_dir();
        let elogind_present = Path::new("/etc/elogind").is_dir()
            || Path::new(ELOGIND_PID_FILE).is_file()
            || trusted("elogind").is_ok();
        Self::choose(systemd_running, elogind_present)
    }

    const fn choose(systemd_running: bool, elogind_present: bool) -> Self {
        if systemd_running {
            Self::Systemd
        } else if elogind_present {
            Self::Elogind
        } else {
            Self::Systemd
        }
    }

    const fn logind_dropin(self) -> &'static str {
        match self {
            Self::Systemd => SYSTEMD_LOGIND_DROPIN,
            Self::Elogind => ELOGIND_LOGIND_DROPIN,
        }
    }

    const fn sleep_dropin(self) -> &'static str {
        match self {
            Self::Systemd => SYSTEMD_SLEEP_DROPIN,
            Self::Elogind => ELOGIND_SLEEP_DROPIN,
        }
    }
}

fn reload_logind(backend: LogindBackend) -> Result {
    match backend {
        LogindBackend::Systemd => {
            if trusted("systemctl").is_ok() {
                return tool(
                    "systemctl",
                    &["kill", "--signal=HUP", "systemd-logind.service"],
                    None,
                );
            }
            tool("pkill", &["-HUP", "-x", "systemd-logind"], None)
        }
        LogindBackend::Elogind => {
            if let Ok(pid_text) = std::fs::read_to_string(ELOGIND_PID_FILE)
                && let Ok(pid) = pid_text.trim().parse::<u32>()
                && pid > 1
                && crystal_sys::process::name(pid).as_deref() == Some("elogind")
            {
                let pid_str = pid.to_string();
                return tool("kill", &["-HUP", &pid_str], None);
            }
            if trusted("pkill").is_ok() {
                return tool("pkill", &["-HUP", "-x", "elogind"], None);
            }
            Ok(())
        }
    }
}

fn logind_dropin(battery: &str, plugged: &str) -> String {
    format!(
        "# Written by Crystal Refract (Battery > When the lid closes).\n[Login]\n\
         HandleLidSwitch={battery}\nHandleLidSwitchExternalPower={plugged}\n"
    )
}

fn sleep_dropin(delay: &str) -> String {
    format!(
        "# Written by Crystal Refract (Battery > Hibernate after).\n[Sleep]\n\
         HibernateDelaySec={delay}\n"
    )
}

/// Replaces `path` whole: a temporary file beside it, then a rename.
fn write_root_file(path: &str, content: &str) -> Result {
    let path = Path::new(path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(crystal_sys::fs::write_atomic(
        path,
        content.as_bytes(),
        Some(0o644),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_follow_useradd() {
        assert!(valid_user_name("alice"));
        assert!(valid_user_name("_svc-2"));
        assert!(!valid_user_name("Alice"));
        assert!(!valid_user_name("-rf"));
        assert!(!valid_user_name("a:b"));
        assert!(!valid_user_name(""));
        assert!(!valid_user_name(&"a".repeat(33)));
        assert!(valid_full_name("Ada Lovelace"));
        assert!(!valid_full_name("Ada:0:0"));
        assert!(!valid_full_name("Ada\nroot"));
    }

    #[test]
    fn only_block_devices_reach_cryptsetup() {
        assert!(block_device("/etc/passwd").is_err());
        assert!(block_device("/dev/null").is_err(), "a character device");
        assert!(block_device("/dev/shm").is_err(), "a directory");
        let file = format!("/dev/shm/crystal-admin-test-{}", std::process::id());
        if std::fs::write(&file, b"").is_ok() {
            assert!(block_device(&file).is_err(), "a regular file under /dev");
            let _ = std::fs::remove_file(&file);
        }
        let disk = std::fs::read_dir("/sys/class/block")
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| format!("/dev/{}", entry.file_name().to_string_lossy()))
            .find(|path| std::path::Path::new(path).exists());
        if let Some(disk) = disk {
            assert!(block_device(&disk).is_ok(), "{disk}");
        }
    }

    #[test]
    fn root_is_never_a_human_account() {
        assert_eq!(account("root"), Some(0));
        assert!(human_account("root").is_err());
        assert!(account("no-such-user-crystal").is_none());
    }

    #[test]
    fn refuses_unknown_and_malformed_actions() {
        assert_eq!(run(&["rm", "-rf", "/"]), Err(Error::Usage));
        assert_eq!(run(&["lid", "suspend", "reboot"]), Err(Error::Usage));
        assert_eq!(run(&["hibernate-delay", "7d"]), Err(Error::Usage));
        assert_eq!(run(&["remove-package", "--root=/"]), Err(Error::Usage));
        assert_eq!(run(&["disk-password", "/etc/shadow"]), Err(Error::Usage));
        assert_eq!(run(&["add-user", "x", "y", "2"]), Err(Error::Usage));
        assert_eq!(run(&["set-admin", "../root", "1"]), Err(Error::Usage));
        assert_eq!(run(&["avatar", "root"]), Err(Error::Usage));
    }

    #[test]
    fn avatars_must_be_small_pngs() {
        assert!(valid_avatar(b"\x89PNG\r\n\x1a\nIHDR"));
        assert!(!valid_avatar(b"GIF89a"));
        assert!(!valid_avatar(b""));
        let mut huge = PNG_SIGNATURE.to_vec();
        huge.resize(MAX_AVATAR + 1, 0);
        assert!(!valid_avatar(&huge));
    }

    #[test]
    fn selects_systemd_or_elogind_dropin_paths() {
        assert_eq!(LogindBackend::choose(true, true), LogindBackend::Systemd);
        assert_eq!(LogindBackend::choose(true, false), LogindBackend::Systemd);
        assert_eq!(LogindBackend::choose(false, true), LogindBackend::Elogind);
        assert_eq!(LogindBackend::choose(false, false), LogindBackend::Systemd);
        assert_eq!(
            LogindBackend::Systemd.logind_dropin(),
            "/etc/systemd/logind.conf.d/60-crystal.conf"
        );
        assert_eq!(
            LogindBackend::Systemd.sleep_dropin(),
            "/etc/systemd/sleep.conf.d/60-crystal.conf"
        );
        assert_eq!(
            LogindBackend::Elogind.logind_dropin(),
            "/etc/elogind/logind.conf.d/60-crystal.conf"
        );
        assert_eq!(
            LogindBackend::Elogind.sleep_dropin(),
            "/etc/elogind/sleep.conf.d/60-crystal.conf"
        );
    }
}
