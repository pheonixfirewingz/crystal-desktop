use crystal_config::{ConfigStore, ConfigWatcher};
use crystal_sys::{fd::AsFd, fs};
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point};
use crystal_ui::layout::{Column, Row};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, EditResult, EditorPointer, Label, TextArea, TextField};
use crystal_ui::{App, Redraw, RunOptions, Source, SourceSet, UpdateCx, ViewCx, run_with_options};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const APP_ID: &str = "crystal.beryl";
const NOTE_LIMIT: usize = 1024 * 1024;
const AUTOSAVE: Duration = Duration::from_secs(1);
/// Longer autosave debounce in Power saver to reduce SSD writes and fsyncs.
const POWER_SAVER_AUTOSAVE: Duration = Duration::from_secs(5);
static TEMP_ID: AtomicU32 = AtomicU32::new(0);

#[derive(Clone)]
enum Message {
    Pointer(EditorPointer),
    Open,
    Cancel,
}

fn editor_node(editor: &TextArea) -> Node<Message> {
    editor.node(
        |p: Point| Message::Pointer(EditorPointer::Press(p)),
        |p: Point| Message::Pointer(EditorPointer::Drag(p)),
        Message::Pointer(EditorPointer::Scroll(-3)),
        Message::Pointer(EditorPointer::Scroll(3)),
    )
}

struct Beryl {
    path: PathBuf,
    destination: PathBuf,
    editor: TextArea,
    open: Option<TextField>,
    error: Option<String>,
    dirty: bool,
    save_at: Option<Instant>,
    focused: bool,
    no_animations: bool,
    config: Option<(ConfigStore, ConfigWatcher)>,
}

impl Beryl {
    fn new(path: PathBuf) -> io::Result<Self> {
        let (destination, editor) = open_note(&path)?;
        let config = crystal_config::config_path().ok().and_then(|path| {
            let (store, _) = ConfigStore::open_resilient(path).ok()?;
            let watcher = ConfigWatcher::new(store.path()).ok()?;
            Some((store, watcher))
        });
        Ok(Self {
            path,
            destination,
            editor,
            open: None,
            error: None,
            dirty: false,
            save_at: None,
            focused: false,
            no_animations: std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some(),
            config,
        })
    }

    fn active(&self) -> &TextArea {
        self.open.as_deref().unwrap_or(&self.editor)
    }

    fn sync_config(&self, cx: &mut UpdateCx) {
        let config = self.config.as_ref().map(|(store, _)| store.current());
        if let Some(config) = config {
            cx.apply_accessibility(config);
        }
        self.active().set_steady_caret(
            self.no_animations || config.is_some_and(|config| !config.motion_enabled()),
        );
    }

    fn autosave_delay(&self) -> Duration {
        let power_saver = self
            .config
            .as_ref()
            .is_some_and(|(store, _)| store.current().quick.power_saver);
        if power_saver {
            POWER_SAVER_AUTOSAVE
        } else {
            AUTOSAVE
        }
    }

    fn edited(&mut self, result: EditResult) -> Redraw {
        if result.changed && self.open.is_none() {
            self.dirty = true;
            self.save_at = Some(Instant::now() + self.autosave_delay());
        }
        result.redraw()
    }

    fn save(&mut self, explicit: bool) -> bool {
        self.save_at = None;
        if self.dirty || explicit {
            let status = self
                .editor
                .with_text(|text| save_note(&self.destination, text));
            if let Err(error) = status {
                self.error = Some(format!("Could not save {}: {error}", filename(&self.path)));
                return false;
            }
            self.dirty = false;
            self.error = None;
        }
        if explicit
            && let Err(error) =
                crystal_ui::dbus::send_notification(APP_ID, "Note saved", &filename(&self.path))
        {
            self.error = Some(format!("Note saved. Notification unavailable: {error}"));
        }
        true
    }

    fn change_view(&mut self, open: Option<TextField>, cx: &mut UpdateCx) -> Redraw {
        self.active().set_focus(false);
        self.open = open;
        cx.cancel_clipboard();
        self.error = None;
        self.active().set_focus(self.focused);
        self.sync_config(cx);
        Redraw::View
    }
}

impl App for Beryl {
    type Msg = Message;

    fn view(&self, _: &mut ViewCx<'_, Message>) -> Node<Message> {
        if let Some(field) = &self.open {
            let mut children = vec![
                Node::label(Label::new("Open note")),
                editor_node(field).height_px(36.0),
                Node::row(
                    Row::new(vec![
                        Node::button(Button::new("Open").primary().on_click(Message::Open)),
                        Node::button(Button::new("Cancel").on_click(Message::Cancel)),
                    ])
                    .with_gap(8.0),
                ),
            ];
            if let Some(error) = &self.error {
                children.push(error_label(error));
            }
            return Node::column(
                Column::new(children)
                    .with_padding(Insets::all(16.0))
                    .with_gap(8.0),
            )
            .fill_width()
            .fill_height()
            .glass(WidgetGlass::Read);
        }
        let editor = editor_node(&self.editor).key(1u64);
        if let Some(error) = &self.error {
            Node::column(Column::new(vec![error_label(error), editor.grow(1.0)]))
                .fill_width()
                .fill_height()
        } else {
            editor
        }
    }

    fn update(&mut self, msg: Message, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Message::Pointer(event) => self.active().pointer(event, cx.modifiers().shift),
            Message::Cancel => self.change_view(None, cx),
            Message::Open => {
                let Some(field) = &self.open else {
                    return Redraw::None;
                };
                let path = field.with_text(|text| PathBuf::from(text));
                if path.as_os_str().is_empty() || !self.save(false) {
                    return Redraw::View;
                }
                match open_note(&path) {
                    Ok((destination, editor)) => {
                        self.path = path;
                        self.destination = destination;
                        self.editor = editor;
                        cx.set_title(title(&self.path));
                        self.change_view(None, cx)
                    }
                    Err(error) => {
                        self.error = Some(format!("Could not open note: {error}"));
                        Redraw::View
                    }
                }
            }
        }
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.sync_config(cx);
        Redraw::View
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        self.focused = focused;
        self.active().set_focus(focused);
        Redraw::View
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed || key.modifiers.alt || key.modifiers.super_key {
            return None;
        }
        if self.open.is_some() {
            match key.key {
                Key::Escape => return Some(self.update(Message::Cancel, cx)),
                Key::Enter => return Some(self.update(Message::Open, cx)),
                _ => {}
            }
        } else if key.modifiers.ctrl {
            match key.code {
                24 => return Some(self.change_view(Some(TextField::new(String::new())), cx)),
                31 => {
                    self.save(true);
                    return Some(Redraw::View);
                }
                _ => {}
            }
        }
        // Even if the selected action is a no-op, keep editor keys out of
        // framework focus navigation.
        let result = self.active().key(key, cx);
        if result.redraw && !result.changed && self.dirty && self.open.is_none() {
            self.save_at = Some(Instant::now() + AUTOSAVE);
        }
        Some(self.edited(result))
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        let result = self.active().paste(&text);
        self.edited(result)
    }

    fn sources(&self) -> SourceSet<'_> {
        self.config
            .as_ref()
            .map_or_else(SourceSet::new, |(_, watcher)| {
                SourceSet::single(Source::new(1, watcher.as_fd()))
            })
    }

    fn on_source(&mut self, _: u32, cx: &mut UpdateCx) -> Redraw {
        if let Some((store, watcher)) = &mut self.config
            && watcher.changed().unwrap_or(false)
            && store.reload().unwrap_or(false)
        {
            self.sync_config(cx);
            return Redraw::View;
        }
        Redraw::None
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.active()
            .deadline()
            .into_iter()
            .chain(self.save_at)
            .min()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let redraw = self.active().tick(now);
        if self.save_at.is_some_and(|deadline| deadline <= now) {
            let had_error = self.error.is_some();
            if !self.save(false) || had_error {
                return Redraw::View;
            }
        }
        redraw
    }

    fn on_surface_close(&mut self, _: SurfaceId, cx: &mut UpdateCx) {
        if self.save(false) {
            cx.quit();
        } else {
            cx.invalidate_surface(SurfaceId::PRIMARY, Redraw::View);
        }
    }
}

fn error_label(error: &str) -> Node<Message> {
    Node::label(Label::new(error).with_color(ColorToken::Error))
        .padding(Insets::all(8.0))
        .fill_width()
        .glass(WidgetGlass::Read)
}

fn filename(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn title(path: &Path) -> String {
    format!("{} — Beryl", filename(path))
}

fn open_note(path: &Path) -> io::Result<(PathBuf, TextArea)> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("expected a file path"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent)?;
    let path = parent.join(name);
    let mut text = String::new();
    let destination = match fs::symlink_metadata(&path) {
        Ok(_) => {
            let resolved = fs::canonicalize(&path)?;
            let metadata = fs::metadata(&resolved)?;
            if !metadata.is_file() {
                return Err(io::Error::other("expected a regular file"));
            }
            if metadata.len() > NOTE_LIMIT as u64 {
                return Err(io::Error::other("note exceeds 1 MiB"));
            }
            text.reserve_exact(metadata.len() as usize);
            fs::File::open(&resolved)?
                .take(NOTE_LIMIT as u64 + 1)
                .read_to_string(&mut text)?;
            if text.len() > NOTE_LIMIT {
                return Err(io::Error::other("note exceeds 1 MiB"));
            }
            resolved
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => path,
        Err(error) => return Err(error),
    };
    Ok((destination, TextArea::new(text, NOTE_LIMIT)))
}

fn save_note(path: &Path, text: &str) -> io::Result<()> {
    let parent = path.parent().unwrap();
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(_) => return Err(io::Error::other("destination is no longer a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let (temp, mut output) = loop {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(".beryl-{}-{id}.tmp", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        if let Some(metadata) = metadata {
            output.set_permissions(metadata.permissions())?;
        }
        output.write_all(text.as_bytes())?;
        output.sync_all()?;
        fs::rename(&temp, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn main() -> io::Result<()> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let path = std::env::args_os().nth(1).map_or_else(
        || {
            std::env::var_os("HOME")
                .map_or_else(PathBuf::new, PathBuf::from)
                .join("notes.txt")
        },
        PathBuf::from,
    );
    let app = Beryl::new(path)?;
    run_with_options(
        SurfaceSpec::toplevel(title(&app.path), APP_ID, (640, 450)),
        RunOptions {
            ui_font_only: true,
            ..RunOptions::default()
        },
        app,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_replaces_the_autosave_deadline_and_saves_the_latest_text() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-test-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("note.txt");
        fs::write(&path, "one").unwrap();
        let (destination, editor) = open_note(&path).unwrap();
        let mut app = Beryl {
            path: path.clone(),
            destination,
            editor,
            open: None,
            error: None,
            dirty: false,
            save_at: None,
            focused: false,
            no_animations: false,
            config: None,
        };
        let edit = app.editor.paste("a");
        app.edited(edit);
        let first = app.save_at.unwrap();
        let edit = app.editor.paste("b");
        app.edited(edit);
        let latest = app.save_at.unwrap();
        assert!(latest >= first);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.on_deadline(latest - Duration::from_nanos(1), &mut cx);
        assert_eq!(fs::read_to_string(&path).unwrap(), "one");
        app.on_deadline(latest, &mut cx);
        assert_eq!(fs::read_to_string(&path).unwrap(), "abone");
        assert_eq!(app.next_deadline(), None);
        fs::remove_dir_all(directory).unwrap();
    }
}
