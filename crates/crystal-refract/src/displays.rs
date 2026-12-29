//! Refract › Displays › Arrangement: every screen as a tile, dragged to
//! where it stands so the pointer crosses where the person expects, and
//! each screen's own scale.
//!
//! The compositor reads `display_position:<connector>` (the logical
//! top-left corner, the main display at the origin) and
//! `display_scale:<connector>` (the main display keeps `display_scale`),
//! and lays the screens out again as soon as the config changes.

use crate::gui::{Msg, Refract};
use crate::pages::{Item, section, shown};
use crystal_ui::geom::Point;
use crystal_ui::layout::{Justify, Row};
use crystal_ui::outputs::OutputInfo;
use crystal_ui::widgets::settings::row;
use crystal_ui::widgets::{ArrangedDisplay, Arrangement, ArrangementView, DisplayRect, snap};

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
}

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

/// The preference holding screen `index`'s scale.
fn scale_key(outputs: &[OutputInfo], index: usize) -> String {
    match index {
        0 => "display_scale".into(),
        _ => format!("display_scale:{}", outputs[index].name),
    }
}

/// The preference sending HDR to screen `index`.
fn hdr_key(outputs: &[OutputInfo], index: usize) -> String {
    match index {
        0 => "hdr".into(),
        _ => format!("hdr:{}", outputs[index].name),
    }
}

/// Whether any screen is set to get HDR.
pub(crate) fn any_hdr(config: &crystal_config::Config) -> bool {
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
        self.outputs = outputs.to_vec();
        self.selected = self.selected.min(outputs.len().saturating_sub(1));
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

    /// Ends a drag: the preferences that place every screen beyond the
    /// main one, the main one back at the origin.
    fn drop(&mut self) -> Option<Vec<(String, String)>> {
        let drag = self.drag.take()?;
        if !drag.moved {
            return None;
        }
        let origin = drag.rects[0];
        Some(
            self.outputs
                .iter()
                .zip(&drag.rects)
                .skip(1)
                .map(|(output, rect)| {
                    (
                        format!("display_position:{}", output.name),
                        format!("{},{}", rect.x - origin.x, rect.y - origin.y),
                    )
                })
                .collect(),
        )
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
                let key = scale_key(&self.displays.outputs, self.displays.selected);
                self.save_all(vec![(key, choice)]);
                true
            }
            DisplayMsg::Hdr(on) => {
                let key = hdr_key(&self.displays.outputs, self.displays.selected);
                self.animate_switch(&key, on);
                self.save_all(vec![(key, if on { "on" } else { "off" }.into())]);
                true
            }
        };
        if changed {
            crystal_ui::Redraw::View
        } else {
            crystal_ui::Redraw::None
        }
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
        let key = scale_key(&displays.outputs, displays.selected);
        let config = self.store.current();
        let current = config
            .preferences
            .get(&key)
            .map_or(crystal_config::DISPLAY_SCALE_CHOICES[0], String::as_str);
        let scale = self.picker(
            "Scale",
            "display_arrangement_scale",
            current,
            crystal_config::DISPLAY_SCALE_CHOICES
                .iter()
                .map(|&choice| (choice, Msg::Displays(DisplayMsg::Scale(choice.into())))),
        );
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
        let hdr_key = hdr_key(&displays.outputs, displays.selected);
        let hdr_on = config.preference(&hdr_key, "off") == "on";
        let hdr = if displays.hdr.get(displays.selected) == Some(&true) || hdr_on {
            row(
                "HDR",
                self.switch(&hdr_key, hdr_on, Msg::Displays(DisplayMsg::Hdr(!hdr_on))),
            )
        } else {
            shown("HDR", "This screen does not support HDR")
        };
        Some(section(
            vec![
                Row::new(vec![arrangement])
                    .with_justify(Justify::Center)
                    .node()
                    .fill_width(),
                shown(
                    &format!("Screen {}", displays.selected + 1),
                    if displays.selected == 0 {
                        format!("{} (main)", title(output))
                    } else {
                        title(output).to_owned()
                    },
                ),
                shown("Resolution", mode),
                scale,
                shown(
                    "Active scale",
                    format!("{}%", (output.scale_120() * 100 + 60) / 120),
                ),
                hdr,
            ],
            "Drag the screens to match where they stand on your desk; the pointer moves between them where their edges touch. Select a screen to change its scale or HDR. HDR needs the Automatic renderer and switches immediately.",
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
            Some(vec![("display_position:HDMI-A-1".into(), "-1920,0".into())])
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
        assert_eq!(entries[0].0, "display_position:HDMI-A-1");
        let (x, y) = entries[0].1.split_once(',').unwrap();
        assert_eq!(y, "-1080");
        assert!(x.parse::<i32>().unwrap().abs() < 1920);
    }

    #[test]
    fn a_click_without_a_drag_saves_nothing() {
        let mut displays = two();
        displays.down(centre(&displays, 0));
        assert_eq!(displays.selected, 0);
        assert_eq!(displays.drop(), None);
        assert_eq!(scale_key(&displays.outputs, 0), "display_scale");
        assert_eq!(scale_key(&displays.outputs, 1), "display_scale:HDMI-A-1");
    }
}
