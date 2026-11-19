//! Popovers above windows: Quick Settings (from the top bar's status
//! cluster) and the desktop context menu. One is open at a time.

use crate::View;
use crate::ui::{self, BODY, CAPTION, Painter};
use crystal_renderer::{Rect, Theme, Tokens, icon, rgba};

const MARGIN: u32 = 20;
const PADDING: i32 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    QuickSettings,
    /// Desktop menu opened at an output position.
    DesktopMenu(i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Mute,
    /// Volume track; the value is the percent at the pointer.
    Volume(u8),
    Brightness(u8),
    Settings,
    Power,
    MenuItem(usize),
}

pub const MENU_ITEMS: [&str; 3] = ["Open Terminal", "Open Files", "Settings"];

pub struct Layout {
    pub panel: Rect,
    pub size: (u32, u32),
    pub position: (i32, i32),
    tiles: [Rect; 2],
    mute: Rect,
    volume: Rect,
    brightness: Option<Rect>,
    settings: Rect,
    power: Rect,
    items: Vec<Rect>,
}

impl Layout {
    pub fn new(view: &View<'_>, kind: Kind, anchor_right: i32, brightness: bool) -> Self {
        let empty = Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        match kind {
            Kind::QuickSettings => {
                let width = 340u32;
                let inner = width as i32 - PADDING * 2;
                let mut y = MARGIN as i32 + PADDING;
                let tile_width = (inner as u32 - 10) / 2;
                let tiles = [
                    Rect {
                        x: MARGIN as i32 + PADDING,
                        y,
                        width: tile_width,
                        height: 64,
                    },
                    Rect {
                        x: MARGIN as i32 + PADDING + tile_width as i32 + 10,
                        y,
                        width: tile_width,
                        height: 64,
                    },
                ];
                y += 64 + 16;
                let slider = |y: i32| Rect {
                    x: MARGIN as i32 + PADDING + 36,
                    y,
                    width: inner as u32 - 36 - 48,
                    height: 28,
                };
                let mute = Rect {
                    x: MARGIN as i32 + PADDING,
                    y,
                    width: 28,
                    height: 28,
                };
                let volume = slider(y);
                y += 40;
                let brightness = brightness.then(|| {
                    let rect = slider(y);
                    y += 40;
                    rect
                });
                y += 4;
                let footer_y = y;
                let settings = Rect {
                    x: MARGIN as i32 + PADDING,
                    y: footer_y,
                    width: 32,
                    height: 32,
                };
                let power = Rect {
                    x: MARGIN as i32 + width as i32 - PADDING - 32,
                    ..settings
                };
                let height = (footer_y + 32 + PADDING) as u32 - MARGIN;
                let panel = Rect {
                    x: MARGIN as i32,
                    y: MARGIN as i32,
                    width,
                    height,
                };
                let position = (
                    (anchor_right - width as i32 - MARGIN as i32)
                        .clamp(0, view.output.0 as i32 - width as i32 - MARGIN as i32 * 2),
                    Theme::TOP_BAR_HEIGHT as i32 + 6 - MARGIN as i32,
                );
                Self {
                    panel,
                    size: (width + MARGIN * 2, height + MARGIN * 2),
                    position,
                    tiles,
                    mute,
                    volume,
                    brightness,
                    settings,
                    power,
                    items: Vec::new(),
                }
            }
            Kind::DesktopMenu(x, y) => {
                let width = 220u32;
                let items = (0..MENU_ITEMS.len())
                    .map(|index| Rect {
                        x: MARGIN as i32 + 6,
                        y: MARGIN as i32 + 6 + index as i32 * 32,
                        width: width - 12,
                        height: 32,
                    })
                    .collect::<Vec<_>>();
                let height = 12 + MENU_ITEMS.len() as u32 * 32;
                let position = (
                    (x - MARGIN as i32).clamp(
                        -(MARGIN as i32),
                        view.output.0 as i32 - width as i32 - MARGIN as i32,
                    ),
                    (y - MARGIN as i32).clamp(
                        -(MARGIN as i32),
                        view.output.1 as i32 - height as i32 - MARGIN as i32,
                    ),
                );
                Self {
                    panel: Rect {
                        x: MARGIN as i32,
                        y: MARGIN as i32,
                        width,
                        height,
                    },
                    size: (width + MARGIN * 2, height + MARGIN * 2),
                    position,
                    tiles: [empty; 2],
                    mute: empty,
                    volume: empty,
                    brightness: None,
                    settings: empty,
                    power: empty,
                    items,
                }
            }
        }
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let inside = |rect: &Rect| {
            rect.width > 0
                && x >= rect.x
                && x < rect.x + rect.width as i32
                && y >= rect.y
                && y < rect.y + rect.height as i32
        };
        let percent =
            |rect: &Rect| ((x - rect.x) * 100 / rect.width.max(1) as i32).clamp(0, 100) as u8;
        if let Some(index) = self.items.iter().position(inside) {
            return Some(Hit::MenuItem(index));
        }
        if inside(&self.mute) {
            Some(Hit::Mute)
        } else if inside(&self.volume) {
            Some(Hit::Volume(percent(&self.volume)))
        } else if let Some(rect) = self.brightness.as_ref().filter(|rect| inside(rect)) {
            Some(Hit::Brightness(percent(rect)))
        } else if inside(&self.settings) {
            Some(Hit::Settings)
        } else if inside(&self.power) {
            Some(Hit::Power)
        } else {
            None
        }
    }
}

fn slider(painter: &mut Painter, rect: Rect, percent: u8, tokens: &Tokens) {
    let track = Rect {
        x: rect.x,
        y: rect.y + rect.height as i32 / 2 - 3,
        width: rect.width,
        height: 6,
    };
    painter.fill(track, 3, tokens.hover);
    let filled = rect.width * u32::from(percent.min(100)) / 100;
    painter.fill(
        Rect {
            width: filled.max(6),
            ..track
        },
        3,
        tokens.accent,
    );
    let knob_x = rect.x as f32 + filled as f32;
    let mut canvas = painter.canvas();
    canvas.circle(
        knob_x,
        (rect.y + rect.height as i32 / 2) as f32,
        8.0,
        rgba(tokens.shadow & 0xff_ffff, (tokens.shadow >> 24).min(60)),
    );
    canvas.circle(
        knob_x,
        (rect.y + rect.height as i32 / 2) as f32 - 0.5,
        7.0,
        tokens.on_accent,
    );
    drop(canvas);
    painter.text(
        rect.x + rect.width as i32 + 12,
        rect.y + Painter::baseline_in(rect.height, BODY),
        &format!("{percent}%"),
        BODY,
        tokens.text,
    );
}

pub fn render(
    view: &View<'_>,
    layout: &Layout,
    kind: Kind,
    hover: Option<Hit>,
    brightness: Option<u8>,
) -> Painter {
    let tokens = view.tokens;
    let mut painter = Painter::new(layout.size.0, layout.size.1);
    painter.shadow(layout.panel, Theme::MENU_RADIUS, &tokens);
    painter.glass(layout.panel, Theme::MENU_RADIUS, &tokens, true);
    match kind {
        Kind::DesktopMenu(..) => {
            for (index, rect) in layout.items.iter().enumerate() {
                if hover == Some(Hit::MenuItem(index)) {
                    painter.fill(*rect, 6, tokens.hover);
                }
                painter.text(
                    rect.x + 10,
                    rect.y + Painter::baseline_in(rect.height, BODY),
                    MENU_ITEMS[index],
                    BODY,
                    tokens.text,
                );
            }
        }
        Kind::QuickSettings => {
            let status = view.status;
            let wifi_on = status.network.is_some();
            let tiles = [
                (
                    "Wi-Fi",
                    status
                        .network
                        .clone()
                        .unwrap_or_else(|| "Not connected".into()),
                    wifi_on,
                ),
                (
                    "Battery",
                    status.battery.map_or_else(
                        || "No battery".into(),
                        |battery| {
                            format!(
                                "{}% · {}",
                                battery.percent,
                                if battery.charging {
                                    "Charging"
                                } else {
                                    "On battery"
                                }
                            )
                        },
                    ),
                    false,
                ),
            ];
            for (index, (rect, (title, detail, active))) in
                layout.tiles.iter().zip(tiles).enumerate()
            {
                painter.fill(*rect, 10, if active { tokens.accent } else { tokens.hover });
                let (fg, secondary) = if active {
                    (tokens.on_accent, rgba(tokens.on_accent & 0xff_ffff, 200))
                } else {
                    (tokens.text, tokens.text_2)
                };
                let mut canvas = painter.canvas();
                if index == 0 {
                    icon::wifi(
                        &mut canvas,
                        rect.x + 12,
                        rect.y + 12,
                        18,
                        status.network_bars().max(1),
                        fg,
                        secondary,
                    );
                } else if let Some(battery) = status.battery {
                    icon::battery(
                        &mut canvas,
                        rect.x + 12,
                        rect.y + 12,
                        18,
                        battery.percent,
                        battery.charging,
                        fg,
                        fg,
                    );
                }
                drop(canvas);
                painter.text(rect.x + 40, rect.y + 12, title, BODY, fg);
                painter.text(
                    rect.x + 12,
                    rect.y + 38,
                    &ui::ellipsize(&detail, CAPTION, rect.width as i32 - 20),
                    CAPTION,
                    secondary,
                );
            }
            let muted = status.audio.as_ref().is_some_and(|audio| audio.muted);
            if hover == Some(Hit::Mute) {
                painter.fill(layout.mute, 6, tokens.hover);
            }
            icon::volume(
                &mut painter.canvas(),
                layout.mute.x + 6,
                layout.mute.y + 6,
                16,
                status.volume_level(),
                muted,
                tokens.text,
            );
            let volume = status
                .audio
                .as_ref()
                .map_or(0, |audio| audio.percent().min(100)) as u8;
            slider(
                &mut painter,
                layout.volume,
                if muted { 0 } else { volume },
                &tokens,
            );
            if let (Some(rect), Some(level)) = (layout.brightness, brightness) {
                let center = (rect.x - 22, rect.y + rect.height as i32 / 2);
                let mut canvas = painter.canvas();
                canvas.circle(center.0 as f32, center.1 as f32, 4.0, tokens.text);
                for ray in 0..8 {
                    let angle = ray as f32 * std::f32::consts::PI / 4.0;
                    let (sin, cos) = angle.sin_cos();
                    canvas.line(
                        (center.0 as f32 + cos * 6.5, center.1 as f32 + sin * 6.5),
                        (center.0 as f32 + cos * 8.5, center.1 as f32 + sin * 8.5),
                        1.4,
                        tokens.text,
                    );
                }
                drop(canvas);
                slider(&mut painter, rect, level, &tokens);
            }
            for (hit, rect) in [(Hit::Settings, layout.settings), (Hit::Power, layout.power)] {
                if hover == Some(hit) {
                    painter.fill(rect, Theme::CONTROL_RADIUS, tokens.hover);
                }
            }
            crate::ui::gear(
                &mut painter.canvas(),
                layout.settings.x + 7,
                layout.settings.y + 7,
                18,
                tokens.text,
                tokens.window,
            );
            icon::power(
                &mut painter.canvas(),
                layout.power.x + 8,
                layout.power.y + 8,
                16,
                tokens.text,
            );
        }
    }
    painter
}
