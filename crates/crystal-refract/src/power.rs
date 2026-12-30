//! Power policy on the Battery page: the power mode (power-profiles-daemon
//! or TuneD), what closing the lid does on battery and when plugged in,
//! and how long suspend-then-hibernate sleeps before hibernating.
//!
//! logind reports its lid actions as properties. Changing them writes a
//! drop-in, `/etc/systemd/logind.conf.d/60-crystal.conf` (and
//! `sleep.conf.d/60-crystal.conf` for the hibernate delay) through Crystal's
//! root helper, approved by Polkit; the helper asks logind to reload with
//! `SIGHUP`.

use crate::admin::{self, Outcome};
use crate::page_tasks::PageTasks;
use crystal_sys::fd::BorrowedFd;
use crystal_ui::dbus::power_profiles::{self, PowerModes};
use crystal_ui::dbus::system;
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(3);
const SYSTEMD_LOGIND_DROPIN: &str = "/etc/systemd/logind.conf.d/60-crystal.conf";
const ELOGIND_LOGIND_DROPIN: &str = "/etc/elogind/logind.conf.d/60-crystal.conf";
const SYSTEMD_SLEEP_DROPIN: &str = "/etc/systemd/sleep.conf.d/60-crystal.conf";
const ELOGIND_SLEEP_DROPIN: &str = "/etc/elogind/sleep.conf.d/60-crystal.conf";

fn logind_dropin_paths() -> [&'static str; 2] {
    if std::path::Path::new("/run/systemd/system").is_dir() {
        [SYSTEMD_LOGIND_DROPIN, ELOGIND_LOGIND_DROPIN]
    } else {
        [ELOGIND_LOGIND_DROPIN, SYSTEMD_LOGIND_DROPIN]
    }
}

fn sleep_dropin_paths() -> [&'static str; 2] {
    if std::path::Path::new("/run/systemd/system").is_dir() {
        [SYSTEMD_SLEEP_DROPIN, ELOGIND_SLEEP_DROPIN]
    } else {
        [ELOGIND_SLEEP_DROPIN, SYSTEMD_SLEEP_DROPIN]
    }
}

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

/// Reads the lid actions written in Crystal's `logind.conf.d/60-crystal.conf`
/// drop-in (used when neither systemd-logind nor elogind answers on D-Bus).
pub fn parse_lid_dropin(dropin: &str) -> (Option<LidAction>, Option<LidAction>) {
    let mut battery = None;
    let mut plugged = None;
    for line in dropin.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("HandleLidSwitch=") {
            battery = LidAction::parse(value.trim());
        } else if let Some(value) = line.strip_prefix("HandleLidSwitchExternalPower=") {
            plugged = LidAction::parse(value.trim());
        }
    }
    (battery, plugged)
}

/// Checks `/sys/power/state` and `/proc/swaps` directly (unprivileged kernel
/// reads) to tell whether the kernel supports suspend and hibernate.
pub fn parse_kernel_power_caps(power_state: &str, proc_swaps: &str) -> (bool, bool) {
    let states: Vec<&str> = power_state.split_whitespace().collect();
    let can_suspend = states.iter().any(|&s| matches!(s, "mem" | "freeze"));
    let has_swap = proc_swaps
        .lines()
        .skip(1)
        .any(|line| !line.trim().is_empty());
    let can_hibernate = states.contains(&"disk") && has_swap;
    (can_hibernate, can_suspend && can_hibernate)
}

fn read_kernel_policy() -> Option<Policy> {
    let power_state = std::fs::read_to_string("/sys/power/state").ok()?;
    let proc_swaps = std::fs::read_to_string("/proc/swaps").unwrap_or_default();
    let (can_hibernate, can_suspend_then_hibernate) =
        parse_kernel_power_caps(&power_state, &proc_swaps);
    let (lid_battery, lid_plugged) = logind_dropin_paths()
        .into_iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map(|text| parse_lid_dropin(&text))
        .unwrap_or((None, None));
    Some(Policy {
        lid_battery: lid_battery.unwrap_or(LidAction::Suspend),
        lid_plugged: lid_plugged.unwrap_or(LidAction::Suspend),
        can_hibernate,
        can_suspend_then_hibernate,
        hibernate_delay: sleep_dropin_paths()
            .into_iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| parse_delay(&text)),
    })
}

fn read_policy(bus: &mut Bus) -> Option<Policy> {
    let props = system::login_properties(bus, TIMEOUT).ok()?;
    let action = |name: &str, default: LidAction| {
        props
            .get(name)
            .and_then(Value::as_str)
            .and_then(LidAction::parse)
            .unwrap_or(default)
    };
    let can_hibernate = system::login_can(bus, "CanHibernate", TIMEOUT);
    let can_suspend_then_hibernate = system::login_can(bus, "CanSuspendThenHibernate", TIMEOUT);
    Some(Policy {
        lid_battery: action("HandleLidSwitch", LidAction::Suspend),
        lid_plugged: action("HandleLidSwitchExternalPower", LidAction::Suspend),
        can_hibernate,
        can_suspend_then_hibernate,
        hibernate_delay: sleep_dropin_paths()
            .into_iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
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
            policy: read_policy(&mut bus).or_else(read_kernel_policy),
        },
        Err(_) => Snapshot {
            modes: None,
            policy: read_kernel_policy(),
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
    Cancelled,
    Failed(String),
}

fn run_job(job: &Job) -> JobResult {
    let outcome = match job {
        Job::Mode(modes, profile) => {
            let result = Bus::open(BusKind::System)
                .and_then(|mut bus| power_profiles::set(&mut bus, modes.backend, profile));
            return match result {
                Ok(()) => JobResult::Done(String::new()),
                Err(error) => JobResult::Failed(error.to_string()),
            };
        }
        Job::Lid { battery, plugged } => admin::elevate("lid", &[battery.id(), plugged.id()], None),
        Job::HibernateDelay(delay) => admin::elevate("hibernate-delay", &[delay], None),
    };
    match outcome {
        Ok(Outcome::Done) => JobResult::Done(match job {
            Job::Lid { .. } => "Saved what closing the lid does.".into(),
            _ => "Saved when to hibernate.".into(),
        }),
        Ok(Outcome::Cancelled) => JobResult::Cancelled,
        Ok(Outcome::Failed(message)) => JobResult::Failed(message),
        Err(error) => JobResult::Failed(error.to_string()),
    }
}

/// The Battery page's power policy state.
pub struct Power {
    pub snapshot: Option<Snapshot>,
    tasks: PageTasks<Snapshot, JobResult>,
    pub status: Option<String>,
}

impl Power {
    pub fn open() -> Self {
        let mut this = Self {
            snapshot: None,
            tasks: PageTasks::new(),
            status: None,
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        self.tasks.load("refract-power", read_snapshot);
    }

    pub fn start(&mut self, job: Job) {
        if self.tasks.busy() {
            return;
        }
        if job.needs_admin() && !admin::can_elevate() {
            self.status = Some(admin::NO_HELPER.into());
            return;
        }
        self.tasks.start("refract-power-job", move || run_job(&job));
    }

    pub fn fds(&self) -> [Option<BorrowedFd<'_>>; 2] {
        self.tasks.fds()
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(snapshot) = self.tasks.loaded() {
            self.snapshot = Some(snapshot);
            changed = true;
        }
        if let Some(result) = self.tasks.finished() {
            changed = true;
            match result {
                JobResult::Done(message) => {
                    self.status = (!message.is_empty()).then_some(message);
                    self.reload();
                }
                JobResult::Cancelled => {}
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
    fn offers_only_what_the_machine_can_do() {
        let sleep = "# Written by Crystal Refract\n[Sleep]\nHibernateDelaySec=2h\n";
        assert_eq!(parse_delay(sleep).as_deref(), Some("2h"));
        assert_eq!(parse_delay("HibernateDelaySec=7d\n"), None);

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

    #[test]
    fn reads_kernel_power_caps_and_lid_dropins_without_logind() {
        let swaps =
            "Filename\tType\tSize\tUsed\tPriority\n/dev/zram0\tpartition\t8388604\t0\t100\n";
        assert_eq!(
            parse_kernel_power_caps("freeze mem disk\n", swaps),
            (true, true)
        );
        assert_eq!(
            parse_kernel_power_caps("freeze mem disk\n", "Filename\tType\n"),
            (false, false)
        );
        assert_eq!(
            parse_kernel_power_caps("freeze mem\n", swaps),
            (false, false)
        );

        let dropin = "[Login]\nHandleLidSwitch=lock\nHandleLidSwitchExternalPower=ignore\n";
        assert_eq!(
            parse_lid_dropin(dropin),
            (Some(LidAction::Lock), Some(LidAction::Ignore))
        );
    }
}
