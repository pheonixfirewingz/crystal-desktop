//! Crystal's GeoClue agent (`org.freedesktop.GeoClue2.Agent`).
//!
//! GeoClue asks the agent before it gives any app the location. The shell
//! registers on its system-bus connection (`Manager.AddAgent`) and again
//! whenever GeoClue restarts. The answers:
//!
//! - Location services off (Refract › Privacy & Security): no app, no
//!   accuracy (`MaxAccuracyLevel` 0).
//! - The shell itself (`crystal-shell`, for the automatic time zone and
//!   Night Light): yes.
//! - Any other app: what the permission store's `location` table says,
//!   the same answers Refract lists and Flatpak's portal uses. An app with
//!   no answer is refused and recorded as refused, so it shows in Refract
//!   with a switch, and the shell posts a notification.
//!
//! Permission store lookups run on short-lived threads; the reply goes out
//! when the thread wakes the shell. GeoClue's `[agent] whitelist` must name
//! `crystal-shell` (`session/90-crystal-geoclue.conf`).

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const GEOCLUE: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER: &str = "org.freedesktop.GeoClue2.Manager";
const AGENT_PATH: &str = "/org/freedesktop/GeoClue2/Agent";
const AGENT: &str = "org.freedesktop.GeoClue2.Agent";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const STORE: &str = "org.freedesktop.impl.portal.PermissionStore";
const STORE_PATH: &str = "/org/freedesktop/impl/portal/PermissionStore";
/// The shell's own desktop ID.
pub const DESKTOP_ID: &str = "crystal-shell";
/// `GCLUE_ACCURACY_LEVEL_EXACT`.
const EXACT: u32 = 8;
const MAX_IN_FLIGHT: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(3);

/// A finished lookup: the call to answer, the accuracy allowed (`None`
/// refuses), and the app when it was asking for the first time.
type Answer = (Message, Option<u32>, Option<String>);

pub struct GeoAgent {
    enabled: bool,
    waker: Option<Arc<Waker>>,
    done: Arc<Mutex<Vec<Answer>>>,
    in_flight: usize,
    /// Apps refused for the first time, until the shell tells the user.
    pub asked: Vec<String>,
}

impl GeoAgent {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            waker: Waker::new().ok().map(Arc::new),
            done: Arc::default(),
            in_flight: 0,
            asked: Vec::new(),
        }
    }

    pub fn start(&self, bus: &mut Bus) -> io::Result<()> {
        bus.add_match(&format!(
            "type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged',arg0='{GEOCLUE}'"
        ))?;
        register(bus)
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.waker.as_deref().map(AsFd::as_fd)
    }

    fn max_level(&self) -> u32 {
        if self.enabled { EXACT } else { 0 }
    }

    /// Follows Location services; GeoClue rereads the cap from the signal.
    pub fn set_enabled(&mut self, bus: &mut Bus, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        let _ = bus.signal(
            AGENT_PATH,
            PROPERTIES,
            "PropertiesChanged",
            &[
                Value::str(AGENT),
                Value::properties([("MaxAccuracyLevel", Value::U32(self.max_level()))]),
                Value::Array {
                    item: "s".into(),
                    items: Vec::new(),
                },
            ],
        );
    }

    /// Answers GeoClue; returns nothing the shell draws.
    pub fn handle(&mut self, bus: &mut Bus, message: &Message) {
        if message.is_signal(DBUS, "NameOwnerChanged") {
            // A restarted GeoClue forgets its agents.
            if message.args.first().and_then(Value::as_str) == Some(GEOCLUE)
                && message
                    .args
                    .get(2)
                    .and_then(Value::as_str)
                    .is_some_and(|owner| !owner.is_empty())
            {
                let _ = register(bus);
            }
            return;
        }
        if message.kind != Some(Kind::Call) || message.path != AGENT_PATH {
            return;
        }
        let _ = match (message.interface.as_str(), message.member.as_str()) {
            (AGENT, "AuthorizeApp") => {
                let app = message.args.first().and_then(Value::as_str).unwrap_or("");
                let level = message.args.get(1).and_then(Value::as_u32).unwrap_or(0);
                if !self.enabled || app.is_empty() {
                    authorize(bus, message, None)
                } else if app == DESKTOP_ID {
                    authorize(bus, message, Some(level))
                } else if self.in_flight < MAX_IN_FLIGHT
                    && let Some(waker) = self.waker.clone()
                {
                    self.lookup(message.clone(), app.to_owned(), level, waker);
                    Ok(())
                } else {
                    authorize(bus, message, None)
                }
            }
            (PROPERTIES, "Get") => {
                bus.reply(message, &[Value::variant(Value::U32(self.max_level()))])
            }
            (PROPERTIES, "GetAll") => bus.reply(
                message,
                &[Value::properties([(
                    "MaxAccuracyLevel",
                    Value::U32(self.max_level()),
                )])],
            ),
            _ => bus.reply_error(
                message,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown method",
            ),
        };
    }

    fn lookup(&mut self, call: Message, app: String, requested: u32, waker: Arc<Waker>) {
        let done = Arc::clone(&self.done);
        let spawned = std::thread::Builder::new()
            .name("crystal-geo-agent".into())
            .spawn(move || {
                let (stored, first) = stored_level(&app);
                let allowed = stored.map(|level| level.min(requested));
                if let Ok(mut done) = done.lock() {
                    done.push((call, allowed, first.then_some(app)));
                }
                waker.wake();
            });
        if spawned.is_ok() {
            self.in_flight += 1;
        }
    }

    /// Sends finished answers; returns whether an app asked for the first
    /// time.
    pub fn ready(&mut self, bus: &mut Bus) -> bool {
        if let Some(waker) = &self.waker {
            let _ = waker.drain();
        }
        let answers = self
            .done
            .lock()
            .map(|mut done| std::mem::take(&mut *done))
            .unwrap_or_default();
        let mut asked = false;
        for (call, level, first) in answers {
            self.in_flight = self.in_flight.saturating_sub(1);
            let _ = authorize(bus, &call, level.filter(|_| self.enabled));
            if let Some(app) = first
                && self.asked.len() < MAX_IN_FLIGHT
            {
                self.asked.push(app);
                asked = true;
            }
        }
        asked
    }
}

fn register(bus: &mut Bus) -> io::Result<()> {
    bus.call(
        GEOCLUE,
        MANAGER_PATH,
        MANAGER,
        "AddAgent",
        &[Value::str(DESKTOP_ID)],
    )
    .map(|_| ())
}

fn authorize(bus: &mut Bus, call: &Message, level: Option<u32>) -> io::Result<()> {
    bus.reply(
        call,
        &[Value::Bool(level.is_some()), Value::U32(level.unwrap_or(0))],
    )
}

/// The accuracy an answer allows: `NONE` refuses.
pub fn accuracy(answer: &str) -> Option<u32> {
    match answer {
        "COUNTRY" => Some(1),
        "CITY" => Some(4),
        "NEIGHBORHOOD" => Some(5),
        "STREET" => Some(6),
        "EXACT" => Some(EXACT),
        _ => None,
    }
}

/// The app's stored answer, and whether it had none (it is then recorded
/// as refused, so Refract lists it).
fn stored_level(app: &str) -> (Option<u32>, bool) {
    let Ok(mut bus) = Bus::open(BusKind::Session) else {
        return (None, false);
    };
    let answer = bus
        .call_wait(
            STORE,
            STORE_PATH,
            STORE,
            "Lookup",
            &[Value::str("location"), Value::str("location")],
            TIMEOUT,
        )
        .ok()
        .and_then(|reply| {
            reply.args.first().and_then(|permissions| {
                permissions
                    .entries()
                    .iter()
                    .find(|(id, _)| id.as_str() == Some(app))
                    .map(|(_, answer)| {
                        answer
                            .items()
                            .first()
                            .and_then(Value::as_str)
                            .unwrap_or("NONE")
                            .to_owned()
                    })
            })
        });
    match answer {
        Some(answer) => (accuracy(&answer), false),
        None => {
            let recorded = bus
                .call_wait(
                    STORE,
                    STORE_PATH,
                    STORE,
                    "SetPermission",
                    &[
                        Value::str("location"),
                        Value::Bool(true),
                        Value::str("location"),
                        Value::str(app),
                        Value::Array {
                            item: "s".into(),
                            items: vec![Value::str("NONE"), Value::str("0")],
                        },
                    ],
                    TIMEOUT,
                )
                .is_ok();
            (None, recorded)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_answers_map_to_accuracy() {
        assert_eq!(accuracy("EXACT"), Some(8));
        assert_eq!(accuracy("CITY"), Some(4));
        assert_eq!(accuracy("NONE"), None);
        assert_eq!(accuracy(""), None);
    }
}
