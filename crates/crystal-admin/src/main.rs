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

use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const TRUSTED_BIN_DIRS: &[&str] = &["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
const LOGIND_DROPIN: &str = "/etc/systemd/logind.conf.d/60-crystal.conf";
const SLEEP_DROPIN: &str = "/etc/systemd/sleep.conf.d/60-crystal.conf";
const ADMIN_GROUPS: [&str; 3] = ["wheel", "sudo", "admin"];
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
            tool("gpasswd", &[flag, user, group], None)
        }
        ["autologin", user] => autologin(user),
        ["lid", battery, plugged] => {
            if !LID_ACTIONS.contains(battery) || !LID_ACTIONS.contains(plugged) {
                return Err(Error::Usage);
            }
            write_root_file(LOGIND_DROPIN, &logind_dropin(battery, plugged))?;
            // logind rereads its configuration on SIGHUP.
            tool(
                "systemctl",
                &["kill", "--signal=HUP", "systemd-logind.service"],
                None,
            )
        }
        ["hibernate-delay", delay] => {
            if !HIBERNATE_DELAYS.contains(delay) {
                return Err(Error::Usage);
            }
            write_root_file(SLEEP_DROPIN, &sleep_dropin(delay))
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
    let mut groups: Vec<&str> = group_exists("video")
        .then_some("video")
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
        return status(
            Command::new(trusted("systemctl")?).args(["start", "crystal-update.service"]),
        );
    }
    let pm = PackageManager::detect()?;
    status(
        Command::new(trusted(pm.program())?)
            .args(pm.upgrade_args())
            .env("DEBIAN_FRONTEND", "noninteractive"),
    )
}

fn remove_package(name: &str) -> Result {
    if !valid_package_name(name) {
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
    let path = dir.join(user);
    let temp = dir.join(format!(".{user}.new.{}", std::process::id()));
    write_atomic(&path, &temp, image)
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
    let mut child = command.spawn()?;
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

fn chpasswd(user: &str, password: &Secret) -> Result {
    let mut line = Secret(Vec::with_capacity(user.len() + password.0.len() + 2));
    line.0.extend_from_slice(user.as_bytes());
    line.0.push(b':');
    line.0.extend_from_slice(&password.0);
    line.0.push(b'\n');
    tool("chpasswd", &[], Some(&line.0))
}

/// A password that is zeroed when dropped.
struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

fn read_secret() -> Result<Secret> {
    let mut line = Secret(Vec::new());
    io::stdin()
        .lock()
        .take(MAX_SECRET as u64 + 1)
        .read_until(b'\n', &mut line.0)?;
    if line.0.last() == Some(&b'\n') {
        line.0.pop();
    }
    if line.0.is_empty() || line.0.len() > MAX_SECRET || line.0.contains(&0) {
        return Err(Error::Failed("The password is empty or too long".into()));
    }
    Ok(line)
}

/// `user`'s UID, from `/etc/passwd`.
fn account(user: &str) -> Option<u32> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_uid(&passwd, user)
}

fn passwd_uid(passwd: &str, user: &str) -> Option<u32> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == user).then_some(())?;
        fields.nth(1)?.parse().ok()
    })
}

fn caller_name() -> Option<String> {
    let uid = std::env::var("PKEXEC_UID").ok()?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_user(&passwd, &uid)
}

fn passwd_user(passwd: &str, uid: &str) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1) == Some(uid)).then(|| name.to_owned())
    })
}

/// Accepts only an existing account in the people range of
/// `/etc/login.defs`, so root and service accounts stay out of reach.
fn human_account(user: &str) -> Result {
    if !valid_user_name(user) {
        return Err(Error::Usage);
    }
    let uid = account(user).ok_or_else(|| Error::Failed(format!("{user} does not exist")))?;
    let defs = std::fs::read_to_string("/etc/login.defs").unwrap_or_default();
    let (min, max) = uid_range(&defs);
    if (min..=max).contains(&uid) {
        Ok(())
    } else {
        Err(Error::Failed(format!("{user} is a system account")))
    }
}

fn uid_range(login_defs: &str) -> (u32, u32) {
    let value = |key: &str, default: u32| {
        login_defs
            .lines()
            .find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next()? == key).then_some(())?;
                words.next()?.parse().ok()
            })
            .unwrap_or(default)
    };
    (value("UID_MIN", 1000), value("UID_MAX", 60000))
}

fn admin_group() -> Option<&'static str> {
    ADMIN_GROUPS.into_iter().find(|name| group_exists(name))
}

fn group_exists(name: &str) -> bool {
    std::fs::read_to_string("/etc/group").is_ok_and(|group| {
        group
            .lines()
            .any(|line| line.split(':').next() == Some(name))
    })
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

fn valid_package_name(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with(['-', '.'])
        && !id.contains("..")
        && id.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-' | b':' | b'@')
        })
}

/// A block device under `/dev`, after resolving links.
fn block_device(device: &str) -> Result<PathBuf> {
    if !device.starts_with("/dev/") {
        return Err(Error::Usage);
    }
    let real = std::fs::canonicalize(device)?;
    if real.starts_with("/dev/") && !real.is_dir() && real.exists() {
        Ok(real)
    } else {
        Err(Error::Usage)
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
    let temp = path.with_extension(format!("conf.new.{}", std::process::id()));
    write_atomic(path, &temp, content.as_bytes())
}

fn write_atomic(path: &Path, temp: &Path, content: &[u8]) -> Result {
    if let Err(err) = std::fs::write(temp, content)
        .and_then(|()| crystal_sys::fs::set_mode(temp, 0o644))
        .and_then(|()| std::fs::rename(temp, path))
    {
        let _ = std::fs::remove_file(temp);
        return Err(err.into());
    }
    Ok(())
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
    fn reads_passwd_and_login_defs() {
        let passwd = "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n";
        assert_eq!(passwd_uid(passwd, "alice"), Some(1000));
        assert_eq!(passwd_uid(passwd, "root"), Some(0));
        assert_eq!(passwd_uid(passwd, "bob"), None);
        assert_eq!(passwd_user(passwd, "1000").as_deref(), Some("alice"));
        assert_eq!(passwd_user(passwd, "0").as_deref(), Some("root"));
        assert_eq!(passwd_user(passwd, "9999"), None);
        assert_eq!(uid_range(""), (1000, 60000));
        assert_eq!(uid_range("UID_MIN 500\n# x\nUID_MAX\t2000\n"), (500, 2000));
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
    fn drop_ins_are_what_logind_reads() {
        assert!(
            logind_dropin("lock", "ignore")
                .contains("[Login]\nHandleLidSwitch=lock\nHandleLidSwitchExternalPower=ignore\n")
        );
        assert!(sleep_dropin("2h").ends_with("[Sleep]\nHibernateDelaySec=2h\n"));
    }
}
