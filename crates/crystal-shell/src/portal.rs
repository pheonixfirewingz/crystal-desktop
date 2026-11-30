//! XDG Desktop Portal backend (`org.freedesktop.impl.portal.desktop.crystal`).
//!
//! Serves all Crystal portal interfaces on one session D-Bus connection and
//! one poll thread (blocking in `crystal_sys::poll::wait` with `None` while
//! idle — zero idle wakeups):
//!
//! - `org.freedesktop.impl.portal.Settings` (colour scheme, accent, contrast)
//! - `org.freedesktop.impl.portal.FileChooser` (native `FileChooser` modal)
//! - `org.freedesktop.impl.portal.OpenURI` (Lattice for folders, `xdg-open` for URIs/files)
//! - `org.freedesktop.impl.portal.Notification` (Crystal banner & centre)
//! - `org.freedesktop.impl.portal.Inhibit` (compositor idle/suspend inhibition)
//! - `org.freedesktop.impl.portal.GlobalShortcuts` (compositor key bindings)
//! - `org.freedesktop.impl.portal.Screenshot` (`Screenshot` PNG & `PickColor`)
//! - `org.freedesktop.impl.portal.ScreenCast` (PipeWire monitor stream + approval modal)
//! - `org.freedesktop.impl.portal.Secret` (per-app keys in the user's keyring, see `keyring`)
//! - `org.freedesktop.impl.portal.Background` (app states from the compositor's windows)
//! - `org.freedesktop.impl.portal.Print` (print dialog and CUPS jobs, see `print`)
//!
//! Location and Camera have no backend interface: the frontend talks to
//! GeoClue and PipeWire itself and asks the user through `Access`.

use crate::print::{PrintDialog, PrintMsg, PrintOutcome, PrintRequest, PrintSettings};
use crate::theme_export::{Look, wants};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use crystal_ui::event::{Breakpoint, Key, KeyEvent};
use crystal_ui::geom::{Insets, Radii, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Button, FileChooser, FileChooserEvent, FileChooserMsg, FileFilter, Icon, Label,
};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const PORTAL_NAME: &str = "org.freedesktop.impl.portal.desktop.crystal";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

const IFACE_SETTINGS: &str = "org.freedesktop.impl.portal.Settings";
const IFACE_FILE_CHOOSER: &str = "org.freedesktop.impl.portal.FileChooser";
const IFACE_OPEN_URI: &str = "org.freedesktop.impl.portal.OpenURI";
const IFACE_NOTIFICATION: &str = "org.freedesktop.impl.portal.Notification";
const IFACE_INHIBIT: &str = "org.freedesktop.impl.portal.Inhibit";
const IFACE_GLOBAL_SHORTCUTS: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
const IFACE_SCREENSHOT: &str = "org.freedesktop.impl.portal.Screenshot";
const IFACE_SCREENCAST: &str = "org.freedesktop.impl.portal.ScreenCast";
const IFACE_ACCESS: &str = "org.freedesktop.impl.portal.Access";
const IFACE_BACKGROUND: &str = "org.freedesktop.impl.portal.Background";
const IFACE_ACCOUNT: &str = "org.freedesktop.impl.portal.Account";
const IFACE_WALLPAPER: &str = "org.freedesktop.impl.portal.Wallpaper";
const IFACE_PRINT: &str = "org.freedesktop.impl.portal.Print";
const IFACE_EMAIL: &str = "org.freedesktop.impl.portal.Email";
const IFACE_DYNAMIC_LAUNCHER: &str = "org.freedesktop.impl.portal.DynamicLauncher";
const IFACE_SECRET: &str = "org.freedesktop.impl.portal.Secret";
/// Print requests open or sending at once; more are refused.
const MAX_PENDING_PRINTS: usize = 4;
/// Settings `PreparePrint` answered, kept for the `Print` that follows.
const MAX_PRINT_TOKENS: usize = 16;
/// Secret requests waiting on the keyring at once; more are refused.
const MAX_PENDING_SECRETS: usize = 8;
const IFACE_REQUEST: &str = "org.freedesktop.impl.portal.Request";
const IFACE_SESSION: &str = "org.freedesktop.impl.portal.Session";

const APPEARANCE: &str = "org.freedesktop.appearance";

/// Portal response codes per the XDG Desktop Portal specification.
const RESPONSE_OK: u32 = 0;
const RESPONSE_CANCELLED: u32 = 1;
const RESPONSE_OTHER: u32 = 2;

/// Inhibit flags (`org.freedesktop.portal.Inhibit`).
const INHIBIT_SUSPEND: u32 = 4;
const INHIBIT_IDLE: u32 = 8;

/// Width of the ScreenCast confirmation modal card.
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

/// Request sent to `crystal-shell` to ask the user before sharing the screen.
#[derive(Clone, Debug)]
pub struct ScreenCastRequest {
    pub handle: String,
    pub app_id: String,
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
#[derive(Clone, Debug)]
pub enum PortalEvent {
    OpenFileChooser(FileChooserRequest),
    CloseDialog {
        handle: String,
    },
    ConfirmScreenCast(ScreenCastRequest),
    ConfirmAccess(AccessRequest),
    OpenPrintDialog(PrintRequest),
    SetWallpaper(PathBuf),
    AddNotification {
        app_id: String,
        id: String,
        title: String,
        body: String,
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
    RequestCapture {
        id: u32,
        path: String,
    },
}

/// Commands sent from `crystal-shell` back to the portal D-Bus thread.
enum PortalCommand {
    FileChooserDone {
        handle: String,
        paths: Option<Vec<PathBuf>>,
    },
    ScreenCastDecision {
        handle: String,
        approved: bool,
        output_size: (u32, u32),
    },
    AccessDecision {
        handle: String,
        approved: bool,
    },
    CaptureDone {
        id: u32,
        width: u32,
        height: u32,
        status: u32,
    },
    ShortcutTriggered {
        id: u32,
        pressed: bool,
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
    ScreenCastAllow,
    ScreenCastDeny,
    AccessGrant,
    AccessDeny,
    Print(PrintMsg),
}

/// Active modal dialog owned by `crystal-shell` on behalf of a portal request.
pub enum PortalDialog {
    FileChooser {
        handle: String,
        chooser: Box<FileChooser>,
        kind: FileChooserKind,
        save_name: String,
    },
    ScreenCast {
        handle: String,
        app_id: String,
    },
    Access(AccessRequest),
    Print(Box<PrintDialog>),
}

impl PortalDialog {
    pub fn from_file_request(req: FileChooserRequest) -> Self {
        let save_name = match &req.kind {
            FileChooserKind::Save { current_name } => current_name.clone(),
            _ => String::new(),
        };
        let chooser = Box::new(FileChooser::new(
            req.title,
            req.accept_label,
            FileFilter::ALL,
            Some(&req.start_dir),
        ));
        Self::FileChooser {
            handle: req.handle,
            chooser,
            kind: req.kind,
            save_name,
        }
    }

    pub fn from_screencast_request(req: ScreenCastRequest) -> Self {
        Self::ScreenCast {
            handle: req.handle,
            app_id: req.app_id,
        }
    }

    pub fn from_access_request(req: AccessRequest) -> Self {
        Self::Access(req)
    }

    pub fn from_print_request(req: PrintRequest) -> Self {
        Self::Print(Box::new(PrintDialog::new(req)))
    }

    pub fn handle(&self) -> &str {
        match self {
            Self::FileChooser { handle, .. } | Self::ScreenCast { handle, .. } => handle,
            Self::Access(req) => &req.handle,
            Self::Print(dialog) => &dialog.handle,
        }
    }

    pub fn type_text(&mut self, text: &str) -> bool {
        let Self::FileChooser {
            kind: FileChooserKind::Save { .. },
            save_name,
            ..
        } = self
        else {
            return false;
        };
        let mut changed = false;
        for ch in text.chars() {
            if !ch.is_control() && ch != '/' && save_name.len() < 255 {
                save_name.push(ch);
                changed = true;
            }
        }
        changed
    }

    pub fn key(&mut self, event: &KeyEvent) -> DialogOutcome {
        match self {
            Self::Print(dialog) => {
                let outcome = dialog.key(event);
                print_outcome(dialog, outcome)
            }
            Self::ScreenCast { handle, .. } => match event.key {
                Key::Escape => DialogOutcome::ScreenCast {
                    handle: handle.clone(),
                    approved: false,
                },
                Key::Enter => DialogOutcome::ScreenCast {
                    handle: handle.clone(),
                    approved: true,
                },
                _ => DialogOutcome::Unchanged,
            },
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
            } => {
                if matches!(kind, FileChooserKind::Save { .. })
                    && event.key == Key::Backspace
                    && save_name.pop().is_some()
                {
                    return DialogOutcome::Changed;
                }
                if matches!(kind, FileChooserKind::Save { .. })
                    && !event.modifiers.ctrl
                    && !event.modifiers.alt
                    && let Some(ch) = event.text
                    && !ch.is_control()
                    && ch != '/'
                    && save_name.len() < 255
                {
                    save_name.push(ch);
                    return DialogOutcome::Changed;
                }
                if matches!(kind, FileChooserKind::Save { .. }) && event.key == Key::Enter {
                    let name = if save_name.trim().is_empty() {
                        "untitled"
                    } else {
                        save_name.trim()
                    };
                    return DialogOutcome::FilePicked {
                        handle: handle.clone(),
                        paths: Some(vec![chooser.dir().join(name)]),
                    };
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

    pub fn update(&mut self, msg: PortalDialogMsg) -> DialogOutcome {
        match (self, msg) {
            (
                Self::FileChooser {
                    handle,
                    chooser,
                    kind,
                    save_name,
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
                            let name = if save_name.trim().is_empty() {
                                "untitled"
                            } else {
                                save_name.trim()
                            };
                            return DialogOutcome::FilePicked {
                                handle: handle.clone(),
                                paths: Some(vec![chooser.dir().join(name)]),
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
            (Self::ScreenCast { handle, .. }, PortalDialogMsg::ScreenCastAllow) => {
                DialogOutcome::ScreenCast {
                    handle: handle.clone(),
                    approved: true,
                }
            }
            (Self::ScreenCast { handle, .. }, PortalDialogMsg::ScreenCastDeny) => {
                DialogOutcome::ScreenCast {
                    handle: handle.clone(),
                    approved: false,
                }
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

    pub fn view<M: Clone + From<PortalDialogMsg> + From<FileChooserMsg>>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
    ) -> Node<M> {
        match self {
            Self::Print(dialog) => {
                dialog.view(viewport, |msg| M::from(PortalDialogMsg::Print(msg)))
            }
            Self::FileChooser {
                chooser,
                kind,
                save_name,
                ..
            } => {
                let inner: Node<M> = chooser.view(viewport, breakpoint);
                if matches!(kind, FileChooserKind::Save { .. }) {
                    let display = if save_name.is_empty() {
                        "Type filename…"
                    } else {
                        save_name.as_str()
                    };
                    let color = if save_name.is_empty() {
                        ColorToken::Text3
                    } else {
                        ColorToken::Text
                    };
                    let bar = Node::panel_box(
                        PanelBox::new(Node::row(
                            Row::new(vec![
                                Node::label(
                                    Label::new("Save as:")
                                        .with_style(TextStyle::body())
                                        .with_color(ColorToken::Text2),
                                ),
                                Node::label(
                                    Label::new(display)
                                        .with_style(TextStyle::body())
                                        .with_color(color),
                                ),
                            ])
                            .with_gap(10.0)
                            .with_align(Align::Center),
                        ))
                        .with_glass(WidgetGlass::Glass { floating: true })
                        .with_radii(Radii::uniform(12.0))
                        .with_padding(Insets::xy(14.0, 10.0)),
                    );
                    Node::column(
                        Column::new(vec![inner, bar])
                            .with_gap(8.0)
                            .with_align(Align::Center),
                    )
                } else {
                    inner
                }
            }
            Self::ScreenCast { app_id, .. } => {
                let app_label = if app_id.is_empty() {
                    "An application"
                } else {
                    app_id.as_str()
                };
                let body = Node::column(
                    Column::new(vec![
                        Node::row(
                            Row::new(vec![
                                Node::icon(
                                    Icon::new(IconName::Display)
                                        .with_size(20.0)
                                        .with_color(ColorToken::Accent),
                                ),
                                Node::label(
                                    Label::new("Share Screen").with_style(TextStyle::title()),
                                ),
                            ])
                            .with_gap(10.0)
                            .with_align(Align::Center),
                        )
                        .fill_width(),
                        Node::label(
                            Label::new(format!(
                                "{app_label} wants to view your entire screen. Only allow apps you trust."
                            ))
                            .with_style(TextStyle::body())
                            .wrap(None),
                        )
                        .fill_width(),
                        Node::row(
                            Row::new(vec![
                                Node::button(
                                    Button::new("Deny")
                                        .on_click(M::from(PortalDialogMsg::ScreenCastDeny)),
                                ),
                                Node::button(
                                    Button::new("Share Screen")
                                        .primary()
                                        .on_click(M::from(PortalDialogMsg::ScreenCastAllow)),
                                ),
                            ])
                            .with_gap(10.0)
                            .with_justify(Justify::End)
                            .with_align(Align::Center),
                        )
                        .fill_width(),
                    ])
                    .with_gap(14.0),
                )
                .fill_width();
                let card_width =
                    (SCREENCAST_MODAL_WIDTH as f32).min((viewport.width - 32.0).max(260.0));
                let card = Node::panel_box(
                    PanelBox::new(body)
                        .with_glass(WidgetGlass::Glass { floating: true })
                        .with_radii(Radii::uniform(16.0))
                        .with_padding(Insets::all(20.0)),
                )
                .width_px(card_width);
                Node::column(
                    Column::new(vec![card])
                        .with_align(Align::Center)
                        .with_justify(Justify::Center),
                )
                .width_px(viewport.width)
                .height_px(viewport.height)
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
                let card_width =
                    (SCREENCAST_MODAL_WIDTH as f32).min((viewport.width - 32.0).max(260.0));
                let card = Node::panel_box(
                    PanelBox::new(Node::column(Column::new(rows).with_gap(14.0)).fill_width())
                        .with_glass(WidgetGlass::Glass { floating: true })
                        .with_radii(Radii::uniform(16.0))
                        .with_padding(Insets::all(20.0)),
                )
                .width_px(card_width);
                Node::column(
                    Column::new(vec![card])
                        .with_align(Align::Center)
                        .with_justify(Justify::Center),
                )
                .width_px(viewport.width)
                .height_px(viewport.height)
            }
        }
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

fn map_chooser_event(
    handle: &str,
    chooser: &FileChooser,
    kind: &FileChooserKind,
    save_name: &mut String,
    event: FileChooserEvent,
) -> DialogOutcome {
    match event {
        FileChooserEvent::Unchanged => DialogOutcome::Unchanged,
        FileChooserEvent::Changed => {
            if matches!(kind, FileChooserKind::Save { .. })
                && let Some(sel) = chooser.selection()
                && let Some(name) = sel.file_name().and_then(|n| n.to_str())
            {
                *save_name = name.to_owned();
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
    ScreenCast {
        handle: String,
        approved: bool,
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
    look: Arc<Mutex<Option<Look>>>,
    event_rx: Receiver<PortalEvent>,
    cmd_tx: Sender<PortalCommand>,
    shell_waker: Arc<Waker>,
    portal_waker: Arc<Waker>,
    /// The app states last sent to the portal thread.
    app_states: Mutex<Vec<(String, u32)>>,
}

impl Portal {
    /// Claims `org.freedesktop.impl.portal.desktop.crystal` on the session bus
    /// and serves all Crystal portal interfaces until the shell exits.
    pub fn start() -> Option<Self> {
        let look = Arc::new(Mutex::new(None::<Look>));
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
                run_portal_loop(shared_look, event_tx, (loop_tx, cmd_rx), sw, pw);
            })
            .ok()?;

        Some(Self {
            look,
            event_rx,
            cmd_tx,
            shell_waker,
            portal_waker,
            app_states: Mutex::new(Vec::new()),
        })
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

    pub fn update_look(&self, look: &Look) {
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

    pub fn finish_screencast(&self, handle: String, approved: bool, output_size: (u32, u32)) {
        let _ = self.cmd_tx.send(PortalCommand::ScreenCastDecision {
            handle,
            approved,
            output_size,
        });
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

    pub fn finish_capture(&self, id: u32, width: u32, height: u32, status: u32) {
        let _ = self.cmd_tx.send(PortalCommand::CaptureDone {
            id,
            width,
            height,
            status,
        });
        self.portal_waker.wake();
    }

    pub fn shortcut_triggered(&self, id: u32, pressed: bool) {
        let _ = self
            .cmd_tx
            .send(PortalCommand::ShortcutTriggered { id, pressed });
        self.portal_waker.wake();
    }
}

struct PendingCapture {
    call: Message,
    path: PathBuf,
    pick_color: bool,
}

struct ShortcutSession {
    shortcuts: Vec<(String, String, u32)>, // (shortcut_id, description, comp_id)
}

struct ScreenCastSession {
    source_types: u32,
    cursor_mode: u32,
    node_id: Option<u32>,
}

struct PendingAccess {
    call: Message,
    on_grant: AccessAction,
}

enum AccessAction {
    Empty,
    DynamicLauncher { name: String, token: String },
}

/// A Print portal request between its call and its reply.
struct PendingPrint {
    call: Message,
    title: String,
    app_id: String,
    /// The document of a `Print` call; `None` for `PreparePrint`.
    document: Option<OwnedFd>,
    settings: PrintSettings,
}

struct PortalState {
    pending_file_choosers: HashMap<String, Message>,
    pending_screencasts: HashMap<String, (String, Message)>, // handle -> (session_handle, call)
    pending_access: HashMap<String, PendingAccess>,
    pending_captures: HashMap<u32, PendingCapture>,
    next_capture_id: u32,
    inhibitors: HashMap<String, u32>, // handle -> flags
    inhibit_active: bool,
    shortcut_sessions: HashMap<String, ShortcutSession>, // session_handle -> session
    shortcut_lookup: HashMap<u32, (String, String)>,     // comp_id -> (session_handle, shortcut_id)
    next_shortcut_id: u32,
    screencast_sessions: HashMap<String, ScreenCastSession>,
    next_screencast_node: u32,
    next_launcher_token: u32,
    pending_secrets: HashMap<String, Message>, // handle -> RetrieveSecret call
    pending_prints: HashMap<String, PendingPrint>,
    print_tokens: std::collections::VecDeque<(u32, PrintSettings)>,
    next_print_token: u32,
    /// Apps with windows and their `Background` state, sorted by app id.
    app_states: Vec<(String, u32)>,
    /// Lets keyring workers hand their result back to this thread.
    worker_tx: Sender<PortalCommand>,
    portal_waker: Arc<Waker>,
}

impl PortalState {
    fn new(worker_tx: Sender<PortalCommand>, portal_waker: Arc<Waker>) -> Self {
        Self {
            pending_file_choosers: HashMap::new(),
            pending_screencasts: HashMap::new(),
            pending_access: HashMap::new(),
            pending_captures: HashMap::new(),
            next_capture_id: 1,
            inhibitors: HashMap::new(),
            inhibit_active: false,
            shortcut_sessions: HashMap::new(),
            shortcut_lookup: HashMap::new(),
            next_shortcut_id: 1,
            screencast_sessions: HashMap::new(),
            next_screencast_node: 1000,
            next_launcher_token: 1,
            pending_secrets: HashMap::new(),
            pending_prints: HashMap::new(),
            print_tokens: std::collections::VecDeque::new(),
            next_print_token: 1,
            app_states: Vec::new(),
            worker_tx,
            portal_waker,
        }
    }

    fn sync_inhibit(&mut self, event_tx: &Sender<PortalEvent>, shell_waker: &Waker) {
        let active = self
            .inhibitors
            .values()
            .any(|&flags| (flags & (INHIBIT_IDLE | INHIBIT_SUSPEND)) != 0);
        if active != self.inhibit_active {
            self.inhibit_active = active;
            let _ = event_tx.send(PortalEvent::InhibitChanged(active));
            shell_waker.wake();
        }
    }
}

fn run_portal_loop(
    shared_look: Arc<Mutex<Option<Look>>>,
    event_tx: Sender<PortalEvent>,
    (cmd_tx, cmd_rx): (Sender<PortalCommand>, Receiver<PortalCommand>),
    shell_waker: Arc<Waker>,
    portal_waker: Arc<Waker>,
) {
    let Ok(mut bus) = Bus::open_with_fds(BusKind::Session).or_else(|_| Bus::open(BusKind::Session))
    else {
        return;
    };
    // Replace a stale owner (a crashed shell's), never queue.
    if bus.request_name(PORTAL_NAME, 0x2 | 0x4).is_err() {
        return;
    }

    let mut sent_look: Option<Look> = None;
    let mut state = PortalState::new(cmd_tx, Arc::clone(&portal_waker));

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
                let old = sent_look.as_ref().map(Look::appearance).unwrap_or_default();
                for (key, value) in look.appearance() {
                    if old.iter().any(|(k, v)| *k == key && *v == value) {
                        continue;
                    }
                    let _ = bus.signal(
                        PORTAL_PATH,
                        IFACE_SETTINGS,
                        "SettingChanged",
                        &[
                            Value::str(APPEARANCE),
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
            let look = current_look.unwrap_or(Look {
                dark: false,
                accent: 0x2f7cf0,
                contrast: false,
                cursor_theme: "Adwaita".into(),
                cursor_size: 24,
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
            let token = state.next_print_token;
            state.next_print_token = token.wrapping_add(1).max(1);
            let results = Value::properties([
                ("settings", settings.settings_value()),
                ("page-setup", settings.page_setup_value()),
                ("token", Value::U32(token)),
            ]);
            if state.print_tokens.len() >= MAX_PRINT_TOKENS {
                state.print_tokens.pop_front();
            }
            state.print_tokens.push_back((token, settings));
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
                    eprintln!("crystal-shell: Print portal: {message}");
                    let _ = event_tx.send(PortalEvent::AddNotification {
                        app_id: "crystal-print".into(),
                        id: format!("print-{handle}"),
                        title: if title.trim().is_empty() {
                            "Could not print the document".into()
                        } else {
                            format!("Could not print “{}”", title.trim())
                        },
                        body: message.chars().take(200).collect(),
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
        PortalCommand::ScreenCastDecision {
            handle,
            approved,
            output_size,
        } => {
            if let Some((session_handle, call)) = state.pending_screencasts.remove(&handle) {
                if !approved {
                    let _ = bus.reply(
                        &call,
                        &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
                    );
                    return;
                }
                let node_id = state.next_screencast_node;
                state.next_screencast_node = state.next_screencast_node.wrapping_add(1).max(1000);
                if let Some(session) = state.screencast_sessions.get_mut(&session_handle) {
                    session.node_id = Some(node_id);
                }
                let (w, h) = (output_size.0.max(1) as i32, output_size.1.max(1) as i32);
                let stream_props = Value::properties([
                    (
                        "position",
                        Value::Struct(vec![Value::I32(0), Value::I32(0)]),
                    ),
                    ("size", Value::Struct(vec![Value::I32(w), Value::I32(h)])),
                    ("source_type", Value::U32(1)),
                ]);
                let streams = Value::Array {
                    item: "(ua{sv})".into(),
                    items: vec![Value::Struct(vec![Value::U32(node_id), stream_props])],
                };
                let results = Value::properties([("streams", streams)]);
                let _ = bus.reply(&call, &[Value::U32(RESPONSE_OK), results]);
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
                    AccessAction::DynamicLauncher { name, token } => Value::properties([
                        ("name", Value::str(name)),
                        ("token", Value::str(token)),
                    ]),
                };
                let _ = bus.reply(&pending.call, &[Value::U32(RESPONSE_OK), results]);
            }
        }
        PortalCommand::CaptureDone {
            id,
            width,
            height,
            status,
        } => {
            let Some(pending) = state.pending_captures.remove(&id) else {
                return;
            };
            let raw = std::fs::read(&pending.path);
            let _ = std::fs::remove_file(&pending.path);
            if status != 0 {
                let _ = bus.reply(
                    &pending.call,
                    &[Value::U32(RESPONSE_OTHER), Value::properties([])],
                );
                return;
            }
            let Ok(bytes) = raw else {
                let _ = bus.reply(
                    &pending.call,
                    &[Value::U32(RESPONSE_OTHER), Value::properties([])],
                );
                return;
            };
            if pending.pick_color {
                let (r, g, b) =
                    sample_center_pixel(&bytes, width, height).unwrap_or((0.0, 0.0, 0.0));
                let results = Value::properties([(
                    "color",
                    Value::Struct(vec![Value::F64(r), Value::F64(g), Value::F64(b)]),
                )]);
                let _ = bus.reply(&pending.call, &[Value::U32(RESPONSE_OK), results]);
            } else {
                match save_screenshot_png(&bytes, width, height) {
                    Ok(out_path) => {
                        let results =
                            Value::properties([("uri", Value::str(path_to_file_uri(&out_path)))]);
                        let _ = bus.reply(&pending.call, &[Value::U32(RESPONSE_OK), results]);
                    }
                    Err(error) => {
                        eprintln!("crystal-shell: screenshot PNG encode failed: {error}");
                        let _ = bus.reply(
                            &pending.call,
                            &[Value::U32(RESPONSE_OTHER), Value::properties([])],
                        );
                    }
                }
            }
        }
        PortalCommand::SecretDone { handle, outcome } => {
            if let Some(call) = state.pending_secrets.remove(&handle) {
                let _ = bus.reply(
                    &call,
                    &[Value::U32(outcome.response()), Value::properties([])],
                );
            }
        }
        PortalCommand::ShortcutTriggered { id, pressed } => {
            if let Some((session_handle, shortcut_id)) = state.shortcut_lookup.get(&id) {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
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
    look: &Look,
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
        if let Some((_, pending)) = state.pending_screencasts.remove(&handle) {
            let _ = bus.reply(
                &pending,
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
            state.sync_inhibit(event_tx, shell_waker);
        }
        // A job already sending finishes; only its reply is dropped.
        if let Some(pending) = state.pending_prints.remove(&handle) {
            let _ = bus.reply(
                &pending.call,
                &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
            );
            let _ = event_tx.send(PortalEvent::CloseDialog {
                handle: handle.clone(),
            });
            shell_waker.wake();
        }
        // The keyring worker finishes on its own; its result is then dropped.
        if let Some(pending) = state.pending_secrets.remove(&handle) {
            let _ = bus.reply(
                &pending,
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
        state.screencast_sessions.remove(&session_handle);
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
            if wants(&namespaces, APPEARANCE) {
                entries.push((Value::str(APPEARANCE), Value::properties(look.appearance())));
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
                .appearance()
                .into_iter()
                .find(|(name, _)| namespace == APPEARANCE && *name == key)
            {
                Some((_, value)) => {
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
            let req = build_file_chooser_request(&call.member, handle.clone(), title, options);
            state.pending_file_choosers.insert(handle, call.clone());
            let _ = event_tx.send(PortalEvent::OpenFileChooser(req));
            shell_waker.wake();
            Ok(())
        }

        // ---- OpenURI ----
        (IFACE_OPEN_URI, "OpenURI") => {
            let uri = call.args.get(3).and_then(Value::as_str).unwrap_or("");
            let code = if open_uri_target(uri, false) {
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
                .is_some_and(|path| open_path_target(&path, open_dir));
            let code = if ok { RESPONSE_OK } else { RESPONSE_OTHER };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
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
            let _ = event_tx.send(PortalEvent::AddNotification {
                app_id,
                id,
                title,
                body,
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
                state.inhibitors.insert(handle, flags);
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
            let session_handle = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            state
                .shortcut_sessions
                .entry(session_handle)
                .or_insert_with(|| ShortcutSession {
                    shortcuts: Vec::new(),
                });
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        (IFACE_GLOBAL_SHORTCUTS, "BindShortcuts") => {
            let session_handle = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let shortcuts_arg = call.args.get(2);
            let mut bound_entries = Vec::new();
            let session = state
                .shortcut_sessions
                .entry(session_handle.clone())
                .or_insert_with(|| ShortcutSession {
                    shortcuts: Vec::new(),
                });
            // Unregister previous bindings for this session before re-binding.
            for (_, _, old_id) in session.shortcuts.drain(..) {
                state.shortcut_lookup.remove(&old_id);
                let _ = event_tx.send(PortalEvent::UnregisterShortcut { id: old_id });
            }
            if let Some(list) = shortcuts_arg {
                for item in list.items() {
                    let Value::Struct(fields) = item else {
                        continue;
                    };
                    let sid = fields
                        .first()
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let props = fields.get(1);
                    let description = props
                        .and_then(|p| p.get("description"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let trigger = props
                        .and_then(|p| p.get("preferred_trigger"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some((mods, key)) = parse_shortcut_trigger(trigger) {
                        let comp_id = state.next_shortcut_id;
                        state.next_shortcut_id = state.next_shortcut_id.wrapping_add(1).max(1);
                        session
                            .shortcuts
                            .push((sid.clone(), description.clone(), comp_id));
                        state
                            .shortcut_lookup
                            .insert(comp_id, (session_handle.clone(), sid.clone()));
                        let _ = event_tx.send(PortalEvent::RegisterShortcut {
                            id: comp_id,
                            mods,
                            key,
                        });
                        bound_entries.push(Value::Struct(vec![
                            Value::str(sid),
                            Value::properties([
                                ("description", Value::str(description)),
                                ("trigger_description", Value::str(trigger)),
                            ]),
                        ]));
                    }
                }
            }
            shell_waker.wake();
            let results = Value::properties([(
                "shortcuts",
                Value::Array {
                    item: "(sa{sv})".into(),
                    items: bound_entries,
                },
            )]);
            bus.reply(call, &[Value::U32(RESPONSE_OK), results])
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
        (IFACE_SCREENSHOT, "Screenshot" | "PickColor") => {
            let pick_color = call.member == "PickColor";
            let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            let id = state.next_capture_id;
            state.next_capture_id = state.next_capture_id.wrapping_add(1).max(1);
            let capture_path = runtime_dir.join(format!("crystal-portal-capture-{id}.raw"));
            let path_str = capture_path.to_string_lossy().into_owned();
            state.pending_captures.insert(
                id,
                PendingCapture {
                    call: call.clone(),
                    path: capture_path,
                    pick_color,
                },
            );
            let _ = event_tx.send(PortalEvent::RequestCapture { id, path: path_str });
            shell_waker.wake();
            Ok(())
        }

        // ---- ScreenCast ----
        (IFACE_SCREENCAST, "CreateSession") => {
            let session_handle = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            state.screencast_sessions.insert(
                session_handle,
                ScreenCastSession {
                    source_types: 1,
                    cursor_mode: 2,
                    node_id: None,
                },
            );
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        (IFACE_SCREENCAST, "SelectSources") => {
            let session_handle = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            let options = call.args.get(3);
            if let Some(session) = state.screencast_sessions.get_mut(session_handle) {
                if let Some(types) = options.and_then(|o| o.get("types")).and_then(Value::as_u32) {
                    session.source_types = types;
                }
                if let Some(mode) = options
                    .and_then(|o| o.get("cursor_mode"))
                    .and_then(Value::as_u32)
                {
                    session.cursor_mode = mode;
                }
            }
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        (IFACE_SCREENCAST, "Start") => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let session_handle = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let app_id = call
                .args
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            state
                .pending_screencasts
                .insert(handle.clone(), (session_handle.clone(), call.clone()));
            let _ = event_tx.send(PortalEvent::ConfirmScreenCast(ScreenCastRequest {
                handle,
                app_id,
            }));
            shell_waker.wake();
            Ok(())
        }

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
            let app_id = call.args.first().and_then(Value::as_str).unwrap_or("");
            let enable = call.args.get(1).and_then(Value::as_bool).unwrap_or(false);
            let commandline: Vec<String> = call
                .args
                .get(2)
                .map(|v| {
                    v.items()
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let ok = if !app_id.is_empty() && !commandline.is_empty() {
                crystal_ui::autostart::write_user_entry(app_id, app_id, &commandline, enable)
                    .is_ok()
            } else if !app_id.is_empty() {
                crystal_ui::autostart::set_enabled(app_id, enable).is_ok()
            } else {
                false
            };
            bus.reply(call, &[Value::Bool(ok && enable)])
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
            let code = if let Some(path) = file_uri_to_path(uri).filter(|p| p.is_file()) {
                let _ = event_tx.send(PortalEvent::SetWallpaper(path));
                shell_waker.wake();
                RESPONSE_OK
            } else {
                RESPONSE_OTHER
            };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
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
            let prepared = token.and_then(|token| {
                let index = state.print_tokens.iter().position(|(t, _)| *t == token)?;
                state
                    .print_tokens
                    .remove(index)
                    .map(|(_, settings)| settings)
            });
            match prepared {
                Some(settings) => {
                    let pending = PendingPrint {
                        call: call.clone(),
                        title: arg_str(call, 3),
                        app_id: arg_str(call, 1),
                        document: Some(document),
                        settings,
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
            if state.pending_secrets.len() >= MAX_PENDING_SECRETS
                || state.pending_secrets.contains_key(&handle)
            {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let tx = state.worker_tx.clone();
            let waker = Arc::clone(&state.portal_waker);
            let worker_handle = handle.clone();
            let spawned = std::thread::Builder::new()
                .name("portal-secret".into())
                .spawn(move || {
                    let outcome = crate::keyring::retrieve(&app_id, fd);
                    let _ = tx.send(PortalCommand::SecretDone {
                        handle: worker_handle,
                        outcome,
                    });
                    waker.wake();
                });
            if spawned.is_err() {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            state.pending_secrets.insert(handle, call.clone());
            Ok(())
        }

        // ---- Email ----
        (IFACE_EMAIL, "ComposeEmail") => {
            let options = call.args.get(3);
            let mailto = build_mailto_uri(options);
            let code = if spawn_detached("xdg-open", &[&mailto]) {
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
        (IFACE_OPEN_URI, "version") => Some(Value::U32(4)),
        (IFACE_NOTIFICATION, "version") => Some(Value::U32(1)),
        (IFACE_INHIBIT, "version") => Some(Value::U32(3)),
        (IFACE_GLOBAL_SHORTCUTS, "version") => Some(Value::U32(1)),
        (IFACE_SCREENSHOT, "version") => Some(Value::U32(2)),
        (IFACE_SCREENCAST, "version") => Some(Value::U32(4)),
        (IFACE_SCREENCAST, "AvailableSourceTypes") => Some(Value::U32(1)),
        (IFACE_SCREENCAST, "AvailableCursorModes") => Some(Value::U32(2)),
        (IFACE_ACCESS, "version") => Some(Value::U32(1)),
        (IFACE_BACKGROUND, "version") => Some(Value::U32(2)),
        (IFACE_ACCOUNT, "version") => Some(Value::U32(1)),
        (IFACE_WALLPAPER, "version") => Some(Value::U32(1)),
        (IFACE_PRINT, "version") => Some(Value::U32(2)),
        (IFACE_EMAIL, "version") => Some(Value::U32(3)),
        (IFACE_SECRET, "version") => Some(Value::U32(1)),
        (IFACE_DYNAMIC_LAUNCHER, "version") => Some(Value::U32(1)),
        (IFACE_DYNAMIC_LAUNCHER, "SupportedLauncherTypes") => Some(Value::U32(3)),
        _ => None,
    }
}

fn portal_all_properties(iface: &str) -> Vec<(&'static str, Value)> {
    match iface {
        IFACE_SETTINGS => vec![("version", Value::U32(2))],
        IFACE_FILE_CHOOSER => vec![("version", Value::U32(4))],
        IFACE_OPEN_URI => vec![("version", Value::U32(4))],
        IFACE_NOTIFICATION => vec![("version", Value::U32(1))],
        IFACE_INHIBIT => vec![("version", Value::U32(3))],
        IFACE_GLOBAL_SHORTCUTS => vec![("version", Value::U32(1))],
        IFACE_SCREENSHOT => vec![("version", Value::U32(2))],
        IFACE_SCREENCAST => vec![
            ("version", Value::U32(4)),
            ("AvailableSourceTypes", Value::U32(1)),
            ("AvailableCursorModes", Value::U32(2)),
        ],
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
        IFACE_SECRET => vec![("version", Value::U32(1))],
        _ => Vec::new(),
    }
}

fn queue_access(
    state: &mut PortalState,
    call: &Message,
    req: AccessRequest,
    on_grant: AccessAction,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) {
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
    let tx = state.worker_tx.clone();
    let waker = Arc::clone(&state.portal_waker);
    let settings = pending.settings.clone();
    let title = pending.title.clone();
    let worker_handle = handle.clone();
    let spawned = std::thread::Builder::new()
        .name("portal-print".into())
        .spawn(move || {
            let result = crate::print::submit(&settings, &title, document);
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
    let username = crystal_sys::auth::current_username()
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "user".into());
    let display = std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| {
            passwd.lines().find_map(|line| {
                let mut parts = line.split(':');
                let user = parts.next()?;
                if user != username {
                    return None;
                }
                let _pw = parts.next()?;
                let _uid = parts.next()?;
                let _gid = parts.next()?;
                let gecos = parts.next()?.split(',').next()?.trim();
                (!gecos.is_empty()).then(|| gecos.to_owned())
            })
        })
        .unwrap_or_else(|| username.clone());
    let home = std::env::var_os("HOME").map(PathBuf::from);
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
                let joined: Vec<&str> = list.items().iter().filter_map(Value::as_str).collect();
                if !joined.is_empty() {
                    params.push(format!("{key}={}", percent_encode_query(&joined.join(","))));
                }
            }
        }
    }
    let mut uri = format!("mailto:{}", recipients.join(","));
    if !params.is_empty() {
        uri.push('?');
        uri.push_str(&params.join("&"));
    }
    uri
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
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
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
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
    let bytes: Vec<u8> = value
        .items()
        .iter()
        .filter_map(|b| match b {
            Value::Byte(v) => Some(*v),
            _ => None,
        })
        .take_while(|&b| b != 0)
        .collect();
    if bytes.is_empty() {
        return None;
    }
    Some(crystal_sys::fs::path_from_bytes(bytes))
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

fn open_uri_target(uri: &str, force_dir: bool) -> bool {
    if uri.is_empty() {
        return false;
    }
    if let Some(path) = file_uri_to_path(uri) {
        return open_path_target(&path, force_dir);
    }
    spawn_detached("xdg-open", &[uri])
}

fn open_path_target(path: &Path, open_dir: bool) -> bool {
    if open_dir || path.is_dir() {
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        if let Some(lattice) = sibling_binary("crystal-lattice") {
            return spawn_detached(&lattice.to_string_lossy(), &[&dir.to_string_lossy()]);
        }
    }
    spawn_detached("xdg-open", &[&path.to_string_lossy()])
}

fn sibling_binary(name: &str) -> Option<PathBuf> {
    let mut path = std::env::current_exe().ok()?;
    path.set_file_name(name);
    path.exists().then_some(path)
}

fn spawn_detached(program: &str, args: &[&str]) -> bool {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match crystal_sys::process::spawn(&mut cmd) {
        Ok(mut child) => {
            // Reap the short-lived opener on a background thread so we never
            // leave zombies behind.
            let _ = std::thread::Builder::new()
                .name("portal-reaper".into())
                .spawn(move || {
                    let _ = child.wait();
                });
            true
        }
        Err(_) => false,
    }
}

/// Parses an XDG shortcut trigger (e.g. `CTRL+ALT+k`, `<Control><Shift>p`,
/// `LOGO+s`) into `(mods_mask, evdev_keycode)`.
///
/// Modifier bits match `crystal_shell_v1.register_shortcut`:
/// `1 = Shift`, `2 = Ctrl`, `4 = Alt`, `8 = Super/Logo`.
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
    Some((mods, key))
}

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

/// Samples the centre pixel of a raw capture buffer (`[w:u32, h:u32, XRGB8888...]`).
pub fn sample_center_pixel(raw: &[u8], width: u32, height: u32) -> Option<(f64, f64, f64)> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || raw.len() < 8 + w * h * 4 {
        return None;
    }
    let idx = (h / 2) * w + (w / 2);
    let offset = 8 + idx * 4;
    let pixel = u32::from_le_bytes(raw[offset..offset + 4].try_into().ok()?);
    let r = ((pixel >> 16) & 0xff) as f64 / 255.0;
    let g = ((pixel >> 8) & 0xff) as f64 / 255.0;
    let b = (pixel & 0xff) as f64 / 255.0;
    Some((r, g, b))
}

/// Encodes a raw capture buffer (`[w:u32, h:u32, XRGB8888...]`) to a PNG file.
pub fn save_screenshot_png(raw: &[u8], width: u32, height: u32) -> io::Result<PathBuf> {
    let dir = screenshot_directory();
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("screenshot-{ts}.png"));
    encode_raw_to_png(raw, width, height, &path)?;
    Ok(path)
}

fn screenshot_directory() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Pictures").join("Screenshots");
    }
    std::env::temp_dir()
}

pub fn encode_raw_to_png(raw: &[u8], width: u32, height: u32, dest: &Path) -> io::Result<()> {
    let w = width as usize;
    let h = height as usize;
    let expected = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .and_then(|n| n.checked_add(8))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "capture size overflow"))?;
    if w == 0 || h == 0 || raw.len() < expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated capture buffer",
        ));
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for chunk in raw[8..expected].chunks_exact(4) {
        let pixel = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        rgb.push(((pixel >> 16) & 0xff) as u8);
        rgb.push(((pixel >> 8) & 0xff) as u8);
        rgb.push((pixel & 0xff) as u8);
    }
    let file = std::fs::File::create(dest)?;
    let writer = io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| io::Error::other(e.to_string()))?;
    png_writer
        .write_image_data(&rgb)
        .map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn encodes_capture_to_png_and_samples_color() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&2u32.to_le_bytes());
        raw.extend_from_slice(&2u32.to_le_bytes());
        // 4 pixels of pure red (0x00FF0000)
        for _ in 0..4 {
            raw.extend_from_slice(&0x00ff_0000u32.to_le_bytes());
        }
        let (r, g, b) = sample_center_pixel(&raw, 2, 2).unwrap();
        assert!((r - 1.0).abs() < 1e-6);
        assert!(g.abs() < 1e-6);
        assert!(b.abs() < 1e-6);

        let dest = std::env::temp_dir().join("crystal-portal-test-shot.png");
        encode_raw_to_png(&raw, 2, 2, &dest).unwrap();
        let bytes = std::fs::read(&dest).unwrap();
        let _ = std::fs::remove_file(&dest);
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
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
    }
}
