//! Semantics and accessibility export (`plan/accessibility.md`).
//!
//! Every widget reports a default [`Role`] and label from what it already
//! holds; [`crate::tree::Node::semantics`] overrides them. [`snapshot`] walks
//! the retained tree into the wire form of `crystal_wayland::a11y`, and
//! [`perform`] maps an action on a node back to that node's own `Msg`.
//!
//! Redaction happens here, before anything is serialised (I3): a masked
//! `TextField` and every node under [`Sensitivity::Secret`] export only their
//! role, the app's explicit label, and flags. Their text is never read into
//! a `String`, so it cannot reach the snapshot by any later mistake.
//!
//! Nothing here runs unless a consumer asks: the runner builds a snapshot
//! only for a `snapshot_request` and calls [`perform`] only for a `perform`
//! event.

use crate::layout::ContainerKind;
use crate::theme::WidgetGlass;
use crate::tree::{NodeKind, RetainedNode, Tree};
use crate::widgets::{LeafWidget, editor_semantics, is_input_field};
use crystal_wayland::a11y::{
    self as wire, MAX_DEPTH, MAX_NODES, MAX_SNAPSHOT_BYTES, MAX_STRING_BYTES, Rect, SanitizePolicy,
};
pub use crystal_wayland::a11y::{
    A11yError, A11yNode, A11ySnapshot, Action, ActionFlags, Role, StateFlags, TextSelection,
};

/// The id of the synthetic `Window` node every snapshot starts with. It is
/// not a tree node, so no action reaches it.
pub const WINDOW_NODE_ID: u64 = 0x5749_4e44_4f57_0a11;

/// Encoded bytes per node before its children and strings, and per child
/// index (`crystal_wayland::a11y` format version 1).
const NODE_BYTES: usize = 44;
const CHILD_BYTES: usize = 4;
const HEADER_BYTES: usize = 20;
/// Retained levels visited at most. Layout containers are hoisted, so the
/// exported depth is usually far smaller; this only bounds the walk.
const MAX_TREE_DEPTH: usize = 512;

/// Who may read a node and its subtree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sensitivity {
    #[default]
    Public,
    /// The screen reader may read it; the agent never sees it (the
    /// compositor enforces that). For what the person alone must answer:
    /// access and sign-in prompts, and their own private content.
    Private,
    /// Exported as role, explicit label, and flags only. Its text is never
    /// read, and no action may set its value.
    Secret,
}

/// Accessibility overrides for one node ([`crate::tree::Node::semantics`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Semantics {
    /// Replaces the widget's default role.
    pub role: Option<Role>,
    /// Replaces the label taken from the widget's text. Exported even under
    /// [`Sensitivity::Secret`], so it must never hold the secret itself.
    pub label: Option<String>,
    /// Extra text, exported as the node's value when it has none of its
    /// own (the wire format has no separate description field).
    pub description: Option<String>,
    /// Applies to the node and its whole subtree.
    pub sensitivity: Sensitivity,
    /// Announce changes (alerts, progress, status lines).
    pub live: bool,
    /// Checked state for toggles built from containers or custom widgets.
    pub checked: Option<bool>,
}

impl Semantics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn role(role: Role) -> Self {
        Self {
            role: Some(role),
            ..Self::default()
        }
    }

    /// A subtree whose text never leaves the app.
    pub fn secret() -> Self {
        Self::new().with_sensitivity(Sensitivity::Secret)
    }

    /// A subtree the agent may not read.
    pub fn private() -> Self {
        Self::new().with_sensitivity(Sensitivity::Private)
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_sensitivity(mut self, sensitivity: Sensitivity) -> Self {
        self.sensitivity = sensitivity;
        self
    }

    pub fn with_live(mut self, live: bool) -> Self {
        self.live = live;
        self
    }

    pub fn with_checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }
}

/// Why [`perform`] did not run anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No node has this id (or more than one does).
    Unknown,
    Disabled,
    /// The node does not offer the action.
    Unsupported,
    /// `SetValue` on a secret node or inside a secret subtree that is not a
    /// text field (secret fields take typed values but never show them).
    Secret,
    /// The value is too long or does not parse for the node.
    InvalidValue,
    /// The tree changed since the snapshot the action was read from: the
    /// node id may now name another control, or one now inside a private or
    /// secret subtree.
    Stale,
}

impl Refusal {
    /// The `crystal_a11y_provider_v1.performed` code for this refusal.
    pub const fn performed_code(self) -> u32 {
        match self {
            Self::Unknown => crate::client::protocol::A11Y_PERFORMED_UNKNOWN,
            _ => crate::client::protocol::A11Y_PERFORMED_REFUSED,
        }
    }
}

/// Builds the snapshot of `tree` from its last layout (surface-local logical
/// pixels). Limits are enforced while building: past [`MAX_NODES`],
/// [`MAX_DEPTH`], or [`MAX_SNAPSHOT_BYTES`] nodes are left out, strings are
/// cut to [`MAX_STRING_BYTES`] on a character boundary, and `truncated` is
/// set. The result is sanitised and validated before it is returned.
pub fn snapshot<Msg: Clone>(tree: &Tree<Msg>) -> A11ySnapshot {
    let root = tree.root.and_then(|index| Some((index, tree.node(index)?)));
    let mut builder = Builder {
        nodes: vec![A11yNode {
            selection: None,
            id: WINDOW_NODE_ID,
            role: Role::Window,
            label: String::new(),
            value: None,
            rect: root
                .map(|(_, node)| to_rect(node.cached_rect))
                .unwrap_or_default(),
            states: StateFlags::NONE,
            actions: ActionFlags::NONE,
            children: Vec::new(),
        }],
        bytes: HEADER_BYTES + NODE_BYTES,
        truncated: false,
    };
    if let Some((index, _)) = root {
        builder.visit(tree, index, 0, 1, Inherited::default(), None, 1);
    }
    let mut snapshot = A11ySnapshot {
        generation: tree.semantic_revision(),
        truncated: builder.truncated,
        nodes: builder.nodes,
    };
    // Defence in depth: the codec's own redaction and checks.
    wire::sanitize(
        &mut snapshot,
        SanitizePolicy {
            drop_private: false,
        },
    );
    if wire::validate(&snapshot).is_err() {
        return window_only(snapshot.generation);
    }
    snapshot
}

/// [`snapshot`] in wire form, ready for a sealed memfd.
pub fn encode<Msg: Clone>(tree: &Tree<Msg>) -> Vec<u8> {
    let snapshot = snapshot(tree);
    wire::encode(&snapshot)
        .or_else(|_| wire::encode(&window_only(snapshot.generation)))
        .unwrap_or_default()
}

/// The snapshot of a surface without a widget tree: one `Window` node.
pub fn encode_empty() -> Vec<u8> {
    wire::encode(&window_only(0)).unwrap_or_default()
}

fn window_only(generation: u64) -> A11ySnapshot {
    A11ySnapshot {
        generation,
        truncated: true,
        nodes: vec![A11yNode {
            selection: None,
            id: WINDOW_NODE_ID,
            role: Role::Window,
            label: String::new(),
            value: None,
            rect: Rect::default(),
            states: StateFlags::NONE,
            actions: ActionFlags::NONE,
            children: Vec::new(),
        }],
    }
}

/// Whether the surface's root is [`Sensitivity::Private`]: the window is
/// private as a whole, and the runner declares it with `set_private`.
pub fn root_private<Msg>(tree: &Tree<Msg>) -> bool {
    tree.root
        .and_then(|index| tree.node(index))
        .and_then(|node| node.semantics())
        .is_some_and(|semantics| semantics.sensitivity == Sensitivity::Private)
}

/// [`perform`], but only while the tree's [`Tree::semantic_revision`] is
/// still `generation`, the generation of the snapshot the consumer read the
/// node from. Positional node ids are stable only within one generation, so
/// anything else is [`Refusal::Stale`].
pub fn perform_at<Msg: Clone>(
    tree: &Tree<Msg>,
    generation: u64,
    node_id: u64,
    action: Action,
    value: Option<&str>,
) -> Result<Option<Msg>, Refusal> {
    if tree.semantic_revision() != generation {
        return Err(Refusal::Stale);
    }
    perform(tree, node_id, action, value)
}

/// Looks up `node_id` and returns the `Msg` the node itself would send for
/// `action`: its click for `Activate`, its long press for `LongPress`, its
/// value-change message for `SetValue`. `Focus` returns `Ok(None)`: the
/// caller moves keyboard focus to `WidgetId(node_id)`. `SetValue` on the
/// text field that has the keyboard returns `Ok(None)` too: the caller
/// replaces its text by typing `value`, so the app's own edit handling runs. Nothing synthesises
/// input; the caller delivers the message through the normal update path.
pub fn perform<Msg: Clone>(
    tree: &Tree<Msg>,
    node_id: u64,
    action: Action,
    value: Option<&str>,
) -> Result<Option<Msg>, Refusal> {
    if value.is_some_and(|value| value.len() > MAX_STRING_BYTES) {
        return Err(Refusal::InvalidValue);
    }
    let (index, inherited) = find(tree, node_id).ok_or(Refusal::Unknown)?;
    let node = tree.node(index).ok_or(Refusal::Unknown)?;
    let info = classify(node, inherited);
    let writable_field = matches!(
        &node.kind,
        NodeKind::Leaf(LeafWidget::Custom(custom)) if is_input_field(custom.0.as_ref())
    );
    if action == Action::SetValue && info.states.contains(StateFlags::SECRET) && !writable_field {
        return Err(Refusal::Secret);
    }
    if info.states.contains(StateFlags::DISABLED) {
        return Err(Refusal::Disabled);
    }
    if !info.actions.contains(action.flag()) {
        return Err(Refusal::Unsupported);
    }
    match action {
        Action::Activate => node
            .interaction()
            .click
            .map(Some)
            .ok_or(Refusal::Unsupported),
        Action::LongPress => node
            .interaction()
            .long_press
            .map(Some)
            .ok_or(Refusal::Unsupported),
        Action::SetValue => match &node.kind {
            NodeKind::Leaf(LeafWidget::Slider(slider)) => {
                let change = slider.on_change.ok_or(Refusal::Unsupported)?;
                let fraction = value
                    .and_then(parse_fraction)
                    .ok_or(Refusal::InvalidValue)?;
                Ok(Some(change(fraction)))
            }
            // The caller types the value into the field with the keyboard
            // (it was offered only on that one). A secret field takes it
            // too: it is written, never read back.
            NodeKind::Leaf(LeafWidget::Custom(custom)) if is_input_field(custom.0.as_ref()) => {
                Ok(None)
            }
            _ => Err(Refusal::Unsupported),
        },
        Action::Focus => Ok(None),
        Action::ScrollIntoView => Err(Refusal::Unsupported),
    }
}

/// `0.25` or `25%`, within 0–1.
fn parse_fraction(text: &str) -> Option<f32> {
    let text = text.trim();
    let fraction = match text.strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f32>().ok()? / 100.0,
        None => text.parse::<f32>().ok()?,
    };
    (fraction.is_finite() && (0.0..=1.0).contains(&fraction)).then_some(fraction)
}

/// The node with `node_id` and what it inherits, or `None` when no node or
/// more than one has the id.
fn find<Msg>(tree: &Tree<Msg>, node_id: u64) -> Option<(usize, Inherited)> {
    let mut stack = vec![(tree.root?, Inherited::default(), 1usize)];
    let mut found = None;
    while let Some((index, inherited, depth)) = stack.pop() {
        let Some(node) = tree.node(index) else {
            continue;
        };
        if node.id.0 == node_id {
            if found.is_some() {
                return None;
            }
            found = Some((index, inherited));
        }
        if depth < MAX_TREE_DEPTH {
            let inherited = inherited.through(node);
            stack.extend(node.children.iter().map(|&c| (c, inherited, depth + 1)));
        }
    }
    found
}

/// Sensitivity passed down from ancestors.
#[derive(Clone, Copy, Debug, Default)]
struct Inherited {
    secret: bool,
    private: bool,
}

impl Inherited {
    fn through<Msg>(self, node: &RetainedNode<Msg>) -> Self {
        let sensitivity = node
            .semantics()
            .map_or(Sensitivity::Public, |s| s.sensitivity);
        Self {
            secret: self.secret || sensitivity == Sensitivity::Secret,
            private: self.private || sensitivity == Sensitivity::Private,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// Exported as a node.
    Emit,
    /// A layout container: its children are exported in its place.
    Hoist,
    /// Purely decorative: nothing is exported.
    Skip,
}

/// What one retained node exports.
struct Info {
    role: Role,
    label: String,
    value: Option<String>,
    /// An editor's caret and selection in `value`.
    selection: Option<TextSelection>,
    states: StateFlags,
    actions: ActionFlags,
    shape: Shape,
    /// A plain label or image: folded into a control ancestor's label.
    presentational: bool,
    /// A control built from a container: its presentational descendants
    /// become its label instead of nodes.
    folds: bool,
    /// The label came from [`Semantics::label`].
    explicit_label: bool,
    /// A string was cut to the limit.
    cut: bool,
}

/// `text` cut to `room` bytes on a character boundary, and whether it was cut.
fn bounded(text: &str, room: usize) -> (&str, bool) {
    if text.len() <= room {
        return (text, false);
    }
    let mut end = room;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn set_label(info: &mut Info, text: &str) {
    let (text, cut) = bounded(text, MAX_STRING_BYTES);
    info.label = text.to_owned();
    info.cut |= cut;
}

/// Classifies `node`. Widget text is read only when neither the node nor an
/// ancestor is secret, and a masked editor's text is never read.
fn classify<Msg: Clone>(node: &RetainedNode<Msg>, inherited: Inherited) -> Info {
    let semantics = node.semantics();
    let own = inherited.through(node);
    let mut secret = own.secret;
    let mut info = Info {
        role: Role::Group,
        label: String::new(),
        value: None,
        selection: None,
        states: StateFlags::NONE,
        actions: ActionFlags::NONE,
        shape: Shape::Emit,
        presentational: false,
        folds: false,
        explicit_label: false,
        cut: false,
    };
    let mut disabled = false;
    let mut editor = false;
    // A text field that takes typed values, even when secret (write-only).
    let mut writable = false;
    match &node.kind {
        NodeKind::Leaf(leaf) => match leaf {
            LeafWidget::Label(label) => {
                info.role = Role::Label;
                info.presentational = true;
                if !secret {
                    set_label(&mut info, &label.text);
                }
            }
            LeafWidget::Icon(_)
            | LeafWidget::Diagram(_)
            | LeafWidget::Logo(_)
            | LeafWidget::AppLogo(_) => {
                info.role = Role::Image;
                info.presentational = true;
            }
            LeafWidget::Avatar(avatar) => {
                info.role = Role::Image;
                info.presentational = true;
                if !secret {
                    set_label(&mut info, &avatar.initial);
                }
            }
            LeafWidget::Badge(badge) => {
                info.role = Role::Label;
                info.presentational = true;
                if !secret {
                    info.label = badge.count.to_string();
                }
            }
            LeafWidget::Button(button) => {
                info.role = Role::Button;
                disabled = button.disabled;
                if !secret {
                    set_label(&mut info, &button.label);
                }
            }
            LeafWidget::IconButton(button) => {
                info.role = Role::Button;
                disabled = button.disabled;
                if button.active {
                    info.states.insert(StateFlags::SELECTED);
                }
                if !secret {
                    set_label(&mut info, &button.label);
                }
            }
            LeafWidget::Chip(chip) => {
                info.role = Role::Toggle;
                disabled = chip.disabled;
                if chip.selected {
                    info.states.insert(StateFlags::CHECKED);
                }
                if !secret {
                    set_label(&mut info, &chip.label);
                }
            }
            LeafWidget::Slider(slider) => {
                info.role = Role::Slider;
                disabled = slider.disabled;
                if !secret {
                    let percent = (slider.value.clamp(0.0, 1.0) * 100.0).round() as u32;
                    info.value = Some(format!("{percent}%"));
                }
                if slider.on_change.is_some() && !disabled {
                    info.actions.insert(ActionFlags::SET_VALUE);
                }
            }
            LeafWidget::SearchField(field) => {
                info.role = Role::TextField;
                if field.focused {
                    info.states.insert(StateFlags::FOCUSED);
                }
                if !secret {
                    set_label(&mut info, &field.placeholder);
                    let (value, cut) = bounded(&field.value, MAX_STRING_BYTES);
                    info.value = Some(value.to_owned());
                    info.cut |= cut;
                    // Its static caret always follows the text.
                    if field.focused {
                        info.selection = Some(TextSelection::caret(value.len() as u32));
                    }
                }
            }
            LeafWidget::Divider(_) | LeafWidget::Indicator(_) | LeafWidget::Scrollbar(_) => {
                info.shape = Shape::Skip;
            }
            LeafWidget::Custom(custom) => {
                if let Some(field) = editor_semantics(custom.0.as_ref(), !secret, MAX_STRING_BYTES)
                {
                    editor = true;
                    info.role = if field.multiline {
                        Role::TextArea
                    } else {
                        Role::TextField
                    };
                    secret |= field.masked;
                    if field.focused {
                        info.states.insert(StateFlags::FOCUSED);
                    }
                    // Typing replaces the text of the field that has the
                    // keyboard, as keys would. Masked and secret fields take
                    // it too, write-only.
                    if is_input_field(custom.0.as_ref()) {
                        info.actions.insert(ActionFlags::SET_VALUE);
                        writable = true;
                    }
                    info.value = field.value;
                    info.selection = field.selection.map(|(anchor, caret)| TextSelection {
                        anchor: anchor as u32,
                        caret: caret as u32,
                    });
                    info.cut |= field.cut;
                } else if !secret && let Some(content) = custom.0.text_content() {
                    // Read-only text (a terminal screen): the tail is kept,
                    // where the prompt and the caret are.
                    info.role = Role::TextArea;
                    let mut start = content.text.len().saturating_sub(MAX_STRING_BYTES);
                    while !content.text.is_char_boundary(start) {
                        start += 1;
                    }
                    info.value = Some(content.text[start..].to_owned());
                    info.selection = content
                        .caret
                        .filter(|&caret| caret >= start && caret <= content.text.len())
                        .filter(|&caret| content.text.is_char_boundary(caret))
                        .map(|caret| TextSelection::caret((caret - start) as u32));
                } else {
                    info.role = Role::Custom;
                    if !secret && let Some(text) = custom.0.describe() {
                        set_label(&mut info, &text);
                    }
                }
            }
        },
        NodeKind::Container(ContainerKind::Box(props)) => {
            let visible = props.glass != WidgetGlass::None || props.background.is_some();
            info.shape = if visible { Shape::Emit } else { Shape::Hoist };
            if props.selected {
                info.states.insert(StateFlags::SELECTED);
            }
        }
        NodeKind::Container(_) => info.shape = Shape::Hoist,
    }

    if node.state.focused {
        info.states.insert(StateFlags::FOCUSED);
    }
    let interaction = node.interaction();
    if disabled {
        info.states.insert(StateFlags::DISABLED);
        info.actions = ActionFlags::NONE;
    } else {
        if interaction.click.is_some() {
            info.actions.insert(ActionFlags::ACTIVATE);
        }
        if interaction.long_press.is_some() {
            info.actions.insert(ActionFlags::LONG_PRESS);
        }
        if node.is_focusable() {
            info.actions.insert(ActionFlags::FOCUS);
        }
    }
    let container = matches!(node.kind, NodeKind::Container(_));
    // A clickable label, image, panel, or custom widget is a button.
    if info.actions.contains(ActionFlags::ACTIVATE)
        && !editor
        && (container || matches!(info.role, Role::Label | Role::Image | Role::Custom))
    {
        info.role = Role::Button;
        info.shape = Shape::Emit;
    } else if info.actions != ActionFlags::NONE && info.shape == Shape::Hoist {
        info.shape = Shape::Emit;
    }
    if info.actions != ActionFlags::NONE {
        info.presentational = false;
    }

    if let Some(semantics) = semantics {
        info.shape = Shape::Emit;
        info.presentational = false;
        if let Some(role) = semantics.role {
            info.role = role;
        }
        if let Some(label) = &semantics.label {
            set_label(&mut info, label);
            info.explicit_label = true;
        }
        if let Some(description) = &semantics.description
            && info.value.is_none()
            && !secret
        {
            let (text, cut) = bounded(description, MAX_STRING_BYTES);
            info.value = Some(text.to_owned());
            info.cut |= cut;
        }
        if semantics.live {
            info.states.insert(StateFlags::LIVE);
        }
        match semantics.checked {
            Some(true) => info.states.insert(StateFlags::CHECKED),
            Some(false) => info.states.remove(StateFlags::CHECKED),
            None => {}
        }
    }
    info.folds = container
        && matches!(
            info.role,
            Role::Button
                | Role::Toggle
                | Role::MenuItem
                | Role::Tab
                | Role::ListItem
                | Role::Link
                | Role::Cell
        );
    if info.value.is_none() {
        info.selection = None;
    }
    if secret {
        info.states.insert(StateFlags::SECRET);
        info.value = None;
        info.selection = None;
        if !writable {
            info.actions.remove(ActionFlags::SET_VALUE);
        }
    }
    if own.private {
        info.states.insert(StateFlags::PRIVATE);
    }
    info
}

fn to_rect(rect: crate::geom::Rect) -> Rect {
    Rect {
        x: rect.x.round() as i32,
        y: rect.y.round() as i32,
        width: rect.width.max(0.0).round() as u32,
        height: rect.height.max(0.0).round() as u32,
    }
}

/// Where presentational descendants of a control go.
#[derive(Clone, Copy)]
struct Fold {
    target: usize,
    /// Append their text (false when the control has an explicit label).
    append: bool,
}

struct Builder {
    nodes: Vec<A11yNode>,
    /// Encoded size so far.
    bytes: usize,
    truncated: bool,
}

impl Builder {
    fn push(&mut self, parent: usize, node: A11yNode) -> Option<usize> {
        let cost = NODE_BYTES
            + CHILD_BYTES
            + node.label.len()
            + node.value.as_ref().map_or(0, String::len);
        if self.nodes.len() >= MAX_NODES || self.bytes + cost > MAX_SNAPSHOT_BYTES {
            self.truncated = true;
            return None;
        }
        self.bytes += cost;
        let index = self.nodes.len();
        self.nodes.push(node);
        self.nodes[parent].children.push(index as u32);
        Some(index)
    }

    fn append_label(&mut self, target: usize, text: &str) {
        let Some(node) = self.nodes.get_mut(target) else {
            return;
        };
        let separator = usize::from(!node.label.is_empty());
        let room = MAX_STRING_BYTES
            .saturating_sub(node.label.len() + separator)
            .min(MAX_SNAPSHOT_BYTES.saturating_sub(self.bytes + separator));
        let (text, cut) = bounded(text, room);
        self.truncated |= cut;
        if text.is_empty() {
            return;
        }
        if separator == 1 {
            node.label.push(' ');
        }
        node.label.push_str(text);
        self.bytes += separator + text.len();
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "recursive a11y tree walk carries inherited clip, focus, and table state"
    )]
    fn visit<Msg: Clone>(
        &mut self,
        tree: &Tree<Msg>,
        index: usize,
        parent: usize,
        level: usize,
        inherited: Inherited,
        fold: Option<Fold>,
        tree_depth: usize,
    ) {
        if tree_depth > MAX_TREE_DEPTH {
            self.truncated = true;
            return;
        }
        let Some(node) = tree.node(index) else {
            return;
        };
        let info = classify(node, inherited);
        let below = Inherited {
            secret: info.states.contains(StateFlags::SECRET),
            private: info.states.contains(StateFlags::PRIVATE),
        };
        if info.presentational {
            if let Some(fold) = fold {
                if fold.append {
                    self.append_label(fold.target, &info.label);
                }
                self.truncated |= info.cut;
                return;
            }
            // An unlabelled image or empty label carries nothing.
            if info.label.is_empty() {
                return;
            }
        }
        match info.shape {
            Shape::Skip => {}
            Shape::Hoist => {
                for &child in &node.children {
                    self.visit(tree, child, parent, level, below, fold, tree_depth + 1);
                }
            }
            Shape::Emit => {
                if level >= MAX_DEPTH {
                    self.truncated = true;
                    return;
                }
                self.truncated |= info.cut;
                let Some(me) = self.push(
                    parent,
                    A11yNode {
                        selection: info.selection,
                        id: node.id.0,
                        role: info.role,
                        label: info.label,
                        value: info.value,
                        rect: to_rect(node.cached_rect),
                        states: info.states,
                        actions: info.actions,
                        children: Vec::new(),
                    },
                ) else {
                    return;
                };
                let fold = info.folds.then_some(Fold {
                    target: me,
                    append: !info.explicit_label,
                });
                for &child in &node.children {
                    self.visit(tree, child, me, level + 1, below, fold, tree_depth + 1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Breakpoint;
    use crate::event::InputState;
    use crate::geom::{Constraints, Point, Scale, Size};
    use crate::icon::{IconCache, IconName};
    use crate::layout::{PanelBox, PressStyle};
    use crate::text::TextEngine;
    use crate::theme::Theme;
    use crate::tree::{Node, WidgetId, WidgetState};
    use crate::widgets::{
        Button, Chip, CustomDiff, CustomWidget, Divider, Icon, IconButton, Label, SearchField,
        Slider, TextArea, TextField,
    };
    use crystal_renderer::Canvas;
    use std::sync::Arc;

    #[derive(Clone, Debug, PartialEq)]
    enum Msg {
        Save,
        SaveHeld,
        Open,
        Wifi,
        Volume(f32),
        Tile,
        Press(Point),
        Drag(Point),
        Up,
        Down,
        Unlock,
    }

    #[derive(Debug)]
    struct Swatch(Option<&'static str>);

    impl CustomWidget for Swatch {
        fn tag(&self) -> u64 {
            0x5357
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn diff(&self, _: &dyn CustomWidget, _: crate::geom::Rect) -> CustomDiff {
            CustomDiff::None
        }
        fn measure(
            &self,
            c: Constraints,
            _: Scale,
            _: Breakpoint,
            _: &TextEngine,
            _: &Theme,
        ) -> Size {
            c.constrain(Size::new(10.0, 10.0))
        }
        fn paint(
            &self,
            _: &mut Canvas<'_>,
            _: crate::geom::Rect,
            _: Scale,
            _: Breakpoint,
            _: &WidgetState,
            _: &Theme,
            _: &mut TextEngine,
            _: &mut IconCache,
        ) {
        }
        fn describe(&self) -> Option<String> {
            self.0.map(str::to_owned)
        }
    }

    fn tree_of(node: Node<Msg>) -> Tree<Msg> {
        let mut tree = Tree::new();
        tree.reconcile(node);
        tree
    }

    fn by_label<'a>(snapshot: &'a A11ySnapshot, label: &str) -> &'a A11yNode {
        snapshot
            .nodes
            .iter()
            .find(|node| node.label == label)
            .unwrap_or_else(|| panic!("no node labelled {label:?} in {snapshot:#?}"))
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    fn controls() -> Node<Msg> {
        Node::column(vec![
            Node::label(Label::new("Display")),
            Node::button(Button::new("Save").on_click(Msg::Save)).key("save"),
            Node::icon_button(IconButton::new(IconName::Gear, "Settings").on_click(Msg::Open))
                .key("settings"),
            Node::chip(Chip::new("Wi-Fi").selected(true).on_click(Msg::Wifi)).key("wifi"),
            Node::slider(Slider::new(0.25).on_change(Msg::Volume)).key("volume"),
            Node::button(Button::new("Delete").disabled(true).on_click(Msg::Save)).key("delete"),
            Node::icon(Icon::new(IconName::Gear)),
            Node::divider(Divider::horizontal()),
            Node::search_field(SearchField::new("cats", "Search")),
            Node::custom(Arc::new(Swatch(Some("Blue swatch")))),
            Node::custom(Arc::new(Swatch(None))),
        ])
    }

    #[test]
    fn settings_rows_name_their_switches_and_sliders() {
        use crate::widgets::settings;
        let tree = tree_of(Node::column(vec![
            settings::row("Bluetooth", settings::switch(true, Msg::Wifi)),
            settings::stacked_row("Text size", Node::slider(Slider::new(0.4))),
            settings::row(
                "Theme",
                settings::switch(false, Msg::Wifi)
                    .semantics(Semantics::role(Role::Toggle).with_label("Dark theme")),
            ),
        ]));
        let snapshot = snapshot(&tree);
        let control = |role: Role, label: &str| {
            snapshot
                .nodes
                .iter()
                .find(|node| node.role == role && node.label == label)
                .unwrap_or_else(|| panic!("no {role:?} {label:?} in {snapshot:#?}"))
        };
        let bluetooth = control(Role::Toggle, "Bluetooth");
        assert!(bluetooth.states.contains(StateFlags::CHECKED));
        let text_size = control(Role::Slider, "Text size");
        assert_eq!(text_size.value.as_deref(), Some("40%"));
        control(Role::Toggle, "Dark theme");
    }

    #[test]
    fn widgets_report_default_roles_labels_and_actions() {
        let snapshot = snapshot(&tree_of(controls()));
        let root = &snapshot.nodes[0];
        assert_eq!((root.id, root.role), (WINDOW_NODE_ID, Role::Window));
        // Layout columns are hoisted; the divider and the bare icon are left
        // out as decoration.
        assert_eq!(root.children.len(), 9, "{snapshot:#?}");
        assert!(!snapshot.nodes.iter().any(|node| node.role == Role::Image));

        let label = by_label(&snapshot, "Display");
        assert_eq!(
            (label.role, label.actions),
            (Role::Label, ActionFlags::NONE)
        );

        let save = by_label(&snapshot, "Save");
        assert_eq!(save.role, Role::Button);
        assert_eq!(save.id, WidgetId::from_str("save").0);
        assert_eq!(
            save.actions,
            ActionFlags::ACTIVATE.union(ActionFlags::FOCUS)
        );

        let settings = by_label(&snapshot, "Settings");
        assert_eq!(settings.role, Role::Button);

        let wifi = by_label(&snapshot, "Wi-Fi");
        assert_eq!(wifi.role, Role::Toggle);
        assert!(wifi.states.contains(StateFlags::CHECKED));

        let volume = snapshot
            .nodes
            .iter()
            .find(|node| node.role == Role::Slider)
            .unwrap();
        assert_eq!(volume.value.as_deref(), Some("25%"));
        assert!(volume.actions.contains(ActionFlags::SET_VALUE));

        let delete = by_label(&snapshot, "Delete");
        assert!(delete.states.contains(StateFlags::DISABLED));
        assert_eq!(delete.actions, ActionFlags::NONE);

        let search = by_label(&snapshot, "Search");
        assert_eq!(search.role, Role::TextField);
        assert_eq!(search.value.as_deref(), Some("cats"));

        assert_eq!(by_label(&snapshot, "Blue swatch").role, Role::Custom);
        assert!(
            snapshot
                .nodes
                .iter()
                .any(|node| node.role == Role::Custom && node.label.is_empty())
        );
        assert!(!snapshot.truncated);
        wire::decode(&encode(&tree_of(controls()))).expect("valid encoding");

        // Focus state is reported on the focused node only.
        let mut focused_tree = tree_of(controls());
        let mut input = InputState::new();
        input.set_focused(
            &mut focused_tree,
            Some(WidgetId::from_str("settings")),
            true,
        );
        let focused = super::snapshot(&focused_tree);
        assert!(
            by_label(&focused, "Settings")
                .states
                .contains(StateFlags::FOCUSED)
        );
        assert!(
            !by_label(&focused, "Save")
                .states
                .contains(StateFlags::FOCUSED)
        );
    }

    #[test]
    fn clickable_panels_fold_their_text_and_overrides_apply() {
        let tile = Node::panel_box(
            PanelBox::new(Node::row(vec![
                Node::icon(Icon::new(IconName::Wifi)),
                Node::label(Label::new("Wi-Fi")),
                Node::label(Label::new("Home")),
            ]))
            .pressable(PressStyle::Field),
        )
        .on_click(Msg::Tile)
        .key("tile");
        let toggle = tile.clone().key("toggle").semantics(
            Semantics::role(Role::Toggle)
                .with_label("Wireless")
                .with_checked(true)
                .with_description("Connected"),
        );
        let status = Node::label(Label::new("Saved")).semantics(Semantics::new().with_live(true));
        let snapshot = snapshot(&tree_of(Node::column(vec![tile, toggle, status])));
        let tile = by_label(&snapshot, "Wi-Fi Home");
        assert_eq!(tile.role, Role::Button);
        assert!(tile.children.is_empty(), "labels fold into the button");
        assert!(tile.actions.contains(ActionFlags::ACTIVATE));

        let toggle = by_label(&snapshot, "Wireless");
        assert_eq!(toggle.role, Role::Toggle);
        assert!(toggle.states.contains(StateFlags::CHECKED));
        assert_eq!(toggle.value.as_deref(), Some("Connected"));
        assert!(toggle.children.is_empty());

        assert!(
            by_label(&snapshot, "Saved")
                .states
                .contains(StateFlags::LIVE)
        );
    }

    #[test]
    fn composite_menus_tabs_and_switches_carry_roles() {
        use crate::anim::MotionPolicy;
        use crate::widgets::{
            MenuAction, MenuAnchor, MenuSpec, MenuState, TabItem, Tabs, settings,
        };
        let tabs = Tabs::pills(
            vec![
                TabItem::new(WidgetId::from_str("t1"), "One", Msg::Open),
                TabItem::new(WidgetId::from_str("t2"), "Two", Msg::Save),
            ],
            0,
        )
        .build(Breakpoint::Desktop)
        .unwrap();
        let tree = tree_of(Node::column(vec![
            MenuState::new(
                MenuSpec {
                    strip: vec![MenuAction::new("Cut", Some(IconName::Scissors), Msg::Save)],
                    ..MenuSpec::new(vec![
                        MenuAction::new("Copy", Some(IconName::Gear), Msg::Save)
                            .with_shortcut("Ctrl+C")
                            .into(),
                    ])
                },
                Breakpoint::Desktop,
                MenuAnchor::Point(Point::ZERO),
                std::time::Instant::now(),
                MotionPolicy::default(),
            )
            .view(Size::new(400.0, 300.0), |_| Msg::Open),
            tabs,
            settings::switch(true, Msg::Wifi),
        ]));
        let snapshot = snapshot(&tree);
        let menu = snapshot
            .nodes
            .iter()
            .find(|n| n.role == Role::Menu)
            .unwrap();
        assert_eq!(menu.role, Role::Menu);
        // The strip shows icons alone; its actions still say their names.
        for label in ["Cut", "Copy Ctrl+C"] {
            let item = by_label(&snapshot, label);
            assert_eq!(item.role, Role::MenuItem);
            assert!(item.actions.contains(ActionFlags::ACTIVATE));
        }
        assert!(snapshot.nodes.iter().any(|n| n.role == Role::TabList));
        let one = by_label(&snapshot, "One");
        assert_eq!(one.role, Role::Tab);
        assert!(one.states.contains(StateFlags::SELECTED));
        assert!(
            !by_label(&snapshot, "Two")
                .states
                .contains(StateFlags::SELECTED)
        );
        let switch = snapshot
            .nodes
            .iter()
            .find(|n| n.role == Role::Toggle)
            .unwrap();
        assert!(switch.states.contains(StateFlags::CHECKED));
        assert!(switch.actions.contains(ActionFlags::ACTIVATE));
    }

    fn login(password: &TextField, notes: &TextArea) -> Node<Msg> {
        Node::column(vec![
            password
                .node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                .key("password")
                .semantics(Semantics::new().with_label("Password")),
            notes
                .node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                .key("notes"),
            Node::panel_box(PanelBox::new(Node::column(vec![
                Node::label(Label::new("recovery-7731-alpha")),
                Node::slider(Slider::new(0.5).on_change(Msg::Volume)).key("secret-slider"),
                Node::button(Button::new("Unlock").on_click(Msg::Unlock)).key("unlock"),
            ])))
            .key("vault")
            .semantics(Semantics::secret().with_label("Recovery codes")),
        ])
    }

    #[test]
    fn secret_text_never_reaches_the_encoded_snapshot() {
        let password = TextField::password();
        let _ = password.insert_text("hunter2-swordfish");
        let notes = TextArea::new("shopping list".into(), 1024);
        let tree = tree_of(login(&password, &notes));
        let bytes = encode(&tree);
        assert!(!contains(&bytes, "hunter2"), "masked field leaked");
        assert!(!contains(&bytes, "recovery-7731"), "secret subtree leaked");
        assert!(!contains(&bytes, "50%"), "secret slider value leaked");
        let snapshot = wire::decode(&bytes).unwrap();
        let field = by_label(&snapshot, "Password");
        assert_eq!(field.role, Role::TextField);
        assert_eq!(field.value, None);
        assert!(field.states.contains(StateFlags::SECRET));
        assert!(!field.actions.contains(ActionFlags::SET_VALUE));
        let notes = snapshot
            .nodes
            .iter()
            .find(|n| n.role == Role::TextArea)
            .unwrap();
        assert_eq!(notes.value.as_deref(), Some("shopping list"));
        assert!(!notes.states.contains(StateFlags::SECRET));

        let vault = by_label(&snapshot, "Recovery codes");
        assert!(vault.states.contains(StateFlags::SECRET));
        assert!(!vault.children.is_empty());
        for &child in &vault.children {
            let child = &snapshot.nodes[child as usize];
            assert!(child.states.contains(StateFlags::SECRET), "{child:?}");
            assert_eq!(child.value, None);
            assert!(child.label.is_empty(), "widget text is not read: {child:?}");
        }
    }

    /// The text field with the keyboard takes `set_value` (the runner types
    /// it); a masked one takes it too but never shows its value.
    #[test]
    fn text_fields_take_typed_values_and_secret_ones_stay_write_only() {
        let view = |notes: &TextArea, pin: &TextField| {
            Node::column(vec![
                notes
                    .node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                    .key("notes"),
                pin.node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                    .key("pin"),
            ])
        };
        let field = |tree: &Tree<Msg>, role: Role| {
            wire::decode(&encode(tree))
                .unwrap()
                .nodes
                .into_iter()
                .find(|n| n.role == role)
                .unwrap()
        };
        let notes = TextArea::new("draft".into(), 64);
        let pin = TextField::password();
        let _ = pin.insert_text("1234");
        let tree = tree_of(view(&notes, &pin));
        let node = field(&tree, Role::TextArea);
        assert!(
            !node.actions.contains(ActionFlags::SET_VALUE),
            "not focused"
        );
        assert_eq!(
            perform(&tree, node.id, Action::SetValue, Some("typed")),
            Err(Refusal::Unsupported)
        );
        notes.set_focus(true);
        let tree = tree_of(view(&notes, &pin));
        let node = field(&tree, Role::TextArea);
        assert_eq!(
            perform(&tree, node.id, Action::SetValue, Some("typed")),
            Ok(None)
        );
        notes.set_focus(false);
        pin.set_focus(true);
        let tree = tree_of(view(&notes, &pin));
        let node = field(&tree, Role::TextField);
        assert!(node.states.contains(StateFlags::SECRET));
        assert_eq!(node.value, None, "never read back");
        assert!(!contains(&encode(&tree), "1234"));
        assert!(node.actions.contains(ActionFlags::SET_VALUE));
        assert_eq!(
            perform(&tree, node.id, Action::SetValue, Some("4321")),
            Ok(None)
        );
        pin.set_focus(false);
    }

    /// Editors export their caret and selection, which move the revision
    /// (so the reader hears caret moves); masked ones export neither.
    #[test]
    fn editors_export_the_caret_and_selection_but_masked_ones_do_not() {
        let view = |editor: &TextArea| {
            Node::column(vec![
                editor
                    .node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                    .key("editor"),
            ])
        };
        let notes = TextArea::new("shopping list".into(), 1024);
        let _ = notes.set_selection(0, 8);
        let mut tree = tree_of(view(&notes));
        let selection = |tree: &Tree<Msg>| {
            wire::decode(&encode(tree))
                .unwrap()
                .nodes
                .into_iter()
                .find(|n| n.role == Role::TextArea)
                .unwrap()
                .selection
        };
        assert_eq!(
            selection(&tree),
            Some(TextSelection {
                anchor: 0,
                caret: 8
            })
        );
        let start = tree.semantic_revision();
        let _ = notes.set_selection(3, 3);
        tree.reconcile(view(&notes));
        assert_ne!(tree.semantic_revision(), start, "a caret move is a change");
        assert_eq!(selection(&tree), Some(TextSelection::caret(3)));

        let password = TextField::password();
        let _ = password.insert_text("hunter2");
        let tree = tree_of(
            password
                .node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                .key("password"),
        );
        let snapshot = wire::decode(&encode(&tree)).unwrap();
        assert!(snapshot.nodes.iter().all(|node| node.selection.is_none()));
    }

    #[test]
    fn private_subtrees_are_flagged_all_the_way_down() {
        let tree = tree_of(
            Node::panel_box(
                PanelBox::new(Node::column(vec![
                    Node::label(Label::new("Inbox: 3 unread")),
                    Node::button(Button::new("Reply").on_click(Msg::Save)),
                ]))
                .with_glass(WidgetGlass::Read),
            )
            .semantics(Semantics::private()),
        );
        let snapshot = snapshot(&tree);
        assert_eq!(snapshot.nodes.len(), 4);
        assert!(!snapshot.nodes[0].states.contains(StateFlags::PRIVATE));
        for node in &snapshot.nodes[1..] {
            assert!(node.states.contains(StateFlags::PRIVATE), "{node:?}");
        }
        // The screen reader may still read it; the compositor drops it for
        // the agent.
        assert_eq!(by_label(&snapshot, "Inbox: 3 unread").role, Role::Label);

        // L2: a window whose root is private declares itself.
        assert!(!root_private(&tree_of(controls())));
        assert!(root_private(&tree_of(
            controls().semantics(Semantics::private())
        )));
        assert!(!root_private(&tree_of(
            controls().semantics(Semantics::secret())
        )));
        assert!(!root_private(&Tree::<Msg>::new()));
    }

    #[test]
    fn limits_truncate_instead_of_failing() {
        let many = Node::column(
            (0..MAX_NODES + 100)
                .map(|i| Node::label(Label::new(format!("row {i}"))))
                .collect(),
        );
        let snapshot = snapshot(&tree_of(many));
        assert_eq!(snapshot.nodes.len(), MAX_NODES);
        assert!(snapshot.truncated);

        let long = "é".repeat(MAX_STRING_BYTES); // 2 bytes each
        let snapshot = super::snapshot(&tree_of(Node::label(Label::new(long))));
        let label = &snapshot.nodes[1].label;
        assert!(label.len() <= MAX_STRING_BYTES && label.chars().all(|c| c == 'é'));
        assert_eq!(label.len(), MAX_STRING_BYTES);
        assert!(snapshot.truncated);

        let big = Node::column(
            (0..400)
                .map(|i| Node::label(Label::new(format!("{i}{}", "x".repeat(4000)))))
                .collect(),
        );
        let tree = tree_of(big);
        let snapshot = super::snapshot(&tree);
        assert!(snapshot.truncated);
        assert!(snapshot.nodes.len() < 401);
        let bytes = encode(&tree);
        assert!(bytes.len() <= MAX_SNAPSHOT_BYTES);
        assert_eq!(
            wire::decode(&bytes).unwrap().nodes.len(),
            snapshot.nodes.len()
        );

        let mut deep = Node::label(Label::new("bottom"));
        for _ in 0..100 {
            deep = Node::panel_box(PanelBox::new(deep).with_glass(WidgetGlass::Read));
        }
        let snapshot = super::snapshot(&tree_of(deep));
        assert!(snapshot.truncated);
        assert_eq!(snapshot.nodes.len(), MAX_DEPTH);
        wire::validate(&snapshot).unwrap();
    }

    #[test]
    fn ids_survive_rebuilds() {
        let mut tree = tree_of(controls());
        let first = snapshot(&tree);
        tree.reconcile(controls());
        let second = snapshot(&tree);
        let fresh = snapshot(&tree_of(controls()));
        let ids = |s: &A11ySnapshot| s.nodes.iter().map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(ids(&first), ids(&second));
        assert_eq!(ids(&first), ids(&fresh));
        let mut unique = ids(&first);
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), first.nodes.len());
        assert_eq!(first.generation, second.generation, "nothing changed");

        // Semantics changes move the revision, but hover does not.
        let start = tree.semantic_revision();
        tree.set_hovered(WidgetId::from_str("save"), true);
        assert_eq!(tree.semantic_revision(), start);
        tree.reconcile(Node::label(Label::new("other")));
        assert_ne!(tree.semantic_revision(), start);
    }

    #[test]
    fn perform_returns_the_nodes_own_message() {
        let held = Node::button(
            Button::new("Hold")
                .on_click(Msg::Save)
                .on_long_press(Msg::SaveHeld),
        )
        .key("hold");
        let tree = tree_of(Node::column(vec![controls(), held]));
        let id = |key: &str| WidgetId::from_str(key).0;
        assert_eq!(
            perform(&tree, id("save"), Action::Activate, None),
            Ok(Some(Msg::Save))
        );
        assert_eq!(
            perform(&tree, id("settings"), Action::Activate, None),
            Ok(Some(Msg::Open))
        );
        assert_eq!(
            perform(&tree, id("hold"), Action::LongPress, None),
            Ok(Some(Msg::SaveHeld))
        );
        assert_eq!(
            perform(&tree, id("volume"), Action::SetValue, Some("0.5")),
            Ok(Some(Msg::Volume(0.5)))
        );
        assert_eq!(
            perform(&tree, id("volume"), Action::SetValue, Some("75%")),
            Ok(Some(Msg::Volume(0.75)))
        );
        assert_eq!(perform(&tree, id("save"), Action::Focus, None), Ok(None));
    }

    #[test]
    fn perform_refuses_what_the_node_does_not_allow() {
        let password = TextField::password();
        let notes = TextArea::new(String::new(), 64);
        let tree = tree_of(Node::column(vec![controls(), login(&password, &notes)]));
        let id = |key: &str| WidgetId::from_str(key).0;
        assert_eq!(
            perform(&tree, id("delete"), Action::Activate, None),
            Err(Refusal::Disabled)
        );
        assert_eq!(
            perform(&tree, id("password"), Action::SetValue, Some("guess")),
            Err(Refusal::Secret)
        );
        assert_eq!(
            perform(&tree, id("secret-slider"), Action::SetValue, Some("1")),
            Err(Refusal::Secret)
        );
        assert_eq!(
            perform(&tree, id("unlock"), Action::Activate, None),
            Ok(Some(Msg::Unlock)),
            "secret subtrees still take activation; the compositor gates agents"
        );
        assert_eq!(
            perform(&tree, 0xdead_beef, Action::Activate, None),
            Err(Refusal::Unknown)
        );
        assert_eq!(
            perform(&tree, WINDOW_NODE_ID, Action::Activate, None),
            Err(Refusal::Unknown)
        );
        assert_eq!(
            perform(&tree, id("save"), Action::LongPress, None),
            Err(Refusal::Unsupported)
        );
        assert_eq!(
            perform(&tree, id("save"), Action::SetValue, Some("x")),
            Err(Refusal::Unsupported)
        );
        assert_eq!(
            perform(&tree, id("save"), Action::ScrollIntoView, None),
            Err(Refusal::Unsupported)
        );
        assert_eq!(
            perform(&tree, id("notes"), Action::SetValue, Some("typed")),
            Err(Refusal::Unsupported),
            "no synthetic typing into editors"
        );
        assert_eq!(
            perform(&tree, id("volume"), Action::SetValue, Some("2")),
            Err(Refusal::InvalidValue)
        );
        assert_eq!(
            perform(&tree, id("volume"), Action::SetValue, Some("NaN")),
            Err(Refusal::InvalidValue)
        );
        let long = "1".repeat(MAX_STRING_BYTES + 1);
        assert_eq!(
            perform(&tree, id("volume"), Action::SetValue, Some(&long)),
            Err(Refusal::InvalidValue)
        );
        // A repeated key goes to the first node only; the tree gives the
        // second its own id, so the key never names two nodes.
        let twins = tree_of(Node::column(vec![
            Node::button(Button::new("A").on_click(Msg::Save)).key("twin"),
            Node::button(Button::new("B").on_click(Msg::Open)).key("twin"),
        ]));
        assert_eq!(
            perform(&twins, id("twin"), Action::Activate, None),
            Ok(Some(Msg::Save))
        );
    }

    /// M5: typing into a masked field, or changing anything but structure
    /// inside a secret subtree, never moves the revision, so a subscribed
    /// consumer gets no `changed` per keystroke and the generation stays.
    #[test]
    fn secret_typing_does_not_move_the_revision() {
        // Editors without a layout repaint on every rebuild; one field per
        // tree keeps the other out of the count.
        let field = |editor: &TextField| {
            Node::column(vec![
                Node::label(Label::new("Sign in")),
                editor
                    .node(Msg::Press, Msg::Drag, Msg::Up, Msg::Down)
                    .key("field"),
            ])
        };
        let password = TextField::password();
        let mut tree = tree_of(field(&password));
        let start = tree.semantic_revision();
        for c in ["h", "u", "n", "t", "e", "r", "2"] {
            let _ = password.insert_text(c);
            tree.reconcile(field(&password));
        }
        assert_eq!(tree.semantic_revision(), start, "masked typing moved it");
        assert_eq!(snapshot(&tree).generation, start);
        // Public text still counts.
        let plain = TextField::new(String::new());
        let mut tree = tree_of(field(&plain));
        let start = tree.semantic_revision();
        let _ = plain.insert_text("milk");
        tree.reconcile(field(&plain));
        assert_ne!(tree.semantic_revision(), start);

        // Inside a secret subtree, text does not count but structure does.
        let vault = |code: &str, rows: usize| {
            let mut children = vec![Node::label(Label::new(code))];
            children.extend((0..rows).map(|i| Node::label(Label::new(format!("row {i}")))));
            Node::column(vec![
                Node::label(Label::new("Public")),
                Node::panel_box(PanelBox::new(Node::column(children)))
                    .semantics(Semantics::secret().with_label("Codes")),
            ])
        };
        let mut tree = tree_of(vault("1111", 1));
        let start = tree.semantic_revision();
        tree.reconcile(vault("2222", 1));
        assert_eq!(tree.semantic_revision(), start);
        tree.reconcile(vault("2222", 2));
        assert_ne!(tree.semantic_revision(), start);
    }

    /// M1: an action read from an older generation is refused, so a
    /// positional id that now names another node never runs it.
    #[test]
    fn actions_from_an_old_generation_are_refused() {
        let mut tree = tree_of(controls());
        let generation = snapshot(&tree).generation;
        assert_eq!(generation, tree.semantic_revision());
        let save = WidgetId::from_str("save").0;
        assert!(matches!(
            perform_at(&tree, generation, save, Action::Activate, None),
            Ok(Some(Msg::Save))
        ));
        tree.reconcile(Node::column(vec![
            Node::button(Button::new("Delete everything").on_click(Msg::Unlock)).key("save"),
        ]));
        assert_eq!(
            perform_at(&tree, generation, save, Action::Activate, None),
            Err(Refusal::Stale)
        );
        assert_eq!(
            Refusal::Stale.performed_code(),
            crate::client::protocol::A11Y_PERFORMED_REFUSED
        );
    }
}
