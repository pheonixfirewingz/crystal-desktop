//! Notification cards at the top right, newest last, at most four on
//! screen. Step 6 replaces them with the top-centre banner and the
//! notification centre. Do not disturb hides the cards; the clock's badge
//! still counts them.

use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, PanelBox, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::WidgetGlass;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{IconButton, Label};

/// Card width.
pub const WIDTH: f32 = 360.0;
/// Cards on screen.
pub const MAX_CARDS: usize = 4;
/// Notifications kept (text only).
pub const MAX_HISTORY: usize = 50;
/// Id of the invalid-configuration card.
pub const CONFIG_ERROR: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub summary: String,
    pub body: String,
}

/// Applies one D-Bus notification event to the bounded history.
pub fn apply(list: &mut Vec<Notification>, event: crystal_ui::dbus::NotificationEvent) {
    match event {
        crystal_ui::dbus::NotificationEvent::Show {
            id, summary, body, ..
        } => {
            if let Some(existing) = list.iter_mut().find(|notification| notification.id == id) {
                existing.summary = summary;
                existing.body = body;
            } else {
                if list.len() == MAX_HISTORY {
                    list.remove(0);
                }
                list.push(Notification { id, summary, body });
            }
        }
        crystal_ui::dbus::NotificationEvent::Close { id } => {
            list.retain(|notification| notification.id != id);
        }
    }
}

/// Notifications passed by `crystal-comp --notification` (goldens).
pub fn startup_notifications() -> Vec<Notification> {
    std::env::var("CRYSTAL_STARTUP_NOTIFICATIONS")
        .ok()
        .map(|value| {
            value
                .split('\u{1f}')
                .filter(|summary| !summary.is_empty())
                .take(MAX_CARDS)
                .enumerate()
                .map(|(index, summary)| Notification {
                    id: index as u32 + 1,
                    summary: summary.to_owned(),
                    body: "Crystal system notification".into(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn card(id: u32, summary: &str, body: &str) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(Node::row(
            Row::new(vec![
                Node::column(Column::new(vec![
                    Node::label(
                        Label::new(summary).with_style(TextStyle::label().with_ellipsis(true)),
                    ),
                    Node::label(Label::new(body).wrap(Some(2)).ellipsis(true).secondary()),
                ]))
                .grow(1.0),
                Node::icon_button(
                    IconButton::new(IconName::Xmark, "Dismiss")
                        .with_size(26.0)
                        .with_icon_size(12.0)
                        .on_click(Msg::Dismiss(id)),
                ),
            ])
            .with_gap(12.0)
            .with_align(Align::Start),
        ))
        .with_radii(Radii::uniform(18.0))
        .with_padding(Insets::xy(14.0, 12.0))
        .with_glass(WidgetGlass::Glass { floating: true }),
    )
    .fill_width()
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let mut cards: Vec<Node<Msg>> = Vec::new();
    if let Some(error) = &shell.config_error_text() {
        cards.push(card(CONFIG_ERROR, "Invalid Crystal configuration", error));
    }
    let skip = shell
        .notifications
        .len()
        .saturating_sub(MAX_CARDS - cards.len());
    for notification in &shell.notifications[skip..] {
        cards.push(card(
            notification.id,
            &notification.summary,
            &notification.body,
        ));
    }
    Node::column(Column::new(cards).with_gap(8.0).with_padding(Insets::new(
        SHADOW_TOP as f32,
        SHADOW_SIDE as f32,
        SHADOW_BOTTOM as f32,
        SHADOW_SIDE as f32,
    )))
}
