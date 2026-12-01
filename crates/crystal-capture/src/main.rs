//! `crystal-capture`: the only program the compositor gives screen pixels
//! to (`crystal_capture_v1`, offered only to this executable when it is a
//! root-owned install next to `crystal-comp`). It asks the user before
//! every capture and never remembers the answer.
//!
//! ```text
//! crystal-capture            screenshot: screen, window, or region, with a delay;
//!                            annotate, then copy or save (the Print key)
//! crystal-capture --record   record the screen to a video file; stop from the tray
//! crystal-capture --portal   the Screenshot, PickColor, and ScreenCast portal
//!                            backend (D-Bus activated)
//! ```

mod grab;
mod portal;
mod record;
mod stream;
mod ui;

use crystal_ui::client::SurfaceSpec;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use ui::{Area, Editor, Mode, Outcome, Prompt, Request};

/// Time for the compositor to show a frame without the prompt in it.
const SETTLE: Duration = Duration::from_millis(350);

fn local_stamp() -> String {
    crystal_sys::time::local_time()
        .map(|t| {
            format!(
                "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
                t.year, t.month, t.day, t.hour, t.minute, t.second
            )
        })
        .unwrap_or_else(|| "now".into())
}

fn user_dir(env: &str, fallback: &str) -> PathBuf {
    std::env::var_os(env)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(fallback)))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Saves `frame` as a PNG in `~/Pictures/Screenshots`.
pub fn save(frame: &grab::Frame) -> std::io::Result<PathBuf> {
    let dir = user_dir("XDG_PICTURES_DIR", "Pictures").join("Screenshots");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("Screenshot {}.png", local_stamp()));
    std::fs::write(&path, frame.png()?)?;
    Ok(path)
}

/// Asks, then returns the answer and the prompt's choices.
pub fn ask(request: Request) -> std::io::Result<Option<Prompt>> {
    let mut prompt = Some(Prompt::new(request));
    let app = prompt.take().unwrap();
    let mut answered = None;
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Screen capture", "crystal.capture", (420, 260)),
        crystal_ui::RunOptions::default(),
        Capture(app, &mut answered),
    )?;
    Ok(answered.filter(|p: &Prompt| p.allowed))
}

/// Runs a prompt and hands it back when the window closes.
struct Capture<'a>(Prompt, &'a mut Option<Prompt>);

impl crystal_ui::App for Capture<'_> {
    type Msg = ui::Msg;
    fn view(&self, cx: &mut crystal_ui::ViewCx<'_, ui::Msg>) -> crystal_ui::tree::Node<ui::Msg> {
        self.0.view(cx)
    }
    fn update(&mut self, msg: ui::Msg, cx: &mut crystal_ui::UpdateCx) -> crystal_ui::Redraw {
        let redraw = self.0.update(msg, cx);
        *self.1 = Some(Prompt {
            request: self.0.request.clone(),
            area: self.0.area,
            delay: self.0.delay,
            allowed: self.0.allowed,
        });
        redraw
    }
    fn on_key(
        &mut self,
        surface: crystal_ui::SurfaceId,
        key: &crystal_ui::event::KeyEvent,
        cx: &mut crystal_ui::UpdateCx,
    ) -> Option<crystal_ui::Redraw> {
        let redraw = self.0.on_key(surface, key, cx);
        *self.1 = Some(Prompt {
            request: self.0.request.clone(),
            area: self.0.area,
            delay: self.0.delay,
            allowed: self.0.allowed,
        });
        redraw
    }
}

/// Shows the frozen frame in the editor and returns how it ended.
pub fn edit(frame: grab::Frame, mode: Mode, keep_locally: bool) -> std::io::Result<Outcome> {
    let (windows, scale) = if mode == Mode::PickWindow {
        grab::windows()?
    } else {
        (Vec::new(), 120)
    };
    let size = (
        (frame.width * 120 / scale).clamp(480, 1600),
        (frame.height * 120 / scale).clamp(360, 1000),
    );
    let mut editor = Editor::new(frame, mode, windows, scale as f32 / 120.0, keep_locally);
    let mut outcome = Outcome::Cancelled;
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Screenshot", "crystal.capture", size),
        crystal_ui::RunOptions::default(),
        EditorRun(&mut editor, &mut outcome),
    )?;
    Ok(outcome)
}

struct EditorRun<'a>(&'a mut Editor, &'a mut Outcome);

impl crystal_ui::App for EditorRun<'_> {
    type Msg = ui::Msg;
    fn init(&mut self, cx: &mut crystal_ui::UpdateCx) -> crystal_ui::Redraw {
        self.0.init(cx)
    }
    fn on_configure(
        &mut self,
        surface: crystal_ui::SurfaceId,
        size: crystal_ui::geom::Size,
        scale: crystal_ui::geom::Scale,
        text: &crystal_ui::text::TextEngine,
        cx: &mut crystal_ui::UpdateCx,
    ) -> crystal_ui::Redraw {
        self.0.on_configure(surface, size, scale, text, cx)
    }
    fn view(&self, cx: &mut crystal_ui::ViewCx<'_, ui::Msg>) -> crystal_ui::tree::Node<ui::Msg> {
        self.0.view(cx)
    }
    fn update(&mut self, msg: ui::Msg, cx: &mut crystal_ui::UpdateCx) -> crystal_ui::Redraw {
        let redraw = self.0.update(msg, cx);
        self.1.clone_from(&self.0.outcome);
        redraw
    }
    fn on_key(
        &mut self,
        surface: crystal_ui::SurfaceId,
        key: &crystal_ui::event::KeyEvent,
        cx: &mut crystal_ui::UpdateCx,
    ) -> Option<crystal_ui::Redraw> {
        let redraw = self.0.on_key(surface, key, cx);
        self.1.clone_from(&self.0.outcome);
        redraw
    }
}

/// The Print key: ask, wait out the delay, grab, then pick and annotate.
fn screenshot() -> std::io::Result<()> {
    let Some(prompt) = ask(Request::Screenshot)? else {
        return Ok(());
    };
    std::thread::sleep(SETTLE + Duration::from_secs(u64::from(prompt.delay)));
    let frame = grab::frame()?;
    let mode = match prompt.area {
        Area::Screen => Mode::Annotate,
        Area::Window => Mode::PickWindow,
        Area::Region => Mode::PickRegion,
    };
    edit(frame, mode, true)?;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None => screenshot(),
        Some("--record") => record::run(),
        Some("--portal") => portal::run(),
        Some(other) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unknown argument {other}"),
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("crystal-capture: {error}");
            ExitCode::FAILURE
        }
    }
}
