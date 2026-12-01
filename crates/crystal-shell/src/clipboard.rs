//! Windows 11-style Clipboard History popover (`Super+V`).
//!
//! Displays up to 25 recent copied entries received from the compositor
//! over `crystal_shell_v1`: text, copied files, and images (with a
//! thumbnail). Pinned entries stay through Clear all. Clicking an entry (or
//! pressing Enter) puts it on the clipboard, restores focus to the app
//! underneath, and pastes it.

use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle, TextWrap};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Button, Icon, IconButton, Label, Thumbnail, empty_state_with_hint, popover,
};
use std::sync::Arc;

/// Width of the clipboard history popover's glass card.
pub const WIDTH: u32 = 340;
/// Maximum height of the scrollable item list.
const MAX_LIST_HEIGHT: f32 = 340.0;

/// What a history entry holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Text,
    Files,
    Image,
}

impl Kind {
    pub fn from_wire(kind: u32) -> Self {
        match kind {
            1 => Self::Files,
            2 => Self::Image,
            _ => Self::Text,
        }
    }
}

/// Largest thumbnail side accepted from the compositor.
const MAX_THUMB: u32 = 128;

/// A thumbnail from `clipboard_item`'s premultiplied ARGB bytes.
pub fn thumbnail(width: u32, height: u32, bytes: &[u8]) -> Option<Arc<Thumbnail>> {
    if width == 0 || height == 0 || width > MAX_THUMB || height > MAX_THUMB {
        return None;
    }
    if bytes.len() != (width * height * 4) as usize {
        return None;
    }
    let pixels = bytes
        .chunks_exact(4)
        .map(|px| u32::from_le_bytes([px[0], px[1], px[2], px[3]]))
        .collect();
    let image = crystal_renderer::ArgbImage {
        width,
        height,
        pixels,
    };
    Some(Arc::new(Thumbnail::from_image(&image, width, height)))
}

#[derive(Clone, Debug)]
pub struct ClipboardItem {
    pub id: u64,
    pub text: String,
    pub pinned: bool,
    pub kind: Kind,
    pub thumb: Option<Arc<Thumbnail>>,
}

impl PartialEq for ClipboardItem {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.text == other.text
            && self.pinned == other.pinned
            && self.kind == other.kind
    }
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

fn kind_icon(icon: IconName) -> Node<Msg> {
    Node::icon(
        Icon::new(icon)
            .with_size(18.0)
            .with_box_size(28.0)
            .with_color(ColorToken::Text2),
    )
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
    let label = Node::label(
        Label::new(preview_text(&item.text))
            .with_style(TextStyle::body().with_size(13.0).with_wrap(TextWrap::Word))
            .wrap(Some(3)),
    );
    let lead = match (item.kind, &item.thumb) {
        (Kind::Image, Some(thumb)) => Some(thumb.node(8.0).width_px(48.0).height_px(48.0)),
        (Kind::Image, None) => Some(kind_icon(IconName::Image)),
        (Kind::Files, _) => Some(kind_icon(IconName::File)),
        (Kind::Text, _) => None,
    };
    let text = match lead {
        Some(lead) => Node::row(
            Row::new(vec![lead, label.grow(1.0)])
                .with_gap(10.0)
                .with_align(Align::Center),
        ),
        None => label,
    }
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
            Some("Copy text, images, or files with Ctrl+C to see your clipboard history."),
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
