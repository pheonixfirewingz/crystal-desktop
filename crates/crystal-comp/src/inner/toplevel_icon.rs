//! `xdg_toplevel_icon_manager_v1` and `xdg_toplevel_icon_v1` requests.

use super::{
    Buffer, ClientContext, MAX_TOPLEVEL_ICON_BUFFER, Object, TITLEBAR_ICON_PIXELS,
    TOPLEVEL_ICON_PIXELS, WindowIcon, error, protocol_error, protocol_error_code, read_buffer_rows,
    read_new_id,
};
use crystal_wayland::{Connection, Message, Reader};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    _context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::ToplevelIconManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "xdg_toplevel_icon_v1");
                objects.insert(
                    id,
                    Object::ToplevelIcon {
                        name: None,
                        buffers: Vec::new(),
                        immutable: false,
                    },
                );
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let toplevel = reader.uint()?;
                let icon = reader.uint()?;
                if !matches!(objects.get(&toplevel), Some(Object::XdgToplevel { .. })) {
                    return Err(protocol_error(
                        "toplevel icon target is not an xdg_toplevel",
                    ));
                }
                let resolved = if icon == 0 {
                    None
                } else {
                    let Some(Object::ToplevelIcon {
                        name,
                        buffers,
                        immutable,
                    }) = objects.get_mut(&icon)
                    else {
                        return Err(protocol_error(
                            "toplevel icon is not an xdg_toplevel_icon_v1",
                        ));
                    };
                    *immutable = true;
                    let name = name.clone();
                    let buffers = buffers.clone();
                    load_toplevel_icon(objects, name, &buffers)?
                };
                if let Some(Object::XdgToplevel { icon, .. }) = objects.get_mut(&toplevel) {
                    *icon = Some(resolved);
                }
            }
            _ => {
                return Err(protocol_error(
                    "invalid xdg_toplevel_icon_manager_v1 opcode",
                ));
            }
        },
        Object::ToplevelIcon {
            name,
            buffers,
            immutable,
        } => {
            if message.opcode != 0 && *immutable {
                return Err(protocol_error_code(
                    error::TOPLEVEL_ICON_IMMUTABLE,
                    "xdg_toplevel_icon_v1 is immutable",
                ));
            }
            match message.opcode {
                0 => {
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let value = Reader::new(&message.body).string()?;
                    if value.is_empty() || value.len() > 256 {
                        return Err(protocol_error("invalid toplevel icon name"));
                    }
                    *name = Some(value.to_owned());
                }
                2 => {
                    let mut reader = Reader::new(&message.body);
                    let buffer = reader.uint()?;
                    let scale = reader.int()?;
                    if buffers.len() >= 16 {
                        return Err(protocol_error("too many toplevel icon buffers"));
                    }
                    let mut entries = std::mem::take(buffers);
                    let size = match objects.get(&buffer) {
                        Some(Object::Buffer(shm))
                            if shm.width == shm.height
                                && shm.width <= MAX_TOPLEVEL_ICON_BUFFER
                                && scale >= 1 =>
                        {
                            shm.width
                        }
                        _ => {
                            return Err(protocol_error_code(
                                error::TOPLEVEL_ICON_INVALID_BUFFER,
                                "invalid toplevel icon buffer",
                            ));
                        }
                    };
                    // A buffer of the same size and scale replaces the old one.
                    entries.retain(|&(old, old_scale)| {
                        old_scale != scale
                            || !matches!(objects.get(&old), Some(Object::Buffer(b)) if b.width == size)
                    });
                    entries.push((buffer, scale));
                    if let Some(Object::ToplevelIcon { buffers, .. }) =
                        objects.get_mut(&message.sender_id)
                    {
                        *buffers = entries;
                    }
                }
                _ => return Err(protocol_error("invalid xdg_toplevel_icon_v1 opcode")),
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

/// Resolves an `xdg_toplevel_icon_v1` when it is assigned (its buffers are
/// immutable from then on): the buffer that best fits
/// [`TOPLEVEL_ICON_PIXELS`] is read once and shrunk. `None` for an empty
/// icon, which resets the toplevel to its default icon.
fn load_toplevel_icon(
    objects: &HashMap<u32, Object>,
    name: Option<String>,
    buffers: &[(u32, i32)],
) -> io::Result<Option<Arc<WindowIcon>>> {
    let mut best: Option<&Buffer> = None;
    for (buffer, _) in buffers {
        let Some(Object::Buffer(buffer)) = objects.get(buffer) else {
            return Err(protocol_error_code(
                error::TOPLEVEL_ICON_NO_BUFFER,
                "toplevel icon buffer was destroyed",
            ));
        };
        // The smallest buffer at least the wanted size, else the largest.
        let better = best.is_none_or(|current| {
            let wanted = TOPLEVEL_ICON_PIXELS;
            match (current.width >= wanted, buffer.width >= wanted) {
                (true, true) => buffer.width < current.width,
                (false, false) => buffer.width > current.width,
                (current_fits, _) => !current_fits,
            }
        });
        if better {
            best = Some(buffer);
        }
    }
    if name.is_none() && best.is_none() {
        return Ok(None);
    }
    let (size, pixels, titlebar) = match best {
        Some(buffer) => {
            let side = buffer.width as usize;
            let mut source = vec![0u32; side * side];
            read_buffer_rows(buffer, &mut source, (side, (0, 0)), 0..side, 0..side)?;
            if !buffer.argb {
                for pixel in &mut source {
                    *pixel |= 0xff00_0000;
                }
            }
            let size = buffer.width.min(TOPLEVEL_ICON_PIXELS);
            let pixels = if size == buffer.width {
                source.clone()
            } else {
                crystal_renderer::downscale_argb_box(
                    &source,
                    buffer.width,
                    buffer.width,
                    size,
                    size,
                )
            };
            let titlebar = crystal_renderer::downscale_argb_box(
                &source,
                buffer.width,
                buffer.width,
                TITLEBAR_ICON_PIXELS,
                TITLEBAR_ICON_PIXELS,
            );
            (size, Arc::from(pixels), Some(Arc::from(titlebar)))
        }
        None => (0, Arc::from(Vec::new()), None),
    };
    Ok(Some(Arc::new(WindowIcon {
        name,
        size,
        pixels,
        titlebar,
    })))
}
