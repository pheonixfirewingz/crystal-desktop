//! XDG Desktop Portal backend (`org.freedesktop.impl.portal.desktop.crystal`).
//!
//! Serves all general Crystal desktop portal interfaces on one session D-Bus
//! connection and one poll thread (blocking in `crystal_sys::poll::wait` with
//! `None` while idle — zero idle wakeups) so Crystal needs no GTK portal
//! fallback:
//!
//! - `org.freedesktop.impl.portal.Settings` (colour scheme, accent, contrast,
//!   pointer and text size)
//! - `org.freedesktop.impl.portal.FileChooser` (native `FileChooser` modal)
//! - `org.freedesktop.impl.portal.AppChooser` (native `Open With` modal)
//! - `org.freedesktop.impl.portal.OpenURI` (Lattice for folders, `xdg-open` for URIs/files)
//! - `org.freedesktop.impl.portal.Notification` (Crystal banner & centre)
//! - `org.freedesktop.impl.portal.Inhibit` (compositor idle/suspend inhibition)
//! - `org.freedesktop.impl.portal.GlobalShortcuts` (compositor key bindings)
//! - `org.freedesktop.impl.portal.Access` (permission confirmation modal)
//! - `org.freedesktop.impl.portal.Background` (app states from the compositor's windows)
//! - `org.freedesktop.impl.portal.Account` (user identity and avatar)
//! - `org.freedesktop.impl.portal.Wallpaper` (desktop wallpaper)
//! - `org.freedesktop.impl.portal.Print` (print dialog and CUPS jobs, see `print`)
//! - `org.freedesktop.impl.portal.Email` (`mailto:` via default handler)
//! - `org.freedesktop.impl.portal.DynamicLauncher` (launcher confirmation)
//! - `org.freedesktop.impl.portal.Lockdown` (desktop lockdown flags)
//! - `org.freedesktop.impl.portal.Secret` (per-app keys in the user's keyring, see `keyring`)
//!
//! `Screenshot`, `PickColor`, and `ScreenCast` are not here: screen pixels
//! leave the compositor only through `crystal-capture`, which serves those
//! interfaces itself (`crystal-portals.conf`).
//!
//! Location and Camera have no backend interface: the frontend talks to
//! GeoClue and PipeWire itself and asks the user through `Access`.

pub mod app_chooser;
mod keyring;
pub mod print;

use crate::app_chooser::{
    AppChooserDialog, AppChooserMsg, AppChooserOutcome, AppChooserRequest, MAX_CHOICES,
};
use crate::print::{PrintDialog, PrintMsg, PrintOutcome, PrintRequest, PrintSettings};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::apps::AppEntry;
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use crystal_ui::event::{Breakpoint, Key, KeyEvent};
use crystal_ui::geom::Size;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Justify, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Button, EditorPointer, FieldBox, FileChooser, FileChooserEvent, FileChooserMsg, FileFilter,
    Icon, Label, TextField,
};
use crystal_ui::{Redraw, UpdateCx};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const APPEARANCE: &str = "org.freedesktop.appearance";
pub const INTERFACE: &str = "org.gnome.desktop.interface";

/// Appearance values published through `org.freedesktop.impl.portal.Settings`.
#[derive(Clone, Debug, PartialEq)]
pub struct PortalLook {
    pub dark: bool,
    /// `0xRRGGBB`.
    pub accent: u32,
    pub contrast: bool,
    pub cursor_theme: String,
    pub cursor_size: u32,
    pub text_scale: f32,
}

/// The red, green, and blue bytes of a `0xRRGGBB` accent.
pub fn accent_rgb(accent: u32) -> (u8, u8, u8) {
    ((accent >> 16) as u8, (accent >> 8) as u8, accent as u8)
}

/// A text scale rounded to hundredths, without the noise of widening the
/// `f32` (`1.1`, not `1.100000023841858`).
pub fn text_factor(text_scale: f32) -> f64 {
    (f64::from(text_scale) * 100.0).round() / 100.0
}

impl PortalLook {
    /// The portal's settings: namespace, key, and value.
    pub fn settings(&self) -> Vec<(&'static str, &'static str, Value)> {
        let (r, g, b) = accent_rgb(self.accent);
        vec![
            (
                APPEARANCE,
                "color-scheme",
                Value::U32(if self.dark { 1 } else { 2 }),
            ),
            (
                APPEARANCE,
                "accent-color",
                Value::Struct(vec![
                    Value::F64(f64::from(r) / 255.0),
                    Value::F64(f64::from(g) / 255.0),
                    Value::F64(f64::from(b) / 255.0),
                ]),
            ),
            (APPEARANCE, "contrast", Value::U32(u32::from(self.contrast))),
            (
                INTERFACE,
                "cursor-theme",
                Value::Str(self.cursor_theme.clone()),
            ),
            (
                INTERFACE,
                "cursor-size",
                Value::I32(self.cursor_size as i32),
            ),
            (
                INTERFACE,
                "text-scaling-factor",
                Value::F64(text_factor(self.text_scale)),
            ),
        ]
    }
}

/// Picks the settings a `ReadAll` namespace list asks for (`*` suffixes
/// are globs; an empty list means all).
pub fn wants(namespaces: &[String], namespace: &str) -> bool {
    namespaces.is_empty()
        || namespaces
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => namespace.starts_with(prefix),
                None => pattern == namespace || pattern.is_empty(),
            })
}

const PORTAL_NAME: &str = "org.freedesktop.impl.portal.desktop.crystal";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

const IFACE_SETTINGS: &str = "org.freedesktop.impl.portal.Settings";
const IFACE_FILE_CHOOSER: &str = "org.freedesktop.impl.portal.FileChooser";
const IFACE_APP_CHOOSER: &str = "org.freedesktop.impl.portal.AppChooser";
const IFACE_OPEN_URI: &str = "org.freedesktop.impl.portal.OpenURI";
const FILE_MANAGER_NAME: &str = "org.freedesktop.FileManager1";
const IFACE_FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const IFACE_NOTIFICATION: &str = "org.freedesktop.impl.portal.Notification";
const IFACE_INHIBIT: &str = "org.freedesktop.impl.portal.Inhibit";
const IFACE_GLOBAL_SHORTCUTS: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
const IFACE_ACCESS: &str = "org.freedesktop.impl.portal.Access";
const IFACE_BACKGROUND: &str = "org.freedesktop.impl.portal.Background";
const IFACE_ACCOUNT: &str = "org.freedesktop.impl.portal.Account";
const IFACE_WALLPAPER: &str = "org.freedesktop.impl.portal.Wallpaper";
const IFACE_PRINT: &str = "org.freedesktop.impl.portal.Print";
const IFACE_EMAIL: &str = "org.freedesktop.impl.portal.Email";
const IFACE_DYNAMIC_LAUNCHER: &str = "org.freedesktop.impl.portal.DynamicLauncher";
const IFACE_LOCKDOWN: &str = "org.freedesktop.impl.portal.Lockdown";
const IFACE_SECRET: &str = "org.freedesktop.impl.portal.Secret";
/// Maximum action buttons kept on a portal notification.
const MAX_NOTIFICATION_BUTTONS: usize = 3;
/// Print requests open or sending at once; more are refused.
const MAX_PENDING_PRINTS: usize = 4;
/// Settings `PreparePrint` answered, kept for the `Print` that follows.
const MAX_PRINT_TOKENS: usize = 16;
/// Secret requests waiting on the keyring at once; more are refused.
const MAX_PENDING_SECRETS: usize = 8;
/// FileChooser requests open at once; more are refused.
const MAX_PENDING_FILE_CHOOSERS: usize = 8;
/// AppChooser requests open at once; more are refused.
const MAX_PENDING_APP_CHOOSERS: usize = 8;
/// Access confirmation dialogs open at once; more are refused.
const MAX_PENDING_ACCESS: usize = 16;
/// Active portal inhibitors tracked at once; more are refused.
const MAX_INHIBITORS: usize = 64;
/// Active GlobalShortcuts sessions tracked at once; more are refused.
const MAX_SHORTCUT_SESSIONS: usize = 32;
/// Most shortcuts bound in a single GlobalShortcuts session.
const MAX_SHORTCUTS_PER_SESSION: usize = 64;
const IFACE_REQUEST: &str = "org.freedesktop.impl.portal.Request";
const IFACE_SESSION: &str = "org.freedesktop.impl.portal.Session";

/// Portal response codes per the XDG Desktop Portal specification.
const RESPONSE_OK: u32 = 0;
const RESPONSE_CANCELLED: u32 = 1;
const RESPONSE_OTHER: u32 = 2;

/// Inhibit flags (`org.freedesktop.portal.Inhibit`).
const INHIBIT_SUSPEND: u32 = 4;
const INHIBIT_IDLE: u32 = 8;

/// Width of the confirmation modal cards.
pub const SCREENCAST_MODAL_WIDTH: u32 = 420;

/// Kind of FileChooser portal request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChooserKind {
    Open { directory: bool },
    Save { current_name: String },
    SaveFiles { files: Vec<String> },
}

/// Request sent to `crystal-shell` to open a native FileChooser modal.
#[derive(Clone, Debug)]
pub struct FileChooserRequest {
    pub handle: String,
    pub title: String,
    pub accept_label: String,
    pub start_dir: PathBuf,
    pub kind: FileChooserKind,
}

/// Request sent to `crystal-shell` to show a Crystal Glass portal permission
/// confirmation dialog (`Access`, `DynamicLauncher`).
#[derive(Clone, Debug)]
pub struct AccessRequest {
    pub handle: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub grant_label: String,
    pub deny_label: String,
}

/// Events delivered from the portal D-Bus thread to `crystal-shell`.
#[derive(Debug)]
pub enum PortalEvent {
    OpenFileChooser(FileChooserRequest),
    OpenAppChooser(AppChooserRequest),
    UpdateAppChooser {
        handle: String,
        choices: Vec<String>,
    },
    CloseDialog {
        handle: String,
    },
    ConfirmAccess(AccessRequest),
    OpenPrintDialog(PrintRequest),
    SetWallpaper(PathBuf),
    AddNotification {
        app_id: String,
        id: String,
        title: String,
        body: String,
        /// `(action, label)` from the `buttons` option.
        buttons: Vec<(String, String)>,
        /// The `default-action` option.
        default_action: Option<String>,
        /// `priority` is `urgent`.
        critical: bool,
    },
    RemoveNotification {
        app_id: String,
        id: String,
    },
    InhibitChanged(bool),
    RegisterShortcut {
        id: u32,
        mods: u32,
        key: u32,
    },
    UnregisterShortcut {
        id: u32,
    },
    /// Hands a spawned opener process (`xdg-open`, `crystal-lattice`) to the
    /// shell's child reaper instead of spawning a reaper thread per launch.
    ReapChild(std::process::Child),
}

/// Commands sent from `crystal-shell` back to the portal D-Bus thread.
enum PortalCommand {
    FileChooserDone {
        handle: String,
        paths: Option<Vec<PathBuf>>,
    },
    AppChooserDone {
        handle: String,
        choice: Option<String>,
    },
    AccessDecision {
        handle: String,
        approved: bool,
    },
    ShortcutTriggered {
        id: u32,
        pressed: bool,
    },
    NotificationAction {
        app_id: String,
        id: String,
        action: String,
    },
    SecretDone {
        handle: String,
        outcome: crate::keyring::Outcome,
    },
    PrintersLoaded {
        handle: String,
        printers: Result<Vec<crystal_ui::ipp::Printer>, String>,
    },
    PrintDecision {
        handle: String,
        settings: Option<PrintSettings>,
    },
    PrintDone {
        handle: String,
        title: String,
        result: Result<i32, String>,
    },
    AppStates(Vec<(String, u32)>),
}

/// UI messages for active portal modals in `crystal-shell`.
#[derive(Clone, Debug, PartialEq)]
pub enum PortalDialogMsg {
    File(FileChooserMsg),
    /// A click or drag in a save dialog's name field.
    SaveName(EditorPointer),
    AppChooser(AppChooserMsg),
    AccessGrant,
    AccessDeny,
    Print(PrintMsg),
    /// Replace the existing files a save dialog asked about.
    ReplaceConfirm,
    /// Back to the save dialog without replacing.
    ReplaceCancel,
}

/// How long after a dialog (or its replace question) appears Enter and
/// its default buttons are ignored, so an Enter typed into the window
/// below never answers it.
pub const INPUT_DELAY: Duration = Duration::from_millis(600);

/// Active modal dialog owned by `crystal-shell` on behalf of a portal
/// request. For [`INPUT_DELAY`] after it appears it ignores Enter and the
/// buttons that grant, print, or replace.
pub struct PortalDialog {
    dialog: Dialog,
    /// When the dialog, or the replace question in it, appeared.
    shown: Instant,
}

impl PortalDialog {
    fn wrap(dialog: Dialog) -> Self {
        Self {
            dialog,
            shown: Instant::now(),
        }
    }

    pub fn from_file_request(req: FileChooserRequest) -> Self {
        Self::wrap(Dialog::from_file_request(req))
    }

    pub fn from_app_chooser_request(req: AppChooserRequest, installed: &[AppEntry]) -> Self {
        Self::wrap(Dialog::from_app_chooser_request(req, installed))
    }

    pub fn update_app_chooser_choices(
        &mut self,
        handle: &str,
        choices: &[String],
        installed: &[AppEntry],
    ) -> bool {
        self.dialog
            .update_app_chooser_choices(handle, choices, installed)
    }

    pub fn from_access_request(req: AccessRequest) -> Self {
        Self::wrap(Dialog::Access(req))
    }

    pub fn from_print_request(req: PrintRequest) -> Self {
        Self::wrap(Dialog::Print(Box::new(PrintDialog::new(req))))
    }

    pub fn handle(&self) -> &str {
        self.dialog.handle()
    }

    /// The descriptor to poll while the file chooser reads a folder or a
    /// preview elsewhere; call [`Self::poll`] when it is readable.
    pub fn source(&self) -> Option<BorrowedFd<'_>> {
        self.dialog.source()
    }

    /// Shows what the file chooser's reader finished.
    pub fn poll(&mut self) -> DialogOutcome {
        self.dialog.poll()
    }

    pub fn type_text(&mut self, text: &str) -> bool {
        if self.dialog.replacing().is_some() {
            return false;
        }
        self.dialog.type_text(text)
    }

    /// Whether the dialog appeared too recently to take Enter or a
    /// default button.
    fn settling(&self) -> bool {
        self.shown.elapsed() < INPUT_DELAY
    }

    /// `cx` carries the clipboard for the text fields.
    pub fn key(&mut self, event: &KeyEvent, cx: &mut UpdateCx) -> DialogOutcome {
        if event.key == Key::Enter && self.settling() {
            return DialogOutcome::Unchanged;
        }
        if let Some(outcome) = self.replace_key(event) {
            return outcome;
        }
        let outcome = self.dialog.key(event, cx);
        self.confirm_replace(outcome)
    }

    pub fn update(&mut self, msg: PortalDialogMsg) -> DialogOutcome {
        let grants = matches!(
            msg,
            PortalDialogMsg::AccessGrant
                | PortalDialogMsg::ReplaceConfirm
                | PortalDialogMsg::Print(PrintMsg::Confirm)
                | PortalDialogMsg::AppChooser(AppChooserMsg::Confirm)
        );
        if grants && self.settling() {
            return DialogOutcome::Unchanged;
        }
        match msg {
            PortalDialogMsg::ReplaceConfirm => return self.answer_replace(true),
            PortalDialogMsg::ReplaceCancel => return self.answer_replace(false),
            _ if self.dialog.replacing().is_some() => return DialogOutcome::Unchanged,
            _ => {}
        }
        let outcome = self.dialog.update(msg);
        self.confirm_replace(outcome)
    }

    /// Enter and Escape answer an open replace question; other keys do
    /// nothing while it shows.
    fn replace_key(&mut self, event: &KeyEvent) -> Option<DialogOutcome> {
        self.dialog.replacing()?;
        Some(match event.key {
            Key::Enter => self.answer_replace(true),
            Key::Escape => self.answer_replace(false),
            _ => DialogOutcome::Unchanged,
        })
    }

    fn answer_replace(&mut self, replace: bool) -> DialogOutcome {
        let Dialog::FileChooser {
            handle, replacing, ..
        } = &mut self.dialog
        else {
            return DialogOutcome::Unchanged;
        };
        let Some(paths) = replacing.take() else {
            return DialogOutcome::Unchanged;
        };
        if !replace {
            return DialogOutcome::Changed;
        }
        DialogOutcome::FilePicked {
            handle: handle.clone(),
            paths: Some(paths),
        }
    }

    /// A save that would replace existing files asks first.
    fn confirm_replace(&mut self, outcome: DialogOutcome) -> DialogOutcome {
        let Dialog::FileChooser {
            kind: FileChooserKind::Save { .. } | FileChooserKind::SaveFiles { .. },
            replacing,
            ..
        } = &mut self.dialog
        else {
            return outcome;
        };
        let DialogOutcome::FilePicked {
            paths: Some(paths), ..
        } = &outcome
        else {
            return outcome;
        };
        if !paths.iter().any(|path| would_replace(path)) {
            return outcome;
        }
        *replacing = Some(paths.clone());
        self.shown = Instant::now();
        DialogOutcome::Changed
    }

    pub fn view<M: Clone + From<PortalDialogMsg> + From<FileChooserMsg>>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
    ) -> Node<M> {
        match self.dialog.replacing() {
            Some(paths) => replace_view(paths, viewport),
            None => self.dialog.view(viewport, breakpoint),
        }
    }

    /// Waits for the file chooser's folder read and backdates the dialog
    /// so tests need not wait out [`INPUT_DELAY`]. The chooser starts in
    /// home and waits only a moment for its start folder; on a busy machine
    /// (or a busy `/tmp`) the read outlasts that, and a save would go to
    /// home.
    #[cfg(test)]
    fn settled(mut self) -> Self {
        loop {
            {
                let Some(fd) = self.source() else {
                    break;
                };
                let mut fds = [crystal_sys::poll::PollFd::readable(fd)];
                crystal_sys::poll::wait(&mut fds, None).expect("poll the chooser's reader");
            }
            self.poll();
        }
        self.shown = Instant::now()
            .checked_sub(INPUT_DELAY)
            .unwrap_or(self.shown);
        self
    }
}

/// Whether saving to `path` would overwrite something: anything there but
/// a folder (`SaveFiles` with no names returns the folder itself).
fn would_replace(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| !meta.is_dir())
}

/// The question a save dialog asks before replacing existing files.
fn replace_view<M: Clone + From<PortalDialogMsg>>(paths: &[PathBuf], viewport: Size) -> Node<M> {
    let existing: Vec<&PathBuf> = paths.iter().filter(|path| would_replace(path)).collect();
    let name = |path: &Path| -> String {
        path.file_name()
            .map(|name| name.to_string_lossy().chars().take(80).collect())
            .unwrap_or_default()
    };
    let title = match existing.as_slice() {
        [one] => format!("Replace “{}”?", name(one)),
        many => format!("Replace {} files?", many.len()),
    };
    let folder = existing
        .first()
        .and_then(|path| path.parent())
        .map(name)
        .unwrap_or_default();
    let body = if existing.len() == 1 {
        format!("A file with this name already exists in “{folder}”. Replacing it overwrites it.")
    } else {
        format!(
            "Files with these names already exist in “{folder}”. Replacing them overwrites them."
        )
    };
    let rows: Vec<Node<M>> = vec![
        Node::row(
            Row::new(vec![
                Node::icon(
                    Icon::new(IconName::CircleInfo)
                        .with_size(20.0)
                        .with_color(ColorToken::Warn),
                ),
                Node::label(Label::new(title).with_style(TextStyle::title())),
            ])
            .with_gap(10.0)
            .with_align(Align::Center),
        )
        .fill_width(),
        Node::label(Label::new(body).with_style(TextStyle::body()).wrap(None)).fill_width(),
        Node::row(
            Row::new(vec![
                Node::button(
                    Button::new("Cancel").on_click(M::from(PortalDialogMsg::ReplaceCancel)),
                ),
                Node::button(
                    Button::new("Replace")
                        .danger()
                        .on_click(M::from(PortalDialogMsg::ReplaceConfirm)),
                ),
            ])
            .with_gap(10.0)
            .with_justify(Justify::End)
            .with_align(Align::Center),
        )
        .fill_width(),
    ];
    crystal_ui::widgets::dialog_card(rows, 14.0, SCREENCAST_MODAL_WIDTH as f32, viewport)
}

/// The dialog itself, without the input delay and replace question.
enum Dialog {
    FileChooser {
        handle: String,
        chooser: Box<FileChooser>,
        kind: FileChooserKind,
        /// The typed file name (save dialogs only).
        save_name: TextField,
        /// The paths a save would write, while the user is asked whether
        /// to replace the files already there.
        replacing: Option<Vec<PathBuf>>,
    },
    AppChooser(Box<AppChooserDialog>),
    Access(AccessRequest),
    Print(Box<PrintDialog>),
}

impl Dialog {
    /// The paths a replace question asks about, while it shows.
    fn replacing(&self) -> Option<&[PathBuf]> {
        match self {
            Self::FileChooser { replacing, .. } => replacing.as_deref(),
            _ => None,
        }
    }

    fn from_file_request(req: FileChooserRequest) -> Self {
        let save_name = match &req.kind {
            FileChooserKind::Save { current_name } => save_name_field(current_name),
            _ => TextField::new(String::new()).with_limit(0),
        };
        let chooser = Box::new(FileChooser::new(
            req.title,
            req.accept_label,
            FileFilter::ALL,
            Some(&req.start_dir),
        ));
        let mut dialog = Self::FileChooser {
            handle: req.handle,
            chooser,
            kind: req.kind,
            save_name,
            replacing: None,
        };
        dialog.sync_ready();
        dialog
    }

    /// Enables the chooser's accept button for saving once there is a name,
    /// and always for folder pickers: neither needs a selected file.
    fn sync_ready(&mut self) {
        if let Self::FileChooser {
            chooser,
            kind,
            save_name,
            ..
        } = self
        {
            chooser.set_ready(match kind {
                FileChooserKind::Save { .. } => {
                    Some(save_name.with_text(|name| valid_save_name(name.trim())))
                }
                FileChooserKind::SaveFiles { .. } | FileChooserKind::Open { directory: true } => {
                    Some(true)
                }
                FileChooserKind::Open { directory: false } => None,
            });
        }
    }

    fn from_app_chooser_request(req: AppChooserRequest, installed: &[AppEntry]) -> Self {
        Self::AppChooser(Box::new(AppChooserDialog::new(req, installed)))
    }

    fn update_app_chooser_choices(
        &mut self,
        handle: &str,
        choices: &[String],
        installed: &[AppEntry],
    ) -> bool {
        if let Self::AppChooser(dialog) = self
            && dialog.handle == handle
        {
            dialog.update_choices(choices, installed);
            return true;
        }
        false
    }

    /// The descriptor to poll while the file chooser reads a folder or a
    /// preview elsewhere; call [`Self::poll`] when it is readable.
    fn source(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::FileChooser { chooser, .. } => chooser.source(),
            _ => None,
        }
    }

    /// Shows what the file chooser's reader finished.
    fn poll(&mut self) -> DialogOutcome {
        let Self::FileChooser { chooser, .. } = self else {
            return DialogOutcome::Unchanged;
        };
        let outcome = match chooser.poll() {
            FileChooserEvent::Changed => DialogOutcome::Changed,
            _ => DialogOutcome::Unchanged,
        };
        self.sync_ready();
        outcome
    }

    fn handle(&self) -> &str {
        match self {
            Self::FileChooser { handle, .. } => handle,
            Self::AppChooser(dialog) => &dialog.handle,
            Self::Access(req) => &req.handle,
            Self::Print(dialog) => &dialog.handle,
        }
    }

    fn type_text(&mut self, text: &str) -> bool {
        let changed = self.type_text_inner(text);
        self.sync_ready();
        changed
    }

    fn type_text_inner(&mut self, text: &str) -> bool {
        match self {
            Self::AppChooser(dialog) => dialog.type_text(text),
            Self::FileChooser {
                kind: FileChooserKind::Save { .. },
                save_name,
                ..
            } => {
                let line = text.split(['\r', '\n']).next().unwrap_or_default();
                let name: String = line
                    .chars()
                    .filter(|&ch| !ch.is_control() && ch != '/')
                    .collect();
                save_name.paste(&name).changed
            }
            _ => false,
        }
    }

    fn key(&mut self, event: &KeyEvent, cx: &mut UpdateCx) -> DialogOutcome {
        let outcome = self.key_inner(event, cx);
        self.sync_ready();
        outcome
    }

    fn key_inner(&mut self, event: &KeyEvent, cx: &mut UpdateCx) -> DialogOutcome {
        match self {
            Self::AppChooser(dialog) => {
                let outcome = dialog.key(event, cx);
                app_chooser_outcome(dialog, outcome)
            }
            Self::Print(dialog) => {
                let outcome = dialog.key(event);
                print_outcome(dialog, outcome)
            }
            Self::Access(req) => match event.key {
                Key::Escape => DialogOutcome::Access {
                    handle: req.handle.clone(),
                    approved: false,
                },
                Key::Enter => DialogOutcome::Access {
                    handle: req.handle.clone(),
                    approved: true,
                },
                _ => DialogOutcome::Unchanged,
            },
            Self::FileChooser {
                handle,
                chooser,
                kind,
                save_name,
                ..
            } => {
                if matches!(kind, FileChooserKind::Save { .. }) {
                    if event.key == Key::Enter {
                        let Some(path) = save_path(chooser, save_name) else {
                            return DialogOutcome::Unchanged;
                        };
                        return DialogOutcome::FilePicked {
                            handle: handle.clone(),
                            paths: Some(vec![path]),
                        };
                    }
                    // A slash would leave the chosen folder.
                    if event.text == Some('/') && !event.modifiers.ctrl {
                        return DialogOutcome::Unchanged;
                    }
                    // The list keeps Up, Down, paging, Escape and Ctrl+H,
                    // and Backspace on an empty name (up a folder).
                    let list_key = matches!(
                        event.key,
                        Key::Escape | Key::Up | Key::Down | Key::PageUp | Key::PageDown
                    ) || (event.modifiers.ctrl
                        && event.mapped.is_some_and(|c| c.eq_ignore_ascii_case(&'h')))
                        || (event.key == Key::Backspace && save_name.with_text(str::is_empty));
                    if !list_key {
                        let result = save_name.key(event, cx);
                        return if result.redraw {
                            DialogOutcome::Changed
                        } else {
                            DialogOutcome::Unchanged
                        };
                    }
                }
                if matches!(kind, FileChooserKind::Open { directory: true })
                    && event.key == Key::Enter
                    && chooser.selection().is_none()
                {
                    return DialogOutcome::FilePicked {
                        handle: handle.clone(),
                        paths: Some(vec![chooser.dir().to_path_buf()]),
                    };
                }
                let ev = chooser.key(event);
                map_chooser_event(handle, chooser, kind, save_name, ev)
            }
        }
    }

    fn update(&mut self, msg: PortalDialogMsg) -> DialogOutcome {
        let outcome = self.update_inner(msg);
        self.sync_ready();
        outcome
    }

    fn update_inner(&mut self, msg: PortalDialogMsg) -> DialogOutcome {
        match (self, msg) {
            (
                Self::FileChooser {
                    handle,
                    chooser,
                    kind,
                    save_name,
                    ..
                },
                PortalDialogMsg::File(fmsg),
            ) => {
                if matches!(fmsg, FileChooserMsg::Confirm) {
                    match kind {
                        FileChooserKind::Open { directory: true } => {
                            let target = chooser
                                .selection()
                                .filter(|p| p.is_dir())
                                .unwrap_or_else(|| chooser.dir().to_path_buf());
                            return DialogOutcome::FilePicked {
                                handle: handle.clone(),
                                paths: Some(vec![target]),
                            };
                        }
                        FileChooserKind::Save { .. } => {
                            let Some(path) = save_path(chooser, save_name) else {
                                return DialogOutcome::Unchanged;
                            };
                            return DialogOutcome::FilePicked {
                                handle: handle.clone(),
                                paths: Some(vec![path]),
                            };
                        }
                        FileChooserKind::SaveFiles { files } => {
                            let base = chooser.dir();
                            let paths: Vec<PathBuf> = if files.is_empty() {
                                vec![base.to_path_buf()]
                            } else {
                                files
                                    .iter()
                                    .map(|f| {
                                        let leaf = Path::new(f)
                                            .file_name()
                                            .unwrap_or_else(|| std::ffi::OsStr::new("file"));
                                        base.join(leaf)
                                    })
                                    .collect()
                            };
                            return DialogOutcome::FilePicked {
                                handle: handle.clone(),
                                paths: Some(paths),
                            };
                        }
                        FileChooserKind::Open { directory: false } => {}
                    }
                }
                let ev = chooser.update(fmsg);
                map_chooser_event(handle, chooser, kind, save_name, ev)
            }
            (
                Self::FileChooser {
                    kind: FileChooserKind::Save { .. },
                    save_name,
                    ..
                },
                PortalDialogMsg::SaveName(event),
            ) => {
                if save_name.pointer(event, false) == Redraw::None {
                    DialogOutcome::Unchanged
                } else {
                    DialogOutcome::Changed
                }
            }
            (Self::AppChooser(dialog), PortalDialogMsg::AppChooser(msg)) => {
                let outcome = dialog.update(msg);
                app_chooser_outcome(dialog, outcome)
            }
            (Self::Access(req), PortalDialogMsg::AccessGrant) => DialogOutcome::Access {
                handle: req.handle.clone(),
                approved: true,
            },
            (Self::Access(req), PortalDialogMsg::AccessDeny) => DialogOutcome::Access {
                handle: req.handle.clone(),
                approved: false,
            },
            (Self::Print(dialog), PortalDialogMsg::Print(msg)) => {
                let outcome = dialog.update(msg);
                print_outcome(dialog, outcome)
            }
            _ => DialogOutcome::Unchanged,
        }
    }

    fn view<M: Clone + From<PortalDialogMsg> + From<FileChooserMsg>>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
    ) -> Node<M> {
        match self {
            Self::AppChooser(dialog) => dialog.view(
                viewport,
                |msg| M::from(PortalDialogMsg::AppChooser(msg)),
                |event| M::from(PortalDialogMsg::AppChooser(AppChooserMsg::Query(event))),
            ),
            Self::Print(dialog) => {
                dialog.view(viewport, |msg| M::from(PortalDialogMsg::Print(msg)))
            }
            Self::FileChooser {
                chooser,
                kind,
                save_name,
                ..
            } => {
                let name = matches!(kind, FileChooserKind::Save { .. }).then(|| {
                    FieldBox::new(
                        save_name.node_with(|event| M::from(PortalDialogMsg::SaveName(event))),
                    )
                    .placeholder(save_name, "untitled")
                    .focused(true)
                    .node()
                });
                chooser.view_with(viewport, breakpoint, name)
            }
            Self::Access(req) => {
                let mut rows: Vec<Node<M>> = vec![
                    Node::row(
                        Row::new(vec![
                            Node::icon(
                                Icon::new(IconName::ShieldHalved)
                                    .with_size(20.0)
                                    .with_color(ColorToken::Accent),
                            ),
                            Node::label(Label::new(&req.title).with_style(TextStyle::title())),
                        ])
                        .with_gap(10.0)
                        .with_align(Align::Center),
                    )
                    .fill_width(),
                ];
                if !req.subtitle.is_empty() {
                    rows.push(
                        Node::label(
                            Label::new(&req.subtitle)
                                .with_style(TextStyle::body())
                                .wrap(None),
                        )
                        .fill_width(),
                    );
                }
                if !req.body.is_empty() {
                    rows.push(
                        Node::label(
                            Label::new(&req.body)
                                .with_style(TextStyle::caption())
                                .with_color(ColorToken::Text2)
                                .wrap(None),
                        )
                        .fill_width(),
                    );
                }
                rows.push(
                    Node::row(
                        Row::new(vec![
                            Node::button(
                                Button::new(&req.deny_label)
                                    .on_click(M::from(PortalDialogMsg::AccessDeny)),
                            ),
                            Node::button(
                                Button::new(&req.grant_label)
                                    .primary()
                                    .on_click(M::from(PortalDialogMsg::AccessGrant)),
                            ),
                        ])
                        .with_gap(10.0)
                        .with_justify(Justify::End)
                        .with_align(Align::Center),
                    )
                    .fill_width(),
                );
                crystal_ui::widgets::dialog_card(
                    rows,
                    14.0,
                    SCREENCAST_MODAL_WIDTH as f32,
                    viewport,
                )
            }
        }
    }
}

fn app_chooser_outcome(dialog: &AppChooserDialog, outcome: AppChooserOutcome) -> DialogOutcome {
    match outcome {
        AppChooserOutcome::Unchanged => DialogOutcome::Unchanged,
        AppChooserOutcome::Changed => DialogOutcome::Changed,
        AppChooserOutcome::Done(choice) => DialogOutcome::AppChosen {
            handle: dialog.handle.clone(),
            choice,
        },
    }
}

fn print_outcome(dialog: &PrintDialog, outcome: PrintOutcome) -> DialogOutcome {
    match outcome {
        PrintOutcome::Unchanged => DialogOutcome::Unchanged,
        PrintOutcome::Changed => DialogOutcome::Changed,
        PrintOutcome::Done(settings) => DialogOutcome::Print {
            handle: dialog.handle.clone(),
            settings,
        },
    }
}

/// Longest file name a save dialog takes, in bytes (Linux `NAME_MAX`).
const MAX_SAVE_NAME: usize = 255;

/// A focused name field holding `name`, with the caret at its end.
fn save_name_field(name: &str) -> TextField {
    let field = TextField::new(name.to_owned()).with_limit(MAX_SAVE_NAME);
    let end = field.with_text(str::len);
    let _ = field.set_selection(end, end);
    field.set_focus(true);
    field
}

/// Whether `name` (trimmed) names a file in the chosen folder: not
/// empty, and not `.` or `..`, which name a folder. Slashes and control
/// characters are kept out as the name is typed.
fn valid_save_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
}

/// Where a save dialog saves: the typed name (or "untitled") in the
/// chooser's folder; `None` for `.` or `..`.
fn save_path(chooser: &FileChooser, save_name: &TextField) -> Option<PathBuf> {
    save_name.with_text(|name| {
        let name = name.trim();
        let name = if name.is_empty() { "untitled" } else { name };
        valid_save_name(name).then(|| chooser.dir().join(name))
    })
}

fn map_chooser_event(
    handle: &str,
    chooser: &FileChooser,
    kind: &FileChooserKind,
    save_name: &mut TextField,
    event: FileChooserEvent,
) -> DialogOutcome {
    match event {
        FileChooserEvent::Unchanged => DialogOutcome::Unchanged,
        FileChooserEvent::Changed => {
            if matches!(kind, FileChooserKind::Save { .. })
                && let Some(sel) = chooser.selection()
                && let Some(name) = sel.file_name().and_then(|n| n.to_str())
            {
                *save_name = save_name_field(name);
            }
            DialogOutcome::Changed
        }
        FileChooserEvent::Picked(path) => DialogOutcome::FilePicked {
            handle: handle.to_owned(),
            paths: Some(vec![path]),
        },
        FileChooserEvent::Cancelled => DialogOutcome::FilePicked {
            handle: handle.to_owned(),
            paths: None,
        },
    }
}

/// Result of handling input in [`PortalDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogOutcome {
    Unchanged,
    Changed,
    FilePicked {
        handle: String,
        paths: Option<Vec<PathBuf>>,
    },
    AppChosen {
        handle: String,
        choice: Option<String>,
    },
    Access {
        handle: String,
        approved: bool,
    },
    Print {
        handle: String,
        settings: Option<PrintSettings>,
    },
}

/// Handle to the Crystal XDG Desktop Portal backend thread.
pub struct Portal {
    look: Arc<Mutex<Option<PortalLook>>>,
    event_rx: Receiver<PortalEvent>,
    cmd_tx: Sender<PortalCommand>,
    shell_waker: Arc<Waker>,
    portal_waker: Arc<Waker>,
    /// The app states last sent to the portal thread.
    app_states: Mutex<Vec<(String, u32)>>,
    /// Apps that asked not to be logged out (`Inhibit` flag 1), shared
    /// with the portal thread.
    logout_inhibitors: Arc<Mutex<Vec<LogoutInhibitor>>>,
}

/// An app's `Inhibit` of logging out: its request handle, app id, and the
/// reason it gave.
#[derive(Clone, Debug)]
pub struct LogoutInhibitor {
    handle: String,
    pub app_id: String,
    pub reason: String,
}

/// Logout inhibitors kept; more are ignored.
const MAX_LOGOUT_INHIBITORS: usize = 32;
const INHIBIT_LOGOUT: u32 = 1;

impl Portal {
    /// Claims `org.freedesktop.impl.portal.desktop.crystal` on the session bus
    /// and serves all Crystal portal interfaces until the shell exits.
    pub fn start() -> Option<Self> {
        let look = Arc::new(Mutex::new(None::<PortalLook>));
        let logout_inhibitors = Arc::new(Mutex::new(Vec::new()));
        let shared_logout = Arc::clone(&logout_inhibitors);
        let shell_waker = Arc::new(Waker::new().ok()?);
        let portal_waker = Arc::new(Waker::new().ok()?);
        let (event_tx, event_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();

        let shared_look = Arc::clone(&look);
        let sw = Arc::clone(&shell_waker);
        let pw = Arc::clone(&portal_waker);
        let loop_tx = cmd_tx.clone();
        std::thread::Builder::new()
            .name("shell-xdg-portal".into())
            .spawn(move || {
                run_portal_loop(
                    shared_look,
                    event_tx,
                    (loop_tx, cmd_rx),
                    sw,
                    pw,
                    shared_logout,
                );
            })
            .ok()?;

        Some(Self {
            look,
            event_rx,
            cmd_tx,
            shell_waker,
            portal_waker,
            app_states: Mutex::new(Vec::new()),
            logout_inhibitors,
        })
    }

    /// Apps that asked the portal not to be logged out, with their reasons.
    pub fn logout_inhibitors(&self) -> Vec<LogoutInhibitor> {
        self.logout_inhibitors
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default()
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.shell_waker.as_fd()
    }

    pub fn drain(&self) -> Vec<PortalEvent> {
        let _ = self.shell_waker.drain();
        let mut events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            events.push(ev);
        }
        events
    }

    pub fn update_look(&self, look: &PortalLook) {
        if let Ok(mut slot) = self.look.lock()
            && slot.as_ref() != Some(look)
        {
            *slot = Some(look.clone());
            self.portal_waker.wake();
        }
    }

    pub fn finish_file_chooser(&self, handle: String, paths: Option<Vec<PathBuf>>) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::FileChooserDone { handle, paths });
        self.portal_waker.wake();
    }

    pub fn finish_app_chooser(&self, handle: String, choice: Option<String>) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::AppChooserDone { handle, choice });
        self.portal_waker.wake();
    }

    /// Reports each app's state for `Background.GetAppState` (0 background,
    /// 1 running, 2 active); apps without windows are left out. Called when
    /// the window list or focus changes; the portal hears only real changes.
    pub fn update_app_states(&self, mut states: Vec<(String, u32)>) {
        states.sort_unstable();
        states.dedup_by(|b, a| {
            if a.0 == b.0 {
                a.1 = a.1.max(b.1);
                true
            } else {
                false
            }
        });
        let Ok(mut sent) = self.app_states.lock() else {
            return;
        };
        if *sent == states {
            return;
        }
        sent.clone_from(&states);
        let _ = self.cmd_tx.send(PortalCommand::AppStates(states));
        self.portal_waker.wake();
    }

    pub fn finish_print(&self, handle: String, settings: Option<PrintSettings>) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::PrintDecision { handle, settings });
        self.portal_waker.wake();
    }

    pub fn finish_access(&self, handle: String, approved: bool) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::AccessDecision { handle, approved });
        self.portal_waker.wake();
    }

    /// The user chose `action` on a portal notification (a button, or the
    /// card for its default action).
    pub fn notification_action(&self, app_id: String, id: String, action: String) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::NotificationAction { app_id, id, action });
        self.portal_waker.wake();
    }

    pub fn shortcut_triggered(&self, id: u32, pressed: bool) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::ShortcutTriggered { id, pressed });
        self.portal_waker.wake();
    }
}

struct ShortcutSession {
    /// The app id the frontend passed to `CreateSession`, for the prompt.
    app_id: String,
    shortcuts: Vec<(String, String, u32)>, // (shortcut_id, description, comp_id)
}

/// A shortcut `BindShortcuts` asked for, bound once the user allows it.
struct RequestedShortcut {
    id: String,
    description: String,
    trigger: String,
    mods: u32,
    key: u32,
}

/// An inhibitor, ended by the frontend's `Request.Close` (for every impl
/// call the sender is the frontend, never the app, so watching senders
/// would only notice the frontend itself exiting).
struct InhibitorEntry {
    flags: u32,
}

struct PendingAccess {
    call: Message,
    on_grant: AccessAction,
}

struct PendingAppChooser {
    call: Message,
    activation_token: Option<String>,
}

enum AccessAction {
    Empty,
    DynamicLauncher {
        name: String,
        token: String,
    },
    /// `SetWallpaperURI` with `show-preview`: set only if allowed.
    Wallpaper(PathBuf),
    /// `BindShortcuts`: the session's bindings are replaced only if allowed.
    BindShortcuts {
        session: String,
        shortcuts: Vec<RequestedShortcut>,
    },
}

/// A Print portal request between its call and its reply.
struct PendingPrint {
    call: Message,
    title: String,
    app_id: String,
    /// The document of a `Print` call; `None` for `PreparePrint`.
    document: Option<OwnedFd>,
    settings: PrintSettings,
    /// Stops the job's worker while it still reads the document.
    cancel: Option<Arc<Waker>>,
}

/// A `RetrieveSecret` call and the waker that ends its worker.
struct PendingSecret {
    call: Message,
    cancel: Arc<Waker>,
}

/// Counts running workers of one kind, so cancelled requests whose
/// workers are still finishing count against the cap too.
#[derive(Default)]
struct WorkerCount(Arc<std::sync::atomic::AtomicUsize>);

/// One running worker; dropping it (when the thread ends) frees its slot.
struct WorkerSlot(Arc<std::sync::atomic::AtomicUsize>);

impl WorkerCount {
    /// A slot, unless `max` workers already run.
    fn start(&self, max: usize) -> Option<WorkerSlot> {
        use std::sync::atomic::Ordering;
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                (live < max).then_some(live + 1)
            })
            .ok()?;
        Some(WorkerSlot(Arc::clone(&self.0)))
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

struct PortalState {
    pending_file_choosers: HashMap<String, Message>,
    pending_app_choosers: HashMap<String, PendingAppChooser>,
    pending_access: HashMap<String, PendingAccess>,
    inhibitors: HashMap<String, InhibitorEntry>, // handle -> flags
    inhibit_active: bool,
    shortcut_sessions: HashMap<String, ShortcutSession>, // session_handle -> session
    shortcut_lookup: HashMap<u32, (String, String)>,     // comp_id -> (session_handle, shortcut_id)
    next_shortcut_id: u32,
    next_launcher_token: u32,
    pending_secrets: HashMap<String, PendingSecret>,
    /// Secret workers still running, closed requests' included.
    secret_workers: WorkerCount,
    /// Print jobs still sending, closed requests' included.
    print_workers: WorkerCount,
    pending_prints: HashMap<String, PendingPrint>,
    /// Prepared print settings by random token, each usable only by the
    /// app that prepared it.
    print_tokens: std::collections::VecDeque<(u32, String, PrintSettings)>,
    /// Apps with windows and their `Background` state, sorted by app id.
    app_states: Vec<(String, u32)>,
    logout_inhibitors: Arc<Mutex<Vec<LogoutInhibitor>>>,
    /// Lets keyring workers hand their result back to this thread.
    worker_tx: Sender<PortalCommand>,
    portal_waker: Arc<Waker>,
}

impl PortalState {
    fn new(worker_tx: Sender<PortalCommand>, portal_waker: Arc<Waker>) -> Self {
        Self {
            pending_file_choosers: HashMap::new(),
            pending_app_choosers: HashMap::new(),
            pending_access: HashMap::new(),
            inhibitors: HashMap::new(),
            inhibit_active: false,
            shortcut_sessions: HashMap::new(),
            shortcut_lookup: HashMap::new(),
            next_shortcut_id: 1,
            next_launcher_token: 1,
            pending_secrets: HashMap::new(),
            secret_workers: WorkerCount::default(),
            print_workers: WorkerCount::default(),
            pending_prints: HashMap::new(),
            print_tokens: std::collections::VecDeque::new(),
            app_states: Vec::new(),
            logout_inhibitors: Arc::new(Mutex::new(Vec::new())),
            worker_tx,
            portal_waker,
        }
    }

    fn sync_inhibit(&mut self, event_tx: &Sender<PortalEvent>, shell_waker: &Waker) {
        let active = self
            .inhibitors
            .values()
            .any(|entry| (entry.flags & (INHIBIT_IDLE | INHIBIT_SUSPEND)) != 0);
        if active != self.inhibit_active {
            self.inhibit_active = active;
            let _ = event_tx.send(PortalEvent::InhibitChanged(active));
            shell_waker.wake();
        }
    }
}

fn run_portal_loop(
    shared_look: Arc<Mutex<Option<PortalLook>>>,
    event_tx: Sender<PortalEvent>,
    (cmd_tx, cmd_rx): (Sender<PortalCommand>, Receiver<PortalCommand>),
    shell_waker: Arc<Waker>,
    portal_waker: Arc<Waker>,
    logout_inhibitors: Arc<Mutex<Vec<LogoutInhibitor>>>,
) {
    let Ok(mut bus) = Bus::open_with_fds(BusKind::Session).or_else(|_| Bus::open(BusKind::Session))
    else {
        return;
    };
    // Replace a stale owner (a crashed shell's), never queue.
    if bus.request_name(PORTAL_NAME, 0x2 | 0x4).is_err() {
        return;
    }
    // Best-effort: serve org.freedesktop.FileManager1 so xdg-desktop-portal's
    // OpenDirectory (e.g. Flatpak apps like Minecraft/PrismLauncher) opens
    // folders directly in Lattice.
    let _ = bus.request_name(FILE_MANAGER_NAME, 0x2 | 0x4);

    let mut sent_look: Option<PortalLook> = None;
    let mut state = PortalState::new(cmd_tx, Arc::clone(&portal_waker));
    state.logout_inhibitors = logout_inhibitors;

    loop {
        let (bus_ready, woken) = {
            let mut fds = [
                PollFd::readable(bus.as_fd()),
                PollFd::readable(portal_waker.as_fd()),
            ];
            if crystal_sys::poll::wait(&mut fds, None).is_err() {
                return;
            }
            (fds[0].is_ready(), fds[1].is_ready())
        };

        let current_look = shared_look.lock().ok().and_then(|l| l.clone());

        if woken {
            let _ = portal_waker.drain();
            if let Some(look) = &current_look
                && sent_look.as_ref() != Some(look)
            {
                let old = sent_look
                    .as_ref()
                    .map(PortalLook::settings)
                    .unwrap_or_default();
                for setting in look.settings() {
                    if old.contains(&setting) {
                        continue;
                    }
                    let (namespace, key, value) = setting;
                    let _ = bus.signal(
                        PORTAL_PATH,
                        IFACE_SETTINGS,
                        "SettingChanged",
                        &[
                            Value::str(namespace),
                            Value::str(key),
                            Value::variant(value),
                        ],
                    );
                }
                sent_look = Some(look.clone());
            }

            while let Ok(cmd) = cmd_rx.try_recv() {
                handle_command(&mut bus, &mut state, cmd, &event_tx, &shell_waker);
            }
        }

        if bus_ready {
            let Ok(messages) = bus.receive_with_fds() else {
                return;
            };
            let look = current_look.unwrap_or(PortalLook {
                dark: false,
                accent: 0x2f7cf0,
                contrast: false,
                cursor_theme: "Adwaita".into(),
                cursor_size: 24,
                text_scale: 1.0,
            });
            for (message, fds) in messages {
                if message.kind == Some(Kind::Call) {
                    let _ = handle_call(
                        &mut bus,
                        &mut state,
                        &message,
                        fds,
                        &look,
                        &event_tx,
                        &shell_waker,
                    );
                }
            }
        }
    }
}

fn handle_command(
    bus: &mut Bus,
    state: &mut PortalState,
    cmd: PortalCommand,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) {
    match cmd {
        PortalCommand::AppStates(states) => {
            if state.app_states != states {
                state.app_states = states;
                let _ = bus.signal(
                    PORTAL_PATH,
                    IFACE_BACKGROUND,
                    "RunningApplicationsChanged",
                    &[],
                );
            }
        }
        PortalCommand::PrintersLoaded { handle, printers } => {
            // Gone if the request was closed meanwhile.
            if let Some(pending) = state.pending_prints.get(&handle) {
                let _ = event_tx.send(PortalEvent::OpenPrintDialog(PrintRequest {
                    handle,
                    title: pending.title.clone(),
                    app_id: pending.app_id.clone(),
                    printers,
                    settings: pending.settings.clone(),
                }));
                shell_waker.wake();
            }
        }
        PortalCommand::PrintDecision { handle, settings } => {
            let Some(mut pending) = state.pending_prints.remove(&handle) else {
                return;
            };
            let Some(settings) = settings else {
                let _ = bus.reply(
                    &pending.call,
                    &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
                );
                return;
            };
            if pending.document.is_some() {
                pending.settings = settings;
                send_print_job(state, bus, handle, pending);
                return;
            }
            let token = print_token(&state.print_tokens);
            let results = Value::properties([
                ("settings", settings.settings_value()),
                ("page-setup", settings.page_setup_value()),
                ("token", Value::U32(token)),
            ]);
            if state.print_tokens.len() >= MAX_PRINT_TOKENS {
                state.print_tokens.pop_front();
            }
            state
                .print_tokens
                .push_back((token, pending.app_id.clone(), settings));
            let _ = bus.reply(&pending.call, &[Value::U32(RESPONSE_OK), results]);
        }
        PortalCommand::PrintDone {
            handle,
            title,
            result,
        } => {
            let code = match &result {
                Ok(_) => RESPONSE_OK,
                Err(message) => {
                    eprintln!("xdg-desktop-portal-crystal: Print portal: {message}");
                    let _ = event_tx.send(PortalEvent::AddNotification {
                        app_id: "crystal-print".into(),
                        id: format!("print-{handle}"),
                        title: if title.trim().is_empty() {
                            "Could not print the document".into()
                        } else {
                            format!("Could not print “{}”", title.trim())
                        },
                        body: message.chars().take(200).collect(),
                        buttons: Vec::new(),
                        default_action: None,
                        critical: false,
                    });
                    shell_waker.wake();
                    RESPONSE_OTHER
                }
            };
            if let Some(pending) = state.pending_prints.remove(&handle) {
                let _ = bus.reply(&pending.call, &[Value::U32(code), Value::properties([])]);
            }
        }
        PortalCommand::FileChooserDone { handle, paths } => {
            if let Some(call) = state.pending_file_choosers.remove(&handle) {
                match paths {
                    Some(paths) => {
                        let uris: Vec<Value> = paths
                            .iter()
                            .map(|p| Value::str(path_to_file_uri(p)))
                            .collect();
                        let results = Value::properties([(
                            "uris",
                            Value::Array {
                                item: "s".into(),
                                items: uris,
                            },
                        )]);
                        let _ = bus.reply(&call, &[Value::U32(RESPONSE_OK), results]);
                    }
                    None => {
                        let _ = bus.reply(
                            &call,
                            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
                        );
                    }
                }
            }
        }
        PortalCommand::AppChooserDone { handle, choice } => {
            if let Some(pending) = state.pending_app_choosers.remove(&handle) {
                match choice {
                    Some(choice) => {
                        let mut props = vec![("choice", Value::str(choice))];
                        if let Some(token) = pending.activation_token
                            && !token.is_empty()
                        {
                            props.push(("activation_token", Value::str(token)));
                        }
                        let _ = bus.reply(
                            &pending.call,
                            &[Value::U32(RESPONSE_OK), Value::properties(props)],
                        );
                    }
                    None => {
                        let _ = bus.reply(
                            &pending.call,
                            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
                        );
                    }
                }
            }
        }
        PortalCommand::AccessDecision { handle, approved } => {
            if let Some(pending) = state.pending_access.remove(&handle) {
                if !approved {
                    let _ = bus.reply(
                        &pending.call,
                        &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
                    );
                    return;
                }
                let results = match pending.on_grant {
                    AccessAction::Empty => Value::properties([]),
                    AccessAction::Wallpaper(path) => {
                        let _ = event_tx.send(PortalEvent::SetWallpaper(path));
                        shell_waker.wake();
                        Value::properties([])
                    }
                    AccessAction::BindShortcuts { session, shortcuts } => {
                        let Some(results) =
                            bind_shortcuts(state, &session, shortcuts, event_tx, shell_waker)
                        else {
                            // The session closed while the prompt was open.
                            let _ = bus.reply(
                                &pending.call,
                                &[Value::U32(RESPONSE_OTHER), Value::properties([])],
                            );
                            return;
                        };
                        results
                    }
                    AccessAction::DynamicLauncher { name, token } => Value::properties([
                        ("name", Value::str(name)),
                        ("token", Value::str(token)),
                    ]),
                };
                let _ = bus.reply(&pending.call, &[Value::U32(RESPONSE_OK), results]);
            }
        }
        PortalCommand::SecretDone { handle, outcome } => {
            if let Some(pending) = state.pending_secrets.remove(&handle) {
                let _ = bus.reply(
                    &pending.call,
                    &[Value::U32(outcome.response()), Value::properties([])],
                );
            }
        }
        PortalCommand::NotificationAction { app_id, id, action } => {
            let _ = bus.signal(
                PORTAL_PATH,
                IFACE_NOTIFICATION,
                "ActionInvoked",
                &[
                    Value::str(app_id),
                    Value::str(id),
                    Value::str(action),
                    Value::Array {
                        item: "v".into(),
                        items: Vec::new(),
                    },
                ],
            );
        }
        PortalCommand::ShortcutTriggered { id, pressed } => {
            if let Some((session_handle, shortcut_id)) = state.shortcut_lookup.get(&id) {
                // Milliseconds, as the other backends send.
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
                    .unwrap_or(0);
                let member = if pressed { "Activated" } else { "Deactivated" };
                let _ = bus.signal(
                    PORTAL_PATH,
                    IFACE_GLOBAL_SHORTCUTS,
                    member,
                    &[
                        Value::path(session_handle.clone()),
                        Value::str(shortcut_id.clone()),
                        Value::U64(ts),
                        Value::properties([]),
                    ],
                );
            }
        }
    }
}

fn handle_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    fds: Vec<OwnedFd>,
    look: &PortalLook,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    // Handle Request.Close and Session.Close on dynamic object paths.
    if call.interface == IFACE_REQUEST && call.member == "Close" {
        let handle = call.path.clone();
        if let Some(pending) = state.pending_file_choosers.remove(&handle) {
            let _ = bus.reply(
                &pending,
                &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
            );
            let _ = event_tx.send(PortalEvent::CloseDialog {
                handle: handle.clone(),
            });
            shell_waker.wake();
        }
        if let Some(pending) = state.pending_app_choosers.remove(&handle) {
            let _ = bus.reply(
                &pending.call,
                &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
            );
            let _ = event_tx.send(PortalEvent::CloseDialog {
                handle: handle.clone(),
            });
            shell_waker.wake();
        }
        if let Some(pending) = state.pending_access.remove(&handle) {
            let _ = bus.reply(
                &pending.call,
                &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
            );
            let _ = event_tx.send(PortalEvent::CloseDialog {
                handle: handle.clone(),
            });
            shell_waker.wake();
        }
        if state.inhibitors.remove(&handle).is_some() {
            if let Ok(mut list) = state.logout_inhibitors.lock() {
                list.retain(|inhibitor| inhibitor.handle != handle);
            }
            state.sync_inhibit(event_tx, shell_waker);
        }
        // A job still reading the document stops; one already queued in
        // CUPS stays there.
        if let Some(pending) = state.pending_prints.remove(&handle) {
            if let Some(cancel) = &pending.cancel {
                cancel.wake();
            }
            let _ = bus.reply(
                &pending.call,
                &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
            );
            let _ = event_tx.send(PortalEvent::CloseDialog {
                handle: handle.clone(),
            });
            shell_waker.wake();
        }
        // The keyring worker dismisses its prompt and ends.
        if let Some(pending) = state.pending_secrets.remove(&handle) {
            pending.cancel.wake();
            let _ = bus.reply(
                &pending.call,
                &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
            );
        }
        return bus.reply(call, &[]);
    }

    if call.interface == IFACE_SESSION && call.member == "Close" {
        let session_handle = call.path.clone();
        if let Some(session) = state.shortcut_sessions.remove(&session_handle) {
            for (_, _, comp_id) in session.shortcuts {
                state.shortcut_lookup.remove(&comp_id);
                let _ = event_tx.send(PortalEvent::UnregisterShortcut { id: comp_id });
            }
            shell_waker.wake();
        }
        let _ = bus.signal(&session_handle, IFACE_SESSION, "Closed", &[]);
        return bus.reply(call, &[]);
    }

    if call.interface == "org.freedesktop.DBus.Peer" && call.member == "Ping" {
        return bus.reply(call, &[]);
    }

    if call.path != PORTAL_PATH {
        return bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "No such object",
        );
    }

    match (call.interface.as_str(), call.member.as_str()) {
        // ---- Properties ----
        ("org.freedesktop.DBus.Properties", "Get") => {
            let iface = call.args.first().and_then(Value::as_str).unwrap_or("");
            let prop = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            match portal_property(iface, prop) {
                Some(val) => bus.reply(call, &[Value::variant(val)]),
                None => bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.UnknownProperty",
                    "Unknown property",
                ),
            }
        }
        ("org.freedesktop.DBus.Properties", "GetAll") => {
            let iface = call.args.first().and_then(Value::as_str).unwrap_or("");
            let props = portal_all_properties(iface);
            bus.reply(call, &[Value::properties(props)])
        }

        // ---- Settings ----
        (IFACE_SETTINGS, "ReadAll") => {
            let namespaces: Vec<String> = call
                .args
                .first()
                .map(|list| {
                    list.items()
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let mut entries = Vec::new();
            for namespace in [APPEARANCE, INTERFACE] {
                if wants(&namespaces, namespace) {
                    let values: Vec<_> = look
                        .settings()
                        .into_iter()
                        .filter(|(group, ..)| *group == namespace)
                        .map(|(_, key, value)| (key, value))
                        .collect();
                    entries.push((Value::str(namespace), Value::properties(values)));
                }
            }
            bus.reply(
                call,
                &[Value::Dict {
                    key: "s".into(),
                    value: "a{sv}".into(),
                    entries,
                }],
            )
        }
        (IFACE_SETTINGS, "Read" | "ReadOne") => {
            let namespace = call.args.first().and_then(Value::as_str).unwrap_or("");
            let key = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            match look
                .settings()
                .into_iter()
                .find(|(group, name, _)| namespace == *group && *name == key)
            {
                Some((.., value)) => {
                    let wrapped = if call.member == "ReadOne" {
                        Value::variant(value)
                    } else {
                        // Read returns a variant wrapping the value (spec: v).
                        Value::variant(value)
                    };
                    bus.reply(call, &[wrapped])
                }
                None => bus.reply_error(
                    call,
                    "org.freedesktop.portal.Error.NotFound",
                    "Requested setting not found",
                ),
            }
        }

        // ---- FileChooser ----
        (IFACE_FILE_CHOOSER, "OpenFile" | "SaveFile" | "SaveFiles") => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = call
                .args
                .get(3)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(match call.member.as_str() {
                    "SaveFile" | "SaveFiles" => "Save File",
                    _ => "Open File",
                })
                .to_owned();
            let options = call.args.get(4);
            if state.pending_file_choosers.len() >= MAX_PENDING_FILE_CHOOSERS
                || state.pending_file_choosers.contains_key(&handle)
            {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let req = build_file_chooser_request(&call.member, handle.clone(), title, options);
            state.pending_file_choosers.insert(handle, call.clone());
            let _ = event_tx.send(PortalEvent::OpenFileChooser(req));
            shell_waker.wake();
            Ok(())
        }

        // ---- AppChooser ----
        (IFACE_APP_CHOOSER, "ChooseApplication") => {
            let handle = arg_str(call, 0);
            let app_id = arg_str(call, 1);
            let choices = call
                .args
                .get(3)
                .map(extract_string_list)
                .unwrap_or_default();
            let options = call.args.get(4);
            if handle.is_empty()
                || state.pending_app_choosers.len() >= MAX_PENDING_APP_CHOOSERS
                || state.pending_app_choosers.contains_key(&handle)
            {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let activation_token = options
                .and_then(|o| o.get("activation_token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let req = build_app_chooser_request(handle.clone(), app_id, choices, options);
            state.pending_app_choosers.insert(
                handle,
                PendingAppChooser {
                    call: call.clone(),
                    activation_token,
                },
            );
            let _ = event_tx.send(PortalEvent::OpenAppChooser(req));
            shell_waker.wake();
            Ok(())
        }
        (IFACE_APP_CHOOSER, "UpdateChoices") => {
            let handle = arg_str(call, 0);
            let choices = call
                .args
                .get(1)
                .map(extract_string_list)
                .unwrap_or_default();
            if state.pending_app_choosers.contains_key(&handle) {
                let _ = event_tx.send(PortalEvent::UpdateAppChooser { handle, choices });
                shell_waker.wake();
            }
            bus.reply(call, &[])
        }

        // ---- OpenURI ----
        (IFACE_OPEN_URI, "OpenURI") => {
            let uri = call.args.get(3).and_then(Value::as_str).unwrap_or("");
            let code = if open_uri_target(uri, false, event_tx, shell_waker) {
                RESPONSE_OK
            } else {
                RESPONSE_OTHER
            };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
        }
        (IFACE_OPEN_URI, "OpenFile" | "OpenDirectory") => {
            let open_dir = call.member == "OpenDirectory";
            let fd_idx = call
                .args
                .get(3)
                .and_then(|v| match v {
                    Value::Fd(i) => Some(*i as usize),
                    _ => None,
                })
                .unwrap_or(0);
            let ok = fds
                .get(fd_idx)
                .and_then(|fd| crystal_sys::fs::fd_path(fd.as_fd()).ok())
                .is_some_and(|path| open_path_target(&path, open_dir, event_tx, shell_waker));
            let code = if ok { RESPONSE_OK } else { RESPONSE_OTHER };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
        }

        // ---- org.freedesktop.FileManager1 ----
        (IFACE_FILE_MANAGER, "ShowFolders" | "ShowItems" | "ShowItemProperties") => {
            const MAX_URIS: usize = 4;
            let uris = call.args.first().map(Value::items).unwrap_or(&[]);
            let mut opened = false;
            for uri in uris.iter().filter_map(Value::as_str).take(MAX_URIS) {
                opened |= show_in_lattice(uri, event_tx, shell_waker);
            }
            if opened || uris.is_empty() {
                bus.reply(call, &[])
            } else {
                bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.Failed",
                    "Could not open folder in Lattice",
                )
            }
        }

        // ---- Notification ----
        (IFACE_NOTIFICATION, "AddNotification") => {
            let app_id = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let dict = call.args.get(2);
            let title = dict
                .and_then(|d| d.get("title"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let body = dict
                .and_then(|d| d.get("body"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let buttons = dict
                .and_then(|d| d.get("buttons"))
                .map(|list| {
                    list.items()
                        .iter()
                        .filter_map(|button| {
                            let label = button.get("label")?.as_str()?;
                            let action = button.get("action")?.as_str()?;
                            Some((action.to_owned(), label.to_owned()))
                        })
                        .take(MAX_NOTIFICATION_BUTTONS)
                        .collect()
                })
                .unwrap_or_default();
            let default_action = dict
                .and_then(|d| d.get("default-action"))
                .and_then(Value::as_str)
                .filter(|action| !action.is_empty())
                .map(str::to_owned);
            let critical =
                dict.and_then(|d| d.get("priority")).and_then(Value::as_str) == Some("urgent");
            let _ = event_tx.send(PortalEvent::AddNotification {
                app_id,
                id,
                title,
                body,
                buttons,
                default_action,
                critical,
            });
            shell_waker.wake();
            bus.reply(call, &[])
        }
        (IFACE_NOTIFICATION, "RemoveNotification") => {
            let app_id = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let _ = event_tx.send(PortalEvent::RemoveNotification { app_id, id });
            shell_waker.wake();
            bus.reply(call, &[])
        }

        // ---- Inhibit ----
        (IFACE_INHIBIT, "Inhibit") => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let flags = call.args.get(3).and_then(Value::as_u32).unwrap_or(0);
            if !handle.is_empty() {
                if state.inhibitors.len() >= MAX_INHIBITORS
                    && !state.inhibitors.contains_key(&handle)
                {
                    return bus.reply_error(
                        call,
                        "org.freedesktop.portal.Error.Failed",
                        "Too many active inhibitors",
                    );
                }
                if state.inhibitors.remove(&handle).is_some()
                    && let Ok(mut list) = state.logout_inhibitors.lock()
                {
                    list.retain(|inhibitor| inhibitor.handle != handle);
                }
                if flags & INHIBIT_LOGOUT != 0
                    && let Ok(mut list) = state.logout_inhibitors.lock()
                    && list.len() < MAX_LOGOUT_INHIBITORS
                {
                    list.push(LogoutInhibitor {
                        handle: handle.clone(),
                        app_id: arg_str(call, 1).chars().take(64).collect(),
                        reason: call
                            .args
                            .get(4)
                            .and_then(|o| o.get("reason"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .chars()
                            .take(120)
                            .collect(),
                    });
                }
                state.inhibitors.insert(handle, InhibitorEntry { flags });
                state.sync_inhibit(event_tx, shell_waker);
            }
            bus.reply(call, &[])
        }
        (IFACE_INHIBIT, "CreateMonitor") => {
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        (IFACE_INHIBIT, "QueryEndResponse") => bus.reply(call, &[]),

        // ---- GlobalShortcuts ----
        (IFACE_GLOBAL_SHORTCUTS, "CreateSession") => {
            let session_handle = arg_str(call, 1);
            if !state.shortcut_sessions.contains_key(&session_handle) {
                if state.shortcut_sessions.len() >= MAX_SHORTCUT_SESSIONS {
                    return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
                }
                state.shortcut_sessions.insert(
                    session_handle,
                    ShortcutSession {
                        app_id: arg_str(call, 2),
                        shortcuts: Vec::new(),
                    },
                );
            }
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        (IFACE_GLOBAL_SHORTCUTS, "BindShortcuts") => {
            // Nothing is bound until the user allows it: a global shortcut
            // takes its key from every window. Triggers without Ctrl, Alt,
            // or Super are refused (`parse_shortcut_trigger`), so no app can
            // take plain typing.
            let handle = arg_str(call, 0);
            let session_handle = arg_str(call, 1);
            if !state.shortcut_sessions.contains_key(&session_handle) {
                if state.shortcut_sessions.len() >= MAX_SHORTCUT_SESSIONS {
                    return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
                }
                state.shortcut_sessions.insert(
                    session_handle.clone(),
                    ShortcutSession {
                        app_id: String::new(),
                        shortcuts: Vec::new(),
                    },
                );
            }
            let requested = requested_shortcuts(call.args.get(2));
            if requested.is_empty() {
                let results =
                    bind_shortcuts(state, &session_handle, requested, event_tx, shell_waker)
                        .unwrap_or_else(|| Value::properties([]));
                return bus.reply(call, &[Value::U32(RESPONSE_OK), results]);
            }
            let app = state
                .shortcut_sessions
                .get(&session_handle)
                .map(|session| session.app_id.as_str())
                .filter(|app| !app.is_empty())
                .unwrap_or("An app")
                .to_owned();
            let body = requested
                .iter()
                .map(|shortcut| {
                    let description = if shortcut.description.is_empty() {
                        shortcut.id.as_str()
                    } else {
                        shortcut.description.as_str()
                    };
                    format!("{}: {description}", shortcut.trigger)
                })
                .collect::<Vec<_>>()
                .join("\n");
            queue_access(
                bus,
                state,
                call,
                AccessRequest {
                    handle,
                    title: "Allow keyboard shortcuts?".into(),
                    subtitle: format!(
                        "{app} wants these keys in every window. It is told when you press them."
                    ),
                    body,
                    grant_label: "Allow".into(),
                    deny_label: "Don't allow".into(),
                },
                AccessAction::BindShortcuts {
                    session: session_handle,
                    shortcuts: requested,
                },
                event_tx,
                shell_waker,
            );
            Ok(())
        }
        (IFACE_GLOBAL_SHORTCUTS, "ListShortcuts") => {
            let session_handle = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            let items: Vec<Value> = state
                .shortcut_sessions
                .get(session_handle)
                .map(|session| {
                    session
                        .shortcuts
                        .iter()
                        .map(|(sid, desc, _)| {
                            Value::Struct(vec![
                                Value::str(sid.clone()),
                                Value::properties([("description", Value::str(desc.clone()))]),
                            ])
                        })
                        .collect()
                })
                .unwrap_or_default();
            let results = Value::properties([(
                "shortcuts",
                Value::Array {
                    item: "(sa{sv})".into(),
                    items,
                },
            )]);
            bus.reply(call, &[Value::U32(RESPONSE_OK), results])
        }

        // ---- Screenshot ----
        // ---- Access ----
        (IFACE_ACCESS, "AccessDialog") => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = call
                .args
                .get(3)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Permission Request")
                .to_owned();
            let subtitle = call
                .args
                .get(4)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let body = call
                .args
                .get(5)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let options = call.args.get(6);
            let grant_label = options
                .and_then(|o| o.get("grant_label"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Allow")
                .to_owned();
            let deny_label = options
                .and_then(|o| o.get("deny_label"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Deny")
                .to_owned();
            queue_access(
                bus,
                state,
                call,
                AccessRequest {
                    handle,
                    title,
                    subtitle,
                    body,
                    grant_label,
                    deny_label,
                },
                AccessAction::Empty,
                event_tx,
                shell_waker,
            );
            Ok(())
        }

        // ---- Background / Autostart ----
        (IFACE_BACKGROUND, "GetAppState") => {
            bus.reply(call, &[app_states_value(&state.app_states)])
        }
        (IFACE_BACKGROUND, "NotifyBackground") => {
            let app_id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let name = call
                .args
                .get(2)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&app_id)
                .to_owned();
            let _ = event_tx.send(PortalEvent::AddNotification {
                app_id: app_id.clone(),
                id: format!("bg-{app_id}"),
                title: format!("{name} is running in the background"),
                body: "Manage background permissions in Refract › Privacy & Security.".into(),
                buttons: Vec::new(),
                default_action: None,
                critical: false,
            });
            shell_waker.wake();
            bus.reply(
                call,
                &[
                    Value::U32(RESPONSE_OK),
                    Value::properties([("result", Value::U32(2))]),
                ],
            )
        }
        (IFACE_BACKGROUND, "EnableAutostart") => {
            // `xdg-desktop-portal` writes and removes autostart entries
            // itself (with the `flatpak run` wrapper) and never calls this.
            // Writing an app's command line verbatim would let a sandboxed
            // app run anything at login, so nothing is written: the answer
            // is always "not enabled".
            bus.reply(call, &[Value::Bool(false)])
        }

        // ---- Account ----
        (IFACE_ACCOUNT, "GetUserInformation") => {
            let (id, name, image) = current_user_info();
            let mut props = vec![("id", Value::str(id)), ("name", Value::str(name))];
            if let Some(uri) = image {
                props.push(("image", Value::str(uri)));
            }
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties(props)])
        }

        // ---- Wallpaper ----
        (IFACE_WALLPAPER, "SetWallpaperURI") => {
            let uri = call.args.get(3).and_then(Value::as_str).unwrap_or("");
            let options = call.args.get(4);
            let show_preview = options
                .and_then(|o| o.get("show-preview"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let set_on = options
                .and_then(|o| o.get("set-on"))
                .and_then(Value::as_str)
                .unwrap_or("both");
            let path = file_uri_to_path(uri).filter(|p| p.is_file());
            // The lock screen always shows the desktop's wallpaper, so a
            // lock-screen-only wallpaper cannot be set.
            let Some(path) = path.filter(|_| wallpaper_target_supported(set_on)) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            if show_preview {
                let request = wallpaper_request(arg_str(call, 0), &arg_str(call, 1), &path);
                queue_access(
                    bus,
                    state,
                    call,
                    request,
                    AccessAction::Wallpaper(path),
                    event_tx,
                    shell_waker,
                );
                return Ok(());
            }
            let _ = event_tx.send(PortalEvent::SetWallpaper(path));
            shell_waker.wake();
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }

        // ---- Print ----
        (IFACE_PRINT, "PreparePrint") => {
            let settings = PrintSettings::from_portal(call.args.get(4), call.args.get(5));
            start_print(state, bus, call, None, settings);
            Ok(())
        }
        (IFACE_PRINT, "Print") => {
            let document = match call.args.get(4) {
                Some(Value::Fd(index)) => fds.into_iter().nth(*index as usize),
                _ => None,
            };
            let Some(document) = document else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            let token = call
                .args
                .get(5)
                .and_then(|options| options.get("token"))
                .and_then(Value::as_u32);
            let app_id = arg_str(call, 1);
            let prepared = token.and_then(|token| {
                let index = state
                    .print_tokens
                    .iter()
                    .position(|(t, app, _)| *t == token && *app == app_id)?;
                state
                    .print_tokens
                    .remove(index)
                    .map(|(_, _, settings)| settings)
            });
            match prepared {
                Some(settings) => {
                    let pending = PendingPrint {
                        call: call.clone(),
                        title: arg_str(call, 3),
                        app_id: arg_str(call, 1),
                        document: Some(document),
                        settings,
                        cancel: None,
                    };
                    send_print_job(state, bus, arg_str(call, 0), pending);
                }
                None => {
                    start_print(
                        state,
                        bus,
                        call,
                        Some(document),
                        PrintSettings::from_portal(None, None),
                    );
                }
            }
            Ok(())
        }

        // ---- Secret ----
        (IFACE_SECRET, "RetrieveSecret") => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            // Host apps reach the keyring directly; only sandboxed apps,
            // which the frontend names, get a portal key.
            let app_id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let fd = match call.args.get(2) {
                Some(Value::Fd(index)) => fds.into_iter().nth(*index as usize),
                _ => None,
            };
            let (Some(fd), false) = (fd, app_id.is_empty()) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            if state.pending_secrets.contains_key(&handle) {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let (Some(slot), Ok(cancel)) = (
                state.secret_workers.start(MAX_PENDING_SECRETS),
                Waker::new().map(Arc::new),
            ) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            let tx = state.worker_tx.clone();
            let waker = Arc::clone(&state.portal_waker);
            let worker_handle = handle.clone();
            let worker_cancel = Arc::clone(&cancel);
            let spawned = std::thread::Builder::new()
                .name("portal-secret".into())
                .spawn(move || {
                    let _slot = slot;
                    let outcome = crate::keyring::retrieve(&app_id, fd, &worker_cancel);
                    let _ = tx.send(PortalCommand::SecretDone {
                        handle: worker_handle,
                        outcome,
                    });
                    waker.wake();
                });
            if spawned.is_err() {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            state.pending_secrets.insert(
                handle,
                PendingSecret {
                    call: call.clone(),
                    cancel,
                },
            );
            Ok(())
        }

        // ---- Email ----
        (IFACE_EMAIL, "ComposeEmail") => {
            let options = call.args.get(3);
            let mailto = build_mailto_uri(options);
            let code = if spawn_detached("xdg-open", &[&mailto], event_tx, shell_waker) {
                RESPONSE_OK
            } else {
                RESPONSE_OTHER
            };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
        }

        // ---- DynamicLauncher ----
        (IFACE_DYNAMIC_LAUNCHER, "PrepareInstall") => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let app_id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("An application");
            let name = call
                .args
                .get(3)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(app_id)
                .to_owned();
            let token = format!("crystal-launcher-{}", state.next_launcher_token);
            state.next_launcher_token = state.next_launcher_token.wrapping_add(1).max(1);
            queue_access(
                bus,
                state,
                call,
                AccessRequest {
                    handle,
                    title: "Create App Launcher".into(),
                    subtitle: format!("Add “{name}” to Start?"),
                    body: format!("Requested by {app_id}."),
                    grant_label: "Create".into(),
                    deny_label: "Cancel".into(),
                },
                AccessAction::DynamicLauncher { name, token },
                event_tx,
                shell_waker,
            );
            Ok(())
        }
        (IFACE_DYNAMIC_LAUNCHER, "RequestInstallToken") => {
            let token = format!("crystal-launcher-{}", state.next_launcher_token);
            state.next_launcher_token = state.next_launcher_token.wrapping_add(1).max(1);
            bus.reply(call, &[Value::str(token)])
        }

        _ => bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "Unknown method",
        ),
    }
}

fn portal_property(iface: &str, prop: &str) -> Option<Value> {
    match (iface, prop) {
        (IFACE_SETTINGS, "version") => Some(Value::U32(2)),
        (IFACE_FILE_CHOOSER, "version") => Some(Value::U32(4)),
        (IFACE_APP_CHOOSER, "version") => Some(Value::U32(2)),
        (IFACE_OPEN_URI, "version") => Some(Value::U32(4)),
        (IFACE_NOTIFICATION, "version") => Some(Value::U32(1)),
        (IFACE_INHIBIT, "version") => Some(Value::U32(3)),
        (IFACE_GLOBAL_SHORTCUTS, "version") => Some(Value::U32(1)),
        (IFACE_ACCESS, "version") => Some(Value::U32(1)),
        (IFACE_BACKGROUND, "version") => Some(Value::U32(2)),
        (IFACE_ACCOUNT, "version") => Some(Value::U32(1)),
        (IFACE_WALLPAPER, "version") => Some(Value::U32(1)),
        (IFACE_PRINT, "version") => Some(Value::U32(2)),
        (IFACE_EMAIL, "version") => Some(Value::U32(3)),
        (IFACE_SECRET, "version") => Some(Value::U32(1)),
        (IFACE_DYNAMIC_LAUNCHER, "version") => Some(Value::U32(1)),
        (IFACE_DYNAMIC_LAUNCHER, "SupportedLauncherTypes") => Some(Value::U32(3)),
        (
            IFACE_LOCKDOWN,
            "disable-printing"
            | "disable-save-to-disk"
            | "disable-application-handlers"
            | "disable-location"
            | "disable-camera"
            | "disable-microphone"
            | "disable-sound-output",
        ) => Some(Value::Bool(false)),
        _ => None,
    }
}

fn portal_all_properties(iface: &str) -> Vec<(&'static str, Value)> {
    match iface {
        IFACE_SETTINGS => vec![("version", Value::U32(2))],
        IFACE_FILE_CHOOSER => vec![("version", Value::U32(4))],
        IFACE_APP_CHOOSER => vec![("version", Value::U32(2))],
        IFACE_OPEN_URI => vec![("version", Value::U32(4))],
        IFACE_NOTIFICATION => vec![("version", Value::U32(1))],
        IFACE_INHIBIT => vec![("version", Value::U32(3))],
        IFACE_GLOBAL_SHORTCUTS => vec![("version", Value::U32(1))],
        IFACE_ACCESS => vec![("version", Value::U32(1))],
        IFACE_BACKGROUND => vec![("version", Value::U32(2))],
        IFACE_ACCOUNT => vec![("version", Value::U32(1))],
        IFACE_WALLPAPER => vec![("version", Value::U32(1))],
        IFACE_PRINT => vec![("version", Value::U32(2))],
        IFACE_EMAIL => vec![("version", Value::U32(3))],
        IFACE_DYNAMIC_LAUNCHER => vec![
            ("version", Value::U32(1)),
            ("SupportedLauncherTypes", Value::U32(3)),
        ],
        IFACE_LOCKDOWN => vec![
            ("disable-printing", Value::Bool(false)),
            ("disable-save-to-disk", Value::Bool(false)),
            ("disable-application-handlers", Value::Bool(false)),
            ("disable-location", Value::Bool(false)),
            ("disable-camera", Value::Bool(false)),
            ("disable-microphone", Value::Bool(false)),
            ("disable-sound-output", Value::Bool(false)),
        ],
        IFACE_SECRET => vec![("version", Value::U32(1))],
        _ => Vec::new(),
    }
}

/// The shortcuts of a `BindShortcuts` `a(sa{sv})` whose preferred trigger
/// Crystal accepts, at most [`MAX_SHORTCUTS_PER_SESSION`].
fn requested_shortcuts(list: Option<&Value>) -> Vec<RequestedShortcut> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.items()
        .iter()
        .take(MAX_SHORTCUTS_PER_SESSION)
        .filter_map(|item| {
            let Value::Struct(fields) = item else {
                return None;
            };
            let props = fields.get(1);
            let text = |name: &str| {
                props
                    .and_then(|p| p.get(name))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            };
            let trigger = text("preferred_trigger");
            let (mods, key) = parse_shortcut_trigger(&trigger)?;
            Some(RequestedShortcut {
                id: fields
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                description: text("description"),
                trigger,
                mods,
                key,
            })
        })
        .collect()
}

/// Replaces the bindings of `session_handle` with `shortcuts` and returns
/// `BindShortcuts`' results; `None` when the session is gone.
fn bind_shortcuts(
    state: &mut PortalState,
    session_handle: &str,
    shortcuts: Vec<RequestedShortcut>,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> Option<Value> {
    let session = state.shortcut_sessions.get_mut(session_handle)?;
    for (_, _, old_id) in session.shortcuts.drain(..) {
        state.shortcut_lookup.remove(&old_id);
        let _ = event_tx.send(PortalEvent::UnregisterShortcut { id: old_id });
    }
    let mut bound_entries = Vec::new();
    for shortcut in shortcuts {
        let comp_id = state.next_shortcut_id;
        state.next_shortcut_id = state.next_shortcut_id.wrapping_add(1).max(1);
        session
            .shortcuts
            .push((shortcut.id.clone(), shortcut.description.clone(), comp_id));
        state
            .shortcut_lookup
            .insert(comp_id, (session_handle.to_owned(), shortcut.id.clone()));
        let _ = event_tx.send(PortalEvent::RegisterShortcut {
            id: comp_id,
            mods: shortcut.mods,
            key: shortcut.key,
        });
        bound_entries.push(Value::Struct(vec![
            Value::str(shortcut.id),
            Value::properties([
                ("description", Value::str(shortcut.description)),
                ("trigger_description", Value::str(shortcut.trigger)),
            ]),
        ]));
    }
    shell_waker.wake();
    Some(Value::properties([(
        "shortcuts",
        Value::Array {
            item: "(sa{sv})".into(),
            items: bound_entries,
        },
    )]))
}

/// Whether a `SetWallpaperURI` `set-on` value can be honoured: the lock
/// screen shows the desktop wallpaper, so `lockscreen` alone cannot.
fn wallpaper_target_supported(set_on: &str) -> bool {
    matches!(set_on, "background" | "both" | "")
}

/// The confirmation `SetWallpaperURI` shows when the app asks for a
/// preview.
fn wallpaper_request(handle: String, app_id: &str, path: &Path) -> AccessRequest {
    let file: String = path
        .file_name()
        .map(|name| name.to_string_lossy().chars().take(80).collect())
        .unwrap_or_default();
    let app: String = app_id.chars().take(64).collect();
    AccessRequest {
        handle,
        title: "Change the wallpaper?".into(),
        subtitle: if app.is_empty() {
            format!("An app wants to set “{file}” as your wallpaper.")
        } else {
            format!("{app} wants to set “{file}” as your wallpaper.")
        },
        body: "The lock screen shows the same picture.".into(),
        grant_label: "Set Wallpaper".into(),
        deny_label: "Cancel".into(),
    }
}

fn queue_access(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    req: AccessRequest,
    on_grant: AccessAction,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) {
    if state.pending_access.len() >= MAX_PENDING_ACCESS
        || state.pending_access.contains_key(&req.handle)
    {
        let _ = bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
        return;
    }
    state.pending_access.insert(
        req.handle.clone(),
        PendingAccess {
            call: call.clone(),
            on_grant,
        },
    );
    let _ = event_tx.send(PortalEvent::ConfirmAccess(req));
    shell_waker.wake();
}

/// String argument `index` of a call, or empty.
/// A fresh print token: random, so one app cannot guess another's, never
/// 0 (no token) and not one already outstanding.
fn print_token(outstanding: &std::collections::VecDeque<(u32, String, PrintSettings)>) -> u32 {
    loop {
        let mut bytes = [0u8; 4];
        let token = match crystal_sys::random::fill(&mut bytes) {
            Ok(()) => u32::from_ne_bytes(bytes),
            // No randomness: fall back to the clock, still never reused.
            Err(_) => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.subsec_nanos()),
        };
        if token != 0 && !outstanding.iter().any(|(t, _, _)| *t == token) {
            return token;
        }
    }
}

fn arg_str(call: &Message, index: usize) -> String {
    call.args
        .get(index)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// `GetAppState`'s `a{sv}`: app id to its state (`u`).
fn app_states_value(states: &[(String, u32)]) -> Value {
    Value::Dict {
        key: "s".into(),
        value: "v".into(),
        entries: states
            .iter()
            .map(|(app_id, app_state)| (Value::str(app_id), Value::variant(Value::U32(*app_state))))
            .collect(),
    }
}

/// Lists the printers on a worker, then opens the print dialog.
fn start_print(
    state: &mut PortalState,
    bus: &mut Bus,
    call: &Message,
    document: Option<OwnedFd>,
    settings: PrintSettings,
) {
    let handle = arg_str(call, 0);
    if state.pending_prints.len() >= MAX_PENDING_PRINTS
        || state.pending_prints.contains_key(&handle)
    {
        let _ = bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
        return;
    }
    let tx = state.worker_tx.clone();
    let waker = Arc::clone(&state.portal_waker);
    let worker_handle = handle.clone();
    let spawned = std::thread::Builder::new()
        .name("portal-printers".into())
        .spawn(move || {
            let printers = crate::print::load_printers();
            let _ = tx.send(PortalCommand::PrintersLoaded {
                handle: worker_handle,
                printers,
            });
            waker.wake();
        });
    if spawned.is_err() {
        let _ = bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
        return;
    }
    state.pending_prints.insert(
        handle,
        PendingPrint {
            call: call.clone(),
            title: arg_str(call, 3),
            app_id: arg_str(call, 1),
            document,
            settings,
            cancel: None,
        },
    );
}

/// Sends `pending`'s document to CUPS on a worker.
fn send_print_job(
    state: &mut PortalState,
    bus: &mut Bus,
    handle: String,
    mut pending: PendingPrint,
) {
    let Some(document) = pending.document.take() else {
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_OTHER), Value::properties([])],
        );
        return;
    };
    let (Some(slot), Ok(cancel)) = (
        state.print_workers.start(MAX_PENDING_PRINTS),
        Waker::new().map(Arc::new),
    ) else {
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_OTHER), Value::properties([])],
        );
        return;
    };
    pending.cancel = Some(Arc::clone(&cancel));
    let tx = state.worker_tx.clone();
    let waker = Arc::clone(&state.portal_waker);
    let settings = pending.settings.clone();
    let title = pending.title.clone();
    let worker_handle = handle.clone();
    let spawned = std::thread::Builder::new()
        .name("portal-print".into())
        .spawn(move || {
            let _slot = slot;
            let result = crate::print::submit(&settings, &title, document, &cancel);
            let _ = tx.send(PortalCommand::PrintDone {
                handle: worker_handle,
                title,
                result,
            });
            waker.wake();
        });
    if spawned.is_err() {
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_OTHER), Value::properties([])],
        );
        return;
    }
    state.pending_prints.insert(handle, pending);
}

fn current_user_info() -> (String, String, Option<String>) {
    let user = crystal_sys::users::current().ok();
    let username = user
        .as_ref()
        .map(|user| user.name.clone())
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "user".into());
    let display = user
        .as_ref()
        .map_or_else(|| username.clone(), |user| user.display_name().to_owned());
    let home = crystal_sys::dirs::home();
    let avatar =
        crystal_config::avatar_path(&username, home.as_deref()).map(|p| path_to_file_uri(&p));
    (username, display, avatar)
}

/// Builds an RFC 6068 `mailto:` URI from `org.freedesktop.impl.portal.Email` options.
pub fn build_mailto_uri(options: Option<&Value>) -> String {
    let mut recipients = Vec::new();
    if let Some(opts) = options {
        if let Some(addr) = opts.get("address").and_then(Value::as_str)
            && !addr.is_empty()
        {
            recipients.push(addr.to_owned());
        }
        if let Some(addrs) = opts.get("addresses") {
            for item in addrs.items() {
                if let Some(s) = item.as_str()
                    && !s.is_empty()
                {
                    recipients.push(s.to_owned());
                }
            }
        }
    }
    let mut params = Vec::new();
    if let Some(opts) = options {
        for key in ["subject", "body"] {
            if let Some(val) = opts.get(key).and_then(Value::as_str)
                && !val.is_empty()
            {
                params.push(format!("{key}={}", percent_encode_query(val)));
            }
        }
        for key in ["cc", "bcc"] {
            if let Some(list) = opts.get(key) {
                let joined: Vec<String> = list
                    .items()
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|address| !address.is_empty())
                    .map(percent_encode_address)
                    .collect();
                if !joined.is_empty() {
                    params.push(format!("{key}={}", joined.join(",")));
                }
            }
        }
    }
    // Each address is encoded, so one holding `?`, `&` or `,` cannot add
    // header fields (`?attach=…`) or recipients.
    let recipients: Vec<String> = recipients
        .iter()
        .map(|address| percent_encode_address(address))
        .collect();
    let mut uri = format!("mailto:{}", recipients.join(","));
    if !params.is_empty() {
        uri.push('?');
        uri.push_str(&params.join("&"));
    }
    uri
}

fn percent_encode_query(input: &str) -> String {
    percent_encode(input, b"-_.~")
}

/// One `mailto:` address, encoded but for `@` (RFC 6068 `addr-spec`).
fn percent_encode_address(input: &str) -> String {
    percent_encode(input, b"-_.~@")
}

/// Percent-encodes every byte but ASCII letters, digits and `keep`.
fn percent_encode(input: &str, keep: &[u8]) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || keep.contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Parses `AppChooser` D-Bus options into an [`AppChooserRequest`].
pub fn build_app_chooser_request(
    handle: String,
    app_id: String,
    choices: Vec<String>,
    options: Option<&Value>,
) -> AppChooserRequest {
    let opt_str = |key: &str| {
        options
            .and_then(|o| o.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    AppChooserRequest {
        handle,
        app_id,
        choices,
        last_choice: opt_str("last_choice"),
        content_type: opt_str("content_type"),
        uri: opt_str("uri"),
        filename: opt_str("filename"),
    }
}

fn extract_string_list(value: &Value) -> Vec<String> {
    value
        .items()
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .take(MAX_CHOICES)
        .collect()
}

/// Parses `FileChooser` D-Bus options into a [`FileChooserRequest`].
pub fn build_file_chooser_request(
    member: &str,
    handle: String,
    title: String,
    options: Option<&Value>,
) -> FileChooserRequest {
    let accept_label = options
        .and_then(|o| o.get("accept_label"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(match member {
            "SaveFile" | "SaveFiles" => "Save",
            _ => "Open",
        })
        .to_owned();
    let start_dir = options
        .and_then(|o| o.get("current_folder"))
        .and_then(decode_c_path)
        .filter(|p| p.is_dir())
        .or_else(crystal_sys::dirs::home)
        .unwrap_or_else(|| PathBuf::from("/"));
    let kind = match member {
        "SaveFile" => {
            let current_name = options
                .and_then(|o| o.get("current_name"))
                .and_then(Value::as_str)
                .unwrap_or("untitled")
                .to_owned();
            FileChooserKind::Save { current_name }
        }
        "SaveFiles" => {
            let files = options
                .and_then(|o| o.get("files"))
                .map(|v| {
                    v.items()
                        .iter()
                        .filter_map(decode_c_path)
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            FileChooserKind::SaveFiles { files }
        }
        _ => {
            let directory = options
                .and_then(|o| o.get("directory"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            FileChooserKind::Open { directory }
        }
    };
    FileChooserRequest {
        handle,
        title,
        accept_label,
        start_dir,
        kind,
    }
}

fn decode_c_path(value: &Value) -> Option<PathBuf> {
    let raw = value.as_bytes()?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    if end == 0 {
        return None;
    }
    Some(crystal_sys::fs::path_from_bytes(raw[..end].to_vec()))
}

/// Encodes a filesystem path as a `file://` URI with RFC 3986 percent-encoding.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.as_os_str().as_encoded_bytes();
    let mut out = String::from("file://");
    for &b in raw {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes a `file://` URI into a filesystem path.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path_part.starts_with('/') {
        return None;
    }
    let bytes = path_part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(crystal_sys::fs::path_from_bytes(out))
}

fn open_uri_target(
    uri: &str,
    force_dir: bool,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> bool {
    if uri.is_empty() {
        return false;
    }
    if let Some(path) = file_uri_to_path(uri) {
        return open_path_target(&path, force_dir, event_tx, shell_waker);
    }
    spawn_detached("xdg-open", &[uri], event_tx, shell_waker)
}

/// `org.freedesktop.FileManager1`: shows a `file://` URI's folder (or the
/// folder holding the item) in Lattice. Any other scheme is refused: any
/// session-bus client may call this name, and a scheme handler started
/// here would skip the OpenURI portal's choice and consent.
fn show_in_lattice(uri: &str, event_tx: &Sender<PortalEvent>, shell_waker: &Waker) -> bool {
    // `file_uri_to_path` takes only absolute `file://` URIs.
    let Some(path) = file_uri_to_path(uri) else {
        return false;
    };
    let Some(lattice) = sibling_binary("crystal-lattice") else {
        return false;
    };
    spawn_detached(
        &lattice.to_string_lossy(),
        &[&path.to_string_lossy()],
        event_tx,
        shell_waker,
    )
}

fn open_path_target(
    path: &Path,
    open_dir: bool,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> bool {
    if open_dir || path.is_dir() {
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        if let Some(lattice) = sibling_binary("crystal-lattice") {
            return spawn_detached(
                &lattice.to_string_lossy(),
                &[&dir.to_string_lossy()],
                event_tx,
                shell_waker,
            );
        }
    }
    spawn_detached(
        "xdg-open",
        &[&path.to_string_lossy()],
        event_tx,
        shell_waker,
    )
}

fn sibling_binary(name: &str) -> Option<PathBuf> {
    let mut path = std::env::current_exe().ok()?;
    path.set_file_name(name);
    path.exists().then_some(path)
}

fn spawn_detached(
    program: &str,
    args: &[&str],
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> bool {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match crystal_sys::process::spawn(&mut cmd) {
        Ok(child) => {
            let _ = event_tx.send(PortalEvent::ReapChild(child));
            shell_waker.wake();
            true
        }
        Err(_) => false,
    }
}

/// Parses an XDG shortcut trigger (e.g. `CTRL+ALT+k`, `<Control><Shift>p`,
/// `LOGO+s`) into `(mods_mask, evdev_keycode)`.
///
/// Modifier bits match `crystal_shell_v1.register_shortcut`:
/// `1 = Shift`, `2 = Ctrl`, `4 = Alt`, `8 = Super/Logo`. A trigger without
/// Ctrl, Alt, or Super is refused: a plain or Shift-only key would take
/// typing away from every window.
pub fn parse_shortcut_trigger(trigger: &str) -> Option<(u32, u32)> {
    let trimmed = trigger.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mods = 0u32;
    let mut key_token: Option<&str> = None;

    if trimmed.contains('<') {
        // GTK accelerator style: `<Control><Alt>k`
        let mut rest = trimmed;
        while let Some(after) = rest.strip_prefix('<') {
            let end = after.find('>')?;
            let token = &after[..end];
            mods |= parse_modifier_name(token)?;
            rest = &after[end + 1..];
        }
        if !rest.is_empty() {
            key_token = Some(rest);
        }
    } else {
        // XDG Shortcuts spec style: `CTRL+ALT+k`
        for part in trimmed.split('+') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some(m) = parse_modifier_name(part) {
                mods |= m;
            } else {
                key_token = Some(part);
            }
        }
    }

    let key = evdev_key_from_name(key_token?)?;
    (mods & SHORTCUT_COMMAND_MODS != 0).then_some((mods, key))
}

/// Ctrl, Alt, or Super: one must be part of every global shortcut.
pub const SHORTCUT_COMMAND_MODS: u32 = 2 | 4 | 8;

fn parse_modifier_name(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "shift" => Some(1),
        "ctrl" | "control" | "primary" => Some(2),
        "alt" | "mod1" => Some(4),
        "super" | "logo" | "meta" | "mod4" => Some(8),
        _ => None,
    }
}

fn evdev_key_from_name(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "1" => Some(2),
        "2" => Some(3),
        "3" => Some(4),
        "4" => Some(5),
        "5" => Some(6),
        "6" => Some(7),
        "7" => Some(8),
        "8" => Some(9),
        "9" => Some(10),
        "0" => Some(11),
        "q" => Some(16),
        "w" => Some(17),
        "e" => Some(18),
        "r" => Some(19),
        "t" => Some(20),
        "y" => Some(21),
        "u" => Some(22),
        "i" => Some(23),
        "o" => Some(24),
        "p" => Some(25),
        "a" => Some(30),
        "s" => Some(31),
        "d" => Some(32),
        "f" => Some(33),
        "g" => Some(34),
        "h" => Some(35),
        "j" => Some(36),
        "k" => Some(37),
        "l" => Some(38),
        "z" => Some(44),
        "x" => Some(45),
        "c" => Some(46),
        "v" => Some(47),
        "b" => Some(48),
        "n" => Some(49),
        "m" => Some(50),
        "space" => Some(57),
        "return" | "enter" => Some(28),
        "escape" | "esc" => Some(1),
        "tab" => Some(15),
        "backspace" => Some(14),
        "f1" => Some(59),
        "f2" => Some(60),
        "f3" => Some(61),
        "f4" => Some(62),
        "f5" => Some(63),
        "f6" => Some(64),
        "f7" => Some(65),
        "f8" => Some(66),
        "f9" => Some(67),
        "f10" => Some(68),
        "f11" => Some(87),
        "f12" => Some(88),
        "print" | "sysrq" => Some(99),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailto_addresses_cannot_add_fields() {
        let options = Value::properties([
            ("address", Value::str("a@example.com?attach=/etc/passwd")),
            (
                "cc",
                Value::Array {
                    item: "s".into(),
                    items: vec![Value::str("b@example.com&bcc=c@example.com")],
                },
            ),
            ("subject", Value::str("Hi there")),
        ]);
        assert_eq!(
            build_mailto_uri(Some(&options)),
            "mailto:a@example.com%3Fattach%3D%2Fetc%2Fpasswd\
             ?subject=Hi%20there&cc=b@example.com%26bcc%3Dc@example.com"
        );
    }

    #[test]
    fn wallpaper_targets() {
        assert!(wallpaper_target_supported("both"));
        assert!(wallpaper_target_supported("background"));
        assert!(!wallpaper_target_supported("lockscreen"));
        let request = wallpaper_request("/h".into(), "org.example.App", Path::new("/p/sea.png"));
        assert_eq!(
            request.subtitle,
            "org.example.App wants to set “sea.png” as your wallpaper."
        );
    }

    #[test]
    fn encodes_and_decodes_file_uris() {
        let path = Path::new("/home/alice/My Photos/cat #1.png");
        let uri = path_to_file_uri(path);
        assert_eq!(uri, "file:///home/alice/My%20Photos/cat%20%231.png");
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(path));
    }

    #[test]
    fn parses_xdg_and_gtk_shortcuts() {
        assert_eq!(parse_shortcut_trigger("CTRL+ALT+k"), Some((2 | 4, 37)));
        assert_eq!(
            parse_shortcut_trigger("<Control><Shift>p"),
            Some((2 | 1, 25))
        );
        assert_eq!(parse_shortcut_trigger("LOGO+Space"), Some((8, 57)));
        assert_eq!(parse_shortcut_trigger(""), None);
        // Plain and Shift-only keys would take typing from every window.
        for plain in ["a", "SHIFT+a", "<Shift>1", "0", "Space"] {
            assert_eq!(parse_shortcut_trigger(plain), None, "{plain}");
        }
    }

    #[test]
    fn parses_file_chooser_options() {
        let options = Value::properties([
            ("accept_label", Value::str("Export")),
            ("current_name", Value::str("report.pdf")),
            ("current_folder", Value::bytes(b"/tmp\0")),
        ]);
        let req = build_file_chooser_request(
            "SaveFile",
            "/org/freedesktop/portal/desktop/request/1/t".into(),
            "Save Report".into(),
            Some(&options),
        );
        assert_eq!(req.accept_label, "Export");
        assert_eq!(req.start_dir, PathBuf::from("/tmp"));
        assert_eq!(
            req.kind,
            FileChooserKind::Save {
                current_name: "report.pdf".into()
            }
        );

        let app_options = Value::properties([
            ("last_choice", Value::str("crystal.opal")),
            ("content_type", Value::str("image/png")),
            ("filename", Value::str("cat.png")),
            ("uri", Value::str("file:///tmp/cat.png")),
        ]);
        let app_req = build_app_chooser_request(
            "/org/freedesktop/portal/desktop/request/1/a".into(),
            "org.example.App".into(),
            vec!["crystal.opal".into(), "org.mozilla.firefox".into()],
            Some(&app_options),
        );
        assert_eq!(app_req.last_choice.as_deref(), Some("crystal.opal"));
        assert_eq!(app_req.content_type.as_deref(), Some("image/png"));
        assert_eq!(app_req.filename.as_deref(), Some("cat.png"));
        assert_eq!(app_req.uri.as_deref(), Some("file:///tmp/cat.png"));
    }

    #[test]
    fn save_is_ready_with_a_name_and_no_selected_file() {
        let ready = |dialog: &PortalDialog| match &dialog.dialog {
            Dialog::FileChooser { chooser, .. } => chooser.accept_ready(),
            _ => unreachable!(),
        };
        let request = |kind| FileChooserRequest {
            handle: "/request/1".into(),
            title: "Save File".into(),
            accept_label: "Save".into(),
            start_dir: std::env::temp_dir(),
            kind,
        };
        // A browser download names the file; nothing in the list is picked.
        let mut save = PortalDialog::from_file_request(request(FileChooserKind::Save {
            current_name: "a.pdf".into(),
        }));
        assert!(ready(&save));
        let backspace = KeyEvent::new(14, true, Default::default());
        let mut cx = UpdateCx::detached(crystal_ui::SurfaceId::PRIMARY);
        for _ in 0.."a.pdf".len() {
            save.key(&backspace, &mut cx);
        }
        assert!(!ready(&save));
        assert!(save.type_text("b"));
        assert!(ready(&save));
        let folder =
            PortalDialog::from_file_request(request(FileChooserKind::Open { directory: true }));
        assert!(ready(&folder));
        let open =
            PortalDialog::from_file_request(request(FileChooserKind::Open { directory: false }));
        assert!(!ready(&open));

        // `.` and `..` name folders, not files.
        let mut dots = PortalDialog::from_file_request(request(FileChooserKind::Save {
            current_name: "..".into(),
        }))
        .settled();
        assert!(!ready(&dots));
        let enter = KeyEvent {
            code: 28,
            key: Key::Enter,
            text: None,
            pressed: true,
            mapped: None,
            shortcut: None,
            modifiers: Default::default(),
        };
        assert_eq!(dots.key(&enter, &mut cx), DialogOutcome::Unchanged);
    }

    fn enter() -> KeyEvent {
        KeyEvent {
            code: 28,
            key: Key::Enter,
            text: None,
            pressed: true,
            mapped: None,
            shortcut: None,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn enter_typed_as_a_dialog_appears_is_ignored() {
        let request = AccessRequest {
            handle: "/request/3".into(),
            title: "Allow?".into(),
            subtitle: String::new(),
            body: String::new(),
            grant_label: "Allow".into(),
            deny_label: "Deny".into(),
        };
        let mut cx = UpdateCx::detached(crystal_ui::SurfaceId::PRIMARY);
        let mut fresh = PortalDialog::from_access_request(request.clone());
        assert_eq!(fresh.key(&enter(), &mut cx), DialogOutcome::Unchanged);
        assert_eq!(
            fresh.update(PortalDialogMsg::AccessGrant),
            DialogOutcome::Unchanged
        );
        // Deny always works.
        assert!(matches!(
            fresh.update(PortalDialogMsg::AccessDeny),
            DialogOutcome::Access {
                approved: false,
                ..
            }
        ));
        let mut settled = PortalDialog::from_access_request(request).settled();
        assert!(matches!(
            settled.key(&enter(), &mut cx),
            DialogOutcome::Access { approved: true, .. }
        ));
    }

    #[test]
    fn saving_over_a_file_asks_first() {
        let dir = std::env::temp_dir().join(format!("portal-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pdf"), b"old").unwrap();
        let mut save = PortalDialog::from_file_request(FileChooserRequest {
            handle: "/request/4".into(),
            title: "Save File".into(),
            accept_label: "Save".into(),
            start_dir: dir.clone(),
            kind: FileChooserKind::Save {
                current_name: "a.pdf".into(),
            },
        })
        .settled();
        let mut cx = UpdateCx::detached(crystal_ui::SurfaceId::PRIMARY);
        assert_eq!(save.key(&enter(), &mut cx), DialogOutcome::Changed);
        assert!(save.dialog.replacing().is_some());
        // The question just appeared: an Enter held from the save waits.
        assert_eq!(save.key(&enter(), &mut cx), DialogOutcome::Unchanged);
        assert_eq!(
            save.update(PortalDialogMsg::ReplaceCancel),
            DialogOutcome::Changed
        );
        assert!(save.dialog.replacing().is_none());
        let mut save = save.settled();
        assert_eq!(save.key(&enter(), &mut cx), DialogOutcome::Changed);
        let mut save = save.settled();
        assert_eq!(
            save.update(PortalDialogMsg::ReplaceConfirm),
            DialogOutcome::FilePicked {
                handle: "/request/4".into(),
                paths: Some(vec![dir.join("a.pdf")]),
            }
        );
        // A new name saves at once.
        assert!(save.type_text("b"));
        assert!(matches!(
            save.key(&enter(), &mut cx),
            DialogOutcome::FilePicked { .. }
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_name_edits_at_the_caret_and_refuses_slashes() {
        let mut save = PortalDialog::from_file_request(FileChooserRequest {
            handle: "/request/2".into(),
            title: "Save File".into(),
            accept_label: "Save".into(),
            start_dir: std::env::temp_dir(),
            kind: FileChooserKind::Save {
                current_name: "a.pdf".into(),
            },
        })
        .settled();
        let mut cx = UpdateCx::detached(crystal_ui::SurfaceId::PRIMARY);
        let key = |key: Key, text: Option<char>| KeyEvent {
            code: 0,
            key,
            text,
            pressed: true,
            mapped: text,
            shortcut: None,
            modifiers: Default::default(),
        };
        let picked = |save: &mut PortalDialog, cx: &mut UpdateCx| match save
            .key(&key(Key::Enter, None), cx)
        {
            DialogOutcome::FilePicked {
                paths: Some(paths), ..
            } => paths[0].clone(),
            other => panic!("{other:?}"),
        };
        // The caret starts after the name; Home moves it to the front.
        assert_eq!(
            save.key(&key(Key::Home, None), &mut cx),
            DialogOutcome::Changed
        );
        save.key(&key(Key::Raw(0), Some('b')), &mut cx);
        assert_eq!(
            save.key(&key(Key::Raw(0), Some('/')), &mut cx),
            DialogOutcome::Unchanged
        );
        assert!(save.type_text("c/d\nignored"));
        assert_eq!(
            picked(&mut save, &mut cx),
            std::env::temp_dir().join("bcda.pdf")
        );
    }
}
