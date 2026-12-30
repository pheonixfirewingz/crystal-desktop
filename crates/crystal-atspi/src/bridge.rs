//! The bridge between the compositor's broker and the apps on the private
//! bus: windows the compositor lists, snapshot walks, actions, and change
//! events.

use crate::broker::{Broker, ConnId, Incoming};
use crate::roles;
use crate::walk::{Finished, Located, NodeRef, Target, Walk};
use crystal_ui::dbus::{Kind, Message, Value};
use crystal_wayland::a11y::wire::{PERFORMED_OK, PERFORMED_REFUSED, PERFORMED_UNKNOWN};
use crystal_wayland::a11y::{A11ySnapshot, Action};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// Walks running at once; more requests are answered `no_tree`.
const MAX_WALKS: usize = 8;
/// Actions waiting on apps at once; more are refused.
const MAX_PERFORMS: usize = 16;
/// How long an action may wait on the app (the compositor gives up at two
/// seconds; a late answer is dropped there).
const PERFORM_TIME: Duration = Duration::from_secs(2);
/// Windows whose last tree is kept for actions.
const MAX_TREES: usize = 8;
/// At most one `changed` per window in this interval: each one makes the
/// reader or the agent walk the tree again.
pub const CHANGE_INTERVAL: Duration = Duration::from_millis(250);
/// The AT-SPI events apps are asked for while a window is followed.
pub const EVENTS: &[&str] = &[
    "object:children-changed",
    "object:state-changed",
    "object:property-change",
    "object:text-changed",
];

/// A window as the compositor lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub pid: u32,
    pub app_id: String,
    pub title: String,
    pub focused: bool,
    /// Where the window starts in its surface (a client-drawn shadow).
    pub origin: (i32, i32),
    /// The window's logical size.
    pub size: (u32, u32),
}

/// What goes back to the compositor.
#[derive(Debug, PartialEq)]
pub enum Out {
    Snapshot { serial: u32, snapshot: A11ySnapshot },
    NoTree(u32),
    Performed { serial: u32, result: u32 },
    Changed(u64),
}

/// An action requested by the compositor for one node.
#[derive(Debug)]
pub struct PerformRequest {
    pub serial: u32,
    pub window: u64,
    pub node: u64,
    pub action: Option<Action>,
    pub value: String,
}

/// One action in progress.
struct Perform {
    serial: u32,
    node: NodeRef,
    /// `GetActions` was asked; `DoAction` comes next.
    listing_actions: bool,
    deadline: Instant,
}

struct ChangeGate {
    last: Instant,
    held: bool,
}

#[derive(Default)]
pub struct Bridge {
    enabled: bool,
    windows: HashMap<u64, WindowInfo>,
    subscribed: HashSet<u64>,
    located: HashMap<u64, Located>,
    /// The last tree of each recently read window, oldest first.
    trees: VecDeque<(u64, HashMap<u64, NodeRef>)>,
    generations: HashMap<u64, u64>,
    walks: Vec<(Walk, Vec<u32>)>,
    /// Keyed by the app's connection and the call's serial.
    performs: HashMap<(ConnId, u32), Perform>,
    changes: HashMap<u64, ChangeGate>,
    out: Vec<Out>,
}

impl Bridge {
    pub fn take_out(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub fn set_enabled(&mut self, broker: &mut Broker, on: bool) {
        self.enabled = on;
        if !on {
            self.subscribed.clear();
            self.trees.clear();
            self.located.clear();
            self.changes.clear();
            for (_, serials) in self.walks.drain(..) {
                self.out.extend(serials.into_iter().map(Out::NoTree));
            }
            for (_, perform) in self.performs.drain() {
                self.out.push(Out::Performed {
                    serial: perform.serial,
                    result: PERFORMED_REFUSED,
                });
            }
        }
        self.sync_events(broker);
    }

    pub fn window(&mut self, id: u64, info: WindowInfo) {
        if self
            .windows
            .get(&id)
            .is_some_and(|old| old.pid != info.pid || old.title != info.title)
        {
            self.located.remove(&id);
        }
        self.windows.insert(id, info);
    }

    pub fn window_removed(&mut self, broker: &mut Broker, id: u64) {
        self.windows.remove(&id);
        self.subscribed.remove(&id);
        self.located.remove(&id);
        self.generations.remove(&id);
        self.changes.remove(&id);
        self.trees.retain(|(window, _)| *window != id);
        let mut at = 0;
        while at < self.walks.len() {
            if self.walks[at].0.window == id {
                let (_, serials) = self.walks.swap_remove(at);
                self.out.extend(serials.into_iter().map(Out::NoTree));
            } else {
                at += 1;
            }
        }
        self.sync_events(broker);
    }

    pub fn subscribe(&mut self, broker: &mut Broker, id: u64, on: bool) {
        if on && self.windows.contains_key(&id) {
            self.subscribed.insert(id);
        } else {
            self.subscribed.remove(&id);
            self.changes.remove(&id);
        }
        self.sync_events(broker);
    }

    fn sync_events(&self, broker: &mut Broker) {
        if self.enabled && !self.subscribed.is_empty() {
            broker.set_events(EVENTS);
        } else {
            broker.set_events(&[]);
        }
    }

    /// The compositor asks for `window`'s tree.
    pub fn snapshot_request(
        &mut self,
        broker: &mut Broker,
        serial: u32,
        window: u64,
        now: Instant,
    ) {
        if let Some((_, serials)) = self
            .walks
            .iter_mut()
            .find(|(walk, _)| walk.window == window)
        {
            serials.push(serial);
            return;
        }
        let Some(info) = self.windows.get(&window).filter(|_| self.enabled) else {
            return self.out.push(Out::NoTree(serial));
        };
        if self.walks.len() >= MAX_WALKS {
            return self.out.push(Out::NoTree(serial));
        }
        let located = self
            .located
            .get(&window)
            .filter(|located| broker.is_open(located.conn))
            .cloned();
        let all = broker.roots();
        let by_pid: Vec<(ConnId, String)> = all
            .iter()
            .filter(|root| info.pid != 0 && root.1 == info.pid)
            .map(|root| (root.0, root.3.clone()))
            .collect();
        // An app behind a proxy (Flatpak) has another pid: then its frame
        // is found by title among every app's.
        let roots = if by_pid.is_empty() {
            all.iter().map(|root| (root.0, root.3.clone())).collect()
        } else {
            by_pid
        };
        if located.is_none() && roots.is_empty() {
            return self.out.push(Out::NoTree(serial));
        }
        let title = info.title.clone();
        let focused = info.focused;
        let geometry = (info.origin, info.size);
        let generation = self.next_generation(window);
        let mut walk = Walk::start(
            broker,
            Target {
                window,
                title: &title,
                focused,
                geometry,
            },
            located.as_ref(),
            &roots,
            now,
        );
        match walk.check_done(broker, generation) {
            Some(finished) => self.finish(walk, vec![serial], finished),
            None => self.walks.push((walk, vec![serial])),
        }
    }

    fn next_generation(&mut self, window: u64) -> u64 {
        let generation = self.generations.entry(window).or_insert(0);
        *generation += 1;
        *generation
    }

    fn finish(&mut self, walk: Walk, serials: Vec<u32>, finished: Finished) {
        if let Some(located) = walk.located() {
            self.located.insert(walk.window, located);
        }
        match finished {
            Finished::Tree { snapshot, nodes } => {
                self.trees.retain(|(window, _)| *window != walk.window);
                if self.trees.len() >= MAX_TREES {
                    self.trees.pop_front();
                }
                self.trees.push_back((walk.window, nodes));
                for serial in serials {
                    self.out.push(Out::Snapshot {
                        serial,
                        snapshot: snapshot.clone(),
                    });
                }
            }
            Finished::Nothing => {
                // The frame may have gone: look for it again next time.
                self.located.remove(&walk.window);
                self.out.extend(serials.into_iter().map(Out::NoTree));
            }
        }
    }

    /// The compositor asks for an action on a node of `window`'s last tree.
    pub fn perform(&mut self, broker: &mut Broker, request: PerformRequest, now: Instant) {
        let PerformRequest {
            serial,
            window,
            node,
            action,
            value,
        } = request;
        let Some(target) = self
            .trees
            .iter()
            .find(|(id, _)| *id == window)
            .and_then(|(_, nodes)| nodes.get(&node))
            .filter(|_| self.enabled)
            .cloned()
        else {
            return self.out.push(Out::Performed {
                serial,
                result: PERFORMED_UNKNOWN,
            });
        };
        let Some(action) = action.filter(|_| self.performs.len() < MAX_PERFORMS) else {
            return self.refuse(serial);
        };
        let interfaces = target.interfaces;
        let call = match action {
            Action::Activate if interfaces.action => broker.call(
                target.conn,
                &target.path,
                "org.a11y.atspi.Action",
                "GetActions",
                &[],
            ),
            Action::Focus if interfaces.component => broker.call(
                target.conn,
                &target.path,
                "org.a11y.atspi.Component",
                "GrabFocus",
                &[],
            ),
            Action::ScrollIntoView if interfaces.component => broker.call(
                target.conn,
                &target.path,
                "org.a11y.atspi.Component",
                "ScrollTo",
                // ATSPI_SCROLL_ANYWHERE
                &[Value::U32(6)],
            ),
            Action::SetValue if interfaces.editable_text => broker.call(
                target.conn,
                &target.path,
                "org.a11y.atspi.EditableText",
                "SetTextContents",
                &[Value::str(value.clone())],
            ),
            Action::SetValue if interfaces.value => match value.trim().parse::<f64>() {
                Ok(number) if number.is_finite() => broker.call(
                    target.conn,
                    &target.path,
                    "org.freedesktop.DBus.Properties",
                    "Set",
                    &[
                        Value::str("org.a11y.atspi.Value"),
                        Value::str("CurrentValue"),
                        Value::variant(Value::F64(number)),
                    ],
                ),
                _ => None,
            },
            _ => None,
        };
        // The value (a password, perhaps) is not kept once sent.
        drop(value);
        let Some(call) = call else {
            return self.refuse(serial);
        };
        self.performs.insert(
            (target.conn, call),
            Perform {
                serial,
                node: target,
                listing_actions: action == Action::Activate,
                deadline: now + PERFORM_TIME,
            },
        );
    }

    fn refuse(&mut self, serial: u32) {
        self.out.push(Out::Performed {
            serial,
            result: PERFORMED_REFUSED,
        });
    }

    /// Handles what the broker received.
    pub fn incoming(&mut self, broker: &mut Broker, incoming: Vec<Incoming>, now: Instant) {
        for item in incoming {
            match item {
                Incoming::Reply { conn, message } => self.reply(broker, conn, &message),
                Incoming::Event(conn) => self.event(conn, now),
                Incoming::Closed(conn) => {
                    self.located.retain(|_, located| located.conn != conn);
                    self.trees
                        .retain(|(_, nodes)| nodes.values().all(|node| node.conn != conn));
                    let mut dropped = Vec::new();
                    self.performs.retain(|&(owner, _), perform| {
                        if owner == conn {
                            dropped.push(perform.serial);
                            false
                        } else {
                            true
                        }
                    });
                    for serial in dropped {
                        self.refuse(serial);
                    }
                    let mut at = 0;
                    while at < self.walks.len() {
                        let generation = self
                            .generations
                            .get(&self.walks[at].0.window)
                            .copied()
                            .unwrap_or(0);
                        if let Some(finished) =
                            self.walks[at].0.connection_closed(broker, conn, generation)
                        {
                            let (walk, serials) = self.walks.swap_remove(at);
                            self.finish(walk, serials, finished);
                        } else {
                            at += 1;
                        }
                    }
                }
            }
        }
    }

    fn reply(&mut self, broker: &mut Broker, conn: ConnId, message: &Message) {
        let Some(serial) = message.reply_serial else {
            return;
        };
        if let Some(at) = self
            .walks
            .iter()
            .position(|(walk, _)| walk.owns(conn, serial))
        {
            let generation = self
                .generations
                .get(&self.walks[at].0.window)
                .copied()
                .unwrap_or(0);
            let finished = self.walks[at].0.reply(broker, serial, message, generation);
            if let Some(finished) = finished {
                let (walk, serials) = self.walks.swap_remove(at);
                self.finish(walk, serials, finished);
            }
            return;
        }
        let Some(perform) = self.performs.remove(&(conn, serial)) else {
            return;
        };
        if message.kind == Some(Kind::Error) {
            return self.refuse(perform.serial);
        }
        if perform.listing_actions {
            // `GetActions` answered: run the one that clicks.
            let names: Vec<&str> = message
                .args
                .first()
                .map(Value::items)
                .unwrap_or(&[])
                .iter()
                .filter_map(|action| action.fields().first().and_then(Value::as_str))
                .collect();
            if names.is_empty() {
                return self.refuse(perform.serial);
            }
            let index = roles::activate_index(names);
            let Some(call) = broker.call(
                perform.node.conn,
                &perform.node.path,
                "org.a11y.atspi.Action",
                "DoAction",
                &[Value::I32(index)],
            ) else {
                return self.refuse(perform.serial);
            };
            self.performs.insert(
                (conn, call),
                Perform {
                    listing_actions: false,
                    ..perform
                },
            );
            return;
        }
        // GrabFocus, ScrollTo, DoAction, and SetTextContents answer a
        // boolean; Properties.Set answers nothing.
        let ok = message
            .args
            .first()
            .map(Value::unvariant)
            .and_then(Value::as_bool)
            .unwrap_or(true);
        self.out.push(Out::Performed {
            serial: perform.serial,
            result: if ok { PERFORMED_OK } else { PERFORMED_REFUSED },
        });
    }

    /// An app's tree changed: each followed window it shows is told, at
    /// most once per [`CHANGE_INTERVAL`].
    fn event(&mut self, conn: ConnId, now: Instant) {
        let windows: Vec<u64> = self
            .subscribed
            .iter()
            .copied()
            .filter(|window| self.located.get(window).is_some_and(|l| l.conn == conn))
            .collect();
        for window in windows {
            match self.changes.get_mut(&window) {
                Some(gate) if now < gate.last + CHANGE_INTERVAL => gate.held = true,
                _ => {
                    self.changes.insert(
                        window,
                        ChangeGate {
                            last: now,
                            held: false,
                        },
                    );
                    self.out.push(Out::Changed(window));
                }
            }
        }
    }

    /// The nearest deadline: a walk, an action, or a held change.
    pub fn deadline(&self) -> Option<Instant> {
        let walks = self.walks.iter().map(|(walk, _)| walk.deadline);
        let performs = self.performs.values().map(|perform| perform.deadline);
        let changes = self
            .changes
            .values()
            .filter(|gate| gate.held)
            .map(|gate| gate.last + CHANGE_INTERVAL);
        walks.chain(performs).chain(changes).min()
    }

    /// Ends what is due at `now`.
    pub fn expire(&mut self, now: Instant) {
        let mut at = 0;
        while at < self.walks.len() {
            if self.walks[at].0.deadline <= now {
                let (mut walk, serials) = self.walks.swap_remove(at);
                let generation = self.generations.get(&walk.window).copied().unwrap_or(0);
                let finished = walk.expire(generation);
                self.finish(walk, serials, finished);
            } else {
                at += 1;
            }
        }
        // The compositor already answered these `timeout`.
        self.performs.retain(|_, perform| perform.deadline > now);
        for (&window, gate) in &mut self.changes {
            if gate.held && now >= gate.last + CHANGE_INTERVAL {
                gate.held = false;
                gate.last = now;
                self.out.push(Out::Changed(window));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(title: &str) -> WindowInfo {
        WindowInfo {
            pid: 100,
            app_id: "org.example.App".into(),
            title: title.into(),
            focused: true,
            origin: (0, 0),
            size: (640, 480),
        }
    }

    #[test]
    fn disabling_and_removing_windows_clear_state_and_deadlines() {
        let mut broker = Broker::new(1000);
        let mut bridge = Bridge::default();
        let now = Instant::now();
        bridge.set_enabled(&mut broker, true);
        bridge.window(1, info("App"));
        bridge.subscribe(&mut broker, 1, true);
        bridge.located.insert(
            1,
            Located {
                conn: 5,
                path: "/frame".into(),
            },
        );
        // Two events inside CHANGE_INTERVAL emit one now and hold one trailing.
        bridge.incoming(
            &mut broker,
            vec![Incoming::Event(5), Incoming::Event(5)],
            now,
        );
        assert_eq!(bridge.take_out(), vec![Out::Changed(1)]);
        assert_eq!(bridge.deadline(), Some(now + CHANGE_INTERVAL));

        // After CHANGE_INTERVAL, expire flushes the trailing change and drops the deadline.
        bridge.expire(now + CHANGE_INTERVAL);
        assert_eq!(bridge.take_out(), vec![Out::Changed(1)]);
        assert_eq!(bridge.deadline(), None);

        // Disabling clears everything, including held change deadlines.
        bridge.incoming(
            &mut broker,
            vec![Incoming::Event(5), Incoming::Event(5)],
            now + CHANGE_INTERVAL,
        );
        let _ = bridge.take_out();
        assert!(bridge.deadline().is_some());
        bridge.set_enabled(&mut broker, false);
        assert_eq!(bridge.deadline(), None);

        // Snapshot request while disabled answers NoTree immediately.
        bridge.snapshot_request(&mut broker, 7, 1, now);
        assert_eq!(bridge.take_out(), vec![Out::NoTree(7)]);
    }
}
