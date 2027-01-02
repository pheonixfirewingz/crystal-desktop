//! Opal: Crystal's image viewer.
//!
//! Shows one picture at a time (every format of `crystal-image`, JPEG XL, SVG) with
//! fit and 100% zoom, wheel zoom at the pointer, drag to pan, quarter
//! turns, fullscreen, copying, and previous/next through the picture's
//! folder (`plan/apps.md`).
//!
//! Animated PNG, WebP, GIF, and JPEG XL play (see `playback`): their only
//! timer is the next frame's, armed once the current frame is on screen,
//! and they start paused when animations are off (`animations = false`,
//! `--no-animations`, or Power saver).
//!
//! Energy and memory (`CLAUDE.md`): Opal has no other timers or
//! animations; idle, it waits on the Wayland socket, the decode waker,
//! and the configuration file's inotify watch only.
//! Only the picture on screen stays decoded (no neighbours are
//! preloaded), and it is drawn straight from its pixels into the damaged
//! area, with no scaled copy. Decoding runs on one short-lived thread
//! that keeps just the latest request and exits when it has none, so
//! flicking through a folder never queues several large decodes. The
//! previous picture stays on screen until the next one is ready, so
//! briefly two pictures are held: a memory cost taken to avoid a blank
//! flash between pictures.

mod decode;
mod folder;
mod playback;
mod view;

use crystal_image::PictureFormat;
use crystal_sys::fd::AsFd;
use crystal_sys::poll::Waker;
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::config::Settings;
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Point, Scale, Size};
use crystal_ui::text::TextEngine;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    FileChooser, FileChooserEvent, FileChooserMsg, FileFilter, PictureView, Zoom,
};
use crystal_ui::{
    App, Breakpoint, Redraw, RunOptions, Source, SourceSet, UpdateCx, ViewCx, run_with_options,
};
use decode::Decoded;
use playback::Playback;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const APP_ID: &str = "crystal.opal";
/// The worker's waker: finished decodes and copies.
const DECODE_SOURCE: u32 = 1;
/// The file chooser's folder or preview reader finished.
const CHOOSER_SOURCE: u32 = 2;
/// Zoom step for buttons, keys, and one wheel notch.
const ZOOM_STEP: f32 = 1.25;
/// Logical distance a swipe must travel to change pictures.
const SWIPE_DISTANCE: f32 = 48.0;

pub const PICTURE_FILTER: FileFilter = FileFilter {
    name: "Pictures",
    extensions: PictureFormat::OPAL_EXTENSIONS,
};

#[derive(Clone)]
pub enum Message {
    Open,
    Chooser(FileChooserMsg),
    Previous,
    Next,
    ZoomIn,
    ZoomOut,
    ToggleActualSize,
    RotateLeft,
    RotateRight,
    ToggleFullscreen,
    PointerDown(Point),
    PointerDrag(Point),
    PointerUp(Point),
    WheelUp(Point),
    WheelDown(Point),
    DoubleClick,
    Swipe(f32, f32),
    TogglePlay,
    Copy,
}

impl From<FileChooserMsg> for Message {
    fn from(msg: FileChooserMsg) -> Self {
        Self::Chooser(msg)
    }
}

/// The picture on screen.
pub struct Shown {
    pub path: PathBuf,
    pub view: PictureView,
    pub format: PictureFormat,
    pub vector_size: Option<(f32, f32)>,
    /// Frames of an animated picture.
    pub playback: Option<Playback>,
    /// A large JPEG shown at 1/`reduced` of its size; 1 when full size.
    pub reduced: u32,
    /// The picture's own size, before turning.
    pub full_size: (u32, u32),
    /// A sharper decode of this picture has been asked for.
    pub upgrading: bool,
}

/// What a folder helper found for [`Opal::open_path`].
struct Listed {
    /// The folder was opened (show its first picture), not a file in it.
    folder: bool,
    entries: Vec<PathBuf>,
    index: usize,
    path: PathBuf,
}

/// One decode at a time on a thread that lives only while there is work.
struct Worker {
    shared: Arc<Mutex<Slots>>,
    waker: Arc<Waker>,
    generation: u64,
}

/// A decode asked for: its generation, the picture, and the physical area
/// for a reduced decode (`None`: full size).
type Request = (u64, PathBuf, Option<(u32, u32)>);

#[derive(Default)]
struct Slots {
    request: Option<Request>,
    done: Option<(u64, PathBuf, io::Result<Decoded>)>,
    running: bool,
    /// The latest folder listing, by its generation.
    listed: Option<(u64, Listed)>,
}

/// Clears `Slots::running` if the decode thread unwinds; disarmed under the
/// same lock on normal exit so it can never clear a successor worker's flag.
struct RunningGuard {
    shared: Arc<Mutex<Slots>>,
    armed: bool,
}

impl RunningGuard {
    fn new(shared: Arc<Mutex<Slots>>) -> Self {
        Self {
            shared,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut slots) = self.shared.lock()
        {
            slots.running = false;
        }
    }
}

#[derive(Copy, Clone)]
enum Step {
    Previous,
    Next,
}

impl Worker {
    fn new() -> io::Result<Self> {
        Ok(Self {
            shared: Arc::default(),
            waker: Arc::new(Waker::new()?),
            generation: 0,
        })
    }

    /// Lists the folder of `path` (or `path` itself, a folder) on a
    /// short-lived thread, so a large or hung folder never holds up the
    /// window. The result arrives through the decode waker.
    fn list(&mut self, path: PathBuf, list_generation: u64) {
        let (shared, waker) = (Arc::clone(&self.shared), Arc::clone(&self.waker));
        let _ = std::thread::Builder::new()
            .name("opal-folder".into())
            .spawn(move || {
                let path = std::fs::canonicalize(&path).unwrap_or(path);
                let listed = if path.is_dir() {
                    Listed {
                        folder: true,
                        entries: folder::pictures_in_dir(&path),
                        index: 0,
                        path,
                    }
                } else {
                    let (entries, index) = folder::siblings(&path);
                    Listed {
                        folder: false,
                        entries,
                        index,
                        path,
                    }
                };
                if let Ok(mut slots) = shared.lock() {
                    slots.listed = Some((list_generation, listed));
                }
                waker.wake();
            });
    }

    /// Asks for `path` (reduced to fit `area`, when given), replacing any
    /// request not yet started.
    fn request(&mut self, path: PathBuf, area: Option<(u32, u32)>) {
        self.generation += 1;
        let Ok(mut slots) = self.shared.lock() else {
            return;
        };
        slots.request = Some((self.generation, path, area));
        if slots.running {
            return;
        }
        slots.running = true;
        drop(slots);
        let (shared, waker) = (Arc::clone(&self.shared), Arc::clone(&self.waker));
        let spawned = std::thread::Builder::new()
            .name("opal-decode".into())
            .spawn(move || {
                let mut guard = RunningGuard::new(Arc::clone(&shared));
                loop {
                    let next = match shared.lock() {
                        Ok(mut slots) => {
                            let next = slots.request.take();
                            if next.is_none() {
                                slots.running = false;
                                guard.disarm();
                            }
                            next
                        }
                        Err(_) => {
                            guard.disarm();
                            None
                        }
                    };
                    let Some((generation, path, area)) = next else {
                        break;
                    };
                    let result = decode::decode_file(&path, area);
                    if let Ok(mut slots) = shared.lock() {
                        // A newer result replaces an unread older one.
                        slots.done = Some((generation, path, result));
                    }
                    waker.wake();
                }
            });
        if spawned.is_err()
            && let Ok(mut slots) = self.shared.lock()
        {
            slots.running = false;
        }
    }

    /// The latest finished decode, if it is the latest request.
    fn take(&mut self) -> Option<(PathBuf, io::Result<Decoded>)> {
        let _ = self.waker.drain();
        let (generation, path, result) = self.shared.lock().ok()?.done.take()?;
        (generation == self.generation).then_some((path, result))
    }

    /// The latest folder listing, if it is for `list_generation`.
    fn take_listed(&mut self, list_generation: u64) -> Option<Listed> {
        let (generation, listed) = self.shared.lock().ok()?.listed.take()?;
        (generation == list_generation).then_some(listed)
    }
}

pub struct Opal {
    /// The pictures in the current folder, in name order.
    pub entries: Vec<PathBuf>,
    pub index: usize,
    pub shown: Option<Shown>,
    /// The picture being decoded.
    pub loading: Option<PathBuf>,
    /// Why the requested picture could not be shown.
    pub error: Option<String>,
    pub chooser: Option<Box<FileChooser>>,
    pub fullscreen: bool,
    worker: Worker,
    viewport: Size,
    scale: Scale,
    pub breakpoint: Breakpoint,
    drag_from: Option<Point>,
    last_press: Option<Point>,
    /// Animated pictures start playing by themselves (motion is on).
    autoplay: bool,
    /// A copy being encoded as PNG on its own short-lived thread.
    copy: Arc<Mutex<Option<io::Result<Vec<u8>>>>>,
    copying: bool,
    /// The folder listing being waited for.
    list_generation: u64,
    /// A folder listing has been asked for and not taken yet.
    listing: bool,
}

impl Opal {
    fn new(path: Option<PathBuf>) -> io::Result<Self> {
        let mut opal = Self {
            entries: Vec::new(),
            index: 0,
            shown: None,
            loading: None,
            error: None,
            chooser: None,
            fullscreen: false,
            worker: Worker::new()?,
            viewport: Size::new(960.0, 640.0),
            scale: Scale::ONE,
            breakpoint: Breakpoint::Desktop,
            drag_from: None,
            last_press: None,
            autoplay: crystal_ui::config::motion_policy(None).enabled(),
            copy: Arc::default(),
            copying: false,
            list_generation: 0,
            listing: false,
        };
        if let Some(path) = path {
            opal.open_path(path);
        }
        Ok(opal)
    }

    /// Opens a picture (or the first picture of a folder) and lists its
    /// folder. Both happen off the UI thread: a picture starts decoding at
    /// once, and the folder listing arrives later (see [`Self::listed`]).
    fn open_path(&mut self, path: PathBuf) {
        self.list_generation += 1;
        self.listing = true;
        self.entries = vec![path.clone()];
        self.index = 0;
        if decode::is_picture_path(&path) {
            self.load(path.clone());
        } else {
            self.error = None;
            self.loading = Some(path.clone());
        }
        self.worker.list(path, self.list_generation);
    }

    /// Takes the folder listing [`Self::open_path`] asked for.
    fn listed(&mut self, listed: Listed) {
        if listed.folder {
            let Some(first) = listed.entries.first().cloned() else {
                self.loading = None;
                self.error = Some(format!(
                    "There are no pictures in {}.",
                    listed.path.display()
                ));
                return;
            };
            self.entries = listed.entries;
            self.index = 0;
            self.load(first);
            return;
        }
        let requested = self.loading.is_none() && self.shown.is_none() && self.error.is_none();
        self.entries = listed.entries;
        self.index = listed.index;
        // A file with an unusual extension was not decoded yet.
        if requested
            || self
                .loading
                .as_deref()
                .is_some_and(|p| !decode::is_picture_path(p))
        {
            self.load(listed.path);
        }
    }

    /// The physical size of the picture area, for a reduced decode.
    fn decode_area(&self) -> (u32, u32) {
        let area = self.picture_area();
        let factor = self.scale.factor();
        (
            (area.width * factor).round().max(1.0) as u32,
            (area.height * factor).round().max(1.0) as u32,
        )
    }

    fn load(&mut self, path: PathBuf) {
        self.error = None;
        self.loading = Some(path.clone());
        let area = self.decode_area();
        self.worker.request(path, Some(area));
    }

    /// Asks for a sharper decode when a reduced picture is shown at or
    /// past one of its pixels per screen pixel: the full picture when
    /// zoomed, or a smaller reduction when the window grew.
    fn check_resolution(&mut self) {
        let (area, scale, decode_area) = (self.picture_area(), self.scale, self.decode_area());
        let Some(shown) = &mut self.shown else {
            return;
        };
        if shown.reduced <= 1 || shown.upgrading || shown.view.scale(area, scale) < 0.999 {
            return;
        }
        let target = match shown.view.zoom {
            Zoom::Fit => Some(decode_area)
                .filter(|&area| decode::reduction_for(shown.full_size, area) < shown.reduced),
            Zoom::Scale(_) => None,
        };
        if matches!(shown.view.zoom, Zoom::Fit) && target.is_none() {
            return;
        }
        shown.upgrading = true;
        let path = shown.path.clone();
        self.worker.request(path, target);
    }

    /// Steps one picture backward or forward through the folder, wrapping around.
    fn step(&mut self, direction: Step) -> Redraw {
        let count = self.entries.len();
        if count < 2 {
            return Redraw::None;
        }
        self.index = match direction {
            Step::Previous => (self.index + count - 1) % count,
            Step::Next => (self.index + 1) % count,
        };
        let path = self.entries[self.index].clone();
        self.load(path);
        Redraw::View
    }

    fn go_to(&mut self, index: usize) -> Redraw {
        if index >= self.entries.len() || index == self.index {
            return Redraw::None;
        }
        self.index = index;
        let path = self.entries[index].clone();
        self.load(path);
        Redraw::View
    }

    fn toggle_play(&mut self) -> Redraw {
        let Some(shown) = &mut self.shown else {
            return Redraw::None;
        };
        let Some(playback) = &mut shown.playback else {
            return Redraw::None;
        };
        if playback.toggle(Instant::now()) {
            shown.view.image = playback.frame().clone();
        }
        Redraw::View
    }

    /// Copies the picture as shown (turned, current frame) to the
    /// clipboard as PNG, encoded off the UI thread.
    fn copy(&mut self) -> Redraw {
        let Some(shown) = &self.shown else {
            return Redraw::None;
        };
        if self.copying {
            return Redraw::None;
        }
        let (image, orientation) = (shown.view.image.clone(), shown.view.orientation);
        let (slot, waker) = (Arc::clone(&self.copy), Arc::clone(&self.worker.waker));
        let spawned = std::thread::Builder::new()
            .name("opal-copy".into())
            .spawn(move || {
                let turned = orientation.apply(&image);
                drop(image);
                let png = crystal_image::encode_png(turned.width, turned.height, &turned.pixels);
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(png);
                }
                waker.wake();
            });
        self.copying = spawned.is_ok();
        Redraw::None
    }

    /// The window title: the picture's name, then the app.
    pub fn title(&self) -> String {
        let path = self
            .loading
            .as_ref()
            .or(self.shown.as_ref().map(|s| &s.path));
        match path {
            Some(path) => format!("{} – Opal", folder::display_name(path)),
            None => "Opal".into(),
        }
    }

    /// The logical area the picture is drawn in.
    pub fn picture_area(&self) -> Size {
        let bar = if self.fullscreen {
            0.0
        } else {
            view::toolbar_height(self.breakpoint) + 1.0
        };
        Size::new(self.viewport.width, (self.viewport.height - bar).max(1.0))
    }

    /// The zoom that shows the picture at its own size: one picture
    /// pixel per screen pixel, or for an SVG its CSS size (it is drawn
    /// larger to stay sharp).
    fn actual_size(&self) -> f32 {
        match &self.shown {
            Some(Shown {
                view,
                vector_size: Some((width, _)),
                ..
            }) => width / view.image.width.max(1) as f32 * self.scale.factor(),
            Some(shown) => shown.reduced as f32,
            None => 1.0,
        }
    }

    pub fn zoom_percent(&self) -> Option<u32> {
        let shown = self.shown.as_ref()?;
        let zoom = shown.view.scale(self.picture_area(), self.scale) / self.actual_size();
        Some((zoom * 100.0).round().max(1.0) as u32)
    }

    fn with_view(&mut self, f: impl FnOnce(&mut PictureView, Size, Scale) -> bool) -> Redraw {
        let (area, scale) = (self.picture_area(), self.scale);
        let Some(shown) = &mut self.shown else {
            return Redraw::None;
        };
        let changed = f(&mut shown.view, area, scale);
        self.check_resolution();
        if changed { Redraw::View } else { Redraw::None }
    }

    fn zoom(&mut self, factor: f32, anchor: Option<Point>) -> Redraw {
        self.with_view(|view, area, scale| {
            view.zoom_by(factor, anchor, area, scale);
            true
        })
    }

    fn toggle_actual_size(&mut self, anchor: Option<Point>) -> Redraw {
        let actual = self.actual_size();
        self.with_view(|view, area, scale| {
            if (view.scale(area, scale) / actual - 1.0).abs() < 0.001 {
                view.fit();
            } else {
                view.zoom_to(actual, anchor, area, scale);
            }
            true
        })
    }

    fn set_fullscreen(&mut self, fullscreen: bool, cx: &mut UpdateCx) -> Redraw {
        if self.fullscreen == fullscreen {
            return Redraw::None;
        }
        self.fullscreen = fullscreen;
        cx.set_fullscreen(fullscreen);
        Redraw::View
    }

    fn decoded(&mut self, path: PathBuf, result: io::Result<Decoded>, cx: &mut UpdateCx) {
        // A sharper decode of the picture on screen replaces its pixels
        // and keeps the view.
        if let Some(shown) = &mut self.shown
            && shown.upgrading
            && self.loading.is_none()
            && shown.path == path
        {
            if let Ok(decoded) = result
                && decoded.picture.frames.len() == 1
                && let Some(frame) = decoded.picture.frames.into_iter().next()
            {
                shown.view.replace_image(Arc::new(frame.image));
                shown.reduced = decoded.reduced;
                shown.upgrading = false;
                self.check_resolution();
            }
            return;
        }
        self.loading = None;
        match result {
            Ok(decoded) => {
                let picture = decoded.picture;
                let Some(first_frame) = picture.frames.first() else {
                    self.shown = None;
                    self.error = Some(format!(
                        "Opal can't show {}. The picture has no frames.",
                        folder::display_name(&path),
                    ));
                    cx.set_title(self.title());
                    return;
                };
                let (width, height) = (first_frame.image.width, first_frame.image.height);
                let animated = picture.is_animated();
                let description = format!(
                    "{}, {}{} picture, {width} by {height} pixels",
                    folder::display_name(&path),
                    if animated { "animated " } else { "" },
                    decoded.format.name(),
                );
                // Free the old picture before keeping the new one.
                self.shown = None;
                let orientation = picture.orientation;
                let loops = picture.loops;
                let (first, playback) = if picture.frames.len() == 1 {
                    let Some(frame) = picture.frames.into_iter().next() else {
                        unreachable!("checked picture.frames.len() == 1");
                    };
                    (Arc::new(frame.image), None)
                } else {
                    let Some(playback) = Playback::new(picture.frames, loops, self.autoplay) else {
                        unreachable!("checked picture.frames has at least two frames");
                    };
                    let first = playback.frame().clone();
                    (first, Some(playback))
                };
                self.shown = Some(Shown {
                    view: PictureView::new(first, orientation, &description),
                    path,
                    format: decoded.format,
                    vector_size: decoded.vector_size,
                    playback,
                    reduced: decoded.reduced,
                    full_size: decoded.full_size,
                    upgrading: false,
                });
                self.error = None;
                self.check_resolution();
            }
            Err(error) => {
                self.shown = None;
                self.error = Some(format!(
                    "Opal can't show {}. {}",
                    folder::display_name(&path),
                    error_text(&error)
                ));
            }
        }
        cx.set_title(self.title());
    }

    fn handle_chooser(&mut self, event: FileChooserEvent, cx: &mut UpdateCx) -> Redraw {
        match event {
            FileChooserEvent::Unchanged => Redraw::None,
            FileChooserEvent::Changed => Redraw::View,
            FileChooserEvent::Cancelled => {
                self.chooser = None;
                Redraw::View
            }
            FileChooserEvent::Picked(path) => {
                self.chooser = None;
                self.open_path(path);
                cx.set_title(self.title());
                Redraw::View
            }
        }
    }

    fn open_chooser(&mut self) -> Redraw {
        let start = self
            .shown
            .as_ref()
            .and_then(|shown| shown.path.parent().map(Path::to_path_buf))
            .or_else(|| {
                let home = crystal_sys::dirs::home()?;
                let pictures = crystal_ui::userdirs::load(&home)
                    .into_iter()
                    .find(|(dir, _)| *dir == crystal_ui::userdirs::UserDir::Pictures)
                    .map(|(_, path)| path);
                Some(pictures.unwrap_or(home))
            })
            .unwrap_or_else(|| PathBuf::from("/"));
        self.chooser = Some(Box::new(FileChooser::new(
            "Open picture",
            "Open",
            PICTURE_FILTER,
            Some(&start),
        )));
        Redraw::View
    }
}

/// A short, human reason for a decode failure.
fn error_text(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "The file no longer exists.".into(),
        io::ErrorKind::PermissionDenied => "You don't have permission to read it.".into(),
        _ => {
            let text = error.to_string();
            let mut text = text.trim_end_matches('.').to_owned();
            if let Some(first) = text.chars().next() {
                let upper = first.to_uppercase().to_string();
                text.replace_range(..first.len_utf8(), &upper);
            }
            text.push('.');
            text
        }
    }
}

impl App for Opal {
    type Msg = Message;

    fn view(&self, cx: &mut ViewCx<'_, Message>) -> Node<Message> {
        self.build_view(cx)
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        cx.set_title(self.title());
        Redraw::View
    }

    fn on_config(&mut self, config: &Settings, _: &mut UpdateCx) -> Redraw {
        self.autoplay = config.motion_policy().enabled();
        if !self.autoplay
            && let Some(playback) = self.shown.as_mut().and_then(|s| s.playback.as_mut())
        {
            playback.pause();
        }
        Redraw::View
    }

    fn on_configure(
        &mut self,
        surface: SurfaceId,
        viewport: Size,
        scale: Scale,
        _: &TextEngine,
        _: &mut UpdateCx,
    ) -> Redraw {
        if surface == SurfaceId::PRIMARY {
            self.viewport = viewport;
            self.scale = scale;
            self.check_resolution();
        }
        Redraw::None
    }

    fn on_breakpoint(&mut self, breakpoint: Breakpoint, _: &mut UpdateCx) {
        self.breakpoint = breakpoint;
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::single(Source::new(DECODE_SOURCE, self.worker.waker.as_fd()));
        if let Some(fd) = self.chooser.as_ref().and_then(|chooser| chooser.source()) {
            sources.push(Source::new(CHOOSER_SOURCE, fd));
        }
        sources
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id == CHOOSER_SOURCE {
            let Some(chooser) = &mut self.chooser else {
                return Redraw::None;
            };
            let event = chooser.poll();
            return self.handle_chooser(event, cx);
        }
        if id != DECODE_SOURCE {
            return Redraw::None;
        }
        let mut redraw = Redraw::None;
        if let Some(listed) = self.worker.take_listed(self.list_generation) {
            self.listing = false;
            self.listed(listed);
            cx.set_title(self.title());
            redraw = Redraw::View;
        }
        if let Some((path, result)) = self.worker.take() {
            self.decoded(path, result, cx);
            redraw = Redraw::View;
        }
        if let Some(png) = self.copy.lock().ok().and_then(|mut slot| slot.take()) {
            self.copying = false;
            match png {
                Ok(bytes) => cx.set_clipboard_data(vec!["image/png".into()], bytes),
                Err(error) => {
                    self.error = Some(format!(
                        "Opal couldn't copy the picture. {}",
                        error_text(&error)
                    ));
                    redraw = Redraw::View;
                }
            }
        }
        redraw
    }

    fn on_frame_shown(&mut self, surface: SurfaceId, _: &mut UpdateCx) -> Redraw {
        if surface == SurfaceId::PRIMARY
            && let Some(playback) = self.shown.as_mut().and_then(|s| s.playback.as_mut())
        {
            playback.shown(Instant::now());
        }
        Redraw::None
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.shown.as_ref()?.playback.as_ref()?.deadline()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let Some(shown) = &mut self.shown else {
            return Redraw::None;
        };
        let Some(playback) = &mut shown.playback else {
            return Redraw::None;
        };
        if playback.advance(now) {
            shown.view.image = playback.frame().clone();
            Redraw::View
        } else if !playback.is_playing() {
            // Finished: the Play button changes to show it.
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn accepts_files(&self) -> bool {
        true
    }

    fn on_files(&mut self, paths: Vec<PathBuf>, cx: &mut UpdateCx) -> Redraw {
        if let Some(path) = paths.into_iter().next() {
            self.chooser = None;
            self.open_path(path);
            cx.set_title(self.title());
        }
        Redraw::View
    }

    fn update(&mut self, msg: Message, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Message::Open => self.open_chooser(),
            Message::Chooser(msg) => {
                let Some(chooser) = &mut self.chooser else {
                    return Redraw::None;
                };
                let event = chooser.update(msg);
                self.handle_chooser(event, cx)
            }
            Message::Previous => {
                let redraw = self.step(Step::Previous);
                cx.set_title(self.title());
                redraw
            }
            Message::Next => {
                let redraw = self.step(Step::Next);
                cx.set_title(self.title());
                redraw
            }
            Message::ZoomIn => self.zoom(ZOOM_STEP, None),
            Message::ZoomOut => self.zoom(1.0 / ZOOM_STEP, None),
            Message::ToggleActualSize => self.toggle_actual_size(None),
            Message::RotateLeft => self.with_view(|view, _, _| {
                view.rotate(false);
                true
            }),
            Message::RotateRight => self.with_view(|view, _, _| {
                view.rotate(true);
                true
            }),
            Message::ToggleFullscreen => self.set_fullscreen(!self.fullscreen, cx),
            Message::PointerDown(point) => {
                self.drag_from = Some(point);
                self.last_press = Some(point);
                Redraw::None
            }
            Message::PointerDrag(point) => {
                let Some(from) = self.drag_from.replace(point) else {
                    return Redraw::None;
                };
                let (dx, dy) = (point.x - from.x, point.y - from.y);
                self.with_view(|view, area, scale| view.pan(dx, dy, area, scale))
            }
            Message::PointerUp(_) => {
                self.drag_from = None;
                Redraw::None
            }
            Message::WheelUp(point) => self.zoom(ZOOM_STEP, Some(point)),
            Message::WheelDown(point) => self.zoom(1.0 / ZOOM_STEP, Some(point)),
            Message::DoubleClick => self.toggle_actual_size(self.last_press),
            Message::TogglePlay => self.toggle_play(),
            Message::Copy => self.copy(),
            Message::Swipe(dx, dy) => {
                let pannable = self
                    .shown
                    .as_ref()
                    .is_some_and(|s| s.view.can_pan(self.picture_area(), self.scale));
                if pannable || dx.abs() < SWIPE_DISTANCE || dx.abs() < dy.abs() * 2.0 {
                    return Redraw::None;
                }
                let redraw = self.step(if dx < 0.0 { Step::Next } else { Step::Previous });
                cx.set_title(self.title());
                redraw
            }
        }
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed || key.modifiers.alt || key.modifiers.super_key {
            return None;
        }
        if let Some(chooser) = &mut self.chooser {
            let event = chooser.key(key);
            return Some(self.handle_chooser(event, cx));
        }
        // Zoom follows the character the layout types (`+` needs Shift on
        // US, not on German); letters and digits follow the layout's base
        // level, so Ctrl+O and `0` are the keys marked O and 0.
        let typed = key.mapped.or(key.text);
        let character = typed
            .filter(|c| matches!(c, '+' | '=' | '-'))
            .or(key.shortcut)
            .or(typed.map(|c| c.to_ascii_lowercase()));
        if key.modifiers.ctrl {
            return match character {
                Some('o') => Some(self.open_chooser()),
                Some('c') => Some(self.copy()),
                Some('w' | 'q') => {
                    cx.quit();
                    Some(Redraw::None)
                }
                Some('=' | '+') => Some(self.zoom(ZOOM_STEP, None)),
                Some('-') => Some(self.zoom(1.0 / ZOOM_STEP, None)),
                Some('0') => Some(self.with_view(|view, _, _| {
                    view.fit();
                    true
                })),
                _ => None,
            };
        }
        // Arrow keys move a picture larger than the window, otherwise
        // they change pictures.
        let pannable = self
            .shown
            .as_ref()
            .is_some_and(|s| s.view.can_pan(self.picture_area(), self.scale));
        let area = self.picture_area();
        let nudge = |fraction: f32, length: f32| fraction * length * 0.15;
        let redraw = match key.key {
            Key::Left if pannable => {
                self.with_view(|v, a, s| v.pan(nudge(1.0, area.width), 0.0, a, s))
            }
            Key::Right if pannable => {
                self.with_view(|v, a, s| v.pan(nudge(-1.0, area.width), 0.0, a, s))
            }
            Key::Up if pannable => {
                self.with_view(|v, a, s| v.pan(0.0, nudge(1.0, area.height), a, s))
            }
            Key::Down if pannable => {
                self.with_view(|v, a, s| v.pan(0.0, nudge(-1.0, area.height), a, s))
            }
            Key::Left | Key::PageUp | Key::Backspace => self.step(Step::Previous),
            Key::Right | Key::PageDown | Key::Space => self.step(Step::Next),
            Key::Home => self.go_to(0),
            Key::End => self.go_to(self.entries.len().saturating_sub(1)),
            Key::Escape if self.fullscreen => self.set_fullscreen(false, cx),
            // F11: a function key, the same on every layout.
            Key::Raw(87) => self.set_fullscreen(!self.fullscreen, cx),
            _ => match character {
                Some('+' | '=') => self.zoom(ZOOM_STEP, None),
                Some('-') => self.zoom(1.0 / ZOOM_STEP, None),
                Some('0') => self.with_view(|view, _, _| {
                    view.fit();
                    true
                }),
                Some('1') => {
                    let actual = self.actual_size();
                    self.with_view(|view, area, scale| {
                        view.zoom_to(actual, None, area, scale);
                        true
                    })
                }
                Some('r') => self.with_view(|view, _, _| {
                    view.rotate(!key.modifiers.shift);
                    true
                }),
                Some('f') => self.set_fullscreen(!self.fullscreen, cx),
                Some('p') => self.toggle_play(),
                _ => return None,
            },
        };
        cx.set_title(self.title());
        Some(redraw)
    }
}

fn main() -> io::Result<()> {
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let app = Opal::new(path)?;
    run_with_options(
        SurfaceSpec::toplevel(app.title(), APP_ID, (960, 640)),
        RunOptions {
            ui_font_only: true,
            config: Settings::open().ok().map(|(settings, _)| settings),
            ..RunOptions::default()
        },
        app,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, width: u32, height: u32) {
        let pixels = vec![0xff20_4060; (width * height) as usize];
        std::fs::write(
            path,
            crystal_image::encode_png(width, height, &pixels).unwrap(),
        )
        .unwrap();
    }

    /// Waits (blocking, test only) for the worker and applies its result.
    fn settle(opal: &mut Opal, cx: &mut UpdateCx) {
        for _ in 0..500 {
            opal.on_source(DECODE_SOURCE, cx);
            if opal.loading.is_none() && !opal.listing {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn opens_steps_and_zooms() {
        let dir = std::env::temp_dir().join(format!("crystal-opal-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir.join("a.png"), 400, 200);
        write_png(&dir.join("b.png"), 10, 10);
        std::fs::write(dir.join("c.png"), b"not a png").unwrap();
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let mut opal = Opal::new(Some(dir.join("a.png"))).unwrap();
        settle(&mut opal, &mut cx);
        assert_eq!(opal.entries.len(), 3);
        let shown = opal.shown.as_ref().unwrap();
        assert_eq!(shown.view.image.width, 400);
        assert_eq!(opal.title(), "a.png – Opal");

        // 960 wide area: fits at 100%; zooming in makes it pannable.
        assert_eq!(opal.zoom_percent(), Some(100));
        opal.update(Message::ZoomIn, &mut cx);
        opal.update(Message::ZoomIn, &mut cx);
        opal.update(Message::ZoomIn, &mut cx);
        assert!(matches!(opal.shown.as_ref().unwrap().view.zoom, Zoom::Scale(z) if z > 1.9));

        opal.update(Message::Next, &mut cx);
        settle(&mut opal, &mut cx);
        assert_eq!(opal.shown.as_ref().unwrap().view.image.width, 10);

        // A broken file shows an error and keeps the folder.
        opal.update(Message::Next, &mut cx);
        settle(&mut opal, &mut cx);
        assert!(opal.shown.is_none());
        assert!(
            opal.error
                .as_deref()
                .unwrap()
                .starts_with("Opal can't show c.png.")
        );
        // Wraps back to the first picture.
        opal.update(Message::Next, &mut cx);
        settle(&mut opal, &mut cx);
        assert_eq!(opal.index, 0);
        assert!(opal.shown.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_large_jpeg_opens_reduced_and_sharpens_at_100_percent() {
        let dir = std::env::temp_dir().join(format!("crystal-opal-reduce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wide.jpg");
        std::fs::write(&path, include_bytes!("../testdata/wide.jpg")).unwrap();
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let mut opal = Opal::new(Some(path)).unwrap();
        settle(&mut opal, &mut cx);
        let shown = opal.shown.as_ref().unwrap();
        assert_eq!((shown.reduced, shown.view.image.width), (2, 2000));
        assert_eq!(shown.full_size, (4000, 48));
        assert!(opal.info().contains("4000 × 48"));
        opal.update(Message::ToggleActualSize, &mut cx);
        assert_eq!(opal.zoom_percent(), Some(100));
        assert!(opal.shown.as_ref().unwrap().upgrading);
        for _ in 0..500 {
            opal.on_source(DECODE_SOURCE, &mut cx);
            if !opal.shown.as_ref().unwrap().upgrading {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let shown = opal.shown.as_ref().unwrap();
        assert_eq!((shown.reduced, shown.view.image.width), (1, 4000));
        assert_eq!(opal.zoom_percent(), Some(100));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
