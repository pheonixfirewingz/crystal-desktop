//! What the popup shows: the engine's candidates under the text cursor,
//! or the emoji and symbol picker.

use crate::emoji::{self, Group, Item};
use crate::engine::{Candidates, PageDirection};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::layout::{Align, Column, Grid, PanelBox, PressStyle, Row};
use crystal_ui::text::{TextAlign, TextStyle};
use crystal_ui::theme::WidgetGlass;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Label, SearchField};

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Candidate(usize),
    Page(PageDirection),
    Pick(usize),
    Tab(usize),
}

/// Popup padding and gaps, logical pixels.
const PAD: f32 = 6.0;
const GAP: f32 = 4.0;
const CELL_PAD: f32 = 8.0;

fn card(child: Node<Msg>) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(child)
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_radii(Radii::uniform(12.0))
            .with_padding(Insets::all(PAD)),
    )
    .fill_width()
    .fill_height()
}

fn cell(child: Node<Msg>, selected: bool, msg: Msg) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(child)
            .pressable(PressStyle::Selection)
            .selected(selected)
            .with_radii(Radii::uniform(8.0))
            .with_padding(Insets::all(CELL_PAD)),
    )
    .on_click(msg)
}

/// Candidate text size.
pub fn candidate_style() -> TextStyle {
    TextStyle::body().with_size(16.0)
}

/// Label text size.
pub fn label_style() -> TextStyle {
    TextStyle::caption()
}

/// The candidate strip.
pub fn candidates(list: &Candidates) -> Node<Msg> {
    let mut cells: Vec<Node<Msg>> = Vec::new();
    if list.has_previous {
        cells.push(cell(
            Node::label(Label::new("‹").with_style(candidate_style()).muted()),
            false,
            Msg::Page(PageDirection::Previous),
        ));
    }
    for (index, (label, text)) in list.items.iter().enumerate() {
        let mut parts = Vec::new();
        if !label.is_empty() {
            parts.push(Node::label(
                Label::new(label.clone()).with_style(label_style()).muted(),
            ));
        }
        parts.push(Node::label(
            Label::new(text.clone()).with_style(candidate_style()),
        ));
        cells.push(cell(
            Node::row(Row::new(parts).with_gap(GAP).with_align(Align::Center)),
            list.selected == Some(index),
            Msg::Candidate(index),
        ));
    }
    if list.has_next {
        cells.push(cell(
            Node::label(Label::new("›").with_style(candidate_style()).muted()),
            false,
            Msg::Page(PageDirection::Next),
        ));
    }
    let mut rows = Vec::new();
    if !list.aux.is_empty() {
        rows.push(Node::label(
            Label::new(list.aux.clone())
                .with_style(label_style())
                .secondary(),
        ));
    }
    if !cells.is_empty() {
        rows.push(Node::row(
            Row::new(cells).with_gap(2.0).with_align(Align::Center),
        ));
    }
    card(Node::column(Column::new(rows).with_gap(2.0)))
}

/// The candidate strip's logical size, from text widths `measure` gives.
pub fn candidates_size(
    list: &Candidates,
    mut measure: impl FnMut(&str, TextStyle) -> f32,
) -> (u32, u32) {
    let arrow = measure("‹", candidate_style()) + CELL_PAD * 2.0 + 2.0;
    let mut width = arrow * f32::from(u8::from(list.has_previous) + u8::from(list.has_next));
    for (label, text) in &list.items {
        let label = if label.is_empty() {
            0.0
        } else {
            measure(label, label_style()) + GAP
        };
        width += label + measure(text, candidate_style()) + CELL_PAD * 2.0 + 2.0;
    }
    if !list.aux.is_empty() {
        width = width.max(measure(&list.aux, label_style()));
    }
    let mut height = PAD * 2.0;
    if !list.items.is_empty() {
        height += 22.0 + CELL_PAD * 2.0;
    }
    if !list.aux.is_empty() {
        height += 18.0;
    }
    (
        (width + PAD * 2.0 + 4.0).ceil().clamp(48.0, 1200.0) as u32,
        height.ceil() as u32,
    )
}

/// Picker columns and visible rows.
pub const COLUMNS: usize = 8;
pub const ROWS: usize = 6;
/// The picker's logical size.
pub const PICKER_SIZE: (u32, u32) = (376, 420);

/// What a key or click in the picker did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerAction {
    None,
    Redraw,
    Commit(Item),
    Close,
}

/// The emoji and symbol picker (`Super+.`).
pub struct Picker {
    groups: Vec<Group>,
    recent: Vec<Item>,
    /// The tab shown (0 is recent picks when there are any).
    tab: usize,
    query: String,
    shown: Vec<Item>,
    selected: usize,
    first_row: usize,
    /// No text field is active: the pick is copied to the clipboard.
    pub copies: bool,
}

impl Picker {
    pub fn new() -> Self {
        let groups = emoji::groups();
        let recent = emoji::load_recent(&groups);
        let mut picker = Self {
            groups,
            recent,
            tab: 0,
            query: String::new(),
            shown: Vec::new(),
            selected: 0,
            first_row: 0,
            copies: false,
        };
        picker.refresh();
        picker
    }

    /// (icon, name) of each tab.
    fn tabs(&self) -> Vec<(&'static str, &'static str)> {
        let mut tabs = Vec::new();
        if !self.recent.is_empty() {
            tabs.push(("🕘", "Recently used"));
        }
        tabs.extend(self.groups.iter().map(|group| (group.icon, group.name)));
        tabs
    }

    fn refresh(&mut self) {
        self.shown = if !self.query.trim().is_empty() {
            emoji::search(&self.groups, &self.query)
        } else if !self.recent.is_empty() && self.tab == 0 {
            self.recent.clone()
        } else {
            let index = self.tab - usize::from(!self.recent.is_empty());
            self.groups
                .get(index)
                .map(|group| group.items.clone())
                .unwrap_or_default()
        };
        self.selected = 0;
        self.first_row = 0;
    }

    pub fn selected_item(&self) -> Option<Item> {
        self.shown.get(self.selected).copied()
    }

    fn select(&mut self, index: usize) {
        if self.shown.is_empty() {
            return;
        }
        self.selected = index.min(self.shown.len() - 1);
        let row = self.selected / COLUMNS;
        if row < self.first_row {
            self.first_row = row;
        } else if row >= self.first_row + ROWS {
            self.first_row = row + 1 - ROWS;
        }
    }

    fn set_tab(&mut self, tab: usize) {
        self.tab = tab % self.tabs().len().max(1);
        self.query.clear();
        self.refresh();
    }

    /// Scrolls by `rows` (negative: up).
    pub fn scroll(&mut self, rows: i32) {
        let last_row = self.shown.len().div_ceil(COLUMNS).saturating_sub(ROWS);
        self.first_row =
            (self.first_row as i64 + i64::from(rows)).clamp(0, last_row as i64) as usize;
        let row = self.selected / COLUMNS;
        if row < self.first_row || row >= self.first_row + ROWS {
            self.selected = (self.first_row * COLUMNS).min(self.shown.len().saturating_sub(1));
        }
    }

    /// A key typed into the picker: `keysym`, and the `text` it types.
    pub fn key(&mut self, keysym: u32, text: Option<&str>, shift: bool) -> PickerAction {
        match keysym {
            // Escape
            0xff1b => PickerAction::Close,
            // Return, KP_Enter
            0xff0d | 0xff8d => self
                .selected_item()
                .map_or(PickerAction::None, PickerAction::Commit),
            // Left, Right, Up, Down
            0xff51 => self.moved(self.selected.saturating_sub(1)),
            0xff53 => self.moved(self.selected + 1),
            0xff52 => self.moved(self.selected.saturating_sub(COLUMNS)),
            0xff54 => self.moved(self.selected + COLUMNS),
            // Page_Up, Page_Down
            0xff55 => self.moved(self.selected.saturating_sub(COLUMNS * ROWS)),
            0xff56 => self.moved(self.selected + COLUMNS * ROWS),
            // Home, End
            0xff50 => self.moved(0),
            0xff57 => self.moved(self.shown.len().saturating_sub(1)),
            // Tab, ISO_Left_Tab
            0xff09 | 0xfe20 => {
                let count = self.tabs().len().max(1);
                let next = if shift || keysym == 0xfe20 {
                    (self.tab + count - 1) % count
                } else {
                    self.tab + 1
                };
                self.set_tab(next);
                PickerAction::Redraw
            }
            // BackSpace
            0xff08 => {
                if self.query.pop().is_some() {
                    self.refresh();
                    PickerAction::Redraw
                } else {
                    PickerAction::None
                }
            }
            _ => match text {
                Some(text) if !text.is_empty() && self.query.len() < 64 => {
                    self.query.push_str(text);
                    self.refresh();
                    PickerAction::Redraw
                }
                _ => PickerAction::None,
            },
        }
    }

    fn moved(&mut self, index: usize) -> PickerAction {
        let before = (self.selected, self.first_row);
        self.select(index);
        if (self.selected, self.first_row) == before {
            PickerAction::None
        } else {
            PickerAction::Redraw
        }
    }

    pub fn click(&mut self, msg: &Msg) -> PickerAction {
        match *msg {
            Msg::Pick(index) => {
                self.select(index);
                self.selected_item()
                    .map_or(PickerAction::None, PickerAction::Commit)
            }
            Msg::Tab(tab) => {
                self.set_tab(tab);
                PickerAction::Redraw
            }
            _ => PickerAction::None,
        }
    }

    /// Records a pick in the recent list.
    pub fn remember(&mut self, item: Item) {
        emoji::remember(&mut self.recent, item);
    }

    pub fn view(&self) -> Node<Msg> {
        let searching = !self.query.trim().is_empty();
        let search = Node::search_field(
            SearchField::new(self.query.clone(), "Search emoji and symbols").focused(true),
        )
        .fill_width();
        let tabs = Node::row(
            Row::new(
                self.tabs()
                    .into_iter()
                    .enumerate()
                    .map(|(index, (icon, _))| {
                        Node::panel_box(
                            PanelBox::new(Node::label(
                                Label::new(icon).with_style(TextStyle::body().with_size(15.0)),
                            ))
                            .pressable(PressStyle::Selection)
                            .selected(!searching && index == self.tab)
                            .with_radii(Radii::uniform(8.0))
                            .with_padding(Insets::all(5.0)),
                        )
                        .on_click(Msg::Tab(index))
                    })
                    .collect(),
            )
            .with_gap(1.0),
        );
        let start = self.first_row * COLUMNS;
        let end = (start + COLUMNS * ROWS).min(self.shown.len());
        let cells: Vec<Node<Msg>> = (start..end)
            .map(|index| {
                cell(
                    Node::label(
                        Label::new(self.shown[index].text)
                            .with_style(TextStyle::body().with_size(22.0))
                            .align(TextAlign::Center),
                    )
                    .fill_width(),
                    index == self.selected,
                    Msg::Pick(index),
                )
            })
            .collect();
        let body = if cells.is_empty() {
            Node::label(
                Label::new(if searching {
                    "Nothing matches"
                } else {
                    "Nothing here yet"
                })
                .muted(),
            )
        } else {
            Node::grid(Grid::fixed(COLUMNS, cells)).fill_width()
        };
        let title = self
            .selected_item()
            .map(|item| item.name.to_owned())
            .unwrap_or_default();
        let heading = if searching {
            format!("{} found", self.shown.len())
        } else {
            self.tabs()
                .get(self.tab)
                .map(|(_, name)| (*name).to_owned())
                .unwrap_or_default()
        };
        let heading = match (title.is_empty(), self.copies) {
            (true, false) => heading,
            (true, true) => format!("{heading} · Enter copies"),
            (false, false) => format!("{heading} · {title}"),
            (false, true) => format!("{title} · Enter copies"),
        };
        card(Node::column(
            Column::new(vec![
                search,
                tabs,
                Node::label(
                    Label::new(heading)
                        .with_style(label_style())
                        .secondary()
                        .ellipsis(true),
                )
                .fill_width(),
                body,
            ])
            .with_gap(6.0),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_searches_and_enter_picks() {
        let mut picker = Picker::new();
        for text in ["t", "h", "u", "m", "b"] {
            assert_eq!(picker.key(0, Some(text), false), PickerAction::Redraw);
        }
        let PickerAction::Commit(item) = picker.key(0xff0d, None, false) else {
            panic!("no pick")
        };
        assert_eq!(item.text, "👍");
        assert_eq!(picker.key(0xff08, None, false), PickerAction::Redraw);
        assert_eq!(picker.query, "thum");
        assert_eq!(picker.key(0xff1b, None, false), PickerAction::Close);
    }

    #[test]
    fn arrows_move_and_scroll_the_grid() {
        let mut picker = Picker::new();
        picker.recent.clear();
        picker.set_tab(0);
        assert_eq!(picker.key(0xff53, None, false), PickerAction::Redraw);
        assert_eq!(picker.selected, 1);
        assert_eq!(picker.key(0xff51, None, false), PickerAction::Redraw);
        assert_eq!(picker.key(0xff51, None, false), PickerAction::None);
        for _ in 0..ROWS {
            picker.key(0xff54, None, false);
        }
        assert_eq!(picker.selected, COLUMNS * ROWS);
        assert_eq!(picker.first_row, 1);
        picker.scroll(-5);
        assert_eq!(picker.first_row, 0);
        assert!(picker.selected < COLUMNS * ROWS);
    }

    #[test]
    fn tabs_cycle_through_the_groups() {
        let mut picker = Picker::new();
        picker.recent.clear();
        picker.set_tab(0);
        let count = picker.tabs().len();
        assert_eq!(picker.key(0xfe20, None, true), PickerAction::Redraw);
        assert_eq!(picker.tab, count - 1);
        assert_eq!(picker.shown[0].text, "—");
        assert_eq!(picker.click(&Msg::Tab(2)), PickerAction::Redraw);
        assert_eq!(picker.tab, 2);
        let PickerAction::Commit(item) = picker.click(&Msg::Pick(3)) else {
            panic!("no pick")
        };
        assert_eq!(Some(item), picker.selected_item());
    }

    #[test]
    fn candidate_strips_fit_their_text() {
        let list = Candidates {
            items: vec![("1".into(), "日本".into()), ("2".into(), "二本".into())],
            selected: Some(0),
            aux: "nihon".into(),
            has_previous: false,
            has_next: true,
        };
        let (width, height) = candidates_size(&list, |text, _| text.chars().count() as f32 * 10.0);
        assert!(width > 100, "{width}");
        assert!(height > 50, "{height}");
        let empty = Candidates::default();
        assert_eq!(candidates_size(&empty, |_, _| 0.0), (48, 12));
    }
}
