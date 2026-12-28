//! `xdg-foreign` (`zxdg_exporter_v1/v2`, `zxdg_importer_v1/v2`): one
//! client exports a toplevel under a secret handle; another imports it
//! and makes it the parent of one of its own toplevels. Portal dialogs
//! open over the app that asked for them this way.
//!
//! The handles live in the shared input hub. Removing one bumps a
//! generation; only clients holding imports look at it, and they get
//! `destroyed` for imports that went away.

use super::dispatch::{activation_token, sync_transient, xdg_toplevel_of};
use super::{ClientContext, Object, SurfaceRole, error, protocol_error, protocol_error_code};
use crate::sync::Locked;
use crate::wm::WindowId;
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::HashMap;
use std::io;

/// Most toplevels one client exports at a time.
const MAX_EXPORTS_PER_CLIENT: usize = 32;

/// The handles exported now, shared by every client thread.
#[derive(Default)]
pub(super) struct Exports {
    handles: HashMap<String, WindowId>,
    /// Bumped whenever a handle goes away.
    generation: u64,
}

impl Exports {
    fn remove_where(&mut self, gone: impl Fn(&WindowId) -> bool) -> bool {
        let before = self.handles.len();
        self.handles.retain(|_, window| !gone(window));
        let removed = self.handles.len() != before;
        if removed {
            self.generation += 1;
        }
        removed
    }

    /// Handles of `client`'s windows are void once it disconnects.
    pub(super) fn client_gone(&mut self, client: u64) -> bool {
        self.remove_where(|window| window.0 == client)
    }
}

/// The `wl_surface` of the `xdg_toplevel` `surface` has, if it has one.
fn toplevel_of_surface(objects: &HashMap<u32, Object>, surface: u32) -> Option<u32> {
    match objects.get(&surface) {
        Some(Object::Surface {
            role: Some(SurfaceRole::Xdg(xdg)),
            ..
        }) => xdg_toplevel_of(objects, *xdg),
        _ => None,
    }
}

/// `export_toplevel` (v2) or `export` (v1).
pub(super) fn export(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    body: &[u8],
    v2: bool,
) -> io::Result<()> {
    let mut reader = Reader::new(body);
    let id = reader.uint()?;
    let surface = reader.uint()?;
    super::ensure_new_id(objects, id)?;
    if toplevel_of_surface(objects, surface).is_none() {
        return Err(protocol_error_code(
            error::EXPORTER_INVALID_SURFACE,
            "invalid_surface: only toplevels can be exported",
        ));
    }
    let exported = objects
        .values()
        .filter(|object| matches!(object, Object::ForeignExported { .. }))
        .count();
    if exported >= MAX_EXPORTS_PER_CLIENT {
        return Err(protocol_error("too many exported toplevels"));
    }
    // Without randomness nothing is exported: a guessable handle would let
    // any client hang windows on this one.
    let handle = activation_token();
    if let Some(handle) = &handle {
        context
            .input
            .locked()
            .foreign
            .handles
            .insert(handle.clone(), (context.client_id, surface));
    }
    let handle = handle.unwrap_or_default();
    objects.insert(
        id,
        Object::ForeignExported {
            v2,
            handle: handle.clone(),
        },
    );
    connection.register_interface(
        id,
        if v2 {
            "zxdg_exported_v2"
        } else {
            "zxdg_exported_v1"
        },
    );
    connection.send(id, 0, Arguments::new().string(&handle))
}

/// `zxdg_exported.destroy`: the handle stops working.
pub(super) fn unexport(context: &ClientContext<'_>, handle: &str) {
    let removed = {
        let mut hub = context.input.locked();
        let removed = hub.foreign.handles.remove(handle).is_some();
        if removed {
            hub.foreign.generation += 1;
        }
        removed
    };
    if removed {
        context.bell.ring_others(context.client_id);
    }
}

/// An exported toplevel's surface is gone: so is its handle.
pub(super) fn surface_gone(context: &ClientContext<'_>, surface: u32) {
    let client = context.client_id;
    let removed = context
        .input
        .locked()
        .foreign
        .remove_where(|&window| window == (client, surface));
    if removed {
        context.bell.ring_others(client);
    }
}

/// `import_toplevel` (v2) or `import` (v1). An unknown handle gives an
/// import that is destroyed at once.
pub(super) fn import(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    body: &[u8],
    v2: bool,
) -> io::Result<()> {
    let mut reader = Reader::new(body);
    let id = reader.uint()?;
    let handle = reader.string()?.to_owned();
    super::ensure_new_id(objects, id)?;
    let (window, generation) = {
        let hub = context.input.locked();
        (
            hub.foreign.handles.get(&handle).copied(),
            hub.foreign.generation,
        )
    };
    if context.imports == 0 {
        context.foreign_generation = generation;
    }
    context.imports += 1;
    objects.insert(id, Object::ForeignImported { v2, window, handle });
    connection.register_interface(
        id,
        if v2 {
            "zxdg_imported_v2"
        } else {
            "zxdg_imported_v1"
        },
    );
    if window.is_none() {
        connection.send(id, 0, Arguments::new())?;
    }
    Ok(())
}

/// `zxdg_imported.set_parent_of`: `surface`'s toplevel becomes transient
/// for the imported window.
pub(super) fn set_parent_of(
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
    imported: u32,
    body: &[u8],
) -> io::Result<()> {
    let surface = Reader::new(body).uint()?;
    let Some(toplevel) = toplevel_of_surface(objects, surface) else {
        return Err(protocol_error_code(
            error::IMPORTED_INVALID_SURFACE,
            "invalid_surface: set_parent_of needs a toplevel",
        ));
    };
    let window = match objects.get(&imported) {
        Some(Object::ForeignImported { window, .. }) => *window,
        _ => None,
    };
    // A window may not become transient for its own child, here as with
    // `xdg_toplevel.set_parent`. The parent may be another client's, so
    // the request is ignored rather than an error.
    if let Some(parent) = window
        && context
            .input
            .locked()
            .wm
            .descends_from(parent, (context.client_id, surface))
    {
        return Ok(());
    }
    if let Some(Object::XdgToplevel { foreign_parent, .. }) = objects.get_mut(&toplevel) {
        *foreign_parent = window.map(|window| (imported, window));
    }
    sync_transient(objects, context, toplevel);
    Ok(())
}

/// `zxdg_imported.destroy`: the parent relations it set up end.
pub(super) fn unimport(
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    imported: u32,
) {
    objects.remove(&imported);
    context.imports = context.imports.saturating_sub(1);
    end_relations(objects, context, |id| id == imported);
}

fn end_relations(
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
    ended: impl Fn(u32) -> bool,
) {
    let mut changed = Vec::new();
    for (&id, object) in objects.iter_mut() {
        if let Object::XdgToplevel { foreign_parent, .. } = object
            && foreign_parent.is_some_and(|(imported, _)| ended(imported))
        {
            *foreign_parent = None;
            changed.push(id);
        }
    }
    for toplevel in changed {
        sync_transient(objects, context, toplevel);
    }
}

/// Sends `destroyed` for imports whose handle went away since last time.
pub(super) fn send_pending(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    if context.imports == 0 {
        return Ok(());
    }
    let mut gone = Vec::new();
    {
        let hub = context.input.locked();
        if hub.foreign.generation == context.foreign_generation {
            return Ok(());
        }
        context.foreign_generation = hub.foreign.generation;
        // An import lives as long as its own handle, not any handle of
        // the same window.
        for (&id, object) in objects.iter_mut() {
            if let Object::ForeignImported { window, handle, .. } = object
                && window.is_some()
                && !hub.foreign.handles.contains_key(handle.as_str())
            {
                *window = None;
                gone.push(id);
            }
        }
    }
    gone.sort_unstable();
    for &id in &gone {
        connection.send(id, 0, Arguments::new())?;
    }
    end_relations(objects, context, |id| gone.contains(&id));
    Ok(())
}
