//! Windows 11-style Clipboard History popover (`Super+V`).
//!
//! Displays up to 25 recent copied text entries received from the compositor
//! over `crystal_shell_v1`. Clicking an entry (or pressing Enter) puts it on
//! the clipboard, restores focus to the app underneath, and pastes it.

use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle, TextWrap};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Icon, IconButton, Label, empty_state_with_hint, popover};

/// Width of the clipboard history popover's glass card.
pub const WIDTH: u32 = 340;
/// Maximum height of the scrollable item list.
const MAX_LIST_HEIGHT: f32 = 340.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardItem {
    pub id: u64,
    pub text: String,
    pub pinned: bool,
}

#[derive(Debug, Default)]
pub struct ClipboardState {
    pub items: Vec<ClipboardItem>,
    pub selected: usize,
}

impl ClipboardState {
    pub fn open(&mut self) {
        self.selected = 0;
        self.clamp_selection();
    }

    pub fn clamp_selection(&mut self) {
        if self.items.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.items.len() {
            self.selected = self.items.len() - 1;
        }
    }

    pub fn selected_item(&self) -> Option<&ClipboardItem> {
        self.items.get(self.selected)
    }

    pub fn has_unpinned(&self) -> bool {
        self.items.iter().any(|item| !item.pinned)
    }
}

fn preview_text(raw: &str) -> String {
    let trimmed = raw.trim();
    let source = if trimmed.is_empty() { raw } else { trimmed };
    let mut out = String::new();
    let mut count = 0usize;
    for ch in source.chars() {
        if count >= 180 {
            out.push('…');
            break;
        }
        if ch == '\r' {
            continue;
        }
        out.push(if ch == '\t' { ' ' } else { ch });
        count += 1;
    }
    out
}

fn item_card(item: &ClipboardItem, selected: bool) -> Node<Msg> {
    let pin_label = if item.pinned { "Unpin" } else { "Pin" };
    let mut pin = IconButton::new(IconName::Star, pin_label).with_size(28.0);
    if item.pinned {
        pin = pin.active(true);
    }
    let actions = Node::row(
        Row::new(vec![
            Node::icon_button(pin).on_click(Msg::ClipboardPin(item.id, !item.pinned)),
            Node::icon_button(IconButton::new(IconName::TrashCan, "Delete").with_size(28.0))
                .on_click(Msg::ClipboardDelete(item.id)),
        ])
        .with_gap(2.0)
        .with_align(Align::Center),
    );
    let text = Node::label(
        Label::new(preview_text(&item.text))
            .with_style(TextStyle::body().with_size(13.0).with_wrap(TextWrap::Word))
            .wrap(Some(3)),
    )
    .grow(1.0);
    Node::panel_box(
        PanelBox::new(
            Node::row(
                Row::new(vec![text, actions])
                    .with_gap(8.0)
                    .with_align(Align::Start),
            )
            .fill_width(),
        )
        .with_background(ColorToken::WindowPanel)
        .with_border(if selected {
            ColorToken::Accent
        } else {
            ColorToken::Edge
        })
        .with_padding(Insets::new(10.0, 10.0, 10.0, 12.0))
        .with_radii(Radii::uniform(12.0))
        .pressable(PressStyle::Selection)
        .selected(selected),
    )
    .key(format!("clip-{}", item.id))
    .fill_width()
    .on_click(Msg::ClipboardPaste(item.id))
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let state = &shell.clipboard;
    let count_text = if state.items.is_empty() {
        String::new()
    } else {
        format!("({})", state.items.len())
    };
    let mut header_children = vec![
        Node::icon(
            Icon::new(IconName::Paste)
                .with_size(15.0)
                .with_box_size(18.0)
                .with_color(ColorToken::Accent),
        ),
        Node::label(
            Label::new("Clipboard").with_style(
                TextStyle::body()
                    .with_size(15.0)
                    .with_weight(FontWeight::Semibold),
            ),
        ),
    ];
    if !count_text.is_empty() {
        header_children.push(
            Node::label(
                Label::new(count_text)
                    .secondary()
                    .with_style(TextStyle::caption().with_size(12.0).with_tabular(true)),
            )
            .grow(1.0),
        );
    } else {
        header_children.push(Node::column(Column::new(Vec::new())).grow(1.0));
    }
    let clear = if state.has_unpinned() {
        Button::new("Clear all").on_click(Msg::ClipboardClear)
    } else {
        Button::new("Clear all").disabled(true)
    };
    header_children.push(Node::button(clear));

    let header = Node::row(
        Row::new(header_children)
            .with_gap(8.0)
            .with_align(Align::Center),
    )
    .fill_width();

    let body = if state.items.is_empty() {
        empty_state_with_hint(
            IconName::Paste,
            "Nothing here",
            Some("Copy text with Ctrl+C to see your clipboard history."),
        )
    } else {
        let cards: Vec<_> = state
            .items
            .iter()
            .enumerate()
            .map(|(idx, item)| item_card(item, idx == state.selected))
            .collect();
        let list = Node::column(Column::new(cards).with_gap(8.0)).fill_width();
        let mut scroll = Node::scroll(Scroll::vertical(list)).fill_width();
        scroll.layout.max_height = Some(MAX_LIST_HEIGHT);
        scroll
    };

    let footer = Node::label(
        Label::new("Click or press Enter to paste · Esc to close")
            .secondary()
            .with_style(TextStyle::caption().with_size(11.5)),
    );

    let content = Node::column(Column::new(vec![header, body, footer]).with_gap(12.0)).fill_width();

    Node::column(Column::new(vec![popover(content, 14.0).fill_width()]))
        .padding(Insets::new(
            SHADOW_TOP as f32,
            SHADOW_SIDE as f32,
            SHADOW_BOTTOM as f32,
            SHADOW_SIDE as f32,
        ))
        .fill_width()
}
