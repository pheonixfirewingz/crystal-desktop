//! Drawing tablets (`zwp_tablet_manager_v2`): tablets and their tools.
//! Clients without a tablet seat get the tool as a pointer instead (the
//! compositor binary decides with [`super::InnerServer::wants_tablet`]).
//! Pads (express keys, rings, strips) are not offered.

use super::input::{hit_window, queue_input, set_keyboard_focus};
use super::{
    ClientContext, Contact, InputHub, Object, RoutedInput, SurfaceKind, SurfaceRole,
    SurfaceSnapshot, error, next_serial, protocol_error, protocol_error_code, read_new_id,
    to_buffer_space, to_fixed,
};
use crate::sync::Locked;
use crystal_renderer::icon::CursorShape;
use crystal_sys::input::{TabletAxes, TabletEvent, TabletTool, TabletToolKind, tablet_axis};
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::io;

pub(super) const VERSION: u32 = 2;
/// Tablets told apart at once (`crystal-sys` numbers no more).
const MAX_DEVICES: usize = 16;
/// Tools with state at once; a tool leaving range forgets its state.
const MAX_TOOLS: usize = 32;
/// Tablet seats a client is told about; more are inert.
const MAX_SEATS: usize = 4;

/// The seat's tablets and the tools in range.
#[derive(Default)]
pub(super) struct Hub {
    /// Clients holding tablet seats, with how many. A tool anywhere else
    /// is a pointer.
    pub(super) clients: HashMap<u64, u32>,
    devices: Vec<(u32, u32, u32)>,
    tools: HashMap<u64, ToolState>,
}

struct ToolState {
    device: u32,
    /// The window under the tool: client, surface, and its origin.
    focus: Option<(u64, u32, f64, f64)>,
    /// The tip is down: the tool keeps its window until it lifts.
    down: bool,
    /// Where the tool is (logical).
    at: (f64, f64),
    /// The shape the focused client set for this tool
    /// (`wp_cursor_shape_device_v1`), until the tool leaves its window.
    cursor_shape: Option<CursorShape>,
}

impl Hub {
    pub(super) fn takes(&self, client: u64) -> bool {
        self.clients.get(&client) > Some(&0)
    }

    fn clients(&self) -> Vec<u64> {
        let mut clients: Vec<u64> = self
            .clients
            .iter()
            .filter(|&(_, &count)| count > 0)
            .map(|(&client, _)| client)
            .collect();
        clients.sort_unstable();
        clients
    }

    pub(super) fn client_gone(&mut self, client: u64) {
        self.clients.remove(&client);
        for tool in self.tools.values_mut() {
            if tool.focus.is_some_and(|(c, ..)| c == client) {
                tool.focus = None;
                tool.down = false;
                tool.cursor_shape = None;
            }
        }
    }

    /// `wp_cursor_shape_device_v1.set_shape` for `tool`: kept while the
    /// tool is over a window of `client`, which must be the one it entered.
    pub(super) fn set_cursor_shape(&mut self, client: u64, tool: u64, shape: CursorShape) {
        if let Some(state) = self.tools.get_mut(&tool)
            && state.focus.is_some_and(|(c, ..)| c == client)
        {
            state.cursor_shape = Some(shape);
        }
    }

    /// The shape a tool in range asks for: the pen moves the cursor, so
    /// the window under it chooses the image.
    pub(super) fn cursor_shape(&self) -> Option<CursorShape> {
        self.tools
            .values()
            .find_map(|state| state.focus.and(state.cursor_shape))
    }
}

/// What a client is told, in order. Every event about a tool ends with
/// [`Routed::Frame`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Routed {
    Added {
        device: u32,
        vendor: u32,
        product: u32,
    },
    Removed {
        device: u32,
    },
    ProximityIn {
        tool: TabletTool,
        device: u32,
        surface: u32,
    },
    ProximityOut {
        tool: u64,
    },
    /// Position (surface-local) and the axes in `axes.changed`.
    Axes {
        tool: u64,
        surface: u32,
        axes: TabletAxes,
    },
    Tip {
        tool: u64,
        down: bool,
    },
    Button {
        tool: u64,
        button: u32,
        pressed: bool,
    },
    Frame {
        tool: u64,
    },
}

/// One tablet event, positions in logical output coordinates.
pub(super) fn route(hub: &mut InputHub, surfaces: &mut Vec<SurfaceSnapshot>, event: TabletEvent) {
    match event {
        TabletEvent::Added {
            device,
            vendor,
            product,
        } => {
            let tablets = &mut hub.tablets;
            if tablets.devices.len() >= MAX_DEVICES
                || tablets.devices.iter().any(|&(d, ..)| d == device)
            {
                return;
            }
            tablets.devices.push((device, vendor, product));
            for client in tablets.clients() {
                let routed = Routed::Added {
                    device,
                    vendor,
                    product,
                };
                queue_input(hub, client, RoutedInput::Tablet(routed));
            }
        }
        TabletEvent::Removed { device } => {
            let tablets = &mut hub.tablets;
            let Some(index) = tablets.devices.iter().position(|&(d, ..)| d == device) else {
                return;
            };
            tablets.devices.remove(index);
            // Tools in range of it leave first.
            let gone: Vec<u64> = tablets
                .tools
                .iter()
                .filter(|(_, state)| state.device == device)
                .map(|(&tool, _)| tool)
                .collect();
            let out: Vec<(u64, u64)> = gone
                .into_iter()
                .filter_map(|tool| Some((tool, tablets.tools.remove(&tool)?.focus?.0)))
                .collect();
            for (tool, client) in out {
                send_out(hub, client, tool);
            }
            for client in hub.tablets.clients() {
                queue_input(hub, client, RoutedInput::Tablet(Routed::Removed { device }));
            }
        }
        TabletEvent::Proximity {
            device,
            tool,
            entered: true,
            axes,
        } => {
            let tablets = &mut hub.tablets;
            if !tablets.devices.iter().any(|&(d, ..)| d == device)
                || (tablets.tools.len() >= MAX_TOOLS && !tablets.tools.contains_key(&tool.id))
            {
                return;
            }
            tablets.tools.entry(tool.id).or_insert(ToolState {
                device,
                focus: None,
                down: false,
                at: (axes.x, axes.y),
                cursor_shape: None,
            });
            motion(hub, surfaces, device, tool, axes);
            frame(hub, tool.id);
        }
        TabletEvent::Proximity {
            tool,
            entered: false,
            ..
        } => {
            if let Some(state) = hub.tablets.tools.remove(&tool.id)
                && let Some((client, ..)) = state.focus
            {
                send_out(hub, client, tool.id);
            }
        }
        TabletEvent::Axis { device, tool, axes } => {
            if hub.tablets.tools.contains_key(&tool.id) {
                motion(hub, surfaces, device, tool, axes);
                frame(hub, tool.id);
            }
        }
        TabletEvent::Tip {
            device,
            tool,
            down,
            axes,
        } => {
            if !hub.tablets.tools.contains_key(&tool.id) {
                return;
            }
            motion(hub, surfaces, device, tool, axes);
            let Some(state) = hub.tablets.tools.get_mut(&tool.id) else {
                return;
            };
            let Some((client, surface, ..)) = state.focus else {
                return;
            };
            state.down = down;
            if down {
                raise(hub, surfaces, client, surface);
            }
            let routed = Routed::Tip {
                tool: tool.id,
                down,
            };
            queue_input(hub, client, RoutedInput::Tablet(routed));
            frame(hub, tool.id);
        }
        TabletEvent::Button {
            tool,
            button,
            pressed,
            ..
        } => {
            let Some((client, ..)) = hub.tablets.tools.get(&tool.id).and_then(|s| s.focus) else {
                return;
            };
            let routed = Routed::Button {
                tool: tool.id,
                button,
                pressed,
            };
            queue_input(hub, client, RoutedInput::Tablet(routed));
            frame(hub, tool.id);
        }
    }
}

/// Moves `tool` to `axes`: into and out of windows while the tip is up.
fn motion(
    hub: &mut InputHub,
    surfaces: &[SurfaceSnapshot],
    device: u32,
    tool: TabletTool,
    mut axes: TabletAxes,
) {
    let Some(state) = hub.tablets.tools.get(&tool.id) else {
        return;
    };
    let (old, down) = (state.focus, state.down);
    let focus = if down {
        old
    } else {
        target(hub, surfaces, axes.x, axes.y)
    };
    let moved = old.map(|(c, s, ..)| (c, s)) != focus.map(|(c, s, ..)| (c, s));
    if moved {
        if let Some((client, ..)) = old {
            send_out(hub, client, tool.id);
        }
        if let Some((client, surface, ..)) = focus {
            let routed = Routed::ProximityIn {
                tool,
                device,
                surface,
            };
            queue_input(hub, client, RoutedInput::Tablet(routed));
            // A tool coming in tells everything it has.
            axes.changed = tool.axes;
        }
    }
    if let Some(state) = hub.tablets.tools.get_mut(&tool.id) {
        if moved {
            state.cursor_shape = None;
        }
        state.focus = focus;
        state.at = (axes.x, axes.y);
    }
    let Some((client, surface, origin_x, origin_y)) = focus else {
        return;
    };
    axes.x -= origin_x;
    axes.y -= origin_y;
    let routed = Routed::Axes {
        tool: tool.id,
        surface,
        axes,
    };
    queue_input(hub, client, RoutedInput::Tablet(routed));
}

/// The window content at `(x, y)` whose client takes tablet input:
/// client, surface, and the surface's origin.
pub(super) fn target(
    hub: &InputHub,
    surfaces: &[SurfaceSnapshot],
    x: f64,
    y: f64,
) -> Option<(u64, u32, f64, f64)> {
    if hub.active_panel.is_some()
        || hub.switcher.is_some()
        || hub.alt_tab.is_some()
        || hub.overview.is_some()
        || hub.home_swipe.is_some()
        || !hub.popup_grabs.is_empty()
    {
        return None;
    }
    let (client, surface, local_x, local_y) =
        hit_window(surfaces, &hub.wm, hub.active_workspace, x, y)?;
    (local_y >= 0.0 && hub.tablets.takes(client)).then_some((
        client,
        surface,
        x - local_x,
        y - local_y,
    ))
}

/// Where `tool` is while its tip is down on a window of `client`.
pub(super) fn held_at(hub: &InputHub, tool: u64, client: u64) -> Option<(f64, f64)> {
    let state = hub.tablets.tools.get(&tool)?;
    (state.down && state.focus.is_some_and(|(c, ..)| c == client)).then_some(state.at)
}

/// A window drag takes `tool` over: its client is told the tip lifted.
pub(super) fn lift_for_drag(hub: &mut InputHub, tool: u64) {
    let Some(state) = hub.tablets.tools.get_mut(&tool) else {
        return;
    };
    state.down = false;
    if let Some((client, ..)) = state.focus {
        let routed = Routed::Tip { tool, down: false };
        queue_input(hub, client, RoutedInput::Tablet(routed));
        queue_input(hub, client, RoutedInput::Tablet(Routed::Frame { tool }));
    }
}

fn send_out(hub: &mut InputHub, client: u64, tool: u64) {
    queue_input(
        hub,
        client,
        RoutedInput::Tablet(Routed::ProximityOut { tool }),
    );
    queue_input(hub, client, RoutedInput::Tablet(Routed::Frame { tool }));
}

fn frame(hub: &mut InputHub, tool: u64) {
    if let Some((client, ..)) = hub.tablets.tools.get(&tool).and_then(|s| s.focus) {
        queue_input(hub, client, RoutedInput::Tablet(Routed::Frame { tool }));
    }
}

/// A tip touching a window raises and focuses it, as a click does.
fn raise(hub: &mut InputHub, surfaces: &mut Vec<SurfaceSnapshot>, client: u64, surface: u32) {
    if let Some(index) = surfaces.iter().position(|window| {
        window.client_id == client
            && window.surface_id == surface
            && window.kind == SurfaceKind::Application
    }) {
        let window = surfaces.remove(index);
        surfaces.push(window);
        hub.wm.set_focused(Some((client, surface)));
        set_keyboard_focus(hub, Some((client, surface)));
    }
}

/// What one client was told: its tablet seats, and for each the objects
/// standing for tablets and tools.
#[derive(Default)]
pub(super) struct Client {
    seats: Vec<Seat>,
    /// The serial of each tool's last `proximity_in`.
    proximity: HashMap<u64, u32>,
}

struct Seat {
    id: u32,
    tablets: Vec<(u32, u32)>,
    tools: Vec<(u64, u32)>,
}

/// A fresh server-side object id.
fn server_id(objects: &HashMap<u32, Object>, context: &mut ClientContext<'_>) -> u32 {
    while objects.contains_key(&context.next_server_id) {
        context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    }
    let id = context.next_server_id;
    context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    id
}

fn announce_tablet(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    seat: usize,
    (device, vendor, product): (u32, u32, u32),
) -> io::Result<()> {
    let id = server_id(objects, context);
    connection.register_interface(id, "zwp_tablet_v2");
    objects.insert(id, Object::Tablet);
    let seat = &mut context.tablet.seats[seat];
    seat.tablets.push((device, id));
    connection.send(seat.id, 0, Arguments::new().new_id(id))?;
    if vendor != 0 || product != 0 {
        connection.send(id, 1, Arguments::new().uint(vendor).uint(product))?;
    }
    connection.send(id, 3, Arguments::new())
}

/// The seat's object for `tool`, announced the first time.
fn tool_object(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    seat: usize,
    tool: TabletTool,
) -> io::Result<Option<u32>> {
    if let Some(&(_, id)) = context.tablet.seats[seat]
        .tools
        .iter()
        .find(|&&(t, _)| t == tool.id)
    {
        return Ok(Some(id));
    }
    if context.tablet.seats[seat].tools.len() >= MAX_TOOLS {
        return Ok(None);
    }
    let id = server_id(objects, context);
    connection.register_interface(id, "zwp_tablet_tool_v2");
    objects.insert(id, Object::TabletTool { tool: tool.id });
    let seat = &mut context.tablet.seats[seat];
    seat.tools.push((tool.id, id));
    connection.send(seat.id, 1, Arguments::new().new_id(id))?;
    let kind = match tool.kind {
        TabletToolKind::Pen => 0x140,
        TabletToolKind::Eraser => 0x141,
        TabletToolKind::Brush => 0x142,
        TabletToolKind::Pencil => 0x143,
        TabletToolKind::Airbrush => 0x144,
        TabletToolKind::Mouse => 0x146,
        TabletToolKind::Lens => 0x147,
    };
    connection.send(id, 0, Arguments::new().uint(kind))?;
    let split = |value: u64| {
        Arguments::new()
            .uint((value >> 32) as u32)
            .uint(value as u32)
    };
    if tool.serial != 0 {
        connection.send(id, 1, split(tool.serial))?;
    }
    if tool.hardware_id != 0 {
        connection.send(id, 2, split(tool.hardware_id))?;
    }
    for (bit, capability) in [
        (tablet_axis::TILT, 1),
        (tablet_axis::PRESSURE, 2),
        (tablet_axis::DISTANCE, 3),
        (tablet_axis::ROTATION, 4),
        (tablet_axis::SLIDER, 5),
        (tablet_axis::WHEEL, 6),
    ] {
        if tool.axes & bit != 0 {
            connection.send(id, 3, Arguments::new().uint(capability))?;
        }
    }
    connection.send(id, 4, Arguments::new())?;
    Ok(Some(id))
}

/// The tool objects of every seat that has one for `tool`.
fn tool_objects(context: &ClientContext<'_>, tool: u64) -> Vec<u32> {
    context
        .tablet
        .seats
        .iter()
        .filter_map(|seat| {
            seat.tools
                .iter()
                .find(|&&(t, _)| t == tool)
                .map(|&(_, id)| id)
        })
        .collect()
}

/// Sends one routed tablet event.
pub(super) fn send(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    routed: Routed,
    time: u32,
) -> io::Result<()> {
    match routed {
        Routed::Added {
            device,
            vendor,
            product,
        } => {
            for seat in 0..context.tablet.seats.len() {
                announce_tablet(
                    connection,
                    objects,
                    context,
                    seat,
                    (device, vendor, product),
                )?;
            }
        }
        Routed::Removed { device } => {
            for seat in &mut context.tablet.seats {
                if let Some(index) = seat.tablets.iter().position(|&(d, _)| d == device) {
                    let (_, id) = seat.tablets.remove(index);
                    connection.send(id, 4, Arguments::new())?;
                }
            }
        }
        Routed::ProximityIn {
            tool,
            device,
            surface,
        } => {
            if !objects.contains_key(&surface) {
                return Ok(());
            }
            let serial = next_serial(context);
            context.tablet.proximity.insert(tool.id, serial);
            for seat in 0..context.tablet.seats.len() {
                let Some(tablet) = context.tablet.seats[seat]
                    .tablets
                    .iter()
                    .find(|&&(d, _)| d == device)
                    .map(|&(_, id)| id)
                else {
                    continue;
                };
                if let Some(id) = tool_object(connection, objects, context, seat, tool)? {
                    let args = Arguments::new().uint(serial).object(tablet).object(surface);
                    connection.send(id, 6, args)?;
                }
            }
        }
        Routed::ProximityOut { tool } => {
            context.tablet.proximity.remove(&tool);
            for id in tool_objects(context, tool) {
                connection.send(id, 7, Arguments::new())?;
            }
        }
        Routed::Axes {
            tool,
            surface,
            axes,
        } => {
            let (x, y) = to_buffer_space(context, Some(surface), axes.x, axes.y);
            let unit = |value: f64| (value.clamp(0.0, 1.0) * 65535.0).round() as u32;
            for id in tool_objects(context, tool) {
                connection.send(id, 10, Arguments::new().int(to_fixed(x)).int(to_fixed(y)))?;
                let changed = |bit: u8| axes.changed & bit != 0;
                if changed(tablet_axis::PRESSURE) {
                    connection.send(id, 11, Arguments::new().uint(unit(axes.pressure)))?;
                }
                if changed(tablet_axis::DISTANCE) {
                    connection.send(id, 12, Arguments::new().uint(unit(axes.distance)))?;
                }
                if changed(tablet_axis::TILT) {
                    let (tilt_x, tilt_y) = axes.tilt;
                    let args = Arguments::new().int(to_fixed(tilt_x)).int(to_fixed(tilt_y));
                    connection.send(id, 13, args)?;
                }
                if changed(tablet_axis::ROTATION) {
                    connection.send(id, 14, Arguments::new().int(to_fixed(axes.rotation)))?;
                }
                if changed(tablet_axis::SLIDER) {
                    let slider = (axes.slider.clamp(-1.0, 1.0) * 65535.0).round() as i32;
                    connection.send(id, 15, Arguments::new().int(slider))?;
                }
                if changed(tablet_axis::WHEEL) && (axes.wheel.0 != 0.0 || axes.wheel.1 != 0) {
                    let args = Arguments::new()
                        .int(to_fixed(axes.wheel.0))
                        .int(axes.wheel.1);
                    connection.send(id, 16, args)?;
                }
            }
        }
        Routed::Tip { tool, down } => {
            let serial = down.then(|| next_serial(context));
            if let Some(serial) = serial {
                context.last_contact_serial = Some((serial, Contact::Tool(tool)));
            }
            for id in tool_objects(context, tool) {
                match serial {
                    Some(serial) => connection.send(id, 8, Arguments::new().uint(serial))?,
                    None => connection.send(id, 9, Arguments::new())?,
                }
            }
        }
        Routed::Button {
            tool,
            button,
            pressed,
        } => {
            let serial = next_serial(context);
            for id in tool_objects(context, tool) {
                let args = Arguments::new()
                    .uint(serial)
                    .uint(button)
                    .uint(u32::from(pressed));
                connection.send(id, 17, args)?;
            }
        }
        Routed::Frame { tool } => {
            for id in tool_objects(context, tool) {
                connection.send(id, 18, Arguments::new().uint(time))?;
            }
        }
    }
    Ok(())
}

/// Requests on the manager, seats, tablets, and tools.
pub(super) fn request(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    message: &Message,
) -> io::Result<()> {
    let sender = message.sender_id;
    match (objects.get(&sender), message.opcode) {
        // get_tablet_seat
        (Some(Object::TabletManager), 0) => {
            let id = read_new_id(&message.body, objects)?;
            let mut reader = Reader::new(&message.body);
            let _ = reader.uint()?;
            if !matches!(objects.get(&reader.uint()?), Some(Object::Seat { .. })) {
                return Err(protocol_error("tablet seat needs a wl_seat"));
            }
            connection.register_interface(id, "zwp_tablet_seat_v2");
            objects.insert(id, Object::TabletSeat);
            if context.tablet.seats.len() >= MAX_SEATS {
                return Ok(());
            }
            context.tablet.seats.push(Seat {
                id,
                tablets: Vec::new(),
                tools: Vec::new(),
            });
            let devices = {
                let mut hub = context.input.locked();
                *hub.tablets.clients.entry(context.client_id).or_default() += 1;
                hub.tablets.devices.clone()
            };
            let seat = context.tablet.seats.len() - 1;
            for device in devices {
                announce_tablet(connection, objects, context, seat, device)?;
            }
        }
        (Some(Object::TabletManager), 1) => {
            objects.remove(&sender);
        }
        (Some(Object::TabletSeat), 0) => {
            objects.remove(&sender);
            if let Some(index) = context.tablet.seats.iter().position(|s| s.id == sender) {
                context.tablet.seats.remove(index);
                let mut hub = context.input.locked();
                if let Some(count) = hub.tablets.clients.get_mut(&context.client_id) {
                    *count = count.saturating_sub(1);
                }
            }
        }
        (Some(Object::Tablet), 0) => {
            objects.remove(&sender);
            for seat in &mut context.tablet.seats {
                seat.tablets.retain(|&(_, id)| id != sender);
            }
        }
        // set_cursor: the tool shows the pointer's image; the surface only
        // takes the cursor role.
        (Some(&Object::TabletTool { tool }), 0) => {
            let mut reader = Reader::new(&message.body);
            let serial = reader.uint()?;
            let surface = reader.uint()?;
            if context.tablet.proximity.get(&tool) != Some(&serial) || surface == 0 {
                return Ok(());
            }
            match objects.get_mut(&surface) {
                Some(Object::Surface { role, .. })
                    if role.is_none() || *role == Some(SurfaceRole::Cursor) =>
                {
                    *role = Some(SurfaceRole::Cursor);
                }
                Some(Object::Surface { .. }) => {
                    return Err(protocol_error_code(
                        error::TABLET_TOOL_ROLE,
                        "tablet cursor surface already has a role",
                    ));
                }
                _ => return Err(protocol_error("tablet cursor is not a wl_surface")),
            }
        }
        (Some(Object::TabletTool { .. }), 1) => {
            objects.remove(&sender);
            for seat in &mut context.tablet.seats {
                seat.tools.retain(|&(_, id)| id != sender);
            }
        }
        _ => return Err(protocol_error("invalid tablet request")),
    }
    Ok(())
}
