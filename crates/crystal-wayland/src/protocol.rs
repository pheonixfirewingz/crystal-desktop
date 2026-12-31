//! Opcode tables and values of Crystal's private protocols
//! (`protocols/crystal_shell_v1.xml`, `crystal_theme_v1.xml`,
//! `crystal_glass_v1.xml`), shared by the compositor and its clients.
//! A test checks them against the XML with `crystal-protocol-gen`.

pub const CRYSTAL_SHELL_VERSION: u32 = 1;
pub const SHELL_REQ_ACTIVATE: u16 = 0;
pub const SHELL_REQ_MINIMIZE: u16 = 1;
pub const SHELL_REQ_CLOSE: u16 = 2;
pub const SHELL_REQ_MOVE_TO_WORKSPACE: u16 = 3;
pub const SHELL_REQ_SET_MAXIMIZED: u16 = 4;
pub const SHELL_REQ_SET_FULLSCREEN: u16 = 5;
pub const SHELL_REQ_SET_ROLE: u16 = 6;
pub const SHELL_REQ_RESERVE_EDGE: u16 = 7;
pub const SHELL_REQ_READY: u16 = 8;
pub const SHELL_REQ_SET_WORKSPACE: u16 = 9;
pub const SHELL_REQ_SET_ACTIVE_PANEL: u16 = 10;
pub const SHELL_REQ_SET_POSITION: u16 = 11;
pub const SHELL_REQ_LOGOUT: u16 = 12;
pub const SHELL_REQ_SET_LAYOUT_MODE: u16 = 13;
pub const SHELL_REQ_SET_FLOATING: u16 = 14;
pub const SHELL_REQ_CLIPBOARD_PASTE: u16 = 15;
pub const SHELL_REQ_CLIPBOARD_PIN: u16 = 16;
pub const SHELL_REQ_CLIPBOARD_DELETE: u16 = 17;
pub const SHELL_REQ_CLIPBOARD_CLEAR: u16 = 18;
pub const SHELL_REQ_LOCK: u16 = 19;
pub const SHELL_REQ_SET_PORTAL_INHIBIT: u16 = 20;
pub const SHELL_REQ_REGISTER_SHORTCUT: u16 = 21;
pub const SHELL_REQ_UNREGISTER_SHORTCUT: u16 = 22;
pub const SHELL_REQ_OPEN_OVERVIEW: u16 = 23;
pub const SHELL_REQ_SHOW_DESKTOP: u16 = 24;
pub const SHELL_REQ_SET_ALWAYS_ON_TOP: u16 = 25;
pub const SHELL_REQ_SET_PIP: u16 = 26;
pub const SHELL_REQ_SNAP_WINDOW: u16 = 27;
pub const SHELL_REQ_SET_LOCK_INFO: u16 = 28;
pub const SHELL_REQ_AGENT_CONSENT_ANSWER: u16 = 29;
pub const SHELL_REQ_END_AGENT_SESSIONS: u16 = 30;
pub const SHELL_REQ_AGENT_LAUNCH_RESULT: u16 = 31;
pub const SHELL_REQ_SET_TITLE: u16 = 32;

pub const SHELL_EVT_WINDOWS_CLEAR: u16 = 0;
pub const SHELL_EVT_WINDOW: u16 = 1;
pub const SHELL_EVT_STATE: u16 = 2;
pub const SHELL_EVT_OPEN_PANEL: u16 = 3;
pub const SHELL_EVT_WINDOW_MENU: u16 = 4;
pub const SHELL_EVT_CLIPBOARD_CLEAR: u16 = 5;
pub const SHELL_EVT_CLIPBOARD_ITEM: u16 = 6;
pub const SHELL_EVT_WINDOW_ICON: u16 = 7;
pub const SHELL_EVT_MEDIA_KEY: u16 = 8;
pub const SHELL_EVT_WALLPAPER_LUMA: u16 = 9;
/// I8: which consumer kinds read windows (`kinds` bit 0 screen
/// reader, bit 1 agent), sent when it changes.
pub const SHELL_EVT_A11Y_READING: u16 = 10;
pub const SHELL_EVT_SHORTCUT_TRIGGERED: u16 = 11;
pub const SHELL_EVT_SYSTEM_BELL: u16 = 12;
pub const SHELL_EVT_WINDOW_FLAGS: u16 = 13;
/// Answers a `lock` request: 1 once the lock screen is on the display
/// (or the display is off and will show nothing else), 0 when the
/// session cannot lock (deterministic runs).
pub const SHELL_EVT_LOCK_SHOWN: u16 = 14;
/// An AI connection session asks for access: the shell prompts the
/// person (`plan/accessibility.md`, "AI connection").
pub const SHELL_EVT_AGENT_CONSENT: u16 = 15;
pub const SHELL_EVT_AGENT_CONSENT_CANCEL: u16 = 16;
pub const SHELL_EVT_AGENT_LAUNCH: u16 = 17;
pub const SHELL_EVT_SCREENS: u16 = 18;

/// `open_panel` / `set_active_panel` panel numbers.
pub const PANEL_START: u32 = 0;
pub const PANEL_START_SEARCH: u32 = 1;
pub const PANEL_QUICK_SETTINGS: u32 = 2;
pub const PANEL_NOTIFICATION_CENTRE: u32 = 3;
/// Sent when the compositor opens the phone app switcher (it draws the
/// switcher itself); the shell closes its panels and banner.
pub const PANEL_SWITCHER: u32 = 4;
pub const PANEL_CLOSE: u32 = 5;
pub const PANEL_MENU: u32 = 6;
/// The taskbar's CPU and memory panel.
pub const PANEL_USAGE: u32 = 7;
/// Windows 11-style clipboard history panel (`Super+V`).
pub const PANEL_CLIPBOARD: u32 = 8;
/// Modal shell dialog (Polkit authentication, portal FileChooser/ScreenCast)
/// drawn above the compositor scrim.
pub const PANEL_MODAL: u32 = 9;
/// The taskbar holds the keyboard (`Super+Shift+T`) so Tab reaches its
/// buttons, tray icons, and clock.
pub const PANEL_TASKBAR: u32 = 10;

pub const SHELL_REQUESTS: &[(u16, &str)] = &[
    (SHELL_REQ_ACTIVATE, "activate"),
    (SHELL_REQ_MINIMIZE, "minimize"),
    (SHELL_REQ_CLOSE, "close"),
    (SHELL_REQ_MOVE_TO_WORKSPACE, "move_to_workspace"),
    (SHELL_REQ_SET_MAXIMIZED, "set_maximized"),
    (SHELL_REQ_SET_FULLSCREEN, "set_fullscreen"),
    (SHELL_REQ_SET_ROLE, "set_role"),
    (SHELL_REQ_RESERVE_EDGE, "reserve_edge"),
    (SHELL_REQ_READY, "ready"),
    (SHELL_REQ_SET_WORKSPACE, "set_workspace"),
    (SHELL_REQ_SET_ACTIVE_PANEL, "set_active_panel"),
    (SHELL_REQ_SET_POSITION, "set_position"),
    (SHELL_REQ_LOGOUT, "logout"),
    (SHELL_REQ_SET_LAYOUT_MODE, "set_layout_mode"),
    (SHELL_REQ_SET_FLOATING, "set_floating"),
    (SHELL_REQ_CLIPBOARD_PASTE, "clipboard_paste"),
    (SHELL_REQ_CLIPBOARD_PIN, "clipboard_pin"),
    (SHELL_REQ_CLIPBOARD_DELETE, "clipboard_delete"),
    (SHELL_REQ_CLIPBOARD_CLEAR, "clipboard_clear"),
    (SHELL_REQ_LOCK, "lock"),
    (SHELL_REQ_SET_PORTAL_INHIBIT, "set_portal_inhibit"),
    (SHELL_REQ_REGISTER_SHORTCUT, "register_shortcut"),
    (SHELL_REQ_UNREGISTER_SHORTCUT, "unregister_shortcut"),
    (SHELL_REQ_OPEN_OVERVIEW, "open_overview"),
    (SHELL_REQ_SHOW_DESKTOP, "show_desktop"),
    (SHELL_REQ_SET_ALWAYS_ON_TOP, "set_always_on_top"),
    (SHELL_REQ_SET_PIP, "set_pip"),
    (SHELL_REQ_SNAP_WINDOW, "snap_window"),
    (SHELL_REQ_SET_LOCK_INFO, "set_lock_info"),
    (SHELL_REQ_AGENT_CONSENT_ANSWER, "agent_consent_answer"),
    (SHELL_REQ_END_AGENT_SESSIONS, "end_agent_sessions"),
    (SHELL_REQ_AGENT_LAUNCH_RESULT, "agent_launch_result"),
    (SHELL_REQ_SET_TITLE, "set_title"),
];
pub const SHELL_EVENTS: &[(u16, &str)] = &[
    (SHELL_EVT_WINDOWS_CLEAR, "windows_clear"),
    (SHELL_EVT_WINDOW, "window"),
    (SHELL_EVT_STATE, "state"),
    (SHELL_EVT_OPEN_PANEL, "open_panel"),
    (SHELL_EVT_WINDOW_MENU, "window_menu"),
    (SHELL_EVT_CLIPBOARD_CLEAR, "clipboard_clear"),
    (SHELL_EVT_CLIPBOARD_ITEM, "clipboard_item"),
    (SHELL_EVT_WINDOW_ICON, "window_icon"),
    (SHELL_EVT_MEDIA_KEY, "media_key"),
    (SHELL_EVT_WALLPAPER_LUMA, "wallpaper_luma"),
    (SHELL_EVT_A11Y_READING, "a11y_reading"),
    (SHELL_EVT_SHORTCUT_TRIGGERED, "shortcut_triggered"),
    (SHELL_EVT_SYSTEM_BELL, "system_bell"),
    (SHELL_EVT_WINDOW_FLAGS, "window_flags"),
    (SHELL_EVT_LOCK_SHOWN, "lock_shown"),
    (SHELL_EVT_AGENT_CONSENT, "agent_consent"),
    (SHELL_EVT_AGENT_CONSENT_CANCEL, "agent_consent_cancel"),
    (SHELL_EVT_AGENT_LAUNCH, "agent_launch"),
    (SHELL_EVT_SCREENS, "screens"),
];

pub const CRYSTAL_THEME_VERSION: u32 = 2;
pub const THEME_REQ_DESTROY: u16 = 0;
pub const THEME_EVT_TOKENS: u16 = 0;
pub const THEME_EVT_SURFACE_TOKENS: u16 = 1;
/// Since version 2: the output's layout (0 desktop, 1 compact/phone).
pub const THEME_EVT_LAYOUT: u16 = 2;
pub const LAYOUT_DESKTOP: u32 = 0;
pub const LAYOUT_COMPACT: u32 = 1;
pub const THEME_REQUESTS: &[(u16, &str)] = &[(THEME_REQ_DESTROY, "destroy")];
pub const THEME_EVENTS: &[(u16, &str)] = &[
    (THEME_EVT_TOKENS, "tokens"),
    (THEME_EVT_SURFACE_TOKENS, "surface_tokens"),
    (THEME_EVT_LAYOUT, "layout"),
];

/// `crystal_shell_v1.state` phone modes.
pub const PHONE_OFF: u32 = 0;
pub const PHONE_APP: u32 = 1;
pub const PHONE_HOME: u32 = 2;

pub const CRYSTAL_GLASS_VERSION: u32 = 1;
pub const GLASS_REQ_SET_REGIONS: u16 = 0;
pub const GLASS_REQ_DESTROY: u16 = 1;
pub const GLASS_REQUESTS: &[(u16, &str)] = &[
    (GLASS_REQ_SET_REGIONS, "set_regions"),
    (GLASS_REQ_DESTROY, "destroy"),
];
pub const GLASS_EVENTS: &[(u16, &str)] = &[];

pub const CRYSTAL_SCROLL_VERSION: u32 = 1;
pub const SCROLL_REQ_SCROLLED: u16 = 0;
pub const SCROLL_REQ_DESTROY: u16 = 1;
pub const SCROLL_REQUESTS: &[(u16, &str)] = &[
    (SCROLL_REQ_SCROLLED, "scrolled"),
    (SCROLL_REQ_DESTROY, "destroy"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_match_the_protocol_xml() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        for (file, expected_name, expected_version, expected_reqs, expected_evts) in [
            (
                "crystal_shell_v1.xml",
                "crystal_shell_v1",
                CRYSTAL_SHELL_VERSION,
                SHELL_REQUESTS,
                SHELL_EVENTS,
            ),
            (
                "crystal_theme_v1.xml",
                "crystal_theme_v1",
                CRYSTAL_THEME_VERSION,
                THEME_REQUESTS,
                THEME_EVENTS,
            ),
            (
                "crystal_glass_v1.xml",
                "crystal_glass_v1",
                CRYSTAL_GLASS_VERSION,
                GLASS_REQUESTS,
                GLASS_EVENTS,
            ),
            (
                "crystal_scroll_v1.xml",
                "crystal_scroll_v1",
                CRYSTAL_SCROLL_VERSION,
                SCROLL_REQUESTS,
                &[],
            ),
        ] {
            let xml = std::fs::read_to_string(root.join(file)).unwrap();
            let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
            assert_eq!(interfaces.len(), 1, "{file}");
            let iface = &interfaces[0];
            assert_eq!(iface.name, expected_name);
            assert_eq!(iface.version, expected_version);
            let opcodes = |messages: &[crystal_protocol_gen::Message]| {
                messages
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (i as u16, m.name.clone()))
                    .collect::<Vec<_>>()
            };
            let owned = |table: &[(u16, &str)]| {
                table
                    .iter()
                    .map(|&(i, name)| (i, name.to_owned()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                opcodes(&iface.requests),
                owned(expected_reqs),
                "{file} requests"
            );
            assert_eq!(
                opcodes(&iface.events),
                owned(expected_evts),
                "{file} events"
            );
        }
    }
}
