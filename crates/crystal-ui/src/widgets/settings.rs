//! Shared building blocks for inset settings pages.
use crate::geom::{Insets, Radii};
use crate::icon::IconName;
use crate::layout::{Align, Column, PanelBox, PressStyle, Row, Scroll, Stack};
use crate::text::{FontWeight, TextStyle, TextWrap};
use crate::theme::{ColorToken, WidgetGlass};
use crate::tree::Node;
use crate::widgets::{Button, Divider, Icon, Label};

pub fn group<M>(rows: Vec<Node<M>>) -> Node<M> {
    let rows = rows
        .into_iter()
        .enumerate()
        .flat_map(|(i, row)| {
            (i != 0)
                .then(|| Node::divider(Divider::horizontal().with_inset(14.0)))
                .into_iter()
                .chain([row])
        })
        .collect();
    Node::panel_box(
        PanelBox::new(Node::column(rows))
            .with_glass(WidgetGlass::Panel)
            .with_radii(Radii::uniform(14.0)),
    )
    .fill_width()
}

pub fn value<M>(value: impl Into<String>) -> Node<M> {
    Node::label(
        Label::new(value)
            .secondary()
            .with_style(TextStyle::body().with_ellipsis(true)),
    )
}

/// A labelled row; a switch or slider in it is named by `label` for
/// assistive technology ([`Node::named`]).
pub fn row<M>(label: &str, control: Node<M>) -> Node<M> {
    Row::new(vec![
        Node::label(Label::new(label).with_style(TextStyle::body().with_ellipsis(true))).grow(1.0),
        control.named(label),
    ])
    .with_align(Align::Center)
    .with_gap(10.0)
    .node()
    .padding(Insets::xy(14.0, 0.0))
    .height_px(44.0 * crate::text::control_scale())
    .fill_width()
}

/// A label over its control, named as in [`row`].
pub fn stacked_row<M>(label: &str, control: Node<M>) -> Node<M> {
    Column::new(vec![
        Node::label(Label::new(label).with_style(TextStyle::body().with_ellipsis(true))),
        control.named(label),
    ])
    .with_gap(8.0)
    .node()
    .padding(Insets::xy(14.0, 9.0))
    .fill_width()
}

pub fn footnote<M>(text: &str) -> Node<M> {
    let mut node = Node::label(
        Label::new(text)
            .secondary()
            .with_style(TextStyle::note().with_wrap(TextWrap::Word)),
    )
    .padding(Insets::xy(6.0, 0.0));
    node.layout.max_width = Some(content_width(400.0));
    node
}

pub fn hero<M>(graphic: Node<M>, title: &str, subtitle: &str) -> Node<M> {
    Column::new(vec![
        graphic,
        Node::label(
            Label::new(title).with_style(
                TextStyle::body()
                    .with_size(24.0)
                    .with_weight(FontWeight::Bold)
                    .with_ellipsis(true),
            ),
        ),
        value(subtitle),
    ])
    .with_align(Align::Center)
    .with_gap(6.0)
    .node()
    .fill_width()
}

fn lerp_premul(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let ch = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 255) as f32;
        let cb = ((b >> shift) & 255) as f32;
        ((ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

#[derive(Clone, Copy, Debug)]
struct SwitchTrack {
    progress: f32,
}

impl crate::widgets::CustomWidget for SwitchTrack {
    fn tag(&self) -> u64 {
        0x5357
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn diff(
        &self,
        next: &dyn crate::widgets::CustomWidget,
        _: crate::geom::Rect,
    ) -> crate::widgets::CustomDiff {
        use crate::widgets::CustomDiff;
        match next.as_any().downcast_ref::<Self>() {
            Some(other) if (other.progress - self.progress).abs() <= f32::EPSILON => {
                CustomDiff::None
            }
            _ => CustomDiff::PaintAll,
        }
    }
    fn measure(
        &self,
        c: crate::geom::Constraints,
        _: crate::geom::Scale,
        _: crate::event::Breakpoint,
        _: &crate::text::TextEngine,
        _: &crate::theme::Theme,
    ) -> crate::geom::Size {
        let s = crate::text::control_scale();
        c.constrain(crate::geom::Size::new(38.0 * s, 22.0 * s))
    }
    fn paint(
        &self,
        canvas: &mut crystal_renderer::Canvas<'_>,
        rect: crate::geom::Rect,
        scale: crate::geom::Scale,
        _: crate::event::Breakpoint,
        _: &crate::tree::WidgetState,
        theme: &crate::theme::Theme,
        _: &mut crate::text::TextEngine,
        _: &mut crate::icon::IconCache,
    ) {
        let p = self.progress.clamp(0.0, 1.0);
        let track_color = lerp_premul(
            theme.color(ColorToken::Press),
            theme.color(ColorToken::Accent),
            p,
        );
        let knob_color = lerp_premul(
            theme.color(ColorToken::Text2),
            theme.color(ColorToken::OnAccent),
            p,
        );
        // Drawn in proportion to its height, which grows with the text.
        let k = (rect.height / 22.0).max(0.1);
        canvas.rounded_fill_corners(
            scale.to_physical_rect(rect),
            Radii::uniform(12.0 * k).to_physical(scale),
            track_color,
        );
        let (inset, size) = (3.0 * k, 18.0 * k);
        let travel = (rect.width - inset * 2.0 - size).max(0.0);
        let knob = crate::geom::Rect::new(
            rect.x + inset + travel * p,
            rect.y + (rect.height - size) * 0.5,
            size,
            size,
        );
        canvas.rounded_fill_corners(
            scale.to_physical_rect(knob),
            Radii::uniform(size / 2.0).to_physical(scale),
            knob_color,
        );
    }
}

pub fn switch_animated<M>(progress: f32, msg: M) -> Node<M> {
    let progress = progress.clamp(0.0, 1.0);
    Node::custom(std::sync::Arc::new(SwitchTrack { progress }))
        .width_px(42.0 * crate::text::control_scale())
        .height_px(24.0 * crate::text::control_scale())
        .on_click(msg)
        .semantics(
            crate::a11y::Semantics::role(crate::a11y::Role::Toggle).with_checked(progress >= 0.5),
        )
}

pub fn switch<M>(on: bool, msg: M) -> Node<M> {
    switch_animated(if on { 1.0 } else { 0.0 }, msg)
}

pub fn select<M>(current: &str, open: M) -> Node<M> {
    Node::button(
        Button::new(current)
            .with_icon(IconName::ChevronRight)
            .on_click(open),
    )
    .height_px(30.0 * crate::text::control_scale())
}

pub fn category<M>(
    name: &str,
    icon: IconName,
    color: ColorToken,
    selected: bool,
    phone: bool,
    msg: M,
) -> Node<M> {
    let fg = if selected {
        ColorToken::OnAccent
    } else {
        ColorToken::Text
    };
    // Rows grow with the text (icons do on their own) so the padding
    // stays even.
    let scale = crate::text::control_scale();
    let mut children = vec![
        Node::icon(
            Icon::new(icon)
                .with_size(if phone { 17.0 } else { 15.0 })
                .with_box_size(20.0)
                .with_color(if selected { fg } else { color }),
        ),
        Node::label(
            Label::new(name)
                .with_color(fg)
                .with_style(TextStyle::body().with_ellipsis(true)),
        )
        .grow(1.0),
    ];
    if phone {
        children.push(Node::icon(
            Icon::new(IconName::ChevronRight)
                .with_size(10.0)
                .with_color(ColorToken::Text3),
        ));
    }
    Node::panel_box(
        PanelBox::new(
            Row::new(children)
                .with_align(Align::Center)
                .with_gap(8.0)
                .node(),
        )
        .pressable(if selected {
            PressStyle::Accent
        } else {
            PressStyle::Hover
        })
        .with_padding(Insets::xy(if phone { 14.0 } else { 8.0 }, 0.0))
        .with_radii(Radii::uniform(8.0)),
    )
    .height_px(if phone { 46.0 } else { 30.0 } * scale)
    .fill_width()
    .on_click(msg)
}

/// Width of a settings-style sidebar (Refract).
pub const SIDEBAR_WIDTH: f32 = 220.0;

/// A sidebar `base` px wide at the default text size, widened for larger
/// text (1.6× at double) so its labels keep fitting.
pub fn sidebar_width(base: f32) -> f32 {
    content_width(base)
}

/// A page column or paragraph `base` px wide at the default text size,
/// widened like [`sidebar_width`] so larger text keeps its line lengths
/// close (WCAG 1.4.4 without squeezed columns).
pub fn content_width(base: f32) -> f32 {
    base * (1.0 + (crate::text::control_scale() - 1.0) * 0.6)
}

/// A `width`-wide sidebar glass: `content` scrolls, and a vertical divider
/// closes its trailing edge.
pub fn sidebar<M>(content: Node<M>, width: f32) -> Node<M> {
    sidebar_with_footer(content, None, width)
}

/// [`sidebar`] with `footer` pinned under the scrolling `content`.
pub fn sidebar_with_footer<M>(content: Node<M>, footer: Option<Node<M>>, width: f32) -> Node<M> {
    let scroll = Node::scroll(Scroll::vertical(content))
        .grow(1.0)
        .fill_height();
    let rail = match footer {
        Some(footer) => Node::column(vec![scroll, footer]).grow(1.0).fill_height(),
        None => scroll,
    };
    Node::row(vec![rail, Node::divider(Divider::vertical()).fill_height()])
        .width_px(width)
        .fill_height()
        .glass(WidgetGlass::Sidebar)
}

pub fn toolbar_back<M>(label: &str, msg: M) -> Node<M> {
    let content = Row::new(vec![
        Node::icon(
            Icon::new(IconName::ChevronLeft)
                .with_size(12.0 * crate::text::control_scale())
                .with_color(ColorToken::Accent),
        ),
        Node::label(Label::new(label).with_color(ColorToken::Accent)),
    ])
    .with_gap(4.0)
    .with_align(Align::Center)
    .node();
    Node::panel_box(
        PanelBox::new(content)
            .pressable(PressStyle::Hover)
            .with_radii(Radii::uniform(8.0))
            .with_padding(Insets::xy(5.0, 0.0)),
    )
    .height_px(32.0 * crate::text::control_scale())
    .on_click(msg)
}

pub fn toolbar<M>(leading: Vec<Node<M>>, title: &str, compact: bool) -> Node<M> {
    let title = Node::label(
        Label::new(title).with_style(
            TextStyle::body()
                .with_size(if compact { 16.0 } else { 15.0 })
                .with_weight(FontWeight::Semibold)
                .with_ellipsis(true),
        ),
    );
    let leading = Row::new(leading)
        .with_align(Align::Center)
        .with_gap(4.0)
        .node();
    let bar = if compact {
        Node::stack(
            Stack::new(vec![
                title.padding(Insets::xy(88.0, 0.0)),
                Node::stack(Stack::new(vec![leading]).with_align(Align::Start, Align::Center))
                    .fill_width(),
            ])
            .with_align(Align::Center, Align::Center),
        )
    } else {
        Row::new(vec![leading, title.grow(1.0)])
            .with_align(Align::Center)
            .with_gap(8.0)
            .node()
    };
    bar.padding(Insets::xy(12.0, 0.0))
        .height_px(44.0 * crate::text::control_scale())
        .fill_width()
}

#[derive(Clone, Debug, PartialEq)]
enum Meter {
    Gauge(f32),
    Segments(Vec<(f32, ColorToken)>),
    Signal(u8),
}

impl crate::widgets::CustomWidget for Meter {
    fn tag(&self) -> u64 {
        0x534d
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn diff(
        &self,
        next: &dyn crate::widgets::CustomWidget,
        _: crate::geom::Rect,
    ) -> crate::widgets::CustomDiff {
        use crate::widgets::CustomDiff;
        if next.as_any().downcast_ref::<Self>() == Some(self) {
            CustomDiff::None
        } else {
            CustomDiff::PaintAll
        }
    }
    fn measure(
        &self,
        c: crate::geom::Constraints,
        _: crate::geom::Scale,
        _: crate::event::Breakpoint,
        _: &crate::text::TextEngine,
        _: &crate::theme::Theme,
    ) -> crate::geom::Size {
        c.constrain(crate::geom::Size::new(32.0, 12.0))
    }
    fn paint(
        &self,
        canvas: &mut crystal_renderer::Canvas<'_>,
        rect: crate::geom::Rect,
        scale: crate::geom::Scale,
        _: crate::event::Breakpoint,
        _: &crate::tree::WidgetState,
        theme: &crate::theme::Theme,
        _: &mut crate::text::TextEngine,
        _: &mut crate::icon::IconCache,
    ) {
        use crate::geom::Rect;
        let mut fill = |x, y, w, h, token| {
            canvas.rounded_fill(
                scale.to_physical_rect(Rect::new(rect.x + x, rect.y + y, w, h)),
                scale.to_physical_u32(2.0),
                theme.color(token),
            );
        };
        match self {
            Self::Gauge(level) => {
                fill(0.0, 2.0, rect.width, 8.0, ColorToken::Press);
                fill(0.0, 2.0, rect.width * level, 8.0, ColorToken::Accent);
                fill(
                    rect.width * 0.45,
                    0.0,
                    rect.width * 0.10,
                    12.0,
                    ColorToken::Edge,
                );
                fill(
                    (rect.width - 4.0).max(0.0) * level,
                    0.0,
                    4.0,
                    12.0,
                    ColorToken::Text,
                );
            }
            Self::Segments(segments) => {
                fill(0.0, 2.0, rect.width, 8.0, ColorToken::Press);
                let mut start: f32 = 0.0;
                for &(fraction, color) in segments {
                    let fraction = fraction.clamp(0.0, 1.0 - start);
                    if fraction <= 0.0 {
                        continue;
                    }
                    fill(rect.width * start, 2.0, rect.width * fraction, 8.0, color);
                    start += fraction;
                }
            }
            Self::Signal(level) => {
                // Bars in proportion to the box, which grows with the text.
                let k = rect.height / 12.0;
                for i in 0..4 {
                    let height = f32::from(i + 1) * 3.0 * k;
                    fill(
                        f32::from(i) * 5.0 * k,
                        12.0 * k - height,
                        3.0 * k,
                        height,
                        if i < *level {
                            ColorToken::Accent
                        } else {
                            ColorToken::Press
                        },
                    );
                }
            }
        }
    }
}

pub fn gauge<M>(level: f32) -> Node<M> {
    Node::custom(std::sync::Arc::new(Meter::Gauge(level.clamp(0.0, 1.0))))
        .fill_width()
        .height_px(12.0)
}

pub fn segmented_bar<M>(segments: &[(f32, ColorToken)]) -> Node<M> {
    Node::custom(std::sync::Arc::new(Meter::Segments(
        segments.iter().copied().take(16).collect(),
    )))
    .fill_width()
    .height_px(12.0)
}

pub fn usage_bar<M>(fraction: f32) -> Node<M> {
    segmented_bar(&[(fraction, ColorToken::Accent)])
}

pub fn signal_bars<M>(level: u8) -> Node<M> {
    Node::custom(std::sync::Arc::new(Meter::Signal(level)))
        .width_px(19.0 * crate::text::control_scale())
        .height_px(12.0 * crate::text::control_scale())
}

pub fn segmented<M>(options: impl IntoIterator<Item = (&'static str, bool, M)>) -> Node<M> {
    Row::new(
        options
            .into_iter()
            .map(|(label, selected, msg)| {
                let button = Button::new(label).on_click(msg);
                Node::button(if selected { button.primary() } else { button }).grow(1.0)
            })
            .collect(),
    )
    .with_gap(4.0)
    .node()
}

/// Accent choices are theme inputs, resolved to the resulting theme's accent.
pub fn swatches<M>(current: &str, select: impl Fn(&'static str) -> M) -> Node<M> {
    let choices = [
        ("system", None),
        ("#7b5cff", Some(0x7b5cff)),
        ("#d9407a", Some(0xd9407a)),
        ("#e0702a", Some(0xe0702a)),
        ("#16a072", Some(0x16a072)),
        ("#5b6474", Some(0x5b6474)),
    ];
    Row::new(
        choices
            .into_iter()
            .map(|(id, rgb)| {
                let s = crate::text::control_scale();
                let dot = Node::panel_box(
                    PanelBox::new(Node::column(vec![]))
                        .with_background(ColorToken::AccentChoice(rgb))
                        .with_radii(Radii::uniform(12.0 * s)),
                )
                .width_px(24.0 * s)
                .height_px(24.0 * s);
                Node::panel_box(
                    PanelBox::new(dot)
                        .with_padding(Insets::all(2.0 * s))
                        .with_radii(Radii::uniform(14.0 * s))
                        .pressable(PressStyle::Field)
                        .selected(current == id),
                )
                .width_px(28.0 * s)
                .height_px(28.0 * s)
                .on_click(select(id))
            })
            .collect(),
    )
    .with_gap(5.0)
    .node()
}

const THUMB_WIDTH: u32 = 96;
const THUMB_HEIGHT: u32 = 48;

#[derive(Debug)]
struct WallpaperPreview {
    preset: crystal_config::WallpaperPreset,
    label: String,
}

impl WallpaperPreview {
    fn sample(&self) -> &(Vec<u32>, crate::theme::Tokens) {
        // The six lazily generated thumbnails share a fixed 108 KiB budget.
        static CACHE: [std::sync::OnceLock<(Vec<u32>, crate::theme::Tokens)>; 6] =
            [const { std::sync::OnceLock::new() }; 6];
        CACHE[self.preset as usize].get_or_init(|| {
            let pixels = crate::wallpaper::pixels(THUMB_WIDTH, THUMB_HEIGHT, self.preset.as_str());
            let luma = pixels
                .iter()
                .map(|&pixel| {
                    crystal_renderer::rgb_luma([
                        (pixel >> 16) as u8,
                        (pixel >> 8) as u8,
                        pixel as u8,
                    ])
                })
                .sum::<f32>()
                / pixels.len() as f32;
            (pixels, crate::theme::Tokens::derive(luma, None, None, true))
        })
    }
}

impl crate::widgets::CustomWidget for WallpaperPreview {
    fn tag(&self) -> u64 {
        0x5750
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn diff(
        &self,
        next: &dyn crate::widgets::CustomWidget,
        _: crate::geom::Rect,
    ) -> crate::widgets::CustomDiff {
        use crate::widgets::CustomDiff;
        match next.as_any().downcast_ref::<Self>() {
            Some(next) if next.preset == self.preset && next.label == self.label => {
                CustomDiff::None
            }
            _ => CustomDiff::PaintAll,
        }
    }
    fn measure(
        &self,
        c: crate::geom::Constraints,
        _: crate::geom::Scale,
        _: crate::event::Breakpoint,
        _: &crate::text::TextEngine,
        _: &crate::theme::Theme,
    ) -> crate::geom::Size {
        c.constrain(crate::geom::Size::new(128.0, 64.0))
    }
    fn paint(
        &self,
        canvas: &mut crystal_renderer::Canvas<'_>,
        rect: crate::geom::Rect,
        scale: crate::geom::Scale,
        _: crate::event::Breakpoint,
        _: &crate::tree::WidgetState,
        theme: &crate::theme::Theme,
        text: &mut crate::text::TextEngine,
        _: &mut crate::icon::IconCache,
    ) {
        let (pixels, tokens) = self.sample();
        let px = scale.to_physical_rect(rect);
        canvas.blit_scaled(
            px.x,
            px.y,
            px.width,
            px.height,
            THUMB_WIDTH,
            THUMB_HEIGHT,
            pixels,
            false,
            scale.to_physical_u32(10.0),
            crystal_renderer::RoundCorners::All,
            None,
        );
        if !self.label.is_empty() {
            let style = TextStyle::caption()
                .with_weight(FontWeight::Semibold)
                .with_ellipsis(true)
                .with_size(12.0 * theme.text_scale());
            // The name's box grows with the text so it is never clipped.
            let k = crate::text::control_scale();
            let label = crate::geom::Rect::new(
                rect.x + 8.0 * k,
                rect.y + rect.height - 22.0 * k,
                (rect.width - 16.0 * k).max(0.0),
                20.0 * k,
            );
            let layout = text.layout_text(&self.label, style, Some(label.width), scale);
            text.draw_layout(
                canvas,
                scale.to_physical_rect(label),
                &layout,
                style.align,
                tokens.text,
            );
        }
    }
}

pub fn wallpaper_tile<M>(
    preset: crystal_config::WallpaperPreset,
    label: &str,
    selected: bool,
    msg: M,
) -> Node<M> {
    Node::panel_box(
        PanelBox::new(
            Node::custom(std::sync::Arc::new(WallpaperPreview {
                preset,
                label: label.into(),
            }))
            .fill_width()
            .height_px(68.0 * crate::text::control_scale()),
        )
        .with_radii(Radii::uniform(12.0))
        .pressable(PressStyle::Field)
        .selected(selected)
        .with_padding(Insets::all(2.0)),
    )
    .fill_width()
    .on_click(msg)
}

pub fn wallpaper_preview<M>(configured: &str) -> Node<M> {
    if let Some(preset) = crystal_config::WallpaperPreset::parse(configured) {
        Node::custom(std::sync::Arc::new(WallpaperPreview {
            preset,
            label: String::new(),
        }))
        .width_px(192.0)
        .height_px(90.0)
    } else {
        Node::icon(Icon::new(IconName::Image).with_size(48.0))
    }
}

/// One-level push navigation for compact settings. The host builds the list
/// when there is no detail and otherwise builds the selected detail only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushStack<T> {
    detail: Option<T>,
}

impl<T> PushStack<T> {
    pub fn new(detail: Option<T>) -> Self {
        Self { detail }
    }

    pub fn detail(&self) -> Option<&T> {
        self.detail.as_ref()
    }

    pub fn push(&mut self, detail: T) {
        self.detail = Some(detail);
    }

    pub fn pop(&mut self) {
        self.detail = None;
    }
}

pub fn icon_row<M>(label: &str, icon: IconName, color: ColorToken, control: Node<M>) -> Node<M> {
    Row::new(vec![
        Node::icon(
            Icon::new(icon)
                .with_size(16.0)
                .with_box_size(20.0)
                .with_color(color),
        ),
        Node::label(Label::new(label).with_style(TextStyle::body().with_ellipsis(true))).grow(1.0),
        control,
    ])
    .with_align(Align::Center)
    .with_gap(8.0)
    .node()
    .padding(Insets::xy(14.0, 0.0))
    .height_px(44.0 * crate::text::control_scale())
    .fill_width()
}

/// A settings row preceded by a 10px colour dot (e.g. Storage categories).
pub fn color_dot_row<M>(label: &str, color: ColorToken, control: Node<M>) -> Node<M> {
    let dot = Node::panel_box(
        PanelBox::new(Node::column(vec![]))
            .with_background(color)
            .with_radii(Radii::uniform(5.0)),
    )
    .width_px(10.0 * crate::text::control_scale())
    .height_px(10.0 * crate::text::control_scale());
    Row::new(vec![
        dot,
        Node::label(Label::new(label).with_style(TextStyle::body().with_ellipsis(true))).grow(1.0),
        control,
    ])
    .with_align(Align::Center)
    .with_gap(10.0)
    .node()
    .padding(Insets::xy(14.0, 0.0))
    .height_px(44.0 * crate::text::control_scale())
    .fill_width()
}

/// Hero block for the Storage page: bold used total, secondary capacity line,
/// and a segmented usage bar across the full column width.
pub fn storage_hero<M>(used: &str, detail: &str, segments: &[(f32, ColorToken)]) -> Node<M> {
    Column::new(vec![
        Node::label(
            Label::new(used).with_style(
                TextStyle::body()
                    .with_size(24.0)
                    .with_weight(FontWeight::Bold),
            ),
        ),
        value(detail),
        segmented_bar(segments),
    ])
    .with_gap(6.0)
    .node()
    .padding(Insets::xy(4.0, 2.0))
    .fill_width()
}

/// A two-line row for a network or device (`.net-row` in the demo): a
/// leading glyph or meter, the name, a status line in `text 2`, and
/// trailing controls. With `msg` the whole row is pressable.
pub fn detail_row<M>(
    leading: Node<M>,
    title: &str,
    subtitle: &str,
    trailing: Vec<Node<M>>,
    msg: Option<M>,
) -> Node<M> {
    let meta = Node::column(vec![
        Node::label(Label::new(title).with_style(TextStyle::body().with_ellipsis(true))),
        Node::label(
            Label::new(subtitle)
                .secondary()
                .with_style(TextStyle::note().with_ellipsis(true)),
        ),
    ])
    .grow(1.0);
    let mut children = vec![leading, meta];
    children.extend(trailing);
    let content = Row::new(children)
        .with_align(Align::Center)
        .with_gap(10.0)
        .node();
    let mut node = match msg {
        Some(msg) => Node::panel_box(
            PanelBox::new(content)
                .pressable(PressStyle::Hover)
                .with_radii(Radii::uniform(10.0))
                .with_padding(Insets::xy(14.0, 0.0)),
        )
        .on_click(msg),
        None => content.padding(Insets::xy(14.0, 0.0)),
    };
    node = node
        .height_px(52.0 * crate::text::control_scale())
        .fill_width();
    node
}

/// A round tinted glyph for a device row (headphones, keyboard, mouse).
pub fn device_glyph<M>(icon: IconName, active: bool) -> Node<M> {
    Node::panel_box(
        PanelBox::new(Node::icon(
            Icon::new(icon)
                .with_size(14.0)
                .with_box_size(16.0)
                .with_color(if active {
                    ColorToken::OnAccent
                } else {
                    ColorToken::Text2
                }),
        ))
        .with_background(if active {
            ColorToken::Accent
        } else {
            ColorToken::Hover
        })
        .with_radii(Radii::uniform(15.0))
        .with_padding(Insets::all(7.0)),
    )
    .width_px(30.0 * crate::text::control_scale())
    .height_px(30.0 * crate::text::control_scale())
}
