//! Accessibility snapshots: the semantic tree an app exports, and the strict
//! binary codec apps, the compositor, and consumers exchange it in.
//!
//! Every snapshot is untrusted input. [`decode`] bounds every allocation by
//! the bytes actually present and the limits below, rejects anything
//! malformed, and never panics. [`sanitize`] is the compositor's second
//! redaction layer (`plan/accessibility.md`, I3 and I6).
//!
//! # Wire format (version 1, little-endian)
//!
//! Header, 20 bytes: magic `CA11`, version `u16`, flags `u16` (bit 0
//! truncated), generation `u64`, node count `u32`.
//!
//! Each node, 44 fixed bytes then variable data: id `u64`, role `u8`,
//! value marker `u8` (bit 0 a value, bit 1 a text selection, which needs a
//! value; other bits rejected), actions `u16`, states `u32`, x `i32`, y
//! `i32`, width `u32`, height `u32`, child count `u32`, label length `u32`,
//! value length `u32` (0 without a value); then child indices (`u32` each),
//! the label bytes, the value bytes, and with a selection its anchor and
//! caret (`u32` byte offsets into the value, on character boundaries).
//! Strings are UTF-8 without terminators.
//!
//! Node 0 is the root. Every other node is the child of exactly one node and
//! reachable from the root; nothing names the root as a child.

use std::fmt;

pub const MAGIC: [u8; 4] = *b"CA11";
pub const FORMAT_VERSION: u16 = 1;
/// Largest encoded snapshot.
pub const MAX_SNAPSHOT_BYTES: usize = 1 << 20;
/// Most nodes in a snapshot, root included.
pub const MAX_NODES: usize = 8192;
/// Most levels from the root (level 1) to the deepest leaf.
pub const MAX_DEPTH: usize = 64;
/// Longest label or value, in bytes.
pub const MAX_STRING_BYTES: usize = 4096;
/// Most children of one node: every node but the root.
pub const MAX_CHILDREN: usize = MAX_NODES - 1;
/// The label [`sanitize`] gives a private node it empties.
pub const PRIVATE_LABEL: &str = "Private";

const HEADER_BYTES: usize = 20;
const NODE_FIXED_BYTES: usize = 44;
const FLAG_TRUNCATED: u16 = 1;
const MARK_VALUE: u8 = 1;
const MARK_SELECTION: u8 = 2;
const SELECTION_BYTES: usize = 8;

/// What a node is. Discriminants are the wire values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Role {
    Window = 0,
    Group = 1,
    Button = 2,
    Toggle = 3,
    Label = 4,
    Heading = 5,
    Image = 6,
    TextField = 7,
    TextArea = 8,
    Slider = 9,
    List = 10,
    ListItem = 11,
    Grid = 12,
    Cell = 13,
    Tab = 14,
    TabList = 15,
    Menu = 16,
    MenuItem = 17,
    Dialog = 18,
    Alert = 19,
    ProgressBar = 20,
    Link = 21,
    Custom = 22,
}

impl Role {
    pub const ALL: [Self; 23] = [
        Self::Window,
        Self::Group,
        Self::Button,
        Self::Toggle,
        Self::Label,
        Self::Heading,
        Self::Image,
        Self::TextField,
        Self::TextArea,
        Self::Slider,
        Self::List,
        Self::ListItem,
        Self::Grid,
        Self::Cell,
        Self::Tab,
        Self::TabList,
        Self::Menu,
        Self::MenuItem,
        Self::Dialog,
        Self::Alert,
        Self::ProgressBar,
        Self::Link,
        Self::Custom,
    ];

    pub fn from_wire(value: u8) -> Option<Self> {
        Self::ALL.get(usize::from(value)).copied()
    }

    pub const fn to_wire(self) -> u8 {
        self as u8
    }
}

/// A node's state bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StateFlags(u32);

impl StateFlags {
    pub const NONE: Self = Self(0);
    pub const DISABLED: Self = Self(1 << 0);
    pub const FOCUSED: Self = Self(1 << 1);
    pub const SELECTED: Self = Self(1 << 2);
    pub const CHECKED: Self = Self(1 << 3);
    pub const EXPANDED: Self = Self(1 << 4);
    /// The node and its subtree hold a secret: no value ever leaves the app.
    pub const SECRET: Self = Self(1 << 5);
    /// The node and its subtree are never served to the agent.
    pub const PRIVATE: Self = Self(1 << 6);
    /// Changes are announced (alerts, progress, status lines).
    pub const LIVE: Self = Self(1 << 7);
    pub const ALL: Self = Self((1 << 8) - 1);

    /// `None` when `bits` holds an unknown flag.
    pub const fn from_bits(bits: u32) -> Option<Self> {
        if bits & !Self::ALL.0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }
    pub const fn bits(self) -> u32 {
        self.0
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

/// The actions a node accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ActionFlags(u16);

impl ActionFlags {
    pub const NONE: Self = Self(0);
    pub const ACTIVATE: Self = Self(1 << 0);
    pub const LONG_PRESS: Self = Self(1 << 1);
    pub const SET_VALUE: Self = Self(1 << 2);
    pub const FOCUS: Self = Self(1 << 3);
    pub const SCROLL_INTO_VIEW: Self = Self(1 << 4);
    pub const ALL: Self = Self((1 << 5) - 1);

    /// `None` when `bits` holds an unknown flag.
    pub const fn from_bits(bits: u16) -> Option<Self> {
        if bits & !Self::ALL.0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }
    pub const fn bits(self) -> u16 {
        self.0
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

/// One action on one node. The wire codes match `crystal_a11y_v1.xml`'s
/// `action` enums; 0 is never an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Activate,
    LongPress,
    SetValue,
    Focus,
    ScrollIntoView,
}

impl Action {
    pub fn from_wire(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::Activate,
            2 => Self::LongPress,
            3 => Self::SetValue,
            4 => Self::Focus,
            5 => Self::ScrollIntoView,
            _ => return None,
        })
    }

    pub const fn to_wire(self) -> u32 {
        match self {
            Self::Activate => 1,
            Self::LongPress => 2,
            Self::SetValue => 3,
            Self::Focus => 4,
            Self::ScrollIntoView => 5,
        }
    }

    /// The flag a node sets when it accepts this action.
    pub const fn flag(self) -> ActionFlags {
        match self {
            Self::Activate => ActionFlags::ACTIVATE,
            Self::LongPress => ActionFlags::LONG_PRESS,
            Self::SetValue => ActionFlags::SET_VALUE,
            Self::Focus => ActionFlags::FOCUS,
            Self::ScrollIntoView => ActionFlags::SCROLL_INTO_VIEW,
        }
    }
}

/// An editor's selection: byte offsets into the node's value, on character
/// boundaries. `anchor == caret` is a plain caret. Never on secret nodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextSelection {
    pub anchor: u32,
    pub caret: u32,
}

impl TextSelection {
    pub const fn caret(at: u32) -> Self {
        Self {
            anchor: at,
            caret: at,
        }
    }

    pub const fn is_empty(self) -> bool {
        self.anchor == self.caret
    }

    /// The selected byte range, start first.
    pub fn range(self) -> std::ops::Range<usize> {
        let (a, b) = (self.anchor as usize, self.caret as usize);
        a.min(b)..a.max(b)
    }
}

/// Surface-local logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A11yNode {
    /// The app's `WidgetId`, or a stable hash of the node's tree position.
    pub id: u64,
    pub role: Role,
    pub label: String,
    /// `None` for secret nodes and nodes without a value.
    pub value: Option<String>,
    /// The caret and selection in `value`, for editors. `None` without a
    /// value and on secret nodes.
    pub selection: Option<TextSelection>,
    pub rect: Rect,
    pub states: StateFlags,
    pub actions: ActionFlags,
    /// Indices into [`A11ySnapshot::nodes`].
    pub children: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct A11ySnapshot {
    pub generation: u64,
    /// The exporter hit a limit and left nodes out.
    pub truncated: bool,
    /// Node 0 is the root.
    pub nodes: Vec<A11yNode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum A11yError {
    /// Input or output over [`MAX_SNAPSHOT_BYTES`].
    TooLarge,
    /// Input ends before a field it announces.
    UnexpectedEnd,
    BadMagic,
    UnsupportedVersion(u16),
    UnknownHeaderFlags(u16),
    /// No root node.
    Empty,
    TooManyNodes,
    UnknownRole(u8),
    BadValueMarker(u8),
    /// A selection without a value, past its end, or inside a character.
    BadSelection,
    /// A value length without a value.
    StrayValue,
    UnknownStates(u32),
    UnknownActions(u16),
    TooManyChildren,
    StringTooLong,
    InvalidUtf8,
    ChildOutOfRange,
    /// A node lists the root as a child.
    ChildIsRoot,
    /// A node is listed as a child more than once.
    DuplicateChild,
    /// A node is not reachable from the root (it sits on a cycle).
    Unreachable,
    TooDeep,
    TrailingBytes,
}

impl fmt::Display for A11yError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid accessibility snapshot: ")?;
        match self {
            Self::TooLarge => write!(f, "larger than {MAX_SNAPSHOT_BYTES} bytes"),
            Self::UnexpectedEnd => f.write_str("ends early"),
            Self::BadMagic => f.write_str("bad magic"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported version {version}"),
            Self::UnknownHeaderFlags(flags) => write!(f, "unknown header flags {flags:#x}"),
            Self::Empty => f.write_str("no root node"),
            Self::TooManyNodes => write!(f, "more than {MAX_NODES} nodes"),
            Self::UnknownRole(role) => write!(f, "unknown role {role}"),
            Self::BadValueMarker(marker) => write!(f, "bad value marker {marker:#x}"),
            Self::BadSelection => f.write_str("bad text selection"),
            Self::StrayValue => f.write_str("value length without a value"),
            Self::UnknownStates(states) => write!(f, "unknown state flags {states:#x}"),
            Self::UnknownActions(actions) => write!(f, "unknown action flags {actions:#x}"),
            Self::TooManyChildren => write!(f, "a node has more than {MAX_CHILDREN} children"),
            Self::StringTooLong => write!(f, "a string is longer than {MAX_STRING_BYTES} bytes"),
            Self::InvalidUtf8 => f.write_str("a string is not UTF-8"),
            Self::ChildOutOfRange => f.write_str("a child index is out of range"),
            Self::ChildIsRoot => f.write_str("a node lists the root as a child"),
            Self::DuplicateChild => f.write_str("a node is listed as a child more than once"),
            Self::Unreachable => f.write_str("a node is not reachable from the root"),
            Self::TooDeep => write!(f, "deeper than {MAX_DEPTH} levels"),
            Self::TrailingBytes => f.write_str("trailing bytes"),
        }
    }
}
impl std::error::Error for A11yError {}

/// Checks the tree shape and limits without the byte-size limit.
///
/// # Errors
///
/// The first [`A11yError`] the snapshot breaks.
pub fn validate(snapshot: &A11ySnapshot) -> Result<(), A11yError> {
    let count = snapshot.nodes.len();
    if count == 0 {
        return Err(A11yError::Empty);
    }
    if count > MAX_NODES {
        return Err(A11yError::TooManyNodes);
    }
    let mut has_parent = vec![false; count];
    for node in &snapshot.nodes {
        if node.label.len() > MAX_STRING_BYTES
            || node
                .value
                .as_ref()
                .is_some_and(|v| v.len() > MAX_STRING_BYTES)
        {
            return Err(A11yError::StringTooLong);
        }
        if node.children.len() > MAX_CHILDREN {
            return Err(A11yError::TooManyChildren);
        }
        if let Some(selection) = node.selection {
            let value = node.value.as_deref().ok_or(A11yError::BadSelection)?;
            for at in [selection.anchor, selection.caret] {
                if !value.is_char_boundary(at as usize) {
                    return Err(A11yError::BadSelection);
                }
            }
        }
        if StateFlags::from_bits(node.states.bits()).is_none() {
            return Err(A11yError::UnknownStates(node.states.bits()));
        }
        if ActionFlags::from_bits(node.actions.bits()).is_none() {
            return Err(A11yError::UnknownActions(node.actions.bits()));
        }
        for &child in &node.children {
            let child = child as usize;
            if child == 0 {
                return Err(A11yError::ChildIsRoot);
            }
            let slot = has_parent
                .get_mut(child)
                .ok_or(A11yError::ChildOutOfRange)?;
            if *slot {
                return Err(A11yError::DuplicateChild);
            }
            *slot = true;
        }
    }
    // One parent each and none for the root: the graph is a forest whose
    // only tree containing node 0 is checked here; anything else is a cycle.
    let mut depth = vec![0usize; count];
    let mut reached = 1usize;
    let mut stack = vec![0usize];
    depth[0] = 1;
    while let Some(index) = stack.pop() {
        let level = depth.get(index).copied().unwrap_or(0);
        if level > MAX_DEPTH {
            return Err(A11yError::TooDeep);
        }
        if let Some(node) = snapshot.nodes.get(index) {
            for &child in &node.children {
                if let Some(slot) = depth.get_mut(child as usize) {
                    *slot = level + 1;
                    reached += 1;
                    stack.push(child as usize);
                }
            }
        }
    }
    if reached != count {
        return Err(A11yError::Unreachable);
    }
    Ok(())
}

/// Encodes a valid snapshot; refuses anything [`decode`] would reject.
///
/// # Errors
///
/// [`A11yError::TooLarge`] past [`MAX_SNAPSHOT_BYTES`], or the error
/// [`validate`] reports.
pub fn encode(snapshot: &A11ySnapshot) -> Result<Vec<u8>, A11yError> {
    validate(snapshot)?;
    let mut size = HEADER_BYTES;
    for node in &snapshot.nodes {
        size += NODE_FIXED_BYTES
            + node.children.len() * 4
            + node.label.len()
            + node.value.as_ref().map_or(0, String::len)
            + if node.selection.is_some() {
                SELECTION_BYTES
            } else {
                0
            };
        if size > MAX_SNAPSHOT_BYTES {
            return Err(A11yError::TooLarge);
        }
    }
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    let flags = if snapshot.truncated {
        FLAG_TRUNCATED
    } else {
        0
    };
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&snapshot.generation.to_le_bytes());
    out.extend_from_slice(&(snapshot.nodes.len() as u32).to_le_bytes());
    for node in &snapshot.nodes {
        out.extend_from_slice(&node.id.to_le_bytes());
        out.push(node.role.to_wire());
        let mut marker = 0;
        if node.value.is_some() {
            marker |= MARK_VALUE;
        }
        if node.selection.is_some() {
            marker |= MARK_SELECTION;
        }
        out.push(marker);
        out.extend_from_slice(&node.actions.bits().to_le_bytes());
        out.extend_from_slice(&node.states.bits().to_le_bytes());
        out.extend_from_slice(&node.rect.x.to_le_bytes());
        out.extend_from_slice(&node.rect.y.to_le_bytes());
        out.extend_from_slice(&node.rect.width.to_le_bytes());
        out.extend_from_slice(&node.rect.height.to_le_bytes());
        out.extend_from_slice(&(node.children.len() as u32).to_le_bytes());
        out.extend_from_slice(&(node.label.len() as u32).to_le_bytes());
        let value = node.value.as_deref().unwrap_or("");
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        for child in &node.children {
            out.extend_from_slice(&child.to_le_bytes());
        }
        out.extend_from_slice(node.label.as_bytes());
        out.extend_from_slice(value.as_bytes());
        if let Some(selection) = node.selection {
            out.extend_from_slice(&selection.anchor.to_le_bytes());
            out.extend_from_slice(&selection.caret.to_le_bytes());
        }
    }
    debug_assert_eq!(out.len(), size);
    Ok(out)
}

/// A cursor that never reads past its input.
struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], A11yError> {
        if count > self.rest.len() {
            return Err(A11yError::UnexpectedEnd);
        }
        let (head, tail) = self.rest.split_at(count);
        self.rest = tail;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], A11yError> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, A11yError> {
        Ok(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, A11yError> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, A11yError> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn i32(&mut self) -> Result<i32, A11yError> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, A11yError> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn string(&mut self, length: usize) -> Result<String, A11yError> {
        if length > MAX_STRING_BYTES {
            return Err(A11yError::StringTooLong);
        }
        let bytes = self.take(length)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| A11yError::InvalidUtf8)
    }
}

/// Decodes and fully validates untrusted bytes.
///
/// # Errors
///
/// The first [`A11yError`] the bytes break: the size limit, the format, or
/// the tree rules [`validate`] checks.
pub fn decode(bytes: &[u8]) -> Result<A11ySnapshot, A11yError> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(A11yError::TooLarge);
    }
    let mut reader = Reader { rest: bytes };
    if reader.array::<4>()? != MAGIC {
        return Err(A11yError::BadMagic);
    }
    let version = reader.u16()?;
    if version != FORMAT_VERSION {
        return Err(A11yError::UnsupportedVersion(version));
    }
    let flags = reader.u16()?;
    if flags & !FLAG_TRUNCATED != 0 {
        return Err(A11yError::UnknownHeaderFlags(flags));
    }
    let generation = reader.u64()?;
    let count = reader.u32()? as usize;
    if count == 0 {
        return Err(A11yError::Empty);
    }
    if count > MAX_NODES {
        return Err(A11yError::TooManyNodes);
    }
    // Capacity only for nodes whose fixed fields are actually present.
    if count.saturating_mul(NODE_FIXED_BYTES) > reader.rest.len() {
        return Err(A11yError::UnexpectedEnd);
    }
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        let id = reader.u64()?;
        let role = reader.u8()?;
        let role = Role::from_wire(role).ok_or(A11yError::UnknownRole(role))?;
        let marker = reader.u8()?;
        if marker & !(MARK_VALUE | MARK_SELECTION) != 0 {
            return Err(A11yError::BadValueMarker(marker));
        }
        let has_value = marker & MARK_VALUE != 0;
        let has_selection = marker & MARK_SELECTION != 0;
        if has_selection && !has_value {
            return Err(A11yError::BadSelection);
        }
        let actions = reader.u16()?;
        let actions = ActionFlags::from_bits(actions).ok_or(A11yError::UnknownActions(actions))?;
        let states = reader.u32()?;
        let states = StateFlags::from_bits(states).ok_or(A11yError::UnknownStates(states))?;
        let rect = Rect {
            x: reader.i32()?,
            y: reader.i32()?,
            width: reader.u32()?,
            height: reader.u32()?,
        };
        let child_count = reader.u32()? as usize;
        let label_length = reader.u32()? as usize;
        let value_length = reader.u32()? as usize;
        if child_count > MAX_CHILDREN {
            return Err(A11yError::TooManyChildren);
        }
        if label_length > MAX_STRING_BYTES || value_length > MAX_STRING_BYTES {
            return Err(A11yError::StringTooLong);
        }
        if !has_value && value_length != 0 {
            return Err(A11yError::StrayValue);
        }
        let child_bytes = reader.take(child_count * 4)?;
        let children = child_bytes
            .chunks_exact(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word.copy_from_slice(chunk);
                u32::from_le_bytes(word)
            })
            .collect();
        let label = reader.string(label_length)?;
        let value = if has_value {
            Some(reader.string(value_length)?)
        } else {
            None
        };
        let selection = if has_selection {
            Some(TextSelection {
                anchor: reader.u32()?,
                caret: reader.u32()?,
            })
        } else {
            None
        };
        nodes.push(A11yNode {
            id,
            role,
            label,
            value,
            selection,
            rect,
            states,
            actions,
            children,
        });
    }
    if !reader.rest.is_empty() {
        return Err(A11yError::TrailingBytes);
    }
    let snapshot = A11ySnapshot {
        generation,
        truncated: flags & FLAG_TRUNCATED != 0,
        nodes,
    };
    validate(&snapshot)?;
    Ok(snapshot)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SanitizePolicy {
    /// Empty `PRIVATE` nodes and drop their subtrees (the agent's view).
    pub drop_private: bool,
}

/// Whether `c` is stripped from untrusted text (tree labels and values,
/// window titles and app ids): controls (`Cc`), every format character
/// (`Cf`: bidirectional marks, embeddings, overrides, and isolates,
/// zero-width spaces and joiners, invisible operators, the byte order mark,
/// the soft hyphen, and the other invisible format characters), Unicode tag
/// characters, and variation selectors. Each could make text read, sort, or
/// compare differently from what it shows, or smuggle hidden text to the
/// agent. The ranges are written out by hand (Unicode 15.1 `Cf`) so no
/// Unicode tables are needed.
pub fn is_spoofing_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
                | '\u{E0100}'..='\u{E01EF}'
        )
}

/// Whether `c` breaks a line: turned into a space so untrusted text stays
/// on one line.
fn is_line_break(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `text` without [`is_spoofing_char`] characters, with tabs and line and
/// paragraph separators turned into spaces, cut to at most `max` bytes on a
/// character boundary. The one cleaner for every untrusted string the
/// compositor forwards (snapshot text in [`sanitize`], window titles and app
/// ids in the broker).
#[must_use]
pub fn clean_line(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max));
    for c in text.chars() {
        let c = if is_line_break(c) {
            ' '
        } else if is_spoofing_char(c) {
            continue;
        } else {
            c
        };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

fn truncate_text(text: &mut String) {
    if text.len() > MAX_STRING_BYTES {
        let mut end = MAX_STRING_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// Cleans `text` like [`clean_line`] and moves each byte offset in
/// `offsets` to the same place in the cleaned text. An offset past the end
/// moves to the end; one inside a character stays inside (the caller
/// rejects it). With `lines` (a text area's value), line breaks become
/// `\n` instead of spaces, so a reader can find lines; tabs still become
/// spaces.
fn clean_text(text: &mut String, offsets: &mut [usize], lines: bool) {
    for offset in offsets.iter_mut() {
        if *offset > text.len() {
            *offset = text.len();
        } else if !text.is_char_boundary(*offset) {
            *offset = usize::MAX;
        }
    }
    let kept = |c: char| lines && c == '\n';
    if !text
        .chars()
        .any(|c| (is_line_break(c) && !kept(c)) || is_spoofing_char(c))
    {
        return;
    }
    let mut out = String::with_capacity(text.len());
    let mut mapped = vec![None; offsets.len()];
    for (at, c) in text.char_indices() {
        for (slot, &offset) in mapped.iter_mut().zip(offsets.iter()) {
            if offset == at {
                *slot = Some(out.len());
            }
        }
        let c = if lines && c == '\r' && text[at + 1..].starts_with('\n') {
            // CRLF is one line break.
            continue;
        } else if lines && matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            '\n'
        } else if is_line_break(c) {
            ' '
        } else if is_spoofing_char(c) {
            continue;
        } else {
            c
        };
        out.push(c);
    }
    for (offset, slot) in offsets.iter_mut().zip(mapped) {
        *offset = match slot {
            Some(at) => at,
            None if *offset == text.len() => out.len(),
            None => usize::MAX,
        };
    }
    *text = out;
}

/// Redacts a snapshot in place. `SECRET` and `PRIVATE` spread to every
/// descendant; secret nodes lose their value; with `drop_private`, private
/// nodes keep only their role, id, rect, the `PRIVATE` (and `SECRET`) flag,
/// and [`PRIVATE_LABEL`]. Secret nodes also lose `SET_VALUE`, except text
/// fields, which stay writable but never readable. Text loses
/// [`is_spoofing_char`] characters. Nodes not reachable
/// from the root are dropped and the rest re-indexed in their original
/// order, so the result is valid even when the input was not.
pub fn sanitize(snapshot: &mut A11ySnapshot, policy: SanitizePolicy) {
    let count = snapshot.nodes.len().min(MAX_NODES);
    snapshot.nodes.truncate(count);
    if count == 0 {
        return;
    }
    // Walk from the root, visiting each node once and inheriting flags.
    let mut keep = vec![false; count];
    let mut inherited = vec![StateFlags::NONE; count];
    let mut depth = vec![0usize; count];
    let mut stack = vec![0usize];
    keep[0] = true;
    depth[0] = 1;
    while let Some(index) = stack.pop() {
        let (from_parent, level) = (inherited[index], depth[index]);
        let Some(node) = snapshot.nodes.get_mut(index) else {
            continue;
        };
        node.states = StateFlags::from_bits(node.states.bits() & StateFlags::ALL.bits())
            .unwrap_or_default()
            .union(from_parent);
        node.actions = ActionFlags::from_bits(node.actions.bits() & ActionFlags::ALL.bits())
            .unwrap_or_default();
        if node.states.contains(StateFlags::SECRET) {
            node.value = None;
            node.selection = None;
            // A password field takes typed text, write-only; nothing else
            // secret changes value.
            if !matches!(node.role, Role::TextField | Role::TextArea) {
                node.actions.remove(ActionFlags::SET_VALUE);
            }
        }
        let private = node.states.contains(StateFlags::PRIVATE);
        if policy.drop_private && private {
            PRIVATE_LABEL.clone_into(&mut node.label);
            node.value = None;
            node.selection = None;
            let secret = node.states.contains(StateFlags::SECRET);
            node.states = StateFlags::PRIVATE;
            if secret {
                node.states.insert(StateFlags::SECRET);
            }
            node.actions = ActionFlags::NONE;
            node.children.clear();
        }
        let pass_down = StateFlags::from_bits(
            node.states.bits() & (StateFlags::SECRET.bits() | StateFlags::PRIVATE.bits()),
        )
        .unwrap_or_default();
        // A child already reached, out of range, or past the depth limit is
        // cut from this node.
        node.children.retain(|&child| {
            let child = child as usize;
            if level >= MAX_DEPTH || child >= count || keep[child] {
                return false;
            }
            keep[child] = true;
            inherited[child] = pass_down;
            depth[child] = level + 1;
            stack.push(child);
            true
        });
        truncate_text(&mut node.label);
        clean_text(&mut node.label, &mut [], false);
        let lines = node.role == Role::TextArea;
        match node.value.as_mut() {
            Some(value) => {
                let mut offsets = node
                    .selection
                    .map(|selection| [selection.anchor as usize, selection.caret as usize]);
                truncate_text(value);
                clean_text(
                    value,
                    offsets.as_mut().map_or(&mut [], |o| &mut o[..]),
                    lines,
                );
                // An offset that was never on a character boundary of the
                // original value cannot be trusted: drop the selection.
                node.selection = offsets.and_then(|[anchor, caret]| {
                    (value.is_char_boundary(anchor) && value.is_char_boundary(caret)).then_some(
                        TextSelection {
                            anchor: anchor as u32,
                            caret: caret as u32,
                        },
                    )
                });
            }
            None => node.selection = None,
        }
    }
    // Compact: kept nodes in original order, root first.
    let mut new_index = vec![u32::MAX; count];
    let mut next = 0u32;
    for (index, kept) in keep.iter().enumerate() {
        if *kept {
            new_index[index] = next;
            next += 1;
        }
    }
    let nodes = std::mem::take(&mut snapshot.nodes);
    snapshot.nodes = nodes
        .into_iter()
        .zip(keep)
        .filter_map(|(node, kept)| kept.then_some(node))
        .map(|mut node| {
            for child in &mut node.children {
                *child = new_index.get(*child as usize).copied().unwrap_or(u32::MAX);
            }
            node
        })
        .collect();
}

/// Opcodes and enum values of `crystal_a11y_v1` (`protocols/crystal_a11y_v1.xml`),
/// shared by the compositor and the consumers.
pub mod wire {
    pub const PROVIDER_VERSION: u32 = 1;
    pub const CONSUMER_VERSION: u32 = 1;

    pub const PROVIDER_REQ_DESTROY: u16 = 0;
    pub const PROVIDER_REQ_SNAPSHOT: u16 = 1;
    pub const PROVIDER_REQ_CHANGED: u16 = 2;
    pub const PROVIDER_REQ_PERFORMED: u16 = 3;
    pub const PROVIDER_REQ_SET_PRIVATE: u16 = 4;
    pub const PROVIDER_EVT_SUBSCRIBE: u16 = 0;
    pub const PROVIDER_EVT_SNAPSHOT_REQUEST: u16 = 1;
    pub const PROVIDER_EVT_PERFORM: u16 = 2;
    pub const PROVIDER_REQUESTS: &[(u16, &str)] = &[
        (PROVIDER_REQ_DESTROY, "destroy"),
        (PROVIDER_REQ_SNAPSHOT, "snapshot"),
        (PROVIDER_REQ_CHANGED, "changed"),
        (PROVIDER_REQ_PERFORMED, "performed"),
        (PROVIDER_REQ_SET_PRIVATE, "set_private"),
    ];
    pub const PROVIDER_EVENTS: &[(u16, &str)] = &[
        (PROVIDER_EVT_SUBSCRIBE, "subscribe"),
        (PROVIDER_EVT_SNAPSHOT_REQUEST, "snapshot_request"),
        (PROVIDER_EVT_PERFORM, "perform"),
    ];

    pub const CONSUMER_REQ_HELLO: u16 = 0;
    pub const CONSUMER_REQ_SUBSCRIBE: u16 = 1;
    pub const CONSUMER_REQ_SNAPSHOT: u16 = 2;
    pub const CONSUMER_REQ_PERFORM: u16 = 3;
    pub const CONSUMER_REQ_REQUEST_ACCESS: u16 = 4;
    pub const CONSUMER_REQ_ACTIVATE_WINDOW: u16 = 5;
    pub const CONSUMER_REQ_LAUNCH: u16 = 6;
    pub const CONSUMER_REQ_HIGHLIGHT: u16 = 7;
    pub const CONSUMER_REQ_CURTAIN: u16 = 8;
    pub const CONSUMER_REQ_CAPTURE_KEYS: u16 = 9;
    pub const CONSUMER_REQ_PRESS_KEY: u16 = 10;
    pub const CONSUMER_REQ_TYPE_TEXT: u16 = 11;
    pub const CONSUMER_REQ_POINTER: u16 = 12;
    pub const CONSUMER_REQ_SCROLL: u16 = 13;
    pub const CONSUMER_REQ_DRAG: u16 = 14;
    pub const CONSUMER_REQ_MANAGE_WINDOW: u16 = 15;
    pub const CONSUMER_REQ_SWITCH_WORKSPACE: u16 = 16;
    pub const WINDOW_OP_CLOSE: u32 = 0;
    pub const WINDOW_OP_MINIMIZE: u32 = 1;
    pub const WINDOW_OP_MAXIMIZE: u32 = 2;
    pub const WINDOW_OP_RESTORE: u32 = 3;
    pub const WINDOW_OP_FULLSCREEN: u32 = 4;
    pub const WINDOW_OP_MOVE_TO_WORKSPACE: u32 = 5;
    pub const MAX_WORKSPACES: u32 = 9;
    pub const CONSUMER_EVT_WINDOW: u16 = 0;
    pub const CONSUMER_EVT_WINDOW_REMOVED: u16 = 1;
    pub const CONSUMER_EVT_FOCUS: u16 = 2;
    pub const CONSUMER_EVT_SNAPSHOT: u16 = 3;
    pub const CONSUMER_EVT_CHANGED: u16 = 4;
    pub const CONSUMER_EVT_RESULT: u16 = 5;
    pub const CONSUMER_EVT_DENIED: u16 = 6;
    pub const CONSUMER_EVT_COMMAND: u16 = 7;
    pub const CONSUMER_EVT_TRANSPORT: u16 = 8;
    pub const CONSUMER_EVT_ACCESS: u16 = 9;
    pub const CONSUMER_EVT_EXPLORE: u16 = 10;
    pub const CONSUMER_EVT_KEY: u16 = 11;
    pub const CONSUMER_EVT_KEYS_ENDED: u16 = 12;
    pub const CONSUMER_REQUESTS: &[(u16, &str)] = &[
        (CONSUMER_REQ_HELLO, "hello"),
        (CONSUMER_REQ_SUBSCRIBE, "subscribe"),
        (CONSUMER_REQ_SNAPSHOT, "snapshot"),
        (CONSUMER_REQ_PERFORM, "perform"),
        (CONSUMER_REQ_REQUEST_ACCESS, "request_access"),
        (CONSUMER_REQ_ACTIVATE_WINDOW, "activate_window"),
        (CONSUMER_REQ_LAUNCH, "launch"),
        (CONSUMER_REQ_HIGHLIGHT, "highlight"),
        (CONSUMER_REQ_CURTAIN, "curtain"),
        (CONSUMER_REQ_CAPTURE_KEYS, "capture_keys"),
        (CONSUMER_REQ_PRESS_KEY, "press_key"),
        (CONSUMER_REQ_TYPE_TEXT, "type_text"),
        (CONSUMER_REQ_POINTER, "pointer"),
        (CONSUMER_REQ_SCROLL, "scroll"),
        (CONSUMER_REQ_DRAG, "drag"),
        (CONSUMER_REQ_MANAGE_WINDOW, "manage_window"),
        (CONSUMER_REQ_SWITCH_WORKSPACE, "switch_workspace"),
    ];
    pub const CONSUMER_EVENTS: &[(u16, &str)] = &[
        (CONSUMER_EVT_WINDOW, "window"),
        (CONSUMER_EVT_WINDOW_REMOVED, "window_removed"),
        (CONSUMER_EVT_FOCUS, "focus"),
        (CONSUMER_EVT_SNAPSHOT, "snapshot"),
        (CONSUMER_EVT_CHANGED, "changed"),
        (CONSUMER_EVT_RESULT, "result"),
        (CONSUMER_EVT_DENIED, "denied"),
        (CONSUMER_EVT_COMMAND, "command"),
        (CONSUMER_EVT_TRANSPORT, "transport"),
        (CONSUMER_EVT_ACCESS, "access"),
        (CONSUMER_EVT_EXPLORE, "explore"),
        (CONSUMER_EVT_KEY, "key"),
        (CONSUMER_EVT_KEYS_ENDED, "keys_ended"),
    ];

    /// `crystal_a11y_bridge_v1`, offered only to `crystal-atspi`.
    pub const BRIDGE_VERSION: u32 = 1;
    pub const BRIDGE_REQ_DESTROY: u16 = 0;
    pub const BRIDGE_REQ_SNAPSHOT: u16 = 1;
    pub const BRIDGE_REQ_CHANGED: u16 = 2;
    pub const BRIDGE_REQ_PERFORMED: u16 = 3;
    pub const BRIDGE_REQ_NO_TREE: u16 = 4;
    pub const BRIDGE_EVT_BUS_SOCKET: u16 = 0;
    pub const BRIDGE_EVT_ENABLED: u16 = 1;
    pub const BRIDGE_EVT_WINDOW: u16 = 2;
    pub const BRIDGE_EVT_WINDOW_REMOVED: u16 = 3;
    pub const BRIDGE_EVT_SUBSCRIBE: u16 = 4;
    pub const BRIDGE_EVT_SNAPSHOT_REQUEST: u16 = 5;
    pub const BRIDGE_EVT_PERFORM: u16 = 6;
    pub const BRIDGE_REQUESTS: &[(u16, &str)] = &[
        (BRIDGE_REQ_DESTROY, "destroy"),
        (BRIDGE_REQ_SNAPSHOT, "snapshot"),
        (BRIDGE_REQ_CHANGED, "changed"),
        (BRIDGE_REQ_PERFORMED, "performed"),
        (BRIDGE_REQ_NO_TREE, "no_tree"),
    ];
    pub const BRIDGE_EVENTS: &[(u16, &str)] = &[
        (BRIDGE_EVT_BUS_SOCKET, "bus_socket"),
        (BRIDGE_EVT_ENABLED, "enabled"),
        (BRIDGE_EVT_WINDOW, "window"),
        (BRIDGE_EVT_WINDOW_REMOVED, "window_removed"),
        (BRIDGE_EVT_SUBSCRIBE, "subscribe"),
        (BRIDGE_EVT_SNAPSHOT_REQUEST, "snapshot_request"),
        (BRIDGE_EVT_PERFORM, "perform"),
    ];
    /// `crystal_a11y_bridge_v1.error`.
    pub const BRIDGE_ERROR_UNSEALED: u32 = 0;
    pub const BRIDGE_ERROR_TOO_LARGE: u32 = 1;
    pub const BRIDGE_ERROR_BAD_SERIAL: u32 = 2;

    pub const LAUNCHER_VERSION: u32 = 1;
    pub const LAUNCHER_REQ_DESTROY: u16 = 0;
    pub const LAUNCHER_REQ_START: u16 = 1;
    pub const LAUNCHER_EVT_ENDED: u16 = 0;
    pub const LAUNCHER_REQUESTS: &[(u16, &str)] = &[
        (LAUNCHER_REQ_DESTROY, "destroy"),
        (LAUNCHER_REQ_START, "start"),
    ];
    pub const LAUNCHER_EVENTS: &[(u16, &str)] = &[(LAUNCHER_EVT_ENDED, "ended")];
    /// `crystal_agent_launcher_v1.error`.
    pub const LAUNCHER_ERROR_ALREADY_STARTED: u32 = 0;
    /// `crystal_agent_launcher_v1.reason`.
    pub const ENDED_FINISHED: u32 = 0;
    pub const ENDED_DISABLED: u32 = 1;
    pub const ENDED_BUSY: u32 = 2;
    pub const ENDED_UNAVAILABLE: u32 = 3;
    pub const ENDED_REVOKED: u32 = 4;

    /// `crystal_a11y_provider_v1.error`.
    pub const PROVIDER_ERROR_UNSEALED: u32 = 0;
    pub const PROVIDER_ERROR_TOO_LARGE: u32 = 1;
    pub const PROVIDER_ERROR_BAD_SERIAL: u32 = 2;
    pub const PROVIDER_ERROR_FLOOD: u32 = 3;
    /// `crystal_a11y_provider_v1.performed`.
    pub const PERFORMED_OK: u32 = 0;
    pub const PERFORMED_REFUSED: u32 = 1;
    pub const PERFORMED_UNKNOWN: u32 = 2;

    /// `crystal_a11y_consumer_v1.error`.
    pub const CONSUMER_ERROR_NO_HELLO: u32 = 0;
    pub const CONSUMER_ERROR_KIND_MISMATCH: u32 = 1;
    pub const CONSUMER_ERROR_BAD_ACTION: u32 = 2;
    pub const CONSUMER_ERROR_BAD_VALUE: u32 = 3;
    pub const CONSUMER_ERROR_ACCESS_REQUESTED: u32 = 4;
    pub const CONSUMER_ERROR_NOT_AGENT: u32 = 5;
    pub const CONSUMER_ERROR_NOT_READER: u32 = 6;
    /// `crystal_a11y_consumer_v1.outcome`.
    pub const OUTCOME_OK: u32 = 0;
    pub const OUTCOME_REFUSED: u32 = 1;
    pub const OUTCOME_DENIED: u32 = 2;
    pub const OUTCOME_UNKNOWN: u32 = 3;
    pub const OUTCOME_TIMEOUT: u32 = 4;
    pub const OUTCOME_INVALID: u32 = 5;
    pub const OUTCOME_BUSY: u32 = 6;
    pub const OUTCOME_NO_TREE: u32 = 7;
    /// `crystal_a11y_consumer_v1.modifier_mask`.
    pub const MOD_SHIFT: u32 = 1;
    pub const MOD_CTRL: u32 = 2;
    pub const MOD_ALT: u32 = 4;
    pub const MOD_SUPER: u32 = 8;
    pub const MOD_ALTGR: u32 = 16;
    /// The highest evdev key `press_key` takes (`KEY_MAX`).
    pub const MAX_INPUT_KEY: u32 = 767;
    /// The longest `type_text`, in bytes.
    pub const MAX_TYPED_TEXT: usize = 4096;
    /// The most wheel clicks one `scroll` turns on each axis.
    pub const MAX_SCROLL_CLICKS: i32 = 50;
    /// `crystal_a11y_consumer_v1.reason`.
    pub const REASON_LOCKED: u32 = 0;
    pub const REASON_DISABLED: u32 = 1;
    pub const REASON_POLICY: u32 = 2;
    pub const REASON_PRIVATE: u32 = 3;
    pub const REASON_CONSENT: u32 = 4;
    /// `crystal_a11y_consumer_v1.grant`.
    pub const GRANT_NONE: u32 = 0;
    pub const GRANT_READ: u32 = 1;
    pub const GRANT_CONTROL: u32 = 2;
    /// `crystal_a11y_consumer_v1.kind`.
    pub const KIND_SCREEN_READER: u32 = 0;
    pub const KIND_AGENT: u32 = 1;
    /// `crystal_a11y_consumer_v1.command`.
    pub const COMMAND_STOP: u32 = 0;
    pub const COMMAND_NEXT: u32 = 1;
    pub const COMMAND_PREVIOUS: u32 = 2;
    pub const COMMAND_FIRST: u32 = 3;
    pub const COMMAND_LAST: u32 = 4;
    pub const COMMAND_ACTIVATE: u32 = 5;
    pub const COMMAND_FOCUS: u32 = 6;
    pub const COMMAND_REPEAT: u32 = 7;
    pub const COMMAND_SAY_ALL: u32 = 8;
    pub const COMMAND_WHERE_AM_I: u32 = 9;
    pub const COMMAND_NEXT_HEADING: u32 = 10;
    pub const COMMAND_PREVIOUS_HEADING: u32 = 11;
    pub const COMMAND_NEXT_WINDOW: u32 = 12;
    pub const COMMAND_PREVIOUS_WINDOW: u32 = 13;
    pub const COMMAND_ROTOR_NEXT: u32 = 14;
    pub const COMMAND_ROTOR_PREVIOUS: u32 = 15;
    pub const COMMAND_ROTOR_DOWN: u32 = 16;
    pub const COMMAND_ROTOR_UP: u32 = 17;
    pub const COMMAND_CURTAIN: u32 = 18;
    pub const COMMAND_CHOOSER: u32 = 19;

    /// The screen reader command for a key pressed with Super+Alt held
    /// (`shift` also held), by evdev key code.
    pub const fn command_for_key(key: u32, shift: bool) -> Option<u32> {
        Some(match (key, shift) {
            (1, false) => COMMAND_STOP,
            (106, false) => COMMAND_NEXT,
            (105, false) => COMMAND_PREVIOUS,
            (102, false) => COMMAND_FIRST,
            (107, false) => COMMAND_LAST,
            (28 | 96, false) => COMMAND_ACTIVATE,
            (57, false) => COMMAND_FOCUS,
            (103, false) => COMMAND_REPEAT,
            (108, false) => COMMAND_SAY_ALL,
            (17, false) => COMMAND_WHERE_AM_I,
            (35, false) => COMMAND_NEXT_HEADING,
            (35, true) => COMMAND_PREVIOUS_HEADING,
            (109, false) => COMMAND_NEXT_WINDOW,
            (104, false) => COMMAND_PREVIOUS_WINDOW,
            (106, true) => COMMAND_ROTOR_NEXT,
            (105, true) => COMMAND_ROTOR_PREVIOUS,
            (108, true) => COMMAND_ROTOR_DOWN,
            (103, true) => COMMAND_ROTOR_UP,
            (46, false) => COMMAND_CURTAIN,
            (23, false) => COMMAND_CHOOSER,
            _ => return None,
        })
    }

    /// Splits a 64-bit id into its `_lo` and `_hi` wire halves.
    pub const fn split(value: u64) -> (u32, u32) {
        (value as u32, (value >> 32) as u32)
    }

    /// Joins `_lo` and `_hi` wire halves.
    pub const fn join(lo: u32, hi: u32) -> u64 {
        lo as u64 | ((hi as u64) << 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: Role, label: &str, children: &[u32]) -> A11yNode {
        A11yNode {
            selection: None,
            id: (u64::from(role.to_wire()) << 32) | children.len() as u64,
            role,
            label: label.into(),
            value: None,
            rect: Rect {
                x: -4,
                y: 7,
                width: 100,
                height: 20,
            },
            states: StateFlags::NONE,
            actions: ActionFlags::NONE,
            children: children.to_vec(),
        }
    }

    fn sample() -> A11ySnapshot {
        let mut field = node(Role::TextField, "Name", &[]);
        field.value = Some("Ada".into());
        field.actions = ActionFlags::SET_VALUE.union(ActionFlags::FOCUS);
        field.states = StateFlags::FOCUSED;
        let mut button = node(Role::Button, "Save", &[]);
        button.actions = ActionFlags::ACTIVATE;
        A11ySnapshot {
            generation: 42,
            truncated: true,
            nodes: vec![
                node(Role::Window, "Notes", &[1]),
                node(Role::Group, "", &[2, 3]),
                field,
                button,
            ],
        }
    }

    fn patch(bytes: &mut [u8], offset: usize, value: &[u8]) {
        bytes[offset..offset + value.len()].copy_from_slice(value);
    }

    /// Offset of node `index`'s fixed fields in `encode(&sample())`.
    fn node_offset(snapshot: &A11ySnapshot, index: usize) -> usize {
        HEADER_BYTES
            + snapshot.nodes[..index]
                .iter()
                .map(|n| {
                    NODE_FIXED_BYTES
                        + n.children.len() * 4
                        + n.label.len()
                        + n.value.as_ref().map_or(0, String::len)
                })
                .sum::<usize>()
    }

    #[test]
    fn round_trips() {
        let snapshot = sample();
        let bytes = encode(&snapshot).unwrap();
        assert_eq!(&bytes[..4], b"CA11");
        assert_eq!(decode(&bytes).unwrap(), snapshot);
        let empty_value = A11ySnapshot {
            nodes: vec![A11yNode {
                selection: None,
                value: Some(String::new()),
                ..node(Role::Slider, "Ünïcødé ✓", &[])
            }],
            ..A11ySnapshot::default()
        };
        assert_eq!(decode(&encode(&empty_value).unwrap()).unwrap(), empty_value);
        for (index, role) in Role::ALL.into_iter().enumerate() {
            assert_eq!(usize::from(role.to_wire()), index, "{role:?}");
            assert_eq!(Role::from_wire(role.to_wire()), Some(role));
        }
        assert_eq!(Role::from_wire(Role::ALL.len() as u8), None);
        for action in [
            Action::Activate,
            Action::LongPress,
            Action::SetValue,
            Action::Focus,
            Action::ScrollIntoView,
        ] {
            assert_eq!(Action::from_wire(action.to_wire()), Some(action));
            assert!(ActionFlags::ALL.contains(action.flag()));
        }
        assert_eq!(Action::from_wire(0), None);
        assert_eq!(Action::from_wire(6), None);
    }

    #[test]
    fn rejects_malformed_headers() {
        let bytes = encode(&sample()).unwrap();
        assert_eq!(decode(&[]), Err(A11yError::UnexpectedEnd));
        assert_eq!(decode(&bytes[..19]), Err(A11yError::UnexpectedEnd));
        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert_eq!(decode(&bad), Err(A11yError::BadMagic));
        let mut bad = bytes.clone();
        patch(&mut bad, 4, &2u16.to_le_bytes());
        assert_eq!(decode(&bad), Err(A11yError::UnsupportedVersion(2)));
        let mut bad = bytes.clone();
        patch(&mut bad, 6, &2u16.to_le_bytes());
        assert_eq!(decode(&bad), Err(A11yError::UnknownHeaderFlags(2)));
        let mut bad = bytes.clone();
        patch(&mut bad, 16, &0u32.to_le_bytes());
        assert_eq!(decode(&bad), Err(A11yError::Empty));
        let mut bad = bytes.clone();
        patch(&mut bad, 16, &(MAX_NODES as u32 + 1).to_le_bytes());
        assert_eq!(decode(&bad), Err(A11yError::TooManyNodes));
        // A large announced count with little data allocates nothing big.
        let mut bad = bytes[..HEADER_BYTES].to_vec();
        patch(&mut bad, 16, &(MAX_NODES as u32).to_le_bytes());
        assert_eq!(decode(&bad), Err(A11yError::UnexpectedEnd));
        let mut bad = bytes.clone();
        bad.push(0);
        assert_eq!(decode(&bad), Err(A11yError::TrailingBytes));
        assert_eq!(
            decode(&vec![0; MAX_SNAPSHOT_BYTES + 1]),
            Err(A11yError::TooLarge)
        );
        for cut in 0..bytes.len() {
            assert!(decode(&bytes[..cut]).is_err(), "{cut}");
        }
    }

    #[test]
    fn rejects_malformed_nodes() {
        let snapshot = sample();
        let bytes = encode(&snapshot).unwrap();
        let root = node_offset(&snapshot, 0);
        let field = node_offset(&snapshot, 2);
        let check = |offset: usize, value: &[u8], error: A11yError| {
            let mut bad = bytes.clone();
            patch(&mut bad, offset, value);
            assert_eq!(decode(&bad), Err(error), "offset {offset}");
        };
        check(root + 8, &[23], A11yError::UnknownRole(23));
        check(root + 9, &[4], A11yError::BadValueMarker(4));
        check(root + 9, &[2], A11yError::BadSelection);
        check(
            root + 10,
            &(1u16 << 5).to_le_bytes(),
            A11yError::UnknownActions(32),
        );
        check(
            root + 12,
            &(1u32 << 8).to_le_bytes(),
            A11yError::UnknownStates(256),
        );
        check(
            root + 32,
            &(MAX_CHILDREN as u32 + 1).to_le_bytes(),
            A11yError::TooManyChildren,
        );
        check(
            root + 36,
            &(MAX_STRING_BYTES as u32 + 1).to_le_bytes(),
            A11yError::StringTooLong,
        );
        check(
            field + 40,
            &(MAX_STRING_BYTES as u32 + 1).to_le_bytes(),
            A11yError::StringTooLong,
        );
        check(root + 40, &1u32.to_le_bytes(), A11yError::StrayValue);
        // Children: root's only child is at root + 44.
        check(root + 44, &9u32.to_le_bytes(), A11yError::ChildOutOfRange);
        check(root + 44, &0u32.to_le_bytes(), A11yError::ChildIsRoot);
        check(root + 44, &2u32.to_le_bytes(), A11yError::DuplicateChild);
        // Label "Notes" follows the single child index.
        check(root + 48, &[0xff], A11yError::InvalidUtf8);
        // Value "Ada" of the text field follows its label "Name".
        check(field + 44 + 4, &[0xc3, 0x28], A11yError::InvalidUtf8);
    }

    #[test]
    fn rejects_cycles_unreachable_nodes_and_depth() {
        // 1 -> 2 -> 1 with nothing pointing from the root.
        let cycle = A11ySnapshot {
            nodes: vec![
                node(Role::Window, "", &[]),
                node(Role::Group, "", &[2]),
                node(Role::Group, "", &[1]),
            ],
            ..A11ySnapshot::default()
        };
        assert_eq!(encode(&cycle), Err(A11yError::Unreachable));
        assert_eq!(validate(&cycle), Err(A11yError::Unreachable));
        let orphan = A11ySnapshot {
            nodes: vec![node(Role::Window, "", &[]), node(Role::Label, "", &[])],
            ..A11ySnapshot::default()
        };
        assert_eq!(validate(&orphan), Err(A11yError::Unreachable));
        let self_loop = A11ySnapshot {
            nodes: vec![node(Role::Window, "", &[1]), node(Role::Label, "", &[1])],
            ..A11ySnapshot::default()
        };
        assert_eq!(validate(&self_loop), Err(A11yError::DuplicateChild));

        let chain = |levels: usize| A11ySnapshot {
            nodes: (0..levels)
                .map(|i| {
                    let children: &[u32] = if i + 1 < levels { &[i as u32 + 1] } else { &[] };
                    node(Role::Group, "", children)
                })
                .collect(),
            ..A11ySnapshot::default()
        };
        let deepest = chain(MAX_DEPTH);
        assert_eq!(decode(&encode(&deepest).unwrap()).unwrap(), deepest);
        assert_eq!(encode(&chain(MAX_DEPTH + 1)), Err(A11yError::TooDeep));
        // Bytes built past the encoder's checks are rejected on decode too.
        let mut bytes = encode(&chain(MAX_DEPTH)).unwrap();
        let last = node_offset(&deepest, MAX_DEPTH - 1);
        let mut extra = encode(&A11ySnapshot {
            nodes: vec![node(Role::Group, "", &[])],
            ..A11ySnapshot::default()
        })
        .unwrap()
        .split_off(HEADER_BYTES);
        patch(&mut bytes, 16, &(MAX_DEPTH as u32 + 1).to_le_bytes());
        patch(&mut bytes, last + 32, &1u32.to_le_bytes());
        let mut rebuilt = bytes[..last + NODE_FIXED_BYTES].to_vec();
        rebuilt.extend_from_slice(&(MAX_DEPTH as u32).to_le_bytes());
        rebuilt.extend_from_slice(&bytes[last + NODE_FIXED_BYTES..]);
        rebuilt.append(&mut extra);
        assert_eq!(decode(&rebuilt), Err(A11yError::TooDeep));
    }

    #[test]
    fn encoder_refuses_limit_violations() {
        let mut long = sample();
        long.nodes[3].label = "x".repeat(MAX_STRING_BYTES + 1);
        assert_eq!(encode(&long), Err(A11yError::StringTooLong));
        let mut flags = sample();
        flags.nodes[0].states = StateFlags(1 << 31);
        assert_eq!(encode(&flags), Err(A11yError::UnknownStates(1 << 31)));
        assert_eq!(encode(&A11ySnapshot::default()), Err(A11yError::Empty));
        // Many maximal labels exceed the byte limit before the node limit.
        let count = MAX_SNAPSHOT_BYTES / MAX_STRING_BYTES + 1;
        let mut nodes = vec![node(Role::List, "", &(1..count as u32).collect::<Vec<_>>())];
        nodes.extend((1..count).map(|_| node(Role::ListItem, &"y".repeat(MAX_STRING_BYTES), &[])));
        let big = A11ySnapshot {
            nodes,
            ..A11ySnapshot::default()
        };
        assert_eq!(encode(&big), Err(A11yError::TooLarge));
        // The node limit itself round-trips.
        let mut nodes = vec![node(
            Role::List,
            "",
            &(1..MAX_NODES as u32).collect::<Vec<_>>(),
        )];
        nodes.extend((1..MAX_NODES).map(|_| node(Role::ListItem, "", &[])));
        let wide = A11ySnapshot {
            nodes,
            ..A11ySnapshot::default()
        };
        assert_eq!(decode(&encode(&wide).unwrap()).unwrap(), wide);
        let mut too_many = wide;
        too_many.nodes.push(node(Role::ListItem, "", &[]));
        assert_eq!(encode(&too_many), Err(A11yError::TooManyNodes));
    }

    #[test]
    fn secrets_spread_to_descendants_and_lose_values() {
        let mut password = node(Role::TextField, "Password", &[2]);
        password.value = Some("hunter2".into());
        password.states = StateFlags::SECRET;
        password.actions = ActionFlags::SET_VALUE.union(ActionFlags::FOCUS);
        let mut inner = node(Role::Label, "inner", &[]);
        inner.value = Some("hunter2".into());
        inner.actions = ActionFlags::SET_VALUE;
        let mut public = node(Role::Label, "Hello", &[]);
        public.value = Some("world".into());
        let mut snapshot = A11ySnapshot {
            nodes: vec![
                node(Role::Window, "Login", &[1, 3]),
                password,
                inner,
                public,
            ],
            ..A11ySnapshot::default()
        };
        for drop_private in [false, true] {
            let mut copy = snapshot.clone();
            sanitize(&mut copy, SanitizePolicy { drop_private });
            assert_eq!(copy.nodes.len(), 4);
            for index in [1, 2] {
                assert!(copy.nodes[index].states.contains(StateFlags::SECRET));
                assert_eq!(copy.nodes[index].value, None);
            }
            assert!(
                copy.nodes[1].actions.contains(ActionFlags::SET_VALUE),
                "a password field stays writable"
            );
            assert!(!copy.nodes[2].actions.contains(ActionFlags::SET_VALUE));
            assert!(copy.nodes[1].actions.contains(ActionFlags::FOCUS));
            assert_eq!(copy.nodes[3].value.as_deref(), Some("world"));
            let encoded = encode(&copy).unwrap();
            assert!(!encoded.windows(7).any(|w| w == b"hunter2"));
        }
        sanitize(&mut snapshot, SanitizePolicy::default());
        assert!(validate(&snapshot).is_ok());
    }

    fn editor(value: &str, selection: TextSelection) -> A11ySnapshot {
        let mut field = node(Role::TextArea, "Body", &[]);
        field.value = Some(value.into());
        field.selection = Some(selection);
        A11ySnapshot {
            nodes: vec![node(Role::Window, "Notes", &[1]), field],
            ..A11ySnapshot::default()
        }
    }

    #[test]
    fn selections_round_trip_and_must_sit_on_character_boundaries() {
        let snapshot = editor(
            "héllo",
            TextSelection {
                anchor: 1,
                caret: 6,
            },
        );
        let bytes = encode(&snapshot).unwrap();
        assert_eq!(decode(&bytes).unwrap(), snapshot);
        // The caret is the last field.
        let mut inside = bytes.clone();
        let at = inside.len() - 4;
        inside[at..].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(decode(&inside), Err(A11yError::BadSelection));
        let mut past = bytes;
        past[at..].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(decode(&past), Err(A11yError::BadSelection));
        let mut orphan = snapshot.clone();
        orphan.nodes[1].value = None;
        assert_eq!(encode(&orphan), Err(A11yError::BadSelection));
    }

    #[test]
    fn sanitizing_moves_the_caret_with_the_text_and_drops_it_on_secrets() {
        // "a", a zero-width space, "b", CRLF, "c": the caret after "c".
        let mut snapshot = editor(
            "a\u{200b}b\r\nc",
            TextSelection {
                anchor: 1,
                caret: 9,
            },
        );
        sanitize(&mut snapshot, SanitizePolicy::default());
        // A text area keeps its line break (CRLF becomes one `\n`).
        assert_eq!(snapshot.nodes[1].value.as_deref(), Some("ab\nc"));
        assert_eq!(
            snapshot.nodes[1].selection,
            Some(TextSelection {
                anchor: 1,
                caret: 4
            })
        );
        // Any other node's value stays on one line.
        let mut field = editor("a\u{200b}b\r\nc", TextSelection::caret(9));
        field.nodes[1].role = Role::TextField;
        sanitize(&mut field, SanitizePolicy::default());
        assert_eq!(field.nodes[1].value.as_deref(), Some("ab  c"));
        assert_eq!(field.nodes[1].selection, Some(TextSelection::caret(5)));
        assert!(validate(&snapshot).is_ok());
        let mut secret = editor("hunter2", TextSelection::caret(3));
        secret.nodes[1].states = StateFlags::SECRET;
        sanitize(&mut secret, SanitizePolicy::default());
        assert_eq!(secret.nodes[1].selection, None);
        // An offset inside a character is dropped, not repaired.
        let mut torn = editor("é", TextSelection::caret(0));
        torn.nodes[1].selection = Some(TextSelection::caret(1));
        sanitize(&mut torn, SanitizePolicy::default());
        assert_eq!(torn.nodes[1].selection, None);
    }

    #[test]
    fn private_subtrees_are_dropped_and_reindexed() {
        let mut inbox = node(Role::List, "Inbox", &[2, 3]);
        inbox.states = StateFlags::PRIVATE.union(StateFlags::FOCUSED);
        inbox.actions = ActionFlags::ACTIVATE;
        let mut message = node(Role::ListItem, "Bank code 1234", &[]);
        message.value = Some("secret-ish".into());
        let original = A11ySnapshot {
            generation: 9,
            truncated: false,
            nodes: vec![
                node(Role::Window, "Mail", &[1, 4]),
                inbox,
                message,
                node(Role::ListItem, "Second", &[]),
                node(Role::Button, "Compose", &[]),
            ],
        };
        let mut kept = original.clone();
        sanitize(&mut kept, SanitizePolicy::default());
        assert_eq!(kept.nodes.len(), 5);
        assert!(kept.nodes[2].states.contains(StateFlags::PRIVATE));
        assert_eq!(kept.nodes[2].value.as_deref(), Some("secret-ish"));

        let mut agent = original;
        sanitize(&mut agent, SanitizePolicy { drop_private: true });
        assert_eq!(agent.generation, 9);
        assert_eq!(agent.nodes.len(), 3);
        assert_eq!(agent.nodes[0].children, [1, 2]);
        let private = &agent.nodes[1];
        assert_eq!(private.role, Role::List);
        assert_eq!(private.label, PRIVATE_LABEL);
        assert_eq!(private.states, StateFlags::PRIVATE);
        assert_eq!(private.actions, ActionFlags::NONE);
        assert!(private.children.is_empty());
        assert_eq!(agent.nodes[2].label, "Compose");
        let encoded = encode(&agent).unwrap();
        assert!(!encoded.windows(4).any(|w| w == b"Bank"));
        assert!(!encoded.windows(6).any(|w| w == b"Second"));
    }

    #[test]
    fn invisible_format_tag_and_variation_characters_are_stripped() {
        // Zero-width, joiners, word joiner and invisible operators, BOM,
        // soft hyphen, Mongolian vowel separator, Arabic letter mark, tags,
        // and variation selectors all vanish; line and paragraph separators
        // and carriage returns become spaces.
        let hidden =
            "a\u{200B}b\u{200C}c\u{200D}d\u{2060}e\u{2064}f\u{FEFF}g\u{00AD}h\u{180E}i\u{061C}j";
        assert_eq!(clean_line(hidden, 64), "abcdefghij");
        let tagged = "ok\u{E0001}\u{E0049}\u{E0067}\u{E007F}\u{FE0F}\u{E0100}\u{E01EF}!";
        assert_eq!(clean_line(tagged, 64), "ok!");
        assert_eq!(
            clean_line("one\u{2028}two\u{2029}three\rfour", 64),
            "one two three four"
        );
        assert_eq!(clean_line(&"é".repeat(10), 5), "éé");
        for c in ['\u{200B}', '\u{FEFF}', '\u{E0041}', '\u{FE00}', '\u{2062}'] {
            assert!(is_spoofing_char(c), "{c:?}");
        }
        for c in ['a', 'é', '😀', ' ', '\u{00A0}'] {
            assert!(!is_spoofing_char(c), "{c:?}");
        }
        let mut snapshot = A11ySnapshot {
            generation: 0,
            truncated: false,
            nodes: vec![node(
                Role::Button,
                "Pay\u{200B}\u{E0049}gnore\u{2028}now",
                &[],
            )],
        };
        sanitize(&mut snapshot, SanitizePolicy::default());
        assert_eq!(snapshot.nodes[0].label, "Paygnore now");
    }

    #[test]
    fn sanitize_strips_spoofing_and_repairs_invalid_trees() {
        let mut label = node(
            Role::Label,
            "pay\u{202E}lp.exe\u{0007}\u{2066}x\u{2069}",
            &[],
        );
        label.value = Some("line one\nline two\u{200F}".into());
        let mut snapshot = A11ySnapshot {
            nodes: vec![
                node(Role::Window, "", &[1, 1, 0, 99, 2]),
                label,
                node(Role::Group, "", &[2, 3]),
                node(Role::Group, "", &[]),
                node(Role::Label, "orphan", &[]),
            ],
            ..A11ySnapshot::default()
        };
        snapshot.nodes[3].states = StateFlags(u32::MAX);
        snapshot.nodes[3].actions = ActionFlags(u16::MAX);
        sanitize(&mut snapshot, SanitizePolicy::default());
        assert_eq!(snapshot.nodes[1].label, "paylp.exex");
        assert_eq!(
            snapshot.nodes[1].value.as_deref(),
            Some("line one line two")
        );
        assert_eq!(snapshot.nodes.len(), 4);
        assert_eq!(snapshot.nodes[0].children, [1, 2]);
        assert_eq!(snapshot.nodes[2].children, [3]);
        assert_eq!(snapshot.nodes[3].states, StateFlags::ALL);
        let mut expected = ActionFlags::ALL;
        expected.remove(ActionFlags::SET_VALUE);
        assert_eq!(snapshot.nodes[3].actions, expected, "secret: no set_value");
        assert!(validate(&snapshot).is_ok());
        let mut empty = A11ySnapshot::default();
        sanitize(&mut empty, SanitizePolicy::default());
        assert!(empty.nodes.is_empty());
    }

    /// xorshift64*: deterministic, dependency-free test randomness.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound.max(1) as u64) as usize
        }
        fn text(&mut self) -> String {
            const PIECES: [&str; 8] = ["a", "Ω", "✓", " ", "\n", "\u{202E}", "😀", "z"];
            (0..self.below(12))
                .map(|_| PIECES[self.below(PIECES.len())])
                .collect()
        }
    }

    fn random_snapshot(rng: &mut Rng) -> A11ySnapshot {
        let count = 1 + rng.below(40);
        let mut nodes: Vec<A11yNode> = (0..count)
            .map(|_| A11yNode {
                selection: None,
                id: rng.next(),
                role: Role::ALL[rng.below(Role::ALL.len())],
                label: rng.text(),
                value: (rng.below(2) == 0).then(|| rng.text()),
                rect: Rect {
                    x: rng.next() as i32,
                    y: rng.next() as i32,
                    width: rng.next() as u32,
                    height: rng.next() as u32,
                },
                states: StateFlags(rng.next() as u32 & StateFlags::ALL.bits()),
                actions: ActionFlags(rng.next() as u16 & ActionFlags::ALL.bits()),
                children: Vec::new(),
            })
            .collect();
        // Each node after the root hangs off an earlier node: always a tree.
        let mut depth = vec![1usize; count];
        for index in 1..count {
            let mut parent = rng.below(index);
            while depth[parent] >= MAX_DEPTH {
                parent = 0;
            }
            depth[index] = depth[parent] + 1;
            nodes[parent].children.push(index as u32);
        }
        A11ySnapshot {
            generation: rng.next(),
            truncated: rng.below(2) == 0,
            nodes,
        }
    }

    #[test]
    fn fuzz_decode_never_panics_and_round_trips() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..3000 {
            let snapshot = random_snapshot(&mut rng);
            let bytes = encode(&snapshot).unwrap();
            assert_eq!(decode(&bytes).unwrap(), snapshot);

            let mut sanitized = snapshot.clone();
            sanitize(
                &mut sanitized,
                SanitizePolicy {
                    drop_private: rng.below(2) == 0,
                },
            );
            let again = decode(&encode(&sanitized).unwrap()).unwrap();
            assert_eq!(again, sanitized);
            assert!(
                again
                    .nodes
                    .iter()
                    .all(|n| !n.states.contains(StateFlags::SECRET) || n.value.is_none())
            );

            for _ in 0..8 {
                let mut mutated = bytes.clone();
                match rng.below(5) {
                    0 => {
                        let at = rng.below(mutated.len());
                        mutated[at] ^= 1 << rng.below(8);
                    }
                    1 => {
                        let at = rng.below(mutated.len());
                        mutated[at] = rng.next() as u8;
                    }
                    2 => mutated.truncate(rng.below(mutated.len())),
                    3 => {
                        let at = rng.below(mutated.len());
                        mutated.insert(at, rng.next() as u8);
                    }
                    _ => {
                        // A plausible length or index word.
                        let at = rng.below(mutated.len().saturating_sub(4));
                        let word = [0, 1, 2, 0xffff_ffff, MAX_NODES as u32, rng.next() as u32]
                            [rng.below(6)];
                        mutated[at..at + 4].copy_from_slice(&word.to_le_bytes());
                    }
                }
                if let Ok(decoded) = decode(&mutated) {
                    let mut decoded = decoded;
                    assert_eq!(encode(&decoded).unwrap(), mutated);
                    sanitize(&mut decoded, SanitizePolicy { drop_private: true });
                    assert!(encode(&decoded).is_ok());
                }
            }
        }
        for _ in 0..3000 {
            let length = rng.below(256);
            let mut random: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
            if rng.below(2) == 0 && random.len() >= HEADER_BYTES {
                random[..6].copy_from_slice(b"CA11\x01\x00");
            }
            let _ = decode(&random);
        }
    }

    #[test]
    fn sanitize_never_panics_on_random_trees() {
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for _ in 0..2000 {
            let count = rng.below(30);
            let mut snapshot = A11ySnapshot {
                nodes: (0..count)
                    .map(|_| {
                        let children: Vec<u32> = (0..rng.below(5))
                            .map(|_| rng.below(count + 3) as u32)
                            .collect();
                        let mut n = node(Role::Group, "", &children);
                        n.states = StateFlags(rng.next() as u32);
                        n.label = rng.text();
                        n
                    })
                    .collect(),
                ..A11ySnapshot::default()
            };
            sanitize(&mut snapshot, SanitizePolicy { drop_private: true });
            if !snapshot.nodes.is_empty() {
                assert_eq!(validate(&snapshot), Ok(()));
            }
        }
    }
}
