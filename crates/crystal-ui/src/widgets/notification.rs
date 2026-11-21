//! Notification widgets (`plan/ui_design_spec.md`, "Notifications";
//! `.banner`, `.card-n`, `.stack`, `.pill-btn`, `.nc-empty` in
//! `web-demo/style.css`): the shared banner/centre card with its hover ✕,
//! a collapsed group's stack, the centre's pill and text buttons, and the
//! empty state.

use crate::geom::{Insets, Radii};
use crate::icon::IconName;
use crate::layout::{Align, Column, PanelBox, PressStyle, Row, Stack};
use crate::text::{FontWeight, TextAlign, TextStyle, TextWrap};
use crate::theme::{ColorToken, WidgetGlass};
use crate::tree::Node;
use crate::widgets::{Icon, Label};

/// The ✕ overhangs the card's top-left corner by this much; the card's
/// wrapper keeps that margin on its top and sides.
pub const CLOSE_OVERHANG: f32 = 6.0;
/// Height the ghost cards of a collapsed stack add below its card.
pub const STACK_PEEK: f32 = 14.0;

/// What a notification card shows.
#[derive(Clone, Copy, Debug)]
pub struct NotificationContent<'a> {
    pub glyph: IconName,
    pub color: ColorToken,
    pub app: &'a str,
    /// `now`, `5 min ago`, …
    pub when: &'a str,
    pub title: &'a str,
    pub body: &'a str,
}

/// Where a card sits: the banner is floating glass with a 20px radius; a
/// centre card is a `glass hi` field with an `edge` ring and an 18px
/// radius.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardStyle {
    Banner,
    Centre,
}

/// A notification card: a 30px app glyph in a 44px box, then the app name,
/// the time on the right, a semibold title, and two lines of body. A click
/// sends `open`, a swipe (if given) sends `swipe(dx, dy)`, and `close`,
/// when given, shows the 22px ✕ over the top-left corner (callers pass it
/// while the card is hovered). The returned wrapper keeps
/// [`CLOSE_OVERHANG`] free above and beside the card; give the wrapper the
/// hover handler so the ✕ counts as inside.
pub fn notification_card<Msg>(
    content: &NotificationContent<'_>,
    style: CardStyle,
    open: Msg,
    swipe: Option<fn(f32, f32) -> Msg>,
    close: Option<Msg>,
) -> Node<Msg> {
    let head = Node::row(
        Row::new(vec![
            Node::label(
                Label::new(content.app)
                    .with_style(
                        TextStyle::caption()
                            .with_size(12.0)
                            .with_weight(FontWeight::Semibold)
                            .with_ellipsis(true),
                    )
                    .secondary(),
            )
            .grow(1.0),
            Node::label(
                Label::new(content.when)
                    .with_style(TextStyle::caption().with_size(11.0).with_tabular(true))
                    .muted(),
            ),
        ])
        .with_gap(8.0)
        .with_align(Align::Center),
    );
    let text = Node::column(
        Column::new(vec![
            head,
            Node::label(
                Label::new(content.title).with_style(
                    TextStyle::body()
                        .with_size(13.0)
                        .with_weight(FontWeight::Semibold)
                        .with_ellipsis(true),
                ),
            ),
            Node::label(
                Label::new(content.body)
                    .with_style(TextStyle::body().with_size(13.0))
                    .wrap(Some(2))
                    .ellipsis(true)
                    .secondary(),
            ),
        ])
        .with_gap(if style == CardStyle::Banner { 2.0 } else { 1.0 }),
    )
    .grow(1.0);
    let glyph = Node::icon(
        Icon::new(content.glyph)
            .with_size(30.0)
            .with_box_size(44.0)
            .with_color(content.color),
    );
    let mut panel = PanelBox::new(Node::row(
        Row::new(vec![glyph, text])
            .with_gap(12.0)
            .with_align(Align::Start),
    ))
    .with_padding(Insets::xy(14.0, 12.0));
    panel = match style {
        CardStyle::Banner => panel
            .with_radii(Radii::uniform(20.0))
            .with_glass(WidgetGlass::Glass { floating: true }),
        CardStyle::Centre => panel
            .with_radii(Radii::uniform(18.0))
            .with_background(ColorToken::GlassHi)
            .with_border(ColorToken::Edge),
    };
    let mut card = Node::panel_box(panel).fill_width().on_click(open);
    if let Some(swipe) = swipe {
        card = card.on_swipe(swipe);
    }
    let mut layers = vec![
        Node::column(Column::new(vec![card]).with_padding(Insets::new(
            CLOSE_OVERHANG,
            CLOSE_OVERHANG,
            0.0,
            CLOSE_OVERHANG,
        )))
        .fill_width(),
    ];
    if let Some(close) = close {
        layers.push(close_button(close));
    }
    Node::stack(Stack::new(layers).with_align(Align::Start, Align::Start)).fill_width()
}

/// The ✕ (`.n-x`): a 22px `glass strong` circle with an `edge` ring.
fn close_button<Msg>(msg: Msg) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(Node::icon(
            Icon::new(IconName::Xmark)
                .with_size(10.0)
                .with_box_size(22.0)
                .with_color(ColorToken::Text2),
        ))
        .with_background(ColorToken::GlassStrong)
        .with_border(ColorToken::Edge)
        .with_radii(Radii::uniform(11.0)),
    )
    .width_px(22.0)
    .height_px(22.0)
    .on_click(msg)
}

/// A collapsed group (`.stack`): `card` (from [`notification_card`]) with
/// one thinner card peeking out below it, or two when `more` is above one.
/// The ghosts start at the card's bottom edge, so they never show through
/// its translucent fill.
pub fn notification_stack<Msg>(card: Node<Msg>, more: usize) -> Node<Msg> {
    let ghost = |inset: f32, height: f32, bottom: f32, fill: ColorToken| {
        Node::column(
            Column::new(vec![
                Node::panel_box(
                    PanelBox::new(Node::column(Column::new(Vec::new())))
                        .with_background(fill)
                        .with_border(ColorToken::Edge)
                        .with_radii(Radii::new(0.0, 0.0, height, height)),
                )
                .fill_width()
                .height_px(height),
            ])
            .with_padding(Insets::new(0.0, inset, bottom, inset)),
        )
        .fill_width()
    };
    let mut layers = Vec::new();
    if more > 1 {
        layers.push(ghost(CLOSE_OVERHANG + 24.0, 6.0, 0.0, ColorToken::Hover));
    }
    layers.push(ghost(
        CLOSE_OVERHANG + 12.0,
        STACK_PEEK - 6.0,
        6.0,
        ColorToken::GlassHi,
    ));
    layers.push(
        Node::column(Column::new(vec![card]).with_padding(Insets::new(0.0, 0.0, STACK_PEEK, 0.0)))
            .fill_width(),
    );
    Node::stack(Stack::new(layers).with_align(Align::Start, Align::End)).fill_width()
}

/// A pill button (`.pill-btn`): 28px high, a `hover` field with an `edge`
/// ring, an optional 12px icon, and 12px medium text. `on` adds the accent
/// selection (the Do not disturb pill while it is on).
pub fn pill_button<Msg>(icon: Option<IconName>, label: &str, on: bool, msg: Msg) -> Node<Msg> {
    let mut children = Vec::new();
    if let Some(icon) = icon {
        children.push(Node::icon(
            Icon::new(icon)
                .with_size(12.0)
                .with_box_size(14.0)
                .with_color(ColorToken::Text),
        ));
    }
    children.push(Node::label(
        Label::new(label).with_style(
            TextStyle::caption()
                .with_size(12.0)
                .with_weight(FontWeight::Medium),
        ),
    ));
    Node::panel_box(
        PanelBox::new(Node::row(
            Row::new(children).with_gap(6.0).with_align(Align::Center),
        ))
        .pressable(PressStyle::Field)
        .selected(on)
        .with_radii(Radii::uniform(14.0))
        .with_padding(Insets::xy(12.0, 0.0)),
    )
    .height_px(28.0)
    .on_click(msg)
}

/// A small text button (`.group-head button`): 12px `text 2` text that
/// takes `hover` on hover.
pub fn text_button<Msg>(label: &str, msg: Msg) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(Node::label(
            Label::new(label)
                .with_style(TextStyle::caption().with_size(12.0))
                .secondary(),
        ))
        .pressable(PressStyle::Hover)
        .with_radii(Radii::uniform(6.0))
        .with_padding(Insets::xy(6.0, 2.0)),
    )
    .on_click(msg)
}

/// An empty state (`.nc-empty`): a 26px `text 3` icon over a `text 2`
/// line, centred, with 28px above and below. Empty panels, windows, and
/// folders all use it.
pub fn empty_state<Msg>(icon: IconName, text: &str) -> Node<Msg> {
    empty_state_with_hint(icon, text, None)
}

/// [`empty_state`] with a 12px caption under the line saying how to fill
/// the space, wrapped to two lines.
pub fn empty_state_with_hint<Msg>(icon: IconName, text: &str, hint: Option<&str>) -> Node<Msg> {
    let mut children = vec![
        Node::icon(
            Icon::new(icon)
                .with_size(26.0)
                .with_box_size(28.0)
                .with_color(ColorToken::Text3),
        ),
        Node::label(Label::new(text).align(TextAlign::Center).secondary()),
    ];
    if let Some(hint) = hint {
        children.push(
            Node::label(
                Label::new(hint)
                    .secondary()
                    .with_style(
                        TextStyle::caption()
                            .with_size(12.0)
                            .with_align(TextAlign::Center)
                            .with_wrap(TextWrap::Word),
                    )
                    .wrap(Some(2)),
            )
            .fill_width(),
        );
    }
    Node::column(
        Column::new(children)
            .with_gap(6.0)
            .with_align(Align::Center)
            .with_padding(Insets::xy(12.0, 28.0)),
    )
    .fill_width()
}
