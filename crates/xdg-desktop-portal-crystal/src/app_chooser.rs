//! `org.freedesktop.impl.portal.AppChooser`: application chooser dialog for
//! `xdg-desktop-portal` (`OpenURI` / `OpenFile`).
//!
//! Shows the recommended application choices sent by `xdg-desktop-portal`
//! (resolved against installed desktop entries for human-readable names),
//! supports live `UpdateChoices`, keyboard navigation and filtering, and an
//! optional "Show all apps" toggle when the user wants an application outside
//! the recommended list.

use crystal_ui::UpdateCx;
use crystal_ui::apps::{AppEntry, app_for_window};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::Size;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, EditorPointer, FieldBox, Icon, Label, TextField};

/// Maximum number of application choices accepted from a single portal call.
pub const MAX_CHOICES: usize = 64;
/// Number of visible rows in the modal list at once.
const MAX_VISIBLE: usize = 8;
/// Maximum length of the typed filter string, in bytes.
const MAX_QUERY: usize = 64;
/// Width of the app chooser card (matches the other portal modals).
const MODAL_WIDTH: f32 = 420.0;

/// Request sent from the portal D-Bus thread to open an AppChooser modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppChooserRequest {
    pub handle: String,
    pub app_id: String,
    pub choices: Vec<String>,
    pub last_choice: Option<String>,
    pub content_type: Option<String>,
    pub uri: Option<String>,
    pub filename: Option<String>,
}

/// UI messages for [`AppChooserDialog`].
#[derive(Clone, Debug, PartialEq)]
pub enum AppChooserMsg {
    Select(usize),
    ToggleAll,
    Confirm,
    Cancel,
    /// A click or drag in the filter field.
    Query(EditorPointer),
}

/// Result of handling input in [`AppChooserDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppChooserOutcome {
    Unchanged,
    Changed,
    /// The dialog closed: chosen desktop ID, or `None` if cancelled.
    Done(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AppOption {
    /// Desktop ID returned to `xdg-desktop-portal` (without `.desktop`).
    id: String,
    /// Human-readable application name.
    name: String,
    /// Secondary label (category/kind or desktop ID).
    subtitle: String,
}

/// Interactive Crystal Glass modal for `org.freedesktop.impl.portal.AppChooser`.
pub struct AppChooserDialog {
    pub handle: String,
    subtitle: String,
    recommended: Vec<AppOption>,
    all_apps: Vec<AppOption>,
    show_all: bool,
    query: TextField,
    selected: usize,
}

impl AppChooserDialog {
    /// Builds a dialog from `req`, resolving choice IDs against `installed`.
    pub fn new(req: AppChooserRequest, installed: &[AppEntry]) -> Self {
        let subtitle = format_subtitle(
            req.filename.as_deref(),
            req.uri.as_deref(),
            req.content_type.as_deref(),
        );
        let recommended = resolve_choices(&req.choices, installed);
        let all_apps = installed_options(installed);
        let show_all = recommended.is_empty() && !all_apps.is_empty();
        let query = TextField::new(String::new()).with_limit(MAX_QUERY);
        query.set_focus(true);

        let mut dialog = Self {
            handle: req.handle,
            subtitle,
            recommended,
            all_apps,
            show_all,
            query,
            selected: 0,
        };
        if let Some(last) = req.last_choice.as_deref() {
            dialog.select_id(last);
        }
        dialog
    }

    /// Replaces the recommended choices when `AppChooser.UpdateChoices` arrives.
    pub fn update_choices(&mut self, choices: &[String], installed: &[AppEntry]) {
        let current_id = self.selected_id().map(str::to_owned);
        self.recommended = resolve_choices(choices, installed);
        if self.recommended.is_empty() && !self.all_apps.is_empty() {
            self.show_all = true;
        }
        self.selected = 0;
        if let Some(id) = current_id {
            self.select_id(&id);
        }
        self.clamp_selection();
    }

    /// Pastes text (its first line) into the filter query.
    pub fn type_text(&mut self, text: &str) -> bool {
        let changed = self.query.paste(text).changed;
        if changed {
            self.selected = 0;
        }
        changed
    }

    /// Up, Down, Enter and Escape drive the list; every other key edits the
    /// filter query.
    pub fn key(&mut self, event: &KeyEvent, cx: &mut UpdateCx) -> AppChooserOutcome {
        match event.key {
            Key::Escape => AppChooserOutcome::Done(None),
            Key::Enter => self.confirm(),
            Key::Up => {
                let count = self.filtered_indices().len();
                if count == 0 {
                    return AppChooserOutcome::Unchanged;
                }
                let next = if self.selected == 0 {
                    count - 1
                } else {
                    self.selected - 1
                };
                if next != self.selected {
                    self.selected = next;
                    AppChooserOutcome::Changed
                } else {
                    AppChooserOutcome::Unchanged
                }
            }
            Key::Down => {
                let count = self.filtered_indices().len();
                if count == 0 {
                    return AppChooserOutcome::Unchanged;
                }
                let next = (self.selected + 1) % count;
                if next != self.selected {
                    self.selected = next;
                    AppChooserOutcome::Changed
                } else {
                    AppChooserOutcome::Unchanged
                }
            }
            _ => {
                let result = self.query.key(event, cx);
                if result.changed {
                    self.selected = 0;
                }
                if result.redraw {
                    AppChooserOutcome::Changed
                } else {
                    AppChooserOutcome::Unchanged
                }
            }
        }
    }

    pub fn update(&mut self, msg: AppChooserMsg) -> AppChooserOutcome {
        match msg {
            AppChooserMsg::Select(index) => {
                let visible = self.filtered_indices();
                if index >= visible.len() {
                    return AppChooserOutcome::Unchanged;
                }
                if self.selected == index {
                    return self.confirm();
                }
                self.selected = index;
                AppChooserOutcome::Changed
            }
            AppChooserMsg::ToggleAll => {
                if !self.recommended.is_empty() && !self.all_apps.is_empty() {
                    self.show_all = !self.show_all;
                    self.selected = 0;
                    AppChooserOutcome::Changed
                } else {
                    AppChooserOutcome::Unchanged
                }
            }
            AppChooserMsg::Confirm => self.confirm(),
            AppChooserMsg::Cancel => AppChooserOutcome::Done(None),
            AppChooserMsg::Query(event) => {
                if self.query.pointer(event, false) == crystal_ui::Redraw::None {
                    AppChooserOutcome::Unchanged
                } else {
                    AppChooserOutcome::Changed
                }
            }
        }
    }

    /// The card. `query` wraps [`AppChooserMsg::Query`] (a function, as
    /// the editor node needs).
    pub fn view<M: Clone>(
        &self,
        viewport: Size,
        wrap: impl Fn(AppChooserMsg) -> M,
        query: fn(EditorPointer) -> M,
    ) -> Node<M> {
        let mut rows: Vec<Node<M>> = vec![
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(IconName::Grip)
                            .with_size(20.0)
                            .with_color(ColorToken::Accent),
                    ),
                    Node::label(Label::new("Open With").with_style(TextStyle::title())),
                ])
                .with_gap(10.0)
                .with_align(Align::Center),
            )
            .fill_width(),
        ];

        if !self.subtitle.is_empty() {
            rows.push(
                Node::label(
                    Label::new(&self.subtitle)
                        .with_style(TextStyle::body())
                        .with_color(ColorToken::Text2)
                        .wrap(None),
                )
                .fill_width(),
            );
        }

        rows.push(
            FieldBox::new(self.query.node_with(query))
                .icon(IconName::MagnifyingGlass)
                .placeholder(&self.query, "Filter applications")
                .focused(true)
                .node(),
        );

        let source = self.active_list();
        let filtered = self.filtered_indices();
        if filtered.is_empty() {
            let empty_text = if self.query.with_text(str::is_empty) {
                "No applications available."
            } else {
                "No matching applications."
            };
            rows.push(
                Node::label(
                    Label::new(empty_text)
                        .with_style(TextStyle::body())
                        .with_color(ColorToken::Text2)
                        .wrap(None),
                )
                .fill_width(),
            );
        } else {
            let start = self
                .selected
                .saturating_sub(MAX_VISIBLE / 2)
                .min(filtered.len().saturating_sub(MAX_VISIBLE));
            let end = (start + MAX_VISIBLE).min(filtered.len());
            let buttons: Vec<Node<M>> = (start..end)
                .map(|filtered_pos| {
                    let option = &source[filtered[filtered_pos]];
                    let label = if option.subtitle.is_empty()
                        || option.subtitle.eq_ignore_ascii_case(&option.name)
                    {
                        option.name.clone()
                    } else {
                        format!("{} — {}", option.name, option.subtitle)
                    };
                    let button =
                        Button::new(label).on_click(wrap(AppChooserMsg::Select(filtered_pos)));
                    let button = if filtered_pos == self.selected {
                        button.primary()
                    } else {
                        button.ghost()
                    };
                    Node::button(button).fill_width()
                })
                .collect();
            rows.push(Node::column(Column::new(buttons).with_gap(4.0)).fill_width());
        }

        let mut footer = Vec::new();
        if !self.recommended.is_empty() && !self.all_apps.is_empty() {
            let toggle_label = if self.show_all {
                "Recommended"
            } else {
                "All Apps"
            };
            footer.push(Node::button(
                Button::new(toggle_label)
                    .ghost()
                    .on_click(wrap(AppChooserMsg::ToggleAll)),
            ));
        }
        footer.push(Node::button(
            Button::new("Cancel").on_click(wrap(AppChooserMsg::Cancel)),
        ));
        footer.push(Node::button(
            Button::new("Open")
                .primary()
                .disabled(filtered.is_empty())
                .on_click(wrap(AppChooserMsg::Confirm)),
        ));
        rows.push(
            Node::row(
                Row::new(footer)
                    .with_gap(10.0)
                    .with_justify(Justify::End)
                    .with_align(Align::Center),
            )
            .fill_width(),
        );

        crystal_ui::widgets::dialog_card(rows, 14.0, MODAL_WIDTH, viewport)
    }

    fn active_list(&self) -> &[AppOption] {
        if self.show_all {
            &self.all_apps
        } else {
            &self.recommended
        }
    }

    fn filtered_indices(&self) -> Vec<usize> {
        let list = self.active_list();
        let needle = self.query.with_text(|query| query.trim().to_lowercase());
        if needle.is_empty() {
            return (0..list.len()).collect();
        }
        let mut scored: Vec<(u8, usize)> = list
            .iter()
            .enumerate()
            .filter_map(|(index, app)| {
                let name = app.name.to_lowercase();
                if name.starts_with(&needle) {
                    return Some((0, index));
                }
                if name.contains(&needle) {
                    return Some((1, index));
                }
                if app.subtitle.to_lowercase().contains(&needle)
                    || app.id.to_lowercase().contains(&needle)
                {
                    return Some((2, index));
                }
                None
            })
            .collect();
        scored.sort_by_key(|&(rank, _)| rank);
        scored.into_iter().map(|(_, index)| index).collect()
    }

    fn selected_id(&self) -> Option<&str> {
        let filtered = self.filtered_indices();
        let &source_index = filtered.get(self.selected)?;
        self.active_list().get(source_index).map(|a| a.id.as_str())
    }

    fn select_id(&mut self, target: &str) {
        let target = normalize_desktop_id(target);
        if let Some(pos) = self
            .active_list()
            .iter()
            .position(|a| a.id.eq_ignore_ascii_case(target))
        {
            self.selected = pos;
        }
    }

    fn clamp_selection(&mut self) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    fn confirm(&self) -> AppChooserOutcome {
        match self.selected_id() {
            Some(id) => AppChooserOutcome::Done(Some(id.to_owned())),
            None => AppChooserOutcome::Unchanged,
        }
    }
}

fn normalize_desktop_id(id: &str) -> &str {
    id.strip_suffix(".desktop").unwrap_or(id)
}

fn resolve_choices(choices: &[String], installed: &[AppEntry]) -> Vec<AppOption> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in choices.iter().take(MAX_CHOICES) {
        let id = normalize_desktop_id(raw.trim());
        if id.is_empty() || !seen.insert(id.to_ascii_lowercase()) {
            continue;
        }
        // A choice that is not installed could not be opened: leave it out.
        let Some(entry) = app_for_window(installed, id) else {
            continue;
        };
        out.push(AppOption {
            id: id.to_owned(),
            name: entry.name.clone(),
            subtitle: entry.kind.clone(),
        });
    }
    out
}

fn installed_options(installed: &[AppEntry]) -> Vec<AppOption> {
    installed
        .iter()
        .map(|entry| AppOption {
            id: entry.id.clone(),
            name: entry.name.clone(),
            subtitle: entry.kind.clone(),
        })
        .collect()
}

fn format_subtitle(
    filename: Option<&str>,
    uri: Option<&str>,
    content_type: Option<&str>,
) -> String {
    if let Some(name) = filename.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("Choose an application to open “{}”.", clip(name));
    }
    if let Some(uri) = uri.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("Choose an application to open {}.", clip(uri));
    }
    if let Some(mime) = content_type.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("Choose an application for {mime}.");
    }
    "Choose an application.".into()
}

/// At most 64 characters of `text`, an ellipsis marking a cut.
fn clip(text: &str) -> String {
    const MAX: usize = 64;
    if text.chars().count() <= MAX {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(MAX - 1).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_ui::event::Modifiers;

    fn sample_apps() -> Vec<AppEntry> {
        vec![
            AppEntry {
                id: "crystal.opal".into(),
                name: "Opal".into(),
                kind: "Image Viewer".into(),
                command: vec!["crystal-opal".into()],
                icon: None,
                terminal: false,
                working_dir: None,
            },
            AppEntry {
                id: "org.mozilla.firefox".into(),
                name: "Firefox".into(),
                kind: "Web Browser".into(),
                command: vec!["firefox".into()],
                icon: None,
                terminal: false,
                working_dir: None,
            },
            AppEntry {
                id: "crystal.beryl".into(),
                name: "Beryl".into(),
                kind: "Notes".into(),
                command: vec!["crystal-beryl".into()],
                icon: None,
                terminal: false,
                working_dir: None,
            },
        ]
    }

    fn cx() -> UpdateCx {
        UpdateCx::detached(crystal_ui::SurfaceId::PRIMARY)
    }

    fn key_event(key: Key, text: Option<char>) -> KeyEvent {
        KeyEvent {
            code: 0,
            key,
            text,
            modifiers: Modifiers::default(),
            pressed: true,
            mapped: text,
            shortcut: None,
        }
    }

    #[test]
    fn preselects_last_choice_and_confirms_on_enter() {
        let apps = sample_apps();
        let req = AppChooserRequest {
            handle: "/org/freedesktop/portal/desktop/request/1/a".into(),
            app_id: "org.example.App".into(),
            choices: vec!["crystal.opal".into(), "org.mozilla.firefox".into()],
            last_choice: Some("org.mozilla.firefox".into()),
            content_type: Some("image/png".into()),
            uri: None,
            filename: Some("photo.png".into()),
        };
        let mut dialog = AppChooserDialog::new(req, &apps);
        assert_eq!(
            dialog.subtitle,
            "Choose an application to open “photo.png”."
        );
        assert_eq!(
            dialog.key(&key_event(Key::Enter, None), &mut cx()),
            AppChooserOutcome::Done(Some("org.mozilla.firefox".into()))
        );
    }

    #[test]
    fn filters_by_typing_and_supports_all_apps_toggle() {
        let apps = sample_apps();
        let req = AppChooserRequest {
            handle: "/h".into(),
            app_id: String::new(),
            choices: vec!["crystal.opal".into()],
            last_choice: None,
            content_type: None,
            uri: Some("https://example.com".into()),
            filename: None,
        };
        let mut dialog = AppChooserDialog::new(req, &apps);
        assert_eq!(
            dialog.update(AppChooserMsg::ToggleAll),
            AppChooserOutcome::Changed
        );
        assert_eq!(
            dialog.key(&key_event(Key::Raw(48), Some('b')), &mut cx()),
            AppChooserOutcome::Changed
        );
        assert_eq!(
            dialog.update(AppChooserMsg::Confirm),
            AppChooserOutcome::Done(Some("crystal.beryl".into()))
        );
    }

    #[test]
    fn update_choices_preserves_selection_when_still_present() {
        let apps = sample_apps();
        let req = AppChooserRequest {
            handle: "/h".into(),
            app_id: String::new(),
            choices: vec!["crystal.opal".into(), "org.mozilla.firefox".into()],
            last_choice: Some("org.mozilla.firefox".into()),
            content_type: None,
            uri: None,
            filename: None,
        };
        let mut dialog = AppChooserDialog::new(req, &apps);
        dialog.update_choices(
            &["crystal.beryl".into(), "org.mozilla.firefox".into()],
            &apps,
        );
        assert_eq!(
            dialog.update(AppChooserMsg::Confirm),
            AppChooserOutcome::Done(Some("org.mozilla.firefox".into()))
        );
    }

    #[test]
    fn lists_only_installed_choices_and_clips_names() {
        let apps = sample_apps();
        let long = format!("{}.png", "x".repeat(200));
        let req = AppChooserRequest {
            handle: "/h".into(),
            app_id: String::new(),
            choices: vec!["org.example.Missing".into(), "crystal.opal".into()],
            last_choice: None,
            content_type: None,
            uri: None,
            filename: Some(long),
        };
        let mut dialog = AppChooserDialog::new(req, &apps);
        assert!(dialog.subtitle.chars().count() < 100);
        assert!(dialog.subtitle.contains('…'));
        assert_eq!(
            dialog.update(AppChooserMsg::Confirm),
            AppChooserOutcome::Done(Some("crystal.opal".into()))
        );
    }

    #[test]
    fn escape_cancels_dialog() {
        let apps = sample_apps();
        let req = AppChooserRequest {
            handle: "/h".into(),
            app_id: String::new(),
            choices: vec!["crystal.opal".into()],
            last_choice: None,
            content_type: None,
            uri: None,
            filename: None,
        };
        let mut dialog = AppChooserDialog::new(req, &apps);
        assert_eq!(
            dialog.key(&key_event(Key::Escape, None), &mut cx()),
            AppChooserOutcome::Done(None)
        );
    }
}
