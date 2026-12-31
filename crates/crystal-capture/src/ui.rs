//! The two windows: the prompt (asked before every screenshot, recording,
//! screen share, and colour pick; never remembered), and the editor that
//! shows the frozen frame to pick a region, a window, or a colour, and to
//! annotate before copying or saving.

use crate::grab::{self, Frame, Window};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, Row};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Icon, Label, Mark, MarkShape, Markup, pill_button};
use crystal_ui::{App, Redraw, UpdateCx, ViewCx};
use std::sync::Arc;

/// What someone asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The Print key or Start: a screenshot to keep.
    Screenshot,
    /// The portal's `Screenshot` for an app.
    PortalScreenshot { app: String, interactive: bool },
    /// The portal's `PickColor` for an app.
    PickColor { app: String },
    /// A recording of the screen to a file.
    Record,
    /// The portal's `ScreenCast` for an app.
    ScreenCast { app: String },
}

impl Request {
    fn wording(&self) -> (String, &'static str) {
        let app = |app: &str| {
            if app.is_empty() {
                "An application".to_owned()
            } else {
                app.to_owned()
            }
        };
        match self {
            Self::Screenshot => ("Take a screenshot".into(), "Take Screenshot"),
            Self::PortalScreenshot { app: a, .. } => (
                format!("{} wants a screenshot of your screen.", app(a)),
                "Take Screenshot",
            ),
            Self::PickColor { app: a } => (
                format!(
                    "{} wants the colour of one point you pick. It sees only that colour.",
                    app(a)
                ),
                "Pick Colour",
            ),
            Self::Record => ("Record your screen to a video file.".into(), "Record"),
            Self::ScreenCast { app: a } => (
                format!("{} wants to view your entire screen.", app(a)),
                "Share Screen",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Area {
    #[default]
    Screen,
    Window,
    Region,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Area(Area),
    Delay(u32),
    Allow,
    Deny,
    Down(Point),
    Drag(Point),
    Up(Point),
    Tool(Tool),
    Undo,
    Copy,
    Save,
    Done,
    Cancel,
}

/// The prompt: one question, answered by Allow or Deny.
pub struct Prompt {
    pub request: Request,
    /// The part of the screen to capture (screenshots only).
    pub area: Area,
    /// Seconds to wait before the capture (screenshots only).
    pub delay: u32,
    pub allowed: bool,
}

impl Prompt {
    pub fn new(request: Request) -> Self {
        Self {
            request,
            area: Area::Screen,
            delay: 0,
            allowed: false,
        }
    }
}

impl App for Prompt {
    type Msg = Msg;

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        let (body, allow) = self.request.wording();
        let mut rows = vec![
            Row::new(vec![
                Icon::new(IconName::Display)
                    .with_size(20.0)
                    .with_color(ColorToken::Accent)
                    .into(),
                Node::label(Label::new("Screen capture").with_style(TextStyle::title())),
            ])
            .with_gap(10.0)
            .with_align(Align::Center)
            .node(),
            Node::label(Label::new(body).wrap(None)).fill_width(),
        ];
        if self.request == Request::Screenshot {
            let area = |label: &str, area: Area| {
                pill_button(None, label, self.area == area, Msg::Area(area))
            };
            rows.push(
                Row::new(vec![
                    area("Screen", Area::Screen),
                    area("Window", Area::Window),
                    area("Region", Area::Region),
                ])
                .with_gap(6.0)
                .node(),
            );
            let delay = |seconds: u32| {
                let label = if seconds == 0 {
                    "Now".to_owned()
                } else {
                    format!("In {seconds} s")
                };
                pill_button(
                    Some(IconName::Clock),
                    &label,
                    self.delay == seconds,
                    Msg::Delay(seconds),
                )
            };
            rows.push(
                Row::new(vec![delay(0), delay(3), delay(5)])
                    .with_gap(6.0)
                    .node(),
            );
        }
        rows.push(
            Node::label(
                Label::new("You are asked every time. Nothing is remembered.")
                    .with_style(TextStyle::caption())
                    .with_color(ColorToken::Text2),
            )
            .fill_width(),
        );
        rows.push(
            Row::new(vec![
                Node::button(Button::new("Cancel").on_click(Msg::Deny)),
                Node::button(Button::new(allow).primary().on_click(Msg::Allow)),
            ])
            .with_gap(10.0)
            .with_justify(Justify::End)
            .node()
            .fill_width(),
        );
        // The window is the dialog: the card spans it less the margin.
        let viewport = cx.viewport();
        crystal_ui::widgets::dialog_card(rows, 14.0, viewport.width, viewport)
            .glass(WidgetGlass::Read)
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Area(area) => self.area = area,
            Msg::Delay(delay) => self.delay = delay,
            Msg::Allow => {
                self.allowed = true;
                cx.quit();
            }
            Msg::Deny => cx.quit(),
            _ => return Redraw::None,
        }
        Redraw::View
    }

    fn on_key(
        &mut self,
        _: crystal_ui::SurfaceId,
        key: &KeyEvent,
        cx: &mut UpdateCx,
    ) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        match key.key {
            Key::Escape => Some(self.update(Msg::Deny, cx)),
            Key::Enter => Some(self.update(Msg::Allow, cx)),
            _ => None,
        }
    }
}

// ── Editor ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Pen,
    Box,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    PickRegion,
    PickWindow,
    PickColour,
    Annotate,
}

/// Where the editor's image goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Copied or saved from the editor itself (the Print key).
    Local,
    /// Handed back to the caller (the portal).
    Caller,
}

/// What the editor ended with.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Outcome {
    #[default]
    Cancelled,
    /// The image the user kept (annotated), for the portal to save.
    Image(Arc<Frame>),
    Colour((f64, f64, f64)),
    /// Saved or copied already (the Print key).
    Kept,
}

/// The pen's and the box tool's colour and width, in frame pixels.
const MARK: u32 = 0xffe5_483e;
const MARK_WIDTH: f32 = 4.0;
/// What is being picked: windows, or the region.
const PICK: u32 = 0xff2f_7cf0;
const PICK_WIDTH: f32 = 3.0;
/// Points in one stroke, and marks in all.
const MAX_POINTS: usize = 4096;
const MAX_MARKS: usize = 256;
/// Room around the image for the bar, in points.
const BAR: f32 = 56.0;

pub struct Editor {
    frame: Arc<Frame>,
    mode: Mode,
    windows: Vec<Window>,
    /// Frame pixels per logical point of the compositor's output.
    output_scale: f32,
    /// The part kept: `(x, y, width, height)` in frame pixels.
    crop: Option<(i32, i32, u32, u32)>,
    selection: Option<((f32, f32), (f32, f32))>,
    marks: Vec<Arc<Mark>>,
    drawing: Option<Arc<Mark>>,
    tool: Tool,
    viewport: Size,
    /// Copy and Save are offered (`Local`), or Share (`Caller`).
    delivery: Delivery,
    status: Option<String>,
    pub outcome: Outcome,
}

impl Editor {
    pub fn new(
        frame: Frame,
        mode: Mode,
        windows: Vec<Window>,
        output_scale: f32,
        delivery: Delivery,
    ) -> Self {
        let crop = (mode == Mode::Annotate).then_some((0, 0, frame.width, frame.height));
        Self {
            frame: Arc::new(frame),
            mode,
            windows,
            output_scale,
            crop,
            selection: None,
            marks: Vec::new(),
            drawing: None,
            tool: Tool::Pen,
            viewport: Size::new(1024.0, 700.0),
            delivery,
            status: None,
            outcome: Outcome::Cancelled,
        }
    }

    /// What is shown: the crop (or the whole frame while picking).
    fn shown(&self) -> (i32, i32, u32, u32) {
        self.crop
            .unwrap_or((0, 0, self.frame.width, self.frame.height))
    }

    /// Points per frame pixel, fitting the shown part in the window.
    fn fit(&self) -> f32 {
        let (_, _, w, h) = self.shown();
        ((self.viewport.width - 24.0) / w as f32)
            .min((self.viewport.height - BAR - 24.0) / h as f32)
            .clamp(0.05, 2.0)
    }

    /// A node-local point to frame pixels.
    fn to_frame(&self, point: Point) -> (f32, f32) {
        let (x, y, _, _) = self.shown();
        let fit = self.fit();
        (x as f32 + point.x / fit, y as f32 + point.y / fit)
    }

    /// Everything drawn over the frame, in frame pixels.
    fn overlay(&self) -> Vec<Arc<Mark>> {
        let pick = |a, b| {
            Arc::new(Mark {
                shape: MarkShape::Box(a, b),
                color: PICK,
                width: PICK_WIDTH,
            })
        };
        let mut overlay = Vec::new();
        match self.mode {
            Mode::PickWindow => {
                let s = self.output_scale;
                overlay.extend(self.windows.iter().map(|window| {
                    let (x, y) = (window.x as f32, window.y as f32);
                    pick(
                        (x * s, y * s),
                        (
                            (x + window.width as f32) * s,
                            (y + window.height as f32) * s,
                        ),
                    )
                }));
            }
            Mode::PickRegion => overlay.extend(self.selection.map(|(a, b)| pick(a, b))),
            Mode::Annotate | Mode::PickColour => {}
        }
        overlay.extend(self.marks.iter().chain(&self.drawing).cloned());
        overlay
    }

    /// The kept image with its marks drawn at full resolution.
    fn result(&self) -> Arc<Frame> {
        let (x, y, w, h) = self.shown();
        let whole = (x, y, w, h) == (0, 0, self.frame.width, self.frame.height);
        if whole && self.marks.is_empty() {
            return Arc::clone(&self.frame);
        }
        let mut image = grab::crop(&self.frame, x, y, w, h);
        let mut canvas =
            crystal_renderer::Canvas::new(&mut image.pixels, image.width, image.height);
        for mark in &self.marks {
            mark.draw(&mut canvas, (-x as f32, -y as f32), 1.0);
        }
        Arc::new(image)
    }

    fn picked(&mut self, at: (f32, f32)) {
        match self.mode {
            Mode::PickColour => {
                let (x, y) = (at.0.max(0.0) as u32, at.1.max(0.0) as u32);
                if let Some(colour) = grab::colour(&self.frame, x, y) {
                    self.outcome = Outcome::Colour(colour);
                }
            }
            Mode::PickWindow => {
                let s = self.output_scale;
                if let Some(window) = self.windows.iter().rev().find(|w| {
                    at.0 >= w.x as f32 * s
                        && at.1 >= w.y as f32 * s
                        && at.0 < (w.x as f32 + w.width as f32) * s
                        && at.1 < (w.y as f32 + w.height as f32) * s
                }) {
                    self.crop = Some((
                        (window.x as f32 * s) as i32,
                        (window.y as f32 * s) as i32,
                        (window.width as f32 * s) as u32,
                        (window.height as f32 * s) as u32,
                    ));
                    self.mode = Mode::Annotate;
                }
            }
            Mode::PickRegion | Mode::Annotate => {}
        }
    }
}

impl App for Editor {
    type Msg = Msg;

    fn on_configure(
        &mut self,
        _: crystal_ui::SurfaceId,
        size: Size,
        _: crystal_ui::geom::Scale,
        _: &crystal_ui::text::TextEngine,
        _: &mut UpdateCx,
    ) -> Redraw {
        self.viewport = size;
        Redraw::View
    }

    fn view(&self, _: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        let hint = match self.mode {
            Mode::PickRegion => "Drag over the part to keep",
            Mode::PickWindow => "Click a window",
            Mode::PickColour => "Click the colour to pick",
            Mode::Annotate => "Draw on it, then keep it",
        };
        let mut bar = vec![
            Node::label(
                Label::new(self.status.as_deref().unwrap_or(hint))
                    .with_style(TextStyle::body().with_weight(FontWeight::Medium)),
            )
            .grow(1.0),
        ];
        if self.mode == Mode::Annotate {
            bar.push(pill_button(
                None,
                "Pen",
                self.tool == Tool::Pen,
                Msg::Tool(Tool::Pen),
            ));
            bar.push(pill_button(
                None,
                "Box",
                self.tool == Tool::Box,
                Msg::Tool(Tool::Box),
            ));
            bar.push(pill_button(None, "Undo", false, Msg::Undo));
            if self.delivery == Delivery::Local {
                bar.push(Node::button(Button::new("Copy").on_click(Msg::Copy)));
                bar.push(Node::button(
                    Button::new("Save").primary().on_click(Msg::Save),
                ));
            } else {
                bar.push(Node::button(
                    Button::new("Share").primary().on_click(Msg::Done),
                ));
            }
        }
        bar.push(Node::button(
            Button::new(match self.delivery {
                Delivery::Local => "Close",
                Delivery::Caller => "Cancel",
            })
            .on_click(Msg::Cancel),
        ));
        let (_, _, w, h) = self.shown();
        let fit = self.fit();
        let image = Markup {
            image: Arc::clone(&self.frame),
            crop: self.shown(),
            marks: self.overlay(),
            description: "The screenshot",
        }
        .node()
        .width_px(w as f32 * fit)
        .height_px(h as f32 * fit)
        .on_pointer_down(Msg::Down)
        .on_pointer_drag(Msg::Drag)
        .on_pointer_up(Msg::Up);
        Column::new(vec![
            Row::new(bar)
                .with_gap(8.0)
                .with_align(Align::Center)
                .node()
                .fill_width(),
            Column::new(vec![image])
                .with_align(Align::Center)
                .with_justify(Justify::Center)
                .node()
                .fill_width()
                .grow(1.0),
        ])
        .with_gap(8.0)
        .with_padding(Insets::all(12.0))
        .node()
        .fill_width()
        .fill_height()
        // Text over the bare window would run into what lies behind it.
        .glass(WidgetGlass::Read)
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Down(point) => {
                let at = self.to_frame(point);
                match self.mode {
                    Mode::PickRegion => self.selection = Some((at, at)),
                    Mode::Annotate => {
                        self.drawing = Some(Arc::new(Mark {
                            shape: match self.tool {
                                Tool::Pen => MarkShape::Stroke(vec![at]),
                                Tool::Box => MarkShape::Box(at, at),
                            },
                            color: MARK,
                            width: MARK_WIDTH,
                        }));
                    }
                    Mode::PickColour | Mode::PickWindow => {
                        self.picked(at);
                        if matches!(self.outcome, Outcome::Colour(_)) {
                            cx.quit();
                            return Redraw::None;
                        }
                    }
                }
            }
            Msg::Drag(point) => {
                let at = self.to_frame(point);
                if self.mode == Mode::PickRegion
                    && let Some((_, end)) = &mut self.selection
                {
                    *end = at;
                } else if let Some(drawing) = &mut self.drawing {
                    match &mut Arc::make_mut(drawing).shape {
                        MarkShape::Stroke(points) if points.len() < MAX_POINTS => points.push(at),
                        MarkShape::Stroke(_) => return Redraw::None,
                        MarkShape::Box(_, end) => *end = at,
                    }
                } else {
                    return Redraw::None;
                }
            }
            Msg::Up(_) => {
                if self.mode == Mode::PickRegion
                    && let Some((a, b)) = self.selection.take()
                {
                    let (x0, y0) = (a.0.min(b.0).max(0.0), a.1.min(b.1).max(0.0));
                    let (w, h) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
                    if w >= 4.0 && h >= 4.0 {
                        self.crop = Some((x0 as i32, y0 as i32, w as u32, h as u32));
                        self.mode = Mode::Annotate;
                    }
                } else if let Some(mark) = self.drawing.take()
                    && self.marks.len() < MAX_MARKS
                {
                    self.marks.push(mark);
                }
            }
            Msg::Tool(tool) => self.tool = tool,
            Msg::Undo => {
                self.marks.pop();
            }
            Msg::Copy => match grab::png(&self.result()) {
                Ok(png) => {
                    cx.set_clipboard_data(vec!["image/png".into()], png);
                    self.status = Some("Copied".into());
                    self.outcome = Outcome::Kept;
                }
                Err(error) => self.status = Some(format!("Cannot copy: {error}")),
            },
            Msg::Save => match crate::save(&self.result()) {
                Ok(path) => {
                    self.status = Some(format!("Saved to {}", path.display()));
                    self.outcome = Outcome::Kept;
                }
                Err(error) => self.status = Some(format!("Cannot save: {error}")),
            },
            Msg::Done => {
                self.outcome = Outcome::Image(self.result());
                cx.quit();
                return Redraw::None;
            }
            Msg::Cancel => {
                if !matches!(self.outcome, Outcome::Kept) {
                    self.outcome = Outcome::Cancelled;
                }
                cx.quit();
                return Redraw::None;
            }
            _ => return Redraw::None,
        }
        Redraw::View
    }

    fn on_key(
        &mut self,
        _: crystal_ui::SurfaceId,
        key: &KeyEvent,
        cx: &mut UpdateCx,
    ) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        match key.key {
            Key::Escape => Some(self.update(Msg::Cancel, cx)),
            Key::Enter if self.mode == Mode::Annotate && self.delivery == Delivery::Caller => {
                Some(self.update(Msg::Done, cx))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        Frame {
            width: 40,
            height: 30,
            pixels: vec![0xff00_0000; 1200],
        }
    }

    /// A frame with nothing drawn on it is kept as it is, not copied, and
    /// marks land where they were drawn, inside the crop.
    #[test]
    fn the_result_is_the_crop_with_its_marks() {
        let mut editor = Editor::new(frame(), Mode::Annotate, Vec::new(), 1.0, Delivery::Local);
        assert!(Arc::ptr_eq(&editor.result(), &editor.frame));
        let mark = |shape| {
            Arc::new(Mark {
                shape,
                color: MARK,
                width: MARK_WIDTH,
            })
        };
        editor.marks = vec![
            mark(MarkShape::Box((12.0, 12.0), (20.0, 18.0))),
            // Off the image: clipped, not a panic.
            mark(MarkShape::Stroke(vec![(-50.0, -5.0), (90.0, 70.0)])),
        ];
        editor.crop = Some((10, 10, 20, 10));
        let result = editor.result();
        assert_eq!((result.width, result.height), (20, 10));
        assert_eq!(result.pixels[2 * 20 + 5], MARK);
        assert_eq!(editor.frame.pixels[12 * 40 + 15], 0xff00_0000);
    }

    #[test]
    fn picking_a_window_crops_to_it_at_the_output_scale() {
        let window = Window {
            x: 5,
            y: 5,
            width: 10,
            height: 5,
            title: "w".into(),
        };
        let mut editor = Editor::new(
            frame(),
            Mode::PickWindow,
            vec![window],
            2.0,
            Delivery::Local,
        );
        editor.picked((12.0, 12.0));
        assert_eq!(editor.mode, Mode::Annotate);
        assert_eq!(editor.crop, Some((10, 10, 20, 10)));
        assert_eq!(editor.result().width, 20);
    }
}
