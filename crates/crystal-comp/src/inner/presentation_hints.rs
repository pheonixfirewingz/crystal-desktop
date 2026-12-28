//! `wp_content_type_v1` and `wp_tearing_control_v1`: what a surface shows
//! and whether its frames may tear. Both are double-buffered surface state.

use super::{
    Connection, Message, Object, Reader, ensure_new_id, error, protocol_error, protocol_error_code,
};
use crate::desktop::{ContentType, PresentationHints};
use std::collections::HashMap;
use std::io;

/// One client's hints, keyed by surface.
#[derive(Default)]
pub(super) struct Hints {
    /// The protocol object of each surface: one of a kind per surface.
    content_objects: HashMap<u32, u32>,
    tearing_objects: HashMap<u32, u32>,
    pending_content: HashMap<u32, ContentType>,
    pending_tearing: HashMap<u32, bool>,
    /// Committed hints other than the default.
    committed: HashMap<u32, PresentationHints>,
}

impl Hints {
    pub fn committed(&self, surface: u32) -> PresentationHints {
        self.committed.get(&surface).copied().unwrap_or_default()
    }

    /// Applies the hints waiting for `surface`'s commit; `None`: no change.
    pub fn commit(&mut self, surface: u32) -> Option<PresentationHints> {
        let content = self.pending_content.remove(&surface);
        let tearing = self.pending_tearing.remove(&surface);
        if content.is_none() && tearing.is_none() {
            return None;
        }
        let mut hints = self.committed(surface);
        hints.content = content.unwrap_or(hints.content);
        hints.tearing = tearing.unwrap_or(hints.tearing);
        if hints == PresentationHints::default() {
            self.committed.remove(&surface);
        } else {
            self.committed.insert(surface, hints);
        }
        Some(hints)
    }

    /// Takes the hints waiting for `surface`'s commit (a synchronized
    /// subsurface caches them).
    pub fn take_pending(&mut self, surface: u32) -> (Option<ContentType>, Option<bool>) {
        (
            self.pending_content.remove(&surface),
            self.pending_tearing.remove(&surface),
        )
    }

    /// Puts back hints [`Hints::take_pending`] took.
    pub fn restore_pending(
        &mut self,
        surface: u32,
        (content, tearing): (Option<ContentType>, Option<bool>),
    ) {
        if let Some(content) = content {
            self.pending_content.insert(surface, content);
        }
        if let Some(tearing) = tearing {
            self.pending_tearing.insert(surface, tearing);
        }
    }

    /// The surface was destroyed: its objects stay, without effect.
    pub fn surface_gone(&mut self, surface: u32) {
        self.content_objects.remove(&surface);
        self.tearing_objects.remove(&surface);
        self.pending_content.remove(&surface);
        self.pending_tearing.remove(&surface);
        self.committed.remove(&surface);
    }
}

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: &Message,
    hints: &mut Hints,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        (Some(Object::ContentTypeManager | Object::TearingControlManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(manager @ (Object::ContentTypeManager | Object::TearingControlManager)), 1) => {
            let content = matches!(manager, Object::ContentTypeManager);
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("presentation hint target is not a surface"));
            }
            let (of_surface, object, interface) = if content {
                (
                    &mut hints.content_objects,
                    Object::ContentType { surface },
                    "wp_content_type_v1",
                )
            } else {
                (
                    &mut hints.tearing_objects,
                    Object::TearingControl { surface },
                    "wp_tearing_control_v1",
                )
            };
            if of_surface.contains_key(&surface) {
                return Err(protocol_error_code(
                    error::PRESENTATION_HINT_EXISTS,
                    "surface already has this presentation hint",
                ));
            }
            of_surface.insert(surface, new_id);
            objects.insert(new_id, object);
            connection.register_interface(new_id, interface);
        }
        // Destroying a hint resets it on the surface's next commit.
        (Some(&Object::ContentType { surface }), 0) => {
            if hints.content_objects.get(&surface) == Some(&id) {
                hints.content_objects.remove(&surface);
                hints.pending_content.insert(surface, ContentType::None);
            }
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(&Object::ContentType { surface }), 1) => {
            let content = match reader.uint()? {
                0 => ContentType::None,
                1 => ContentType::Photo,
                2 => ContentType::Video,
                3 => ContentType::Game,
                _ => return Err(protocol_error("invalid wp_content_type_v1 type")),
            };
            if hints.content_objects.get(&surface) == Some(&id) {
                hints.pending_content.insert(surface, content);
            }
        }
        (Some(&Object::TearingControl { surface }), 0) => {
            let tearing = match reader.uint()? {
                0 => false,
                1 => true,
                _ => return Err(protocol_error("invalid wp_tearing_control_v1 hint")),
            };
            if hints.tearing_objects.get(&surface) == Some(&id) {
                hints.pending_tearing.insert(surface, tearing);
            }
        }
        (Some(&Object::TearingControl { surface }), 1) => {
            if hints.tearing_objects.get(&surface) == Some(&id) {
                hints.tearing_objects.remove(&surface);
                hints.pending_tearing.insert(surface, false);
            }
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        _ => return Err(protocol_error("invalid presentation hint opcode")),
    }
    Ok(())
}
