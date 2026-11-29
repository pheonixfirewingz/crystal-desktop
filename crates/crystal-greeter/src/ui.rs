//! The login screen: the people who can log in, a password field, the
//! session to start, the clock, and power buttons, over the default
//! wallpaper. It runs as the greeter user inside `crystal-comp --kiosk` and
//! asks the daemon to check passwords; it never sees anyone's session.

use crate::config::{self, Person, Session};
use crate::wire;
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixStream;
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point, Radii, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row, Stack};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, Button, EditorPointer, IconButton, Label, TextField, Thumbnail, prompt_field,
};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAEMON: u32 = 1;
const CARD_WIDTH: f32 = 380.0;
const AVATAR: f32 = 72.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Person(usize),
    Session(usize),
    Submit,
    Back,
    Power(&'static str),
    FieldPress(Point),
    FieldDrag(Point),
    Noop,
}

/// Where the login stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Typing the password for the selected person.
    Password,
    /// The daemon is checking.
    Checking,
    /// PAM asks something more (a code, a new password).
    Prompt { secret: bool, text: String },
    /// Logged in; the session is starting.
    Starting,
}

pub struct Greeter {
    daemon: Option<UnixStream>,
    reader: wire::Reader,
    people: Vec<Person>,
    avatars: Vec<Option<Arc<Thumbnail>>>,
    active: Vec<String>,
    selected: usize,
    sessions: Vec<Session>,
    session: usize,
    step: Step,
    field: TextField,
    /// The password typed before the daemon asked for it.
    pending: Option<String>,
    message: Option<(String, bool)>,
    switching: bool,
    background: Option<(Size, Arc<Thumbnail>)>,
    clock: (String, String),
    next_minute: Option<Instant>,
    focused: bool,
}

fn read_clock() -> ((String, String), Option<Instant>) {
    let Some(time) = crystal_sys::time::local_time() else {
        return ((String::new(), String::new()), None);
    };
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let weekday = DAYS[weekday(time.year, time.month, time.day)];
    let month = MONTHS[(time.month.max(1) as usize - 1) % 12];
    let next = Instant::now() + Duration::from_secs(u64::from(60 - time.second.min(59)));
    (
        (
            format!("{:02}:{:02}", time.hour, time.minute),
            format!("{weekday} {} {month}", time.day),
        ),
        Some(next),
    )
}

/// Day of the week, 0 for Sunday (Sakamoto's method).
pub fn weekday(year: i32, month: u32, day: u32) -> usize {
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let month = month.clamp(1, 12);
    let year = if month < 3 { year - 1 } else { year };
    let value =
        year + year / 4 - year / 100 + year / 400 + OFFSETS[month as usize - 1] + day as i32;
    value.rem_euclid(7) as usize
}

/// Friendlier words for PAM's failures.
pub fn explain(reason: &str) -> String {
    let lower = reason.to_lowercase();
    if lower.contains("authentication failure") || lower.contains("auth") && lower.contains("fail")
    {
        "That password is not right. Try again.".into()
    } else if lower.contains("expired") {
        "Your account has expired. Ask an administrator.".into()
    } else if lower.contains("permission denied") || lower.contains("not permitted") {
        "This account may not log in here.".into()
    } else if lower.contains("maximum number of tries") || lower.contains("locked") {
        "Too many tries. Wait a moment, then try again.".into()
    } else {
        reason.to_owned()
    }
}

impl Greeter {
    pub fn new() -> Self {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        let people = config::people(&read("/etc/passwd"), &read("/etc/login.defs"));
        let avatars = people
            .iter()
            .map(|person| {
                person.avatar.as_deref().and_then(|path| {
                    Thumbnail::load_png(path, 2 * AVATAR as u32, 2 * AVATAR as u32).ok()
                })
            })
            .collect();
        let socket =
            std::env::var("CRYSTAL_GREETER_SOCKET").unwrap_or_else(|_| config::SOCKET.into());
        let mut daemon = UnixStream::connect(socket).ok();
        if let Some(stream) = &mut daemon {
            let _ = wire::send(stream, &["hello"]);
            let _ = stream.set_nonblocking(true);
        }
        let (clock, next_minute) = read_clock();
        Self {
            daemon,
            reader: wire::Reader::default(),
            field: TextField::password(),
            people,
            avatars,
            active: Vec::new(),
            selected: 0,
            sessions: config::sessions(),
            session: 0,
            step: Step::Password,
            pending: None,
            message: None,
            switching: false,
            background: None,
            clock,
            next_minute,
            focused: true,
        }
    }

    fn send(&mut self, fields: &[&str]) {
        if let Some(stream) = &mut self.daemon
            && wire::send(stream, fields).is_err()
        {
            self.daemon = None;
            self.message = Some(("The login service stopped.".into(), true));
        }
    }

    fn reset_field(&mut self, secret: bool) {
        self.field = if secret {
            TextField::password()
        } else {
            TextField::new(String::new())
        };
        self.field.set_focus(self.focused);
    }

    fn select(&mut self, index: usize) {
        if index >= self.people.len() || matches!(self.step, Step::Starting) {
            return;
        }
        if self.selected != index {
            self.selected = index;
            if matches!(self.step, Step::Checking | Step::Prompt { .. }) {
                self.send(&["cancel"]);
            }
            self.step = Step::Password;
            self.message = None;
            self.pending = None;
            self.reset_field(true);
        }
    }

    fn submit(&mut self) {
        let text = self.field.take_text();
        match self.step.clone() {
            Step::Password => {
                let Some(person) = self.people.get(self.selected) else {
                    return;
                };
                let user = person.user.clone();
                let session = self
                    .sessions
                    .get(self.session)
                    .map(|s| s.id.clone())
                    .unwrap_or_default();
                self.pending = Some(text);
                self.message = None;
                self.step = Step::Checking;
                self.send(&["login", &user, &session]);
            }
            Step::Prompt { .. } => {
                self.step = Step::Checking;
                self.send(&["answer", &text]);
            }
            Step::Checking | Step::Starting => {}
        }
        self.reset_field(true);
    }

    fn daemon_message(&mut self, message: &[String]) {
        let fields: Vec<&str> = message.iter().map(String::as_str).collect();
        match fields.as_slice() {
            ["mode", mode] => self.switching = *mode == "switch",
            ["last", user, session] => {
                if let Some(index) = self.people.iter().position(|p| p.user == *user) {
                    self.selected = index;
                }
                if let Some(index) = self.sessions.iter().position(|s| s.id == *session) {
                    self.session = index;
                }
            }
            ["active", user] => {
                if !self.active.iter().any(|u| u == user) {
                    self.active.push((*user).to_owned());
                }
            }
            ["prompt", kind, text] => {
                let secret = *kind == "secret";
                // The first password question gets what was typed already.
                if secret && let Some(password) = self.pending.take() {
                    self.send(&["answer", &password]);
                    return;
                }
                self.step = Step::Prompt {
                    secret,
                    text: (*text).to_owned(),
                };
                self.reset_field(secret);
            }
            ["info", text] => self.message = Some(((*text).to_owned(), false)),
            ["error", text] => self.message = Some(((*text).to_owned(), true)),
            ["failed", reason] => {
                self.pending = None;
                self.step = Step::Password;
                self.message = Some((explain(reason), true));
                self.reset_field(true);
            }
            ["success"] => {
                self.pending = None;
                self.step = Step::Starting;
                self.message = None;
            }
            _ => {}
        }
    }

    fn avatar(&self, index: usize, size: f32) -> Node<Msg> {
        match self.avatars.get(index).and_then(Option::as_ref) {
            Some(thumbnail) => thumbnail.node(size / 2.0).width_px(size).height_px(size),
            None => Node::avatar(Avatar::new(
                self.people.get(index).map_or("?", |p| p.name.as_str()),
                size,
            )),
        }
    }

    fn card(&self) -> Node<Msg> {
        let mut rows = Vec::new();
        if self.people.len() > 1 {
            let chips = self
                .people
                .iter()
                .enumerate()
                .take(8)
                .map(|(index, person)| {
                    let selected = index == self.selected;
                    Node::panel_box(
                        PanelBox::new(Node::column(
                            Column::new(vec![
                                self.avatar(index, 36.0),
                                Node::label(
                                    Label::new(&person.name)
                                        .with_style(TextStyle::caption().with_ellipsis(true)),
                                ),
                            ])
                            .with_gap(4.0)
                            .with_align(Align::Center),
                        ))
                        .with_padding(Insets::all(6.0))
                        .with_radii(Radii::uniform(10.0))
                        .with_background(if selected {
                            ColorToken::Hover
                        } else {
                            ColorToken::Transparent
                        }),
                    )
                    .width_px(76.0)
                    .on_click(Msg::Person(index))
                })
                .collect();
            rows.push(
                Node::row(Row::new(chips).with_gap(6.0).with_justify(Justify::Center)).fill_width(),
            );
        }
        if let Some(person) = self.people.get(self.selected) {
            rows.push(
                Node::column(
                    Column::new(vec![
                        self.avatar(self.selected, AVATAR),
                        Node::label(
                            Label::new(&person.name).with_style(
                                TextStyle::title()
                                    .with_size(20.0)
                                    .with_weight(FontWeight::Semibold)
                                    .with_align(TextAlign::Center),
                            ),
                        ),
                    ])
                    .with_gap(8.0)
                    .with_align(Align::Center),
                )
                .fill_width(),
            );
            if self.active.contains(&person.user) {
                rows.push(Node::label(
                    Label::new("Logged in")
                        .secondary()
                        .with_style(TextStyle::caption().with_align(TextAlign::Center)),
                ));
            }
        } else {
            rows.push(Node::label(Label::new(
                "No accounts can log in here. Add one from a text console.",
            )));
        }
        let field_label = match &self.step {
            Step::Prompt { text, .. } => text.trim_end_matches(':').trim().to_owned(),
            _ => "Password".to_owned(),
        };
        if !self.people.is_empty() && self.step != Step::Starting {
            rows.push(prompt_field(
                &field_label,
                self.field
                    .node(Msg::FieldPress, Msg::FieldDrag, Msg::Noop, Msg::Noop),
                true,
            ));
        }
        if let Some((text, error)) = &self.message {
            let label = Label::new(text.as_str()).wrap(Some(3));
            rows.push(Node::label(if *error {
                label.with_color(ColorToken::Error)
            } else {
                label.secondary()
            }));
        }
        if self.sessions.len() > 1 && self.step == Step::Password {
            let chips = self
                .sessions
                .iter()
                .enumerate()
                .take(4)
                .map(|(index, session)| {
                    let button = Button::new(session.name.as_str()).on_click(Msg::Session(index));
                    Node::button(if index == self.session {
                        button.primary()
                    } else {
                        button
                    })
                })
                .collect();
            rows.push(Node::row(Row::new(chips).with_gap(6.0)));
        }
        let action = match self.step {
            Step::Checking => "Checking…",
            Step::Starting => "Starting…",
            _ => "Log in",
        };
        rows.push(
            Node::row(
                Row::new(vec![Node::button(
                    Button::new(action)
                        .primary()
                        .disabled(
                            matches!(self.step, Step::Checking | Step::Starting)
                                || self.people.is_empty(),
                        )
                        .on_click(Msg::Submit),
                )])
                .with_justify(Justify::End),
            )
            .fill_width(),
        );
        Node::panel_box(
            PanelBox::new(Node::column(Column::new(rows).with_gap(12.0)))
                .with_glass(WidgetGlass::Glass { floating: true })
                .with_radii(Radii::uniform(20.0))
                .with_padding(Insets::all(20.0)),
        )
        .width_px(CARD_WIDTH)
        .on_click(Msg::Noop)
    }
}

impl App for Greeter {
    type Msg = Msg;

    fn init(&mut self, _: &mut UpdateCx) -> Redraw {
        self.field.set_focus(true);
        Redraw::View
    }

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        let viewport = cx.viewport();
        let clock = Node::column(
            Column::new(vec![
                Node::label(
                    Label::new(&self.clock.0).with_style(
                        TextStyle::clock()
                            .with_size(64.0)
                            .with_weight(FontWeight::Semibold)
                            .with_align(TextAlign::Center),
                    ),
                ),
                Node::label(
                    Label::new(&self.clock.1).with_style(
                        TextStyle::body()
                            .with_size(17.0)
                            .with_align(TextAlign::Center),
                    ),
                ),
            ])
            .with_align(Align::Center),
        );
        let middle = Node::column(
            Column::new(vec![clock, self.card()])
                .with_gap(28.0)
                .with_align(Align::Center)
                .with_justify(Justify::Center),
        )
        .fill_width()
        .fill_height();
        let mut left = Vec::new();
        if self.switching {
            left.push(Node::button(Button::new("Back").on_click(Msg::Back)));
        }
        let power = |icon: IconName, label: &'static str, action: &'static str| {
            Node::icon_button(IconButton::new(icon, label).with_size(36.0))
                .on_click(Msg::Power(action))
        };
        let bar = Node::row(
            Row::new(vec![
                Node::row(Row::new(left)).grow(1.0),
                power(IconName::Moon, "Sleep", "suspend"),
                power(IconName::ArrowsRotate, "Restart", "reboot"),
                power(IconName::PowerOff, "Shut down", "poweroff"),
            ])
            .with_gap(10.0)
            .with_align(Align::Center)
            .with_padding(Insets::all(16.0)),
        )
        .fill_width();
        let mut layers = Vec::new();
        if let Some((_, background)) = &self.background {
            layers.push(
                background
                    .node(0.0)
                    .width_px(viewport.width)
                    .height_px(viewport.height),
            );
        }
        layers.push(
            Node::column(Column::new(vec![middle.grow(1.0), bar]))
                .fill_width()
                .fill_height(),
        );
        Node::stack(Stack::new(layers).with_align(Align::Stretch, Align::Stretch))
            .fill_width()
            .fill_height()
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Person(index) => self.select(index),
            Msg::Session(index) => {
                if index < self.sessions.len() {
                    self.session = index;
                }
            }
            Msg::Submit => self.submit(),
            Msg::Back => self.send(&["back"]),
            Msg::Power(action) => self.send(&["power", action]),
            Msg::FieldPress(point) | Msg::FieldDrag(point) => {
                let event = if matches!(msg, Msg::FieldPress(_)) {
                    EditorPointer::Press(point)
                } else {
                    EditorPointer::Drag(point)
                };
                return self.field.pointer(event, cx.modifiers().shift);
            }
            Msg::Noop => return Redraw::None,
        }
        Redraw::View
    }

    fn on_configure(
        &mut self,
        _: SurfaceId,
        size: Size,
        _: Scale,
        _: &crystal_ui::text::TextEngine,
        _: &mut UpdateCx,
    ) -> Redraw {
        if self.background.as_ref().is_some_and(|(s, _)| *s == size) {
            return Redraw::None;
        }
        // Half resolution is plenty for a soft gradient.
        let (width, height) = (
            ((size.width / 2.0) as u32).max(1),
            ((size.height / 2.0) as u32).max(1),
        );
        let preset = crystal_config::Config::default().wallpaper;
        let pixels = crystal_ui::wallpaper::pixels(width, height, &preset);
        let image = crystal_renderer::ArgbImage {
            width,
            height,
            pixels,
        };
        self.background = Some((size, Arc::new(Thumbnail::from_image(&image, width, height))));
        Redraw::View
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.next_minute
            .into_iter()
            .chain(self.field.deadline())
            .min()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let mut redraw = self.field.tick(now);
        if self.next_minute.is_some_and(|at| at <= now) {
            (self.clock, self.next_minute) = read_clock();
            redraw = Redraw::View;
        }
        redraw
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        self.focused = focused;
        self.field.set_focus(focused);
        Redraw::View
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        match key.key {
            Key::Enter => Some(self.update(Msg::Submit, cx)),
            Key::Escape => {
                if matches!(self.step, Step::Checking | Step::Prompt { .. }) {
                    self.send(&["cancel"]);
                    self.step = Step::Password;
                }
                self.pending = None;
                self.reset_field(true);
                Some(Redraw::View)
            }
            Key::Tab if self.people.len() > 1 => {
                let next = if key.modifiers.shift {
                    (self.selected + self.people.len() - 1) % self.people.len()
                } else {
                    (self.selected + 1) % self.people.len()
                };
                Some(self.update(Msg::Person(next), cx))
            }
            _ => Some(self.field.key(key, cx).redraw()),
        }
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        self.field.paste(&text).redraw()
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        if let Some(stream) = &self.daemon {
            sources.push(Source::new(DAEMON, stream.as_fd()));
        }
        sources
    }

    fn on_source(&mut self, id: u32, _: &mut UpdateCx) -> Redraw {
        if id != DAEMON {
            return Redraw::None;
        }
        let Some(stream) = &mut self.daemon else {
            return Redraw::None;
        };
        match self.reader.read(stream) {
            Ok((messages, closed)) => {
                for message in messages {
                    self.daemon_message(&message);
                }
                if closed {
                    self.daemon = None;
                }
            }
            Err(_) => self.daemon = None,
        }
        Redraw::View
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Log in", "crystal.greeter", (1280, 800)),
        crystal_ui::RunOptions {
            ui_font_only: true,
            ..Default::default()
        },
        Greeter::new(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_day_of_the_week() {
        assert_eq!(weekday(2026, 11, 29), 0); // a Sunday
        assert_eq!(weekday(2000, 1, 1), 6);
        assert_eq!(weekday(2024, 2, 29), 4);
    }

    #[test]
    fn explains_pam_failures() {
        assert_eq!(
            explain("Authentication failure"),
            "That password is not right. Try again."
        );
        assert_eq!(
            explain("User account has expired"),
            "Your account has expired. Ask an administrator."
        );
        assert_eq!(explain("Something else"), "Something else");
    }
}
