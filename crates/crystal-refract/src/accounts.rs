//! Users & Accounts: the people who can log in, their pictures and
//! passwords, and who may administer the computer.
//!
//! Accounts are read from `/etc/passwd` and `/etc/group` when the page
//! opens; nothing is watched. Your own password changes through `passwd` on a
//! pseudoterminal (no administrator needed). Creating, removing, and
//! promoting accounts, and setting someone else's password, run the shadow
//! tools through [`crate::admin::sudo`].

use crate::admin::{self, Outcome, SecretString, Task};
use crystal_sys::fd::BorrowedFd;
use crystal_ui::widgets::Thumbnail;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Accounts the page lists at most.
pub const MAX_ACCOUNTS: usize = 64;
/// Avatar thumbnails are decoded at this size (2× the 56px hero).
const AVATAR_PIXELS: u32 = 112;
/// Pictures larger than this are refused rather than copied.
const MAX_AVATAR_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub user: String,
    pub real_name: String,
    pub uid: u32,
    pub home: PathBuf,
    pub admin: bool,
    pub current: bool,
}

impl Account {
    /// The name people see: the full name, else the login name.
    pub fn display_name(&self) -> &str {
        if self.real_name.is_empty() {
            &self.user
        } else {
            &self.real_name
        }
    }

    pub fn role(&self) -> &'static str {
        if self.admin {
            "Administrator"
        } else {
            "Standard account"
        }
    }
}

/// The groups whose members may administer the computer, in the order
/// distributions use them.
const ADMIN_GROUPS: [&str; 3] = ["wheel", "sudo", "admin"];

/// The first of [`ADMIN_GROUPS`] this system has.
pub fn admin_group(group: &str) -> Option<&'static str> {
    ADMIN_GROUPS.into_iter().find(|name| {
        group
            .lines()
            .any(|line| line.split(':').next() == Some(*name))
    })
}

fn group_members<'a>(group: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    group
        .lines()
        .filter(move |line| line.split(':').next() == Some(name))
        .flat_map(|line| line.split(':').nth(3).unwrap_or_default().split(','))
        .map(str::trim)
        .filter(|member| !member.is_empty())
}

/// The UID range of people's accounts (`UID_MIN`/`UID_MAX` in
/// `/etc/login.defs`, 1000–60000 by default).
pub fn uid_range(login_defs: &str) -> (u32, u32) {
    let value = |key: &str, default: u32| {
        login_defs
            .lines()
            .filter_map(|line| line.split('#').next())
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                (words.next() == Some(key)).then(|| words.next()?.parse().ok())?
            })
            .next_back()
            .unwrap_or(default)
    };
    (value("UID_MIN", 1000), value("UID_MAX", 60000))
}

/// People's accounts from `passwd` text: UIDs in range with a login shell.
/// The current account comes first, then the rest by name.
pub fn parse_accounts(passwd: &str, group: &str, login_defs: &str, current: u32) -> Vec<Account> {
    let (low, high) = uid_range(login_defs);
    let admins: Vec<&str> = ADMIN_GROUPS
        .into_iter()
        .flat_map(|name| group_members(group, name))
        .collect();
    let mut accounts: Vec<Account> = passwd
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            let [user, _, uid, _, gecos, home, shell] = fields[..] else {
                return None;
            };
            let uid: u32 = uid.parse().ok()?;
            let nologin = shell.ends_with("/nologin") || shell.ends_with("/false");
            ((low..=high).contains(&uid) && !nologin && !user.is_empty()).then(|| Account {
                user: user.to_owned(),
                real_name: gecos
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                uid,
                home: PathBuf::from(home),
                admin: admins.contains(&user),
                current: uid == current,
            })
        })
        .take(MAX_ACCOUNTS)
        .collect();
    accounts.sort_by(|a, b| b.current.cmp(&a.current).then_with(|| a.user.cmp(&b.user)));
    accounts
}

/// Checks a new login name against what `useradd` accepts everywhere:
/// a lowercase letter or `_`, then up to 31 lowercase letters, digits, `_`,
/// or `-`.
pub fn validate_username(name: &str) -> Result<(), &'static str> {
    let mut chars = name.chars();
    match chars.next() {
        None => return Err("Enter a user name"),
        Some(c) if !(c.is_ascii_lowercase() || c == '_') => {
            return Err("User names start with a lowercase letter");
        }
        Some(_) => {}
    }
    if name.len() > 32 {
        return Err("User names have at most 32 characters");
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
        return Err("Use only lowercase letters, digits, - and _");
    }
    Ok(())
}

/// A login name made from a full name: "Ada Lovelace" becomes `ada`.
pub fn suggest_username(full_name: &str) -> String {
    let first = full_name.split_whitespace().next().unwrap_or_default();
    let mut name: String = first
        .chars()
        .filter_map(|c| {
            let c = c.to_ascii_lowercase();
            (c.is_ascii_lowercase() || c.is_ascii_digit()).then_some(c)
        })
        .take(32)
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert(0, '_');
        name.truncate(32);
    }
    name
}

/// Full names go into the GECOS field, where `:` and `,` separate fields.
pub fn validate_full_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        Err("Enter the person's name")
    } else if name.contains([':', ',', '\n', '=']) || name.chars().any(char::is_control) {
        Err("Names cannot contain : , or =")
    } else if name.len() > 128 {
        Err("The name is too long")
    } else {
        Ok(())
    }
}

pub fn validate_new_password(password: &str, confirm: &str) -> Result<(), &'static str> {
    if password.is_empty() {
        Err("Enter a new password")
    } else if password != confirm {
        Err("The passwords do not match")
    } else if password.contains(['\n', '\r', ':', '\0']) {
        Err("Passwords cannot contain : or line breaks")
    } else {
        Ok(())
    }
}

/// The picture shown for `account`: the one the account service keeps
/// (readable by the greeter too), else `~/.face` for your own account.
pub fn avatar_path(account: &Account) -> Option<PathBuf> {
    let service = Path::new("/var/lib/AccountsService/icons").join(&account.user);
    let face = account.home.join(".face");
    [service]
        .into_iter()
        .chain(account.current.then_some(face))
        .find(|path| path.is_file())
}

/// What the page shows: the accounts and their decoded pictures.
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub avatars: Vec<(String, Arc<Thumbnail>)>,
    /// The group that makes an account an administrator here.
    pub admin_group: Option<&'static str>,
    /// Whether Crystal's login manager is installed, and whom it logs in
    /// automatically.
    pub greeter: bool,
    pub autologin: Option<String>,
}

impl Snapshot {
    pub fn current(&self) -> Option<&Account> {
        self.accounts.iter().find(|account| account.current)
    }

    pub fn others(&self) -> impl Iterator<Item = &Account> {
        self.accounts.iter().filter(|account| !account.current)
    }

    pub fn avatar(&self, user: &str) -> Option<&Arc<Thumbnail>> {
        self.avatars
            .iter()
            .find(|(name, _)| name == user)
            .map(|(_, thumbnail)| thumbnail)
    }
}

fn read_snapshot() -> Snapshot {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let group = read("/etc/group");
    let accounts = parse_accounts(
        &read("/etc/passwd"),
        &group,
        &read("/etc/login.defs"),
        crystal_sys::process::user_id(),
    );
    let avatars = accounts
        .iter()
        .filter_map(|account| {
            let path = avatar_path(account)?;
            let thumbnail = Thumbnail::load_png(&path, AVATAR_PIXELS, AVATAR_PIXELS).ok()?;
            Some((account.user.clone(), thumbnail))
        })
        .collect();
    let greeter_conf = read("/etc/crystal/greeter.conf");
    Snapshot {
        accounts,
        avatars,
        admin_group: admin_group(&group),
        greeter: Path::new("/usr/lib/crystal/crystal-greeter").is_file(),
        autologin: greeter_conf.lines().find_map(|line| {
            let line = line.split('#').next()?.trim();
            let (key, value) = line.split_once('=')?;
            (key.trim() == "autologin" && !value.trim().is_empty()).then(|| value.trim().to_owned())
        }),
    }
}

/// A change to an account.
pub enum Job {
    /// Your own password, with the current one, through `passwd`.
    OwnPassword {
        current: SecretString,
        new: SecretString,
    },
    /// Someone else's password, as an administrator.
    SetPassword {
        user: String,
        new: SecretString,
    },
    Create {
        full_name: String,
        user: String,
        password: SecretString,
        admin: bool,
    },
    Remove {
        user: String,
    },
    SetAdmin {
        user: String,
        admin: bool,
    },
    /// Your own picture: copied to `~/.face` and handed to the account
    /// service so the login screen shows it.
    Avatar(PathBuf),
    /// Who Crystal's login manager logs in without a password at start-up.
    AutoLogin(Option<String>),
}

impl Job {
    /// Whether the job runs through `sudo` and so needs the administrator
    /// password.
    pub fn needs_admin(&self) -> bool {
        !matches!(self, Self::OwnPassword { .. } | Self::Avatar(_))
    }

    fn done_message(&self) -> String {
        match self {
            Self::OwnPassword { .. } => "Your password was changed.".into(),
            Self::SetPassword { user, .. } => format!("The password for {user} was changed."),
            Self::Create { user, .. } => format!("Added {user}."),
            Self::Remove { user } => format!("Removed {user}. Their files are kept."),
            Self::SetAdmin { user, admin: true } => format!("{user} is now an administrator."),
            Self::SetAdmin { user, admin: false } => {
                format!("{user} is now a standard account.")
            }
            Self::Avatar(_) => "Your picture was changed.".into(),
            Self::AutoLogin(Some(user)) => {
                format!("{user} is logged in automatically when the computer starts.")
            }
            Self::AutoLogin(None) => "Automatic login is off.".into(),
        }
    }
}

/// How a job ended.
pub enum JobResult {
    Done(String),
    /// The administrator password was wrong: the job comes back to retry.
    BadPassword(Job),
    Failed(String),
}

fn run_job(job: Job, password: Option<SecretString>, group: Option<&'static str>) -> JobResult {
    let sudo = |program: &str, args: &[&str], input: Option<&SecretString>| match &password {
        Some(password) => admin::sudo(program, args, password, input),
        None => Ok(Outcome::BadPassword),
    };
    let outcome = match &job {
        Job::OwnPassword { current, new } => {
            return match change_own_password(current, new) {
                Ok(()) => JobResult::Done(job.done_message()),
                Err(message) => JobResult::Failed(message),
            };
        }
        Job::Avatar(path) => {
            return match set_avatar(path) {
                Ok(()) => JobResult::Done(job.done_message()),
                Err(error) => JobResult::Failed(error.to_string()),
            };
        }
        Job::SetPassword { user, new } => {
            let line = SecretString::new(format!("{user}:{}", new.as_str()));
            sudo("chpasswd", &[], Some(&line))
        }
        Job::Create {
            full_name,
            user,
            password: new,
            admin,
        } => {
            let mut args = vec!["-m", "-c", full_name.as_str()];
            if let (true, Some(group)) = (*admin, group) {
                args.extend(["-G", group]);
            }
            args.extend(["--", user.as_str()]);
            match sudo("useradd", &args, None) {
                Ok(Outcome::Done) => {
                    let line = SecretString::new(format!("{user}:{}", new.as_str()));
                    sudo("chpasswd", &[], Some(&line))
                }
                other => other,
            }
        }
        Job::Remove { user } => sudo("userdel", &["--", user], None),
        Job::AutoLogin(user) => sudo(
            "crystal-greeter",
            &["--set", "autologin", user.as_deref().unwrap_or("none")],
            None,
        ),
        Job::SetAdmin { user, admin } => match group {
            None => Ok(Outcome::Failed(
                "This system has no administrators group (wheel or sudo)".into(),
            )),
            Some(group) => sudo(
                "gpasswd",
                &[if *admin { "-a" } else { "-d" }, user, group],
                None,
            ),
        },
    };
    match outcome {
        Ok(Outcome::Done) => JobResult::Done(job.done_message()),
        Ok(Outcome::BadPassword) => JobResult::BadPassword(job),
        Ok(Outcome::NotAdmin) => {
            JobResult::Failed("Your account is not allowed to administer this computer.".into())
        }
        Ok(Outcome::Failed(message)) => JobResult::Failed(message),
        Err(error) => JobResult::Failed(error.to_string()),
    }
}

/// Answers `passwd`'s prompts on a pseudoterminal: the current password
/// once, then the new one twice. A rejected password (too short, too
/// simple, or the current one wrong) ends the run with `passwd`'s reason.
fn change_own_password(current: &SecretString, new: &SecretString) -> Result<(), String> {
    let mut answered_current = false;
    let mut new_answers = 0;
    let talk = admin::converse("passwd", &[], &["bad password", "failure"], |prompt| {
        if prompt.contains("new") && new_answers < 2 {
            new_answers += 1;
            admin::Reply::Send(new.as_str())
        } else if !answered_current && !prompt.contains("new") {
            answered_current = true;
            admin::Reply::Send(current.as_str())
        } else {
            // Asked again after both answers: the new password was refused.
            admin::Reply::Stop("The new password was not accepted".into())
        }
    })?;
    match (talk.code, talk.complaint) {
        (0, _) => Ok(()),
        (_, Some(reason)) => Err(explain_passwd(&reason)),
        _ => Err("The current password is wrong".into()),
    }
}

fn explain_passwd(reason: &str) -> String {
    let lower = reason.to_lowercase();
    if lower.contains("manipulation") || lower.contains("authentication failure") {
        "The current password is wrong".into()
    } else {
        let reason = reason
            .trim_start_matches("BAD PASSWORD:")
            .trim_start_matches("passwd:")
            .trim();
        let mut text: String = reason.chars().take(160).collect();
        if let Some(first) = text.get(..1) {
            text.replace_range(..1, &first.to_uppercase());
        }
        text
    }
}

/// Copies a PNG to `~/.face` and asks the account service to use it, so the
/// login screen (which cannot read your home folder) shows it too.
fn set_avatar(source: &Path) -> io::Result<()> {
    let meta = std::fs::metadata(source)?;
    if meta.len() > MAX_AVATAR_BYTES {
        return Err(io::Error::other("Choose a picture smaller than 4 MB"));
    }
    // Decoding checks it is an image before anything is replaced.
    Thumbnail::load_png(source, AVATAR_PIXELS, AVATAR_PIXELS)
        .map_err(|_| io::Error::other("The picture is not a PNG image"))?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("Your home folder is unknown"))?;
    let face = home.join(".face");
    let staging = home.join(".face.crystal-new");
    std::fs::copy(source, &staging)?;
    std::fs::rename(&staging, &face)?;
    // Best effort: without the account service the picture still shows here.
    if let Ok(mut bus) = crystal_ui::dbus::Bus::open(crystal_ui::dbus::BusKind::System) {
        let path = format!(
            "/org/freedesktop/Accounts/User{}",
            crystal_sys::process::user_id()
        );
        let _ = bus.call_wait(
            "org.freedesktop.Accounts",
            &path,
            "org.freedesktop.Accounts.User",
            "SetIconFile",
            &[crystal_ui::dbus::Value::str(face.to_string_lossy())],
            Duration::from_secs(5),
        );
    }
    Ok(())
}

/// The Users page's live state.
pub struct Accounts {
    pub snapshot: Option<Snapshot>,
    loader: Option<Task<Snapshot>>,
    job: Option<Task<JobResult>>,
    /// A job whose administrator password was refused, waiting to retry.
    pub retry: Option<Job>,
    pub status: Option<String>,
}

impl Accounts {
    pub fn open() -> Self {
        let mut this = Self {
            snapshot: None,
            loader: None,
            job: None,
            retry: None,
            status: None,
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        self.loader = Task::spawn("refract-accounts", read_snapshot).ok();
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn start(&mut self, job: Job, password: Option<SecretString>) {
        if self.job.is_some() {
            return;
        }
        self.status = Some("Working…".into());
        let group = self.snapshot.as_ref().and_then(|s| s.admin_group);
        self.job = Task::spawn("refract-account-job", move || run_job(job, password, group)).ok();
    }

    /// The loader's and the running job's wakers.
    pub fn fds(&self) -> (Option<BorrowedFd<'_>>, Option<BorrowedFd<'_>>) {
        (
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
        )
    }

    /// Picks up finished work; returns whether anything changed.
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
                JobResult::Done(message) => {
                    self.status = Some(message);
                    self.reload();
                }
                JobResult::BadPassword(job) => {
                    self.status = None;
                    self.retry = Some(job);
                }
                JobResult::Failed(message) => self.status = Some(message),
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0::/root:/bin/bash\n\
        nobody:x:65534:65534:Nobody:/:/usr/bin/nologin\n\
        ada:x:1000:1000:Ada Lovelace,,,:/home/ada:/bin/bash\n\
        bob:x:1001:1001::/home/bob:/usr/bin/zsh\n\
        svc:x:1002:1002::/var/svc:/usr/bin/nologin\n";
    const GROUP: &str = "root:x:0:root\nwheel:x:998:ada\nusers:x:100:ada,bob\n";

    #[test]
    fn lists_people_with_the_current_account_first() {
        let accounts = parse_accounts(PASSWD, GROUP, "UID_MIN 1000\nUID_MAX 60000\n", 1001);
        let users: Vec<&str> = accounts.iter().map(|a| a.user.as_str()).collect();
        assert_eq!(users, ["bob", "ada"]);
        assert!(accounts[0].current && !accounts[0].admin);
        assert_eq!(accounts[1].display_name(), "Ada Lovelace");
        assert_eq!(accounts[1].role(), "Administrator");
        assert_eq!(accounts[0].display_name(), "bob");
    }

    #[test]
    fn reads_uid_ranges_and_admin_groups() {
        assert_eq!(
            uid_range("# UID_MIN 5\nUID_MIN\t500\nUID_MAX 999 # x\n"),
            (500, 999)
        );
        assert_eq!(uid_range(""), (1000, 60000));
        assert_eq!(admin_group(GROUP), Some("wheel"));
        assert_eq!(admin_group("sudo:x:27:\n"), Some("sudo"));
        assert_eq!(admin_group("users:x:100:\n"), None);
    }

    #[test]
    fn validates_names_and_passwords() {
        assert!(validate_username("ada").is_ok());
        assert!(validate_username("_svc-1").is_ok());
        assert!(validate_username("Ada").is_err());
        assert!(validate_username("1ada").is_err());
        assert!(validate_username("a b").is_err());
        assert!(validate_username(&"a".repeat(33)).is_err());
        assert_eq!(suggest_username("Ada Lovelace"), "ada");
        assert_eq!(suggest_username("  Zoë  "), "zo");
        assert_eq!(suggest_username("42 Wallaby"), "_42");
        assert!(validate_full_name("Ada Lovelace").is_ok());
        assert!(validate_full_name("Ada, Countess").is_err());
        assert!(validate_full_name(" ").is_err());
        assert!(validate_new_password("secret", "secret").is_ok());
        assert!(validate_new_password("secret", "secrets").is_err());
        assert!(validate_new_password("a:b", "a:b").is_err());
    }

    #[test]
    fn explains_passwd_failures() {
        assert_eq!(
            explain_passwd("passwd: Authentication token manipulation error"),
            "The current password is wrong"
        );
        assert_eq!(
            explain_passwd("BAD PASSWORD: The password is shorter than 8 characters"),
            "The password is shorter than 8 characters"
        );
    }

    #[test]
    fn only_administrator_jobs_need_a_password() {
        let secret = || SecretString::new("x".into());
        assert!(
            !Job::OwnPassword {
                current: secret(),
                new: secret()
            }
            .needs_admin()
        );
        assert!(!Job::Avatar(PathBuf::from("/x.png")).needs_admin());
        assert!(Job::Remove { user: "bob".into() }.needs_admin());
    }
}
