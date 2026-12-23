//! Shared overlay chrome and deadline-driven navigation.

use crate::anim::{MotionPolicy, Tween};
use crate::event::{Breakpoint, Key};
use crate::geom::{Insets, Point, Radii, Size};
use crate::icon::IconName;
use crate::layout::{Align, Column, Justify, PanelBox, Row, Scroll, Stack};
use crate::text::{FontWeight, TextAlign, TextStyle};
use crate::theme::{ColorToken, WidgetGlass};
use crate::tree::Node;
use crate::widgets::menu::{control, glyph, header, text};
use crate::widgets::{Button, Divider, IconButton, Label};
use std::time::{Duration, Instant};

pub(super) fn glass<M>(child: Node<M>, radius: f32, padding: Insets) -> Node<M> {
    Node::panel_box(
        PanelBox::new(child)
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_radii(Radii::uniform(radius))
            .with_padding(padding),
    )
}

pub(super) fn placed<M>(node: Node<M>, x: f32, y: f32) -> Node<M> {
    node.stack_position(Point::new(x, y))
}

pub(super) fn scrim<M>(opacity: f32, close: M) -> Node<M> {
    Node::panel_box(
        PanelBox::new(Node::column(Column::new(Vec::new())))
            .with_background(ColorToken::Scrim((opacity * 255.0).round() as u8)),
    )
    .fill_width()
    .fill_height()
    .on_click(close)
    .semantics(crate::a11y::Semantics::role(crate::a11y::Role::Button).with_label("Dismiss"))
}

#[derive(Debug)]
pub struct Tooltip;

impl Tooltip {
    /// Add the returned node to a viewport-sized stack. `anchor` is the
    /// middle of the triggering control's bottom edge.
    pub fn view<M>(label: impl Into<String>, anchor: Point, viewport: Size) -> Node<M> {
        let label = label.into();
        let width =
            (label.chars().count() as f32 * 7.0 + 16.0).min((viewport.width - 16.0).max(0.0));
        let x = (anchor.x - width * 0.5).clamp(8.0, (viewport.width - width - 8.0).max(8.0));
        let y = if anchor.y + 34.0 <= viewport.height {
            anchor.y + 4.0
        } else {
            (anchor.y - 66.0).max(8.0)
        };
        let label = Node::label(
            Label::new(label)
                .with_style(TextStyle::caption().with_align(TextAlign::Center))
                .ellipsis(true),
        )
        .fill_width();
        placed(
            glass(label, 8.0, Insets::xy(8.0, 0.0))
                .width_px(width)
                .height_px(26.0),
            x,
            y,
        )
    }
}

/// Properties card data. Supply fields in display order (type, location,
/// size or contents, modified, and original location for trashed items).
#[derive(Clone, Debug)]
pub struct Dialog {
    pub title: String,
    pub subtitle: Option<String>,
    pub icon: Option<IconName>,
    pub fields: Vec<(String, String)>,
}

impl Dialog {
    pub fn view<M: Clone>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
        dismiss: M,
        inside: M,
    ) -> Node<M> {
        self.view_with_toggles(viewport, breakpoint, dismiss, inside, Vec::new())
    }

    pub fn view_with_toggles<M: Clone>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
        dismiss: M,
        inside: M,
        toggles: Vec<(&str, bool, M)>,
    ) -> Node<M> {
        let width = (viewport.width - 16.0).max(0.0);
        let (width, y) = if breakpoint == Breakpoint::Compact {
            (width, 64.0_f32.min(viewport.height / 4.0))
        } else {
            (width.min(340.0), viewport.height * 0.18)
        };
        let mut fields = Vec::new();
        for (i, (label, value)) in self.fields.iter().enumerate() {
            if i > 0 {
                fields.push(Node::divider(Divider::horizontal()));
            }
            fields.push(
                Node::row(
                    Row::new(vec![
                        text(label, 13.5, ColorToken::Text),
                        Node::label(
                            Label::new(value)
                                .secondary()
                                .ellipsis(true)
                                .align(TextAlign::End),
                        )
                        .grow(1.0),
                    ])
                    .with_align(Align::Center)
                    .with_gap(12.0)
                    .with_padding(Insets::xy(12.0, 0.0)),
                )
                .height_px(40.0),
            );
        }
        for (label, on, toggle) in toggles {
            if !fields.is_empty() {
                fields.push(Node::divider(Divider::horizontal()));
            }
            fields.push(
                Node::row(
                    Row::new(vec![
                        text(label, 13.5, ColorToken::Text).grow(1.0),
                        crate::widgets::settings::switch(on, toggle),
                    ])
                    .with_align(Align::Center)
                    .with_gap(12.0)
                    .with_padding(Insets::xy(12.0, 0.0)),
                )
                .height_px(40.0),
            );
        }
        let fields = Node::panel_box(
            PanelBox::new(Node::column(Column::new(fields)))
                .with_background(ColorToken::WindowPanel)
                .with_border(ColorToken::Edge)
                .with_radii(Radii::uniform(12.0)),
        )
        .fill_width();
        let button = Node::row(
            Row::new(vec![Node::button(
                Button::new("Close").on_click(dismiss.clone()),
            )])
            .with_justify(Justify::End),
        )
        .fill_width();
        let card = glass(
            Node::column(
                Column::new(vec![
                    header(&self.title, self.subtitle.as_deref(), self.icon).height_px(36.0),
                    fields,
                    button,
                ])
                .with_gap(12.0),
            ),
            18.0,
            Insets::all(16.0),
        )
        .width_px(width)
        .on_click(inside.clone())
        .on_hover(inside.clone(), inside)
        .semantics(crate::a11y::Semantics::role(crate::a11y::Role::Dialog).with_label(&self.title));
        Node::stack(
            Stack::new(vec![
                scrim(0.0, dismiss),
                placed(card, (viewport.width - width) * 0.5, y),
            ])
            .with_align(Align::Stretch, Align::Stretch),
        )
    }

    pub fn dismisses(key: Key) -> bool {
        key == Key::Escape
    }
}

/// A modal question over a window: a title, an optional message, an
/// optional input (a password [`crate::widgets::TextField`]), and Cancel and
/// confirm buttons. Clicking outside the card cancels. Stack the node over
/// the window content.
#[derive(Debug)]
pub struct Prompt<M> {
    pub title: String,
    pub message: Option<String>,
    pub icon: Option<IconName>,
    pub field: Option<Node<M>>,
    /// The confirm button's label and message; `None` shows Cancel only.
    pub confirm: Option<(String, M)>,
    pub cancel: (String, M),
    /// Sent when the card itself is clicked (for example to focus the
    /// field); it also keeps such clicks from reaching the scrim.
    pub inside: M,
}

impl<M: Clone> Prompt<M> {
    pub fn view(self, viewport: Size, breakpoint: Breakpoint) -> Node<M> {
        self.view_animated(viewport, breakpoint, 1.0)
    }

    /// Renders the modal prompt at entrance progress `0.0..=1.0` (ramping scrim
    /// opacity and gliding the card 14px into place).
    pub fn view_animated(self, viewport: Size, breakpoint: Breakpoint, progress: f32) -> Node<M> {
        self.view_with(viewport, breakpoint, progress, Vec::new())
    }

    /// [`Self::view_animated`] with `extra` rows below the field, such as
    /// more labelled fields ([`prompt_field`]) or a switch row, for a form
    /// that needs several answers at once.
    pub fn view_with(
        self,
        viewport: Size,
        breakpoint: Breakpoint,
        progress: f32,
        extra: Vec<Node<M>>,
    ) -> Node<M> {
        let progress = progress.clamp(0.0, 1.0);
        let width = (viewport.width - 16.0).max(0.0);
        let (width, y) = if breakpoint == Breakpoint::Compact {
            (width, 64.0_f32.min(viewport.height / 4.0))
        } else {
            (width.min(360.0), viewport.height * 0.2)
        };
        let mut children = vec![header(&self.title, None, self.icon).height_px(36.0)];
        if let Some(message) = &self.message {
            children.push(Node::label(
                Label::new(message.as_str())
                    .secondary()
                    .with_style(TextStyle::body().with_size(13.0))
                    .wrap(Some(6)),
            ));
        }
        if let Some(field) = self.field {
            children.push(FieldBox::new(field).focused(true).node());
        }
        children.extend(extra);
        let mut buttons = vec![Node::button(
            Button::new(self.cancel.0.as_str()).on_click(self.cancel.1.clone()),
        )];
        if let Some((label, msg)) = self.confirm {
            buttons.push(Node::button(Button::new(label).primary().on_click(msg)));
        }
        children.push(
            Node::row(Row::new(buttons).with_gap(8.0).with_justify(Justify::End)).fill_width(),
        );
        let card = glass(
            Node::column(Column::new(children).with_gap(12.0)),
            18.0,
            Insets::all(16.0),
        )
        .width_px(width)
        .on_click(self.inside)
        .semantics(crate::a11y::Semantics::role(crate::a11y::Role::Dialog).with_label(self.title));
        Node::stack(
            Stack::new(vec![
                scrim(0.38 * progress, self.cancel.1),
                placed(
                    card,
                    (viewport.width - width) * 0.5,
                    y + (1.0 - progress) * 14.0,
                ),
            ])
            .with_align(Align::Stretch, Align::Stretch),
        )
    }
}

/// The box around a single-line text field: a `Window2` fill, an `Edge`
/// border that turns `Accent` while the field has the keyboard, an
/// optional leading icon, and a placeholder while the field is empty.
/// `field` is the editor's node ([`crate::widgets::TextArea::node_with`]),
/// or a row holding it (see [`reveal_field`]).
#[derive(Debug)]
pub struct FieldBox<'a, M> {
    field: Node<M>,
    focused: bool,
    placeholder: Option<&'a str>,
    icon: Option<IconName>,
    height: f32,
}

impl<'a, M: Clone> FieldBox<'a, M> {
    pub fn new(field: Node<M>) -> Self {
        Self {
            field,
            focused: false,
            placeholder: None,
            icon: None,
            height: 36.0,
        }
    }

    /// Draws the accent border (the field has the keyboard).
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Shows `text` under the caret while `editor` is empty.
    pub fn placeholder(mut self, editor: &crate::widgets::TextArea, text: &'a str) -> Self {
        self.placeholder = (!text.is_empty() && editor.with_text(str::is_empty)).then_some(text);
        self
    }

    /// A small glyph before the text, such as a magnifying glass.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Logical height (36 by default).
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn node(self) -> Node<M> {
        let field = self
            .field
            .glass(WidgetGlass::None)
            .fill_width()
            .fill_height();
        let field = match self.placeholder {
            Some(text) => Node::stack(
                Stack::new(vec![
                    Node::label(
                        Label::new(text)
                            .with_color(ColorToken::Text3)
                            .with_style(TextStyle::body().with_size(13.0))
                            .ellipsis(true),
                    )
                    .padding(Insets::xy(8.0, 7.0))
                    .fill_width(),
                    field,
                ])
                .with_align(Align::Stretch, Align::Stretch),
            )
            .fill_width()
            .fill_height(),
            None => field,
        };
        let content = match self.icon {
            Some(icon) => Node::row(
                Row::new(vec![
                    Node::icon(
                        crate::widgets::Icon::new(icon)
                            .with_size(12.0)
                            .with_color(ColorToken::Text2),
                    ),
                    field.grow(1.0),
                ])
                .with_gap(6.0)
                .with_align(Align::Center)
                .with_padding(Insets::new(0.0, 0.0, 0.0, 8.0)),
            )
            .fill_width()
            .fill_height(),
            None => field,
        };
        Node::panel_box(
            PanelBox::new(content)
                .with_background(ColorToken::Window2)
                .with_border(if self.focused {
                    ColorToken::Accent
                } else {
                    ColorToken::Edge
                })
                .with_radii(Radii::uniform(8.0)),
        )
        .height_px(self.height)
        .fill_width()
    }
}

/// A password field with a show/hide button at its end. `revealed` is the
/// field's state (`!TextField::is_masked`); `toggle` flips it.
pub fn reveal_field<M: Clone>(field: Node<M>, revealed: bool, toggle: M) -> Node<M> {
    Node::row(
        Row::new(vec![
            field.grow(1.0),
            Node::icon_button(
                IconButton::new(
                    IconName::Eye,
                    if revealed {
                        "Hide password"
                    } else {
                        "Show password"
                    },
                )
                .active(revealed)
                .with_size(28.0)
                .with_icon_size(14.0)
                .on_click(toggle),
            ),
        ])
        .with_gap(4.0)
        .with_align(Align::Center)
        .with_padding(Insets::new(0.0, 4.0, 0.0, 0.0)),
    )
    .fill_width()
    .fill_height()
}

/// A labelled text field for [`Prompt::view_with`]. Only the focused field
/// gets the accent border.
pub fn prompt_field<M: Clone>(label: &str, field: Node<M>, focused: bool) -> Node<M> {
    Node::column(
        Column::new(vec![
            Node::label(
                Label::new(label)
                    .secondary()
                    .with_style(TextStyle::body().with_size(12.0)),
            ),
            FieldBox::new(field).focused(focused).node(),
        ])
        .with_gap(4.0),
    )
    .fill_width()
}

pub const OSD_DURATION: Duration = Duration::from_millis(1100);

/// A single passive on-screen display. Replacing it restarts its expiry.
#[derive(Clone, Debug)]
pub struct OsdToast {
    text: String,
    icon: IconName,
    expires: Instant,
}

impl OsdToast {
    pub fn new(text: impl Into<String>, icon: IconName, now: Instant) -> Self {
        Self {
            text: text.into(),
            icon,
            expires: now + OSD_DURATION,
        }
    }

    pub fn deadline(&self) -> Instant {
        self.expires
    }

    pub fn view<M>(&self, viewport: Size, now: Instant) -> Option<Node<M>> {
        if now >= self.expires {
            return None;
        }
        let content = Node::row(
            Row::new(vec![
                glyph(self.icon, 22.0, ColorToken::Text),
                Node::label(
                    Label::new(&self.text).ellipsis(true).with_style(
                        TextStyle::body()
                            .with_size(14.0)
                            .with_weight(FontWeight::Semibold),
                    ),
                ),
            ])
            .with_gap(10.0)
            .with_align(Align::Center),
        );
        Some(
            Node::stack(
                Stack::new(vec![glass(content, 18.0, Insets::xy(20.0, 14.0))])
                    .with_align(Align::Center, Align::Center)
                    .with_padding(Insets::new(0.0, 0.0, viewport.height * 0.2, 0.0)),
            )
            .fill_width()
            .fill_height(),
        )
    }
}

const NAVIGATION_DURATION: Duration = Duration::from_millis(220);

/// Compact sidebar overlay. The host uses its animation deadline only
/// while opening or closing, and drops the view once it is closed.
#[derive(Clone, Copy, Debug)]
pub struct Drawer {
    motion: Tween,
}

impl Default for Drawer {
    fn default() -> Self {
        Self {
            motion: Tween::settled(0.0),
        }
    }
}

impl Drawer {
    pub fn set_open(&mut self, open: bool, now: Instant, policy: MotionPolicy) {
        self.motion
            .retarget(u8::from(open) as f32, now, NAVIGATION_DURATION, policy);
    }

    pub fn is_open(&self) -> bool {
        self.motion.to > 0.0
    }

    pub fn next_deadline(&self, now: Instant, policy: MotionPolicy) -> Option<Instant> {
        frame_deadline(self.motion, now, policy)
    }

    pub fn view<M: Clone>(
        &self,
        content: Node<M>,
        viewport: Size,
        now: Instant,
        dismiss: M,
        inside: M,
    ) -> Option<Node<M>> {
        let progress = self.motion.value(now);
        if progress <= 0.0 && !self.is_open() {
            return None;
        }
        let width = (viewport.width * 0.8).min(280.0);
        let panel = Node::panel_box(
            PanelBox::new(content)
                .with_glass(WidgetGlass::Glass { floating: true })
                .with_radii(Radii {
                    top_left: 0.0,
                    top_right: 18.0,
                    bottom_left: 0.0,
                    bottom_right: 18.0,
                })
                .with_padding(Insets::new(16.0, 8.0, 10.0, 8.0)),
        )
        .width_px(width)
        .height_px(viewport.height)
        .on_hover(inside.clone(), inside);
        Some(Node::stack(
            Stack::new(vec![
                scrim(progress * 0.28, dismiss),
                placed(panel, (progress - 1.0) * (width + 12.0), 0.0),
            ])
            .with_align(Align::Stretch, Align::Stretch),
        ))
    }

    pub fn dismisses(key: Key) -> bool {
        key == Key::Escape
    }
}

const MAX_PUSH_PAGES: usize = 16;

/// Stores page identifiers. Callers build the visible page on demand.
#[derive(Clone, Debug)]
pub struct PushStack<Page> {
    root: Page,
    pages: Vec<(Page, String)>,
    motion: Tween,
}

impl<Page> PushStack<Page> {
    pub fn new(root: Page) -> Self {
        Self {
            root,
            pages: Vec::new(),
            motion: Tween::settled(0.0),
        }
    }

    pub fn current(&self) -> &Page {
        self.pages.last().map_or(&self.root, |(page, _)| page)
    }

    /// `back_label` names the page the caller is leaving.
    pub fn push(
        &mut self,
        page: Page,
        back_label: impl Into<String>,
        now: Instant,
        policy: MotionPolicy,
    ) -> bool {
        if self.pages.len() >= MAX_PUSH_PAGES {
            return false;
        }
        self.pages.push((page, back_label.into()));
        self.motion = Tween::start(1.0, 0.0, now, NAVIGATION_DURATION, policy);
        true
    }

    pub fn pop(&mut self, now: Instant, policy: MotionPolicy) -> bool {
        if self.pages.pop().is_none() {
            return false;
        }
        self.motion = Tween::start(-1.0, 0.0, now, NAVIGATION_DURATION, policy);
        true
    }

    pub fn next_deadline(&self, now: Instant, policy: MotionPolicy) -> Option<Instant> {
        frame_deadline(self.motion, now, policy)
    }

    pub fn view<M>(&self, content: Node<M>, viewport: Size, now: Instant, back: M) -> Node<M> {
        let mut children = Vec::new();
        let mut toolbar = 0.0;
        if let Some((_, back_label)) = self.pages.last() {
            let row = Node::row(
                Row::new(vec![
                    glyph(IconName::ChevronLeft, 14.0, ColorToken::Accent),
                    text(back_label, 15.0, ColorToken::Accent),
                ])
                .with_align(Align::Center)
                .with_gap(8.0),
            );
            children.push(control(row, 40.0, 8.0, Insets::xy(12.0, 0.0), false).on_click(back));
            toolbar = 40.0;
        }
        children.push(
            Node::scroll(Scroll::vertical(content.fill_width()))
                .fill_width()
                .height_px((viewport.height - toolbar).max(0.0)),
        );
        Node::stack(Stack::new(vec![placed(
            Node::column(Column::new(children)).width_px(viewport.width),
            self.motion.value(now) * viewport.width,
            0.0,
        )]))
        .fill_width()
        .fill_height()
    }
}

fn frame_deadline(motion: Tween, now: Instant, policy: MotionPolicy) -> Option<Instant> {
    motion
        .end_time()
        .filter(|&end| end > now)
        .map(|end| end.min(now + policy.frame_interval()))
}
