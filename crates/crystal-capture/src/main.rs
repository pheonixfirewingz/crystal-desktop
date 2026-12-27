//! `crystal-capture`: the only program the compositor gives screen pixels
//! to. `crystal_capture_v1` is offered only on the connection the
//! compositor passes as descriptor 3 (`CRYSTAL_CAPTURE_FD`) when it starts
//! this executable itself, from the root-owned install next to
//! `crystal-comp` with an allowlisted environment. Started any other way it
//! only asks the compositor to start one (`launch`). It asks the user
//! before every capture and never remembers the answer.
//!
//! ```text
//! crystal-capture            screenshot: screen, window, or region, with a delay;
//!                            annotate, then copy or save (the Print key)
//! crystal-capture --record   record the screen to a video file; stop from the tray
//! crystal-capture --portal   the Screenshot, PickColor, and ScreenCast portal
//!                            backend (D-Bus activated)
//! ```

mod grab;
mod launch;
mod portal;
mod record;
mod stream;
mod ui;

use crystal_ui::client::SurfaceSpec;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use ui::{Area, Delivery, Editor, Mode, Outcome, Prompt, Request};

/// Time for the compositor to show a frame without the prompt in it. It is
/// waited out in one blocking wait, not in a poll set: nothing of this
/// process may reach the screen before the grab (a second portal call's
/// prompt would land in the frame), and the prompt and the editor block the
/// same thread for far longer anyway.
const SETTLE: Duration = Duration::from_millis(350);

/// The local time as `YYYY-MM-DD HH-MM-SS`, for file names.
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

/// The directory in `env`, else `fallback` under `$HOME`, else `.`.
fn user_dir(env: &str, fallback: &str) -> PathBuf {
    std::env::var_os(env)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| crystal_sys::dirs::home().map(|home| home.join(fallback)))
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

/// Asks, and returns the prompt's choices if the user allowed it.
pub fn ask(request: Request) -> std::io::Result<Option<Prompt>> {
    let mut prompt = Prompt::new(request);
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Screen capture", "crystal.capture", (420, 260)),
        crystal_ui::RunOptions::default(),
        PromptRun(&mut prompt),
    )?;
    Ok(prompt.allowed.then_some(prompt))
}

/// Runs a borrowed prompt, so its answer outlives the window.
struct PromptRun<'a>(&'a mut Prompt);

impl crystal_ui::App for PromptRun<'_> {
    type Msg = ui::Msg;
    fn view(&self, cx: &mut crystal_ui::ViewCx<'_, ui::Msg>) -> crystal_ui::tree::Node<ui::Msg> {
        self.0.view(cx)
    }
    fn update(&mut self, msg: ui::Msg, cx: &mut crystal_ui::UpdateCx) -> crystal_ui::Redraw {
        self.0.update(msg, cx)
    }
    fn on_key(
        &mut self,
        surface: crystal_ui::SurfaceId,
        key: &crystal_ui::event::KeyEvent,
        cx: &mut crystal_ui::UpdateCx,
    ) -> Option<crystal_ui::Redraw> {
        self.0.on_key(surface, key, cx)
    }
}

/// Shows the frozen frame in the editor and returns how it ended.
pub fn edit(frame: grab::Frame, mode: Mode, delivery: Delivery) -> std::io::Result<Outcome> {
    let (windows, scale) = if mode == Mode::PickWindow {
        grab::windows()?
    } else {
        (Vec::new(), 120)
    };
    let size = (
        (frame.width * 120 / scale).clamp(480, 1600),
        (frame.height * 120 / scale).clamp(360, 1000),
    );
    let mut editor = Editor::new(frame, mode, windows, scale as f32 / 120.0, delivery);
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Screenshot", "crystal.capture", size),
        crystal_ui::RunOptions::default(),
        EditorRun(&mut editor),
    )?;
    Ok(editor.outcome)
}

/// Runs a borrowed editor, so its outcome outlives the window.
struct EditorRun<'a>(&'a mut Editor);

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
        self.0.update(msg, cx)
    }
    fn on_key(
        &mut self,
        surface: crystal_ui::SurfaceId,
        key: &crystal_ui::event::KeyEvent,
        cx: &mut crystal_ui::UpdateCx,
    ) -> Option<crystal_ui::Redraw> {
        self.0.on_key(surface, key, cx)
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
    edit(frame, mode, Delivery::Local)?;
    Ok(())
}

fn main() -> ExitCode {
    let _ = crystal_sys::process::return_large_allocations();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.first().map(String::as_str) {
        None => Ok(launch::Mode::Screenshot),
        Some("--record") => Ok(launch::Mode::Record),
        Some("--portal") => Ok(launch::Mode::Portal),
        Some(other) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unknown argument {other}"),
        )),
    };
    // Only the compositor's own start carries its connection; any other
    // start asks the compositor for one and exits.
    let from_compositor = std::env::var("CRYSTAL_CAPTURE_FD").as_deref() == Ok("3");
    let result = mode.and_then(|mode| {
        if !from_compositor {
            return launch::run(mode);
        }
        grab::take_root()?;
        match mode {
            launch::Mode::Screenshot => screenshot(),
            launch::Mode::Record => record::run(),
            launch::Mode::Portal => portal::run(),
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("crystal-capture: {error}");
            ExitCode::FAILURE
        }
    }
}
