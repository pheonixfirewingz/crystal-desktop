//! Input routing helpers, hit testing, focus, window-manager sync, and views.

use super::{
    Contact, InputHub, Object, ResizeDrag, RoutedInput, SHELL_CLIENT, SubsurfaceAnchor,
    SurfaceKind, SurfaceList, SurfaceRole, SurfaceSnapshot, frame_of, input_method, protocol,
};
use crate::desktop::InputEvent;
use crate::overview::{self as views, AltTab, Overview, ViewAction, WindowSource};
use crate::phone::{CardDmabuf, CardSource, HomeGesture, Switcher, SwitcherAction};
use crate::wm::{self, ResizeEdges, WindowManager};
use crystal_renderer::{DecorationLayout, Rect, WindowState};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

pub(super) fn toggle_floating_maximize(
    hub: &mut InputHub,
    _surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    maximized: bool,
    _output: (u32, u32),
    _now: Instant,
) {
    queue_input(
        hub,
        id.0,
        RoutedInput::WindowState {
            surface: id.1,
            maximized: Some(maximized),
            fullscreen: None,
        },
    );
}

/// Restores, raises and focuses the window at `index`, switching to its
/// workspace. The shell's activate request and the window menu share this,
/// so both clear the manager's `minimized` flag and relayout.
pub(super) fn activate_window(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    index: usize,
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    let id = (surfaces[index].client_id, surfaces[index].surface_id);
    hub.switcher = None;
    let was_minimized = surfaces[index].minimized;
    surfaces[index].minimized = false;
    if let Some(w) = hub.wm.window_mut(id) {
        w.minimized = false;
    }
    let ws = surfaces[index].workspace;
    let switched = hub.wm.set_workspace(ws, output, reserved, now);
    hub.active_workspace = hub.wm.active_workspace();
    if was_minimized && !switched {
        hub.wm.relayout_workspace(ws, output, reserved, now, true);
    }
    hub.wm.set_focused(Some(id));
    let window = surfaces.remove(index);
    surfaces.push(window);
    set_keyboard_focus(hub, Some(id));
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

/// Minimizes the window at `index` and hands focus to the next window.
pub(super) fn minimize_window(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
    index: usize,
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    let id = (surfaces[index].client_id, surfaces[index].surface_id);
    surfaces[index].minimized = true;
    if let Some(w) = hub.wm.window_mut(id) {
        w.minimized = true;
    }
    let ws = surfaces[index].workspace;
    let active_ws = hub.active_workspace;
    hub.wm
        .relayout_workspace(ws, output, reserved, now, ws == active_ws);
    if hub.keyboard_focus == Some(id) {
        let next = hub.wm.top_window(hub.active_workspace);
        hub.wm.set_focused(next);
        set_keyboard_focus(hub, next);
    }
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

/// [`sync_surfaces_into_wm`] unless neither `surfaces`, the WM, nor the
/// keyboard focus changed since the last sync through here (the sync would
/// change nothing).
pub(super) fn sync_surfaces_into_wm_if_changed(hub: &mut InputHub, surfaces: &SurfaceList) {
    let key = (
        surfaces.generation(),
        hub.wm.generation(),
        hub.keyboard_focus,
    );
    if hub.wm_synced == Some(key) {
        return;
    }
    sync_surfaces_into_wm(hub, surfaces);
    hub.wm_synced = Some((
        surfaces.generation(),
        hub.wm.generation(),
        hub.keyboard_focus,
    ));
}

pub(super) fn sync_surfaces_into_wm(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) {
    for surface in surfaces {
        if surface.kind != SurfaceKind::Application {
            continue;
        }
        let id = (surface.client_id, surface.surface_id);
        if !hub.wm.contains(id) {
            let flat_max = surface.maximized && !surface.tiled;
            let frame = frame_of(
                Rect {
                    x: surface.x,
                    y: surface.y,
                    width: surface.width,
                    height: surface.height,
                },
                flat_max,
                surface.fullscreen,
                surface.client_decorated,
            );
            hub.wm.adopt_window(
                id,
                surface.workspace,
                frame,
                surface.minimized,
                surface.maximized,
                surface.fullscreen,
                surface.floating,
            );
            hub.wm.set_client_decorated(id, surface.client_decorated);
        } else if let Some(w) = hub.wm.window_mut(id) {
            w.minimized = surface.minimized;
            w.maximized = surface.maximized;
            w.fullscreen = surface.fullscreen;
            w.workspace = surface.workspace;
            w.client_decorated = surface.client_decorated;
        }
    }
    // A grabbing popup with the keyboard is no window: its toplevel stays
    // the focused one, and gets the keyboard back when the grab ends.
    match hub.keyboard_focus {
        None => hub.keyboard_focus = hub.wm.focused(),
        Some(focus) if hub.wm.contains(focus) && hub.wm.focused() != Some(focus) => {
            hub.wm.set_focused(Some(focus));
        }
        Some(_) => {}
    }
}

pub(super) fn sync_wm_to_surfaces_and_configure(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
) {
    let mode = hub.wm.layout_mode();
    for surface in surfaces.iter_mut() {
        if surface.kind != SurfaceKind::Application {
            continue;
        }
        let id = (surface.client_id, surface.surface_id);
        let Some(w) = hub.wm.window(id).cloned() else {
            continue;
        };
        surface.workspace = w.workspace;
        surface.minimized = w.minimized;
        surface.maximized = w.maximized;
        surface.fullscreen = w.fullscreen;
        surface.tiled = w.is_tiled(mode);
        surface.floating = w.floating;
        // Hidden windows are told they are suspended (xdg_toplevel v6),
        // so they stop drawing frames nobody sees.
        let suspended = w.minimized || !hub.wm.shows_window(id, w.workspace) || hub.session_locked;
        let suspension_changed = if suspended {
            hub.suspended.insert(id)
        } else {
            hub.suspended.remove(&id)
        };
        let mut configured = false;
        if !w.minimized
            && let Some(target) = hub.wm.target_content_rect(id)
        {
            surface.x = target.x;
            surface.y = target.y;
            if (surface.width, surface.height) != (target.width, target.height) {
                configured = true;
                queue_input(
                    hub,
                    surface.client_id,
                    RoutedInput::Configure {
                        surface: surface.surface_id,
                        width: target.width,
                        height: target.height,
                    },
                );
            }
        }
        if suspension_changed && !configured {
            queue_input(
                hub,
                surface.client_id,
                RoutedInput::Configure {
                    surface: surface.surface_id,
                    width: surface.width,
                    height: surface.height,
                },
            );
        }
    }
    hub.suspended
        .retain(|id| surfaces.iter().any(|s| (s.client_id, s.surface_id) == *id));
    follow_anchors(surfaces);
    update_surface_heads(hub, surfaces);
}

/// Notes which displays every surface overlaps and wakes the clients whose
/// surfaces moved onto or off one. A surface on none (hidden off every
/// display) keeps the displays it was on. Nothing to do with one display.
pub(super) fn update_surface_heads(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) {
    if hub.head_areas.len() < 2 {
        return;
    }
    let mut moved: Vec<u64> = Vec::new();
    for surface in surfaces {
        if surface.width == 0 || surface.height == 0 {
            continue;
        }
        let rect = Rect {
            x: surface.x,
            y: surface.y,
            width: surface.width,
            height: surface.height,
        };
        let mask = hub
            .head_areas
            .iter()
            .take(64)
            .enumerate()
            .filter(|(_, area)| area.intersect(rect).is_some())
            .fold(0u64, |mask, (index, _)| mask | 1 << index);
        if mask == 0 {
            continue;
        }
        let id = (surface.client_id, surface.surface_id);
        if hub.surface_heads.insert(id, mask) != Some(mask) && !moved.contains(&id.0) {
            moved.push(id.0);
        }
    }
    hub.surface_heads
        .retain(|id, _| surfaces.iter().any(|s| (s.client_id, s.surface_id) == *id));
    for client in moved {
        queue_input(hub, client, RoutedInput::Outputs);
    }
}

/// Stacking rank shared by rendering (`InnerServer::surfaces`) and hit
/// testing, so the pointer always reaches what is drawn on top.
/// In tiling mode, per-window floating windows sit above tiled windows,
/// and fullscreen windows sit above the taskbar panel. Window popups
/// (menus, submenus, tooltips) sit above both, so a menu that reaches the
/// taskbar, or one opened from a fullscreen window, is not hidden.
pub(super) fn surface_stack_key(wm: &WindowManager, surface: &SurfaceSnapshot) -> (u8, u8, u64) {
    match surface.kind {
        SurfaceKind::Wallpaper => (0, 0, 0),
        SurfaceKind::Desktop => (1, 0, 0),
        SurfaceKind::Application => {
            let (sub_rank, z) = wm.stacking_key((surface.client_id, surface.surface_id));
            if surface.fullscreen || sub_rank == 3 {
                (5, 1, z)
            } else {
                (2, sub_rank, z)
            }
        }
        SurfaceKind::Subsurface => (3, 0, 0),
        SurfaceKind::Panel => (5, 0, 0),
        SurfaceKind::Popup => (5, 2, 0),
        SurfaceKind::TrayPopup => (6, 0, 0),
        SurfaceKind::Notification => (7, 0, 0),
        SurfaceKind::Overlay => (8, 0, 0),
    }
}

/// The root a subsurface is anchored to, when it is in `surfaces`.
pub(super) fn anchor_root<'a>(
    surfaces: &'a [SurfaceSnapshot],
    surface: &SurfaceSnapshot,
) -> Option<&'a SurfaceSnapshot> {
    let anchor = surface.anchor?;
    surfaces.iter().find(|candidate| {
        candidate.anchor.is_none()
            && candidate.client_id == surface.client_id
            && candidate.surface_id == anchor.root
    })
}

/// [`surface_stack_key`] for each of `surfaces`: a subsurface stacks just
/// above its root window instead of above every window.
pub(super) fn stack_keys(
    wm: &WindowManager,
    surfaces: &[SurfaceSnapshot],
) -> Vec<((u8, u8, u64), i32)> {
    surfaces
        .iter()
        .map(|surface| subsurface_stack_key(wm, surfaces, surface))
        .collect()
}

/// A subsurface stacks with its root window, above or below it by its
/// place in the tree.
fn subsurface_stack_key(
    wm: &WindowManager,
    surfaces: &[SurfaceSnapshot],
    surface: &SurfaceSnapshot,
) -> ((u8, u8, u64), i32) {
    match (anchor_root(surfaces, surface), surface.anchor) {
        (Some(root), Some(anchor)) => (surface_stack_key(wm, root), anchor.z),
        _ => (surface_stack_key(wm, surface), 0),
    }
}

/// Moves anchored subsurfaces to their offsets from their roots.
pub(super) fn follow_anchors(surfaces: &mut [SurfaceSnapshot]) {
    for index in 0..surfaces.len() {
        let Some(anchor) = surfaces[index].anchor else {
            continue;
        };
        let Some((x, y)) = anchor_root(surfaces, &surfaces[index]).map(|root| (root.x, root.y))
        else {
            continue;
        };
        surfaces[index].x = x + anchor.offset.0;
        surfaces[index].y = y + anchor.offset.1;
    }
}

/// The surface at the root of `surface`'s subsurface tree, when it has one.
pub(super) fn subsurface_root(objects: &HashMap<u32, Object>, mut surface: u32) -> Option<u32> {
    const MAX_DEPTH: u32 = 8;
    let mut root = None;
    for _ in 0..=MAX_DEPTH {
        let Some(Object::Surface {
            role: Some(SurfaceRole::Subsurface(id)),
            ..
        }) = objects.get(&surface)
        else {
            return root;
        };
        let Some(&Object::Subsurface { parent, .. }) = objects.get(id) else {
            return root;
        };
        surface = parent;
        root = Some(parent);
    }
    None
}

/// Records where the subsurface `surface` sits on its root, so it follows
/// the root without a commit of its own.
pub(super) fn anchor_subsurface(
    objects: &HashMap<u32, Object>,
    client: u64,
    surfaces: &mut [SurfaceSnapshot],
    surface: u32,
) {
    let root = subsurface_root(objects, surface).and_then(|root| {
        surfaces
            .iter()
            .find(|candidate| candidate.client_id == client && candidate.surface_id == root)
            .map(|candidate| (root, candidate.x, candidate.y))
    });
    if let Some(snapshot) = surfaces
        .iter_mut()
        .find(|candidate| candidate.client_id == client && candidate.surface_id == surface)
    {
        // Its place in the stack stays (`subsurface::restack` sets it); a
        // new subsurface starts above its parent.
        let z = snapshot.anchor.map_or(1, |anchor| anchor.z);
        snapshot.anchor = root.map(|(root, x, y)| SubsurfaceAnchor {
            root,
            offset: (snapshot.x - x, snapshot.y - y),
            z,
        });
    }
}

/// The client surface under `(x, y)`, topmost first, with surface-local
/// coordinates. Application hits include the decoration frame (negative
/// local `y` is the title bar). Floating shell surfaces let the pointer
/// through where they are fully transparent, so the dock's and top bar's
/// shapes, not their bounding boxes, take input. With `modal` (a shell panel
/// is open), only the shell's popovers and menus can be hit.
pub(super) fn content_rect(surface: &SurfaceSnapshot) -> Rect {
    Rect {
        x: surface.x,
        y: surface.y,
        width: surface.width,
        height: surface.height,
    }
}

pub(super) fn begin_resize(
    hub: &mut InputHub,
    id: (u64, u32),
    pointer: (f64, f64),
    start: Rect,
    edges: ResizeEdges,
) {
    if !edges.any() {
        return;
    }
    let limits = hub.wm.window(id).map_or(((0, 0), (0, 0)), |w| {
        (w.min_content_size, w.max_content_size)
    });
    let resize = ResizeDrag::new(id, pointer, start, edges, limits);
    hub.resize_anchor = Some(resize.anchor());
    hub.resize_hover = None;
    if let Some(w) = hub.wm.window_mut(id) {
        w.snapped = None;
    }
    hub.resizing = Some(resize);
}

/// Sends the size the pointer asks for. The window's position and frame
/// follow when the client commits at its new size (`commit_buffer`).
pub(super) fn send_resize_configure(hub: &mut InputHub, resize: &mut ResizeDrag) {
    resize.sent = resize.desired;
    resize.in_flight = true;
    resize.configured = true;
    queue_input(
        hub,
        resize.client,
        RoutedInput::Configure {
            surface: resize.surface,
            width: resize.desired.0,
            height: resize.desired.1,
        },
    );
}

/// Ends a resize. A last configure without the `resizing` state gives the
/// client the final size; the anchor stays until it commits at that size.
pub(super) fn end_resize(hub: &mut InputHub) {
    let Some(mut resize) = hub.resizing.take() else {
        return;
    };
    if resize.configured {
        send_resize_configure(hub, &mut resize);
    } else {
        hub.resize_anchor = None;
    }
}

/// A commit from a window being resized: place it so its anchored edges
/// stay put, and send the size the pointer moved to meanwhile.
pub(super) fn settle_resize(
    hub: &mut InputHub,
    id: (u64, u32),
    size: (u32, u32),
    acked: bool,
    position: &mut (i32, i32),
) {
    if let Some(anchor) = hub.resize_anchor
        && (anchor.client, anchor.surface) == id
    {
        if let Some(right) = anchor.right {
            position.0 = right - size.0 as i32;
        }
        if let Some(bottom) = anchor.bottom {
            position.1 = bottom - size.1 as i32;
        }
        let settled = hub
            .resizing
            .is_none_or(|resize| (resize.client, resize.surface) != id);
        if settled && acked {
            hub.resize_anchor = None;
        }
    }
    if acked
        && let Some(mut resize) = hub.resizing
        && (resize.client, resize.surface) == id
    {
        resize.in_flight = false;
        if resize.desired != resize.sent {
            send_resize_configure(hub, &mut resize);
        }
        hub.resizing = Some(resize);
    }
}

/// Picks the cursor for the border under the pointer.
pub(super) fn refresh_resize_hover(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) {
    let (x, y) = (hub.pointer_x, hub.pointer_y);
    hub.resize_hover =
        resize_hit(surfaces, &hub.wm, hub.active_workspace, x, y).map(|(_, edges)| edges);
}

/// Whether the window can be resized by dragging its border.
pub(super) fn resizable(wm: &WindowManager, surface: &SurfaceSnapshot) -> bool {
    surface.kind == SurfaceKind::Application
        && !surface.fullscreen
        && !surface.maximized
        && !wm.is_phone()
        && !wm.is_window_tiled((surface.client_id, surface.surface_id))
}

/// The floating window whose resize border is under `(x, y)`, and the
/// edges it grabs. Whatever is stacked above the border covers it.
pub(super) fn resize_hit(
    surfaces: &[SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    x: f64,
    y: f64,
) -> Option<((u64, u32), ResizeEdges)> {
    for surface in stacked_candidates(surfaces, wm, workspace, false) {
        if resizable(wm, surface) {
            let frame = hit_bounds(surface, wm);
            let inside = if surface.client_decorated {
                0
            } else {
                wm::RESIZE_BORDER_INSIDE
            };
            if let Some(edges) = wm::resize_edges_at(frame, x, y, inside) {
                return Some(((surface.client_id, surface.surface_id), edges));
            }
        }
        if takes_hit(surface, wm, x, y) {
            return None;
        }
    }
    None
}

pub(super) fn hit_window(
    surfaces: &[SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    x: f64,
    y: f64,
) -> Option<(u64, u32, f64, f64)> {
    hit_surface(surfaces, wm, workspace, x, y, false)
}

pub(super) fn hit_menu(
    surfaces: &[SurfaceSnapshot],
    hub: &InputHub,
) -> Option<(u64, u32, f64, f64)> {
    let (client, id) = hub.keyboard_grab?;
    let menu = surfaces.iter().find(|surface| {
        (surface.client_id, surface.surface_id) == (client, id)
            && surface.kind == SurfaceKind::Overlay
    })?;
    let x = hub.pointer_x - f64::from(menu.x);
    let y = hub.pointer_y - f64::from(menu.y);
    (x >= 0.0 && x < f64::from(menu.width) && y >= 0.0 && y < f64::from(menu.height))
        .then_some((client, id, x, y))
}

pub(super) fn hit_surface(
    surfaces: &[SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    x: f64,
    y: f64,
    modal: bool,
) -> Option<(u64, u32, f64, f64)> {
    stacked_candidates(surfaces, wm, workspace, modal)
        .find(|surface| takes_hit(surface, wm, x, y))
        .map(|surface| {
            (
                surface.client_id,
                surface.surface_id,
                x - f64::from(surface.x),
                y - f64::from(surface.y),
            )
        })
}

/// The surfaces that take pointer input, topmost first.
pub(super) fn stacked_candidates<'a>(
    surfaces: &'a [SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    modal: bool,
) -> impl Iterator<Item = &'a SurfaceSnapshot> {
    let takes_input = |surface: &SurfaceSnapshot| match surface.kind {
        SurfaceKind::Application => {
            let id = (surface.client_id, surface.surface_id);
            !modal
                && !surface.minimized
                && if wm.is_phone() {
                    wm.shows_window(id, surface.workspace)
                } else {
                    surface.workspace == workspace || wm.shows_window(id, surface.workspace)
                }
        }
        // Input method popups (candidates, emoji picker, on-screen keyboard)
        // stay clickable even over modal shell panels like Start search.
        SurfaceKind::Popup => {
            (!modal || super::input_method::is_ime_client(surface.client_id)) && !surface.minimized
        }
        SurfaceKind::Desktop | SurfaceKind::Panel | SurfaceKind::Notification => !modal,
        // While a shell panel is open only the shell's popovers and
        // menus take input.
        SurfaceKind::TrayPopup => !modal || surface.client_id == SHELL_CLIENT,
        // Drag icons are overlays too, but only the shell's take input.
        SurfaceKind::Overlay => surface.client_id == SHELL_CLIENT,
        // The wallpaper takes clicks on empty desktop (deselect, menus).
        SurfaceKind::Wallpaper => !modal,
        SurfaceKind::Subsurface => !modal,
    };
    let mut candidates = surfaces
        .iter()
        .enumerate()
        .filter(|(_, surface)| {
            // Sub-surfaces take input like any surface (Chromium draws its
            // in-window menus and bubbles in them), but only while their
            // window does.
            takes_input(surface) && anchor_root(surfaces, surface).is_none_or(takes_input)
        })
        .collect::<Vec<_>>();
    candidates
        .sort_by_key(|(index, surface)| (subsurface_stack_key(wm, surfaces, surface), *index));
    candidates.into_iter().rev().map(|(_, surface)| surface)
}

/// The rectangle a surface takes the pointer in: the whole frame of a
/// window Crystal decorates, otherwise the surface itself.
pub(super) fn hit_bounds(surface: &SurfaceSnapshot, wm: &WindowManager) -> Rect {
    if surface.kind == SurfaceKind::Application
        && !surface.fullscreen
        && !surface.client_decorated
        && !wm.is_phone()
    {
        let tiled = wm.is_window_tiled((surface.client_id, surface.surface_id));
        DecorationLayout::for_window(
            content_rect(surface),
            WindowState {
                maximized: surface.maximized && !tiled,
                tiled,
                ..WindowState::FLOATING
            },
        )
        .frame
    } else {
        content_rect(surface)
    }
}

/// Whether `surface` takes a press at `(x, y)`.
pub(super) fn takes_hit(surface: &SurfaceSnapshot, wm: &WindowManager, x: f64, y: f64) -> bool {
    let bounds = hit_bounds(surface, wm);
    let inside = x >= f64::from(bounds.x)
        && x < f64::from(bounds.x + bounds.width as i32)
        && y >= f64::from(bounds.y)
        && y < f64::from(bounds.y + bounds.height as i32);
    // Applications and the desktop take clicks on their whole area;
    // floating shell glass only where it is drawn.
    inside
        && in_input_region(surface, x, y)
        && (matches!(
            surface.kind,
            SurfaceKind::Application | SurfaceKind::Desktop
        ) || opaque_at(surface, x, y))
}

/// Whether `(x, y)` is inside the surface's input region. Crystal's frame
/// around the content always takes input.
pub(super) fn in_input_region(surface: &SurfaceSnapshot, x: f64, y: f64) -> bool {
    let Some(region) = surface.input_region.as_deref() else {
        return true;
    };
    let (x, y) = (x - f64::from(surface.x), y - f64::from(surface.y));
    let in_content =
        x >= 0.0 && y >= 0.0 && x < f64::from(surface.width) && y < f64::from(surface.height);
    !in_content
        || region.iter().any(|&(left, top, width, height)| {
            x >= f64::from(left)
                && y >= f64::from(top)
                && x < f64::from(left) + f64::from(width)
                && y < f64::from(top) + f64::from(height)
        })
}

const INPUT_ALPHA_THRESHOLD: u32 = 0x50;

/// Whether a surface's pixel at output position `(x, y)` is solid enough to
/// take input (above the glass alpha threshold, so soft shadows do not).
/// Opaque (XRGB) buffers always are, and so are GPU buffers: Crystal holds
/// no pixels of those, and their window geometry (shadows cropped off) is
/// all that is shown.
pub(super) fn opaque_at(surface: &SurfaceSnapshot, x: f64, y: f64) -> bool {
    if !surface.argb || surface.dmabuf.is_some() {
        return true;
    }
    // The buffer may be denser than the surface (a display scaled above
    // 100%): look at the buffer pixel under the point.
    let (buffer_width, buffer_height) = match surface.buffer_size {
        (0, _) | (_, 0) => (surface.width, surface.height),
        size => size,
    };
    if surface.width == 0
        || surface.height == 0
        || surface.pixels.len() != buffer_width as usize * buffer_height as usize
    {
        return true;
    }
    let local = |value: f64, origin: i32, logical: u32, buffer: u32| {
        ((value - f64::from(origin)) * f64::from(buffer) / f64::from(logical)) as usize
    };
    let column = local(x, surface.x, surface.width, buffer_width);
    let row = local(y, surface.y, surface.height, buffer_height);
    column < buffer_width as usize
        && surface
            .pixels
            .get(row * buffer_width as usize + column)
            .is_some_and(|pixel| pixel >> 24 > INPUT_ALPHA_THRESHOLD)
}

/// Super tap and Super+R: open Start (`panel` is `PANEL_START` or
/// `PANEL_START_SEARCH`), or close it when it is already open. The shell
/// owns Start itself and confirms with `set_active_panel`.
/// Shows the phone home screen: nothing has focus, every app stays open.
pub(super) fn phone_go_home(hub: &mut InputHub) {
    hub.wm.phone_go_home();
    set_keyboard_focus(hub, None);
}

/// Brings phone app `id` to the front.
pub(super) fn phone_activate(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    id: (u64, u32),
) {
    if let Some(index) = surfaces
        .iter()
        .position(|s| (s.client_id, s.surface_id) == id)
    {
        surfaces[index].minimized = false;
        let window = surfaces.remove(index);
        surfaces.push(window);
    }
    hub.wm.set_focused(Some(id));
    set_keyboard_focus(hub, Some(id));
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

pub(super) fn apply_home_gesture(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    gesture: HomeGesture,
    output: (u32, u32),
) {
    match gesture {
        HomeGesture::Home => phone_go_home(hub),
        HomeGesture::Switcher => open_switcher(hub, surfaces, output),
        HomeGesture::Previous | HomeGesture::Next => {
            let step = if gesture == HomeGesture::Next { 1 } else { -1 };
            if let Some(id) = hub.wm.phone_cycle(step) {
                phone_activate(hub, surfaces, id);
            }
        }
    }
}

pub(super) fn card_dmabuf(s: &SurfaceSnapshot) -> Option<CardDmabuf> {
    s.dmabuf.as_ref().map(|buffer| CardDmabuf {
        id: (s.client_id, s.surface_id),
        buffer: Arc::clone(buffer),
        buffer_size: s.buffer_size,
        source_offset: s.source_offset,
        buffer_transform: s.buffer_transform,
        argb: s.argb,
        color: s.color,
        history: s.history.clone(),
    })
}

/// Opens the phone app switcher: closes shell panels and builds one card
/// per open app from its last frame, scaled once.
pub(super) fn open_switcher(hub: &mut InputHub, surfaces: &[SurfaceSnapshot], output: (u32, u32)) {
    if !hub.wm.is_phone() || hub.switcher.is_some() {
        return;
    }
    close_panel(hub);
    hub.request_panel(protocol::PANEL_SWITCHER);
    hub.home_swipe = None;
    hub.switcher_touch = None;
    hub.touchpad_swipe = None;
    hub.wm.set_phone_drag(None);
    let sources = card_sources(surfaces, hub.wm.phone_recent());
    let animations = hub.wm.animations_enabled();
    hub.switcher = Some(Switcher::open(
        &sources,
        output,
        wm::phone_area(output),
        animations,
    ));
    update_pointer_focus(hub, None);
}

/// The cards for `ids`, from their windows' last frames.
fn card_sources(
    surfaces: &[SurfaceSnapshot],
    ids: impl IntoIterator<Item = crate::wm::WindowId>,
) -> Vec<CardSource<'_>> {
    ids.into_iter()
        .filter_map(|id| {
            surfaces
                .iter()
                .find(|s| s.kind == SurfaceKind::Application && (s.client_id, s.surface_id) == id)
                .map(|s| CardSource {
                    id,
                    app_id: &s.app_id,
                    title: &s.title,
                    pixels: s.held_pixels(),
                    buffer_size: s.buffer_size,
                    argb: s.argb,
                    dmabuf: card_dmabuf(s),
                })
        })
        .collect()
}

/// Cuts the snapshots the open switcher's row scrolled to. Returns whether
/// any changed.
pub(super) fn refresh_switcher_snapshots(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) -> bool {
    let Some(switcher) = hub.switcher.as_mut() else {
        return false;
    };
    if !switcher.wants_snapshots() {
        return false;
    }
    let sources = card_sources(surfaces, hub.wm.phone_recent());
    switcher.update_snapshots(&sources)
}

/// Input while the switcher is open: it takes touch, pointer, and keyboard.
pub(super) fn route_switcher_input(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    event: InputEvent,
    now: Instant,
) {
    let Some(switcher) = hub.switcher.as_mut() else {
        return;
    };
    let action = match event {
        InputEvent::TouchDown { id, x, y } => {
            if hub.switcher_touch.is_none() {
                hub.switcher_touch = Some(id);
                switcher.press(x, y)
            } else {
                SwitcherAction::None
            }
        }
        InputEvent::TouchMotion { id, x, y } => {
            if hub.switcher_touch == Some(id) {
                switcher.motion(x, y);
            }
            SwitcherAction::None
        }
        InputEvent::TouchUp { id } => {
            if hub.switcher_touch == Some(id) {
                hub.switcher_touch = None;
                switcher.release(now)
            } else {
                SwitcherAction::None
            }
        }
        InputEvent::TouchCancel => {
            if hub.switcher_touch.take().is_some() {
                switcher.cancel_press();
            }
            SwitcherAction::None
        }
        InputEvent::PointerMotion { x, y } => {
            hub.pointer_x = x;
            hub.pointer_y = y;
            switcher.motion(x, y);
            SwitcherAction::None
        }
        InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        } => switcher.press(hub.pointer_x, hub.pointer_y),
        InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        } => switcher.release(now),
        InputEvent::PointerAxis { value, .. } if value.abs() > 0.01 => {
            switcher.step(if value > 0.0 { 1 } else { -1 });
            SwitcherAction::None
        }
        InputEvent::Key { key, pressed } => {
            if matches!(key, 42 | 54) {
                hub.shift_down = pressed;
            }
            if matches!(key, 100 | 125 | 126) {
                hub.super_down = pressed;
                hub.super_tap = false;
                return;
            }
            match (pressed, key) {
                (false, _) => SwitcherAction::None,
                // Super+Tab again returns to the app.
                (true, 15) if hub.super_down => SwitcherAction::Return,
                (true, _) => switcher.key(key, now),
            }
        }
        InputEvent::Focus(false) => {
            hub.super_down = false;
            hub.shift_down = false;
            SwitcherAction::None
        }
        _ => SwitcherAction::None,
    };
    match action {
        SwitcherAction::None => {
            refresh_switcher_snapshots(hub, surfaces);
        }
        SwitcherAction::Open(id) => {
            hub.switcher = None;
            hub.switcher_touch = None;
            phone_activate(hub, surfaces, id);
        }
        SwitcherAction::Close(id) => {
            queue_input(hub, id.0, RoutedInput::Close { surface: id.1 });
            if hub.switcher.as_ref().is_some_and(Switcher::finished) {
                hub.switcher = None;
                hub.switcher_touch = None;
                phone_go_home(hub);
            } else {
                refresh_switcher_snapshots(hub, surfaces);
            }
        }
        SwitcherAction::Home => {
            hub.switcher = None;
            hub.switcher_touch = None;
            phone_go_home(hub);
        }
        SwitcherAction::Return => {
            hub.switcher = None;
            hub.switcher_touch = None;
        }
    }
}

/// Every desktop window the switcher and overview show, most recently
/// used first. Dialogs come with their parent.
pub(super) fn window_sources<'a>(
    hub: &InputHub,
    surfaces: &'a [SurfaceSnapshot],
) -> Vec<WindowSource<'a>> {
    let mut windows: Vec<&wm::ManagedWindow> = hub
        .wm
        .windows()
        .iter()
        .filter(|w| w.parent.is_none())
        .collect();
    windows.sort_by_key(|w| std::cmp::Reverse(w.z_order));
    windows
        .into_iter()
        .filter_map(|w| {
            let s = surfaces.iter().find(|s| {
                s.kind == SurfaceKind::Application && (s.client_id, s.surface_id) == w.id
            })?;
            Some(WindowSource {
                id: w.id,
                app_id: &s.app_id,
                title: &s.title,
                pixels: s.held_pixels(),
                buffer_size: s.buffer_size,
                argb: s.argb,
                dmabuf: card_dmabuf(s),
                workspace: w.workspace,
                frame: Rect {
                    x: s.x,
                    y: s.y,
                    width: s.width,
                    height: s.height,
                },
            })
        })
        .take(views::MAX_WINDOWS)
        .collect()
}

/// Takes the keyboard from the focused window while a view is open, so it
/// does not see Alt or Super held forever.
pub(super) fn take_keyboard_for_view(hub: &mut InputHub) {
    close_panel(hub);
    hub.view_focus = hub.keyboard_focus;
    set_keyboard_focus(hub, None);
    update_pointer_focus(hub, None);
}

pub(super) fn open_alt_tab(
    hub: &mut InputHub,
    surfaces: &[SurfaceSnapshot],
    output: (u32, u32),
    now: Instant,
) {
    if hub.wm.is_phone() || hub.alt_tab.is_some() || hub.overview.is_some() {
        return;
    }
    let windows = window_sources(hub, surfaces);
    if windows.is_empty() {
        return;
    }
    let view = AltTab::open(
        &windows,
        output,
        hub.shift_down,
        hub.wm.animations_enabled(),
        now,
    );
    drop(windows);
    hub.alt_tab = Some(view);
    take_keyboard_for_view(hub);
}

pub(super) fn open_overview(
    hub: &mut InputHub,
    surfaces: &[SurfaceSnapshot],
    output: (u32, u32),
    now: Instant,
) {
    if hub.wm.is_phone() || hub.alt_tab.is_some() || hub.overview.is_some() {
        return;
    }
    let windows = window_sources(hub, surfaces);
    let view = Overview::open(
        &windows,
        hub.wm.active_workspace(),
        hub.wm.workspace_occupancy(),
        output,
        hub.wm.animations_enabled(),
        now,
    );
    drop(windows);
    hub.overview = Some(view);
    take_keyboard_for_view(hub);
    // The shell closes its panels and banner, as for the phone switcher.
    hub.request_panel(protocol::PANEL_SWITCHER);
}

/// Brings an open view in line with the windows (live thumbnails, closed
/// windows, workspace moves).
pub(super) fn refresh_views(hub: &mut InputHub, surfaces: &[SurfaceSnapshot], now: Instant) {
    if hub.alt_tab.is_none() && hub.overview.is_none() {
        return;
    }
    let windows = window_sources(hub, surfaces);
    let active = hub.wm.active_workspace();
    let occupancy = hub.wm.workspace_occupancy();
    // The sources borrow `surfaces`, not the hub, but the borrow checker
    // sees `hub.wm`; collect what the views need first.
    let InputHub {
        alt_tab, overview, ..
    } = hub;
    if let Some(view) = alt_tab.as_mut() {
        view.refresh(&windows, now);
    }
    if let Some(view) = overview.as_mut() {
        view.refresh(&windows, active, occupancy, now);
    }
}

/// Closes the switcher or overview, bringing `activate` to the front, or
/// giving the keyboard back to the window that had it.
pub(super) fn close_view(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    activate: Option<(u64, u32)>,
    output: (u32, u32),
    now: Instant,
) {
    hub.alt_tab = None;
    hub.overview = None;
    hub.search_xkb = None;
    let previous = hub.view_focus.take();
    match activate.filter(|&id| hub.wm.contains(id)) {
        Some(id) => desk_activate(hub, surfaces, id, output, now),
        None => {
            let focus = previous
                .filter(|&id| {
                    hub.wm
                        .window(id)
                        .is_some_and(|w| w.workspace == hub.active_workspace && !w.minimized)
                })
                .or_else(|| hub.wm.focused());
            set_keyboard_focus(hub, focus);
        }
    }
}

/// Shows `id`'s workspace, restores the window if minimized, and brings it
/// to the front with the keyboard.
pub(super) fn desk_activate(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    id: (u64, u32),
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    let Some(index) = surfaces
        .iter()
        .position(|s| (s.client_id, s.surface_id) == id)
    else {
        return;
    };
    surfaces[index].minimized = false;
    let (workspace, minimized) = hub
        .wm
        .window(id)
        .map_or((surfaces[index].workspace, false), |w| {
            (w.workspace, w.minimized)
        });
    if hub.wm.set_workspace(workspace, output, reserved, now) {
        hub.active_workspace = hub.wm.active_workspace();
        hub.pointer_focus = None;
    }
    hub.wm.set_focused(Some(id));
    if minimized {
        hub.wm
            .relayout_workspace(workspace, output, reserved, now, true);
    }
    let window = surfaces.remove(index);
    surfaces.push(window);
    set_keyboard_focus(hub, Some(id));
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

/// Moves a window to another workspace from the overview.
pub(super) fn desk_move(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    workspace: u8,
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    let target = workspace.min(wm::MAX_WORKSPACE);
    if !hub.wm.move_to_workspace(id, target, output, reserved, now) {
        return;
    }
    if let Some(surface) = surfaces
        .iter_mut()
        .find(|s| (s.client_id, s.surface_id) == id)
    {
        surface.workspace = target;
    }
    if hub.view_focus == Some(id) {
        hub.view_focus = None;
    }
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

pub(super) fn apply_view_action(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    action: ViewAction,
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    match action {
        ViewAction::None => {}
        ViewAction::Cancel => close_view(hub, surfaces, None, output, now),
        ViewAction::Activate(id) => close_view(hub, surfaces, Some(id), output, now),
        ViewAction::CloseWindow(id) => queue_input(hub, id.0, RoutedInput::Close { surface: id.1 }),
        ViewAction::MoveWindow(id, workspace) => {
            desk_move(hub, surfaces, id, workspace, output, now);
            refresh_views(hub, surfaces, now);
        }
        ViewAction::Workspace(workspace) => {
            if hub.wm.set_workspace(workspace, output, reserved, now) {
                hub.active_workspace = hub.wm.active_workspace();
                hub.pointer_focus = None;
                hub.view_focus = hub.wm.focused();
                sync_wm_to_surfaces_and_configure(hub, surfaces);
            }
            refresh_views(hub, surfaces, now);
        }
    }
}

/// Tracks Shift, Ctrl, Alt, and Super while a view holds the keyboard.
/// Returns whether `key` was a modifier.
pub(super) fn track_view_modifier(hub: &mut InputHub, key: u32, pressed: bool) -> bool {
    match key {
        42 | 54 => hub.shift_down = pressed,
        29 | 97 => hub.ctrl_down = pressed,
        56 => hub.alt_down = pressed,
        100 if hub.right_alt_plain => hub.alt_down = pressed,
        100 | 125 | 126 => {
            if pressed && !hub.super_down {
                hub.super_tap = true;
            }
            hub.super_down = pressed;
        }
        _ => {
            if pressed {
                hub.super_tap = false;
            }
            return false;
        }
    }
    true
}

/// Input while `Alt+Tab` is open: it takes the pointer and keyboard until
/// Alt goes up.
pub(super) fn route_alt_tab_input(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    event: InputEvent,
    output: (u32, u32),
    now: Instant,
) {
    let action = match event {
        InputEvent::PointerMotion { x, y } => {
            hub.pointer_x = x;
            hub.pointer_y = y;
            if let Some(view) = hub.alt_tab.as_mut().filter(|view| view.visible(now)) {
                view.motion(x, y);
            }
            ViewAction::None
        }
        InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        } => {
            let (x, y) = (hub.pointer_x, hub.pointer_y);
            hub.alt_tab
                .as_mut()
                .filter(|view| view.visible(now))
                .map_or(ViewAction::None, |view| view.press(x, y))
        }
        InputEvent::Key { key, pressed } => {
            let was_alt = hub.alt_down;
            if track_view_modifier(hub, key, pressed) {
                if was_alt && !hub.alt_down {
                    hub.alt_tab
                        .as_ref()
                        .map_or(ViewAction::Cancel, AltTab::release)
                } else {
                    ViewAction::None
                }
            } else if pressed {
                let shift = hub.shift_down;
                hub.alt_tab
                    .as_mut()
                    .map_or(ViewAction::None, |view| view.key(key, shift))
            } else {
                ViewAction::None
            }
        }
        InputEvent::Focus(false) => {
            hub.super_down = false;
            hub.shift_down = false;
            hub.ctrl_down = false;
            hub.alt_down = false;
            ViewAction::Cancel
        }
        _ => ViewAction::None,
    };
    apply_view_action(hub, surfaces, action, output, now);
}

/// The text a key types into the overview search, read with the
/// configured layout.
pub(super) fn search_text(hub: &mut InputHub, key: u32, pressed: bool) -> Option<String> {
    if hub.search_xkb.is_none() && pressed {
        let [layout, variant, options, model] = &hub.xkb_names;
        let names = crystal_sys::xkb::RuleNames {
            rules: None,
            model: (!model.is_empty()).then_some(model.as_str()),
            layout: (!layout.is_empty()).then_some(layout.as_str()),
            variant: (!variant.is_empty()).then_some(variant.as_str()),
            options: (!options.is_empty()).then_some(options.as_str()),
        };
        let mut state = crystal_sys::xkb::Keymap::from_names(&names)
            .and_then(|keymap| keymap.new_state())
            .ok()?;
        state.set_locked_layout(hub.current_group);
        if hub.shift_down {
            state.update_key(42, true);
        }
        hub.search_xkb = Some(state);
    }
    let state = hub.search_xkb.as_mut()?;
    state.update_key(key, pressed);
    if !pressed || hub.ctrl_down || hub.alt_down || hub.super_down {
        return None;
    }
    state.key_utf8(key)
}

/// Travel (logical pixels) before a 3- or 4-finger touchpad swipe locks
/// onto horizontal (workspace) or vertical (overview) axis.
const TOUCHPAD_SWIPE_AXIS_LOCK: f64 = 12.0;
/// Minimum travel (logical pixels) for a 3- or 4-finger touchpad swipe to
/// commit on release.
const TOUCHPAD_SWIPE_THRESHOLD: f64 = 48.0;

/// Handles 3- and 4-finger touchpad swipes at the compositor level:
/// horizontal swipes step workspaces; vertical swipe up opens the overview
/// and swipe down closes it. Returns `true` when the gesture was consumed
/// by the compositor (and must not be forwarded to clients).
pub(super) fn handle_touchpad_gesture(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    gesture: crystal_sys::input::Gesture,
    output: (u32, u32),
    reserved: (u32, u32),
    now: Instant,
) -> bool {
    use super::{SwipeAxis, TouchpadSwipe};
    use crystal_sys::input::Gesture;

    match gesture {
        Gesture::SwipeBegin { fingers: 3 | 4 } => {
            let inhibited = keyboard_target(hub)
                .is_some_and(|focused| hub.shortcut_inhibitors.contains(&focused));
            if hub.wm.is_phone()
                || inhibited
                || hub.active_panel.is_some()
                || hub.alt_tab.is_some()
                || hub.switcher.is_some()
            {
                return false;
            }
            hub.touchpad_swipe = Some(TouchpadSwipe {
                dx: 0.0,
                dy: 0.0,
                axis: None,
            });
            true
        }
        Gesture::SwipeUpdate { dx, dy } => {
            let Some(swipe) = hub.touchpad_swipe.as_mut() else {
                return false;
            };
            swipe.dx += dx;
            swipe.dy += dy;
            if swipe.axis.is_none()
                && swipe.dx.abs().max(swipe.dy.abs()) >= TOUCHPAD_SWIPE_AXIS_LOCK
            {
                swipe.axis = Some(if swipe.dx.abs() >= swipe.dy.abs() {
                    SwipeAxis::Horizontal
                } else {
                    SwipeAxis::Vertical
                });
            }
            true
        }
        Gesture::SwipeEnd { cancelled } => {
            let Some(swipe) = hub.touchpad_swipe.take() else {
                return false;
            };
            if cancelled {
                return true;
            }
            let axis = swipe.axis.unwrap_or_else(|| {
                if swipe.dx.abs() >= swipe.dy.abs() {
                    SwipeAxis::Horizontal
                } else {
                    SwipeAxis::Vertical
                }
            });
            match axis {
                SwipeAxis::Horizontal if swipe.dx.abs() >= TOUCHPAD_SWIPE_THRESHOLD => {
                    // Swipe left moves to the next workspace; right to the previous.
                    let delta = if swipe.dx < 0.0 { 1 } else { -1 };
                    if hub.wm.step_workspace(delta, output, reserved, now) {
                        hub.active_workspace = hub.wm.active_workspace();
                        if hub.overview.is_some() {
                            refresh_views(hub, surfaces, now);
                        } else {
                            hub.pointer_focus = None;
                            let next_focus = hub.wm.focused();
                            set_keyboard_focus(hub, next_focus);
                        }
                        sync_wm_to_surfaces_and_configure(hub, surfaces);
                    }
                }
                SwipeAxis::Vertical if swipe.dy.abs() >= TOUCHPAD_SWIPE_THRESHOLD => {
                    if swipe.dy < 0.0 {
                        open_overview(hub, surfaces, output, now);
                    } else if hub.overview.is_some() {
                        close_view(hub, surfaces, None, output, now);
                    }
                }
                _ => {}
            }
            true
        }
        _ => false,
    }
}

/// Input while the overview is open: it takes the pointer and keyboard.
pub(super) fn route_overview_input(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    event: InputEvent,
    output: (u32, u32),
    now: Instant,
) {
    if let InputEvent::Gesture(gesture) = event {
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        handle_touchpad_gesture(hub, surfaces, gesture, output, reserved, now);
        return;
    }
    let (x, y) = (hub.pointer_x, hub.pointer_y);
    let action = match event {
        InputEvent::PointerMotion { x, y } => {
            hub.pointer_x = x;
            hub.pointer_y = y;
            if let Some(view) = hub.overview.as_mut() {
                view.motion(x, y);
            }
            ViewAction::None
        }
        InputEvent::PointerButton { button, pressed } => match (button, pressed) {
            (0x110, true) | (0x112, true) => hub
                .overview
                .as_mut()
                .map_or(ViewAction::None, |view| view.press(x, y, button == 0x112)),
            (0x110, false) => hub
                .overview
                .as_mut()
                .map_or(ViewAction::None, Overview::release),
            _ => ViewAction::None,
        },
        InputEvent::Key { key, pressed } => {
            let was_super = hub.super_down;
            if track_view_modifier(hub, key, pressed) {
                if let Some(state) = hub.search_xkb.as_mut() {
                    state.update_key(key, pressed);
                }
                // A tap on Super closes the overview, like Esc.
                if was_super && !hub.super_down && std::mem::take(&mut hub.super_tap) {
                    ViewAction::Cancel
                } else {
                    ViewAction::None
                }
            } else if pressed && key == 15 && hub.super_down {
                // Super+Tab again closes it.
                ViewAction::Cancel
            } else if pressed && matches!(key, 1 | 14 | 15 | 28 | 96 | 103 | 105 | 106 | 108 | 111)
            {
                hub.overview
                    .as_mut()
                    .map_or(ViewAction::None, |view| view.key(key))
            } else {
                if let Some(text) = search_text(hub, key, pressed)
                    && let Some(view) = hub.overview.as_mut()
                {
                    view.type_text(&text);
                }
                ViewAction::None
            }
        }
        InputEvent::Focus(false) => {
            hub.super_down = false;
            hub.shift_down = false;
            hub.ctrl_down = false;
            hub.alt_down = false;
            ViewAction::None
        }
        _ => ViewAction::None,
    };
    apply_view_action(hub, surfaces, action, output, now);
}

pub(super) fn toggle_start(hub: &mut InputHub, panel: u32) {
    let open = matches!(
        hub.active_panel,
        Some(protocol::PANEL_START | protocol::PANEL_START_SEARCH)
    );
    if open {
        close_panel(hub);
    } else {
        hub.active_panel = Some(panel);
        hub.request_panel(panel);
    }
}

/// Closes whichever shell panel is open and returns the keyboard to the
/// focused window.
pub(super) fn close_panel(hub: &mut InputHub) {
    if hub.active_panel.take().is_some() {
        hub.request_panel(protocol::PANEL_CLOSE);
    }
    set_keyboard_grab(hub, None);
}

/// Keys and buttons remembered as held. More than anyone presses at once.
const MAX_HELD_KEYS: usize = 64;

/// `BTN_LEFT`, which a finger or pen tip dragging a window releases.
pub(super) const BTN_LEFT: u32 = 0x110;

/// Where `contact` is down on a surface of `client`, if it is.
pub(super) fn contact_held_at(hub: &InputHub, contact: Contact, client: u64) -> Option<(f64, f64)> {
    match contact {
        Contact::Touch(touch) => hub
            .touch_points
            .get(&touch)
            .filter(|point| point.client == client)
            .map(|point| point.at),
        Contact::Tool(tool) => super::tablet::held_at(hub, tool, client),
    }
}

/// A window drag or a drag and drop takes `contact`, down at `at`, over:
/// it moves the pointer from now on ([`contact_drag_input`]), and its
/// client sees it no more.
pub(super) fn begin_contact_drag(hub: &mut InputHub, contact: Contact, at: (f64, f64)) {
    (hub.pointer_x, hub.pointer_y) = at;
    hub.contact_drag = Some(contact);
    match contact {
        Contact::Touch(touch) => {
            hub.touch_points.remove(&touch);
        }
        Contact::Tool(tool) => super::tablet::lift_for_drag(hub, tool),
    }
}

/// Input from the finger or pen tip moving or resizing a window for its
/// client, or dragging its data ([`InputHub::contact_drag`]), becomes what a
/// mouse drag sees: motion moves the pointer, lifting it releases the
/// button. `data_drag` says a drag and drop is running. Returns whether to
/// release the drag first, and what is left to route.
pub(super) fn contact_drag_input(
    hub: &mut InputHub,
    event: InputEvent,
    data_drag: bool,
) -> (bool, Option<InputEvent>) {
    use crystal_sys::input::TabletEvent;
    enum Step {
        Move(f64, f64),
        Lift,
        /// Ends the drag; the event still goes on.
        Cancel,
    }
    let Some(contact) = hub.contact_drag else {
        return (false, Some(event));
    };
    let step = match (contact, event) {
        (Contact::Touch(held), InputEvent::TouchMotion { id, x, y }) if id == held => {
            Step::Move(x, y)
        }
        (Contact::Touch(held), InputEvent::TouchUp { id }) if id == held => Step::Lift,
        (Contact::Touch(_), InputEvent::TouchCancel) => Step::Cancel,
        (Contact::Tool(held), InputEvent::Tablet(TabletEvent::Axis { tool, axes, .. }))
            if tool.id == held =>
        {
            Step::Move(axes.x, axes.y)
        }
        (Contact::Tool(held), InputEvent::Tablet(TabletEvent::Tip { tool, down, .. }))
            if tool.id == held && !down =>
        {
            Step::Lift
        }
        (
            Contact::Tool(held),
            InputEvent::Tablet(TabletEvent::Proximity {
                tool,
                entered: false,
                ..
            }),
        ) if tool.id == held => Step::Cancel,
        _ => return (false, Some(event)),
    };
    let dragging = data_drag
        || hub.dragging.is_some()
        || hub.resizing.is_some()
        || hub.swap_dragging.is_some();
    match step {
        Step::Move(x, y) if dragging => (false, Some(InputEvent::PointerMotion { x, y })),
        Step::Move(..) => {
            // The drag ended another way: the contact is ordinary input
            // again (a finger the drag took is no longer routed).
            hub.contact_drag = None;
            (false, Some(event))
        }
        // Its client was told the tip lifted when the drag began.
        Step::Lift => {
            hub.contact_drag = None;
            (dragging, None)
        }
        Step::Cancel => {
            hub.contact_drag = None;
            (dragging, Some(event))
        }
    }
}

/// Follows which keys and buttons are down. Answers whether `event` belongs
/// to a press the lock screen got, so nobody else may see it.
pub(super) fn track_held(hub: &mut InputHub, event: InputEvent) -> bool {
    let (code, pressed) = match event {
        InputEvent::Key { key, pressed } => (key, pressed),
        InputEvent::PointerButton { button, pressed } => (button, pressed),
        InputEvent::Focus(false) => {
            // The host of a nested session reports no releases from here on.
            hub.held_keys.clear();
            hub.stale_keys.clear();
            return false;
        }
        _ => return false,
    };
    if pressed {
        if hub.held_keys.len() < MAX_HELD_KEYS {
            hub.held_keys.insert(code);
        }
        return hub.stale_keys.contains(&code);
    }
    hub.held_keys.remove(&code);
    let stale = hub.stale_keys.remove(&code);
    if stale {
        modifiers_from_held(hub);
    }
    stale
}

/// Sets the shortcut modifiers from the keys that are down.
fn modifiers_from_held(hub: &mut InputHub) {
    let down = |keys: &[u32]| keys.iter().any(|key| hub.held_keys.contains(key));
    let right_alt = down(&[100]);
    let (shift, ctrl) = (down(&[42, 54]), down(&[29, 97]));
    let alt = down(&[56]) || (right_alt && hub.right_alt_plain);
    let super_down = down(&[125, 126]) || (right_alt && !hub.right_alt_plain);
    hub.shift_down = shift;
    hub.ctrl_down = ctrl;
    hub.alt_down = alt;
    hub.super_down = super_down;
}

/// Ends every drag, swipe, and resize and forgets the modifiers: their
/// releases will not arrive here.
pub(super) fn abandon_gestures(hub: &mut InputHub) {
    hub.dragging = None;
    hub.swap_dragging = None;
    hub.pressed_decoration = None;
    end_resize(hub);
    hub.resize_hover = None;
    hub.home_swipe = None;
    hub.switcher_touch = None;
    hub.touchpad_swipe = None;
    hub.wm.set_phone_drag(None);
    hub.super_down = false;
    hub.super_tap = false;
    hub.shift_down = false;
    hub.ctrl_down = false;
    hub.alt_down = false;
    hub.wm.set_snap_preview(None);
    hub.snap_hover = None;
    hub.snap_popup = None;
}

/// Takes the keyboard and pointer from every client and view for the lock
/// screen, releasing all they hold.
pub(super) fn lock_session(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    output: (u32, u32),
    now: Instant,
) {
    for (client, button) in std::mem::take(&mut hub.client_buttons) {
        let release = RoutedInput::PointerButton {
            button,
            pressed: false,
        };
        queue_input(hub, client, release);
    }
    update_pointer_focus(hub, None);
    if let Some((client, surface)) = keyboard_target(hub) {
        queue_input(hub, client, RoutedInput::KeyboardLeave { surface });
    }
    hub.session_locked = true;
    input_method::release_grabbed_keys(hub);
    input_method::sync_focus(hub);
    release_stale_pointer_lock(hub);
    abandon_gestures(hub);
    hub.reader_keys.clear();
    for id in std::mem::take(&mut hub.active_portal_shortcuts) {
        hub.shortcut_events.push_back((id, 0));
    }
    if hub.alt_tab.is_some() || hub.overview.is_some() {
        close_view(hub, surfaces, None, output, now);
    }
}

/// Gives the keyboard back after [`lock_session`].
pub(super) fn unlock_session(hub: &mut InputHub) {
    hub.session_locked = false;
    hub.stale_keys.clone_from(&hub.held_keys);
    modifiers_from_held(hub);
    // A pointer that rests in a hot corner did not enter it just now.
    hub.hot_corner_armed = [false; 4];
    if let Some(target) = keyboard_target(hub) {
        enter_keyboard(hub, target);
    }
}

/// The surface that has the keyboard: an open shell panel's, or the focused
/// window. None while the session is locked.
pub(super) fn keyboard_target(hub: &InputHub) -> Option<(u64, u32)> {
    if hub.session_locked {
        return None;
    }
    hub.keyboard_grab.or(hub.keyboard_focus)
}

/// Moves the keyboard to a shell surface (`Some`) or back to the focused
/// window (`None`), sending leave and enter events on both sides.
pub(super) fn set_keyboard_grab(hub: &mut InputHub, grab: Option<(u64, u32)>) {
    if grab == hub.keyboard_grab {
        return;
    }
    if let Some((client, surface)) = keyboard_target(hub) {
        queue_input(hub, client, RoutedInput::KeyboardLeave { surface });
    }
    hub.keyboard_grab = grab;
    if let Some(target) = keyboard_target(hub) {
        enter_keyboard(hub, target);
    }
    input_method::sync_focus(hub);
}

/// Gives the keyboard to a surface: `enter`, then the current modifiers, as
/// `wl_keyboard` requires. A client hears modifiers only while it has the
/// keyboard, so the ones it last saw may be long released (Super, when it
/// closed Start).
fn enter_keyboard(hub: &mut InputHub, (client, surface): (u64, u32)) {
    queue_input(hub, client, RoutedInput::KeyboardEnter { surface });
    let modifiers = RoutedInput::Modifiers {
        depressed: hub.depressed_modifiers,
        latched: hub.latched_modifiers,
        locked: hub.locked_modifiers,
        group: hub.current_group,
    };
    queue_input(hub, client, modifiers);
}

pub(super) fn update_pointer_focus(hub: &mut InputHub, hit: Option<(u64, u32, f64, f64)>) {
    let focus = hit.map(|(client, surface, _, _)| (client, surface));
    if focus != hub.pointer_focus {
        if let Some((client, surface)) = hub.pointer_focus {
            queue_input(hub, client, RoutedInput::PointerLeave { surface });
        }
        if let Some((client, surface, x, y)) = hit {
            queue_input(hub, client, RoutedInput::PointerEnter { surface, x, y });
        }
        hub.pointer_focus = focus;
    }
}
/// Whether `client` may hold the pointer locked or confined: it has the
/// keyboard and no shell panel, switcher, or overview is open.
pub(super) fn pointer_lock_allowed(hub: &InputHub, client: u64) -> bool {
    !hub.session_locked
        && hub.keyboard_focus.is_some_and(|(focus, _)| focus == client)
        && hub.active_panel.is_none()
        && hub.switcher.is_none()
        && hub.alt_tab.is_none()
        && hub.overview.is_none()
}

/// Ends a pointer lock its client may no longer hold, telling the client.
pub(super) fn release_stale_pointer_lock(hub: &mut InputHub) {
    if let Some((client, surface)) = hub.pointer_lock
        && !pointer_lock_allowed(hub, client)
    {
        hub.pointer_lock = None;
        queue_input(hub, client, RoutedInput::PointerUnconstrain { surface });
    }
}

/// Ends the popup grab: every grabbing popup gets `popup_done`, topmost
/// first. The keyboard focus is the caller's to move.
pub(super) fn end_popup_grab(hub: &mut InputHub) {
    for (client, popup, _) in std::mem::take(&mut hub.popup_grabs).into_iter().rev() {
        queue_input(hub, client, RoutedInput::PopupDone { popup });
    }
}

/// The keyboard target while `focus` is the focused window: the topmost
/// grabbing popup when it belongs to that window's client.
pub(super) fn popup_focus(hub: &InputHub, focus: Option<(u64, u32)>) -> Option<(u64, u32)> {
    match (hub.popup_grabs.last(), focus) {
        (Some(&(client, _, surface)), Some((focused, _))) if client == focused => {
            Some((client, surface))
        }
        _ => focus,
    }
}

pub(super) fn set_keyboard_focus(hub: &mut InputHub, focus: Option<(u64, u32)>) {
    // Focus moving to another client ends its popup grab.
    if let Some(&(grab_client, _, _)) = hub.popup_grabs.first()
        && focus.is_none_or(|(client, _)| client != grab_client)
    {
        end_popup_grab(hub);
    }
    // A window with a modal dialog open hands the keyboard to the dialog.
    let focus = focus.map(|id| hub.wm.modal_target(id));
    if let Some(id) = focus {
        hub.attention.remove(&id);
    }
    if focus == hub.keyboard_focus {
        return;
    }
    if hub.keyboard_grab.is_some() || hub.session_locked {
        // The shell or the lock screen holds the keyboard; the window gets
        // it when that ends.
        hub.keyboard_focus = focus;
        input_method::sync_focus(hub);
        return;
    }
    if let Some((client, surface)) = hub.keyboard_focus {
        if hub.per_window_layout && hub.num_layouts > 1 {
            let group = hub.current_group;
            hub.window_layouts.insert((client, surface), group);
        }
        queue_input(hub, client, RoutedInput::KeyboardLeave { surface });
    }
    if let Some((client, surface)) = focus {
        if hub.per_window_layout && hub.num_layouts > 1 {
            let target = hub
                .window_layouts
                .get(&(client, surface))
                .copied()
                .unwrap_or(0)
                % hub.num_layouts;
            if target != hub.current_group {
                hub.current_group = target;
                hub.pending_group_change = Some(target);
            }
        }
        enter_keyboard(hub, (client, surface));
    }
    hub.keyboard_focus = focus;
    input_method::sync_focus(hub);
}
pub(super) fn hub_pointer_x(hub: &InputHub) -> f64 {
    hub.pointer_x
}
pub(super) fn hub_pointer_y(hub: &InputHub) -> f64 {
    hub.pointer_y
}

/// Notes that `client` gets a `wl_touch.frame` with the next frame.
pub(super) fn mark_touch(hub: &mut InputHub, client: u64) {
    if !hub.touch_dirty.contains(&client) {
        hub.touch_dirty.push(client);
    }
}

pub(super) fn queue_input(hub: &mut InputHub, client: u64, event: RoutedInput) {
    if let RoutedInput::PointerButton { button, pressed } = event {
        hub.client_buttons.retain(|&held| held != (client, button));
        if pressed {
            hub.client_buttons.push((client, button));
        }
    }
    hub.queues.entry(client).or_default().push_back(event);
}
