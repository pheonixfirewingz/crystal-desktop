//! Notifications (`plan/ui_design_spec.md`, "Notifications"): one banner at
//! the top centre and the notification centre.
//!
//! A notification is an entry in a bounded list (app, title, body, arrival
//! time, and what its sender offers: actions, an inline reply, a picture,
//! progress, urgency). The banner shows the newest one on a single surface:
//! a new one replaces it, so a burst costs one surface and one rebuild. Its
//! only timer is the banner deadline; hovering clears it, and critical ones
//! have none. The centre exists only while open, and its relative times are
//! fixed when it opens. The list is saved on change, text only, so it
//! survives a shell restart.

use crate::apps::AppEntry;
use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_ui::a11y::{Role, Semantics};
use crystal_ui::dbus::Urgency;
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    CardStyle, IconButton, Label, NotificationContent, NotificationFooter, Thumbnail, empty_state,
    notification_card_with, notification_stack,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Banner width (phones: the screen less 8px each side).
pub const BANNER_WIDTH: u32 = 380;
/// Centre width (phones: as the banner).
pub const CENTRE_WIDTH: u32 = 420;
/// Gap above the banner and the centre.
pub const TOP: i32 = 10;
/// Phones: gap above the banner, beside both, and above the centre.
pub const COMPACT_SIDE: i32 = 8;
pub const COMPACT_CENTRE_TOP: i32 = 40;
/// Notifications kept (text only); the oldest are dropped.
pub const MAX_HISTORY: usize = 50;
/// Id of the invalid-configuration notification.
pub const CONFIG_ERROR: u32 = u32::MAX;
/// Id of the low-battery warning notification.
pub const LOW_BATTERY: u32 = u32::MAX - 1;
/// Ids of the notifications passed by `crystal-comp --notification`
/// (goldens), counting down for at most [`MAX_HISTORY`].
pub const STARTUP_FIRST: u32 = u32::MAX - 2;
/// Id of the "Thunderbolt device waiting for approval" notification (below
/// the goldens' startup notifications).
pub const THUNDERBOLT: u32 = u32::MAX - 64;
/// Id of the "an app asked for the location" notification.
pub const LOCATION_ASKED: u32 = u32::MAX - 65;
/// Ids of the timer's and the alarm's notifications.
pub const TIMER_DONE: u32 = u32::MAX - 66;
pub const ALARM: u32 = u32::MAX - 67;
/// Ids of the "app quit unexpectedly" notifications: one per app, and the
/// oldest is reused once all are taken.
pub const CRASH_FIRST: u32 = u32::MAX - 127;
pub const CRASH_COUNT: u32 = 32;
/// Upward swipe that dismisses the banner.
pub const SWIPE_DISMISS: f32 = 24.0;
/// The banner drops from this far above while it enters and lifts this far
/// while it leaves.
pub const BANNER_DROP: f32 = 24.0;
pub const BANNER_LIFT: f32 = 30.0;
/// The centre slides down from this far above while it opens.
pub const CENTRE_DROP: f32 = 10.0;
/// Space below the centre (`max-height: calc(100% - 84px)`).
const CENTRE_RESERVE: f32 = 84.0;
const COMPACT_CENTRE_RESERVE: f32 = 120.0;
/// Height of the centre above its list: padding, date, clock, the title
/// row with the clear button, gaps.
const CENTRE_HEADER: f32 = 140.0;

const MAX_APP: usize = 64;
const MAX_TITLE: usize = 200;
const MAX_BODY: usize = 600;
/// Action buttons shown on a card; the rest are dropped.
pub const MAX_BUTTONS: usize = 3;
/// Longest inline reply typed.
pub const MAX_REPLY: usize = 500;
/// Only the newest this many notifications keep their picture.
pub const MAX_IMAGES: usize = 8;
/// Ids of notifications restored from the saved history, below the
/// portal's (`0x8000_0000`) and above anything D-Bus hands out in practice.
pub const RESTORED_FIRST: u32 = 0x7000_0000;

/// Where a notification came from, and so where its answers go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// Posted by the shell itself.
    #[default]
    Shell,
    /// `org.freedesktop.Notifications`: answers are D-Bus signals.
    Bus,
    /// The portal's `AddNotification` (app id and its notification id).
    Portal { app_id: String, id: String },
    /// Restored from the saved history; its sender is gone.
    Restored,
}

/// What the sender offers beyond text.
#[derive(Clone, Debug, Default)]
pub struct Rich {
    pub origin: Origin,
    /// `(key, label)` buttons, at most [`MAX_BUTTONS`].
    pub actions: Vec<(String, String)>,
    /// The action a click on the card invokes (`default`, or the portal's
    /// `default-action`).
    pub default_action: Option<String>,
    /// The inline reply's placeholder when the sender takes replies.
    pub reply: Option<String>,
    pub image: Option<Arc<Thumbnail>>,
    pub urgency: Urgency,
    pub progress: Option<u8>,
    /// Stays after an action.
    pub resident: bool,
    /// Gone once its banner leaves.
    pub transient: bool,
}

impl Rich {
    /// From a D-Bus `Notify`.
    pub fn from_bus(incoming: &mut crystal_ui::dbus::IncomingNotification) -> Self {
        let mut actions = Vec::new();
        let mut default_action = None;
        let mut reply = None;
        for (key, label) in std::mem::take(&mut incoming.actions) {
            match key.as_str() {
                "default" => default_action = Some(key),
                "inline-reply" => {
                    reply = Some(if incoming.reply_placeholder.is_empty() {
                        if label.is_empty() {
                            "Reply".to_owned()
                        } else {
                            label
                        }
                    } else {
                        incoming.reply_placeholder.clone()
                    });
                }
                _ if actions.len() < MAX_BUTTONS && !label.trim().is_empty() => {
                    actions.push((key, truncated(&label, 24)));
                }
                _ => {}
            }
        }
        Self {
            origin: Origin::Bus,
            actions,
            default_action,
            reply,
            image: incoming.image.take(),
            urgency: incoming.urgency,
            progress: incoming.progress,
            resident: incoming.resident,
            transient: incoming.transient,
        }
    }

    pub fn critical(&self) -> bool {
        self.urgency == Urgency::Critical
    }
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u32,
    /// Grouping and glyph key: the app's id, or the lower-cased app name.
    pub app: String,
    /// Shown name: the app's name, or the sender's app name.
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub at: Instant,
    pub rich: Rich,
}

impl PartialEq for Notification {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.app == other.app
            && self.app_name == other.app_name
            && self.summary == other.summary
            && self.body == other.body
            && self.at == other.at
            && self.rich.origin == other.rich.origin
    }
}

/// The banner: which notification, and its deadline (`None` while hovered
/// or leaving).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Banner {
    pub id: u32,
    pub deadline: Option<Instant>,
    pub hovered: bool,
    pub leaving: bool,
}

/// Active tab in the notification centre.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CentreTab {
    #[default]
    Notifications,
    Today,
}

/// History, unread count, banner, and the centre's view state.
#[derive(Debug)]
pub struct Notifications {
    /// Newest first, at most [`MAX_HISTORY`].
    pub list: VecDeque<Notification>,
    pub unread: u32,
    pub banner: Option<Banner>,
    /// Apps whose group is expanded in the centre.
    pub expanded: Vec<String>,
    /// The centre card under the pointer (it shows its ✕).
    pub hovered: Option<u32>,
    /// When the centre last opened: relative times are measured from here.
    pub opened_at: Instant,
    /// The centre's date line, read when it opens and on the minute.
    pub date: String,
    /// The notification being replied to and the text typed so far.
    pub replying: Option<(u32, String)>,
    /// Active tab in the centre (notifications or Today).
    pub tab: CentreTab,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            list: VecDeque::with_capacity(MAX_HISTORY),
            unread: 0,
            banner: None,
            expanded: Vec::new(),
            hovered: None,
            opened_at: Instant::now(),
            date: String::new(),
            replying: None,
            tab: CentreTab::Notifications,
        }
    }
}

fn truncated(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

/// The grouping key and shown name for a sender's `app_name`: a
/// discovered app's id and name when the id, name, or executable matches.
pub fn resolve_app(apps: &[AppEntry], app_name: &str) -> (String, String) {
    let name = app_name.trim();
    if name.is_empty() {
        return ("system".into(), "Crystal".into());
    }
    let matches = |app: &&AppEntry| {
        app.id.eq_ignore_ascii_case(name)
            || app.name.eq_ignore_ascii_case(name)
            || app.command.first().is_some_and(|command| {
                std::path::Path::new(command)
                    .file_name()
                    .is_some_and(|file| file.eq_ignore_ascii_case(name))
            })
    };
    match apps.iter().find(matches) {
        Some(app) => (app.id.clone(), app.name.clone()),
        None => (
            truncated(&name.to_lowercase(), MAX_APP),
            truncated(name, MAX_APP),
        ),
    }
}

pub fn is_crash(id: u32) -> bool {
    (CRASH_FIRST..CRASH_FIRST + CRASH_COUNT).contains(&id)
}

/// The id for a crash notification of `app`: its current one, a free one,
/// or the oldest.
pub fn crash_id(notifications: &Notifications, app: &str) -> u32 {
    let crashes = || notifications.list.iter().filter(|n| is_crash(n.id));
    if let Some(existing) = crashes().find(|n| n.app == app) {
        return existing.id;
    }
    (CRASH_FIRST..CRASH_FIRST + CRASH_COUNT)
        .find(|id| crashes().all(|n| n.id != *id))
        .or_else(|| crashes().next_back().map(|n| n.id))
        .unwrap_or(CRASH_FIRST)
}

/// Every name the D-Bus filter must drop for the muted `entries`: each
/// entry, plus a matching app's id, name, and executable.
pub fn muted_names(apps: &[AppEntry], entries: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for entry in entries {
        names.push(entry.clone());
        for app in apps.iter().filter(|app| {
            app.id.eq_ignore_ascii_case(entry) || app.name.eq_ignore_ascii_case(entry)
        }) {
            names.push(app.id.clone());
            names.push(app.name.clone());
            if let Some(file) = app
                .command
                .first()
                .and_then(|command| std::path::Path::new(command).file_name())
            {
                names.push(file.to_string_lossy().into_owned());
            }
        }
    }
    names
}

/// Notifications passed by `crystal-comp --notification` (goldens), oldest
/// first, as Crystal system notifications.
pub fn startup_notifications() -> Vec<Notification> {
    let now = Instant::now();
    std::env::var("CRYSTAL_STARTUP_NOTIFICATIONS")
        .ok()
        .map(|value| {
            value
                .split('\u{1f}')
                .filter(|summary| !summary.is_empty())
                .take(MAX_HISTORY)
                .enumerate()
                .map(|(index, summary)| Notification {
                    id: STARTUP_FIRST - index as u32,
                    app: "system".into(),
                    app_name: "Crystal".into(),
                    summary: summary.to_owned(),
                    body: "Crystal system notification".into(),
                    at: now,
                    rich: Rich::default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `now`, `5 min ago`, `2 h ago`.
pub fn ago(elapsed: Duration) -> String {
    crystal_config::calendar::relative_time(elapsed.as_secs())
}

impl Notifications {
    pub fn get(&self, id: u32) -> Option<&Notification> {
        self.list.iter().find(|notification| notification.id == id)
    }

    /// Adds `notification` as the newest (counting it as unread when
    /// `unread`), or updates the one with its id in place. Returns whether
    /// it was new.
    pub fn push(&mut self, mut notification: Notification, unread: bool) -> bool {
        notification.summary = truncated(&notification.summary, MAX_TITLE);
        notification.body = truncated(&notification.body, MAX_BODY);
        if let Some(existing) = self
            .list
            .iter_mut()
            .find(|existing| existing.id == notification.id)
        {
            existing.summary = notification.summary;
            existing.body = notification.body;
            existing.rich = notification.rich;
            self.trim_images();
            return false;
        }
        if self.list.len() == MAX_HISTORY {
            self.list.pop_back();
        }
        self.list.push_front(notification);
        self.unread = (self.unread + u32::from(unread)).min(self.list.len() as u32);
        self.trim_images();
        true
    }

    /// Drops pictures beyond the newest [`MAX_IMAGES`] (memory).
    fn trim_images(&mut self) {
        for notification in self.list.iter_mut().skip(MAX_IMAGES) {
            notification.rich.image = None;
        }
    }

    /// Whether `id` is being replied to.
    pub fn replying_to(&self, id: u32) -> Option<&str> {
        self.replying
            .as_ref()
            .filter(|(other, _)| *other == id)
            .map(|(_, text)| text.as_str())
    }

    /// Removes one notification. The banner showing it leaves.
    pub fn remove(&mut self, id: u32) -> Option<Notification> {
        let index = self.list.iter().position(|item| item.id == id)?;
        let removed = self.list.remove(index);
        self.unread = self.unread.min(self.list.len() as u32);
        self.prune();
        removed
    }

    pub fn clear(&mut self) {
        self.list.clear();
        self.unread = 0;
        self.prune();
    }

    /// Forgets expanded groups and hover for notifications that are gone.
    fn prune(&mut self) {
        let list = &self.list;
        self.expanded
            .retain(|app| list.iter().any(|notification| &notification.app == app));
        if self.hovered.is_some_and(|id| self.get(id).is_none()) {
            self.hovered = None;
        }
        if self
            .replying
            .as_ref()
            .is_some_and(|(id, _)| self.get(*id).is_none())
        {
            self.replying = None;
        }
    }

    pub fn toggle_expanded(&mut self, app: &str, expanded: bool) {
        self.expanded.retain(|other| other != app);
        if expanded && self.list.iter().any(|notification| notification.app == app) {
            self.expanded.push(app.to_owned());
        }
    }

    /// Groups by app, newest first, ordered by each group's newest.
    pub fn groups(&self) -> Vec<Vec<&Notification>> {
        let mut groups: Vec<Vec<&Notification>> = Vec::new();
        for notification in &self.list {
            match groups
                .iter_mut()
                .find(|group| group[0].app == notification.app)
            {
                Some(group) => group.push(notification),
                None => groups.push(vec![notification]),
            }
        }
        groups
    }

    /// Whether the banner should leave now.
    pub fn banner_due(&self, now: Instant) -> bool {
        self.banner
            .and_then(|banner| banner.deadline)
            .is_some_and(|deadline| now >= deadline)
    }
}

/// Banner and centre widths for an output of `width`.
/// The centre's header height: [`CENTRE_HEADER`] plus what large text
/// adds to the date and the title (the clock keeps its size). On the
/// desktop the centre widens so the title stays on one line; on a phone
/// it wraps to two.
fn centre_header(compact: bool) -> f32 {
    let grow = if compact { 110.0 } else { 50.0 };
    CENTRE_HEADER + (crystal_ui::text::view_text_scale() - 1.0).max(0.0) * grow
}

/// The inset of the clear buttons from the list's right edge, matching a
/// card's padding.
const GROUP_EDGE: f32 = 12.0;

/// A round ✕ that clears notifications (`label` is what a screen reader
/// says).
fn clear_button(label: &str, msg: Msg) -> Node<Msg> {
    Node::icon_button(
        IconButton::new(IconName::Xmark, label)
            .surface()
            .round()
            .with_size(26.0)
            .with_icon_size(11.0)
            .on_click(msg),
    )
}

/// The centre's date. Pressing it shows Today (the calendar, timer, and
/// alarm) and pressing it again goes back to the notifications.
fn date_button(date: &str, tab: CentreTab) -> Node<Msg> {
    let (next, label) = match tab {
        CentreTab::Notifications => (CentreTab::Today, format!("{date}, show today")),
        CentreTab::Today => (
            CentreTab::Notifications,
            format!("{date}, show notifications"),
        ),
    };
    Node::panel_box(
        PanelBox::new(Node::label(
            Label::new(date)
                .with_style(TextStyle::body().with_weight(FontWeight::Medium))
                .with_color(if tab == CentreTab::Today {
                    ColorToken::Accent
                } else {
                    ColorToken::Text2
                }),
        ))
        .pressable(PressStyle::Hover)
        .with_radii(Radii::uniform(8.0))
        .with_padding(Insets::xy(8.0, 4.0)),
    )
    .on_click(Msg::CentreTab(next))
    .semantics(Semantics::role(Role::Button).with_label(label))
}

pub fn widths(width: u32, compact: bool) -> (u32, u32) {
    if compact {
        let width = width.saturating_sub(COMPACT_SIDE as u32 * 2).max(1);
        (width, width)
    } else {
        (BANNER_WIDTH, CENTRE_WIDTH)
    }
}

fn outer(content: Node<Msg>, overhang: f32) -> Node<Msg> {
    Column::new(vec![content])
        .with_padding(Insets::new(
            SHADOW_TOP as f32 - overhang,
            SHADOW_SIDE as f32 - overhang,
            SHADOW_BOTTOM as f32,
            SHADOW_SIDE as f32 - overhang,
        ))
        .node()
}

fn content<'a>(notification: &'a Notification, when: &'a str) -> NotificationContent<'a> {
    let (glyph, color) = app_glyph(&notification.app);
    NotificationContent {
        image: notification.rich.image.as_ref(),
        progress: notification.rich.progress,
        critical: notification.rich.critical(),
        ..NotificationContent::text(
            glyph,
            color,
            &notification.app_name,
            when,
            &notification.summary,
            &notification.body,
        )
    }
}

/// The card's buttons (actions, then Reply), or its reply line.
fn footer(state: &Notifications, notification: &Notification) -> Option<NotificationFooter<Msg>> {
    let id = notification.id;
    if let Some(typed) = state.replying_to(id) {
        return Some(NotificationFooter {
            actions: Vec::new(),
            reply: Some((
                typed.to_owned(),
                notification.rich.reply.clone().unwrap_or_default(),
                Msg::ReplySend,
            )),
        });
    }
    let mut actions: Vec<(String, Msg)> = notification
        .rich
        .actions
        .iter()
        .enumerate()
        .map(|(index, (_, label))| (label.clone(), Msg::NotificationAction(id, index)))
        .collect();
    if notification.rich.reply.is_some() {
        actions.push(("Reply".to_owned(), Msg::ReplyStart(id)));
    }
    (!actions.is_empty()).then_some(NotificationFooter {
        actions,
        reply: None,
    })
}

/// The lock screen's notification lines for Refract's choice: `off`
/// (none), `count` ("3 notifications"), or `previews` (the newest three as
/// "App: Title").
pub fn lock_lines(list: &VecDeque<Notification>, mode: &str) -> String {
    match (mode, list.len()) {
        ("off", _) | (_, 0) => String::new(),
        ("previews", _) => list
            .iter()
            .take(3)
            .map(|n| format!("{}: {}", n.app_name, truncated(&n.summary, 60)))
            .collect::<Vec<_>>()
            .join("\n"),
        (_, 1) => "1 notification".to_owned(),
        (_, count) => format!("{count} notifications"),
    }
}

/// One saved notification (`$XDG_STATE_HOME/crystal/notifications.json`).
fn history_path() -> Option<PathBuf> {
    Some(crystal_sys::dirs::state_home()?.join("crystal/notifications.json"))
}

/// Whether a notification belongs in the saved history: those from apps.
/// The shell's own (battery, configuration, crashes) are posted again when
/// still true.
fn kept(notification: &Notification) -> bool {
    !notification.rich.transient && notification.rich.origin != Origin::Shell
}

/// The history as JSON: app, names, text, urgency, and wall-clock time.
pub fn history_json(list: &VecDeque<Notification>) -> String {
    let now_wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let now = Instant::now();
    let items: Vec<serde_json::Value> = list
        .iter()
        .filter(|n| kept(n))
        .map(|n| {
            let at = now_wall.saturating_sub(now.saturating_duration_since(n.at).as_secs());
            serde_json::json!({
                "app": n.app,
                "app_name": n.app_name,
                "summary": n.summary,
                "body": n.body,
                "at": at,
                "critical": n.rich.critical(),
            })
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

/// Reads history JSON back, newest first, with fresh ids from
/// [`RESTORED_FIRST`] and no actions (their senders are gone).
pub fn parse_history(text: &str) -> Vec<Notification> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(text)
    else {
        return Vec::new();
    };
    let now_wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let now = Instant::now();
    items
        .iter()
        .take(MAX_HISTORY)
        .enumerate()
        .filter_map(|(index, item)| {
            let text = |key: &str| item.get(key)?.as_str().map(str::to_owned);
            let age = now_wall.saturating_sub(item.get("at")?.as_u64()?);
            Some(Notification {
                id: RESTORED_FIRST + index as u32,
                app: truncated(&text("app")?, MAX_APP),
                app_name: truncated(&text("app_name")?, MAX_APP),
                summary: truncated(&text("summary")?, MAX_TITLE),
                body: truncated(&text("body")?, MAX_BODY),
                at: now.checked_sub(Duration::from_secs(age)).unwrap_or(now),
                rich: Rich {
                    origin: Origin::Restored,
                    urgency: if item.get("critical").and_then(serde_json::Value::as_bool)
                        == Some(true)
                    {
                        Urgency::Critical
                    } else {
                        Urgency::Normal
                    },
                    ..Rich::default()
                },
            })
        })
        .collect()
}

/// The saved history, or nothing.
pub fn load_history() -> Vec<Notification> {
    history_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| parse_history(&text))
        .unwrap_or_default()
}

/// Saves the history when it differs from `last` (the text last written).
pub fn save_history(list: &VecDeque<Notification>, last: &mut Option<String>) {
    let json = history_json(list);
    if last.as_deref() == Some(json.as_str()) {
        return;
    }
    let Some(path) = history_path() else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&tmp, &json))
        .and_then(|()| std::fs::rename(&tmp, &path));
    match written {
        Ok(()) => *last = Some(json),
        Err(error) => eprintln!("crystal-shell: cannot save notifications: {error}"),
    }
}

/// The banner surface: the card in the surface's shadow margin, with the
/// ✕ overhanging into it while hovered.
pub fn banner_view(shell: &Shell) -> Node<Msg> {
    let state = &shell.notifications;
    let Some((banner, notification)) = state
        .banner
        .and_then(|banner| Some((banner, state.get(banner.id)?)))
    else {
        return Node::column(Vec::new());
    };
    let card = notification_card_with(
        &content(notification, "now"),
        CardStyle::Banner,
        Msg::BannerOpen,
        Some(Msg::BannerSwipe),
        banner.hovered.then_some(Msg::BannerDismiss),
        footer(state, notification),
    )
    .on_hover(Msg::BannerHover(true), Msg::BannerHover(false))
    .key("banner");
    outer(card, crystal_ui::widgets::notification::CLOSE_OVERHANG)
}

fn centre_card(shell: &Shell, notification: &Notification, open: Msg) -> Node<Msg> {
    let state = &shell.notifications;
    let when = ago(state.opened_at.saturating_duration_since(notification.at));
    let id = notification.id;
    notification_card_with(
        &content(notification, &when),
        CardStyle::Centre,
        open,
        None,
        (state.hovered == Some(id)).then_some(Msg::CardDismiss(id)),
        footer(state, notification),
    )
    .on_hover(Msg::CardHover(id), Msg::CardUnhover(id))
    .key(format!("card-{id}"))
}

fn group_view(shell: &Shell, group: &[&Notification]) -> Node<Msg> {
    let newest = group[0];
    let app = &newest.app;
    if group.len() == 1 {
        return centre_card(shell, newest, Msg::CardOpen(newest.id));
    }
    let caption = |text: String| {
        Label::new(text)
            .with_style(TextStyle::caption())
            .secondary()
    };
    if shell.notifications.expanded.contains(app) {
        let mut rows = vec![
            Row::new(vec![
                Node::label(
                    Label::new(&newest.app_name)
                        .with_style(
                            TextStyle::small()
                                .with_weight(FontWeight::Semibold)
                                .with_ellipsis(true),
                        )
                        .secondary(),
                )
                .grow(1.0),
                Node::icon_button(
                    IconButton::new(IconName::ChevronUp, "Show less")
                        .with_size(26.0)
                        .with_icon_size(11.0)
                        .on_click(Msg::Collapse(app.clone())),
                ),
                clear_button(
                    &format!("Clear {}", newest.app_name),
                    Msg::ClearApp(app.clone()),
                ),
            ])
            .with_gap(4.0)
            .with_align(Align::Center)
            .with_padding(Insets::xy(GROUP_EDGE, 0.0))
            .node()
            .key(format!("head-{app}")),
        ];
        rows.extend(
            group.iter().map(|notification| {
                centre_card(shell, notification, Msg::CardOpen(notification.id))
            }),
        );
        return Column::new(rows).with_gap(6.0).node().fill_width();
    }
    let more = group.len() - 1;
    Column::new(vec![
        notification_stack(centre_card(shell, newest, Msg::Expand(app.clone())), more),
        Row::new(vec![
            Node::label(caption(format!("{more} more from {}", newest.app_name))),
            clear_button(
                &format!("Clear {}", newest.app_name),
                Msg::ClearApp(app.clone()),
            ),
        ])
        .with_gap(6.0)
        .with_justify(Justify::End)
        .with_align(Align::Center)
        .with_padding(Insets::xy(GROUP_EDGE, 0.0))
        .node()
        .fill_width(),
    ])
    .with_gap(2.0)
    .node()
    .fill_width()
    .key(format!("stack-{app}"))
}

/// The notification centre: date (which opens Today) over the clock, a round
/// clear-all button, and the grouped list (or the empty state).
pub fn centre_view(shell: &Shell) -> Node<Msg> {
    let state = &shell.notifications;
    // The date sits above the time, as on the lock screen.
    let header = Column::new(vec![
        date_button(&state.date, state.tab),
        Node::label(
            Label::new(&shell.status.clock)
                .with_style(TextStyle::clock().with_tabular(true).with_line_height(1.0)),
        ),
    ])
    .with_gap(2.0)
    .with_align(Align::Center)
    .with_padding(Insets::new(4.0, 0.0, 6.0, 0.0))
    .node()
    .fill_width();
    let list = if state.list.is_empty() {
        empty_state(IconName::Bell, "No notifications")
    } else {
        let groups = state
            .groups()
            .iter()
            .map(|group| group_view(shell, group))
            .collect();
        Column::new(groups)
            .with_gap(10.0)
            .with_padding(Insets::new(0.0, 0.0, 4.0, 0.0))
            .node()
            .fill_width()
    };
    let reserve = if shell.compact() {
        COMPACT_CENTRE_RESERVE
    } else {
        CENTRE_RESERVE
    };
    let mut list = Node::scroll(Scroll::vertical(list))
        .fill_width()
        .key("list");
    list.layout.max_height =
        Some((shell.output.1 as f32 - reserve - centre_header(shell.compact()) - 40.0).max(120.0));
    // Like iOS: no tabs or text buttons. Under the clock, the centre's
    // name on the left and one round ✕ on the right that clears
    // everything; each group's own ✕ sits under it on the same edge, like
    // a tree.
    let notifications_tab = state.tab == CentreTab::Notifications;
    let mut title = vec![
        Node::label(
            // Two lines rather than cut off at large text sizes.
            Label::new("Notification Centre")
                .with_style(TextStyle::heading().with_ellipsis(true))
                .wrap(Some(2)),
        )
        .grow(1.0),
    ];
    if notifications_tab && !state.list.is_empty() {
        title.push(Node::icon_button(
            IconButton::new(IconName::Xmark, "Clear all notifications")
                .surface()
                .round()
                .with_size(32.0)
                .with_icon_size(13.0)
                .on_click(Msg::ClearAll),
        ));
    }
    let mut title = Row::new(title)
        .with_gap(6.0)
        .with_align(Align::Center)
        .with_padding(Insets::new(0.0, GROUP_EDGE - 3.0, 0.0, 4.0))
        .node()
        .fill_width();
    // The same height with or without the ✕, so the list does not move.
    title.layout.min_height = 32.0 * crystal_ui::text::control_scale();
    let mut rows = vec![header, title];

    if !notifications_tab {
        let mut today = Node::scroll(Scroll::vertical(crate::calendar::today_view(shell)))
            .fill_width()
            .key("today");
        today.layout.max_height = Some(
            (shell.output.1 as f32 - reserve - centre_header(shell.compact()) - 40.0).max(160.0),
        );
        rows.extend(shell.media_card());
        rows.push(today);
    } else {
        rows.extend(shell.media_card());
        rows.push(list);
    }
    let panel = Node::panel_box(
        PanelBox::new(Column::new(rows).with_gap(12.0).node())
            .with_radii(Radii::uniform(26.0))
            .with_padding(Insets::new(18.0, 14.0, 14.0, 14.0))
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_shimmer(shell.popover_shimmer(crate::Panel::Centre)),
    )
    .fill_width();
    outer(panel, 0.0)
}
