//! The level OSD (`plan/ui_design_spec.md`, "Level OSD"): a small glass
//! pill above the taskbar that shows what a volume, microphone, or
//! brightness key did. It fades in, stays for [`TIME`] after the last
//! press, and fades out; its surface exists only while it shows.

use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP};
use crystal_ui::geom::Insets;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Row};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::usage_bar;
use crystal_ui::widgets::{Icon, Label, popover};
use std::time::{Duration, Instant};

/// Glass width, without the shadow margin.
pub const WIDTH: u32 = 260;
/// How long the OSD stays after the last key press.
pub const TIME: Duration = Duration::from_millis(1500);
/// Gap below the phone status bar.
pub const GAP: i32 = 12;
/// Volume and brightness keys step by this many percent.
pub const STEP: u8 = 5;

/// evdev codes of the keys the compositor forwards (`media_key`).
pub const KEY_MUTE: u32 = 113;
pub const KEY_VOLUME_DOWN: u32 = 114;
pub const KEY_VOLUME_UP: u32 = 115;
pub const KEY_BRIGHTNESS_DOWN: u32 = 224;
pub const KEY_BRIGHTNESS_UP: u32 = 225;
pub const KEY_MIC_MUTE: u32 = 248;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Output volume and its mute.
    Volume,
    /// Microphone mute (no level).
    Microphone,
    Brightness,
    /// Nothing to change: no audio server, microphone, or backlight.
    NoOutput,
    NoMicrophone,
    NoBacklight,
    /// System tray block-sleep toggle (`muted = true` means sleep is allowed).
    BlockSleep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Osd {
    pub kind: Kind,
    /// Percent, 0–100.
    pub level: u8,
    pub muted: bool,
    /// When it starts to fade out; `None` while fading out.
    pub deadline: Option<Instant>,
}

impl Osd {
    pub fn new(kind: Kind, level: u8, muted: bool, now: Instant) -> Self {
        Self {
            kind,
            level: level.min(100),
            muted,
            deadline: Some(now + TIME),
        }
    }

    pub fn leaving(&self) -> bool {
        self.deadline.is_none()
    }

    pub fn due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| now >= deadline)
    }

    fn icon(&self) -> IconName {
        match self.kind {
            Kind::Volume if self.muted || self.level == 0 => IconName::VolumeXmark,
            Kind::Volume if self.level < 34 => IconName::VolumeLow,
            Kind::Volume => IconName::VolumeHigh,
            Kind::Microphone => IconName::Microphone,
            Kind::Brightness | Kind::NoBacklight => IconName::Sun,
            Kind::NoOutput => IconName::VolumeOff,
            Kind::NoMicrophone => IconName::Microphone,
            Kind::BlockSleep => IconName::Eye,
        }
    }

    /// The text on the right, or the only text when there is no bar.
    pub fn text(&self) -> String {
        match self.kind {
            Kind::Volume if self.muted => "Muted".into(),
            Kind::Volume | Kind::Brightness => format!("{}%", self.level),
            Kind::Microphone if self.muted => "Microphone off".into(),
            Kind::Microphone => "Microphone on".into(),
            Kind::NoOutput => "No sound output".into(),
            Kind::NoMicrophone => "No microphone".into(),
            Kind::NoBacklight => "No adjustable backlight".into(),
            Kind::BlockSleep if self.muted => "Sleep allowed".into(),
            Kind::BlockSleep => "Sleep blocked".into(),
        }
    }

    fn has_bar(&self) -> bool {
        matches!(self.kind, Kind::Volume | Kind::Brightness)
    }
}

/// The next volume or brightness level for a key press: up and down land
/// on multiples of [`STEP`] within `min..=100`. Levels above 100 (the
/// audio server allows boosting) are left alone by up.
pub fn step(level: u8, up: bool, min: u8) -> u8 {
    if up {
        if level >= 100 {
            level
        } else {
            ((level / STEP + 1) * STEP).min(100)
        }
    } else {
        (level.min(100).saturating_sub(1) / STEP * STEP).max(min)
    }
}

pub fn view(osd: Option<&Osd>) -> Node<Msg> {
    let Some(osd) = osd else {
        return Node::column(Column::new(Vec::new()));
    };
    let icon = Node::icon(
        Icon::new(osd.icon())
            .with_size(18.0)
            .with_box_size(22.0)
            .with_color(if osd.muted {
                ColorToken::Text2
            } else {
                ColorToken::Text
            }),
    );
    let text = |text: String| {
        Label::new(text).with_style(
            TextStyle::body()
                .with_weight(FontWeight::Semibold)
                .with_tabular(true),
        )
    };
    let row = if osd.has_bar() {
        let bar = Node::column(Column::new(vec![usage_bar(if osd.muted {
            0.0
        } else {
            f32::from(osd.level) / 100.0
        })]))
        .grow(1.0);
        Row::new(vec![
            icon,
            bar,
            Node::label(text(osd.text())).width_px(52.0),
        ])
    } else {
        Row::new(vec![icon, Node::label(text(osd.text())).grow(1.0)])
    };
    let content = Node::row(row.with_gap(12.0).with_align(Align::Center)).fill_width();
    Node::column(
        Column::new(vec![popover(content, 14.0).fill_width().key("osd")]).with_padding(
            Insets::new(
                SHADOW_TOP as f32,
                SHADOW_SIDE as f32,
                SHADOW_BOTTOM as f32,
                SHADOW_SIDE as f32,
            ),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_step_on_multiples_of_five() {
        assert_eq!(step(52, true, 0), 55);
        assert_eq!(step(55, true, 0), 60);
        assert_eq!(step(98, true, 0), 100);
        assert_eq!(step(100, true, 0), 100);
        assert_eq!(step(120, true, 0), 120);
        assert_eq!(step(52, false, 0), 50);
        assert_eq!(step(50, false, 0), 45);
        assert_eq!(step(3, false, 0), 0);
        assert_eq!(step(0, false, 0), 0);
        assert_eq!(step(120, false, 0), 95);
        assert_eq!(step(10, false, 5), 5);
        assert_eq!(step(5, false, 5), 5);
    }

    #[test]
    fn texts_follow_the_state() {
        let now = Instant::now();
        assert_eq!(Osd::new(Kind::Volume, 40, false, now).text(), "40%");
        assert_eq!(Osd::new(Kind::Volume, 40, true, now).text(), "Muted");
        assert_eq!(
            Osd::new(Kind::Microphone, 0, true, now).text(),
            "Microphone off"
        );
        assert_eq!(Osd::new(Kind::Brightness, 250, false, now).level, 100);
        let osd = Osd::new(Kind::Volume, 40, false, now);
        assert!(!osd.due(now) && osd.due(now + TIME));
    }
}
