//! Refract › Displays › Arrangement: every screen as a tile, dragged to
//! where it stands so the pointer crosses where the person expects, which
//! one is the main display, and each screen's own scale and HDR.
//!
//! The compositor reads `main_display` (a connector),
//! `display_position:<connector>` (the logical top-left corner, the main
//! display at the origin), and `display_scale:<connector>` and
//! `hdr:<connector>`, and lays the screens out again as soon as the config
//! changes. The plain `display_scale` and `hdr` are the main display's
//! while it has no choice of its own.

use crate::gui::{Msg, Refract};
use crate::pages::{Item, section, shown};
use crystal_config::Config;
use crystal_ui::geom::Point;
use crystal_ui::layout::{Justify, Row};
use crystal_ui::outputs::OutputInfo;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::row;
use crystal_ui::widgets::{
    ArrangedDisplay, Arrangement, ArrangementView, Button, DisplayRect, snap,
};

/// What the arrangement page does.
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayMsg {
    Down(Point),
    Drag(Point),
    Up(Point),
    /// A scale choice for the selected screen.
    Scale(String),
    /// Turns HDR on or off for the selected screen.
    Hdr(bool),
    /// Makes the selected screen the main display.
    MakeMain,
}

/// The per-screen preferences, with what each is when never chosen.
const SCALE: (&str, &str) = ("display_scale", crystal_config::DISPLAY_SCALE_CHOICES[0]);
const HDR: (&str, &str) = ("hdr", "off");

/// A screen being dragged.
#[derive(Clone, Debug, PartialEq)]
struct Drag {
    index: usize,
    /// The view the drag started in, kept so the tiles do not rescale
    /// under the pointer.
    view: ArrangementView,
    /// Where on the screen it was grabbed, in desktop units.
    grab: (f32, f32),
    /// Every screen, the dragged one where it would land now.
    rects: Vec<DisplayRect>,
    moved: bool,
}

/// The page's state.
#[derive(Clone, Debug, Default)]
pub struct Displays {
    /// Every screen the compositor described, the main one first.
    pub outputs: Vec<OutputInfo>,
    pub selected: usize,
    /// Which screens' EDID accepts HDR10 (PQ), by index.
    pub hdr: Vec<bool>,
    drag: Option<Drag>,
}

fn rect_of(output: &OutputInfo) -> DisplayRect {
    DisplayRect::new(
        output.position.0,
        output.position.1,
        output.logical_size.0 as i32,
        output.logical_size.1 as i32,
    )
}

/// Where screen `index`'s choice for `key` is kept: under its connector,
/// or the plain `key` for a main screen that has none there.
fn key_for(
    config: &Config,
    outputs: &[OutputInfo],
    (key, _): (&str, &str),
    index: usize,
) -> String {
    let own = outputs
        .get(index)
        .map(|output| format!("{key}:{}", output.name));
    match own {
        Some(own) if index > 0 || config.preferences.contains_key(&own) => own,
        _ => key.into(),
    }
}

/// Screen `index`'s choice for `key`.
fn value_of<'c>(
    config: &'c Config,
    outputs: &[OutputInfo],
    (key, default): (&str, &'c str),
    index: usize,
) -> &'c str {
    let name = outputs.get(index).map_or("", |output| output.name.as_str());
    config
        .display_preference(key, name, index == 0)
        .unwrap_or(default)
}

/// Whether any screen is set to get HDR.
pub(crate) fn any_hdr(config: &Config) -> bool {
    crystal_config::DisplayColor::from_config(config).any_hdr()
}

/// A screen's name for people: its model, else its connector.
fn title(output: &OutputInfo) -> &str {
    if output.description.is_empty() {
        &output.name
    } else {
        &output.description
    }
}

impl Displays {
    /// New displays arrived; a drag over the old ones ends.
    pub fn set_outputs(&mut self, outputs: &[OutputInfo]) {
        // The selection follows its screen when the order changes.
        let selected = self
            .outputs
            .get(self.selected)
            .and_then(|old| outputs.iter().position(|new| new.name == old.name))
            .unwrap_or(self.selected);
        self.outputs = outputs.to_vec();
        self.selected = selected.min(outputs.len().saturating_sub(1));
        self.drag = None;
    }

    fn rects(&self) -> Vec<DisplayRect> {
        match &self.drag {
            Some(drag) => drag.rects.clone(),
            None => self.outputs.iter().map(rect_of).collect(),
        }
    }

    /// Starts a drag on the screen under `point`, and selects it.
    fn down(&mut self, point: Point) -> bool {
        let rects = self.rects();
        let view = ArrangementView::fit(&rects);
        let Some(index) = view.display_at(&rects, point) else {
            return false;
        };
        let (x, y) = view.to_desktop(point);
        let grab = (x - rects[index].x as f32, y - rects[index].y as f32);
        self.selected = index;
        // One screen has nowhere to go.
        if rects.len() > 1 {
            self.drag = Some(Drag {
                index,
                view,
                grab,
                rects,
                moved: false,
            });
        }
        true
    }

    /// Moves the dragged screen beside the others nearest the pointer.
    fn drag(&mut self, point: Point) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        let (x, y) = drag.view.to_desktop(point);
        let moving = drag.rects[drag.index];
        let wanted = DisplayRect::new(
            (x - drag.grab.0).round() as i32,
            (y - drag.grab.1).round() as i32,
            moving.width,
            moving.height,
        );
        let others: Vec<DisplayRect> = drag
            .rects
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != drag.index)
            .map(|(_, rect)| *rect)
            .collect();
        // Edges line up within ten widget units.
        let align = (10.0 / drag.view.scale).round() as i32;
        let Some(placed) = snap(&others, wanted, align) else {
            return false;
        };
        if placed == moving {
            return false;
        }
        drag.rects[drag.index] = placed;
        drag.moved = true;
        true
    }

    /// Ends a drag: the preferences that place every screen, the main one
    /// back at the origin.
    fn drop(&mut self) -> Option<Vec<(String, String)>> {
        let drag = self.drag.take()?;
        if !drag.moved {
            return None;
        }
        Some(self.positions_for(&drag.rects, 0))
    }

    /// The preferences placing every screen relative to screen `main`.
    fn positions_for(&self, rects: &[DisplayRect], main: usize) -> Vec<(String, String)> {
        let origin = rects[main];
        self.outputs
            .iter()
            .zip(rects)
            .map(|(output, rect)| {
                (
                    format!("display_position:{}", output.name),
                    format!("{},{}", rect.x - origin.x, rect.y - origin.y),
                )
            })
            .collect()
    }

    /// The preferences that make the selected screen the main display. No
    /// screen moves, and each keeps its scale and HDR choice.
    fn make_main(&self, config: &Config) -> Option<Vec<(String, String)>> {
        let main = self.selected;
        if main == 0 {
            return None;
        }
        let output = self.outputs.get(main)?;
        let rects: Vec<DisplayRect> = self.outputs.iter().map(rect_of).collect();
        let mut entries = self.positions_for(&rects, main);
        entries.push(("main_display".into(), output.name.clone()));
        for preference in [SCALE, HDR] {
            // The plain key follows whichever screen is main, so both
            // screens' choices move to their own keys.
            for index in [0, main] {
                entries.push((
                    format!("{}:{}", preference.0, self.outputs[index].name),
                    value_of(config, &self.outputs, preference, index).into(),
                ));
            }
            entries.push((preference.0.into(), preference.1.into()));
        }
        Some(entries)
    }

    /// Selects screen `index` if present.
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.outputs.len() || self.selected == index {
            return false;
        }
        self.selected = index;
        self.drag = None;
        true
    }

    /// Moves the selected screen in direction `(dx, dy)` using the keyboard:
    /// slides along a shared edge when free, or jumps to the opposite side of
    /// its neighbours when pushed into them.
    pub fn nudge(&mut self, dx: i32, dy: i32) -> Option<Vec<(String, String)>> {
        if self.outputs.len() < 2 || (dx == 0 && dy == 0) {
            return None;
        }
        self.drag = None;
        let mut rects = self.rects();
        let moving = rects[self.selected];
        let others: Vec<DisplayRect> = rects
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != self.selected)
            .map(|(_, rect)| *rect)
            .collect();
        let step = 120;
        let slide = DisplayRect::new(
            moving.x + dx * step,
            moving.y + dy * step,
            moving.width,
            moving.height,
        );
        let placed = snap(&others, slide, 0)
            .filter(|&rect| rect != moving)
            .or_else(|| {
                let min_x = others.iter().map(|r| r.x).min().unwrap_or(0);
                let max_x = others.iter().map(|r| r.x + r.width).max().unwrap_or(0);
                let min_y = others.iter().map(|r| r.y).min().unwrap_or(0);
                let max_y = others.iter().map(|r| r.y + r.height).max().unwrap_or(0);
                let jump = DisplayRect::new(
                    match dx.cmp(&0) {
                        std::cmp::Ordering::Less => min_x - moving.width,
                        std::cmp::Ordering::Greater => max_x,
                        std::cmp::Ordering::Equal => moving.x,
                    },
                    match dy.cmp(&0) {
                        std::cmp::Ordering::Less => min_y - moving.height,
                        std::cmp::Ordering::Greater => max_y,
                        std::cmp::Ordering::Equal => moving.y,
                    },
                    moving.width,
                    moving.height,
                );
                snap(&others, jump, 60).filter(|&rect| rect != moving)
            })?;
        rects[self.selected] = placed;
        let entries = self.positions_for(&rects, 0);
        // Update local positions immediately so consecutive key presses build
        // on the new placement even before the compositor's wl_output updates.
        let origin = rects[0];
        for (output, rect) in self.outputs.iter_mut().zip(&rects) {
            output.position = (rect.x - origin.x, rect.y - origin.y);
        }
        Some(entries)
    }
}

impl Refract {
    pub(crate) fn on_displays(&mut self, msg: DisplayMsg) -> crystal_ui::Redraw {
        let changed = match msg {
            DisplayMsg::Down(point) => {
                self.selected = None;
                self.displays.down(point)
            }
            DisplayMsg::Drag(point) => self.displays.drag(point),
            DisplayMsg::Up(_) => match self.displays.drop() {
                Some(entries) => {
                    self.save_all(entries);
                    true
                }
                None => false,
            },
            DisplayMsg::Scale(choice) => {
                self.selected = None;
                let key = self.display_key(SCALE);
                self.save_all(vec![(key, choice)]);
                true
            }
            DisplayMsg::Hdr(on) => {
                let key = self.display_key(HDR);
                self.animate_switch(&key, on);
                self.save_all(vec![(key, if on { "on" } else { "off" }.into())]);
                true
            }
            DisplayMsg::MakeMain => {
                self.selected = None;
                match self.displays.make_main(self.store.current()) {
                    Some(entries) => {
                        self.save_all(entries);
                        true
                    }
                    None => false,
                }
            }
        };
        if changed {
            crystal_ui::Redraw::View
        } else {
            crystal_ui::Redraw::None
        }
    }

    /// Where the selected screen's choice for `preference` is kept.
    fn display_key(&self, preference: (&str, &str)) -> String {
        let displays = &self.displays;
        key_for(
            self.store.current(),
            &displays.outputs,
            preference,
            displays.selected,
        )
    }

    /// The selected screen's scale (the only one's, with one screen).
    pub(crate) fn scale_row(&self) -> Item {
        let displays = &self.displays;
        self.picker(
            "Scale",
            "display_arrangement_scale",
            value_of(
                self.store.current(),
                &displays.outputs,
                SCALE,
                displays.selected,
            ),
            crystal_config::DISPLAY_SCALE_CHOICES
                .iter()
                .map(|&choice| (choice, Msg::Displays(DisplayMsg::Scale(choice.into())))),
        )
    }

    /// Whether the selected screen is set to get HDR.
    pub(crate) fn hdr_on(&self) -> bool {
        let displays = &self.displays;
        value_of(
            self.store.current(),
            &displays.outputs,
            HDR,
            displays.selected,
        ) == "on"
    }

    /// The selected screen's HDR switch.
    pub(crate) fn hdr_row(&self) -> Item {
        let on = self.hdr_on();
        row(
            "HDR",
            self.switch(
                &self.display_key(HDR),
                on,
                Msg::Displays(DisplayMsg::Hdr(!on)),
            ),
        )
    }

    /// Arrangement and scale for computers with more than one screen.
    pub(crate) fn arrangement_section(&self) -> Option<Item> {
        let displays = &self.displays;
        if displays.outputs.len() < 2 {
            return None;
        }
        let rects = displays.rects();
        let view = displays
            .drag
            .as_ref()
            .map_or_else(|| ArrangementView::fit(&rects), |drag| drag.view);
        let tiles = displays
            .outputs
            .iter()
            .zip(&rects)
            .enumerate()
            .map(|(index, (output, rect))| ArrangedDisplay {
                rect: *rect,
                label: (index + 1).to_string(),
                description: format!(
                    "Screen {}: {}{}",
                    index + 1,
                    title(output),
                    if index == 0 { ", main" } else { "" }
                ),
            })
            .collect();
        let arrangement = Arrangement::new(tiles, view, Some(displays.selected))
            .node()
            .on_pointer_down(|point| Msg::Displays(DisplayMsg::Down(point)))
            .on_pointer_drag(|point| Msg::Displays(DisplayMsg::Drag(point)))
            .on_pointer_up(|point| Msg::Displays(DisplayMsg::Up(point)));
        let output = &displays.outputs[displays.selected];
        let mode = if output.refresh_mhz > 0 {
            format!(
                "{} × {} at {} Hz",
                output.mode.0,
                output.mode.1,
                (output.refresh_mhz + 500) / 1000
            )
        } else {
            format!("{} × {}", output.mode.0, output.mode.1)
        };
        let hdr = if displays.hdr.get(displays.selected) == Some(&true) || self.hdr_on() {
            self.hdr_row()
        } else {
            shown("HDR", "This screen does not support HDR")
        };
        let main = if displays.selected == 0 {
            shown("Main display", "This is your main display")
        } else {
            row(
                "Main display",
                Node::button(
                    Button::new("Make this my main display")
                        .on_click(Msg::Displays(DisplayMsg::MakeMain)),
                ),
            )
        };
        Some(section(
            vec![
                Row::new(vec![arrangement])
                    .with_justify(Justify::Center)
                    .node()
                    .fill_width(),
                shown(
                    &format!("Screen {}", displays.selected + 1),
                    title(output).to_owned(),
                ),
                main,
                shown("Resolution", mode),
                self.scale_row(),
                shown(
                    "Active scale",
                    format!("{}%", (output.scale_120() * 100 + 60) / 120),
                ),
                hdr,
            ],
            "Drag the screens (or press 1–9 and Shift+Arrows) to match where they stand on your desk; the pointer moves between them where their edges touch. Select a screen to change its scale or HDR, or to make it the main display: the one with the full taskbar and the login screen. HDR needs the Automatic renderer and switches immediately.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(name: &str, position: (i32, i32), size: (u32, u32)) -> OutputInfo {
        OutputInfo {
            name: name.into(),
            mode: size,
            position,
            logical_size: size,
            ..OutputInfo::default()
        }
    }

    fn two() -> Displays {
        let mut displays = Displays::default();
        displays.set_outputs(&[
            output("eDP-1", (0, 0), (1920, 1080)),
            output("HDMI-A-1", (1920, 0), (1920, 1080)),
        ]);
        displays
    }

    fn centre(displays: &Displays, index: usize) -> Point {
        let rects = displays.rects();
        let tile = ArrangementView::fit(&rects).to_widget(rects[index]);
        Point::new(tile.x + tile.width / 2.0, tile.y + tile.height / 2.0)
    }

    #[test]
    fn dragging_a_screen_left_puts_it_left_of_the_main_one() {
        let mut displays = two();
        let start = centre(&displays, 1);
        assert!(displays.down(start));
        assert_eq!(displays.selected, 1);
        let view = displays.drag.as_ref().unwrap().view;
        // Far to the left of the main screen.
        let left = Point::new(start.x - 3840.0 * view.scale, start.y);
        assert!(displays.drag(left));
        assert_eq!(
            displays.drop(),
            Some(vec![
                ("display_position:eDP-1".into(), "0,0".into()),
                ("display_position:HDMI-A-1".into(), "-1920,0".into())
            ])
        );
    }

    #[test]
    fn dragging_the_main_screen_moves_the_others_instead() {
        let mut displays = two();
        let start = centre(&displays, 0);
        displays.down(start);
        let view = displays.drag.as_ref().unwrap().view;
        // Below the other screen.
        let below = Point::new(start.x + 1920.0 * view.scale, start.y + 1080.0 * view.scale);
        assert!(displays.drag(below));
        let entries = displays.drop().unwrap();
        assert_eq!(entries[1].0, "display_position:HDMI-A-1");
        let (x, y) = entries[1].1.split_once(',').unwrap();
        assert_eq!(y, "-1080");
        assert!(x.parse::<i32>().unwrap().abs() < 1920);
    }

    #[test]
    fn a_click_without_a_drag_saves_nothing() {
        let mut displays = two();
        displays.down(centre(&displays, 0));
        assert_eq!(displays.selected, 0);
        assert_eq!(displays.drop(), None);
        let config = Config::default();
        let key = |index| key_for(&config, &displays.outputs, SCALE, index);
        assert_eq!(key(0), "display_scale");
        assert_eq!(key(1), "display_scale:HDMI-A-1");
    }

    #[test]
    fn a_new_main_display_moves_no_screen_and_keeps_every_choice() {
        let mut displays = two();
        let mut config = Config::default();
        for (key, value) in [("display_scale", "150%"), ("hdr:HDMI-A-1", "on")] {
            config.preferences.insert(key.into(), value.into());
        }
        // The main display already is.
        assert_eq!(displays.make_main(&config), None);
        assert!(displays.select(1));
        for (key, value) in displays.make_main(&config).unwrap() {
            config.preferences.insert(key, value);
        }
        assert_eq!(config.main_display(), Some("HDMI-A-1"));
        assert_eq!(config.preference("display_position:eDP-1", ""), "-1920,0");
        assert_eq!(config.preference("display_position:HDMI-A-1", ""), "0,0");
        // The compositor lists the new main display first; the selection
        // stays on it.
        displays.set_outputs(&[
            output("HDMI-A-1", (0, 0), (1920, 1080)),
            output("eDP-1", (-1920, 0), (1920, 1080)),
        ]);
        assert_eq!(displays.selected, 0);
        let value = |preference, index| value_of(&config, &displays.outputs, preference, index);
        assert_eq!((value(SCALE, 0), value(HDR, 0)), ("Auto", "on"));
        assert_eq!((value(SCALE, 1), value(HDR, 1)), ("150%", "off"));
        assert_eq!(
            key_for(&config, &displays.outputs, SCALE, 0),
            "display_scale:HDMI-A-1"
        );
    }

    #[test]
    fn keyboard_nudge_hops_across_neighbours_and_slides_along_shared_edges() {
        let mut displays = two();
        assert!(displays.select(1));
        assert_eq!(displays.selected, 1);
        // Pushing left from the right side hops screen 2 to the left of screen 1.
        assert_eq!(
            displays.nudge(-1, 0),
            Some(vec![
                ("display_position:eDP-1".into(), "0,0".into()),
                ("display_position:HDMI-A-1".into(), "-1920,0".into())
            ])
        );
        // Pushing down slides screen 2 down along the shared vertical edge.
        assert_eq!(
            displays.nudge(0, 1),
            Some(vec![
                ("display_position:eDP-1".into(), "0,0".into()),
                ("display_position:HDMI-A-1".into(), "-1920,120".into())
            ])
        );
        // Pushing right hops back to the right side of screen 1.
        let right = displays.nudge(1, 0).unwrap();
        assert_eq!(right[1].0, "display_position:HDMI-A-1");
        assert!(right[1].1.starts_with("1920,"));
    }
}
