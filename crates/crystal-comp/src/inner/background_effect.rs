//! `ext_background_effect_manager_v1` and `ext_background_effect_surface_v1` requests.

use super::surface::RegionRect;
use super::{ClientContext, Object, ensure_new_id, error, protocol_error, protocol_error_code};
use crystal_renderer::{GlassRegion, Rect};
use crystal_wayland::{Connection, Message, Reader};
use std::collections::HashMap;
use std::io;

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
        Object::BackgroundEffectManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("background effect target is not a surface"));
                }
                if objects.values().any(
                    |object| matches!(object, Object::BackgroundEffect { surface: s } if *s == Some(surface)),
                ) {
                    return Err(protocol_error_code(error::BACKGROUND_EFFECT_EXISTS, "background_effect_exists: the surface has a background effect"));
                }
                objects.insert(
                    id,
                    Object::BackgroundEffect {
                        surface: Some(surface),
                    },
                );
                connection.register_interface(id, "ext_background_effect_surface_v1");
            }
            _ => {
                return Err(protocol_error(
                    "invalid ext_background_effect_manager_v1 opcode",
                ));
            }
        },
        Object::BackgroundEffect { surface } => {
            let surface = *surface;
            let regions = match message.opcode {
                // destroy: the blur goes with the next commit.
                0 => {
                    objects.remove(&message.sender_id);
                    Vec::new()
                }
                1 => {
                    if surface.is_none() {
                        return Err(protocol_error_code(
                            error::BACKGROUND_EFFECT_SURFACE_DESTROYED,
                            "surface_destroyed: the blur's surface is gone",
                        ));
                    }
                    let region = Reader::new(&message.body).uint()?;
                    match region {
                        0 => Vec::new(),
                        id => match objects.get(&id) {
                            Some(Object::Region { rectangles }) => blur_regions(rectangles),
                            _ => return Err(protocol_error("set_blur_region needs a wl_region")),
                        },
                    }
                }
                _ => {
                    return Err(protocol_error(
                        "invalid ext_background_effect_surface_v1 opcode",
                    ));
                }
            };
            if let Some(surface) = surface
                && let Some(Object::Surface {
                    glass_regions,
                    glass_dirty,
                    ..
                }) = objects.get_mut(&surface)
            {
                *glass_regions = regions;
                *glass_dirty = true;
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

/// A blur region as glass: plain frame glass behind each rectangle, or
/// behind their bounding box when there are more than glass allows.
fn blur_regions(rectangles: &[RegionRect]) -> Vec<GlassRegion> {
    let glass = |(x, y, width, height): RegionRect| GlassRegion {
        rect: Rect {
            x,
            y,
            width,
            height,
        },
        radius: 0,
        kind: crystal_renderer::GlassKind::Frame,
    };
    let rectangles: Vec<RegionRect> = rectangles
        .iter()
        .copied()
        .filter(|&(_, _, width, height)| width > 0 && height > 0)
        .collect();
    if rectangles.len() <= crystal_renderer::MAX_GLASS_REGIONS {
        return rectangles.into_iter().map(glass).collect();
    }
    let left = rectangles.iter().map(|r| r.0).min().unwrap_or(0);
    let top = rectangles.iter().map(|r| r.1).min().unwrap_or(0);
    let right = rectangles
        .iter()
        .map(|r| i64::from(r.0) + i64::from(r.2))
        .max()
        .unwrap_or(0);
    let bottom = rectangles
        .iter()
        .map(|r| i64::from(r.1) + i64::from(r.3))
        .max()
        .unwrap_or(0);
    vec![glass((
        left,
        top,
        (right - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32,
        (bottom - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32,
    ))]
}
