//! The end-session dialog: before logging out, restarting, or shutting
//! down, the shell lists what is holding the session open and offers
//! "Wait" or "… anyway", like GNOME, KDE, and Windows.
//!
//! Two sources: logind inhibitors in `block` mode that cover `shutdown`
//! (package managers, burners, apps that ask logind), read once when the
//! user asks; and apps that asked the portal not to be logged out (unsaved
//! work), which the portal thread keeps. Nothing blocking: the action runs
//! at once.

use crate::{Msg, Power};
use crystal_ui::dbus::{Bus, BusKind, Value};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Radii, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Icon, Label};
use std::time::Duration;

/// Blockers listed; the rest are summed up.
const MAX_SHOWN: usize = 6;
/// Width of the dialog card.
const WIDTH: f32 = 440.0;

/// One thing holding the session open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    /// Who: the app's name, or the inhibitor's `who`.
    pub who: String,
    /// Why, in its own words.
    pub why: String,
}

/// The dialog's buttons and keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndMsg {
    Wait,
    Anyway,
}

pub struct EndSession {
    pub action: Power,
    pub blockers: Vec<Blocker>,
}

/// logind's `ListInhibitors` (`a(ssssuu)`: what, who, why, mode, uid, pid)
/// reduced to block-mode inhibitors of `shutdown`.
pub fn logind_blockers() -> Vec<Blocker> {
    let Ok(mut bus) = Bus::open(BusKind::System) else {
        return Vec::new();
    };
    let Ok(reply) = bus.call_wait(
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "ListInhibitors",
        &[],
        Duration::from_secs(1),
    ) else {
        return Vec::new();
    };
    reply
        .args
        .first()
        .map(|list| blockers_from_inhibitors(list.items()))
        .unwrap_or_default()
}

pub fn blockers_from_inhibitors(items: &[Value]) -> Vec<Blocker> {
    items
        .iter()
        .filter_map(|item| {
            let field = |index: usize| item.fields().get(index).and_then(Value::as_str);
            let (what, who, why, mode) = (field(0)?, field(1)?, field(2)?, field(3)?);
            (mode == "block" && what.split(':').any(|w| w == "shutdown")).then(|| Blocker {
                who: who.chars().take(60).collect(),
                why: why.chars().take(120).collect(),
            })
        })
        .collect()
}

impl EndSession {
    /// What stops `action`: shutdown inhibitors (not for logging out) and
    /// apps with unsaved work.
    pub fn blockers(action: Power, apps_with_work: Vec<Blocker>) -> Vec<Blocker> {
        let mut blockers = apps_with_work;
        if matches!(action, Power::Restart | Power::ShutDown) {
            blockers.extend(logind_blockers());
        }
        blockers.dedup();
        blockers
    }

    fn verb(&self) -> &'static str {
        match self.action {
            Power::Restart => "Restart",
            Power::ShutDown => "Shut down",
            _ => "Log out",
        }
    }

    pub fn key(&self, event: &KeyEvent) -> Option<EndMsg> {
        match event.key {
            Key::Escape => Some(EndMsg::Wait),
            Key::Enter => Some(EndMsg::Wait),
            _ => None,
        }
    }

    pub fn view(&self, viewport: Size) -> Node<Msg> {
        let verb = self.verb();
        let count = self.blockers.len();
        let mut rows = vec![
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(IconName::PowerOff)
                            .with_size(20.0)
                            .with_color(ColorToken::Warn),
                    ),
                    Node::label(
                        Label::new(if count == 1 {
                            "1 app is busy".to_owned()
                        } else {
                            format!("{count} apps are busy")
                        })
                        .with_style(TextStyle::title()),
                    ),
                ])
                .with_gap(10.0)
                .with_align(Align::Center),
            )
            .fill_width(),
            Node::label(
                Label::new(format!(
                    "{verb} now and they may lose unsaved work. Wait to finish \
                     or save first."
                ))
                .with_style(TextStyle::body())
                .wrap(None),
            )
            .fill_width(),
        ];
        for blocker in self.blockers.iter().take(MAX_SHOWN) {
            rows.push(
                Node::column(Column::new(vec![
                    Node::label(Label::new(&blocker.who).with_style(TextStyle::body())),
                    Node::label(
                        Label::new(if blocker.why.is_empty() {
                            "Busy"
                        } else {
                            blocker.why.as_str()
                        })
                        .with_style(TextStyle::caption())
                        .with_color(ColorToken::Text2)
                        .wrap(Some(2)),
                    ),
                ]))
                .fill_width(),
            );
        }
        if count > MAX_SHOWN {
            rows.push(Node::label(
                Label::new(format!("and {} more", count - MAX_SHOWN))
                    .with_style(TextStyle::caption())
                    .with_color(ColorToken::Text2),
            ));
        }
        rows.push(
            Node::row(
                Row::new(vec![
                    Node::button(Button::new("Wait").on_click(Msg::EndSession(EndMsg::Wait))),
                    Node::button(
                        Button::new(format!("{verb} anyway"))
                            .primary()
                            .on_click(Msg::EndSession(EndMsg::Anyway)),
                    ),
                ])
                .with_gap(10.0)
                .with_justify(Justify::End)
                .with_align(Align::Center),
            )
            .fill_width(),
        );
        let card_width = WIDTH.min((viewport.width - 32.0).max(260.0));
        let card = Node::panel_box(
            PanelBox::new(Node::column(Column::new(rows).with_gap(12.0)).fill_width())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_block_mode_shutdown_inhibitors_count() {
        let inhibitor = |what: &str, mode: &str| {
            Value::Struct(vec![
                Value::str(what),
                Value::str("Updater"),
                Value::str("Installing updates"),
                Value::str(mode),
                Value::U32(0),
                Value::U32(42),
            ])
        };
        let blockers = blockers_from_inhibitors(&[
            inhibitor("shutdown:sleep", "block"),
            inhibitor("shutdown", "delay"),
            inhibitor("idle", "block"),
        ]);
        assert_eq!(
            blockers,
            vec![Blocker {
                who: "Updater".into(),
                why: "Installing updates".into()
            }]
        );
    }
}
