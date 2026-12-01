//! Opal's window: a toolbar over the picture, the picture alone in
//! fullscreen, and the file chooser over both.

use crate::{Message, Opal, folder};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, PanelBox, Row, Stack};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Divider, IconButton, Label, empty_state, empty_state_with_hint};
use crystal_ui::{Breakpoint, ViewCx};

/// The toolbar's height; the picture gets the rest of the window.
pub fn toolbar_height(breakpoint: Breakpoint) -> f32 {
    if breakpoint.is_compact() { 44.0 } else { 40.0 }
}

fn tool(icon: IconName, label: &str, size: f32, enabled: bool, msg: Message) -> Node<Message> {
    Node::icon_button(
        IconButton::new(icon, label)
            .with_size(size)
            .disabled(!enabled)
            .on_click(msg),
    )
}

impl Opal {
    pub fn build_view(&self, cx: &mut ViewCx<'_, Message>) -> Node<Message> {
        // The picture sits on the reading layer: a calm, nearly solid
        // adaptive backdrop, under the window's frost.
        let body = self.body().fill_width().grow(1.0).glass(WidgetGlass::Read);
        let main = if self.fullscreen {
            Node::column(Column::new(vec![body]))
        } else {
            Node::column(Column::new(vec![
                self.toolbar(cx.breakpoint()),
                Node::divider(Divider::horizontal()).fill_width(),
                body,
            ]))
        }
        .fill_width()
        .fill_height();
        let main = if self.drag_over {
            Node::panel_box(
                PanelBox::new(main)
                    .with_radii(Radii::ZERO)
                    .with_border(ColorToken::Accent),
            )
            .fill_width()
            .fill_height()
        } else {
            main
        };
        let Some(chooser) = &self.chooser else {
            return main;
        };
        Node::stack(
            Stack::new(vec![main, chooser.view(cx.viewport(), cx.breakpoint())])
                .with_align(Align::Stretch, Align::Stretch),
        )
        .fill_width()
        .fill_height()
    }

    /// "3 of 12 · 4032 × 3024 · JPEG".
    pub fn info(&self) -> String {
        let mut parts = Vec::new();
        if self.entries.len() > 1 {
            parts.push(format!("{} of {}", self.index + 1, self.entries.len()));
        }
        if let Some(shown) = &self.shown {
            let (width, height) = match shown.vector_size {
                Some((width, height)) => (width.round() as u32, height.round() as u32),
                None => {
                    let (w, h) = shown.view.shown_size();
                    (w as u32, h as u32)
                }
            };
            parts.push(format!("{width} × {height}"));
            parts.push(shown.format.name().to_owned());
            if let Some(playback) = &shown.playback {
                parts.push(format!("{} frames", playback.len()));
            }
        }
        parts.join(" · ")
    }

    fn toolbar(&self, breakpoint: Breakpoint) -> Node<Message> {
        let compact = breakpoint.is_compact();
        let size = if compact { 36.0 } else { 30.0 };
        let has_picture = self.shown.is_some();
        let can_step = self.entries.len() > 1;
        let name = self
            .loading
            .as_ref()
            .or(self.shown.as_ref().map(|shown| &shown.path))
            .map(|path| folder::display_name(path))
            .unwrap_or_default();

        let mut items = vec![
            tool(IconName::Folder, "Open picture", size, true, Message::Open),
            tool(
                IconName::ChevronLeft,
                "Previous picture",
                size,
                can_step,
                Message::Previous,
            ),
            tool(
                IconName::ChevronRight,
                "Next picture",
                size,
                can_step,
                Message::Next,
            ),
        ];
        let mut title = vec![
            Node::label(
                Label::new(name)
                    .with_style(TextStyle::body().with_size(13.0))
                    .ellipsis(true),
            )
            .fill_width(),
        ];
        let info = self.info();
        if !compact && !info.is_empty() {
            title.push(
                Node::label(
                    Label::new(info)
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.0))
                        .ellipsis(true),
                )
                .fill_width(),
            );
        }
        items.push(
            Node::column(Column::new(title).with_gap(1.0))
                .padding(Insets::xy(6.0, 0.0))
                .grow(1.0),
        );
        if !compact {
            items.push(tool(
                IconName::Minus,
                "Zoom out",
                size,
                has_picture,
                Message::ZoomOut,
            ));
            let percent = self
                .zoom_percent()
                .map_or_else(|| "–".to_owned(), |p| format!("{p}%"));
            items.push(
                Node::button(
                    Button::new(percent)
                        .ghost()
                        .disabled(!has_picture)
                        .on_click(Message::ToggleActualSize),
                )
                .width_px(64.0),
            );
            items.push(tool(
                IconName::Plus,
                "Zoom in",
                size,
                has_picture,
                Message::ZoomIn,
            ));
            items.push(tool(
                IconName::RotateLeft,
                "Rotate left",
                size,
                has_picture,
                Message::RotateLeft,
            ));
        }
        items.push(tool(
            IconName::RotateRight,
            "Rotate right",
            size,
            has_picture,
            Message::RotateRight,
        ));
        if !compact {
            items.push(tool(
                IconName::Copy,
                "Copy picture",
                size,
                has_picture,
                Message::Copy,
            ));
        }
        if let Some(playback) = self.shown.as_ref().and_then(|s| s.playback.as_ref()) {
            let (icon, label) = if playback.playing {
                (IconName::Pause, "Pause animation")
            } else {
                (IconName::Play, "Play animation")
            };
            items.push(tool(icon, label, size, true, Message::TogglePlay));
        }
        items.push(tool(
            IconName::Expand,
            "Fullscreen",
            size,
            true,
            Message::ToggleFullscreen,
        ));
        Node::panel_box(
            PanelBox::new(
                Node::row(Row::new(items).with_gap(2.0).with_align(Align::Center))
                    .fill_width()
                    .fill_height(),
            )
            .with_padding(Insets::xy(6.0, 0.0))
            .with_glass(WidgetGlass::Panel),
        )
        .fill_width()
        .height_px(toolbar_height(breakpoint))
    }

    fn body(&self) -> Node<Message> {
        if let Some(shown) = &self.shown {
            return shown
                .view
                .node()
                .on_pointer_down(Message::PointerDown)
                .on_pointer_drag(Message::PointerDrag)
                .on_pointer_up(Message::PointerUp)
                .on_scroll_at(Message::WheelUp, Message::WheelDown)
                .on_double_click(Message::DoubleClick)
                .on_swipe(Message::Swipe)
                .fill_height();
        }
        let content = if self.loading.is_some() {
            Node::label(Label::new("Opening…").secondary())
        } else if let Some(error) = &self.error {
            Node::column(
                Column::new(vec![
                    empty_state(IconName::Image, error),
                    Node::button(Button::new("Open another picture").on_click(Message::Open)),
                ])
                .with_gap(12.0)
                .with_align(Align::Center),
            )
        } else {
            Node::column(
                Column::new(vec![
                    empty_state_with_hint(
                        IconName::Image,
                        "No picture open",
                        Some("Open a picture, or drop one here."),
                    ),
                    Node::button(
                        Button::new("Open picture…")
                            .primary()
                            .on_click(Message::Open),
                    ),
                ])
                .with_gap(12.0)
                .with_align(Align::Center),
            )
        };
        Node::stack(Stack::new(vec![content]).with_align(Align::Center, Align::Center))
            .fill_width()
            .fill_height()
    }
}
