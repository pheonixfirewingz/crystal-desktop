//! The AI connection's synthetic input (`crystal_a11y_consumer_v1`
//! `press_key`, `type_text`, `pointer`, `scroll`), for apps that publish no
//! accessibility tree.
//!
//! The input goes straight to the target window's client, as the router
//! would send it, and never through the router: no compositor shortcut,
//! switcher, or shell panel sees it, and a click lands only where the target
//! window (or its own popup or subsurface) is on top. A point covered by
//! anything else, a prompt for the person included, is refused. The broker
//! checked the window and the control grant before this runs.

use super::input::{
    activate_window, hit_surface, keyboard_target, queue_input, set_keyboard_focus,
};
use super::{InputHub, RoutedInput, SurfaceKind, SurfaceSnapshot};
use crate::a11y::wire::{
    MOD_ALT, MOD_ALTGR, MOD_CTRL, MOD_SHIFT, MOD_SUPER, OUTCOME_BUSY, OUTCOME_INVALID, OUTCOME_OK,
    OUTCOME_REFUSED, OUTCOME_UNKNOWN,
};
use crate::desktop::ScrollSource;
use std::time::Instant;

/// One request, validated by the dispatcher.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum AgentInput {
    Key {
        modifiers: u32,
        key: u32,
    },
    Text(String),
    Pointer {
        x: i32,
        y: i32,
        button: u32,
        clicks: u32,
    },
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    },
}

/// How far one wheel click scrolls (as `drm::input`'s wheel).
const WHEEL_STEP: f64 = 15.0;
/// `BTN_LEFT`, `BTN_RIGHT`, `BTN_MIDDLE`.
const BUTTONS: [u32; 3] = [0x110, 0x111, 0x112];
/// Evdev keys of the modifiers `press_key` holds, by mask bit.
const MODIFIER_KEYS: [(u32, u32); 5] = [
    (MOD_SHIFT, 42),
    (MOD_CTRL, 29),
    (MOD_ALT, 56),
    (MOD_SUPER, 125),
    (MOD_ALTGR, 100),
];
/// The XKB modifier masks of a standard keymap (Shift, Control, Mod1,
/// Mod4, Mod5), when the layout cannot be compiled.
const FALLBACK_MASKS: [(u32, u32); 5] = [
    (MOD_SHIFT, 1),
    (MOD_CTRL, 4),
    (MOD_ALT, 8),
    (MOD_SUPER, 64),
    (MOD_ALTGR, 128),
];
const KEY_ENTER: u32 = 28;
const KEY_TAB: u32 = 15;

/// Runs `input` on the window `target`, answering the outcome. `output` and
/// `now` are for the activation.
pub(super) fn perform(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    target: (u64, u32),
    input: AgentInput,
    output: (u32, u32),
    now: Instant,
) -> u32 {
    if busy(hub) {
        return OUTCOME_BUSY;
    }
    // Typing is planned before anything moves, so an untypable character
    // changes nothing.
    let text = match &input {
        AgentInput::Text(text) => match plan_text(hub, target.0, text) {
            Some(plan) => Some(plan),
            None => return OUTCOME_INVALID,
        },
        _ => None,
    };
    if !raise(hub, surfaces, target, output, now) {
        return OUTCOME_UNKNOWN;
    }
    match input {
        AgentInput::Key { modifiers, key } => {
            let Some(client) = keyboard_client(hub, target.0) else {
                return OUTCOME_BUSY;
            };
            let masks = masks(None);
            press(hub, client, key, held_mask(modifiers, &masks));
            OUTCOME_OK
        }
        AgentInput::Text(_) => {
            let Some(client) = keyboard_client(hub, target.0) else {
                return OUTCOME_BUSY;
            };
            match text {
                Some(Typed::Commit(text)) => {
                    if !hub.ime.commit_for(client, &text) {
                        return OUTCOME_BUSY;
                    }
                }
                Some(Typed::Keys(keys)) => {
                    for (key, mask) in keys {
                        press(hub, client, key, mask);
                    }
                }
                None => return OUTCOME_INVALID,
            }
            OUTCOME_OK
        }
        AgentInput::Pointer {
            x,
            y,
            button,
            clicks,
        } => {
            let Some((client, surface)) = point(hub, surfaces, target, x, y) else {
                return OUTCOME_REFUSED;
            };
            if let Some(&button) = button.checked_sub(1).and_then(|i| BUTTONS.get(i as usize)) {
                for _ in 0..clicks {
                    queue_input(
                        hub,
                        client,
                        RoutedInput::PointerButton {
                            button,
                            pressed: true,
                        },
                    );
                    queue_input(
                        hub,
                        client,
                        RoutedInput::PointerButton {
                            button,
                            pressed: false,
                        },
                    );
                }
                // A click gives the window (or its popup) the keyboard, as a
                // real one does.
                if clicks > 0 && hub.keyboard_focus.is_none_or(|(c, _)| c != client) {
                    set_keyboard_focus(hub, Some((client, surface)));
                }
            }
            OUTCOME_OK
        }
        AgentInput::Scroll { x, y, dx, dy } => {
            let Some((client, _)) = point(hub, surfaces, target, x, y) else {
                return OUTCOME_REFUSED;
            };
            for (axis, clicks) in [(0, dy), (1, dx)] {
                if clicks != 0 {
                    queue_input(
                        hub,
                        client,
                        RoutedInput::PointerAxis {
                            axis,
                            value: f64::from(clicks) * WHEEL_STEP,
                            source: ScrollSource::Wheel,
                            v120: clicks * 120,
                            inverted: false,
                        },
                    );
                }
            }
            OUTCOME_OK
        }
    }
}

/// An agent `drag` the main loop plays through the input router, so a
/// client's own drag and drop runs as for a person.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentDrag {
    pub consumer: u64,
    pub serial: u32,
    /// The press, in output logical pixels.
    pub from: (f64, f64),
    /// The drop window and the point in it, surface-local.
    pub to: (u64, u32),
    pub to_point: (i32, i32),
}

/// Checks and queues an agent `drag` from `(x, y)` in `source`; the main
/// loop runs it and answers. Else the outcome to answer now.
#[allow(clippy::too_many_arguments)]
pub(super) fn begin_drag(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    (consumer, serial): (u64, u32),
    source: (u64, u32),
    (x, y): (i32, i32),
    to: (u64, u32),
    to_point: (i32, i32),
    output: (u32, u32),
    now: Instant,
) -> Result<(), u32> {
    if busy(hub) || hub.agent_drag.is_some() {
        return Err(OUTCOME_BUSY);
    }
    if !raise(hub, surfaces, source, output, now) {
        return Err(OUTCOME_UNKNOWN);
    }
    let Some((from, _)) = own_point(hub, surfaces, source, x, y) else {
        return Err(OUTCOME_REFUSED);
    };
    hub.agent_drag = Some(AgentDrag {
        consumer,
        serial,
        from,
        to,
        to_point,
    });
    Ok(())
}

/// Brings `target` up for input: an app window is activated, the desktop
/// stays where it is. False when it is neither.
fn raise(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    target: (u64, u32),
    output: (u32, u32),
    now: Instant,
) -> bool {
    let Some(index) = surfaces
        .iter()
        .position(|s| (s.client_id, s.surface_id) == target)
    else {
        return false;
    };
    match surfaces[index].kind {
        SurfaceKind::Application => activate_window(hub, surfaces, index, output, now),
        SurfaceKind::Desktop | SurfaceKind::Popup => {}
        _ => return false,
    }
    true
}

/// The person is in the middle of something the agent must not cut into:
/// a shell panel, a switcher or overview, a drag, or the lock screen.
pub(super) fn busy(hub: &InputHub) -> bool {
    hub.session_locked
        || hub.active_panel.is_some()
        || hub.switcher.is_some()
        || hub.alt_tab.is_some()
        || hub.overview.is_some()
        || hub.dragging.is_some()
        || hub.swap_dragging.is_some()
        || hub.resizing.is_some()
        || hub.contact_drag.is_some()
        || hub.home_swipe.is_some()
        || !hub.client_buttons.is_empty()
}

/// The client with the keyboard, when it is `client` (the target's own
/// dialog or popup may hold it): no other window and no shell surface.
fn keyboard_client(hub: &InputHub, client: u64) -> Option<u64> {
    keyboard_target(hub)
        .map(|(focused, _)| focused)
        .filter(|&focused| focused == client)
}

/// What takes the pointer at a point: client, surface, and the
/// surface-local position.
pub(super) type SurfaceHit = (u64, u32, f64, f64);

/// Where `(x, y)` in `target`'s surface-local logical pixels is on the
/// output, with what takes the pointer there, when that is the target
/// window itself, one of its subsurfaces, or a popup of its client.
/// Anything else on top refuses.
pub(super) fn own_point(
    hub: &InputHub,
    surfaces: &[SurfaceSnapshot],
    target: (u64, u32),
    x: i32,
    y: i32,
) -> Option<((f64, f64), SurfaceHit)> {
    let window = surfaces
        .iter()
        .find(|s| (s.client_id, s.surface_id) == target)?;
    if x < 0 || y < 0 || x as u32 >= window.width || y as u32 >= window.height {
        return None;
    }
    // The middle of the logical pixel.
    let gx = f64::from(window.x) + f64::from(x) + 0.5;
    let gy = f64::from(window.y) + f64::from(y) + 0.5;
    let hit = hit_surface(surfaces, &hub.wm, hub.active_workspace, gx, gy, false)?;
    let (client, surface, _, _) = hit;
    let found = surfaces
        .iter()
        .find(|s| (s.client_id, s.surface_id) == (client, surface))?;
    let own = client == target.0
        && (surface == target.1
            || found.anchor.is_some_and(|anchor| anchor.root == target.1)
            || found.kind == SurfaceKind::Popup);
    own.then_some(((gx, gy), hit))
}

/// Moves the pointer to `(x, y)` in `target` ([`own_point`]) and returns
/// the surface there.
fn point(
    hub: &mut InputHub,
    surfaces: &[SurfaceSnapshot],
    target: (u64, u32),
    x: i32,
    y: i32,
) -> Option<(u64, u32)> {
    let ((gx, gy), hit) = own_point(hub, surfaces, target, x, y)?;
    let (client, surface, local_x, local_y) = hit;
    hub.pointer_x = gx;
    hub.pointer_y = gy;
    super::input::update_pointer_focus(hub, Some(hit));
    queue_input(
        hub,
        client,
        RoutedInput::PointerMotion {
            x: local_x,
            y: local_y,
        },
    );
    Some((client, surface))
}

/// Presses and releases `key` on `client` with `mask` held, then gives the
/// client back the person's real modifiers, so none sticks.
fn press(hub: &mut InputHub, client: u64, key: u32, mask: u32) {
    let (locked, group) = (hub.locked_modifiers, hub.current_group);
    if mask != 0 {
        let held = RoutedInput::Modifiers {
            depressed: mask,
            latched: 0,
            locked,
            group,
        };
        queue_input(hub, client, held);
    }
    queue_input(hub, client, RoutedInput::Key { key, pressed: true });
    queue_input(
        hub,
        client,
        RoutedInput::Key {
            key,
            pressed: false,
        },
    );
    if mask != 0 {
        let real = RoutedInput::Modifiers {
            depressed: hub.depressed_modifiers,
            latched: hub.latched_modifiers,
            locked,
            group,
        };
        queue_input(hub, client, real);
    }
}

/// The XKB mask of each `modifier_mask` bit, read from `state` when given.
fn masks(state: Option<&mut crystal_sys::xkb::State>) -> [(u32, u32); 5] {
    let Some(state) = state else {
        return FALLBACK_MASKS;
    };
    let mut masks = FALLBACK_MASKS;
    for (slot, &(bit, key)) in masks.iter_mut().zip(&MODIFIER_KEYS) {
        let before = state.modifiers().depressed;
        state.update_key(key, true);
        let mask = state.modifiers().depressed & !before;
        state.update_key(key, false);
        if mask != 0 {
            *slot = (bit, mask);
        }
    }
    masks
}

fn held_mask(modifiers: u32, masks: &[(u32, u32); 5]) -> u32 {
    masks
        .iter()
        .filter(|&&(bit, _)| modifiers & bit != 0)
        .fold(0, |mask, &(_, xkb)| mask | xkb)
}

/// How `type_text` reaches the window.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Typed {
    /// Committed to its active text field.
    Commit(String),
    /// Pressed key by key: evdev key and the XKB mask held for it.
    Keys(Vec<(u32, u32)>),
}

/// Plans `text` for `client`: the keys of the person's layout, or a commit
/// to its active text field when a character is on no key. `None` when it
/// has no such field either.
fn plan_text(hub: &InputHub, client: u64, text: &str) -> Option<Typed> {
    // Keys first: they stay in order behind keys already on their way. Toolkits
    // (Qt) apply a commit at once but queue keys, so a commit right after Tab
    // would land in the field being left: a password in a readable one.
    plan_keys(hub, text).map(Typed::Keys).or_else(|| {
        hub.ime
            .has_active(client)
            .then(|| Typed::Commit(text.to_owned()))
    })
}

/// The keys typing `text` on the person's layout, `None` when a character
/// is on no key.
fn plan_keys(hub: &InputHub, text: &str) -> Option<Vec<(u32, u32)>> {
    // Compiled for this request and dropped after it: typing is rare, and
    // a resident keymap is not needed (memory over speed).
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
    let masks = masks(Some(&mut state));
    let shift = held_mask(MOD_SHIFT, &masks);
    let altgr = held_mask(MOD_ALTGR, &masks);
    let level_masks = [0, shift, altgr, shift | altgr];
    let group = hub.current_group;
    text.chars()
        .map(|c| match c {
            '\n' => Some((KEY_ENTER, 0)),
            '\t' => Some((KEY_TAB, 0)),
            _ => key_for(&state, group, c, &level_masks),
        })
        .collect()
}

/// The key and mask typing `c` in layout `group`, lowest level first.
fn key_for(
    state: &crystal_sys::xkb::State,
    group: u32,
    c: char,
    level_masks: &[u32; 4],
) -> Option<(u32, u32)> {
    (0..level_masks.len() as u32).find_map(|level| {
        (1..=255)
            .find(|&key| state.key_level_char(key, group, level) == Some(c))
            .map(|key| (key, level_masks[level as usize]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_map_to_standard_masks_without_a_keymap() {
        let masks = masks(None);
        assert_eq!(held_mask(MOD_CTRL | MOD_SHIFT, &masks), 5);
        assert_eq!(held_mask(MOD_SUPER, &masks), 64);
        assert_eq!(held_mask(0, &masks), 0);
    }

    #[test]
    fn text_is_planned_on_the_layout_or_refused_whole() {
        let hub = InputHub {
            xkb_names: ["us".into(), String::new(), String::new(), String::new()],
            ..InputHub::default()
        };
        let Some(Typed::Keys(keys)) = plan_text(&hub, 1, "aA!\n") else {
            // No libxkbcommon or keymap data on this machine.
            return;
        };
        assert_eq!(keys, [(30, 0), (30, 1), (2, 1), (KEY_ENTER, 0)]);
        assert_eq!(plan_text(&hub, 1, "a\u{4e2d}"), None);

        // An active text field takes only what no key types: a commit is not
        // ordered behind a Tab sent just before it.
        let mut hub = hub;
        hub.ime.activate_for_test(1);
        assert_eq!(plan_text(&hub, 1, "a"), Some(Typed::Keys(vec![(30, 0)])));
        assert_eq!(
            plan_text(&hub, 1, "a\u{4e2d}"),
            Some(Typed::Commit("a\u{4e2d}".into()))
        );
    }
}
