//! What the screen reader says and asks for, without any I/O.
//!
//! [`Reader`] takes the compositor's events (windows, focus, snapshots,
//! changes, results) and the user's commands, and answers with
//! [`Output`]s: speech, subscriptions, snapshot requests, and actions. The
//! event loop in `main.rs` carries them out. Keeping this pure lets the
//! tests drive every announcement without a compositor or a synthesizer.

use crate::speech::Priority;
use crystal_wayland::a11y::wire::{
    COMMAND_ACTIVATE, COMMAND_FIRST, COMMAND_FOCUS, COMMAND_LAST, COMMAND_NEXT,
    COMMAND_NEXT_HEADING, COMMAND_NEXT_WINDOW, COMMAND_PREVIOUS, COMMAND_PREVIOUS_HEADING,
    COMMAND_PREVIOUS_WINDOW, COMMAND_REPEAT, COMMAND_SAY_ALL, COMMAND_STOP, COMMAND_WHERE_AM_I,
    OUTCOME_BUSY, OUTCOME_OK, OUTCOME_TIMEOUT,
};
use crystal_wayland::a11y::{
    A11yNode, A11ySnapshot, Action, ActionFlags, Role, StateFlags, TextSelection,
};
use std::collections::{BTreeMap, HashMap};

/// Windows remembered at once. The compositor lists far fewer; this only
/// bounds a misbehaving peer.
pub const MAX_WINDOWS: usize = 512;
/// Bytes of text one "say all" speaks before it stops at an item boundary.
/// The cursor stays on the last item spoken, so the command continues.
pub const MAX_SAY_ALL_BYTES: usize = 32 * 1024;
/// Live regions whose text is remembered for change announcements.
pub const MAX_LIVE_NODES: usize = 256;
/// Selected text longer than this is announced by its length instead.
pub const MAX_SPOKEN_SELECTION: usize = 200;

/// What is said while typing into an editor (`reader_echo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Echo {
    #[default]
    Characters,
    Words,
    CharactersAndWords,
    Off,
}

impl Echo {
    /// A `crystal_config::READER_ECHO_CHOICES` choice.
    pub fn from_choice(choice: &str) -> Self {
        match choice {
            "Words" => Self::Words,
            "Characters and words" => Self::CharactersAndWords,
            "Off" => Self::Off,
            _ => Self::Characters,
        }
    }

    fn characters(self) -> bool {
        matches!(self, Self::Characters | Self::CharactersAndWords)
    }

    fn words(self) -> bool {
        matches!(self, Self::Words | Self::CharactersAndWords)
    }
}

/// Something the event loop must do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Speak `text`, either interrupting current speech or queueing behind it.
    Speak {
        text: String,
        priority: Priority,
    },
    /// Silence speech now.
    Stop,
    Subscribe {
        window: u64,
        on: bool,
    },
    Snapshot {
        serial: u32,
        window: u64,
    },
    Perform {
        serial: u32,
        window: u64,
        node: u64,
        generation: u64,
        action: Action,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowInfo {
    app_id: String,
    title: String,
    /// Crystal's own shell, desktop, or lock screen: the title says it all.
    trusted: bool,
}

/// What was said about the focused node, to tell what changed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FocusMemory {
    node: u64,
    label: String,
    role: Role,
    value: Option<String>,
    selection: Option<TextSelection>,
    states: StateFlags,
}

/// The window being read and its latest tree.
struct Reading {
    window: u64,
    snapshot: Option<A11ySnapshot>,
    /// Indices into `snapshot.nodes` worth stopping on, in reading order.
    items: Vec<usize>,
    /// The review cursor: a node id from `snapshot`.
    cursor: Option<u64>,
    focus: Option<FocusMemory>,
    live: HashMap<u64, String>,
    /// The next snapshot introduces the window (focus moved to it, or the
    /// user switched to it).
    introduce: bool,
}

impl Reading {
    fn new(window: u64) -> Self {
        Self {
            window,
            snapshot: None,
            items: Vec::new(),
            cursor: None,
            focus: None,
            live: HashMap::new(),
            introduce: true,
        }
    }
}

pub struct Reader {
    windows: BTreeMap<u64, WindowInfo>,
    focused: u64,
    reading: Option<Reading>,
    next_serial: u32,
    /// The snapshot request in flight: `(serial, window)`.
    snapshot_pending: Option<(u32, u64)>,
    /// A change arrived while a snapshot was in flight: ask again after.
    stale: bool,
    /// Perform requests in flight, to report refusals.
    performs: Vec<u32>,
    echo: Echo,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Self {
            windows: BTreeMap::new(),
            focused: 0,
            reading: None,
            next_serial: 0,
            snapshot_pending: None,
            stale: false,
            performs: Vec::new(),
            echo: Echo::default(),
        }
    }

    pub fn set_echo(&mut self, echo: Echo) {
        self.echo = echo;
    }

    /// What to say when the reader starts.
    pub fn start(&self) -> Vec<Output> {
        vec![say("Screen reader on")]
    }

    pub fn window(
        &mut self,
        id: u64,
        app_id: &str,
        title: &str,
        trusted: bool,
        focused: bool,
    ) -> Vec<Output> {
        if id == 0 || (!self.windows.contains_key(&id) && self.windows.len() >= MAX_WINDOWS) {
            return Vec::new();
        }
        self.windows.insert(
            id,
            WindowInfo {
                app_id: app_id.to_owned(),
                title: title.to_owned(),
                trusted,
            },
        );
        // The focus event is authoritative, but a window listed as focused
        // before any focus event still starts the reading.
        if focused && self.focused == 0 {
            return self.focus(id);
        }
        Vec::new()
    }

    pub fn window_removed(&mut self, id: u64) -> Vec<Output> {
        self.windows.remove(&id);
        if self.focused == id {
            self.focused = 0;
        }
        if self.reading.as_ref().is_some_and(|r| r.window == id) {
            // Its subscription ended with it.
            self.reading = None;
            self.snapshot_pending = None;
            self.stale = false;
        }
        Vec::new()
    }

    /// A blocked window behaves like a removed one, but stays listed.
    pub fn denied(&mut self, id: u64) -> Vec<Output> {
        if self.reading.as_ref().is_some_and(|r| r.window == id) {
            self.reading = None;
            self.snapshot_pending = None;
            self.stale = false;
        }
        Vec::new()
    }

    pub fn focus(&mut self, id: u64) -> Vec<Output> {
        self.focused = id;
        if id == 0 || !self.windows.contains_key(&id) {
            return Vec::new();
        }
        if self.reading.as_ref().is_some_and(|r| r.window == id) {
            return Vec::new();
        }
        self.read_window(id)
    }

    /// Starts reading `window`: follows it and asks for its tree. Its title
    /// is spoken when the tree arrives, with the focused item.
    fn read_window(&mut self, window: u64) -> Vec<Output> {
        let mut out = Vec::new();
        if let Some(previous) = self.reading.take() {
            out.push(Output::Subscribe {
                window: previous.window,
                on: false,
            });
        }
        self.reading = Some(Reading::new(window));
        self.snapshot_pending = None;
        self.stale = false;
        out.push(Output::Subscribe { window, on: true });
        out.extend(self.request_snapshot());
        out
    }

    fn request_snapshot(&mut self) -> Vec<Output> {
        let Some(window) = self.reading.as_ref().map(|r| r.window) else {
            return Vec::new();
        };
        if self.snapshot_pending.is_some() {
            self.stale = true;
            return Vec::new();
        }
        let serial = self.serial();
        self.snapshot_pending = Some((serial, window));
        vec![Output::Snapshot { serial, window }]
    }

    fn serial(&mut self) -> u32 {
        self.next_serial = self.next_serial.wrapping_add(1);
        self.next_serial
    }

    pub fn changed(&mut self, window: u64) -> Vec<Output> {
        if self.reading.as_ref().is_some_and(|r| r.window == window) {
            self.request_snapshot()
        } else {
            Vec::new()
        }
    }

    pub fn result(&mut self, serial: u32, outcome: u32) -> Vec<Output> {
        if self.snapshot_pending.is_some_and(|(s, _)| s == serial) {
            self.snapshot_pending = None;
            if std::mem::take(&mut self.stale) && outcome == OUTCOME_OK {
                return self.request_snapshot();
            }
            return Vec::new();
        }
        if let Some(at) = self.performs.iter().position(|&s| s == serial) {
            self.performs.remove(at);
            return match outcome {
                OUTCOME_OK => Vec::new(),
                OUTCOME_BUSY | OUTCOME_TIMEOUT => vec![say("Not responding")],
                _ => vec![say("Not available")],
            };
        }
        Vec::new()
    }

    /// The snapshot answering `serial`, already decoded. `None` when it
    /// could not be read or decoded.
    pub fn snapshot(&mut self, serial: u32, snapshot: Option<A11ySnapshot>) -> Vec<Output> {
        let Some((_, window)) = self.snapshot_pending.filter(|&(s, _)| s == serial) else {
            return Vec::new();
        };
        self.snapshot_pending = None;
        let mut out = Vec::new();
        if let Some(snapshot) = snapshot
            && let Some(reading) = self.reading.as_mut().filter(|r| r.window == window)
        {
            let info = self.windows.get(&window);
            out = absorb(reading, snapshot, info, self.echo);
        }
        if std::mem::take(&mut self.stale) {
            out.extend(self.request_snapshot());
        }
        out
    }

    pub fn command(&mut self, command: u32) -> Vec<Output> {
        match command {
            COMMAND_STOP => vec![Output::Stop],
            COMMAND_NEXT => self.step(Step::Next),
            COMMAND_PREVIOUS => self.step(Step::Previous),
            COMMAND_FIRST => self.step(Step::First),
            COMMAND_LAST => self.step(Step::Last),
            COMMAND_NEXT_HEADING => self.step(Step::NextHeading),
            COMMAND_PREVIOUS_HEADING => self.step(Step::PreviousHeading),
            COMMAND_REPEAT => self.repeat(),
            COMMAND_SAY_ALL => self.say_all(),
            COMMAND_WHERE_AM_I => self.where_am_i(),
            COMMAND_ACTIVATE => self.act(Action::Activate),
            COMMAND_FOCUS => self.act(Action::Focus),
            COMMAND_NEXT_WINDOW => self.cycle_window(true),
            COMMAND_PREVIOUS_WINDOW => self.cycle_window(false),
            _ => Vec::new(),
        }
    }

    fn step(&mut self, step: Step) -> Vec<Output> {
        let Some(reading) = self.reading.as_mut() else {
            return vec![say("No window")];
        };
        let Some(snapshot) = reading.snapshot.as_ref() else {
            return vec![say("Loading")];
        };
        if reading.items.is_empty() {
            return vec![say("Empty")];
        }
        let current = reading
            .cursor
            .and_then(|id| item_position(snapshot, &reading.items, id));
        let last = reading.items.len() - 1;
        let is_heading = |at: usize| snapshot.nodes[reading.items[at]].role == Role::Heading;
        let target = match step {
            Step::First => Some(0),
            Step::Last => Some(last),
            Step::Next => match current {
                None => Some(0),
                Some(at) if at < last => Some(at + 1),
                Some(_) => None,
            },
            Step::Previous => match current {
                None => Some(0),
                Some(at) if at > 0 => Some(at - 1),
                Some(_) => None,
            },
            Step::NextHeading => {
                let from = current.map_or(0, |at| at + 1);
                (from..=last).find(|&at| is_heading(at))
            }
            Step::PreviousHeading => {
                let to = current.unwrap_or(0);
                (0..to).rev().find(|&at| is_heading(at))
            }
        };
        let Some(target) = target else {
            return vec![say(match step {
                Step::Next | Step::Last => "End",
                Step::Previous | Step::First => "Start",
                Step::NextHeading | Step::PreviousHeading => "No more headings",
            })];
        };
        let node = &snapshot.nodes[reading.items[target]];
        reading.cursor = Some(node.id);
        vec![say(&describe(snapshot, node))]
    }

    fn cursor_node(&self) -> Option<(&Reading, &A11ySnapshot, &A11yNode)> {
        let reading = self.reading.as_ref()?;
        let snapshot = reading.snapshot.as_ref()?;
        let id = reading.cursor?;
        let node = snapshot.nodes.iter().find(|node| node.id == id)?;
        Some((reading, snapshot, node))
    }

    fn repeat(&self) -> Vec<Output> {
        match self.cursor_node() {
            Some((_, snapshot, node)) => vec![say(&describe(snapshot, node))],
            None => self.where_am_i(),
        }
    }

    fn say_all(&mut self) -> Vec<Output> {
        let Some(reading) = self.reading.as_mut() else {
            return vec![say("No window")];
        };
        let Some(snapshot) = reading.snapshot.as_ref() else {
            return vec![say("Loading")];
        };
        let start = reading
            .cursor
            .and_then(|id| item_position(snapshot, &reading.items, id))
            .unwrap_or(0);
        let mut text = String::new();
        for &index in reading.items.iter().skip(start) {
            let node = &snapshot.nodes[index];
            let line = describe(snapshot, node);
            if !text.is_empty() && text.len() + line.len() + 2 > MAX_SAY_ALL_BYTES {
                break;
            }
            if !text.is_empty() {
                text.push_str(". ");
            }
            text.push_str(&line);
            reading.cursor = Some(node.id);
        }
        if text.is_empty() {
            return vec![say("Empty")];
        }
        vec![say(&text)]
    }

    fn where_am_i(&self) -> Vec<Output> {
        let Some(reading) = self.reading.as_ref() else {
            return vec![say("No window")];
        };
        let mut text = self
            .windows
            .get(&reading.window)
            .map_or_else(|| "Window".into(), window_name);
        if let Some(snapshot) = reading.snapshot.as_ref() {
            match focused_node(snapshot) {
                Some(node) => {
                    text.push_str(". ");
                    text.push_str(&describe(snapshot, node));
                }
                None => text.push_str(". Nothing focused"),
            }
        }
        vec![say(&text)]
    }

    fn act(&mut self, action: Action) -> Vec<Output> {
        let Some((reading, snapshot, node)) = self.cursor_node() else {
            return vec![say("Nothing selected")];
        };
        let action = match action {
            // A control that cannot be activated may still take focus.
            Action::Activate if !node.actions.contains(ActionFlags::ACTIVATE) => Action::Focus,
            other => other,
        };
        if !node.actions.contains(action.flag()) {
            return vec![say(if action == Action::Focus {
                "Cannot focus"
            } else {
                "No action"
            })];
        }
        let (window, node, generation) = (reading.window, node.id, snapshot.generation);
        let serial = self.serial();
        if self.performs.len() >= 16 {
            self.performs.remove(0);
        }
        self.performs.push(serial);
        vec![Output::Perform {
            serial,
            window,
            node,
            generation,
            action,
        }]
    }

    /// Reads the next or previous window without moving keyboard focus.
    fn cycle_window(&mut self, forward: bool) -> Vec<Output> {
        let current = self.reading.as_ref().map(|r| r.window);
        let ids: Vec<u64> = self.windows.keys().copied().collect();
        if ids.is_empty() {
            return vec![say("No windows")];
        }
        let at = current.and_then(|id| ids.iter().position(|&w| w == id));
        let next = match (at, forward) {
            (None, _) => ids[0],
            (Some(at), true) => ids[(at + 1) % ids.len()],
            (Some(at), false) => ids[(at + ids.len() - 1) % ids.len()],
        };
        if Some(next) == current {
            return vec![say("Only one window")];
        }
        self.read_window(next)
    }
}

#[derive(Clone, Copy)]
enum Step {
    Next,
    Previous,
    First,
    Last,
    NextHeading,
    PreviousHeading,
}

fn say(text: &str) -> Output {
    Output::Speak {
        text: text.to_owned(),
        priority: Priority::Interrupt,
    }
}

fn queue(text: &str) -> Output {
    Output::Speak {
        text: text.to_owned(),
        priority: Priority::Queue,
    }
}

/// Takes in a new tree for the window being read, and says what the user
/// needs to hear: the window and its focused item when it is new, a focus
/// move, a change to the focused item, and changed live regions.
fn absorb(
    reading: &mut Reading,
    snapshot: A11ySnapshot,
    info: Option<&WindowInfo>,
    echo: Echo,
) -> Vec<Output> {
    let mut out = Vec::new();
    let items = reading_order(&snapshot);
    let focus = focused_node(&snapshot).map(|node| FocusMemory {
        node: node.id,
        label: node.label.clone(),
        role: node.role,
        value: node.value.clone(),
        selection: node.selection,
        states: node.states,
    });
    let first = reading.snapshot.is_none();
    if std::mem::take(&mut reading.introduce) {
        let mut text = info.map_or_else(|| "Window".into(), window_name);
        if let Some(node) = focused_node(&snapshot) {
            text.push_str(". ");
            text.push_str(&describe(&snapshot, node));
        }
        out.push(say(&text));
    } else if let Some(now) = &focus {
        match &reading.focus {
            Some(before) if before.node == now.node => {
                if let Some(text) = focus_change(before, now, echo) {
                    out.push(say(&text));
                }
            }
            _ => {
                let node = focused_node(&snapshot).expect("focus came from this snapshot");
                out.push(say(&describe(&snapshot, node)));
            }
        }
    }
    // Live regions: say what changed, after any focus speech.
    let mut live = HashMap::new();
    for node in snapshot
        .nodes
        .iter()
        .filter(|node| node.states.contains(StateFlags::LIVE) || node.role == Role::Alert)
        .take(MAX_LIVE_NODES)
    {
        let text = subtree_text(&snapshot, node);
        if !first && !text.is_empty() && reading.live.get(&node.id) != Some(&text) {
            out.push(queue(&text));
        }
        live.insert(node.id, text);
    }
    // The review cursor follows focus, and otherwise stays where it was
    // while that node still exists.
    let focus_moved = focus.as_ref().map(|f| f.node) != reading.focus.as_ref().map(|f| f.node);
    let cursor_alive = reading
        .cursor
        .is_some_and(|id| snapshot.nodes.iter().any(|node| node.id == id));
    if focus_moved || first || !cursor_alive {
        reading.cursor = focus
            .as_ref()
            .map(|f| f.node)
            .or_else(|| items.first().map(|&index| snapshot.nodes[index].id));
    }
    reading.items = items;
    reading.focus = focus;
    reading.live = live;
    reading.snapshot = Some(snapshot);
    out
}

/// What to say when the focused node stayed but changed: typed or deleted
/// text, a state flip, or a new label.
fn focus_change(before: &FocusMemory, now: &FocusMemory, echo: Echo) -> Option<String> {
    if before.label != now.label || before.role != now.role {
        return Some(join_nonempty(&[&now.label, role_name(now.role)]));
    }
    let mut parts: Vec<String> = Vec::new();
    let flipped = |flag: StateFlags| before.states.contains(flag) != now.states.contains(flag);
    if flipped(StateFlags::CHECKED) {
        parts.push(checked_word(now.role, now.states).into());
    }
    if flipped(StateFlags::EXPANDED) {
        parts.push(if now.states.contains(StateFlags::EXPANDED) {
            "expanded".into()
        } else {
            "collapsed".into()
        });
    }
    if flipped(StateFlags::SELECTED) && now.states.contains(StateFlags::SELECTED) {
        parts.push("selected".into());
    }
    if flipped(StateFlags::DISABLED) {
        parts.push(if now.states.contains(StateFlags::DISABLED) {
            "unavailable".into()
        } else {
            "available".into()
        });
    }
    if !now.states.contains(StateFlags::SECRET) {
        if before.value != now.value {
            let old = before.value.as_deref().unwrap_or("");
            let new = now.value.as_deref().unwrap_or("");
            if matches!(now.role, Role::TextField | Role::TextArea) {
                if let Some(text) = edit_echo(old, new, now.selection, echo) {
                    parts.push(text);
                }
            } else if !new.is_empty() {
                parts.push(new.into());
            }
        } else if before.selection != now.selection
            && let (Some(value), Some(selection)) = (now.value.as_deref(), now.selection)
            && let Some(text) = caret_speech(value, before.selection, selection)
        {
            parts.push(text);
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// What typing said: the inserted text (characters), the word just ended
/// (words), or the deleted text. A paste of more than one character is
/// always spoken; with echo off, single keys say nothing.
fn edit_echo(old: &str, new: &str, selection: Option<TextSelection>, echo: Echo) -> Option<String> {
    let (inserted, deleted) = text_edit(old, new);
    if inserted.is_empty() {
        return (!deleted.is_empty() && echo != Echo::Off)
            .then(|| format!("deleted {}", spoken_text(deleted)));
    }
    let single = inserted.chars().count() == 1;
    if !single {
        return Some(spoken_text(inserted));
    }
    let mut parts = Vec::new();
    if echo.characters() {
        parts.push(character_name(inserted.chars().next()?));
    }
    if echo.words() && inserted.chars().all(is_separator) {
        // The word that ends where the separator was typed.
        let end = selection
            .map(|s| s.caret as usize)
            .filter(|&caret| new.is_char_boundary(caret) && caret >= inserted.len())
            .map(|caret| caret - inserted.len())
            .filter(|&end| new.is_char_boundary(end))
            .unwrap_or(0);
        if let Some(word) = word_before(new, end) {
            parts.insert(0, word.to_owned());
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// What a caret or selection move says: the selection's change, else the
/// line (when the caret changed lines), the character (a one-character
/// move), or the word at the caret.
fn caret_speech(value: &str, before: Option<TextSelection>, now: TextSelection) -> Option<String> {
    let range = now.range();
    let old = before
        .map(TextSelection::range)
        .unwrap_or(now.caret as usize..now.caret as usize);
    if !now.is_empty() {
        // Grown: say what joined. Shrunk: say what left.
        if let Some(slice) = difference(&range, &old).and_then(|part| value.get(part)) {
            return Some(format!("{}, selected", spoken_selection(slice)));
        }
        return difference(&old, &range)
            .and_then(|part| value.get(part))
            .map(|slice| format!("{}, unselected", spoken_selection(slice)));
    }
    if !old.is_empty() {
        return Some("unselected".into());
    }
    let caret = floor_boundary(value, now.caret as usize);
    let previous = before.map_or(caret, |b| floor_boundary(value, b.caret as usize));
    let line_of = |at: usize| value[..at].matches('\n').count();
    if line_of(previous) != line_of(caret) {
        return Some(line_at(value, caret));
    }
    let moved = if previous <= caret {
        value[previous..caret].chars().count()
    } else {
        value[caret..previous].chars().count()
    };
    if moved == 1 {
        return Some(match value[caret..].chars().next() {
            Some('\n') | None => "end of line".into(),
            Some(c) => character_name(c),
        });
    }
    Some(match word_at(value, caret) {
        Some(word) => word.to_owned(),
        None => line_at(value, caret),
    })
}

/// The part of `a` outside `b`, when it is one range.
fn difference(
    a: &std::ops::Range<usize>,
    b: &std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    if a.start < b.start {
        Some(a.start..b.start.min(a.end))
    } else if a.end > b.end {
        Some(b.end.max(a.start)..a.end)
    } else {
        None
    }
}

fn spoken_selection(text: &str) -> String {
    if text.len() > MAX_SPOKEN_SELECTION {
        format!("{} characters", text.chars().count())
    } else {
        spoken_text(text)
    }
}

/// Text a synthesizer might skip: a lone character gets its name.
fn spoken_text(text: &str) -> String {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => character_name(c),
        _ if text.trim().is_empty() => "space".into(),
        _ => text.to_owned(),
    }
}

fn character_name(c: char) -> String {
    match c {
        ' ' => "space",
        '\n' => "new line",
        '\t' => "tab",
        '.' => "dot",
        ',' => "comma",
        ';' => "semicolon",
        ':' => "colon",
        '!' => "exclamation",
        '?' => "question",
        '\'' => "apostrophe",
        '"' => "quote",
        '(' => "left paren",
        ')' => "right paren",
        '-' => "dash",
        '_' => "underscore",
        '/' => "slash",
        '\\' => "backslash",
        '@' => "at",
        '#' => "hash",
        '&' => "and",
        '*' => "star",
        '+' => "plus",
        '=' => "equals",
        _ => return c.to_string(),
    }
    .into()
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || (c.is_ascii_punctuation() && !matches!(c, '\'' | '_' | '-'))
}

/// The word ending at byte `end`.
fn word_before(text: &str, end: usize) -> Option<&str> {
    let head = &text[..end];
    let start = head
        .char_indices()
        .rev()
        .find(|&(_, c)| is_separator(c))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let word = &head[start..];
    (!word.is_empty()).then_some(word)
}

/// The word starting at or containing byte `at`.
fn word_at(text: &str, at: usize) -> Option<&str> {
    let start = word_before(text, at).map_or(at, |word| at - word.len());
    let rest = &text[start..];
    let end = rest
        .char_indices()
        .find(|&(_, c)| is_separator(c))
        .map_or(rest.len(), |(i, _)| i);
    let word = &rest[..end];
    (!word.is_empty()).then_some(word)
}

/// The line holding byte `at`, or "blank".
fn line_at(text: &str, at: usize) -> String {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[start..end].trim();
    if line.is_empty() {
        "blank".into()
    } else {
        line.to_owned()
    }
}

/// The text inserted into and deleted from `old` to make `new`, around
/// their common start and end.
fn text_edit<'a>(old: &'a str, new: &'a str) -> (&'a str, &'a str) {
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map_or(old.len().min(new.len()), |((at, _), _)| at);
    let prefix = floor_boundary(new, prefix);
    let old_rest = &old[prefix..];
    let new_rest = &new[prefix..];
    let suffix = old_rest
        .chars()
        .rev()
        .zip(new_rest.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    (
        &new_rest[..new_rest.len() - suffix],
        &old_rest[..old_rest.len() - suffix],
    )
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn window_name(info: &WindowInfo) -> String {
    let title = info.title.trim();
    let app = if info.trusted && !title.is_empty() {
        String::new()
    } else {
        app_name(&info.app_id)
    };
    match (title.is_empty(), app.is_empty()) {
        // "new 1 — Beryl" already names its app.
        (false, false) if !title.to_lowercase().contains(&app.to_lowercase()) => {
            format!("{title}, {app}")
        }
        (false, _) => title.to_owned(),
        (true, false) => app,
        (true, true) => "Untitled window".into(),
    }
}

/// `org.example.TextEditor` → `TextEditor`; `crystal-onyx` stays.
fn app_name(app_id: &str) -> String {
    let id = app_id.trim();
    if id.contains('.') && !id.contains(' ') {
        id.rsplit('.').next().unwrap_or(id).to_owned()
    } else {
        id.to_owned()
    }
}

/// The node with keyboard focus: the deepest focused node in reading order.
fn focused_node(snapshot: &A11ySnapshot) -> Option<&A11yNode> {
    let mut found = None;
    walk(snapshot, |index| {
        let node = &snapshot.nodes[index];
        if node.states.contains(StateFlags::FOCUSED) && index != 0 {
            found = Some(node);
        }
    });
    found
}

fn item_position(snapshot: &A11ySnapshot, items: &[usize], id: u64) -> Option<usize> {
    items
        .iter()
        .position(|&index| snapshot.nodes[index].id == id)
}

/// Pre-order indices of the nodes worth stopping on: anything with text
/// or a value, and every control even without either.
fn reading_order(snapshot: &A11ySnapshot) -> Vec<usize> {
    let mut items = Vec::new();
    walk(snapshot, |index| {
        let node = &snapshot.nodes[index];
        if index == 0 {
            return;
        }
        let has_text = !node.label.trim().is_empty()
            || node.value.as_deref().is_some_and(|v| !v.trim().is_empty());
        let control = node.actions.bits() != 0 || is_control(node.role);
        if has_text || control {
            items.push(index);
        }
    });
    items
}

fn is_control(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Toggle
            | Role::TextField
            | Role::TextArea
            | Role::Slider
            | Role::Link
            | Role::Tab
            | Role::MenuItem
            | Role::ProgressBar
    )
}

/// Visits node indices in pre-order. The codec guarantees a tree with no
/// cycles and bounded depth; the explicit stack keeps it iterative anyway.
fn walk(snapshot: &A11ySnapshot, mut visit: impl FnMut(usize)) {
    if snapshot.nodes.is_empty() {
        return;
    }
    let mut stack = vec![0usize];
    while let Some(index) = stack.pop() {
        if let Some(node) = snapshot.nodes.get(index) {
            visit(index);
            stack.extend(node.children.iter().rev().map(|&child| child as usize));
        }
    }
}

/// The text of a node and its descendants, for live regions.
fn subtree_text(snapshot: &A11ySnapshot, node: &A11yNode) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        let value = (!node.states.contains(StateFlags::SECRET))
            .then_some(node.value.as_deref())
            .flatten();
        for text in [Some(node.label.as_str()), value].into_iter().flatten() {
            let text = text.trim();
            if !text.is_empty() && parts.last() != Some(&text) {
                parts.push(text);
            }
        }
        stack.extend(
            node.children
                .iter()
                .rev()
                .filter_map(|&child| snapshot.nodes.get(child as usize)),
        );
    }
    parts.join(", ")
}

/// How a node is spoken: its label, role, value, and states.
pub fn describe(snapshot: &A11ySnapshot, node: &A11yNode) -> String {
    let mut parts: Vec<String> = Vec::new();
    let label = node.label.trim();
    if !label.is_empty() {
        parts.push(label.to_owned());
    }
    let mut role = role_name(node.role).to_owned();
    if matches!(
        node.role,
        Role::List | Role::Menu | Role::TabList | Role::Grid
    ) {
        let count = node.children.len();
        role = format!(
            "{role}, {count} {}",
            if count == 1 { "item" } else { "items" }
        );
    }
    if !role.is_empty() {
        parts.push(role);
    }
    if node.states.contains(StateFlags::SECRET) {
        parts.push("protected".into());
    } else if let Some(value) = node.value.as_deref().map(str::trim)
        && !value.is_empty()
        && value != label
    {
        parts.push(value.to_owned());
    } else if matches!(node.role, Role::TextField | Role::TextArea) {
        parts.push("blank".into());
    }
    if node.role == Role::Toggle || node.states.contains(StateFlags::CHECKED) {
        parts.push(checked_word(node.role, node.states).into());
    }
    if node.states.contains(StateFlags::EXPANDED) {
        parts.push("expanded".into());
    }
    if node.states.contains(StateFlags::SELECTED) {
        parts.push("selected".into());
    }
    if node.states.contains(StateFlags::DISABLED) {
        parts.push("unavailable".into());
    }
    if parts.is_empty() {
        // An unlabelled control: its children may say what it is.
        let text = subtree_text(snapshot, node);
        return if text.is_empty() {
            "Unlabelled".into()
        } else {
            text
        };
    }
    parts.join(", ")
}

fn checked_word(role: Role, states: StateFlags) -> &'static str {
    match (role, states.contains(StateFlags::CHECKED)) {
        (Role::Toggle, true) => "on",
        (Role::Toggle, false) => "off",
        (_, true) => "checked",
        (_, false) => "not checked",
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Window | Role::Label | Role::Custom | Role::Cell | Role::ListItem => "",
        Role::Group => "group",
        Role::Button => "button",
        Role::Toggle => "switch",
        Role::Heading => "heading",
        Role::Image => "image",
        Role::TextField => "text field",
        Role::TextArea => "text area",
        Role::Slider => "slider",
        Role::List => "list",
        Role::Grid => "table",
        Role::Tab => "tab",
        Role::TabList => "tab list",
        Role::Menu => "menu",
        Role::MenuItem => "menu item",
        Role::Dialog => "dialog",
        Role::Alert => "alert",
        Role::ProgressBar => "progress bar",
        Role::Link => "link",
    }
}

fn join_nonempty(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests;
