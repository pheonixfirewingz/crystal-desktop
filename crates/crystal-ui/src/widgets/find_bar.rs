//! The inline find bar (Beryl, Onyx): a query field, the `n / m` match
//! count, previous, next and close buttons, and an optional replace row.
//!
//! [`FindBar`] holds the fields, the app's matches (any type: byte ranges,
//! terminal cells), and which one is active. The app finds the matches
//! and decides which one a new query starts on; the bar steps through
//! them, draws itself, and maps the bar's keys.

use crate::UpdateCx;
use crate::a11y::{Role, Semantics};
use crate::event::{Key, KeyEvent};
use crate::geom::Insets;
use crate::icon::IconName;
use crate::layout::{Align, Column, PanelBox, Row};
use crate::text::{TextAlign, TextStyle};
use crate::theme::{ColorToken, WidgetGlass};
use crate::tree::Node;
use crate::widgets::{
    Button, Chip, EditResult, EditorPointer, FieldBox, IconButton, Label, TextField,
};

const ROW_HEIGHT: f32 = 32.0;
const PADDING_Y: f32 = 6.0;
const GAP: f32 = 6.0;
const BUTTON: f32 = 28.0;

/// One of the bar's two fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindField {
    Query,
    Replace,
}

/// What a key typed into the bar asks for ([`FindBar::key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindKey {
    /// Enter in the query.
    Next,
    /// Shift+Enter in the query.
    Previous,
    /// Escape.
    Close,
    /// Enter in the replace field.
    Replace,
    /// Tab between the fields while the replace row shows.
    Focus(FindField),
    /// Any other key, given to the focused field. When `changed` is set on
    /// the query, the app finds the matches again.
    Edit(EditResult),
}

/// Messages from the bar's query row.
#[derive(Clone, Debug)]
pub struct FindMsgs<Msg> {
    pub query: fn(EditorPointer) -> Msg,
    pub previous: Msg,
    pub next: Msg,
    pub close: Msg,
}

/// Messages from the replace toggle and the replace row.
#[derive(Clone, Debug)]
pub struct ReplaceMsgs<Msg> {
    pub field: fn(EditorPointer) -> Msg,
    pub toggle: Msg,
    pub replace: Msg,
    pub replace_all: Msg,
}

/// Find (and replace) state for one bar.
#[derive(Debug)]
pub struct FindBar<M> {
    query: TextField,
    replace: TextField,
    replace_shown: bool,
    case_sensitive: bool,
    matches: Vec<M>,
    active: Option<usize>,
}

impl<M> FindBar<M> {
    /// A bar searching for `query` (often the selection), with the replace
    /// row shown or not.
    pub fn new(query: String, replace_shown: bool) -> Self {
        Self {
            query: TextField::new(query),
            replace: TextField::new(String::new()),
            replace_shown,
            case_sensitive: false,
            matches: Vec::new(),
            active: None,
        }
    }

    pub fn query(&self) -> &TextField {
        &self.query
    }

    pub fn replacement(&self) -> &TextField {
        &self.replace
    }

    pub fn field(&self, field: FindField) -> &TextField {
        match field {
            FindField::Query => &self.query,
            FindField::Replace => &self.replace,
        }
    }

    pub fn query_text(&self) -> String {
        self.query.with_text(str::to_owned)
    }

    /// Replaces the query with `text`, keeping the field (and its focus).
    pub fn set_query(&self, text: &str) {
        let len = self.query.with_text(str::len);
        self.query.set_selection(0, len);
        self.query.insert_text(text);
    }

    pub fn replace_shown(&self) -> bool {
        self.replace_shown
    }

    pub fn set_replace_shown(&mut self, shown: bool) {
        self.replace_shown = shown;
    }

    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    pub fn toggle_case(&mut self) {
        self.case_sensitive = !self.case_sensitive;
    }

    pub fn matches(&self) -> &[M] {
        &self.matches
    }

    pub fn active(&self) -> Option<usize> {
        self.active
    }

    pub fn active_match(&self) -> Option<&M> {
        self.matches.get(self.active?)
    }

    /// Takes newly found matches, with `active` clamped to them.
    pub fn set_matches(&mut self, matches: Vec<M>, active: Option<usize>) {
        self.active = matches
            .len()
            .checked_sub(1)
            .and_then(|last| active.map(|index| index.min(last)));
        self.matches = matches;
    }

    /// Moves to the next (or previous) match, wrapping around, and returns
    /// it. `None` without matches.
    pub fn step(&mut self, forward: bool) -> Option<&M> {
        let len = self.matches.len();
        if len == 0 {
            return None;
        }
        let next = match self.active {
            Some(index) if forward => (index + 1) % len,
            Some(index) => (index + len - 1) % len,
            None => 0,
        };
        self.active = Some(next);
        self.matches.get(next)
    }

    /// `n / m`, or nothing while the query is empty.
    pub fn count_text(&self) -> String {
        if self.query.with_text(str::is_empty) {
            String::new()
        } else if self.matches.is_empty() {
            "0 / 0".to_owned()
        } else {
            let current = self.active.map_or(1, |index| index + 1);
            format!("{current} / {}", self.matches.len())
        }
    }

    /// Logical height of the bar as drawn now.
    pub fn bar_height(&self) -> f32 {
        let rows = if self.replace_shown { 2.0 } else { 1.0 };
        rows * ROW_HEIGHT + (rows - 1.0) * GAP + PADDING_Y * 2.0
    }

    /// Maps a key typed while `focus` has the keyboard.
    pub fn key(&self, key: &KeyEvent, focus: FindField, cx: &mut UpdateCx) -> FindKey {
        let mods = key.modifiers;
        if key.pressed && !mods.ctrl && !mods.alt && !mods.super_key {
            match (key.key, focus) {
                (Key::Escape, _) => return FindKey::Close,
                (Key::Enter, FindField::Query) if mods.shift => return FindKey::Previous,
                (Key::Enter, FindField::Query) => return FindKey::Next,
                (Key::Enter, FindField::Replace) => return FindKey::Replace,
                (Key::Tab, FindField::Query) if self.replace_shown => {
                    return FindKey::Focus(FindField::Replace);
                }
                (Key::Tab, FindField::Replace) => return FindKey::Focus(FindField::Query),
                _ => {}
            }
        }
        FindKey::Edit(self.field(focus).key(key, cx))
    }

    /// The bar's view, set up with the builder methods on [`FindView`].
    pub fn view<Msg: Clone>(&self, msgs: FindMsgs<Msg>) -> FindView<'_, M, Msg> {
        FindView {
            bar: self,
            msgs,
            replace: None,
            case: None,
            focus: None,
            placeholder: "Find…",
            compact: false,
            inline: false,
        }
    }
}

/// Builds a [`FindBar`]'s node.
pub struct FindView<'a, M, Msg> {
    bar: &'a FindBar<M>,
    msgs: FindMsgs<Msg>,
    replace: Option<ReplaceMsgs<Msg>>,
    case: Option<Msg>,
    focus: Option<FindField>,
    placeholder: &'a str,
    compact: bool,
    inline: bool,
}

impl<'a, M, Msg: Clone> FindView<'a, M, Msg> {
    /// The field with the keyboard, drawn with the accent border.
    pub fn focus(mut self, focus: Option<FindField>) -> Self {
        self.focus = focus;
        self
    }

    pub fn placeholder(mut self, text: &'a str) -> Self {
        self.placeholder = text;
        self
    }

    /// Adds the "Aa" match-case chip.
    pub fn case_toggle(mut self, msg: Msg) -> Self {
        self.case = Some(msg);
        self
    }

    /// Adds the replace toggle, and the replace row while it is shown.
    pub fn replace(mut self, msgs: ReplaceMsgs<Msg>) -> Self {
        self.replace = Some(msgs);
        self
    }

    /// Shorter labels for a phone.
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// Draws on the window's own glass with a hover fill instead of a
    /// panel layer (Onyx's single terminal layer).
    pub fn inline(mut self, inline: bool) -> Self {
        self.inline = inline;
        self
    }

    pub fn node(self) -> Node<Msg> {
        let bar = self.bar;
        let has_matches = !bar.matches.is_empty();
        let field = |which: FindField, pointer: fn(EditorPointer) -> Msg, placeholder: &str| {
            let editor = bar.field(which);
            FieldBox::new(editor.node_with(pointer))
                .focused(self.focus == Some(which))
                .placeholder(editor, placeholder)
                .height(ROW_HEIGHT)
                .node()
                .grow(1.0)
        };
        let button = |icon: IconName, label: &str, active: bool, disabled: bool, msg: Msg| {
            Node::icon_button(
                IconButton::new(icon, label)
                    .with_size(BUTTON)
                    .active(active)
                    .disabled(disabled)
                    .on_click(msg),
            )
        };

        let mut query_row = vec![
            Node::icon(
                crate::widgets::Icon::new(IconName::MagnifyingGlass)
                    .with_size(13.0)
                    .with_box_size(16.0)
                    .with_color(ColorToken::Accent),
            ),
            field(FindField::Query, self.msgs.query, self.placeholder),
        ];
        let count = bar.count_text();
        if !count.is_empty() {
            query_row.push(Node::label(
                Label::new(count).secondary().with_style(
                    TextStyle::caption()
                        .with_tabular(true)
                        .with_align(TextAlign::End),
                ),
            ));
        }
        if let Some(msg) = self.case {
            query_row.push(Node::chip(
                Chip::new("Aa").selected(bar.case_sensitive).on_click(msg),
            ));
        }
        query_row.push(button(
            IconName::ChevronLeft,
            "Previous match",
            false,
            !has_matches,
            self.msgs.previous,
        ));
        query_row.push(button(
            IconName::ChevronRight,
            "Next match",
            false,
            !has_matches,
            self.msgs.next,
        ));
        if let Some(replace) = &self.replace {
            query_row.push(button(
                IconName::PenToSquare,
                "Toggle replace",
                bar.replace_shown,
                false,
                replace.toggle.clone(),
            ));
        }
        query_row.push(button(
            IconName::Xmark,
            "Close find",
            false,
            false,
            self.msgs.close,
        ));

        let row = |children| {
            Row::new(children)
                .with_gap(GAP)
                .with_align(Align::Center)
                .node()
                .fill_width()
                .height_px(ROW_HEIGHT)
        };
        let mut rows = vec![row(query_row)];
        if let Some(replace) = self.replace.filter(|_| bar.replace_shown) {
            rows.push(row(vec![
                field(FindField::Replace, replace.field, "Replace with…"),
                Node::button(
                    Button::new("Replace")
                        .disabled(!has_matches)
                        .on_click(replace.replace),
                ),
                Node::button(
                    Button::new(if self.compact { "All" } else { "Replace all" })
                        .disabled(!has_matches)
                        .on_click(replace.replace_all),
                ),
            ]));
        }

        let panel = PanelBox::new(Column::new(rows).with_gap(GAP).node().fill_width())
            .with_padding(Insets::xy(10.0, PADDING_Y));
        let panel = if self.inline {
            panel.with_background(ColorToken::Hover)
        } else {
            panel.with_glass(WidgetGlass::Panel)
        };
        Node::panel_box(panel)
            .fill_width()
            .height_px(bar.bar_height())
            .key("find_bar")
            .semantics(Semantics::role(Role::Group).with_label("Find"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SurfaceId;
    use crate::event::Modifiers;

    #[test]
    fn steps_wrap_count_reads_n_of_m_and_keys_map_to_actions() {
        let mut bar = FindBar::<u32>::new(String::new(), false);
        assert_eq!(bar.count_text(), "");
        assert_eq!(bar.step(true), None);
        bar.set_query("ab");
        assert_eq!(bar.query_text(), "ab");
        assert_eq!(bar.count_text(), "0 / 0");

        bar.set_matches(vec![10, 20, 30], Some(9));
        assert_eq!((bar.active(), bar.count_text()), (Some(2), "3 / 3".into()));
        assert_eq!(bar.step(true), Some(&10));
        assert_eq!(bar.step(false), Some(&30));
        bar.set_matches(Vec::new(), Some(0));
        assert_eq!(bar.active(), None);

        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let key = |code, shift| {
            KeyEvent::new(
                code,
                true,
                Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            )
        };
        let (enter, escape, tab) = (28, 1, 15);
        assert_eq!(
            bar.key(&key(enter, false), FindField::Query, &mut cx),
            FindKey::Next
        );
        assert_eq!(
            bar.key(&key(enter, true), FindField::Query, &mut cx),
            FindKey::Previous
        );
        assert_eq!(
            bar.key(&key(escape, false), FindField::Query, &mut cx),
            FindKey::Close
        );
        // Tab moves to the replace field only while it shows.
        assert!(matches!(
            bar.key(&key(tab, false), FindField::Query, &mut cx),
            FindKey::Edit(_)
        ));
        bar.set_replace_shown(true);
        assert_eq!(
            bar.key(&key(tab, false), FindField::Query, &mut cx),
            FindKey::Focus(FindField::Replace)
        );
        assert_eq!(
            bar.key(&key(enter, false), FindField::Replace, &mut cx),
            FindKey::Replace
        );
        let mut typed = key(30, false);
        typed.text = Some('a');
        assert_eq!(
            bar.key(&typed, FindField::Replace, &mut cx),
            FindKey::Edit(EditResult {
                redraw: true,
                changed: true
            })
        );
        assert_eq!(bar.replacement().with_text(str::to_owned), "a");
        assert_eq!(bar.bar_height(), 2.0 * ROW_HEIGHT + GAP + 2.0 * PADDING_Y);
    }
}
