//! Notepad++-style view tree for Beryl: toolbar, multi-document tab bar,
//! collapsible notes sidebar, inline find & replace bar, line-numbered editor,
//! status bar, and modal overlays.

use crate::library::{
    NoteEntry, filename, format_bytes, format_date, format_relative_time, now_unix_secs, short_dir,
};
use crate::{Beryl, FindState, FocusTarget, Message, Overlay, Tab};
use crystal_ui::ViewCx;
use crystal_ui::geom::{Insets, Point, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, PanelBox, PressStyle, Row, Scroll, Stack};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Button, Chip, Dialog, Divider, EditorPointer, Icon, IconButton, Label, Prompt, TabItem, Tabs,
    TextArea, empty_state,
};

const SIDEBAR_WIDTH: f32 = 228.0;

pub fn editor_node(editor: &TextArea, target: FocusTarget) -> Node<Message> {
    match target {
        FocusTarget::Editor => editor.scrolling_node(
            |p: Point| Message::EditorPointer(EditorPointer::Press(p)),
            |p: Point| Message::EditorPointer(EditorPointer::Drag(p)),
            Message::EditorPointer(EditorPointer::Scroll(-3)),
            Message::EditorPointer(EditorPointer::Scroll(3)),
            |f: f32| Message::EditorPointer(EditorPointer::ScrollTo(f)),
        ),
        FocusTarget::SidebarFilter => editor.node(
            |p: Point| Message::FilterPointer(EditorPointer::Press(p)),
            |p: Point| Message::FilterPointer(EditorPointer::Drag(p)),
            Message::Noop,
            Message::Noop,
        ),
        FocusTarget::FindQuery => editor.node(
            |p: Point| Message::FindQueryPointer(EditorPointer::Press(p)),
            |p: Point| Message::FindQueryPointer(EditorPointer::Drag(p)),
            Message::Noop,
            Message::Noop,
        ),
        FocusTarget::FindReplace => editor.node(
            |p: Point| Message::FindReplacePointer(EditorPointer::Press(p)),
            |p: Point| Message::FindReplacePointer(EditorPointer::Drag(p)),
            Message::Noop,
            Message::Noop,
        ),
        FocusTarget::PromptField => editor.node(
            |p: Point| Message::PromptPointer(EditorPointer::Press(p)),
            |p: Point| Message::PromptPointer(EditorPointer::Drag(p)),
            Message::Noop,
            Message::Noop,
        ),
    }
}

fn input_box(
    field: &TextArea,
    target: FocusTarget,
    active: bool,
    placeholder: &str,
) -> Node<Message> {
    let empty = field.with_text(str::is_empty);
    let inner = editor_node(field, target)
        .glass(WidgetGlass::None)
        .fill_width()
        .fill_height();
    let content = if empty && !placeholder.is_empty() {
        Node::stack(
            Stack::new(vec![
                Node::label(
                    Label::new(placeholder)
                        .with_color(ColorToken::Text3)
                        .with_style(TextStyle::body().with_size(13.0))
                        .ellipsis(true),
                )
                .padding(Insets::xy(8.0, 7.0))
                .fill_width(),
                inner,
            ])
            .with_align(Align::Stretch, Align::Stretch),
        )
        .fill_width()
        .fill_height()
    } else {
        inner
    };
    Node::panel_box(
        PanelBox::new(content)
            .with_background(ColorToken::Window2)
            .with_border(if active {
                ColorToken::Accent
            } else {
                ColorToken::Edge
            })
            .with_radii(Radii::uniform(8.0)),
    )
    .height_px(32.0)
    .fill_width()
}

fn toolbar_icon(
    icon: IconName,
    label: &str,
    size: f32,
    active: bool,
    disabled: bool,
    msg: Message,
) -> Node<Message> {
    Node::icon_button(
        IconButton::new(icon, label)
            .with_size(size)
            .active(active)
            .disabled(disabled)
            .on_click(msg),
    )
}

impl Beryl {
    pub fn build_view(&self, cx: &mut ViewCx<'_, Message>) -> Node<Message> {
        let breakpoint = cx.breakpoint();
        let viewport = cx.viewport();
        let compact = breakpoint.is_compact();
        self.compact.set(compact);

        let toolbar = self.toolbar(compact);
        let tab_bar = self.tab_bar(breakpoint);

        let body = if compact && self.sidebar_open {
            self.sidebar(true).fill_width().grow(1.0)
        } else {
            let mut panes = Vec::new();
            if self.sidebar_open {
                panes.push(self.sidebar(false).width_px(SIDEBAR_WIDTH).fill_height());
                panes.push(Node::divider(Divider::vertical()).fill_height());
            }
            panes.push(self.editor_pane(compact).grow(1.0).fill_height());
            Node::row(Row::new(panes).with_align(Align::Stretch))
                .fill_width()
                .grow(1.0)
        };

        let mut top_stack = vec![toolbar, Node::divider(Divider::horizontal()).fill_width()];
        if let Some(tabs) = tab_bar {
            top_stack.push(tabs);
            top_stack.push(Node::divider(Divider::horizontal()).fill_width());
        }
        top_stack.push(body);

        let main_layout = if self.drag_over {
            Node::panel_box(
                PanelBox::new(Node::column(Column::new(top_stack)))
                    .with_radii(Radii::ZERO)
                    .with_border(ColorToken::Accent),
            )
            .fill_width()
            .fill_height()
        } else {
            Node::column(Column::new(top_stack))
                .fill_width()
                .fill_height()
        };

        let Some(overlay) = &self.overlay else {
            return main_layout;
        };
        let tab = self.current_tab();
        let overlay_node = match overlay {
            Overlay::Open(chooser) => chooser.view(viewport, breakpoint),
            Overlay::Rename(field) => Prompt {
                title: "Rename file".into(),
                message: Some("Enter a new file name for this document.".into()),
                icon: Some(IconName::PenToSquare),
                field: Some(editor_node(field, FocusTarget::PromptField)),
                confirm: Some(("Rename".into(), Message::ConfirmOverlay)),
                cancel: ("Cancel".into(), Message::DismissOverlay),
                inside: Message::FocusPrompt,
            }
            .view(viewport, breakpoint),
            Overlay::SaveAs(field) => Prompt {
                title: "Save file as".into(),
                message: Some("Enter a file name or path to save this document.".into()),
                icon: Some(IconName::FileCirclePlus),
                field: Some(editor_node(field, FocusTarget::PromptField)),
                confirm: Some(("Save".into(), Message::ConfirmOverlay)),
                cancel: ("Cancel".into(), Message::DismissOverlay),
                inside: Message::FocusPrompt,
            }
            .view(viewport, breakpoint),
            Overlay::GoToLine(field) => Prompt {
                title: "Go to line".into(),
                message: Some(format!(
                    "Enter a line number (1 – {}).",
                    tab.cached_stats.1.lines.max(1)
                )),
                icon: Some(IconName::List),
                field: Some(editor_node(field, FocusTarget::PromptField)),
                confirm: Some(("Go".into(), Message::ConfirmOverlay)),
                cancel: ("Cancel".into(), Message::DismissOverlay),
                inside: Message::FocusPrompt,
            }
            .view(viewport, breakpoint),
            Overlay::DeleteConfirm => Prompt {
                title: "Delete file".into(),
                message: Some(format!(
                    "Delete \"{}\"? This removes the file from disk.",
                    tab.display_name()
                )),
                icon: Some(IconName::TrashCan),
                field: None,
                confirm: Some(("Delete".into(), Message::ConfirmOverlay)),
                cancel: ("Cancel".into(), Message::DismissOverlay),
                inside: Message::Noop,
            }
            .view(viewport, breakpoint),
            Overlay::Info => self.info_dialog().view(
                viewport,
                breakpoint,
                Message::DismissOverlay,
                Message::Noop,
            ),
        };

        Node::stack(
            Stack::new(vec![main_layout, overlay_node]).with_align(Align::Stretch, Align::Stretch),
        )
        .fill_width()
        .fill_height()
    }

    fn tab_bar(&self, breakpoint: crystal_ui::Breakpoint) -> Option<Node<Message>> {
        let items: Vec<TabItem<Message>> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(idx, tab)| {
                let mut label = tab.display_name();
                if tab.dirty || (tab.path.is_none() && !tab.editor.with_text(str::is_empty)) {
                    label.push_str(" •");
                }
                let icon = if tab.path.is_some() {
                    IconName::FileLines
                } else {
                    IconName::PenToSquare
                };
                TabItem::new(20_000u64 + tab.id, label, Message::SelectTab(idx))
                    .with_icon(icon)
                    .on_close(Message::CloseTab(idx))
                    .on_hover(Message::HoverTab(Some(idx)), Message::HoverTab(None))
            })
            .collect();

        let tabs = Tabs::attached(items, self.active_tab)
            .hovered(self.hovered_tab)
            .hide_single(false)
            .on_new(Message::NewTab)
            .build(breakpoint)?;

        Some(Node::panel_box(PanelBox::new(tabs).with_glass(WidgetGlass::Panel)).fill_width())
    }

    fn toolbar(&self, compact: bool) -> Node<Message> {
        let btn_size = if compact { 36.0 } else { 28.0 };
        let bar_height = if compact { 44.0 } else { 38.0 };
        let tab = self.current_tab();
        let has_file = tab.path.is_some();
        let pinned = self.is_current_pinned();
        let can_undo = tab.editor.can_undo();
        let can_redo = tab.editor.can_redo();
        let needs_save = tab.dirty || tab.path.is_none();

        let mut items = vec![
            toolbar_icon(
                IconName::Bars,
                "Toggle notes sidebar",
                btn_size,
                self.sidebar_open,
                false,
                Message::ToggleSidebar,
            ),
            toolbar_icon(
                IconName::Plus,
                "New tab",
                btn_size,
                false,
                false,
                Message::NewTab,
            ),
            toolbar_icon(
                IconName::Folder,
                "Open file",
                btn_size,
                false,
                false,
                Message::OpenChooser,
            ),
        ];

        if !compact {
            items.push(toolbar_icon(
                IconName::RotateLeft,
                "Undo",
                btn_size,
                false,
                !can_undo,
                Message::Undo,
            ));
            items.push(toolbar_icon(
                IconName::ArrowsRotate,
                "Redo",
                btn_size,
                false,
                !can_redo,
                Message::Redo,
            ));
        }

        // Spacer pushing right-side tools to the trailing edge.
        items.push(Node::row(Row::new(Vec::new())).grow(1.0));

        items.push(toolbar_icon(
            IconName::MagnifyingGlass,
            "Find & Replace",
            btn_size,
            self.find.is_some(),
            false,
            Message::ToggleFind(false),
        ));
        items.push(toolbar_icon(
            IconName::List,
            "Toggle line numbers",
            btn_size,
            self.line_numbers,
            false,
            Message::ToggleLineNumbers,
        ));
        items.push(toolbar_icon(
            IconName::Check,
            "Toggle checklist item",
            btn_size,
            false,
            false,
            Message::ToggleCheckbox,
        ));

        if has_file {
            items.push(toolbar_icon(
                IconName::Star,
                if pinned { "Unpin file" } else { "Pin file" },
                btn_size,
                pinned,
                false,
                Message::TogglePin,
            ));
            if !compact {
                items.push(toolbar_icon(
                    IconName::PenToSquare,
                    "Rename file",
                    btn_size,
                    false,
                    false,
                    Message::StartRename,
                ));
                items.push(toolbar_icon(
                    IconName::CircleInfo,
                    "Document info",
                    btn_size,
                    false,
                    false,
                    Message::ShowInfo,
                ));
            }
            items.push(toolbar_icon(
                IconName::TrashCan,
                "Delete file",
                btn_size,
                false,
                false,
                Message::StartDelete,
            ));
        } else if !compact {
            items.push(toolbar_icon(
                IconName::CircleInfo,
                "Document info",
                btn_size,
                false,
                false,
                Message::ShowInfo,
            ));
        }

        items.push(if compact {
            toolbar_icon(
                IconName::Download,
                if has_file { "Save" } else { "Save as" },
                btn_size,
                needs_save,
                false,
                Message::SaveExplicit,
            )
        } else {
            let label = if has_file { "Save" } else { "Save as" };
            let mut save_btn = Button::new(label).on_click(Message::SaveExplicit);
            if needs_save {
                save_btn = save_btn.primary();
            } else {
                save_btn = save_btn.ghost();
            }
            Node::button(save_btn)
        });

        Node::panel_box(
            PanelBox::new(
                Node::row(Row::new(items).with_gap(4.0).with_align(Align::Center))
                    .fill_width()
                    .fill_height(),
            )
            .with_padding(Insets::xy(8.0, 0.0))
            .with_glass(WidgetGlass::Panel),
        )
        .fill_width()
        .height_px(bar_height)
    }

    fn sidebar(&self, compact: bool) -> Node<Message> {
        let query = self.filter.with_text(|s| s.trim().to_lowercase());
        let has_query = !query.is_empty();
        let filtered: Vec<&NoteEntry> = self
            .notes
            .iter()
            .filter(|note| {
                if query.is_empty() {
                    true
                } else {
                    note.title.to_lowercase().contains(&query)
                        || note.preview.to_lowercase().contains(&query)
                }
            })
            .collect();

        let mut search_row = vec![
            input_box(
                &self.filter,
                FocusTarget::SidebarFilter,
                self.focus == FocusTarget::SidebarFilter,
                "Filter notes…",
            )
            .grow(1.0),
        ];
        if has_query {
            search_row.push(toolbar_icon(
                IconName::Xmark,
                "Clear filter",
                28.0,
                false,
                false,
                Message::ClearFilter,
            ));
        }

        let header = Node::row(
            Row::new(vec![
                Node::label(
                    Label::new(format!("Files ({})", filtered.len()))
                        .secondary()
                        .with_style(TextStyle::caption().with_weight(FontWeight::Medium)),
                )
                .grow(1.0),
                toolbar_icon(
                    IconName::ArrowsRotate,
                    "Refresh files",
                    24.0,
                    false,
                    false,
                    Message::RefreshNotes,
                ),
            ])
            .with_align(Align::Center)
            .with_gap(4.0),
        )
        .fill_width();

        let now = now_unix_secs();
        let list_content = if filtered.is_empty() {
            empty_state(
                IconName::FileLines,
                if has_query {
                    "No matching files"
                } else {
                    "No saved notes yet"
                },
            )
            .padding(Insets::xy(12.0, 24.0))
        } else {
            let rows = filtered
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| self.note_row(entry, idx, now, compact))
                .collect();
            Node::column(Column::new(rows).with_gap(4.0)).fill_width()
        };

        let list = Node::scroll(Scroll::vertical(list_content).with_offset(self.sidebar_scroll))
            .on_scroll_position(Message::SidebarScroll)
            .fill_width()
            .grow(1.0);

        Node::panel_box(
            PanelBox::new(
                Node::column(
                    Column::new(vec![
                        header,
                        Node::row(Row::new(search_row).with_gap(4.0).with_align(Align::Center))
                            .fill_width(),
                        list,
                    ])
                    .with_gap(8.0),
                )
                .fill_width()
                .fill_height(),
            )
            .with_padding(Insets::all(10.0))
            .with_glass(WidgetGlass::Panel),
        )
    }

    fn note_row(&self, entry: &NoteEntry, index: usize, now: u64, compact: bool) -> Node<Message> {
        let tab = self.current_tab();
        let selected = tab.destination.as_ref().is_some_and(|d| entry.path == *d)
            || tab.path.as_ref().is_some_and(|p| entry.path == *p);
        let title_color = if selected {
            ColorToken::OnAccent
        } else {
            ColorToken::Text
        };
        let sub_color = if selected {
            ColorToken::OnAccent
        } else {
            ColorToken::Text2
        };

        let mut top_items = Vec::new();
        if entry.pinned {
            top_items.push(Node::icon(
                Icon::new(IconName::Star)
                    .with_size(11.0)
                    .with_box_size(12.0)
                    .with_color(if selected {
                        ColorToken::OnAccent
                    } else {
                        ColorToken::Accent
                    }),
            ));
        }
        top_items.push(
            Node::label(
                Label::new(&entry.title)
                    .with_color(title_color)
                    .with_style(TextStyle::label().with_weight(FontWeight::Medium))
                    .ellipsis(true),
            )
            .grow(1.0),
        );
        let time_str = format_relative_time(entry.modified, now);
        if !time_str.is_empty() {
            top_items.push(Node::label(
                Label::new(time_str)
                    .with_color(sub_color)
                    .with_style(TextStyle::caption().with_tabular(true)),
            ));
        }

        let preview = if entry.preview.is_empty() {
            "Empty file"
        } else {
            entry.preview.as_str()
        };

        let card = Column::new(vec![
            Node::row(Row::new(top_items).with_gap(6.0).with_align(Align::Center)).fill_width(),
            Node::label(
                Label::new(preview)
                    .with_color(sub_color)
                    .with_style(TextStyle::caption())
                    .ellipsis(true),
            )
            .fill_width(),
        ])
        .with_gap(2.0);

        Node::panel_box(
            PanelBox::new(Node::column(card).fill_width())
                .with_padding(Insets::xy(10.0, if compact { 10.0 } else { 7.0 }))
                .with_radii(Radii::uniform(8.0))
                .pressable(if selected {
                    PressStyle::Accent
                } else {
                    PressStyle::Hover
                }),
        )
        .key(10_000u64 + index as u64)
        .fill_width()
        .on_click(Message::OpenNoteInTab(entry.path.clone()))
    }

    fn editor_pane(&self, compact: bool) -> Node<Message> {
        let tab = self.current_tab();
        let mut children = Vec::new();
        if let Some(error) = &self.error {
            children.push(error_banner(error));
        }
        if let Some(find) = &self.find {
            children.push(self.find_bar(find, compact));
            children.push(Node::divider(Divider::horizontal()).fill_width());
        }
        children.push(
            editor_node(&tab.editor, FocusTarget::Editor)
                .key(1u64)
                .grow(1.0),
        );
        children.push(Node::divider(Divider::horizontal()).fill_width());
        children.push(self.status_bar(tab, compact));

        Node::column(Column::new(children))
            .fill_width()
            .fill_height()
    }

    fn find_bar(&self, find: &FindState, compact: bool) -> Node<Message> {
        let count_text = if find.query.with_text(str::is_empty) {
            String::new()
        } else if find.matches.is_empty() {
            "0 / 0".into()
        } else {
            let current = find.active.map_or(1, |i| i + 1);
            format!("{current} / {}", find.matches.len())
        };

        let row1 = Node::row(
            Row::new(vec![
                input_box(
                    &find.query,
                    FocusTarget::FindQuery,
                    self.focus == FocusTarget::FindQuery,
                    "Find…",
                )
                .grow(1.0),
                Node::label(
                    Label::new(count_text).secondary().with_style(
                        TextStyle::caption()
                            .with_tabular(true)
                            .with_align(TextAlign::End),
                    ),
                ),
                Node::chip(
                    Chip::new("Aa")
                        .selected(find.case_sensitive)
                        .on_click(Message::ToggleFindCase),
                ),
                toolbar_icon(
                    IconName::ChevronLeft,
                    "Previous match",
                    28.0,
                    false,
                    false,
                    Message::FindPrev,
                ),
                toolbar_icon(
                    IconName::ChevronRight,
                    "Next match",
                    28.0,
                    false,
                    false,
                    Message::FindNext,
                ),
                toolbar_icon(
                    IconName::PenToSquare,
                    "Toggle replace",
                    28.0,
                    find.show_replace,
                    false,
                    Message::ToggleReplaceRow,
                ),
                toolbar_icon(
                    IconName::Xmark,
                    "Close find",
                    28.0,
                    false,
                    false,
                    Message::CloseFind,
                ),
            ])
            .with_gap(6.0)
            .with_align(Align::Center),
        )
        .fill_width();

        let mut rows = vec![row1];
        if find.show_replace {
            let has_matches = !find.matches.is_empty();
            let row2 = Node::row(
                Row::new(vec![
                    input_box(
                        &find.replace,
                        FocusTarget::FindReplace,
                        self.focus == FocusTarget::FindReplace,
                        "Replace with…",
                    )
                    .grow(1.0),
                    Node::button(
                        Button::new("Replace")
                            .disabled(!has_matches)
                            .on_click(Message::ReplaceCurrent),
                    ),
                    Node::button(
                        Button::new(if compact { "All" } else { "Replace all" })
                            .disabled(!has_matches)
                            .on_click(Message::ReplaceAll),
                    ),
                ])
                .with_gap(6.0)
                .with_align(Align::Center),
            )
            .fill_width();
            rows.push(row2);
        }

        Node::panel_box(
            PanelBox::new(Node::column(Column::new(rows).with_gap(6.0)).fill_width())
                .with_padding(Insets::xy(10.0, 8.0))
                .with_glass(WidgetGlass::Panel),
        )
        .fill_width()
    }

    fn status_bar(&self, tab: &Tab, compact: bool) -> Node<Message> {
        let stats = tab.cached_stats.1;
        let (line, col) = tab.editor.cursor_line_col();
        let left_text = match &tab.path {
            Some(path) => {
                let save_label = if tab.dirty {
                    "Unsaved"
                } else if self.is_power_saver() {
                    "Saved · Power saver"
                } else {
                    "Saved"
                };
                if compact {
                    save_label.to_owned()
                } else {
                    format!("{save_label} · {}", short_dir(path))
                }
            }
            None => {
                if compact {
                    "Unsaved buffer".into()
                } else {
                    "Scratchpad (no file — Ctrl+S to save)".into()
                }
            }
        };
        let right_text = if compact {
            format!("Ln {line}:{col} · {} ln", stats.lines)
        } else {
            format!(
                "Ln {line}, Col {col} · {} lines · {} chars · {} · UTF-8",
                stats.lines,
                stats.chars,
                format_bytes(stats.bytes as u64)
            )
        };

        Node::panel_box(
            PanelBox::new(
                Node::row(
                    Row::new(vec![
                        Node::label(
                            Label::new(left_text)
                                .secondary()
                                .with_style(TextStyle::caption())
                                .ellipsis(true),
                        )
                        .grow(1.0),
                        Node::label(
                            Label::new(right_text)
                                .secondary()
                                .with_style(TextStyle::caption().with_tabular(true)),
                        ),
                    ])
                    .with_gap(12.0)
                    .with_align(Align::Center),
                )
                .fill_width()
                .fill_height(),
            )
            .with_padding(Insets::xy(12.0, 0.0))
            .with_glass(WidgetGlass::Panel),
        )
        .fill_width()
        .height_px(26.0)
    }

    fn info_dialog(&self) -> Dialog {
        let tab = self.current_tab();
        let stats = tab.cached_stats.1;
        match &tab.destination {
            Some(dest) => {
                let modified = crystal_sys::fs::metadata(dest)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or_else(|| "Not saved yet".into(), |d| format_date(d.as_secs()));
                Dialog {
                    title: filename(tab.path.as_deref().unwrap_or(dest)),
                    subtitle: Some(short_dir(dest)),
                    icon: Some(IconName::FileLines),
                    fields: vec![
                        ("Location".into(), dest.display().to_string()),
                        ("Size".into(), format_bytes(stats.bytes as u64)),
                        ("Lines".into(), stats.lines.to_string()),
                        ("Words".into(), stats.words.to_string()),
                        ("Characters".into(), stats.chars.to_string()),
                        ("Modified".into(), modified),
                    ],
                }
            }
            None => Dialog {
                title: tab.display_name(),
                subtitle: Some("Unsaved scratchpad buffer".into()),
                icon: Some(IconName::PenToSquare),
                fields: vec![
                    ("File".into(), "None (session backup only)".into()),
                    ("Size".into(), format_bytes(stats.bytes as u64)),
                    ("Lines".into(), stats.lines.to_string()),
                    ("Words".into(), stats.words.to_string()),
                    ("Characters".into(), stats.chars.to_string()),
                    ("Encoding".into(), "UTF-8".into()),
                ],
            },
        }
    }
}

fn error_banner(error: &str) -> Node<Message> {
    Node::panel_box(
        PanelBox::new(
            Node::row(
                Row::new(vec![
                    Node::label(
                        Label::new(error)
                            .with_color(ColorToken::Error)
                            .ellipsis(true),
                    )
                    .grow(1.0),
                    toolbar_icon(
                        IconName::Xmark,
                        "Dismiss error",
                        24.0,
                        false,
                        false,
                        Message::DismissError,
                    ),
                ])
                .with_gap(8.0)
                .with_align(Align::Center),
            )
            .fill_width(),
        )
        .with_padding(Insets::xy(10.0, 6.0))
        .with_glass(WidgetGlass::Read),
    )
    .fill_width()
}
