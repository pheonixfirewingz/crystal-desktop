//! Composite widgets built from pressable [`PanelBox`]es, leaves, and the
//! layout containers: the popover, Quick Settings toggle tiles and sliders,
//! layout radio cards, tile grids, list rows, the menu separator, and the
//! taskbar's items.

use crate::a11y::{Role, Semantics};
use crate::geom::{Insets, Radii, Size};
use crate::icon::IconName;
use crate::layout::{Align, Column, Grid, Justify, PanelBox, PressStyle, Row, Stack};
use crate::text::{FontWeight, TextStyle};
use crate::theme::{ColorToken, WidgetGlass};
use crate::tree::Node;
use crate::widgets::{AppLogoView, Diagram, DiagramKind, Icon, Indicator, Label, Slider};

/// Popover radius (Start, Quick Settings).
pub const POPOVER_RADIUS: f32 = 18.0;

/// A floating glass panel (`.pop.glass`): 18px radius, shadow, and
/// `padding` on every side. Opening motion (fade with an 8px rise) belongs
/// to the surface that hosts it.
pub fn popover<Msg>(child: Node<Msg>, padding: f32) -> Node<Msg> {
    popover_shimmer(child, padding, None)
}

/// Like [`popover`], with an optional glass refraction shimmer progress
/// (`0.0..=1.0`) while the popover is rising in.
pub fn popover_shimmer<Msg>(child: Node<Msg>, padding: f32, shimmer: Option<f32>) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(child)
            .with_radii(Radii::uniform(POPOVER_RADIUS))
            .with_padding(Insets::all(padding))
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_shimmer(shimmer),
    )
}

/// A modal dialog card (polkit, session end, portal dialogs): floating
/// glass, 16px radius, 20px padding, `rows` stacked `gap` apart. It is
/// `width` wide, or the viewport less a 16px margin each side on a narrow
/// screen (never under 260px), and centred in a `viewport`-sized node.
pub fn dialog_card<Msg>(rows: Vec<Node<Msg>>, gap: f32, width: f32, viewport: Size) -> Node<Msg> {
    let card = Node::panel_box(
        PanelBox::new(Column::new(rows).with_gap(gap).node().fill_width())
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_radii(Radii::uniform(16.0))
            .with_padding(Insets::all(20.0)),
    )
    .width_px(super::settings::content_width(width).min((viewport.width - 32.0).max(260.0)));
    Column::new(vec![card])
        .with_align(Align::Center)
        .with_justify(Justify::Center)
        .node()
        .width_px(viewport.width)
        .height_px(viewport.height)
}

/// A 6px progress bar `width` wide: an `accent` fill for `fraction`
/// (`0.0..=1.0`) over a `press` track, as in a copy or archive card.
pub fn progress_bar<Msg>(fraction: f32, width: f32) -> Node<Msg> {
    let width = width.max(0.0);
    let fill = (width * fraction.clamp(0.0, 1.0)).clamp(0.0, width);
    Node::panel_box(
        PanelBox::new(
            Node::panel_box(
                PanelBox::new(Node::column(vec![]))
                    .with_background(ColorToken::Accent)
                    .with_radii(Radii::uniform(3.0)),
            )
            .width_px(fill)
            .height_px(6.0),
        )
        .with_background(ColorToken::Press)
        .with_radii(Radii::uniform(3.0)),
    )
    .fill_width()
    .height_px(6.0)
    .semantics(
        Semantics::role(Role::ProgressBar)
            .with_label(format!("{}%", (fraction.clamp(0.0, 1.0) * 100.0).round())),
    )
}

/// A thin `edge` rule between menu rows.
pub fn menu_separator<Msg>() -> Node<Msg> {
    Node::divider(crate::widgets::Divider::horizontal().with_inset(6.0))
        .padding(Insets::xy(0.0, 4.0))
}

/// Quick Settings toggle tile (`.qtile`): a 14px-radius field with a 30px
/// round icon chip (accent when on), a bold label, and a state line.
pub fn toggle_tile<Msg>(icon: IconName, label: &str, state: &str, on: bool, msg: Msg) -> Node<Msg> {
    let (chip_fill, chip_fg) = if on {
        (ColorToken::Accent, ColorToken::OnAccent)
    } else {
        (ColorToken::Press, ColorToken::Text)
    };
    let chip = Node::panel_box(
        PanelBox::new(Node::icon(
            Icon::new(icon)
                .with_size(14.0)
                .with_box_size(30.0)
                .with_color(chip_fg),
        ))
        .with_background(chip_fill)
        .with_radii(Radii::uniform(15.0)),
    )
    .width_px(30.0 * crate::text::control_scale())
    .height_px(30.0 * crate::text::control_scale());
    // Both lines wrap rather than clip, so large text keeps every word.
    let text = Node::column(vec![
        Node::label(
            Label::new(label)
                .with_style(TextStyle::small().with_weight(FontWeight::Semibold))
                .wrap(None),
        ),
        Node::label(
            Label::new(state)
                .with_style(TextStyle::caption().with_ellipsis(true))
                .wrap(Some(2))
                .secondary(),
        ),
    ])
    .grow(1.0);
    Node::panel_box(
        PanelBox::new(
            Row::new(vec![chip, text])
                .with_gap(10.0)
                .with_align(Align::Center)
                .node(),
        )
        .pressable(PressStyle::Field)
        .with_radii(Radii::uniform(14.0))
        .with_padding(Insets::xy(12.0, 10.0)),
    )
    .on_click(msg)
    .semantics(Semantics::role(Role::Toggle).with_checked(on))
}

/// What a [`media_card`] shows and sends.
#[derive(Clone, Debug)]
pub struct MediaControls<Msg> {
    /// "Title — Artist".
    pub line: String,
    /// The player's name ("Firefox").
    pub player: String,
    pub playing: bool,
    /// `None` when the player cannot go that way.
    pub previous: Option<Msg>,
    pub toggle: Msg,
    pub next: Option<Msg>,
}

/// Now-playing card: a music chip, the track line over the player name,
/// and previous, play/pause, and next buttons.
pub fn media_card<Msg>(controls: MediaControls<Msg>) -> Node<Msg> {
    let chip = Node::panel_box(
        PanelBox::new(Node::icon(
            Icon::new(IconName::Music)
                .with_size(14.0)
                .with_box_size(30.0)
                .with_color(ColorToken::OnAccent),
        ))
        .with_background(ColorToken::Accent)
        .with_radii(Radii::uniform(15.0)),
    )
    .width_px(30.0 * crate::text::control_scale())
    .height_px(30.0 * crate::text::control_scale());
    let text = Node::column(vec![
        Node::label(
            Label::new(controls.line).with_style(
                TextStyle::small()
                    .with_weight(FontWeight::Semibold)
                    .with_ellipsis(true),
            ),
        ),
        Node::label(
            Label::new(controls.player)
                .with_style(TextStyle::caption().with_ellipsis(true))
                .secondary(),
        ),
    ])
    .grow(1.0);
    let button = |icon: IconName, label: &str, msg: Option<Msg>| {
        let disabled = msg.is_none();
        let mut button = crate::widgets::IconButton::new(icon, label)
            .with_icon_size(13.0)
            .disabled(disabled);
        if let Some(msg) = msg {
            button = button.on_click(msg);
        }
        Node::icon_button(button)
    };
    let (toggle_icon, toggle_label) = if controls.playing {
        (IconName::Pause, "Pause")
    } else {
        (IconName::Play, "Play")
    };
    Node::panel_box(
        PanelBox::new(
            Row::new(vec![
                chip,
                text,
                button(IconName::BackwardStep, "Previous track", controls.previous),
                button(toggle_icon, toggle_label, Some(controls.toggle)),
                button(IconName::ForwardStep, "Next track", controls.next),
            ])
            .with_gap(6.0)
            .with_align(Align::Center)
            .node(),
        )
        .with_background(ColorToken::GlassHi)
        .with_border(ColorToken::Edge)
        .with_radii(Radii::uniform(14.0))
        .with_padding(Insets::xy(12.0, 10.0)),
    )
    .fill_width()
}

/// One day in a [`month_grid`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonthDay {
    pub day: u32,
    pub today: bool,
    /// Has events: semibold, accent-coloured.
    pub marked: bool,
}

/// A month calendar: the title between previous and next buttons, the
/// weekday initials, then six rows of days (blank before the first and
/// after the last). Today is an accent disc.
pub fn month_grid<Msg: Clone>(
    title: &str,
    weekdays: [&str; 7],
    weeks: Vec<[Option<MonthDay>; 7]>,
    previous: Msg,
    next: Msg,
) -> Node<Msg> {
    let head = Row::new(vec![
        Node::icon_button(
            crate::widgets::IconButton::new(IconName::ChevronLeft, "Previous month")
                .with_icon_size(12.0)
                .on_click(previous),
        ),
        Node::label(
            Label::new(title)
                .with_style(TextStyle::label().with_align(crate::text::TextAlign::Center))
                .align(crate::text::TextAlign::Center),
        )
        .grow(1.0),
        Node::icon_button(
            crate::widgets::IconButton::new(IconName::ChevronRight, "Next month")
                .with_icon_size(12.0)
                .on_click(next),
        ),
    ])
    .with_align(Align::Center)
    .node()
    .fill_width();
    let cell = |child: Node<Msg>| {
        Column::new(vec![child])
            .with_align(Align::Center)
            .with_justify(crate::layout::Justify::Center)
            .node()
            .height_px(28.0 * crate::text::control_scale())
            .fill_width()
    };
    let caption = TextStyle::caption().with_tabular(true);
    let mut cells: Vec<Node<Msg>> = weekdays
        .iter()
        .map(|name| cell(Node::label(Label::new(*name).with_style(caption).muted())))
        .collect();
    for week in weeks {
        for day in week {
            let Some(day) = day else {
                cells.push(cell(Node::column(Vec::new())));
                continue;
            };
            let mut style = TextStyle::small().with_tabular(true);
            if day.marked || day.today {
                style = style.with_weight(FontWeight::Semibold);
            }
            let color = match (day.today, day.marked) {
                (true, _) => ColorToken::OnAccent,
                (false, true) => ColorToken::Accent,
                _ => ColorToken::Text,
            };
            let label = Node::label(
                Label::new(day.day.to_string())
                    .with_style(style)
                    .with_color(color),
            );
            cells.push(cell(if day.today {
                Node::panel_box(
                    PanelBox::new(
                        Column::new(vec![label])
                            .with_align(Align::Center)
                            .with_justify(crate::layout::Justify::Center)
                            .node()
                            .width_px(26.0 * crate::text::control_scale())
                            .height_px(26.0 * crate::text::control_scale()),
                    )
                    .with_background(ColorToken::Accent)
                    .with_radii(Radii::uniform(13.0)),
                )
            } else {
                label
            }));
        }
    }
    Column::new(vec![
        head,
        Node::grid(Grid::fixed(7, cells).with_gap(2.0)).fill_width(),
    ])
    .with_gap(6.0)
    .node()
    .fill_width()
}

/// A slider row (`.slider-row`): a 16px `text 2` icon, then the slider.
/// The icon is not text, so `name` labels the slider for assistive
/// technology.
pub fn slider_row<Msg>(icon: IconName, name: &str, slider: Slider<Msg>) -> Node<Msg> {
    Row::new(vec![
        Node::icon(
            Icon::new(icon)
                .with_size(14.0)
                .with_box_size(16.0)
                .with_color(ColorToken::Text2),
        ),
        Node::slider(slider).named(name).grow(1.0),
    ])
    .with_gap(10.0)
    .with_align(Align::Center)
    .node()
}

/// Layout radio cards (`.layout-radio`): side-by-side 14px-radius fields,
/// each a miniature diagram over its name. The selected card has a 2px
/// `accent` ring over a faint accent fill.
pub fn radio_cards<Msg>(options: Vec<(DiagramKind, &str, bool, Msg)>) -> Node<Msg> {
    let cards = options
        .into_iter()
        .map(|(kind, label, selected, msg)| {
            let color = if selected {
                ColorToken::Text
            } else {
                ColorToken::Text2
            };
            Node::panel_box(
                PanelBox::new(
                    Column::new(vec![
                        Node::diagram(Diagram::mini(kind, selected)),
                        Node::label(
                            Label::new(label)
                                .with_style(TextStyle::small().with_weight(FontWeight::Medium))
                                .with_color(color),
                        ),
                    ])
                    .with_gap(8.0)
                    .with_align(Align::Center)
                    .node(),
                )
                .pressable(PressStyle::Field)
                .selected(selected)
                .with_radii(Radii::uniform(14.0))
                .with_padding(Insets::new(10.0, 8.0, 8.0, 8.0)),
            )
            .on_click(msg)
        })
        .collect();
    Node::grid(Grid::fixed(2, cards).with_gap(8.0))
}

/// A grid of tiles (`.app-grid`): `columns` equal columns, 4px gaps.
pub fn tile_grid<Msg>(columns: usize, tiles: Vec<Node<Msg>>) -> Node<Msg> {
    Node::grid(Grid::fixed(columns, tiles).with_gap(4.0))
}

/// An app tile (`.app-cell`): a 30px glyph or 36px logo in a 44px box over a
/// 12px label, in a 12px-radius cell that takes `hover` on hover or when
/// selected.
pub fn app_tile<Msg>(icon: &AppIcon, label: &str, selected: bool, msg: Msg) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(
            Column::new(vec![icon.view(30.0, 36.0, 44.0), app_tile_label(label)])
                .with_gap(6.0)
                .with_align(Align::Center)
                .node(),
        )
        .pressable(PressStyle::Hover)
        .selected(selected)
        .with_radii(Radii::uniform(12.0))
        .with_padding(Insets::new(10.0, 4.0, 8.0, 4.0)),
    )
    .on_click(msg)
}

/// An app tile's name: one line with an ellipsis, or up to two centred
/// lines above Larger text, where one line would cut most names short.
fn app_tile_label<Msg>(label: &str) -> Node<Msg> {
    let style = TextStyle::small().with_ellipsis(true);
    let label = if crate::text::view_text_scale() > LARGE_TEXT_SCALE {
        Label::new(label)
            .with_style(style.with_align(crate::text::TextAlign::Center))
            .wrap(Some(2))
    } else {
        Label::new(label).with_style(style)
    };
    Node::label(label)
}

/// The text scale above which grids of named tiles take fewer columns
/// and wrap their names (Refract › Accessibility › Text size).
pub const LARGE_TEXT_SCALE: f32 = 1.3;

/// A 32px file-type chip (`.ficon`): a `text 2` icon on a 9px-radius
/// `hover` square.
pub fn file_icon<Msg>(icon: IconName) -> Node<Msg> {
    icon_chip(Node::icon(
        Icon::new(icon)
            .with_size(14.0)
            .with_box_size(32.0)
            .with_color(ColorToken::Text2),
    ))
}

/// A `size` folder glyph in `color`, with `emblem` (an XDG user
/// directory's glyph, see [`crate::userdirs`]) drawn on its body in
/// `emblem_color` at 40% of the size. Without an emblem it is the plain
/// folder.
pub fn folder_icon<Msg>(
    emblem: Option<IconName>,
    size: f32,
    color: ColorToken,
    emblem_color: ColorToken,
    opacity: f32,
) -> Node<Msg> {
    folder_icon_with_halo(emblem, size, color, emblem_color, opacity, false)
}

/// Like [`folder_icon`], with an optional wallpaper contrast halo on the outer
/// folder glyph.
pub fn folder_icon_with_halo<Msg>(
    emblem: Option<IconName>,
    size: f32,
    color: ColorToken,
    emblem_color: ColorToken,
    opacity: f32,
    halo: bool,
) -> Node<Msg> {
    let folder = Node::icon(
        Icon::new(IconName::Folder)
            .with_size(size)
            .with_box_size(size)
            .with_color(color)
            .with_opacity(opacity)
            .with_halo(halo),
    );
    let Some(emblem) = emblem else {
        return folder;
    };
    let emblem = Node::icon(
        Icon::new(emblem)
            .with_size((size * 0.4).round())
            .with_color(emblem_color)
            .with_opacity(opacity),
    );
    // The folder's body sits 1/16 of the glyph below its centre (the tab
    // takes the top): pad the emblem down by twice that.
    let scaled = size * crate::text::control_scale();
    Node::stack(
        Stack::new(vec![
            folder,
            Column::new(vec![emblem])
                .with_align(Align::Center)
                .with_padding(Insets::new((scaled / 8.0).round(), 0.0, 0.0, 0.0))
                .node(),
        ])
        .with_align(Align::Center, Align::Center),
    )
    .width_px(scaled)
    .height_px(scaled)
}

/// The `.ficon` chip around any 32px content (an icon or a layout diagram).
pub fn icon_chip<Msg>(content: Node<Msg>) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(content)
            .with_background(ColorToken::Hover)
            .with_radii(Radii::uniform(9.0)),
    )
    .width_px(32.0 * crate::text::control_scale())
    .height_px(32.0 * crate::text::control_scale())
}

/// A list row (`.row-btn`): a leading icon or chip, a medium title, and a
/// small `text 2` subtitle, in a 10px-radius cell that takes `hover` on
/// hover or when selected.
pub fn list_row<Msg>(
    leading: Node<Msg>,
    title: &str,
    subtitle: &str,
    selected: bool,
    msg: Msg,
) -> Node<Msg> {
    let meta = Node::column(vec![
        Node::label(
            Label::new(title).with_style(
                TextStyle::body()
                    .with_weight(FontWeight::Medium)
                    .with_ellipsis(true),
            ),
        ),
        Node::label(
            Label::new(subtitle)
                .with_style(TextStyle::caption().with_ellipsis(true))
                .secondary(),
        ),
    ])
    .grow(1.0);
    Node::panel_box(
        PanelBox::new(
            Row::new(vec![leading, meta])
                .with_gap(10.0)
                .with_align(Align::Center)
                .node(),
        )
        .pressable(PressStyle::Hover)
        .selected(selected)
        .with_radii(Radii::uniform(10.0))
        .with_padding(Insets::xy(10.0, 8.0)),
    )
    .on_click(msg)
}

/// A section header (`.sec-head`): a semibold title with an optional
/// `text 2` note on the right.
pub fn section_header<Msg>(title: &str, note: Option<&str>) -> Node<Msg> {
    let mut children =
        vec![Node::label(Label::new(title).with_style(TextStyle::label())).grow(1.0)];
    if let Some(note) = note {
        children.push(Node::label(
            Label::new(note).with_style(TextStyle::small()).secondary(),
        ));
    }
    Row::new(children).with_align(Align::End).node()
}

/// A taskbar button (`.tb-btn`): 40px high, 10px radius, `hover` on hover
/// and `press` when pressed or `on` (its panel is open).
pub fn taskbar_button<Msg>(content: Node<Msg>, padding_x: f32, on: bool) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(content)
            .pressable(PressStyle::Ghost)
            .selected(on)
            .with_radii(Radii::uniform(10.0))
            .with_padding(Insets::xy(padding_x, 0.0)),
    )
    .height_px(40.0)
}

/// How an app is drawn: its own logo when it has one, else a glyph.
#[derive(Clone, Debug, PartialEq)]
pub enum AppIcon {
    Glyph(IconName, ColorToken),
    Logo(crate::appicon::AppLogo),
}

impl AppIcon {
    /// A `glyph`-px glyph or a `logo`-px logo, centred in a `size` box.
    pub fn view<Msg>(&self, glyph: f32, logo: f32, size: f32) -> Node<Msg> {
        match self {
            Self::Glyph(name, color) => Node::icon(
                Icon::new(*name)
                    .with_size(glyph)
                    .with_box_size(size)
                    .with_color(*color),
            ),
            Self::Logo(image) => {
                let s = crate::text::control_scale();
                Node::stack(
                    Stack::new(vec![Node::app_logo(AppLogoView::new(
                        image.clone(),
                        logo * s,
                    ))])
                    .with_align(Align::Center, Align::Center),
                )
                .width_px(size * s)
                .height_px(size * s)
            }
        }
    }
}

/// A taskbar app (`.tb-app`): a 20px glyph or 24px logo in a 26px box,
/// centred in a 44×40 button, with the running indicator below.
pub fn taskbar_app<Msg>(
    icon: &AppIcon,
    running: bool,
    focused: bool,
    attention: bool,
) -> Node<Msg> {
    taskbar_app_scaled(icon, running, focused, attention, 1.0, 0.0)
}

/// Like [`taskbar_app`], scaling the icon by `scale` (`1.0..=1.35`) and
/// lifting it upward by `lift` logical pixels while keeping the running
/// indicator grounded at the bottom of the 44×40 cell.
pub fn taskbar_app_scaled<Msg>(
    icon: &AppIcon,
    running: bool,
    focused: bool,
    attention: bool,
    scale: f32,
    lift: f32,
) -> Node<Msg> {
    let scale = scale.clamp(1.0, 1.35);
    let lift = lift.clamp(0.0, 6.0);
    let mut glyph_node = icon.view(20.0 * scale, 24.0 * scale, (26.0 * scale).min(38.0));
    if lift > 0.01 {
        glyph_node = Column::new(vec![glyph_node])
            .with_padding(Insets::new(0.0, 0.0, lift * 2.0, 0.0))
            .node();
    }
    let cell = Node::stack(
        Stack::new(vec![
            glyph_node,
            Node::indicator(Indicator::new(running, focused).with_attention(attention))
                .width_px(44.0)
                .height_px(40.0),
        ])
        .with_align(Align::Center, Align::Center),
    );
    taskbar_button(cell, 0.0, false).width_px(44.0)
}

/// A workspace pill (`.ws`): 24px high, at least 24px wide, its number in
/// `text 3` (`text 2` when occupied) with a 4px dot after it when occupied.
/// The active workspace is a 36px `accent` pill with `on accent` text.
pub fn workspace_pill<Msg>(number: u32, active: bool, occupied: bool, msg: Msg) -> Node<Msg> {
    let color = if active {
        ColorToken::OnAccent
    } else if occupied {
        ColorToken::Text2
    } else {
        ColorToken::Text3
    };
    let mut children = vec![Node::label(
        Label::new(number.to_string())
            .with_style(
                TextStyle::small()
                    .with_weight(FontWeight::Semibold)
                    .with_tabular(true),
            )
            .with_color(color),
    )];
    if occupied && !active {
        children.push(
            Node::panel_box(
                PanelBox::new(Node::row(Vec::new()))
                    .with_background(ColorToken::Text2)
                    .with_radii(Radii::uniform(2.0)),
            )
            .width_px(4.0)
            .height_px(4.0),
        );
    }
    let style = if active {
        PressStyle::Accent
    } else {
        PressStyle::Hover
    };
    let mut pill = Node::panel_box(
        PanelBox::new(
            Row::new(children)
                .with_gap(4.0)
                .with_align(Align::Center)
                .with_justify(Justify::Center)
                .node(),
        )
        .pressable(style)
        .with_radii(Radii::uniform(12.0))
        .with_padding(Insets::xy(7.0, 0.0)),
    )
    .height_px(24.0 * crate::text::control_scale())
    .on_click(msg);
    pill.layout.min_width = if active { 36.0 } else { 24.0 };
    pill
}

/// Full-width phone status strip: `PHONE_STATUS_HEIGHT` (36px) tall, flush
/// edge-to-edge (`Radii::ZERO`), `22px` horizontal padding, non-floating glass,
/// holding a `left` slot and a `right` slot with `SpaceBetween`.
pub fn status_strip<Msg>(left: Node<Msg>, right: Node<Msg>) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(
            Row::new(vec![left, right])
                .with_align(Align::Center)
                .with_justify(Justify::SpaceBetween)
                .node()
                .fill_width(),
        )
        .with_radii(Radii::ZERO)
        .with_padding(Insets::xy(22.0, 0.0))
        .with_glass(WidgetGlass::Glass { floating: false }),
    )
    .height_px(crystal_renderer::Theme::PHONE_STATUS_HEIGHT as f32)
    .fill_width()
}

/// Interactive cluster inside [`status_strip`]: ghost press feedback, `8px`
/// corners, `6px` horizontal padding, `PHONE_STATUS_HEIGHT` tall.
pub fn status_strip_button<Msg>(content: Node<Msg>) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(content)
            .pressable(PressStyle::Ghost)
            .with_radii(Radii::uniform(8.0))
            .with_padding(Insets::xy(6.0, 0.0)),
    )
    .height_px(crystal_renderer::Theme::PHONE_STATUS_HEIGHT as f32)
}
