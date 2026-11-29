//! Power policy on the Battery page: the power mode (power-profiles-daemon
//! or TuneD), what closing the lid does on battery and when plugged in,
//! and how long suspend-then-hibernate sleeps before hibernating.
//!
//! logind reports its lid actions as properties. Changing them writes a
//! drop-in, `/etc/systemd/logind.conf.d/60-crystal.conf` (and
//! `sleep.conf.d/60-crystal.conf` for the hibernate delay), through
//! [`crate::admin::sudo`], then asks logind to reload with `SIGHUP`.

use crate::admin::{self, Outcome, SecretString, Task};
use crystal_sys::fd::BorrowedFd;
use crystal_ui::dbus::power_profiles::{self, PowerModes};
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::time::Duration;

const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const TIMEOUT: Duration = Duration::from_secs(3);
const LOGIND_DROPIN: &str = "/etc/systemd/logind.conf.d/60-crystal.conf";
const SLEEP_DROPIN: &str = "/etc/systemd/sleep.conf.d/60-crystal.conf";

/// What closing the lid does (logind's `HandleLidSwitch*` values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LidAction {
    Suspend,
    SuspendThenHibernate,
    Hibernate,
    Lock,
    PowerOff,
    Ignore,
}

impl LidAction {
    pub const ALL: [Self; 6] = [
        Self::Suspend,
        Self::SuspendThenHibernate,
        Self::Hibernate,
        Self::Lock,
        Self::PowerOff,
        Self::Ignore,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Suspend => "suspend",
            Self::SuspendThenHibernate => "suspend-then-hibernate",
            Self::Hibernate => "hibernate",
            Self::Lock => "lock",
            Self::PowerOff => "poweroff",
            Self::Ignore => "ignore",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Suspend => "Sleep",
            Self::SuspendThenHibernate => "Sleep, then hibernate",
            Self::Hibernate => "Hibernate",
            Self::Lock => "Lock the screen",
            Self::PowerOff => "Shut down",
            Self::Ignore => "Do nothing",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id() == id)
    }
}

/// How long suspend-then-hibernate sleeps before hibernating.
pub const HIBERNATE_DELAYS: [(&str, &str); 4] = [
    ("30min", "30 minutes"),
    ("1h", "1 hour"),
    ("2h", "2 hours"),
    ("3h", "3 hours"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub lid_battery: LidAction,
    pub lid_plugged: LidAction,
    /// Actions the hardware and kernel can do (`Can*` answers `yes`).
    pub can_hibernate: bool,
    pub can_suspend_then_hibernate: bool,
    /// The configured delay (`HibernateDelaySec`), as written in our
    /// drop-in, if any.
    pub hibernate_delay: Option<String>,
}

impl Policy {
    pub fn choices(&self) -> impl Iterator<Item = LidAction> + '_ {
        LidAction::ALL.into_iter().filter(|action| match action {
            LidAction::Hibernate => self.can_hibernate,
            LidAction::SuspendThenHibernate => self.can_suspend_then_hibernate,
            _ => true,
        })
    }

    pub fn uses_suspend_then_hibernate(&self) -> bool {
        [self.lid_battery, self.lid_plugged].contains(&LidAction::SuspendThenHibernate)
    }
}

/// The logind drop-in for the two lid actions.
pub fn logind_dropin(battery: LidAction, plugged: LidAction) -> String {
    format!(
        "# Written by Crystal Refract (Battery > When the lid closes).\n[Login]\n\
         HandleLidSwitch={}\nHandleLidSwitchExternalPower={}\n",
        battery.id(),
        plugged.id()
    )
}

pub fn sleep_dropin(delay: &str) -> String {
    format!(
        "# Written by Crystal Refract (Battery > Hibernate after).\n[Sleep]\n\
         HibernateDelaySec={delay}\n"
    )
}

/// The `HibernateDelaySec` our drop-in sets.
pub fn parse_delay(dropin: &str) -> Option<String> {
    dropin.lines().find_map(|line| {
        let value = line.trim().strip_prefix("HibernateDelaySec=")?.trim();
        HIBERNATE_DELAYS
            .iter()
            .find(|(id, _)| *id == value)
            .map(|(id, _)| (*id).to_owned())
    })
}

fn read_policy(bus: &mut Bus) -> Option<Policy> {
    let reply = bus
        .call_wait(
            LOGIN,
            LOGIN_PATH,
            "org.freedesktop.DBus.Properties",
            "GetAll",
            &[Value::str(MANAGER)],
            TIMEOUT,
        )
        .ok()?;
    let props = reply.args.first()?;
    let action = |name: &str, default: LidAction| {
        props
            .get(name)
            .and_then(Value::as_str)
            .and_then(LidAction::parse)
            .unwrap_or(default)
    };
    let mut can = |member: &str| {
        bus.call_wait(LOGIN, LOGIN_PATH, MANAGER, member, &[], TIMEOUT)
            .ok()
            .and_then(|reply| reply.args.first()?.as_str().map(|answer| answer == "yes"))
            .unwrap_or(false)
    };
    let can_hibernate = can("CanHibernate");
    let can_suspend_then_hibernate = can("CanSuspendThenHibernate");
    Some(Policy {
        lid_battery: action("HandleLidSwitch", LidAction::Suspend),
        lid_plugged: action("HandleLidSwitchExternalPower", LidAction::Suspend),
        can_hibernate,
        can_suspend_then_hibernate,
        hibernate_delay: std::fs::read_to_string(SLEEP_DROPIN)
            .ok()
            .and_then(|text| parse_delay(&text)),
    })
}

pub struct Snapshot {
    pub modes: Option<PowerModes>,
    pub policy: Option<Policy>,
}

fn read_snapshot() -> Snapshot {
    match Bus::open(BusKind::System) {
        Ok(mut bus) => Snapshot {
            modes: power_profiles::read(&mut bus),
            policy: read_policy(&mut bus),
        },
        Err(_) => Snapshot {
            modes: None,
            policy: None,
        },
    }
}

#[derive(Clone)]
pub enum Job {
    Mode(PowerModes, String),
    Lid {
        battery: LidAction,
        plugged: LidAction,
    },
    HibernateDelay(String),
}

impl Job {
    pub fn needs_admin(&self) -> bool {
        !matches!(self, Self::Mode(..))
    }
}

pub enum JobResult {
    Done(String),
    BadPassword(Job),
    Failed(String),
}

/// Writes `content` to the root-owned `path` (creating its directory).
fn write_root_file(path: &str, content: &str, password: &SecretString) -> std::io::Result<Outcome> {
    let dir = std::path::Path::new(path)
        .parent()
        .and_then(|dir| dir.to_str())
        .unwrap_or("/etc");
    match admin::sudo("mkdir", &["-p", "--", dir], password, None)? {
        Outcome::Done => {}
        other => return Ok(other),
    }
    let content = SecretString::new(content.to_owned());
    admin::sudo("tee", &["--", path], password, Some(&content))
}

fn run_job(job: Job, password: Option<SecretString>) -> JobResult {
    if let Job::Mode(modes, profile) = &job {
        let result = Bus::open(BusKind::System)
            .and_then(|mut bus| power_profiles::set(&mut bus, modes.backend, profile));
        return match result {
            Ok(()) => JobResult::Done(String::new()),
            Err(error) => JobResult::Failed(error.to_string()),
        };
    }
    let Some(password) = password else {
        return JobResult::BadPassword(job);
    };
    let outcome = match &job {
        Job::Lid { battery, plugged } => {
            write_root_file(LOGIND_DROPIN, &logind_dropin(*battery, *plugged), &password).and_then(
                |outcome| match outcome {
                    // logind rereads its configuration on SIGHUP.
                    Outcome::Done => admin::sudo(
                        "systemctl",
                        &["kill", "--signal=HUP", "systemd-logind.service"],
                        &password,
                        None,
                    ),
                    other => Ok(other),
                },
            )
        }
        Job::HibernateDelay(delay) => {
            write_root_file(SLEEP_DROPIN, &sleep_dropin(delay), &password)
        }
        Job::Mode(..) => unreachable!("handled above"),
    };
    match outcome {
        Ok(Outcome::Done) => JobResult::Done(match job {
            Job::Lid { .. } => "Saved what closing the lid does.".into(),
            _ => "Saved when to hibernate.".into(),
        }),
        Ok(Outcome::BadPassword) => JobResult::BadPassword(job),
        Ok(Outcome::NotAdmin) => {
            JobResult::Failed("Your account is not allowed to administer this computer.".into())
        }
        Ok(Outcome::Failed(message)) => JobResult::Failed(message),
        Err(error) => JobResult::Failed(error.to_string()),
    }
}

/// The Battery page's power policy state.
pub struct Power {
    pub snapshot: Option<Snapshot>,
    loader: Option<Task<Snapshot>>,
    job: Option<Task<JobResult>>,
    pub retry: Option<Job>,
    pub status: Option<String>,
}

impl Power {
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
        self.loader = Task::spawn("refract-power", read_snapshot).ok();
    }

    pub fn start(&mut self, job: Job, password: Option<SecretString>) {
        if self.job.is_some() {
            return;
        }
        self.job = Task::spawn("refract-power-job", move || run_job(job, password)).ok();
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
                JobResult::Done(message) => {
                    self.status = (!message.is_empty()).then_some(message);
                    self.reload();
                }
                JobResult::BadPassword(job) => self.retry = Some(job),
                JobResult::Failed(message) => self.status = Some(message),
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_logind_and_sleep_dropins() {
        let text = logind_dropin(LidAction::SuspendThenHibernate, LidAction::Ignore);
        assert!(text.contains("[Login]\nHandleLidSwitch=suspend-then-hibernate\n"));
        assert!(text.contains("HandleLidSwitchExternalPower=ignore\n"));
        let sleep = sleep_dropin("2h");
        assert_eq!(parse_delay(&sleep).as_deref(), Some("2h"));
        assert_eq!(parse_delay("HibernateDelaySec=7d\n"), None);
    }

    #[test]
    fn offers_only_what_the_machine_can_do() {
        let policy = Policy {
            lid_battery: LidAction::Suspend,
            lid_plugged: LidAction::Lock,
            can_hibernate: false,
            can_suspend_then_hibernate: false,
            hibernate_delay: None,
        };
        let choices: Vec<_> = policy.choices().collect();
        assert!(!choices.contains(&LidAction::Hibernate));
        assert!(!choices.contains(&LidAction::SuspendThenHibernate));
        assert!(choices.contains(&LidAction::Ignore));
        assert!(!policy.uses_suspend_then_hibernate());
        assert_eq!(LidAction::parse("poweroff"), Some(LidAction::PowerOff));
        assert_eq!(LidAction::parse("halt"), None);
    }
}
