//! The compositor's displays: every `wl_output`, with where it sits on the
//! desktop from `zxdg_output_v1`. Apps that lay displays out (Refract ›
//! Displays) get the list through [`crate::App::on_outputs`]; the others
//! hold a few bytes per display.

use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::io;

/// The most displays followed.
pub const MAX_OUTPUTS: usize = 16;

/// One display as the compositor describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputInfo {
    /// The connector (`HDMI-A-1`, `eDP-1`).
    pub name: String,
    pub description: String,
    /// The current mode in pixels, and its refresh in mHz.
    pub mode: (u32, u32),
    pub refresh_mhz: u32,
    /// The physical size in millimetres (0 when unknown).
    pub physical_mm: (u32, u32),
    /// Where it sits on the desktop and how large it is there (logical).
    pub position: (i32, i32),
    pub logical_size: (u32, u32),
}

impl OutputInfo {
    /// The display's scale (120 = 100%): its pixels over its logical size.
    pub fn scale_120(&self) -> u32 {
        if self.logical_size.0 == 0 {
            return 120;
        }
        (self.mode.0 * 120 + self.logical_size.0 / 2) / self.logical_size.0
    }
}

struct Tracked {
    /// The registry name of its `wl_output` global.
    global: u32,
    output: u32,
    xdg: Option<u32>,
    info: OutputInfo,
}

/// Every bound output, in the order the compositor announced them (the
/// primary first).
#[derive(Default)]
pub(crate) struct Outputs {
    tracked: Vec<Tracked>,
    /// `zxdg_output_manager_v1`, when the compositor has one.
    manager: Option<u32>,
}

impl Outputs {
    pub(crate) fn set_manager(&mut self, manager: u32) {
        self.manager = Some(manager);
    }

    pub(crate) fn owns(&self, id: u32) -> bool {
        self.tracked
            .iter()
            .any(|t| t.output == id || t.xdg == Some(id))
    }

    /// Follows the `wl_output` global `global`, already bound as `output`;
    /// asks for its `zxdg_output_v1` as `xdg` when there is a manager.
    pub(crate) fn add(
        &mut self,
        connection: &mut Connection,
        global: u32,
        output: u32,
        xdg: Option<u32>,
    ) -> io::Result<bool> {
        if self.tracked.len() >= MAX_OUTPUTS || self.tracked.iter().any(|t| t.global == global) {
            return Ok(false);
        }
        let xdg = match (self.manager, xdg) {
            (Some(manager), Some(xdg)) => {
                connection.send(manager, 1, Arguments::new().new_id(xdg).object(output))?;
                Some(xdg)
            }
            _ => None,
        };
        self.tracked.push(Tracked {
            global,
            output,
            xdg,
            info: OutputInfo::default(),
        });
        Ok(true)
    }

    /// The global `global` went: forgets its output. Returns the object ids
    /// to free (the `wl_output` and its `zxdg_output_v1`) when it was one.
    pub(crate) fn remove(
        &mut self,
        connection: &mut Connection,
        global: u32,
    ) -> io::Result<Option<Vec<u32>>> {
        let Some(index) = self.tracked.iter().position(|t| t.global == global) else {
            return Ok(None);
        };
        let gone = self.tracked.remove(index);
        let mut ids = Vec::new();
        if let Some(xdg) = gone.xdg {
            connection.send(xdg, 0, Arguments::new())?;
            ids.push(xdg);
        }
        // wl_output.release (version 3+; every output is bound at 4).
        connection.send(gone.output, 0, Arguments::new())?;
        ids.push(gone.output);
        Ok(Some(ids))
    }

    /// Reads an event of a followed output. Returns whether the list is
    /// complete again (`done`), so the app should see it.
    pub(crate) fn observe(&mut self, message: &Message) -> io::Result<bool> {
        let id = message.sender_id;
        let Some(tracked) = self
            .tracked
            .iter_mut()
            .find(|t| t.output == id || t.xdg == Some(id))
        else {
            return Ok(false);
        };
        let info = &mut tracked.info;
        let mut reader = Reader::new(&message.body);
        if tracked.output == id {
            match message.opcode {
                // geometry: x, y, mm width, mm height, subpixel, make, model, transform
                0 => {
                    let _ = (reader.int()?, reader.int()?);
                    info.physical_mm = (reader.int()?.max(0) as u32, reader.int()?.max(0) as u32);
                }
                // mode: flags, width, height, refresh
                1 => {
                    let flags = reader.uint()?;
                    let size = (reader.int()?.max(0) as u32, reader.int()?.max(0) as u32);
                    let refresh = reader.int()?.max(0) as u32;
                    if flags & 1 != 0 {
                        info.mode = size;
                        info.refresh_mhz = refresh;
                    }
                }
                2 => return Ok(true),
                4 => info.name = reader.string()?.to_owned(),
                5 => info.description = reader.string()?.to_owned(),
                _ => {}
            }
        } else {
            match message.opcode {
                0 => info.position = (reader.int()?, reader.int()?),
                1 => info.logical_size = (reader.int()?.max(0) as u32, reader.int()?.max(0) as u32),
                2 => return Ok(true),
                3 if info.name.is_empty() => info.name = reader.string()?.to_owned(),
                _ => {}
            }
        }
        Ok(false)
    }

    /// Every display described so far, the primary first.
    pub(crate) fn list(&self) -> Vec<OutputInfo> {
        self.tracked
            .iter()
            .filter(|t| t.info.mode.0 > 0)
            .map(|t| t.info.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_pixels_over_logical_size() {
        let info = OutputInfo {
            mode: (3840, 2160),
            logical_size: (1920, 1080),
            ..OutputInfo::default()
        };
        assert_eq!(info.scale_120(), 240);
        let info = OutputInfo {
            mode: (2560, 1440),
            logical_size: (2048, 1152),
            ..OutputInfo::default()
        };
        assert_eq!(info.scale_120(), 150);
    }
}
