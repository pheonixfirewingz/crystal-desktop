//! Wayland client request dispatch. [`dispatch`] routes each request to
//! its protocol's module (`registry`, `surface`, `xdg_shell`, `seat`,
//! `data_device`, `crystal_shell`, and the rest) and handles the small
//! protocols itself, with the extensions and dma-buf below.

use super::subsurface;
use super::{
    ClientContext, ClipboardEvent, DmabufPlane, DmabufSupport, InputHub, MAX_DMABUF_EXTENT,
    MAX_TOPLEVEL_TAG, Object, PrimarySourceUse, RoutedInput, SecurityContext, SelectionDescriptor,
    SurfaceKind, SurfaceRole, SurfaceSnapshot, WindowIcon, color_management, content_rect,
    dispatch_a11y_consumer, dispatch_a11y_provider, ensure_descriptor_room, ensure_new_id, error,
    follow_anchors, frame_of, input_method, popup_focus, presentation_hints, protocol,
    protocol_error, protocol_error_code, queue_input, read_new_id, retire_dmabuf, send_xdg_output,
    set_keyboard_focus, sync_wm_to_surfaces_and_configure, unpack_size, with_a11y,
    xdg_role_surface,
};
use crate::desktop::ClientBuffer;
use crate::sync::Locked;
use crate::wm;
use crystal_renderer::icon::CursorShape;
use crystal_renderer::{GlassRegion, ScrolledPixels};
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    match objects.get(&message.sender_id) {
        Some(Object::A11yProvider) => {
            return dispatch_a11y_provider(connection, objects, message, context);
        }
        Some(Object::A11yConsumer) => {
            return dispatch_a11y_consumer(&message, context);
        }
        Some(Object::A11yBridge) => {
            return super::a11y_dispatch::dispatch_a11y_bridge(
                connection, objects, message, context,
            );
        }
        _ => {}
    }
    let sender_id = message.sender_id;
    let object = objects
        .get_mut(&sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::Display | Object::Registry => {
            super::registry::dispatch(connection, objects, message, context)?;
        }
        // Handled before the object was looked up mutably.
        Object::A11yProvider | Object::A11yConsumer | Object::A11yBridge => {
            return Err(protocol_error("unexpected a11y dispatch"));
        }
        Object::Compositor { .. } | Object::Surface { .. } | Object::Region { .. } => {
            super::surface::dispatch(connection, objects, message, context)?;
        }
        Object::Shm { .. }
        | Object::Pool { .. }
        | Object::Buffer(_)
        | Object::SinglePixelBuffer { .. } => {
            // A destroyed buffer is not released; its id may come back.
            if message.opcode == 0 && context.held_release == Some(sender_id) {
                context.held_release = None;
            }
            super::shm::dispatch(connection, objects, message)?;
        }
        Object::Callback => return Err(protocol_error("callback accepts no requests")),
        Object::XdgWmBase { .. }
        | Object::XdgSurface { .. }
        | Object::XdgPositioner(_)
        | Object::XdgToplevel { .. }
        | Object::XdgPopup { .. } => {
            super::xdg_shell::dispatch(connection, objects, message, context)?;
        }
        Object::Seat { .. }
        | Object::Touch { .. }
        | Object::PointerGestures { .. }
        | Object::GestureSwipe { .. }
        | Object::GesturePinch { .. }
        | Object::GestureHold { .. }
        | Object::Pointer { .. }
        | Object::Keyboard { .. } => {
            super::seat::dispatch(connection, objects, message, context)?;
        }
        Object::TabletManager | Object::TabletSeat | Object::Tablet | Object::TabletTool { .. } => {
            super::tablet::request(connection, objects, context, &message)?;
        }
        Object::Output { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_output request"));
            }
        }
        Object::Subcompositor => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                let parent = reader.uint()?;
                ensure_new_id(objects, id)?;
                if surface == parent {
                    return Err(protocol_error_code(
                        error::SUBCOMPOSITOR_BAD_PARENT,
                        "subsurface cannot parent itself",
                    ));
                }
                if !matches!(objects.get(&parent), Some(Object::Surface { .. })) {
                    return Err(protocol_error_code(
                        error::SUBCOMPOSITOR_BAD_PARENT,
                        "subsurface parent is not a surface",
                    ));
                }
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error_code(
                        error::SUBCOMPOSITOR_BAD_SURFACE,
                        "subsurface target is not a surface",
                    ));
                };
                if role.is_some() {
                    return Err(protocol_error_code(
                        error::SUBCOMPOSITOR_BAD_SURFACE,
                        "surface already has a role",
                    ));
                }
                *role = Some(SurfaceRole::Subsurface(id));
                connection.register_interface(id, "wl_subsurface");
                objects.insert(
                    id,
                    Object::Subsurface {
                        surface,
                        parent,
                        x: 0,
                        y: 0,
                        pending_position: None,
                        synchronized: true,
                    },
                );
                subsurface::stack_new_child(context, parent, surface);
                // If the client committed a buffer to this wl_surface before
                // assigning the subsurface role (Firefox/Tor Browser), drop
                // any premature window-manager tile entry it created.
                unmap_surface(context, surface);
            }
            _ => return Err(protocol_error("invalid wl_subcompositor opcode")),
        },
        Object::Subsurface {
            surface,
            parent,
            pending_position,
            synchronized,
            ..
        } => match message.opcode {
            0 => {
                let surface = *surface;
                objects.remove(&message.sender_id);
                if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) {
                    *role = None;
                }
                subsurface::end_subsurface(connection, objects, context, surface)?;
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                *pending_position = Some((reader.int()?, reader.int()?));
            }
            2 | 3 => {
                let (surface, parent) = (*surface, *parent);
                let sibling = Reader::new(&message.body).uint()?;
                if !matches!(objects.get(&sibling), Some(Object::Surface { .. })) {
                    return Err(protocol_error_code(
                        error::SUBSURFACE_BAD_SURFACE,
                        "subsurface sibling is not a surface",
                    ));
                }
                subsurface::restack_child(context, parent, surface, sibling, message.opcode == 2)?;
            }
            4 => *synchronized = true,
            5 => *synchronized = false,
            _ => return Err(protocol_error("invalid wl_subsurface opcode")),
        },
        Object::DecorationManager | Object::ToplevelDecoration { .. } => {
            super::decoration::dispatch(connection, objects, message, context)?;
        }
        Object::ColorRepresentationManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "color representation target is not a surface",
                    ));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::ColorRepresentation { surface: s } if *s == Some(surface))
                }) {
                    return Err(protocol_error_code(error::COLOR_REPRESENTATION_SURFACE_EXISTS, "surface_exists: the surface has a color representation"));
                }
                objects.insert(
                    id,
                    Object::ColorRepresentation {
                        surface: Some(surface),
                    },
                );
                connection.register_interface(id, "wp_color_representation_surface_v1");
            }
            _ => {
                return Err(protocol_error(
                    "invalid wp_color_representation_manager_v1 opcode",
                ));
            }
        },
        // Only what was advertised is accepted, and every format Crystal
        // takes is RGB, so a commit can never mismatch: nothing to store.
        Object::ColorRepresentation { surface } => {
            let inert = surface.is_none();
            let mut reader = Reader::new(&message.body);
            match message.opcode {
                // The common tail below sends `delete_id`.
                0 => {
                    objects.remove(&message.sender_id);
                }
                _ if inert => {
                    return Err(protocol_error_code(
                        error::COLOR_REPRESENTATION_INERT,
                        "inert: the surface is gone",
                    ));
                }
                1 if reader.uint()? == 0 => {}
                1 => {
                    return Err(protocol_error_code(
                        error::COLOR_REPRESENTATION_ALPHA_MODE,
                        "alpha_mode: only premultiplied electrical alpha",
                    ));
                }
                2 if (reader.uint()?, reader.uint()?) == (1, 1) => {}
                2 => {
                    return Err(protocol_error_code(
                        error::COLOR_REPRESENTATION_COEFFICIENTS,
                        "coefficients: only identity, full range",
                    ));
                }
                3 if (1..=6).contains(&reader.uint()?) => {}
                3 => {
                    return Err(protocol_error_code(
                        error::COLOR_REPRESENTATION_CHROMA_LOCATION,
                        "chroma_location: invalid chroma location",
                    ));
                }
                _ => {
                    return Err(protocol_error(
                        "invalid wp_color_representation_surface_v1 opcode",
                    ));
                }
            }
        }
        Object::BackgroundEffectManager | Object::BackgroundEffect { .. } => {
            super::background_effect::dispatch(connection, objects, message, context)?;
        }
        Object::InputTimestampsManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            // get_keyboard_timestamps, get_pointer_timestamps,
            // get_touch_timestamps.
            1..=3 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let target = reader.uint()?;
                ensure_new_id(objects, id)?;
                let valid = matches!(
                    (message.opcode, objects.get(&target)),
                    (1, Some(Object::Keyboard { .. }))
                        | (2, Some(Object::Pointer { .. }))
                        | (3, Some(Object::Touch { .. }))
                );
                if !valid {
                    return Err(protocol_error("input timestamps target has the wrong type"));
                }
                objects.insert(id, Object::InputTimestamps { target });
                connection.register_interface(id, "zwp_input_timestamps_v1");
                context.timestamp_objects += 1;
            }
            _ => {
                return Err(protocol_error(
                    "invalid zwp_input_timestamps_manager_v1 opcode",
                ));
            }
        },
        Object::InputTimestamps { .. } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
                context.timestamp_objects = context.timestamp_objects.saturating_sub(1);
            }
            _ => return Err(protocol_error("invalid zwp_input_timestamps_v1 opcode")),
        },
        Object::ForeignExporter { v2 } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let v2 = *v2;
                super::foreign::export(connection, objects, context, &message.body, v2)?;
            }
            _ => return Err(protocol_error("invalid zxdg_exporter opcode")),
        },
        Object::ForeignImporter { v2 } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let v2 = *v2;
                super::foreign::import(connection, objects, context, &message.body, v2)?;
            }
            _ => return Err(protocol_error("invalid zxdg_importer opcode")),
        },
        Object::ForeignExported { handle, .. } => match message.opcode {
            0 => {
                let handle = std::mem::take(handle);
                objects.remove(&message.sender_id);
                super::foreign::unexport(context, &handle);
            }
            _ => return Err(protocol_error("invalid zxdg_exported opcode")),
        },
        Object::ForeignImported { .. } => match message.opcode {
            0 => super::foreign::unimport(objects, context, message.sender_id),
            1 => super::foreign::set_parent_of(objects, context, message.sender_id, &message.body)?,
            _ => return Err(protocol_error("invalid zxdg_imported opcode")),
        },
        Object::FifoManager | Object::CommitTimingManager => {
            let timer = matches!(
                objects.get(&message.sender_id),
                Some(Object::CommitTimingManager)
            );
            match message.opcode {
                0 => {
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let mut reader = Reader::new(&message.body);
                    let id = reader.uint()?;
                    let surface = reader.uint()?;
                    ensure_new_id(objects, id)?;
                    super::fifo::ensure_unique(objects, surface, timer)?;
                    let surface = Some(surface);
                    let (object, interface) = if timer {
                        (Object::CommitTimer { surface }, "wp_commit_timer_v1")
                    } else {
                        (Object::Fifo { surface }, "wp_fifo_v1")
                    };
                    objects.insert(id, object);
                    connection.register_interface(id, interface);
                }
                _ => {
                    return Err(protocol_error(
                        "invalid fifo or commit timing manager opcode",
                    ));
                }
            }
        }
        Object::Fifo { surface } => match message.opcode {
            0 | 1 => {
                let surface = *surface;
                super::fifo::barrier(context, surface, message.opcode == 1)?;
            }
            2 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid wp_fifo_v1 opcode")),
        },
        Object::CommitTimer { surface } => match message.opcode {
            0 => {
                let surface = *surface;
                super::fifo::set_timestamp(context, surface, &message.body)?;
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid wp_commit_timer_v1 opcode")),
        },
        Object::PointerWarp => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let pointer = reader.uint()?;
                let x = f64::from(reader.int()?) / 256.0;
                let y = f64::from(reader.int()?) / 256.0;
                let serial = reader.uint()?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. }))
                    || !matches!(objects.get(&pointer), Some(Object::Pointer { .. }))
                {
                    return Err(protocol_error("warp_pointer needs a surface and a pointer"));
                }
                super::constraints::warp(context, surface, x, y, serial);
            }
            _ => return Err(protocol_error("invalid wp_pointer_warp_v1 opcode")),
        },
        Object::XdgOutputManager { version } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let output = reader.uint()?;
                ensure_new_id(objects, id)?;
                let Some(&Object::Output {
                    version: output_version,
                    head,
                }) = objects.get(&output)
                else {
                    return Err(protocol_error("get_xdg_output of a non-output"));
                };
                objects.insert(id, Object::XdgOutput { output, version });
                connection.register_interface(id, "zxdg_output_v1");
                if let Some(state) = super::events::OutputState::of_head(context, head) {
                    send_xdg_output(connection, id, version, &state, true)?;
                }
                // Version 3 ends the set with the output's own done.
                if version >= 3 && output_version >= 2 {
                    connection.send(output, 2, Arguments::new())?;
                }
            }
            _ => return Err(protocol_error("invalid zxdg_output_manager_v1 opcode")),
        },
        Object::XdgOutput { .. } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid zxdg_output_v1 opcode")),
        },
        Object::Fixes => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            // `destroy_registry`: no more events on it, and its id is free.
            1 => {
                let registry = Reader::new(&message.body).uint()?;
                if !matches!(objects.get(&registry), Some(Object::Registry)) {
                    return Err(protocol_error(
                        "wl_fixes.destroy_registry of a non-registry",
                    ));
                }
                objects.remove(&registry);
                connection.unregister_interface(registry);
                connection.send(1, 1, Arguments::new().uint(registry))?;
            }
            // `ack_global_remove` (version 2): accepts any global name
            // withdrawn via `wl_registry.global_remove` on this connection.
            2 => {
                let name = Reader::new(&message.body).uint()?;
                match context.removed_globals.get_mut(&name) {
                    Some(count) if *count > 1 => *count -= 1,
                    Some(_) => {
                        context.removed_globals.remove(&name);
                    }
                    None => {
                        return Err(protocol_error_code(
                            error::FIXES_INVALID_ACK_REMOVE,
                            "invalid_ack_remove: global was not removed",
                        ));
                    }
                }
            }
            _ => return Err(protocol_error("invalid wl_fixes opcode")),
        },
        Object::Presentation => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let id = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "presentation feedback target is not a surface",
                    ));
                }
                connection.register_interface(id, "wp_presentation_feedback");
                objects.insert(id, Object::PresentationFeedback);
                context
                    .feedback_requests
                    .entry(surface)
                    .or_default()
                    .push(id);
            }
            _ => return Err(protocol_error("invalid wp_presentation opcode")),
        },
        Object::PresentationFeedback => {
            return Err(protocol_error(
                "wp_presentation_feedback accepts no requests",
            ));
        }
        Object::ContentTypeManager
        | Object::ContentType { .. }
        | Object::TearingControlManager
        | Object::TearingControl { .. } => {
            presentation_hints::dispatch(connection, objects, &message, &mut context.hints)?;
        }
        Object::AlphaModifier | Object::AlphaModifierSurface { .. } => {
            super::alpha_modifier::dispatch(connection, objects, message, context)?;
        }
        Object::ToplevelTagManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 | 2 => {
                let mut reader = Reader::new(&message.body);
                let toplevel = reader.uint()?;
                let text = reader.string()?;
                let Some(Object::XdgToplevel { tag, .. }) = objects.get_mut(&toplevel) else {
                    return Err(protocol_error(
                        "xdg_toplevel_tag_manager_v1 target is not an xdg_toplevel",
                    ));
                };
                // The description is for people choosing a rule; Crystal
                // has no rules editor yet, so only the tag is kept.
                if message.opcode == 1 {
                    let mut end = text.len().min(MAX_TOPLEVEL_TAG);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    tag.clear();
                    tag.push_str(&text[..end]);
                }
            }
            _ => {
                return Err(protocol_error("invalid xdg_toplevel_tag_manager_v1 opcode"));
            }
        },
        Object::SystemBell => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let surface = Reader::new(&message.body).uint()?;
                if surface != 0 && !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "xdg_system_bell_v1 target is not a wl_surface",
                    ));
                }
                // Rings between two shell updates sound once.
                let mut hub = context.input.locked();
                hub.system_bell = Some((context.client_id, surface));
                if hub.visual_bell {
                    hub.bell_flash = true;
                    drop(hub);
                    context.bell.ring_compositor();
                }
            }
            _ => return Err(protocol_error("invalid xdg_system_bell_v1 opcode")),
        },
        Object::SessionManager { .. } | Object::Session { .. } | Object::ToplevelSession { .. } => {
            super::session_manager::dispatch(connection, objects, message, context)?;
        }
        Object::WmDialog | Object::Dialog { .. } => {
            super::wm_dialog::dispatch(connection, objects, message, context)?;
        }
        Object::ToplevelIconManager | Object::ToplevelIcon { .. } => {
            super::toplevel_icon::dispatch(connection, objects, message, context)?;
        }
        Object::ToplevelDragManager | Object::ToplevelDrag { .. } => {
            super::toplevel_drag::dispatch(connection, objects, message, context)?;
        }
        Object::Viewporter | Object::Viewport { .. } => {
            super::viewporter::dispatch(connection, objects, message, context)?;
        }
        Object::DataDeviceManager { .. }
        | Object::DataSource { .. }
        | Object::DataDevice { .. }
        | Object::DataOffer { .. } => {
            super::data_device::dispatch(connection, objects, message, context)?;
        }
        Object::CrystalShell { .. } => {
            super::crystal_shell::dispatch(connection, objects, message, context)?;
        }
        Object::CrystalTheme { .. } => match message.opcode {
            protocol::THEME_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_theme_v1 opcode")),
        },
        Object::CrystalCapture => {
            super::crystal_capture::dispatch(connection, objects, message, context)?;
        }
        Object::CaptureLauncher => {
            super::crystal_capture::dispatch_launcher(connection, objects, &message, context)?;
        }
        Object::AgentLauncher { .. } => {
            super::agent_launcher::dispatch(connection, objects, message, context)?;
        }
        Object::CrystalGlass => match message.opcode {
            protocol::GLASS_REQ_SET_REGIONS => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let raw = reader.array()?;
                let regions = GlassRegion::decode_slice(raw)
                    .ok_or_else(|| protocol_error("invalid crystal_glass_v1 region array"))?;
                let Some(Object::Surface {
                    glass_regions,
                    glass_dirty,
                    ..
                }) = objects.get_mut(&surface)
                else {
                    return Err(protocol_error("glass region target is not a surface"));
                };
                *glass_regions = regions;
                *glass_dirty = true;
            }
            protocol::GLASS_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_glass_v1 opcode")),
        },
        Object::CrystalScroll => match message.opcode {
            protocol::SCROLL_REQ_SCROLLED => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let scrolled = ScrolledPixels::decode(reader.array()?)
                    .ok_or_else(|| protocol_error("invalid crystal_scroll_v1 scroll array"))?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("scroll target is not a surface"));
                }
                context
                    .surface_index
                    .pending_scrolled
                    .insert(surface, scrolled);
            }
            protocol::SCROLL_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_scroll_v1 opcode")),
        },
        Object::LinuxDmabuf { .. }
        | Object::DmabufParams { .. }
        | Object::DmabufFeedback { .. }
        | Object::DmabufBuffer(_) => dispatch_dmabuf(connection, objects, message, context)?,
        Object::ColorManager { .. }
        | Object::ColorOutput { .. }
        | Object::ColorSurface { .. }
        | Object::ColorFeedback { .. }
        | Object::ColorParams(_)
        | Object::ImageDescription { .. }
        | Object::FrogColorManager
        | Object::FrogColorSurface(_) => {
            color_management::dispatch(connection, objects, &message, context)?;
        }
        Object::TextInputManager { .. }
        | Object::TextInput(_)
        | Object::InputMethodManager
        | Object::InputMethod(_)
        | Object::InputPopup { .. }
        | Object::InputMethodGrab { .. }
        | Object::VirtualKeyboardManager
        | Object::VirtualKeyboard { .. } => {
            input_method::dispatch(connection, objects, message, context)?;
        }
        Object::FractionalScaleManager | Object::FractionalScale { .. } => {
            dispatch_fractional_scale(connection, objects, message, context)?;
        }
        Object::SinglePixelBufferManager => {
            dispatch_single_pixel_buffer(connection, objects, message)?;
        }
        Object::CursorShapeManager { .. } | Object::CursorShapeDevice { .. } => {
            dispatch_cursor_shape(connection, objects, message, context)?;
        }
        Object::XdgActivation | Object::XdgActivationToken { .. } => {
            dispatch_activation(connection, objects, message, context)?;
        }
        Object::PrimarySelectionManager
        | Object::PrimarySelectionSource { .. }
        | Object::PrimarySelectionDevice
        | Object::PrimarySelectionOffer { .. } => {
            dispatch_primary_selection(connection, objects, message, context)?;
        }
        Object::SecurityContextManager | Object::SecurityContext { .. } => {
            dispatch_security_context(connection, objects, message, context)?;
        }
        Object::IdleInhibitManager | Object::IdleInhibitor { .. } => {
            dispatch_idle_inhibit(connection, objects, message, context)?;
        }
        Object::RelativePointerManager | Object::RelativePointer => {
            dispatch_relative_pointer(connection, objects, message)?;
        }
        Object::PointerConstraints
        | Object::LockedPointer { .. }
        | Object::ConfinedPointer { .. } => {
            dispatch_pointer_constraints(connection, objects, message, context)?;
        }
        Object::KeyboardShortcutsInhibitManager | Object::KeyboardShortcutsInhibitor { .. } => {
            dispatch_shortcuts_inhibit(connection, objects, message, context)?;
        }
        Object::LinuxDrmSyncobjManager
        | Object::SyncobjSurface { .. }
        | Object::SyncobjTimeline(_) => {
            dispatch_syncobj(connection, objects, message, context)?;
        }
    }
    // Wayland requires wl_display.delete_id for every client-allocated object
    // ID destroyed by a client request so libwayland-client can recycle IDs.
    if sender_id < 0xff00_0000 && !objects.contains_key(&sender_id) {
        connection.unregister_interface(sender_id);
        connection.send(1, 1, Arguments::new().uint(sender_id))?;
    }
    Ok(())
}

/// Ends `popup`'s grab when its object goes; popups grabbed above it are
/// dismissed, and the keyboard returns to what is below.
/// How long an `xdg_activation_v1` token stays good.
const ACTIVATION_TOKEN_LIFETIME: Duration = Duration::from_secs(30);
const MAX_ACTIVATION_TOKENS: usize = 64;
/// Windows marked as wanting the focus at once.
const MAX_ATTENTION: usize = 64;

/// A fresh `xdg_activation_v1` token: 128 random bits, so no client can
/// guess another's. `None` without randomness.
pub(super) fn activation_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    crystal_sys::random::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(super) fn release_popup_grab(context: &mut ClientContext, popup: u32) {
    let mut hub = context.input.locked();
    let client = context.client_id;
    let Some(index) = hub
        .popup_grabs
        .iter()
        .position(|&(c, grabbed, _)| c == client && grabbed == popup)
    else {
        return;
    };
    let above = hub.popup_grabs.split_off(index);
    for &(_, dismissed, _) in above.iter().skip(1).rev() {
        queue_input(
            &mut hub,
            client,
            RoutedInput::PopupDone { popup: dismissed },
        );
    }
    let had_keyboard = above
        .iter()
        .any(|&(_, _, surface)| hub.keyboard_focus == Some((client, surface)));
    if had_keyboard {
        let next = popup_focus(&hub, hub.wm.focused());
        set_keyboard_focus(&mut hub, next);
    }
}

/// `wl_seat.capabilities`: pointer and keyboard, and touch while a
/// touchscreen is attached.
pub(super) fn seat_capabilities(context: &ClientContext) -> u32 {
    const POINTER_AND_KEYBOARD: u32 = 1 | 2;
    const TOUCH: u32 = 4;
    if context.input.locked().touch_available {
        POINTER_AND_KEYBOARD | TOUCH
    } else {
        POINTER_AND_KEYBOARD
    }
}

fn cursor_shape_from_protocol(shape: u32) -> CursorShape {
    match shape {
        // e_resize, w_resize, ew_resize, col_resize
        18 | 25 | 26 | 30 => CursorShape::ResizeHorizontal,
        // n_resize, s_resize, ns_resize, row_resize
        19 | 22 | 27 | 31 => CursorShape::ResizeVertical,
        // nw_resize, se_resize, nwse_resize
        21 | 23 | 29 => CursorShape::ResizeDiagonalDown,
        // ne_resize, sw_resize, nesw_resize
        20 | 24 | 28 => CursorShape::ResizeDiagonalUp,
        _ => CursorShape::Arrow,
    }
}

/// `wp_fractional_scale_manager_v1` and `wp_fractional_scale_v1`.
fn dispatch_fractional_scale(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::FractionalScaleManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::FractionalScaleManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("fractional scale target is not a surface"));
            }
            if objects.values().any(|obj| {
                matches!(obj, Object::FractionalScale { surface: existing } if *existing == surface)
            }) {
                return Err(protocol_error_code(error::FRACTIONAL_SCALE_EXISTS, "surface already has a fractional scale"));
            }
            objects.insert(new_id, Object::FractionalScale { surface });
            connection.register_interface(new_id, "wp_fractional_scale_v1");
            // Denominator is 120 per wp_fractional_scale_v1 spec (120 = 1.0x).
            let scale_120 = context
                .surface_scales
                .get(&surface)
                .copied()
                .unwrap_or_else(|| context.output_scale_120.load(Ordering::Acquire));
            connection.send(new_id, 0, Arguments::new().uint(scale_120))?;
        }
        (Some(Object::FractionalScale { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `wp_single_pixel_buffer_manager_v1`.
fn dispatch_single_pixel_buffer(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::SinglePixelBufferManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SinglePixelBufferManager), 1) => {
            let new_id = reader.uint()?;
            let r = reader.uint()?;
            let g = reader.uint()?;
            let b = reader.uint()?;
            let a = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let a8 = a >> 24;
            let r8 = r >> 24;
            let g8 = g >> 24;
            let b8 = b >> 24;
            let pixel = (a8 << 24) | (r8 << 16) | (g8 << 8) | b8;
            objects.insert(
                new_id,
                Object::SinglePixelBuffer {
                    pixel,
                    argb: a8 < 255,
                },
            );
            connection.register_interface(new_id, "wl_buffer");
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `wp_cursor_shape_manager_v1` and `wp_cursor_shape_device_v1`.
fn dispatch_cursor_shape(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::CursorShapeManager { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::CursorShapeManager { version }), 1) => {
            let version = *version;
            let new_id = reader.uint()?;
            let pointer = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error("cursor shape target is not a wl_pointer"));
            }
            objects.insert(
                new_id,
                Object::CursorShapeDevice {
                    version,
                    tool: None,
                },
            );
            connection.register_interface(new_id, "wp_cursor_shape_device_v1");
        }
        // get_tablet_tool_v2: the shape shows while the tool is over this
        // client's window.
        (Some(Object::CursorShapeManager { version }), 2) => {
            let version = *version;
            let new_id = reader.uint()?;
            let tablet_tool = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let Some(&Object::TabletTool { tool }) = objects.get(&tablet_tool) else {
                return Err(protocol_error(
                    "cursor shape target is not a zwp_tablet_tool_v2",
                ));
            };
            objects.insert(
                new_id,
                Object::CursorShapeDevice {
                    version,
                    tool: Some(tool),
                },
            );
            connection.register_interface(new_id, "wp_cursor_shape_device_v1");
        }
        (Some(Object::CursorShapeDevice { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(&Object::CursorShapeDevice { version, tool }), 1) => {
            let max_shape = if version >= 2 { 36 } else { 34 };
            let _serial = reader.uint()?;
            let shape = reader.uint()?;
            if !(1..=max_shape).contains(&shape) {
                return Err(protocol_error_code(
                    error::CURSOR_SHAPE_INVALID_SHAPE,
                    "invalid cursor shape",
                ));
            }
            let mapped = cursor_shape_from_protocol(shape);
            let mut hub = context.input.locked();
            if let Some(tool) = tool {
                hub.tablets
                    .set_cursor_shape(context.client_id, tool, mapped);
            } else if hub
                .pointer_focus
                .is_some_and(|(focus_client, _)| focus_client == context.client_id)
            {
                hub.client_cursor_shape = Some((context.client_id, mapped));
                hub.cursor_surface = None;
                hub.client_cursor = None;
            }
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `xdg_activation_v1` and `xdg_activation_token_v1`.
fn dispatch_activation(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::XdgActivation), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::XdgActivation), 1) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(
                new_id,
                Object::XdgActivationToken {
                    committed: false,
                    app_id: None,
                    surface: None,
                    serial: None,
                },
            );
            connection.register_interface(new_id, "xdg_activation_token_v1");
        }
        (Some(Object::XdgActivation), 2) => {
            let token = reader.string()?.to_owned();
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("activation target is not a wl_surface"));
            }
            let output = unpack_size(context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = context.shared.locked();
            let mut hub = context.input.locked();
            let target = (context.client_id, surface);
            let issued = hub.activation_tokens.remove(&token);
            if hub.wm.window(target).is_none() {
                return Ok(());
            }
            if issued.is_none_or(|at| at.elapsed() > ACTIVATION_TOKEN_LIFETIME) {
                // Without the user's say-so the window may not take the
                // focus; the taskbar shows that it wants it.
                if hub.keyboard_focus != Some(target)
                    && hub.attention.len() < MAX_ATTENTION
                    && hub.attention.insert(target)
                {
                    drop(hub);
                    drop(surfaces);
                    context.bell.ring(super::SHELL_CLIENT);
                }
                return Ok(());
            }
            let reserved = (hub.reserved_top, hub.reserved_bottom);
            if let Some(w) = hub.wm.window_mut(target) {
                w.minimized = false;
                let ws = w.workspace;
                if ws != hub.active_workspace {
                    hub.wm.set_workspace(ws, output, reserved, now);
                    hub.active_workspace = hub.wm.active_workspace();
                }
            }
            if let Some(snapshot) = surfaces
                .iter_mut()
                .find(|s| s.client_id == target.0 && s.surface_id == target.1)
            {
                snapshot.minimized = false;
            }
            hub.wm.set_focused(Some(target));
            set_keyboard_focus(&mut hub, Some(target));
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
        }
        (Some(Object::XdgActivationToken { .. }), 0) => {
            let serial = reader.uint()?;
            let seat = reader.uint()?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("activation token seat is invalid"));
            }
            if let Some(Object::XdgActivationToken {
                committed,
                serial: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error_code(
                        error::ACTIVATION_TOKEN_ALREADY_USED,
                        "activation token already used",
                    ));
                }
                *slot = Some(serial);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 1) => {
            let app_id = reader.string()?.to_owned();
            if let Some(Object::XdgActivationToken {
                committed,
                app_id: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error_code(
                        error::ACTIVATION_TOKEN_ALREADY_USED,
                        "activation token already used",
                    ));
                }
                *slot = Some(app_id);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 2) => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("activation token surface is invalid"));
            }
            if let Some(Object::XdgActivationToken {
                committed,
                surface: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error_code(
                        error::ACTIVATION_TOKEN_ALREADY_USED,
                        "activation token already used",
                    ));
                }
                *slot = Some(surface);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 3) => {
            if let Some(Object::XdgActivationToken { committed, .. }) = objects.get_mut(&id) {
                if *committed {
                    return Err(protocol_error_code(
                        error::ACTIVATION_TOKEN_ALREADY_USED,
                        "activation token already used",
                    ));
                }
                *committed = true;
            }
            let (serial, _surface) = match objects.get(&id) {
                Some(&Object::XdgActivationToken {
                    serial, surface, ..
                }) => (serial, surface),
                _ => (None, None),
            };
            let issued = activation_token();
            let mut hub = context.input.locked();
            // The shell launches and raises apps for the user. Anyone else
            // names the input that asked for it (a click, key, touch, or pen
            // tip), and must have the keyboard.
            let trusted = context.client_id == super::SHELL_CLIENT
                || (serial.is_some()
                    && (serial == context.last_pointer_button_serial
                        || serial == context.last_key_serial
                        || serial == context.last_contact_serial.map(|(down, _)| down))
                    && hub
                        .keyboard_focus
                        .is_some_and(|(client, _)| client == context.client_id));
            // Without randomness the client still gets an answer: a token
            // that activates nothing.
            let token = issued.clone().unwrap_or_else(|| String::from("-"));
            if trusted && let Some(token) = issued {
                if hub.activation_tokens.len() >= MAX_ACTIVATION_TOKENS
                    && let Some(oldest) = hub
                        .activation_tokens
                        .iter()
                        .min_by_key(|(_, at)| **at)
                        .map(|(token, _)| token.clone())
                {
                    hub.activation_tokens.remove(&oldest);
                }
                hub.activation_tokens.insert(token, Instant::now());
            }
            drop(hub);
            connection.send(id, 0, Arguments::new().string(&token))?;
        }
        (Some(Object::XdgActivationToken { .. }), 4) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_primary_selection_device_manager_v1` and its sources, devices,
/// and offers.
fn dispatch_primary_selection(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::PrimarySelectionManager), 0) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(
                new_id,
                Object::PrimarySelectionSource {
                    mime_types: Vec::new(),
                    usage: PrimarySourceUse::Unused,
                },
            );
            connection.register_interface(new_id, "zwp_primary_selection_source_v1");
        }
        (Some(Object::PrimarySelectionManager), 1) => {
            let new_id = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("primary selection seat is invalid"));
            }
            objects.insert(new_id, Object::PrimarySelectionDevice);
            connection.register_interface(new_id, "zwp_primary_selection_device_v1");
            let focused = {
                let hub = context.input.locked();
                hub.keyboard_grab
                    .or(hub.keyboard_focus)
                    .is_some_and(|(client, _)| client == context.client_id)
            };
            let mut clipboard = context.clipboard.locked();
            clipboard.primary_devices.insert(context.client_id);
            if focused && clipboard.primary_selection.is_some() {
                let selection = clipboard.primary_selection.clone();
                clipboard.push(
                    context.client_id,
                    ClipboardEvent::PrimarySelection(selection),
                );
            }
        }
        (Some(Object::PrimarySelectionManager), 2) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::PrimarySelectionSource { .. }), 0) => {
            let mime_type = reader.string()?.to_owned();
            if let Some(Object::PrimarySelectionSource { mime_types, .. }) = objects.get_mut(&id) {
                if mime_type.is_empty() || mime_type.len() > 256 {
                    return Err(protocol_error("invalid primary selection MIME type"));
                }
                if !mime_types.iter().any(|existing| existing == &mime_type) {
                    if mime_types.len() >= 64 {
                        return Err(protocol_error("invalid primary selection MIME type"));
                    }
                    mime_types.push(mime_type);
                }
            }
        }
        (Some(Object::PrimarySelectionSource { .. }), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            let mut clipboard = context.clipboard.locked();
            clipboard.clear_primary_selection(context.client_id, Some(id));
        }
        (Some(Object::PrimarySelectionDevice), 0) => {
            let source = reader.uint()?;
            let _serial = reader.uint()?;
            let (selection, previous_usage) = if source == 0 {
                (None, PrimarySourceUse::Unused)
            } else {
                let Some(Object::PrimarySelectionSource { mime_types, usage }) =
                    objects.get(&source)
                else {
                    return Err(protocol_error("primary selection source is invalid"));
                };
                let previous_usage = *usage;
                if mime_types.is_empty() {
                    (None, previous_usage)
                } else {
                    (
                        Some(SelectionDescriptor {
                            client: context.client_id,
                            source,
                            mime_types: mime_types.clone(),
                            actions: 0,
                            compositor_text: None,
                            compositor_bytes: None,
                        }),
                        previous_usage,
                    )
                }
            };
            // Lock order is input, then clipboard (pointer motion holds
            // input while it routes drags). Input stays held until the
            // clipboard is: focus cannot move between reading it and
            // publishing, so a newly focused client never reads the old
            // selection while the offer goes to the one that left.
            let hub = context.input.locked();
            let focused_client = hub
                .keyboard_grab
                .or(hub.keyboard_focus)
                .map(|(client, _)| client);
            let mut clipboard = context.clipboard.locked();
            drop(hub);
            if matches!(
                previous_usage,
                PrimarySourceUse::Selection { published: true }
            ) {
                let is_current = clipboard.primary_selection.as_ref().is_some_and(|current| {
                    current.client == context.client_id && current.source == source
                });
                if !is_current {
                    return Ok(());
                }
                let unchanged = clipboard.primary_selection.as_ref().is_some_and(|current| {
                    selection
                        .as_ref()
                        .is_some_and(|next| current.mime_types == next.mime_types)
                });
                if unchanged {
                    return Ok(());
                }
                clipboard.primary_selection = selection.clone();
                if let Some(peer) = focused_client
                    && clipboard.primary_devices.contains(&peer)
                {
                    clipboard.push(peer, ClipboardEvent::PrimarySelection(selection));
                }
                return Ok(());
            }
            if let Some(previous) = clipboard.primary_selection.as_ref()
                && selection.as_ref().is_none_or(|next| {
                    next.client != previous.client || next.source != previous.source
                })
            {
                let previous = previous.clone();
                clipboard.push(
                    previous.client,
                    ClipboardEvent::PrimaryCancelled {
                        source: previous.source,
                    },
                );
            }
            clipboard.primary_selection = selection.clone();
            if let Some(peer) = focused_client
                && clipboard.primary_devices.contains(&peer)
            {
                clipboard.push(peer, ClipboardEvent::PrimarySelection(selection.clone()));
            }
            if source != 0
                && let Some(Object::PrimarySelectionSource { usage, .. }) = objects.get_mut(&source)
            {
                *usage = PrimarySourceUse::Selection {
                    published: selection.is_some(),
                };
            }
        }
        (Some(Object::PrimarySelectionDevice), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            if !objects
                .values()
                .any(|obj| matches!(obj, Object::PrimarySelectionDevice))
            {
                context
                    .clipboard
                    .locked()
                    .primary_devices
                    .remove(&context.client_id);
            }
        }
        (Some(Object::PrimarySelectionOffer { .. }), 0) => {
            let mime_type = reader.string()?.to_owned();
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("primary selection receive missing fd"))?;
            if let Some(Object::PrimarySelectionOffer {
                source_client,
                source,
                mime_types,
            }) = objects.get(&id)
                && mime_types.iter().any(|existing| existing == &mime_type)
            {
                let mut clipboard = context.clipboard.locked();
                clipboard.push(
                    *source_client,
                    ClipboardEvent::PrimarySend {
                        source: *source,
                        mime_type,
                        fd,
                    },
                );
            }
        }
        (Some(Object::PrimarySelectionOffer { .. }), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `wp_security_context_manager_v1` and `wp_security_context_v1`.
fn dispatch_security_context(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::SecurityContextManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SecurityContextManager), 1) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            ensure_descriptor_room(objects)?;
            if message.fds.len() < 2 {
                return Err(protocol_error(
                    "wp_security_context_manager_v1.create_listener requires listen_fd and close_fd",
                ));
            }
            let listen_fd = message.fds.remove(0);
            let close_fd = message.fds.remove(0);
            objects.insert(
                new_id,
                Object::SecurityContext {
                    listen_fd: Some(listen_fd),
                    close_fd: Some(close_fd),
                    context: SecurityContext::default(),
                    committed: false,
                },
            );
            connection.register_interface(new_id, "wp_security_context_v1");
        }
        (Some(Object::SecurityContext { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SecurityContext { .. }), 1..=3) => {
            let value = reader.string()?.to_owned();
            if let Some(Object::SecurityContext {
                context: sec,
                committed,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error_code(
                        error::SECURITY_CONTEXT_ALREADY_USED,
                        "wp_security_context_v1 already committed",
                    ));
                }
                let slot = match message.opcode {
                    1 => &mut sec.sandbox_engine,
                    2 => &mut sec.app_id,
                    _ => &mut sec.instance_id,
                };
                if slot.is_some() {
                    return Err(protocol_error_code(
                        error::SECURITY_CONTEXT_ALREADY_SET,
                        "wp_security_context_v1 metadata already set",
                    ));
                }
                *slot = Some(value);
            }
        }
        (Some(Object::SecurityContext { .. }), 4) => {
            let (listen_fd, close_fd, sec_ctx) = if let Some(Object::SecurityContext {
                listen_fd,
                close_fd,
                context: sec,
                committed,
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error_code(
                        error::SECURITY_CONTEXT_ALREADY_USED,
                        "wp_security_context_v1 already committed",
                    ));
                }
                *committed = true;
                (
                    listen_fd
                        .take()
                        .ok_or_else(|| protocol_error("missing listen_fd"))?,
                    close_fd
                        .take()
                        .ok_or_else(|| protocol_error("missing close_fd"))?,
                    sec.clone(),
                )
            } else {
                return Err(protocol_error("missing security context object"));
            };
            let listener = crystal_sys::net::listener_from_fd(listen_fd)
                .map_err(|e| protocol_error(&format!("invalid listen_fd: {e}")))?;
            let shared_state = context
                .shared_state
                .as_ref()
                .ok_or_else(|| protocol_error("security context listener unavailable"))?;
            shared_state
                .sandbox
                .add(context.client_id, listener, close_fd, sec_ctx)
                .map_err(protocol_error)?;
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_idle_inhibit_manager_v1` and `zwp_idle_inhibitor_v1`.
fn dispatch_idle_inhibit(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::IdleInhibitManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::IdleInhibitManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("idle inhibitor target is not a surface"));
            }
            objects.insert(new_id, Object::IdleInhibitor { _surface: surface });
            connection.register_interface(new_id, "zwp_idle_inhibitor_v1");
            context
                .input
                .locked()
                .idle_inhibitors
                .push((context.client_id, new_id, surface));
        }
        (Some(Object::IdleInhibitor { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            context
                .input
                .locked()
                .idle_inhibitors
                .retain(|&(c, obj, _)| !(c == context.client_id && obj == id));
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_relative_pointer_manager_v1` and `zwp_relative_pointer_v1`.
fn dispatch_relative_pointer(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::RelativePointerManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::RelativePointerManager), 1) => {
            let new_id = reader.uint()?;
            let pointer = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error(
                    "relative pointer target is not a wl_pointer",
                ));
            }
            objects.insert(new_id, Object::RelativePointer);
            connection.register_interface(new_id, "zwp_relative_pointer_v1");
        }
        (Some(Object::RelativePointer), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_pointer_constraints_v1` and the locked and confined pointers.
fn dispatch_pointer_constraints(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::PointerConstraints), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::PointerConstraints), 1 | 2) => {
            let is_lock = message.opcode == 1;
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            let pointer = reader.uint()?;
            let region = reader.uint()?;
            let lifetime = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("pointer constraint target is not a surface"));
            }
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error("pointer constraint pointer is invalid"));
            }
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("pointer constraint region is invalid"));
            }
            if lifetime != super::ONESHOT && lifetime != super::PERSISTENT {
                return Err(protocol_error("invalid pointer constraint lifetime"));
            }
            let already = objects.values().any(|obj| {
                matches!(
                    obj,
                    Object::LockedPointer { surface: s, .. }
                        | Object::ConfinedPointer { surface: s, .. }
                        if *s == surface
                )
            });
            if already {
                return Err(protocol_error_code(
                    error::POINTER_CONSTRAINTS_ALREADY_CONSTRAINED,
                    "surface already has a pointer constraint",
                ));
            }
            let region = super::constraints::region_of(objects, region);
            let pending = super::constraints::ConstraintChange::default();
            let object = if is_lock {
                connection.register_interface(new_id, "zwp_locked_pointer_v1");
                Object::LockedPointer {
                    surface,
                    lifetime,
                    active: false,
                    region,
                    hint: None,
                    pending,
                }
            } else {
                connection.register_interface(new_id, "zwp_confined_pointer_v1");
                Object::ConfinedPointer {
                    surface,
                    lifetime,
                    active: false,
                    region,
                    hint: None,
                    pending,
                }
            };
            objects.insert(new_id, object);
            // Active at once when the pointer is already in its region.
            if let Some(point) = super::constraints::pointer_at(context, surface) {
                super::constraints::activate(connection, objects, context, surface, point)?;
            }
        }
        (
            Some(Object::LockedPointer {
                surface,
                active,
                hint,
                ..
            }),
            0,
        )
        | (
            Some(Object::ConfinedPointer {
                surface,
                active,
                hint,
                ..
            }),
            0,
        ) => {
            let (surface, active, hint) = (*surface, *active, *hint);
            objects.remove(&id);
            connection.unregister_interface(id);
            if active {
                super::constraints::release(context, surface, hint);
            }
        }
        (Some(Object::LockedPointer { .. }), 1) => {
            let x = f64::from(reader.int()?) / 256.0;
            let y = f64::from(reader.int()?) / 256.0;
            if let Some(Object::LockedPointer { pending, .. }) = objects.get_mut(&id) {
                pending.hint = Some((x, y));
            }
        }
        (Some(Object::LockedPointer { .. }), 2) | (Some(Object::ConfinedPointer { .. }), 1) => {
            let region = reader.uint()?;
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("pointer constraint region is invalid"));
            }
            let region = super::constraints::region_of(objects, region);
            if let Some(
                Object::LockedPointer { pending, .. } | Object::ConfinedPointer { pending, .. },
            ) = objects.get_mut(&id)
            {
                pending.region = Some(region);
            }
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_keyboard_shortcuts_inhibit_manager_v1` and its inhibitors.
fn dispatch_shortcuts_inhibit(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::KeyboardShortcutsInhibitManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::KeyboardShortcutsInhibitManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("shortcut inhibitor target is not a surface"));
            }
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("shortcut inhibitor seat is invalid"));
            }
            if objects.values().any(|obj| {
                matches!(obj, Object::KeyboardShortcutsInhibitor { surface: s } if *s == surface)
            }) {
                return Err(protocol_error_code(error::SHORTCUTS_ALREADY_INHIBITED, "shortcuts already inhibited for surface"));
            }
            objects.insert(new_id, Object::KeyboardShortcutsInhibitor { surface });
            connection.register_interface(new_id, "zwp_keyboard_shortcuts_inhibitor_v1");
            context
                .input
                .locked()
                .shortcut_inhibitors
                .insert((context.client_id, surface));
            connection.send(new_id, 0, Arguments::new())?;
        }
        (Some(Object::KeyboardShortcutsInhibitor { surface }), 0) => {
            let surface = *surface;
            objects.remove(&id);
            connection.unregister_interface(id);
            context
                .input
                .locked()
                .shortcut_inhibitors
                .remove(&(context.client_id, surface));
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `wp_linux_drm_syncobj_manager_v1` and its surfaces and timelines.
fn dispatch_syncobj(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::LinuxDrmSyncobjManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::LinuxDrmSyncobjManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("syncobj surface target is not a surface"));
            }
            if context.surface_index.syncobjs.contains_key(&surface) {
                return Err(protocol_error_code(
                    error::SYNCOBJ_SURFACE_EXISTS,
                    "surface already has a syncobj surface",
                ));
            }
            context.surface_index.syncobjs.insert(surface, new_id);
            objects.insert(
                new_id,
                Object::SyncobjSurface {
                    surface,
                    acquire: None,
                    release: None,
                },
            );
            connection.register_interface(new_id, "wp_linux_drm_syncobj_surface_v1");
        }
        (Some(Object::LinuxDrmSyncobjManager), 2) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            ensure_descriptor_room(objects)?;
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("syncobj timeline missing fd"))?;
            let device = context
                .gpu
                .dmabuf
                .locked()
                .as_ref()
                .and_then(|s| s.syncobj.clone())
                .ok_or_else(|| protocol_error("DRM syncobj is not enabled"))?;
            let timeline = device.import_timeline(fd.as_fd()).map_err(|_| {
                protocol_error_code(
                    error::SYNCOBJ_INVALID_TIMELINE,
                    "invalid DRM syncobj timeline fd",
                )
            })?;
            objects.insert(new_id, Object::SyncobjTimeline(Arc::new(timeline)));
            connection.register_interface(new_id, "wp_linux_drm_syncobj_timeline_v1");
        }
        (Some(&Object::SyncobjSurface { surface, .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            context.surface_index.remove(surface, id);
        }
        (Some(Object::SyncobjSurface { surface, .. }), 1 | 2) => {
            if *surface == super::surface::NO_SURFACE {
                return Err(protocol_error_code(
                    error::SYNCOBJ_NO_SURFACE,
                    "no_surface: the syncobj surface's surface is gone",
                ));
            }
            let is_acquire = message.opcode == 1;
            let timeline_id = reader.uint()?;
            let point_hi = reader.uint()?;
            let point_lo = reader.uint()?;
            let point = (u64::from(point_hi) << 32) | u64::from(point_lo);
            let Some(Object::SyncobjTimeline(timeline)) = objects.get(&timeline_id) else {
                return Err(protocol_error("syncobj point timeline is invalid"));
            };
            let timeline = Arc::clone(timeline);
            if let Some(Object::SyncobjSurface {
                acquire, release, ..
            }) = objects.get_mut(&id)
            {
                if is_acquire {
                    *acquire = Some((timeline_id, timeline, point));
                } else {
                    *release = Some((timeline_id, timeline, point));
                }
            }
        }
        (Some(Object::SyncobjTimeline(_)), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_linux_dmabuf_v1`, its params and feedback objects, and the
/// `wl_buffer`s made from them.
fn dispatch_dmabuf(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    // `add` is where a dma-buf descriptor enters; the buffer made from the
    // params takes it over.
    if message.opcode == 1 && matches!(objects.get(&id), Some(Object::DmabufParams { .. })) {
        ensure_descriptor_room(objects)?;
    }
    match (objects.get_mut(&id), message.opcode) {
        (
            Some(
                Object::LinuxDmabuf { .. }
                | Object::DmabufParams { .. }
                | Object::DmabufFeedback { .. }
                | Object::DmabufBuffer(_),
            ),
            0,
        ) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(&mut Object::LinuxDmabuf { version }), 1) => {
            let params = read_new_id(&message.body, objects)?;
            objects.insert(
                params,
                Object::DmabufParams {
                    planes: Vec::new(),
                    used: false,
                    version,
                },
            );
            connection.register_interface(params, "zwp_linux_buffer_params_v1");
            connection.register_fd_event(params, 1, 1);
        }
        (Some(&mut Object::LinuxDmabuf { version }), 2 | 3) if version >= 4 => {
            let feedback = reader.uint()?;
            let surface = if message.opcode == 3 {
                let surface = reader.uint()?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("dma-buf feedback target is not a surface"));
                }
                Some(surface)
            } else {
                None
            };
            ensure_new_id(objects, feedback)?;
            let scanout = surface.is_some_and(|surface| shown_fullscreen(context, surface));
            objects.insert(
                feedback,
                Object::DmabufFeedback {
                    version,
                    surface,
                    scanout,
                },
            );
            connection.register_interface(feedback, "zwp_linux_dmabuf_feedback_v1");
            send_dmabuf_feedback(connection, feedback, version, scanout, context)?;
        }
        // set_sampling_device (version 6): Crystal imports on one device,
        // so the hint changes nothing, but its size is checked.
        (Some(Object::DmabufParams { version, .. }), 4) if *version >= 6 => {
            if reader.array()?.len() != std::mem::size_of::<u64>() {
                return Err(protocol_error_code(
                    error::DMABUF_FEEDBACK_INVALID_DEV_T_SIZE,
                    "invalid_dev_t_size: device is not a dev_t",
                ));
            }
        }
        (Some(Object::DmabufParams { planes, used, .. }), 1) => {
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("dma-buf plane missing fd"))?;
            let index = reader.uint()?;
            let offset = reader.uint()?;
            let stride = reader.uint()?;
            let modifier = (u64::from(reader.uint()?) << 32) | u64::from(reader.uint()?);
            if *used {
                return Err(protocol_error_code(
                    error::DMABUF_PARAMS_ALREADY_USED,
                    "dma-buf params already used",
                ));
            }
            // Crystal takes single-plane RGB formats only.
            if index != 0 {
                return Err(protocol_error_code(
                    error::DMABUF_PARAMS_PLANE_IDX,
                    "dma-buf plane index out of bounds",
                ));
            }
            if !planes.is_empty() {
                return Err(protocol_error_code(
                    error::DMABUF_PARAMS_PLANE_SET,
                    "dma-buf plane already set",
                ));
            }
            planes.push(DmabufPlane {
                fd,
                offset,
                stride,
                modifier,
            });
        }
        (Some(Object::DmabufParams { planes, used, .. }), 2 | 3) => {
            let immediate = message.opcode == 3;
            let buffer = if immediate {
                Some(reader.uint()?)
            } else {
                None
            };
            let width = reader.int()?;
            let height = reader.int()?;
            let format = reader.uint()?;
            let flags = reader.uint()?;
            if std::mem::replace(used, true) {
                return Err(protocol_error_code(
                    error::DMABUF_PARAMS_ALREADY_USED,
                    "dma-buf params already used",
                ));
            }
            let planes = std::mem::take(planes);
            let support = context.gpu.dmabuf.locked().clone();
            let made = support
                .ok_or(DmabufRefusal::Unsupported("dma-buf import is not enabled"))
                .and_then(|support| client_dmabuf(&support, planes, width, height, format, flags));
            match (made, buffer) {
                (Ok(dmabuf), Some(buffer)) => {
                    ensure_new_id(objects, buffer)?;
                    objects.insert(buffer, Object::DmabufBuffer(Arc::new(dmabuf)));
                    connection.register_interface(buffer, "wl_buffer");
                }
                (Ok(dmabuf), None) => {
                    let buffer = context.next_server_id;
                    context.next_server_id += 1;
                    objects.insert(buffer, Object::DmabufBuffer(Arc::new(dmabuf)));
                    connection.register_interface(buffer, "wl_buffer");
                    connection.send(id, 0, Arguments::new().new_id(buffer))?;
                }
                (Err(DmabufRefusal::Invalid(code, reason)), Some(_)) => {
                    return Err(protocol_error_code(code, reason));
                }
                // Not the client's fault (a flag Crystal cannot draw, or an
                // import the platform refused): `create_immed` yields a
                // buffer marked failed rather than ending the client. It
                // shows nothing, as a transparent single pixel.
                (Err(DmabufRefusal::Unsupported(_)), Some(buffer)) => {
                    ensure_new_id(objects, buffer)?;
                    objects.insert(
                        buffer,
                        Object::SinglePixelBuffer {
                            pixel: 0,
                            argb: true,
                        },
                    );
                    connection.register_interface(buffer, "wl_buffer");
                    connection.send(id, 1, Arguments::new())?;
                }
                (Err(_), None) => connection.send(id, 1, Arguments::new())?,
            }
        }
        _ => return Err(protocol_error("invalid dma-buf opcode")),
    }
    Ok(())
}

/// Checks a client's dma-buf description against what the renderer
/// imports. The GPU checks the layout again when it imports the buffer.
/// Why a dma-buf was not imported.
#[derive(Debug, PartialEq)]
enum DmabufRefusal {
    /// A client bug, with its `zwp_linux_buffer_params_v1` error code.
    Invalid(u32, &'static str),
    /// Valid, but not drawable here (`failed`).
    Unsupported(&'static str),
}

fn client_dmabuf(
    support: &DmabufSupport,
    mut planes: Vec<DmabufPlane>,
    width: i32,
    height: i32,
    fourcc: u32,
    flags: u32,
) -> Result<ClientBuffer, DmabufRefusal> {
    use DmabufRefusal::{Invalid, Unsupported};
    let Some(plane) = planes.pop().filter(|_| planes.is_empty()) else {
        // Only single-plane formats are advertised.
        return Err(Invalid(
            error::DMABUF_PARAMS_INCOMPLETE,
            "dma-buf needs exactly one plane",
        ));
    };
    let format = crystal_sys::gpu::Format::from_fourcc(fourcc).ok_or(Invalid(
        error::DMABUF_PARAMS_INVALID_FORMAT,
        "unsupported dma-buf format",
    ))?;
    if !support.supports(fourcc, plane.modifier) {
        return Err(Invalid(
            error::DMABUF_PARAMS_INVALID_FORMAT,
            "unsupported dma-buf format and modifier",
        ));
    }
    if !(1..=MAX_DMABUF_EXTENT).contains(&width) || !(1..=MAX_DMABUF_EXTENT).contains(&height) {
        return Err(Invalid(
            error::DMABUF_PARAMS_INVALID_DIMENSIONS,
            "invalid dma-buf size",
        ));
    }
    // A y-inverted buffer is drawn flipped. An interlaced one holds both
    // fields interleaved, line by line: it is shown as one progressive
    // frame (weave), so which field comes first in time (bottom-first)
    // changes nothing on screen. Flags the protocol does not define fail.
    const Y_INVERT: u32 = 1;
    const INTERLACED: u32 = 2;
    const BOTTOM_FIRST: u32 = 4;
    if flags & !(Y_INVERT | INTERLACED | BOTTOM_FIRST) != 0 {
        return Err(Unsupported("unsupported dma-buf flags"));
    }
    let (width, height) = (width as u32, height as u32);
    let min_stride = u64::from(width) * format.bytes_per_pixel() as u64;
    if u64::from(plane.stride) < min_stride {
        return Err(Invalid(
            error::DMABUF_PARAMS_OUT_OF_BOUNDS,
            "dma-buf stride too small",
        ));
    }
    let mut file = File::from(plane.fd);
    let size = io::Seek::seek(&mut file, io::SeekFrom::End(0))
        .map_err(|_| Unsupported("dma-buf has no size"))?;
    let needed = u64::from(plane.offset) + u64::from(plane.stride) * u64::from(height);
    if size < needed {
        return Err(Invalid(
            error::DMABUF_PARAMS_OUT_OF_BOUNDS,
            "dma-buf smaller than its layout",
        ));
    }
    Ok(ClientBuffer::new(crystal_sys::gpu::Dmabuf {
        width,
        height,
        format,
        modifier: plane.modifier,
        planes: vec![crystal_sys::gpu::DmabufPlane {
            fd: OwnedFd::from(file),
            offset: plane.offset,
            stride: plane.stride,
        }],
    })
    .y_inverted(flags & Y_INVERT != 0))
}

#[cfg(test)]
pub(super) fn client_dmabuf_for_test(
    support: &DmabufSupport,
    planes: Vec<DmabufPlane>,
    width: i32,
    height: i32,
    fourcc: u32,
) -> Result<ClientBuffer, &'static str> {
    client_dmabuf(support, planes, width, height, fourcc, 0).map_err(|_| "refused")
}

/// The surface is a fullscreen window.
fn shown_fullscreen(context: &ClientContext, surface: u32) -> bool {
    context.shared.locked().iter().any(|snapshot| {
        (snapshot.client_id, snapshot.surface_id) == (context.client_id, surface)
            && snapshot.kind == SurfaceKind::Application
            && snapshot.fullscreen
    })
}

/// Tells windows that became fullscreen, or stopped being so, which buffers
/// suit them now.
pub(super) fn send_pending_dmabuf_feedback(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext,
) -> io::Result<()> {
    let mut changed = Vec::new();
    for (&id, object) in objects.iter_mut() {
        if let Object::DmabufFeedback {
            version,
            surface: Some(surface),
            scanout,
        } = object
        {
            let wanted = shown_fullscreen(context, *surface);
            if std::mem::replace(scanout, wanted) != wanted {
                changed.push((id, *version, wanted));
            }
        }
    }
    let scans_out = |support: &Arc<DmabufSupport>| !support.scanout.is_empty();
    if changed.is_empty() || !context.gpu.dmabuf.locked().as_ref().is_some_and(scans_out) {
        return Ok(());
    }
    for (id, version, scanout) in changed {
        send_dmabuf_feedback(connection, id, version, scanout, context)?;
    }
    Ok(())
}

/// Feedback tranches: what the display scans out first, when `scanout`,
/// then every format and modifier; all on the main device. Version 6
/// drops `main_device` and flags the second tranche for sampling.
fn send_dmabuf_feedback(
    connection: &mut Connection,
    feedback: u32,
    version: u32,
    scanout: bool,
    context: &ClientContext,
) -> io::Result<()> {
    const FLAG_SCANOUT: u32 = 1;
    const FLAG_SAMPLING: u32 = 2;
    let support = context.gpu.dmabuf.locked().clone();
    let Some(support) = support else {
        return Err(protocol_error("dma-buf import is not enabled"));
    };
    let size = (support.formats.len() * 16) as u32;
    connection.send_fd(
        feedback,
        1,
        Arguments::new().uint(size),
        support.table.as_fd(),
    )?;
    let device = support.main_device.to_ne_bytes();
    if version < 6 {
        connection.send(feedback, 2, Arguments::new().array(&device))?;
    }
    let all: Vec<u16> = (0..support.formats.len() as u16).collect();
    let preferred = (scanout && !support.scanout.is_empty())
        .then_some((support.scanout.as_slice(), FLAG_SCANOUT));
    let sampling = if version >= 6 { FLAG_SAMPLING } else { 0 };
    for (indices, flags) in preferred.into_iter().chain([(all.as_slice(), sampling)]) {
        let indices: Vec<u8> = indices
            .iter()
            .flat_map(|index| index.to_ne_bytes())
            .collect();
        connection.send(feedback, 4, Arguments::new().array(&device))?;
        connection.send(feedback, 5, Arguments::new().array(&indices))?;
        connection.send(feedback, 6, Arguments::new().uint(flags))?;
        connection.send(feedback, 3, Arguments::new())?;
    }
    connection.send(feedback, 0, Arguments::new())
}

/// Takes `surface` off the screen (null attach, or its role object was
/// destroyed): its window leaves the layout and its dma-buf is retired.
pub(super) fn unmap_surface(context: &mut ClientContext, surface: u32) {
    context.spare_pixels.remove(&surface);
    if context.on_output.remove(&surface) {
        context.output_changes.push((surface, false));
    }
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let now = Instant::now();
    let mut surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    surfaces.retain(|snapshot| {
        snapshot.client_id != context.client_id || snapshot.surface_id != surface
    });
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    if hub
        .wm
        .remove_window((context.client_id, surface), output, reserved, now)
    {
        if hub.keyboard_focus == Some((context.client_id, surface)) {
            let next = hub.wm.focused();
            set_keyboard_focus(&mut hub, next);
        }
        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
    }
    drop((hub, surfaces));
    with_a11y(context, |a11y, client| {
        a11y.window_gone(client, surface, true);
    });
    retire_dmabuf(context, surface, None);
    // An unmapped toplevel is detached from a toplevel drag.
    let mut clipboard = context.clipboard.locked();
    if let Some(drag) = clipboard.drag.as_mut()
        && drag.origin_client == context.client_id
        && drag
            .toplevel
            .is_some_and(|dragged| dragged.surface == surface)
    {
        drag.toplevel = None;
    }
}

/// The `wl_surface` of an `xdg_toplevel`.
pub(super) fn toplevel_surface(objects: &HashMap<u32, Object>, toplevel: u32) -> Option<u32> {
    match objects.get(&toplevel) {
        Some(Object::XdgToplevel { xdg_surface, .. }) => xdg_role_surface(objects, *xdg_surface),
        _ => None,
    }
}

/// The `xdg_toplevel` behind an `xdg_surface`, if it has that role.
pub(super) fn xdg_toplevel_of(objects: &HashMap<u32, Object>, xdg_surface: u32) -> Option<u32> {
    match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { toplevel, .. }) => *toplevel,
        _ => None,
    }
}

/// The window `toplevel` (of `client`) is transient for, and whether it
/// is a modal dialog. Its own parent wins over another client's.
pub(super) fn transient_of(
    objects: &HashMap<u32, Object>,
    client: u64,
    toplevel: u32,
) -> (Option<crate::wm::WindowId>, bool) {
    match objects.get(&toplevel) {
        Some(Object::XdgToplevel {
            parent,
            foreign_parent,
            modal,
            ..
        }) => {
            let parent = parent
                .and_then(|parent| toplevel_surface(objects, parent))
                .map(|surface| (client, surface))
                .or(foreign_parent.map(|(_, window)| window));
            (parent, *modal && parent.is_some())
        }
        _ => (None, false),
    }
}

/// Applies `toplevel`'s parent and modal state to its window, if mapped.
pub(super) fn sync_transient(
    objects: &HashMap<u32, Object>,
    context: &ClientContext,
    toplevel: u32,
) {
    let Some(surface) = toplevel_surface(objects, toplevel) else {
        return;
    };
    let (parent, modal) = transient_of(objects, context.client_id, toplevel);
    let id = (context.client_id, surface);
    let mut surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    if !hub.wm.set_transient(id, parent, modal) {
        return;
    }
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    if let Some(workspace) = hub.wm.window(id).map(|w| w.workspace) {
        hub.wm
            .relayout_workspace(workspace, output, reserved, Instant::now(), false);
    }
    // A new modal dialog takes the focus from its parent.
    if modal && hub.wm.focused() == parent {
        hub.wm.set_focused(parent);
        let focus = hub.wm.focused();
        set_keyboard_focus(&mut hub, focus);
    }
    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
}

pub(super) fn surface_mapped(context: &ClientContext, surface: u32) -> bool {
    context
        .shared
        .locked()
        .iter()
        .any(|snapshot| snapshot.client_id == context.client_id && snapshot.surface_id == surface)
}

/// A committed toplevel icon change: kept for later buffer commits and
/// shown at once if the window is mapped.
pub(super) fn apply_toplevel_icon(
    context: &mut ClientContext,
    surface: u32,
    icon: Option<Arc<WindowIcon>>,
) {
    match &icon {
        Some(icon) => context.toplevel_icons.insert(surface, Arc::clone(icon)),
        None => context.toplevel_icons.remove(&surface),
    };
    if let Some(snapshot) =
        context.shared.locked().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface
        })
    {
        snapshot.icon = icon;
    }
}

/// Moves the toplevel attached to a drag so its content starts at
/// `position`, as an interactive move would. A tiled window floats first.
pub(super) fn move_dragged_toplevel(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    position: (i32, i32),
    (output, reserved): ((u32, u32), (u32, u32)),
) {
    if hub.wm.is_phone() {
        return;
    }
    if hub.wm.is_window_tiled(id)
        && hub
            .wm
            .set_window_floating(id, true, output, reserved, Instant::now())
    {
        sync_wm_to_surfaces_and_configure(hub, surfaces);
    }
    let Some(window) = surfaces
        .iter_mut()
        .find(|window| (window.client_id, window.surface_id) == id)
    else {
        return;
    };
    if window.maximized || window.fullscreen {
        return;
    }
    (window.x, window.y) = position;
    let wanted = frame_of(content_rect(window), false, false, window.client_decorated);
    let frame = wm::reachable_frame(hub.wm.window_area(id, output, reserved), wanted);
    window.x += frame.x - wanted.x;
    window.y += frame.y - wanted.y;
    if let Some(w) = hub.wm.window_mut(id) {
        w.float_frame = frame;
        w.target_frame = frame;
        w.snapped = None;
    }
    follow_anchors(surfaces);
}
