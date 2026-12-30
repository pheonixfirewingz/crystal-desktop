//! Every display's taskbar. The compositor says where each display is and
//! which workspace it shows (`crystal_shell_v1.screens`); the primary's
//! taskbar is the run loop's own surface, every other display gets one of
//! its own, placed along that display's bottom edge.

use crate::{Shell, TASKBAR, protocol};
use crystal_ui::{Redraw, SurfaceId, UpdateCx};

/// Taskbars of displays beyond the primary: `SurfaceId(FIRST + index)`.
const FIRST: u32 = 100;
/// The most displays given a taskbar.
pub const MAX_SCREENS: usize = 16;

/// One display, in logical coordinates (the primary at 0, 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// The workspace it shows.
    pub workspace: u32,
}

/// Reads a `screens` event: the focused display and every display.
pub fn parse(body: &[u8]) -> std::io::Result<(usize, Vec<Screen>)> {
    let mut reader = crystal_wayland::Reader::new(body);
    let focused = reader.uint()? as usize;
    let bytes = reader.array()?;
    let values: Vec<i32> = bytes
        .chunks_exact(4)
        .map(|chunk| i32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    let screens = values
        .chunks_exact(5)
        .take(MAX_SCREENS)
        .map(|value| Screen {
            x: value[0],
            y: value[1],
            width: value[2].max(0) as u32,
            height: value[3].max(0) as u32,
            workspace: value[4].max(0) as u32,
        })
        .collect();
    Ok((focused, screens))
}

/// The taskbar surface of display `index` (the primary's is [`TASKBAR`]).
pub const fn taskbar_id(index: usize) -> SurfaceId {
    if index == 0 {
        TASKBAR
    } else {
        SurfaceId(FIRST + index as u32)
    }
}

/// The display whose taskbar `surface` is, if it is one of the extra ones.
pub fn screen_of(surface: SurfaceId) -> Option<usize> {
    let index = surface.0.checked_sub(FIRST)? as usize;
    (1..MAX_SCREENS).contains(&index).then_some(index)
}

impl Shell {
    /// Follows a `screens` event: every display beyond the primary gets a
    /// taskbar along its bottom edge (none on a phone).
    pub(crate) fn on_screens(&mut self, body: &[u8], cx: &mut UpdateCx) -> std::io::Result<()> {
        let (focused, screens) = parse(body)?;
        self.focused_screen = focused.min(screens.len().saturating_sub(1));
        let wanted = if self.compact() {
            1
        } else {
            screens.len().max(1)
        };
        let mapped = self.mapped_screen_bars.max(1);
        let height = self.taskbar_surface_height();
        for index in 1..wanted.max(mapped) {
            let id = taskbar_id(index);
            let Some(&screen) = screens.get(index).filter(|_| index < wanted) else {
                cx.close_surface(id);
                continue;
            };
            let size = (screen.width.max(1), height);
            let place = (screen.x, screen.y + screen.height as i32 - height as i32);
            if index >= mapped {
                cx.open_surface(id, Self::shell_spec(id, protocol::ROLE_PANEL, size, place));
            } else if self.screens.get(index) != Some(&screen) {
                cx.resize_surface(id, size.0, size.1);
                cx.place_surface(id, place.0, place.1);
            }
            cx.invalidate_surface(id, Redraw::View);
        }
        self.mapped_screen_bars = wanted;
        self.screens = screens;
        cx.invalidate_surface(TASKBAR, Redraw::View);
        Ok(())
    }

    /// Redraws every display's taskbar.
    pub(crate) fn invalidate_taskbars(&self, cx: &mut UpdateCx) {
        for index in 0..self.mapped_screen_bars.max(1) {
            cx.invalidate_surface(taskbar_id(index), Redraw::View);
        }
    }

    /// Where panels open: the focused display, in logical coordinates.
    pub(crate) fn panel_screen_rect(&self) -> (i32, i32, u32, u32) {
        match self.screens.get(self.panel_screen) {
            Some(screen) if self.panel_screen > 0 && !self.compact() => {
                (screen.x, screen.y, screen.width, screen.height)
            }
            _ => (0, 0, self.output.0, self.output.1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_are_read_from_the_event() {
        let values = [0, 0, 1920, 1080, 0, 1920, 0, 1920, 1080, 3];
        let bytes: Vec<u8> = values.iter().flat_map(|v: &i32| v.to_ne_bytes()).collect();
        let mut body = Vec::new();
        body.extend(1u32.to_ne_bytes());
        body.extend((bytes.len() as u32).to_ne_bytes());
        body.extend(&bytes);
        let (focused, screens) = parse(&body).unwrap();
        assert_eq!(focused, 1);
        assert_eq!(screens.len(), 2);
        assert_eq!(
            screens[1],
            Screen {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                workspace: 3
            }
        );
        assert_eq!(screen_of(taskbar_id(1)), Some(1));
        assert_eq!(screen_of(TASKBAR), None);
    }
}
