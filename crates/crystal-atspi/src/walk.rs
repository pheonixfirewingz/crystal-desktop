//! Reading one window's AT-SPI tree into a Crystal snapshot.
//!
//! A [`Walk`] asks the app for each object's role, states, name, and
//! interfaces, then (for objects that are shown) its children, extents,
//! text, and value. Calls are pipelined (at most [`MAX_IN_FLIGHT`] at once)
//! and every answer is handled as it arrives, so a large page costs a few
//! round trips per level rather than one per call. Hidden subtrees are not
//! walked, unnamed containers are folded into their parents, and the walk
//! stops at [`MAX_WALK_NODES`] objects or its deadline, whichever comes
//! first; what was read by then is delivered, marked truncated.

use crate::broker::ConnId;
use crate::roles::{self, Interfaces, States};
use crystal_ui::dbus::{Kind, Message, Value};
use crystal_wayland::a11y::{
    A11yNode, A11ySnapshot, ActionFlags, MAX_DEPTH, MAX_STRING_BYTES, Rect, Role, StateFlags,
    TextSelection,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// Objects read per walk.
pub const MAX_WALK_NODES: usize = 2000;
/// Calls waiting on the app at once.
pub const MAX_IN_FLIGHT: usize = 256;
/// How long a walk may take: under the compositor's two seconds, so a
/// partial tree arrives rather than a timeout.
pub const WALK_TIME: Duration = Duration::from_millis(1500);
/// Characters of text read per object.
const MAX_TEXT_CHARS: i32 = 2000;
/// Bytes of encoded snapshot the walk aims under (the limit is 1 MiB).
const MAX_SNAPSHOT_ESTIMATE: usize = 900 * 1024;
/// Extents past this (in pixels) are taken as unknown.
const MAX_EXTENT: i32 = 1 << 15;
/// Labels of objects other than text fields are cut to this.
const MAX_LABEL_BYTES: usize = 512;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// `ATSPI_COORD_TYPE_WINDOW`: relative to the window.
const COORD_WINDOW: u32 = 1;

/// Where a window's tree is: the app's connection and its frame object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub conn: ConnId,
    pub path: String,
}

/// What the walk needs to send calls.
pub trait Caller {
    fn call(
        &mut self,
        conn: ConnId,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Option<u32>;
}

impl Caller for crate::broker::Broker {
    fn call(
        &mut self,
        conn: ConnId,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Option<u32> {
        crate::broker::Broker::call(self, conn, path, interface, member, args)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Query {
    Role,
    State,
    Name,
    Description,
    Interfaces,
    Children,
    Extents,
    Text,
    Caret,
    Selection,
    Value,
    Actions,
}

#[derive(Debug, Default)]
struct Node {
    conn: ConnId,
    path: String,
    parent: Option<usize>,
    depth: usize,
    role: Option<u32>,
    states: Option<States>,
    name: String,
    description: String,
    interfaces: Interfaces,
    interfaces_known: bool,
    n_actions: u32,
    children: Vec<usize>,
    extents: Option<(i32, i32, i32, i32)>,
    text: Option<String>,
    caret: Option<i32>,
    selection: Option<(i32, i32)>,
    value: Option<f64>,
    /// Calls not answered yet.
    waiting: u32,
    expanded: bool,
    failed: bool,
}

/// One object the walk deliberately left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRef {
    pub conn: ConnId,
    pub path: String,
    pub role: u32,
    pub interfaces: Interfaces,
}

/// The outcome of a finished walk.
pub enum Finished {
    Tree {
        snapshot: A11ySnapshot,
        /// What each node id names, for `perform`.
        nodes: HashMap<u64, NodeRef>,
    },
    /// Nothing readable: no frame matched, or the frame went away.
    Nothing,
}

enum Phase {
    /// Finding the window's frame among the apps' top-level objects.
    Locate,
    Tree,
}

/// The window a [`Walk`] is reading.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub window: u64,
    pub title: &'a str,
    pub focused: bool,
    /// Where the window starts in its surface (client-drawn shadow) and its
    /// logical size.
    pub geometry: ((i32, i32), (u32, u32)),
}

pub struct Walk {
    pub window: u64,
    pub deadline: Instant,
    phase: Phase,
    title: String,
    focused: bool,
    /// The window's origin in its surface and its size, from the
    /// compositor.
    geometry: ((i32, i32), (u32, u32)),
    nodes: Vec<Node>,
    /// Calls in flight: serial → (node, query).
    calls: HashMap<u32, (usize, Query)>,
    todo: VecDeque<(usize, Query)>,
    truncated: bool,
}

impl Walk {
    /// Starts reading `target`. With `located` the frame is known and read
    /// at once; otherwise the frame is found among `roots` (each app
    /// connection that may own the window and its root object) by title,
    /// then by focus.
    pub fn start(
        caller: &mut impl Caller,
        target: Target<'_>,
        located: Option<&Located>,
        roots: &[(ConnId, String)],
        now: Instant,
    ) -> Self {
        let mut walk = Self {
            window: target.window,
            deadline: now + WALK_TIME,
            phase: Phase::Locate,
            title: target.title.to_owned(),
            focused: target.focused,
            geometry: target.geometry,
            nodes: Vec::new(),
            calls: HashMap::new(),
            todo: VecDeque::new(),
            truncated: false,
        };
        match located {
            Some(located) => walk.begin_tree(located.conn, located.path.clone()),
            None => {
                for (conn, path) in roots {
                    let index = walk.push(*conn, path.clone(), None, 0);
                    walk.nodes[index].expanded = true;
                    walk.todo.push_back((index, Query::Children));
                }
            }
        }
        walk.pump(caller);
        walk
    }

    fn begin_tree(&mut self, conn: ConnId, path: String) {
        self.phase = Phase::Tree;
        self.nodes.clear();
        self.calls.clear();
        self.todo.clear();
        let root = self.push(conn, path, None, 0);
        self.stage_one(root);
    }

    fn push(&mut self, conn: ConnId, path: String, parent: Option<usize>, depth: usize) -> usize {
        self.nodes.push(Node {
            conn,
            path,
            parent,
            depth,
            ..Node::default()
        });
        self.nodes.len() - 1
    }

    fn stage_one(&mut self, index: usize) {
        for query in [Query::Role, Query::State, Query::Name, Query::Interfaces] {
            self.todo.push_back((index, query));
        }
    }

    /// Sends queued calls while fewer than [`MAX_IN_FLIGHT`] wait.
    fn pump(&mut self, caller: &mut impl Caller) {
        while self.calls.len() < MAX_IN_FLIGHT {
            let Some((index, query)) = self.todo.pop_front() else {
                break;
            };
            let node = &self.nodes[index];
            let (interface, member, args): (&str, &str, Vec<Value>) = match query {
                Query::Role => (ACCESSIBLE, "GetRole", Vec::new()),
                Query::State => (ACCESSIBLE, "GetState", Vec::new()),
                Query::Interfaces => (ACCESSIBLE, "GetInterfaces", Vec::new()),
                Query::Children => (ACCESSIBLE, "GetChildren", Vec::new()),
                // One property at a time: some toolkits abort on `GetAll`
                // (at-spi2-atk writes a malformed dictionary for a few
                // objects and libdbus kills the app).
                Query::Name => (
                    PROPERTIES,
                    "Get",
                    vec![Value::str(ACCESSIBLE), Value::str("Name")],
                ),
                Query::Description => (
                    PROPERTIES,
                    "Get",
                    vec![Value::str(ACCESSIBLE), Value::str("Description")],
                ),
                Query::Extents => (
                    "org.a11y.atspi.Component",
                    "GetExtents",
                    vec![Value::U32(COORD_WINDOW)],
                ),
                Query::Text => (
                    "org.a11y.atspi.Text",
                    "GetText",
                    vec![Value::I32(0), Value::I32(MAX_TEXT_CHARS)],
                ),
                Query::Caret => (
                    PROPERTIES,
                    "Get",
                    vec![Value::str("org.a11y.atspi.Text"), Value::str("CaretOffset")],
                ),
                Query::Selection => ("org.a11y.atspi.Text", "GetSelection", vec![Value::I32(0)]),
                Query::Value => (
                    PROPERTIES,
                    "Get",
                    vec![
                        Value::str("org.a11y.atspi.Value"),
                        Value::str("CurrentValue"),
                    ],
                ),
                Query::Actions => (
                    PROPERTIES,
                    "Get",
                    vec![Value::str("org.a11y.atspi.Action"), Value::str("NActions")],
                ),
            };
            let (conn, path) = (node.conn, node.path.clone());
            match caller.call(conn, &path, interface, member, &args) {
                Some(serial) => {
                    self.nodes[index].waiting += 1;
                    self.calls.insert(serial, (index, query));
                }
                None => self.nodes[index].failed = true,
            }
        }
    }

    /// Whether a reply on `conn` with `serial` belongs to this walk.
    pub fn owns(&self, conn: ConnId, serial: u32) -> bool {
        self.calls
            .get(&serial)
            .is_some_and(|&(index, _)| self.nodes[index].conn == conn)
    }

    /// Handles one reply. Returns the finished outcome once nothing is
    /// left to ask, or the frame was found and the tree walk restarted.
    pub fn reply(
        &mut self,
        caller: &mut impl Caller,
        serial: u32,
        message: &Message,
        generation: u64,
    ) -> Option<Finished> {
        let (index, query) = self.calls.remove(&serial)?;
        let node = &mut self.nodes[index];
        node.waiting = node.waiting.saturating_sub(1);
        if message.kind == Some(Kind::Error) {
            if matches!(query, Query::Role | Query::State | Query::Interfaces) {
                node.failed = true;
            }
        } else {
            self.apply(index, query, &message.args);
        }
        self.advance(index);
        self.pump(caller);
        self.check_done(caller, generation)
    }

    fn apply(&mut self, index: usize, query: Query, args: &[Value]) {
        let first = args.first().map(Value::unvariant);
        match query {
            Query::Role => self.nodes[index].role = first.and_then(Value::as_u32),
            Query::State => {
                let words: Vec<u32> = first
                    .map(Value::items)
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(Value::as_u32)
                    .collect();
                self.nodes[index].states = Some(States::from_words(&words));
            }
            Query::Name => {
                self.nodes[index].name = first.and_then(Value::as_str).unwrap_or("").to_owned();
            }
            Query::Description => {
                self.nodes[index].description =
                    first.and_then(Value::as_str).unwrap_or("").to_owned();
            }
            Query::Interfaces => {
                let names = first.map(Value::items).unwrap_or(&[]);
                let node = &mut self.nodes[index];
                node.interfaces = Interfaces::from_names(names.iter().filter_map(Value::as_str));
                node.interfaces_known = true;
            }
            Query::Children => self.add_children(index, first.map(Value::items).unwrap_or(&[])),
            Query::Extents => {
                let fields = first.map(Value::fields).unwrap_or(&[]);
                let n = |i: usize| {
                    fields
                        .get(i)
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
                };
                if fields.len() == 4 {
                    self.nodes[index].extents = Some((n(0), n(1), n(2), n(3)));
                }
            }
            Query::Text => {
                self.nodes[index].text = first.and_then(Value::as_str).map(str::to_owned);
            }
            Query::Caret => {
                self.nodes[index].caret = first
                    .and_then(Value::as_i64)
                    .and_then(|caret| i32::try_from(caret).ok());
            }
            Query::Selection => {
                let start = args.first().and_then(Value::as_i64);
                let end = args.get(1).and_then(Value::as_i64);
                if let (Some(start), Some(end)) = (start, end)
                    && start != end
                {
                    self.nodes[index].selection = Some((
                        start.clamp(0, i64::from(i32::MAX)) as i32,
                        end.clamp(0, i64::from(i32::MAX)) as i32,
                    ));
                }
            }
            Query::Value => {
                if let Some(Value::F64(value)) = first {
                    self.nodes[index].value = Some(*value);
                }
            }
            Query::Actions => {
                self.nodes[index].n_actions =
                    first.and_then(Value::as_i64).unwrap_or(0).clamp(0, 64) as u32;
            }
        }
    }

    fn add_children(&mut self, index: usize, refs: &[Value]) {
        let (conn, depth) = (self.nodes[index].conn, self.nodes[index].depth);
        let locating = matches!(self.phase, Phase::Locate);
        for child in refs {
            let fields = child.fields();
            let Some(path) = fields.get(1).and_then(Value::as_str) else {
                continue;
            };
            // Objects of another connection are not followed.
            let bus = fields.first().and_then(Value::as_str).unwrap_or("");
            if bus == crate::broker::BRIDGE_NAME || path == "/org/a11y/atspi/null" {
                continue;
            }
            if self.nodes.len() >= MAX_WALK_NODES || depth + 1 >= MAX_DEPTH * 4 {
                self.truncated = true;
                break;
            }
            let child = self.push(conn, path.to_owned(), Some(index), depth + 1);
            self.nodes[index].children.push(child);
            if locating {
                // Only what tells frames apart.
                for query in [Query::Role, Query::State, Query::Name] {
                    self.todo.push_back((child, query));
                }
                self.nodes[child].expanded = true;
            } else {
                self.stage_one(child);
            }
        }
    }

    /// Asks for the second stage once the first is answered.
    fn advance(&mut self, index: usize) {
        let node = &self.nodes[index];
        if node.expanded || node.waiting > 0 || node.failed {
            return;
        }
        let (Some(role), Some(states)) = (node.role, node.states) else {
            return;
        };
        if !node.interfaces_known {
            return;
        }
        let root = node.parent.is_none();
        let shown = roles::is_shown(states);
        self.nodes[index].expanded = true;
        if !root && !shown {
            return;
        }
        let node = &self.nodes[index];
        let interfaces = node.interfaces;
        let mut queries = Vec::new();
        queries.push(Query::Children);
        if node.name.trim().is_empty() {
            queries.push(Query::Description);
        }
        if interfaces.component {
            queries.push(Query::Extents);
        }
        if interfaces.text && roles::wants_text(role, states, !node.name.is_empty()) {
            queries.push(Query::Text);
            if states.has(roles::state::EDITABLE) {
                queries.push(Query::Caret);
                queries.push(Query::Selection);
            }
        }
        if interfaces.value {
            queries.push(Query::Value);
        }
        if interfaces.action {
            queries.push(Query::Actions);
        }
        for query in queries {
            self.todo.push_back((index, query));
        }
    }

    /// Drops calls waiting on a closed connection `conn` so the walk finishes
    /// without waiting for its deadline.
    pub fn connection_closed(
        &mut self,
        caller: &mut impl Caller,
        conn: ConnId,
        generation: u64,
    ) -> Option<Finished> {
        let mut affected = false;
        self.calls.retain(|_, &mut (index, _)| {
            if self.nodes[index].conn == conn {
                self.nodes[index].waiting = self.nodes[index].waiting.saturating_sub(1);
                self.nodes[index].failed = true;
                affected = true;
                false
            } else {
                true
            }
        });
        self.todo.retain(|&(index, _)| {
            if self.nodes[index].conn == conn {
                self.nodes[index].failed = true;
                affected = true;
                false
            } else {
                true
            }
        });
        if !affected {
            return None;
        }
        self.pump(caller);
        self.check_done(caller, generation)
    }

    /// Ends the walk at its deadline with what was read. A frame found
    /// too late is kept for the next walk ([`Self::located`]).
    pub fn expire(&mut self, generation: u64) -> Finished {
        self.truncated = true;
        self.calls.clear();
        self.todo.clear();
        if matches!(self.phase, Phase::Locate) {
            if let Some((conn, path)) = self.choose_frame() {
                self.begin_tree(conn, path);
                self.todo.clear();
            }
            return Finished::Nothing;
        }
        self.build(generation)
    }

    /// The frame the window shows, once located.
    pub fn located(&self) -> Option<Located> {
        matches!(self.phase, Phase::Tree).then(|| Located {
            conn: self.nodes[0].conn,
            path: self.nodes[0].path.clone(),
        })
    }

    /// The outcome, once nothing is left to ask.
    pub fn check_done(&mut self, caller: &mut impl Caller, generation: u64) -> Option<Finished> {
        if !self.calls.is_empty() || !self.todo.is_empty() {
            return None;
        }
        match self.phase {
            Phase::Locate => match self.choose_frame() {
                Some((conn, path)) => {
                    self.begin_tree(conn, path);
                    self.pump(caller);
                    self.check_done(caller, generation)
                }
                None => Some(Finished::Nothing),
            },
            Phase::Tree => Some(self.build(generation)),
        }
    }

    /// The top-level object that best matches the window: its name is the
    /// title, then it is active while the window has the keyboard. For a
    /// popup (`title == "Popup"`), prefer menu/popup/dialog top-levels over
    /// the main application frame.
    fn choose_frame(&self) -> Option<(ConnId, String)> {
        let title = self.title.trim();
        let popup = title == "Popup";
        let candidates: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|node| node.parent.is_some_and(|p| self.nodes[p].parent.is_none()))
            .filter(|node| !node.failed && node.role.is_some())
            .collect();
        if popup {
            let popups: Vec<&Node> = candidates
                .iter()
                .copied()
                .filter(|node| {
                    matches!(
                        node.role,
                        Some(
                            roles::role::POPUP_MENU
                                | roles::role::MENU
                                | roles::role::WINDOW
                                | roles::role::DIALOG
                        )
                    ) && roles::is_shown(node.states.unwrap_or_default())
                })
                .collect();
            return popups.last().map(|node| (node.conn, node.path.clone()));
        }
        let score = |node: &Node| {
            let states = node.states.unwrap_or_default();
            let name = node.name.trim();
            let mut score = 0;
            if !title.is_empty() && name == title {
                score += 8;
            } else if !title.is_empty()
                && !name.is_empty()
                && (title.contains(name) || name.contains(title))
            {
                score += 4;
            }
            if self.focused && states.has(roles::state::ACTIVE) {
                score += 2;
            }
            if roles::is_shown(states) {
                score += 1;
            }
            score
        };
        let best = candidates.iter().copied().max_by_key(|node| score(node))?;
        let only = candidates.len() == 1;
        (only || score(best) >= 2).then(|| (best.conn, best.path.clone()))
    }

    /// The snapshot: shown objects in tree order, unnamed containers
    /// folded away.
    fn build(&self, generation: u64) -> Finished {
        let Some(root) = self
            .nodes
            .first()
            .filter(|root| !root.failed && root.role.is_some())
        else {
            return Finished::Nothing;
        };
        let mut out: Vec<A11yNode> = Vec::new();
        let mut refs = HashMap::new();
        let mut ids = HashSet::new();
        let mut estimate = 0usize;
        let mut truncated = self.truncated;
        let ((shadow_x, shadow_y), (width, height)) = self.geometry;
        let root_rect = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let (frame_x, frame_y, frame_w, frame_h) = root.extents.unwrap_or((0, 0, 0, 0));
        // A frame larger than the window counts the client's shadow (as
        // Chromium does): its coordinates move by where the window starts.
        // A toolkit that measures the window itself (GTK 4) does not.
        let counts_shadow = (shadow_x, shadow_y) != (0, 0)
            && (i64::from(frame_w) > i64::from(width) || i64::from(frame_h) > i64::from(height));
        let origin = if counts_shadow {
            (
                frame_x.saturating_add(shadow_x),
                frame_y.saturating_add(shadow_y),
            )
        } else {
            (frame_x, frame_y)
        };
        // (walk index, output parent, output depth)
        let mut stack: Vec<(usize, Option<usize>, usize)> = vec![(0, None, 0)];
        while let Some((index, parent, depth)) = stack.pop() {
            let node = &self.nodes[index];
            if node.failed || node.role.is_none() {
                continue;
            }
            let states = node.states.unwrap_or_default();
            if index != 0 && !roles::is_shown(states) {
                continue;
            }
            let converted = convert(node, origin, root_rect, parent.map(|p| out[p].rect));
            let parent_label = parent.map(|p| out[p].label.as_str());
            let fold = index != 0
                && (is_transparent(&converted)
                    || is_wrapper(&converted, node.children.len())
                    || is_echo(&converted, parent_label));
            let here = if fold {
                parent
            } else {
                if depth >= MAX_DEPTH || out.len() >= MAX_WALK_NODES {
                    truncated = true;
                    continue;
                }
                estimate +=
                    64 + converted.label.len() + converted.value.as_ref().map_or(0, String::len);
                if estimate > MAX_SNAPSHOT_ESTIMATE {
                    truncated = true;
                    continue;
                }
                let mut converted = converted;
                let mut id = node_id(&node.path);
                while !ids.insert(id) {
                    id = id.wrapping_add(0x9e37_79b9_7f4a_7c15);
                }
                converted.id = id;
                if index == 0 {
                    converted.role = Role::Window;
                    if root_rect.width > 0 && root_rect.height > 0 {
                        converted.rect = root_rect;
                    }
                    if converted.label.is_empty() {
                        converted.label = clamp(self.title.trim(), MAX_LABEL_BYTES);
                    }
                }
                let at = out.len();
                out.push(converted);
                if let Some(parent) = parent {
                    out[parent].children.push(at as u32);
                }
                refs.insert(
                    id,
                    NodeRef {
                        conn: node.conn,
                        path: node.path.clone(),
                        role: node.role.unwrap_or(0),
                        interfaces: node.interfaces,
                    },
                );
                Some(at)
            };
            let child_depth = if fold { depth } else { depth + 1 };
            // Reversed so the first child is handled first.
            for &child in node.children.iter().rev() {
                stack.push((child, here, child_depth));
            }
        }
        if out.is_empty() {
            return Finished::Nothing;
        }
        Finished::Tree {
            snapshot: A11ySnapshot {
                generation,
                truncated,
                nodes: out,
            },
            nodes: refs,
        }
    }
}

/// Folded away: a container that says and does nothing.
fn is_transparent(node: &A11yNode) -> bool {
    node.role == Role::Group
        && node.label.is_empty()
        && node.value.is_none()
        && node.actions.difference_is_scroll_only()
        && !node.states.contains(StateFlags::FOCUSED)
        && !node.states.contains(StateFlags::LIVE)
}

/// Folded away: an unnamed container around a single object (web pages
/// wrap everything clickable in such layers).
fn is_wrapper(node: &A11yNode, children: usize) -> bool {
    children == 1
        && node.role == Role::Group
        && node.label.is_empty()
        && node.value.is_none()
        && !node.states.contains(StateFlags::FOCUSED)
        && !node.states.contains(StateFlags::LIVE)
}

/// Folded away: text that repeats its parent's name (a button's label, a
/// paragraph's text run).
fn is_echo(node: &A11yNode, parent_label: Option<&str>) -> bool {
    node.role == Role::Label
        && node.value.is_none()
        && !node.label.is_empty()
        && parent_label == Some(node.label.as_str())
}

trait ScrollOnly {
    fn difference_is_scroll_only(self) -> bool;
}

impl ScrollOnly for ActionFlags {
    fn difference_is_scroll_only(self) -> bool {
        let mut rest = self;
        rest.remove(ActionFlags::SCROLL_INTO_VIEW);
        rest.remove(ActionFlags::FOCUS);
        rest == ActionFlags::NONE
    }
}

fn convert(node: &Node, origin: (i32, i32), root: Rect, parent: Option<Rect>) -> A11yNode {
    let role_code = node.role.unwrap_or(0);
    let states = node.states.unwrap_or_default();
    let role = roles::map_role(role_code, states);
    let flags = roles::map_states(role_code, states);
    let actions = roles::map_actions(role_code, states, node.interfaces, node.n_actions);
    let secret = flags.contains(StateFlags::SECRET);
    let rect = match node.extents {
        // Toolkits report nonsense for objects not laid out yet.
        Some((x, y, w, h))
            if (1..=MAX_EXTENT).contains(&w)
                && (1..=MAX_EXTENT).contains(&h)
                && x.abs() <= MAX_EXTENT
                && y.abs() <= MAX_EXTENT =>
        {
            Rect {
                x: x.saturating_sub(origin.0),
                y: y.saturating_sub(origin.1),
                width: w as u32,
                height: h as u32,
            }
        }
        _ => parent.unwrap_or(root),
    };
    let text_field = matches!(role, Role::TextField | Role::TextArea);
    let mut label = if node.name.trim().is_empty() {
        node.description.trim().to_owned()
    } else {
        node.name.trim().to_owned()
    };
    let mut value = None;
    let mut selection = None;
    if !secret {
        if let Some(text) = &node.text {
            if text_field || !label.is_empty() {
                let text = clamp(text, MAX_STRING_BYTES);
                selection = text_selection(&text, node.caret, node.selection);
                value = Some(text);
            } else {
                label = text.clone();
            }
        } else if let Some(number) = node.value {
            value = Some(roles::format_number(number));
        }
    }
    A11yNode {
        id: 0,
        role,
        label: clamp(&label, MAX_LABEL_BYTES),
        value,
        selection,
        rect,
        states: flags,
        actions,
        children: Vec::new(),
    }
}

/// Character offsets as byte offsets into `text`.
fn text_selection(
    text: &str,
    caret: Option<i32>,
    selection: Option<(i32, i32)>,
) -> Option<TextSelection> {
    let byte = |chars: i32| -> Option<u32> {
        let chars = usize::try_from(chars).ok()?;
        let at = text
            .char_indices()
            .map(|(at, _)| at)
            .chain(std::iter::once(text.len()))
            .nth(chars)?;
        u32::try_from(at).ok()
    };
    match selection {
        Some((start, end)) => Some(TextSelection {
            anchor: byte(start)?,
            caret: byte(end)?,
        }),
        None => caret.and_then(byte).map(TextSelection::caret),
    }
}

/// `text` cut to at most `max` bytes on a character boundary.
fn clamp(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// A node id stable across snapshots: FNV-1a of the object path (never 0).
pub fn node_id(path: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash.max(1)
}

#[cfg(test)]
mod tests;
