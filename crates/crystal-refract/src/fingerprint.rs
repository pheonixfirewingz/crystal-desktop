//! Fingerprints on the Users page, through `fprintd`
//! (`net.reactivated.Fprint`).
//!
//! The reader and your enrolled fingers are read once when the page opens.
//! Enrolling claims the reader on its own thread, which blocks on the bus
//! and a cancel [`Waker`] until fprintd reports the last stage; deleting
//! claims it just long enough to wipe your prints. Login and unlock use the
//! prints through `pam_fprintd` (`session/greeter/crystal-fingerprint.pam`).

use crate::admin::Task;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FPRINT: &str = "net.reactivated.Fprint";
const MANAGER_PATH: &str = "/net/reactivated/Fprint/Manager";
const MANAGER: &str = "net.reactivated.Fprint.Manager";
const DEVICE: &str = "net.reactivated.Fprint.Device";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Claiming may wait for Polkit to ask for your password.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(5);

/// The order fingers are offered in when you add one.
const FINGERS: [&str; 10] = [
    "right-index-finger",
    "left-index-finger",
    "right-thumb",
    "left-thumb",
    "right-middle-finger",
    "left-middle-finger",
    "right-ring-finger",
    "left-ring-finger",
    "right-little-finger",
    "left-little-finger",
];

/// The default reader and the fingers you enrolled on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reader {
    pub name: String,
    pub enrolled: Vec<String>,
}

impl Reader {
    /// The next finger to enrol, or `None` when all ten are.
    pub fn next_finger(&self) -> Option<&'static str> {
        FINGERS
            .into_iter()
            .find(|finger| !self.enrolled.iter().any(|f| f == finger))
    }

    pub fn summary(&self) -> String {
        match self.enrolled.len() {
            0 => "No fingers added".into(),
            1 => format!("{} added", finger_label(&self.enrolled[0])),
            count => format!("{count} fingers added"),
        }
    }
}

/// `right-index-finger` → `Right index finger`.
pub fn finger_label(id: &str) -> String {
    let text = id.replace('-', " ");
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// What fprintd's `EnrollStatus` result means: `Ok(Some(text))` is a hint
/// while enrolment goes on, `Ok(None)` a finished stage, and `Err` the end.
fn enroll_status(result: &str) -> Result<Option<&'static str>, Result<&'static str, &'static str>> {
    match result {
        "enroll-stage-passed" => Ok(None),
        "enroll-retry-scan" => Ok(Some("Touch the reader again")),
        "enroll-swipe-too-short" => Ok(Some("The swipe was too short. Try again")),
        "enroll-finger-not-centered" => Ok(Some("Center your finger on the reader")),
        "enroll-remove-and-retry" => Ok(Some("Lift your finger, then try again")),
        "enroll-completed" => Err(Ok("Fingerprint added.")),
        "enroll-duplicate" => Err(Err("That finger is already added")),
        "enroll-data-full" => Err(Err("The reader has no room for more fingerprints")),
        "enroll-disconnected" => Err(Err("The reader was disconnected")),
        _ => Err(Err("The fingerprint could not be added")),
    }
}

/// A running enrolment, as the page shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub finger: String,
    pub stage: u32,
    pub stages: u32,
    pub hint: Option<&'static str>,
    pub done: Option<Result<String, String>>,
}

impl Progress {
    pub fn text(&self) -> String {
        let hint = self.hint.unwrap_or("Touch the reader with your finger");
        if self.stages > 0 {
            format!(
                "{hint} ({} of {})",
                self.stage.min(self.stages),
                self.stages
            )
        } else {
            hint.to_owned()
        }
    }
}

struct Enrolment {
    waker: Arc<Waker>,
    cancel: Arc<Waker>,
    progress: Arc<Mutex<Progress>>,
}

/// The Users page's fingerprint state.
pub struct Fingerprint {
    /// `None` until read; `Some(None)` when there is no reader.
    pub reader: Option<Option<Reader>>,
    loader: Option<Task<Option<Reader>>>,
    enrolment: Option<Enrolment>,
    job: Option<Task<Result<String, String>>>,
    pub status: Option<String>,
}

impl Fingerprint {
    pub fn open() -> Self {
        let mut this = Self {
            reader: None,
            loader: None,
            enrolment: None,
            job: None,
            status: None,
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        self.loader = Task::spawn("refract-fprint", read_reader).ok();
    }

    pub fn busy(&self) -> bool {
        self.enrolment.is_some() || self.job.is_some()
    }

    /// The running enrolment's progress.
    pub fn progress(&self) -> Option<Progress> {
        let enrolment = self.enrolment.as_ref()?;
        enrolment.progress.lock().ok().map(|p| p.clone())
    }

    pub fn enroll(&mut self) {
        let Some(finger) = self
            .reader
            .as_ref()
            .and_then(Option::as_ref)
            .and_then(Reader::next_finger)
        else {
            return;
        };
        if self.busy() {
            return;
        }
        let (Ok(waker), Ok(cancel)) = (Waker::new(), Waker::new()) else {
            return;
        };
        let enrolment = Enrolment {
            waker: Arc::new(waker),
            cancel: Arc::new(cancel),
            progress: Arc::new(Mutex::new(Progress {
                finger: finger.to_owned(),
                ..Progress::default()
            })),
        };
        let (waker, cancel, progress) = (
            Arc::clone(&enrolment.waker),
            Arc::clone(&enrolment.cancel),
            Arc::clone(&enrolment.progress),
        );
        let spawned = std::thread::Builder::new()
            .name("refract-enroll".into())
            .spawn(move || {
                let result = enroll(finger, &progress, &waker, &cancel)
                    .map_err(|error| match error.kind() {
                        io::ErrorKind::Interrupted => "Cancelled.".to_owned(),
                        io::ErrorKind::PermissionDenied => {
                            "You are not allowed to add fingerprints".to_owned()
                        }
                        _ => error.to_string(),
                    })
                    .and_then(|outcome| outcome);
                if let Ok(mut progress) = progress.lock() {
                    progress.done = Some(result);
                }
                waker.wake();
            });
        if spawned.is_ok() {
            self.status = None;
            self.enrolment = Some(enrolment);
        }
    }

    pub fn cancel(&mut self) {
        if let Some(enrolment) = &self.enrolment {
            enrolment.cancel.wake();
        }
    }

    /// Deletes all your enrolled fingerprints.
    pub fn remove_all(&mut self) {
        if self.busy() {
            return;
        }
        self.job = Task::spawn("refract-fprint-delete", || {
            delete_all().map_err(|error| error.to_string())
        })
        .ok();
    }

    pub fn fds(&self) -> [Option<BorrowedFd<'_>>; 3] {
        [
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
            self.enrolment.as_ref().map(|e| e.waker.as_fd()),
        ]
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(reader) = self.loader.as_ref().and_then(Task::take) {
            self.reader = Some(reader);
            self.loader = None;
            changed = true;
        }
        if let Some(result) = self.job.as_ref().and_then(Task::take) {
            self.job = None;
            self.status = Some(result.unwrap_or_else(|error| error));
            self.reload();
            changed = true;
        }
        if let Some(enrolment) = &self.enrolment {
            let _ = enrolment.waker.drain();
            changed = true;
            let done = enrolment
                .progress
                .lock()
                .ok()
                .and_then(|mut p| p.done.take());
            if let Some(result) = done {
                self.enrolment = None;
                self.status = Some(result.unwrap_or_else(|error| error));
                self.reload();
            }
        }
        changed
    }
}

impl Drop for Fingerprint {
    fn drop(&mut self) {
        // The worker stops enrolling and releases the reader.
        self.cancel();
    }
}

fn default_device(bus: &mut Bus) -> io::Result<String> {
    let reply = bus.call_wait(
        FPRINT,
        MANAGER_PATH,
        MANAGER,
        "GetDefaultDevice",
        &[],
        TIMEOUT,
    )?;
    reply
        .args
        .first()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("fprintd sent no device"))
}

fn property(bus: &mut Bus, device: &str, name: &str) -> Option<Value> {
    bus.call_wait(
        FPRINT,
        device,
        PROPERTIES,
        "Get",
        &[Value::str(DEVICE), Value::str(name)],
        TIMEOUT,
    )
    .ok()?
    .args
    .into_iter()
    .next()
}

/// The default reader, or `None` when fprintd is missing or finds none.
fn read_reader() -> Option<Reader> {
    let mut bus = Bus::open(BusKind::System).ok()?;
    let device = default_device(&mut bus).ok()?;
    let name = property(&mut bus, &device, "name")
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "Fingerprint reader".into());
    // fprintd answers NoEnrolledPrints with an error.
    let enrolled = bus
        .call_wait(
            FPRINT,
            &device,
            DEVICE,
            "ListEnrolledFingers",
            &[Value::str("")],
            TIMEOUT,
        )
        .map(|reply| {
            reply
                .args
                .first()
                .map(|list| {
                    list.items()
                        .iter()
                        .filter_map(Value::as_str)
                        .take(FINGERS.len())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    Some(Reader { name, enrolled })
}

fn claimed<T>(bus: &mut Bus, device: &str, work: impl FnOnce(&mut Bus) -> T) -> io::Result<T> {
    bus.call_wait(
        FPRINT,
        device,
        DEVICE,
        "Claim",
        &[Value::str("")],
        CLAIM_TIMEOUT,
    )?;
    let result = work(bus);
    let _ = bus.call_wait(FPRINT, device, DEVICE, "Release", &[], TIMEOUT);
    Ok(result)
}

fn delete_all() -> io::Result<String> {
    let mut bus = Bus::open(BusKind::System)?;
    let device = default_device(&mut bus)?;
    claimed(&mut bus, &device, |bus| {
        bus.call_wait(
            FPRINT,
            &device,
            DEVICE,
            "DeleteEnrolledFingers2",
            &[],
            TIMEOUT,
        )
    })??;
    Ok("Your fingerprints were removed.".into())
}

/// Enrols `finger`, reporting each stage through `progress`. The outer
/// error is the bus or a cancel; the inner result is fprintd's verdict.
fn enroll(
    finger: &str,
    progress: &Mutex<Progress>,
    waker: &Waker,
    cancel: &Waker,
) -> io::Result<Result<String, String>> {
    let mut bus = Bus::open(BusKind::System)?;
    let device = default_device(&mut bus)?;
    let stages = property(&mut bus, &device, "num-enroll-stages")
        .and_then(|value| value.as_u32())
        .unwrap_or(0);
    if let Ok(mut progress) = progress.lock() {
        progress.stages = stages;
    }
    waker.wake();
    bus.add_match(&format!(
        "type='signal',sender='{FPRINT}',interface='{DEVICE}',member='EnrollStatus',path='{device}'"
    ))?;
    claimed(&mut bus, &device, |bus| {
        bus.call_wait(
            FPRINT,
            &device,
            DEVICE,
            "EnrollStart",
            &[Value::str(finger)],
            TIMEOUT,
        )?;
        let outcome = enroll_loop(bus, progress, waker, cancel);
        let _ = bus.call_wait(FPRINT, &device, DEVICE, "EnrollStop", &[], TIMEOUT);
        outcome
    })?
}

fn enroll_loop(
    bus: &mut Bus,
    progress: &Mutex<Progress>,
    waker: &Waker,
    cancel: &Waker,
) -> io::Result<Result<String, String>> {
    loop {
        // Signals read while waiting for a reply are queued: drain first.
        for message in bus.receive()? {
            if !message.is_signal(DEVICE, "EnrollStatus") {
                continue;
            }
            let result = message.args.first().and_then(Value::as_str).unwrap_or("");
            match enroll_status(result) {
                Ok(hint) => {
                    if let Ok(mut progress) = progress.lock() {
                        if hint.is_none() {
                            progress.stage += 1;
                        }
                        progress.hint = hint;
                    }
                    waker.wake();
                }
                Err(verdict) => {
                    return Ok(verdict.map(str::to_owned).map_err(str::to_owned));
                }
            }
        }
        let mut fds = [
            PollFd::readable(bus.as_fd()),
            PollFd::readable(cancel.as_fd()),
        ];
        crystal_sys::poll::wait(&mut fds, None)?;
        if fds[1].is_ready() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_the_next_free_finger() {
        let mut reader = Reader {
            name: "Goodix".into(),
            enrolled: vec![],
        };
        assert_eq!(reader.next_finger(), Some("right-index-finger"));
        assert_eq!(reader.summary(), "No fingers added");
        reader.enrolled.push("right-index-finger".into());
        assert_eq!(reader.next_finger(), Some("left-index-finger"));
        assert_eq!(reader.summary(), "Right index finger added");
        reader.enrolled = FINGERS.iter().map(|f| (*f).to_owned()).collect();
        assert_eq!(reader.next_finger(), None);
        assert_eq!(reader.summary(), "10 fingers added");
    }

    #[test]
    fn reads_enroll_results() {
        assert_eq!(enroll_status("enroll-stage-passed"), Ok(None));
        assert_eq!(
            enroll_status("enroll-retry-scan"),
            Ok(Some("Touch the reader again"))
        );
        assert_eq!(
            enroll_status("enroll-completed"),
            Err(Ok("Fingerprint added."))
        );
        assert!(matches!(enroll_status("enroll-unknown-error"), Err(Err(_))));
        let progress = Progress {
            stage: 2,
            stages: 5,
            ..Progress::default()
        };
        assert_eq!(
            progress.text(),
            "Touch the reader with your finger (2 of 5)"
        );
    }
}
