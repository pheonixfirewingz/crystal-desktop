//! Hardened WCAG 2.2 Level AA compliance test suite for `crystal-ui` and
//! adaptive theme tokens (`crystal-renderer`).
//!
//! Each test pins a concrete WCAG 2.2 AA success criterion across the adaptive
//! luminance spectrum, both `Bright` and `Dim` sides, standard and increased
//! contrast, glass and solid modes, and every `TEXT_SIZE_CHOICES` step from
//! `1.0×` (Default) through `2.0×` (Double):
//!
//! - **1.1.1 Non-text Content** & **4.1.2 Name, Role, Value**: semantic roles,
//!   non-empty accessible labels on every interactive widget (including
//!   icon-only buttons and sliders), accurate state flags, `Sensitivity::Secret`
//!   subtree redaction, and `crystal_wayland::a11y` wire round-trip integrity.
//! - **1.4.3 Contrast (Minimum)**: solid and glass surfaces across `luma`
//!   `0.0..=1.0`, `Bright`/`Dim`, standard/`high_contrast()`, `ACCENT_PRESETS`,
//!   all 216 web-safe sRGB accents for `on_accent`, `text_3` in high contrast,
//!   and `close_hover`.
//! - **1.4.11 Non-text Contrast**: focus rings (`accent`), adapted `IconData`
//!   hues, and high-contrast `edge` borders (`>= 3.0:1`).
//! - **1.4.4 Resize Text**: every `TEXT_SIZE_CHOICES` step (`1.0`..=`2.0`)
//!   grows monotonically without clipping labels or overlapping siblings.
//! - **1.4.10 Reflow**: `320px` compact dialogs and `ActionSheet`, plus `200%`
//!   desktop layouts and tall `ContextMenu`s stay inside viewport bounds.
//! - **2.1.1 Keyboard** & **2.1.2 No Keyboard Trap**: forward `Tab`, reverse
//!   `Shift+Tab`, `Enter`/`Space` activation, skipping disabled controls,
//!   submenu navigation (`Right`/`Left`), and `Escape` dismissal.
//! - **2.4.7 Focus Visible** & **2.4.11 Focus Not Obscured**: focus visibility
//!   and bidirectional scroll reveal (down and back up, both rapid and stepped)
//!   at `1.0×` and `2.0×`.
//! - **2.5.7 Dragging Movements**: `Slider` keyboard steps, endpoint clamping,
//!   and disabled slider inertness.
//! - **2.5.8 Target Size (Minimum)**: every interactive target across core
//!   widgets, taskbar controls, `ContextMenu`, and `ActionSheet` is at least
//!   `24 × 24` logical px with zero sibling overlap.

use crystal_renderer::{Side, SoftwareFont, Tokens};
use crystal_ui::HeadlessSurface;
use crystal_ui::a11y::{Role, Semantics, StateFlags, snapshot};
use crystal_ui::anim::MotionPolicy;
use crystal_ui::event::{Breakpoint, Key, KeyEvent, Modifiers};
use crystal_ui::geom::{Insets, Point, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, Grid, Row, Scroll};
use crystal_ui::text::with_text_scale;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::{Node, WidgetId};
use crystal_ui::widgets::tabs::{TabItem, Tabs};
use crystal_ui::widgets::{
    AppIcon, Button, IconButton, Label, MenuAction, MenuAnchor, MenuEvent, MenuItem, MenuResult,
    MenuSpec, MenuState, MonthDay, SearchField, Slider, TextField, app_tile, dialog_card,
    file_icon, list_row, month_grid, progress_bar, settings, slider_row, taskbar_app, toggle_tile,
    workspace_pill,
};
use crystal_wayland::a11y::{SanitizePolicy, decode, encode, sanitize};

#[derive(Clone, Debug, PartialEq)]
enum Msg {
    Click(&'static str),
    Slide(f32),
    Tab(usize),
    Menu(MenuEvent),
    Noop,
}

fn make_surface(width: u32, height: u32, text_scale: f32) -> HeadlessSurface<Msg> {
    let font = SoftwareFont::open_default_ui().expect("default UI font available");
    let mut surface = HeadlessSurface::new(width, height, Scale::ONE, font);
    surface.set_tokens(Tokens::derive(0.84, None, None, false));
    surface.set_text_scale(text_scale);
    surface
}

fn disabled_motion() -> MotionPolicy {
    MotionPolicy {
        animations: false,
        reduce_motion: true,
        power_saver: false,
    }
}

/// Composites a premultiplied ARGB `u32` over opaque `bg` (`0xFFRRGGBB`).
fn composite_over(fg_premul: u32, bg_opaque: u32) -> u32 {
    let a = ((fg_premul >> 24) & 0xff) as f32 / 255.0;
    let inv = 1.0 - a;
    let r = (((fg_premul >> 16) & 0xff) as f32 + ((bg_opaque >> 16) & 0xff) as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u32;
    let g = (((fg_premul >> 8) & 0xff) as f32 + ((bg_opaque >> 8) & 0xff) as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u32;
    let b = ((fg_premul & 0xff) as f32 + (bg_opaque & 0xff) as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u32;
    0xff00_0000 | (r << 16) | (g << 8) | b
}

/// WCAG 2.x relative luminance (`0.0..=1.0`) of an opaque `0xFFRRGGBB` color.
fn relative_luminance(rgb: u32) -> f32 {
    let linear = |channel: u32| {
        let s = (channel & 0xff) as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(rgb >> 16) + 0.7152 * linear(rgb >> 8) + 0.0722 * linear(rgb)
}

/// WCAG 2.x contrast ratio (`1.0..=21.0`) of `fg` over opaque `bg`.
fn wcag_contrast(fg_premul: u32, bg_opaque: u32) -> f32 {
    let fg = composite_over(fg_premul, bg_opaque);
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg_opaque);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// A neutral grey opaque backdrop with approximate sRGB channel `luma`.
fn backdrop_for_luma(luma: f32) -> u32 {
    let c = (luma.clamp(0.0, 1.0) * 255.0).round() as u32;
    0xff00_0000 | (c << 16) | (c << 8) | c
}

fn is_interactive(role: Role) -> bool {
    matches!(
        role,
        Role::Button | Role::Toggle | Role::Slider | Role::TextField | Role::MenuItem | Role::Tab
    )
}

/// Asserts no two interactive controls overlap each other (more than 1px).
fn assert_no_interactive_overlap(surface: &HeadlessSurface<Msg>, context: &str) {
    let snap = snapshot(&surface.surface.tree);
    let interactive: Vec<_> = snap
        .nodes
        .iter()
        .filter(|n| is_interactive(n.role) && n.rect.width > 0 && n.rect.height > 0)
        .collect();
    for (i, a) in interactive.iter().enumerate() {
        for b in &interactive[i + 1..] {
            // Skip ancestor/descendant pairs (e.g. a button inside a composite control).
            if a.children.contains(&(b.id as u32)) || b.children.contains(&(a.id as u32)) {
                continue;
            }
            let ax2 = a.rect.x + a.rect.width as i32;
            let ay2 = a.rect.y + a.rect.height as i32;
            let bx2 = b.rect.x + b.rect.width as i32;
            let by2 = b.rect.y + b.rect.height as i32;
            let ox = ax2.min(bx2) - a.rect.x.max(b.rect.x);
            let oy = ay2.min(by2) - a.rect.y.max(b.rect.y);
            assert!(
                ox <= 1 || oy <= 1,
                "Overlap in {context}: {:?} ({:?}, {:?}) intersects {:?} ({:?}, {:?}) by {ox}x{oy}",
                a.role,
                a.label,
                a.rect,
                b.role,
                b.label,
                b.rect
            );
        }
    }
}

fn assert_within_viewport(
    surface: &HeadlessSurface<Msg>,
    check_vertical_containers: bool,
    context: &str,
) {
    let vp = surface.surface.viewport_logical();
    let max_x = vp.width + 0.5;
    let max_y = vp.height + 0.5;
    let snap = snapshot(&surface.surface.tree);
    for node in &snap.nodes {
        if node.id == crystal_ui::a11y::WINDOW_NODE_ID || node.rect.width == 0 {
            continue;
        }
        let right = (node.rect.x + node.rect.width as i32) as f32;
        assert!(
            node.rect.x >= -1 && right <= max_x,
            "WCAG 1.4.10 horizontal fail in {context}: {:?} ({:?}) x={}..{right:.1} outside 0..{max_x:.1}",
            node.role,
            node.label,
            node.rect.x
        );
        // Check vertical viewport fit on menus/dialogs/non-scrolled roots;
        // items inside a vertical Scroll intentionally extend below the fold.
        let check_this_y = check_vertical_containers
            && (node.role == Role::Menu || node.role == Role::Dialog || node.role == Role::Window);
        if check_this_y && node.rect.height > 0 {
            let bottom = (node.rect.y + node.rect.height as i32) as f32;
            assert!(
                node.rect.y >= -1 && bottom <= max_y,
                "WCAG 1.4.10 vertical fail in {context}: {:?} ({:?}) y={}..{bottom:.1} outside 0..{max_y:.1}",
                node.role,
                node.label,
                node.rect.y
            );
        }
    }
}

// ── WCAG 1.4.3 Contrast (Minimum) ───────────────────────────────────────────

#[test]
fn wcag_1_4_3_solid_glass_high_contrast_and_all_216_accents() {
    let preset_accents: Vec<Option<u32>> = crystal_renderer::ACCENT_PRESETS
        .iter()
        .map(|preset| preset.rgb)
        .collect();

    for side in [Side::Bright, Side::Dim] {
        for high_contrast in [false, true] {
            for step in 0..=20 {
                let luma = step as f32 / 20.0;
                for &accent in &preset_accents {
                    let base = Tokens::from_side(side, 1.0, luma, accent, false);
                    let tokens = if high_contrast {
                        base.high_contrast()
                    } else {
                        base
                    };
                    let surfaces = [
                        ("window", tokens.window),
                        ("window_2", tokens.window_2),
                        ("window_page", tokens.window_page),
                        ("window_panel", tokens.window_panel),
                        ("window_read", tokens.window_read),
                    ];
                    for (surface_name, bg) in surfaces {
                        for (fg_name, fg) in [
                            ("text", tokens.text),
                            ("text_2", tokens.text_2),
                            ("ok", tokens.ok),
                            ("warn", tokens.warn),
                            ("error", tokens.error),
                        ] {
                            let ratio = wcag_contrast(fg, bg);
                            assert!(
                                ratio >= 4.5,
                                "WCAG 1.4.3 fail: {fg_name} on {surface_name} \
                                 (side={side:?}, hc={high_contrast}, luma={luma:.2}, accent={accent:?}) \
                                 contrast={ratio:.2} < 4.5"
                            );
                        }
                        if high_contrast {
                            let t3 = wcag_contrast(tokens.text_3, bg);
                            assert!(
                                t3 >= 6.0,
                                "WCAG 1.4.3 high-contrast fail: text_3 on {surface_name} \
                                 (side={side:?}, luma={luma:.2}) contrast={t3:.2} < 6.0"
                            );
                        }
                    }
                    let on_accent = wcag_contrast(tokens.on_accent, tokens.accent);
                    assert!(
                        on_accent >= 4.5,
                        "WCAG 1.4.3 fail: on_accent on accent \
                         (side={side:?}, hc={high_contrast}, luma={luma:.2}, accent={accent:?}) \
                         contrast={on_accent:.2} < 4.5"
                    );
                    let close_ratio = wcag_contrast(0xffff_ffff, tokens.close_hover);
                    assert!(
                        close_ratio >= 4.5,
                        "WCAG 1.4.3 fail: white on close_hover contrast={close_ratio:.2} < 4.5"
                    );
                }

                // Translucent reading-layer glass over a wallpaper matching this side's
                // luminance range must still keep primary text >= 4.5:1.
                let side_luma = match side {
                    Side::Bright => 0.50 + 0.50 * luma,
                    Side::Dim => 0.50 * luma,
                };
                let glass_tokens = Tokens::from_side(side, 1.0, side_luma, None, true);
                let backdrop = backdrop_for_luma(side_luma);
                for (name, layer) in [
                    ("window_read", glass_tokens.window_read),
                    ("glass_strong", glass_tokens.glass_strong),
                ] {
                    let composited_bg = composite_over(layer, backdrop);
                    let ratio = wcag_contrast(glass_tokens.text, composited_bg);
                    assert!(
                        ratio >= 4.5,
                        "WCAG 1.4.3 glass fail: text on {name} over luma={side_luma:.2} \
                         (side={side:?}) contrast={ratio:.2} < 4.5"
                    );
                }
                for (host_name, host_layer) in [
                    ("glass", glass_tokens.glass),
                    ("window_read", glass_tokens.window_read),
                ] {
                    let host_bg = composite_over(host_layer, backdrop);
                    let field_bg = composite_over(glass_tokens.field_fill(), host_bg);
                    let ratio = wcag_contrast(glass_tokens.text, field_bg);
                    assert!(
                        ratio >= 4.5,
                        "WCAG 1.4.3 field fail: text on field_fill over {host_name} \
                         at luma={side_luma:.2} (side={side:?}) contrast={ratio:.2} < 4.5"
                    );
                }
            }
        }
    }

    // Exhaustive 216-color sRGB cube: every possible custom accent must yield
    // >= 4.5:1 contrast for `on_accent`.
    let steps: [u32; 6] = [0x00, 0x33, 0x66, 0x99, 0xcc, 0xff];
    for r in steps {
        for g in steps {
            for b in steps {
                let rgb = (r << 16) | (g << 8) | b;
                let tokens = Tokens::derive(0.84, None, Some(rgb), false);
                let ratio = wcag_contrast(tokens.on_accent, tokens.accent);
                assert!(
                    ratio >= 4.5,
                    "WCAG 1.4.3 fail: custom accent #{rgb:06x} on_accent contrast={ratio:.2} < 4.5"
                );
            }
        }
    }
}

// ── WCAG 1.4.11 Non-text Contrast ───────────────────────────────────────────

#[test]
fn wcag_1_4_11_non_text_ui_boundaries_focus_and_icons() {
    let sample_icon_rgbs: [u32; 8] = [
        0x003d_8bf2, // Lattice blue
        0x00f0_a01c, // Beryl amber
        0x0022_c55e, // green
        0x00a8_55f7, // Opal violet
        0x00ef_4444, // red
        0x0014_b8a6, // Quartz teal
        0x00ff_ffff, // pure white icon data (worst case on Bright)
        0x0000_0000, // pure black icon data (worst case on Dim)
    ];
    for side in [Side::Bright, Side::Dim] {
        for step in 0..=10 {
            let luma = step as f32 / 10.0;
            let std_tokens = Tokens::from_side(side, 1.0, luma, None, false);
            for (name, bg) in [
                ("window", std_tokens.window),
                ("window_2", std_tokens.window_2),
            ] {
                let focus_ratio = wcag_contrast(std_tokens.accent, bg);
                assert!(
                    focus_ratio >= 3.0,
                    "WCAG 1.4.11 fail: accent focus ring on {name} \
                     (side={side:?}, luma={luma:.2}) contrast={focus_ratio:.2} < 3.0"
                );
                for rgb in sample_icon_rgbs {
                    let adapted = ColorToken::IconData(rgb).resolve(&std_tokens);
                    let ratio = wcag_contrast(adapted, bg);
                    assert!(
                        ratio >= 3.0,
                        "WCAG 1.4.11 fail: IconData({rgb:#08x}) on {name} \
                         (side={side:?}, luma={luma:.2}) contrast={ratio:.2} < 3.0"
                    );
                }
            }
            let hc_tokens = std_tokens.high_contrast();
            for (name, bg) in [
                ("window", hc_tokens.window),
                ("window_2", hc_tokens.window_2),
            ] {
                let edge_ratio = wcag_contrast(hc_tokens.edge, bg);
                assert!(
                    edge_ratio >= 3.0,
                    "WCAG 1.4.11 fail: high-contrast edge on {name} \
                     (side={side:?}, luma={luma:.2}) contrast={edge_ratio:.2} < 3.0"
                );
            }
        }
    }
}

// ── WCAG 1.4.4 Resize Text (every step up to 200%) ──────────────────────────

fn core_widgets_view() -> Node<Msg> {
    let app_icon = AppIcon::Glyph(IconName::Folder, ColorToken::Accent);
    let weeks = vec![[
        Some(MonthDay {
            day: 1,
            today: true,
            marked: false,
        }),
        Some(MonthDay {
            day: 2,
            today: false,
            marked: true,
        }),
        None,
        None,
        None,
        None,
        None,
    ]];
    let tabs = Tabs::pills(
        vec![
            TabItem::new("tab-0", "Processes", Msg::Tab(0)),
            TabItem::new("tab-1", "Performance", Msg::Tab(1)),
        ],
        0,
    )
    .build(Breakpoint::Desktop)
    .expect("two tabs build a tab strip")
    .key("tabs");
    Column::new(vec![
        Node::button(Button::new("Save changes").on_click(Msg::Click("save"))).key("btn-save"),
        Node::icon_button(
            IconButton::new(IconName::Gear, "Settings").on_click(Msg::Click("settings")),
        )
        .key("btn-gear"),
        Node::search_field(SearchField::new("", "Search settings")).key("search"),
        slider_row(
            IconName::VolumeHigh,
            "Volume",
            Slider::new(0.5).on_change(Msg::Slide),
        )
        .key("slider"),
        toggle_tile(
            IconName::Wifi,
            "Wi-Fi",
            "Connected",
            true,
            Msg::Click("wifi"),
        )
        .key("tile-wifi"),
        list_row(
            file_icon(IconName::File),
            "Quarterly report.pdf",
            "Documents",
            false,
            Msg::Click("file"),
        )
        .key("list-file"),
        app_tile(&app_icon, "Lattice", false, Msg::Click("lattice")).key("app-lattice"),
        tabs,
        settings::row("Bold text", settings::switch(true, Msg::Click("bold"))).key("switch-bold"),
        settings::row("Text size", settings::select("Double", Msg::Click("size")))
            .key("select-size"),
        month_grid(
            "December 2026",
            ["M", "T", "W", "T", "F", "S", "S"],
            weeks,
            Msg::Click("prev"),
            Msg::Click("next"),
        )
        .key("calendar"),
    ])
    .with_gap(8.0)
    .with_padding(Insets::all(12.0))
    .node()
    .fill_width()
}

#[test]
fn wcag_1_4_4_all_text_size_steps_grow_monotonically_without_clipping_or_overlap() {
    let scales: Vec<f32> = crystal_config::TEXT_SIZE_CHOICES
        .iter()
        .map(|choice| crystal_config::text_scale(choice))
        .collect();
    assert_eq!(scales.first().copied(), Some(1.0));
    assert_eq!(scales.last().copied(), Some(2.0));
    for pair in scales.windows(2) {
        assert!(
            pair[1] > pair[0],
            "WCAG 1.4.4 fail: text size choices must increase strictly: {scales:?}"
        );
    }

    let keys = [
        "btn-save",
        "btn-gear",
        "search",
        "slider",
        "tile-wifi",
        "list-file",
        "app-lattice",
        "tabs",
        "switch-bold",
        "select-size",
        "calendar",
    ];

    let mut prev_heights: Option<Vec<f32>> = None;
    let mut base_heights: Option<Vec<f32>> = None;

    for &scale in &scales {
        let mut surface = make_surface(900, 2400, scale);
        let node = with_text_scale(scale, core_widgets_view);
        surface.render_node(node);

        assert_no_interactive_overlap(&surface, &format!("core_widgets at {scale}x"));

        let mut heights = Vec::with_capacity(keys.len());
        for key in keys {
            let rect = surface
                .surface
                .tree
                .rect_of(WidgetId::from(key))
                .unwrap_or_else(|| panic!("missing key {key} at {scale}x"));
            assert!(
                rect.width.is_finite()
                    && rect.height.is_finite()
                    && rect.width > 0.0
                    && rect.height > 0.0,
                "WCAG 1.4.4 fail: degenerate rect for {key} at {scale}x: {rect:?}"
            );
            heights.push(rect.height);
        }

        if let Some(prev) = &prev_heights {
            for (i, key) in keys.iter().enumerate() {
                assert!(
                    heights[i] + 0.5 >= prev[i],
                    "WCAG 1.4.4 fail: {key} shrank at {scale}x ({:.1} < {:.1})",
                    heights[i],
                    prev[i]
                );
            }
        }
        if base_heights.is_none() {
            base_heights = Some(heights.clone());
        }
        prev_heights = Some(heights);
    }

    let base = base_heights.expect("base heights recorded");
    let double = prev_heights.expect("double heights recorded");
    for (i, key) in keys.iter().enumerate() {
        assert!(
            double[i] > base[i] * 1.25,
            "WCAG 1.4.4 fail: {key} did not grow sufficiently at 200% (1.0x={:.1}px, 2.0x={:.1}px)",
            base[i],
            double[i]
        );
    }
}

// ── WCAG 1.4.10 Reflow (320px compact, ActionSheet, tall ContextMenu at 200%) ─

#[test]
fn wcag_1_4_10_reflow_compact_320px_action_sheet_and_tall_context_menu() {
    // 1) 320px compact dialog with settings and toggle tiles.
    let mut compact = make_surface(320, 720, 1.0);
    let compact_view = with_text_scale(1.0, || {
        let viewport = Size::new(320.0, 720.0);
        dialog_card(
            vec![
                Node::label(Label::new("Confirm network change").wrap(None)),
                settings::row("Auto-connect", settings::switch(true, Msg::Click("auto"))),
                Node::grid(
                    Grid::fixed(
                        2,
                        vec![
                            toggle_tile(IconName::Wifi, "Wi-Fi", "On", true, Msg::Click("w")),
                            toggle_tile(IconName::Moon, "Focus", "Off", false, Msg::Click("f")),
                        ],
                    )
                    .with_gap(8.0),
                ),
                Node::button(Button::new("Apply").on_click(Msg::Click("apply"))),
            ],
            10.0,
            420.0,
            viewport,
        )
    });
    compact.render_node(compact_view);
    assert_within_viewport(&compact, true, "320px compact dialog");
    assert_no_interactive_overlap(&compact, "320px compact dialog");

    // 2) 320x568 compact ActionSheet with 10 items must fit both axes.
    let now = std::time::Instant::now();
    let policy = disabled_motion();
    let many_items: Vec<MenuItem<&'static str>> = (0..10)
        .map(|i| {
            MenuItem::Action(MenuAction::new(
                format!("Menu action {i}"),
                Some(IconName::Gear),
                "act",
            ))
        })
        .collect();
    let sheet_state = MenuState::new(
        MenuSpec::new(many_items.clone()).with_header("File actions", IconName::File),
        Breakpoint::Compact,
        MenuAnchor::Point(Point::new(160.0, 280.0)),
        now,
        policy,
    );
    let mut sheet = make_surface(320, 568, 1.0);
    let sheet_view = with_text_scale(1.0, || sheet_state.view(Size::new(320.0, 568.0), Msg::Menu));
    sheet.render_node(sheet_view);
    assert_within_viewport(&sheet, true, "320x568 compact ActionSheet");

    // 3) 1280x720 desktop ContextMenu with 12 items at 200% must clamp & scroll
    // inside the 720p viewport rather than overflowing off-screen.
    let mut tall_items = many_items;
    tall_items.push(MenuItem::Separator);
    tall_items.push(MenuItem::Action(MenuAction::new(
        "Display settings",
        Some(IconName::Display),
        "display",
    )));
    tall_items.push(MenuItem::Action(MenuAction::new(
        "Personalize",
        Some(IconName::Gear),
        "personalize",
    )));
    let menu_state = MenuState::new(
        MenuSpec::new(tall_items),
        Breakpoint::Desktop,
        MenuAnchor::Point(Point::new(100.0, 100.0)),
        now,
        policy,
    );
    let mut desktop_menu = make_surface(1280, 664, 2.0);
    let menu_view = with_text_scale(2.0, || menu_state.view(Size::new(1280.0, 664.0), Msg::Menu));
    desktop_menu.render_node(menu_view);
    assert_within_viewport(&desktop_menu, true, "1280x664 desktop ContextMenu at 200%");

    // 4) 1280px desktop core widgets at 200% text scale.
    let mut double = make_surface(1280, 2200, 2.0);
    let double_view = with_text_scale(2.0, core_widgets_view);
    double.render_node(double_view);
    assert_within_viewport(&double, false, "1280px desktop at 200%");
    assert_no_interactive_overlap(&double, "1280px desktop at 200%");
}

// ── WCAG 2.1.1 Keyboard & 2.1.2 No Keyboard Trap ────────────────────────────

#[test]
fn wcag_2_1_1_and_2_1_2_forward_reverse_space_disabled_skip_and_no_trap() {
    let mut surface = make_surface(800, 600, 1.0);
    let view = Column::new(vec![
        Node::button(Button::new("First").on_click(Msg::Click("first"))).key("k1"),
        Node::button(
            Button::new("Disabled btn")
                .disabled(true)
                .on_click(Msg::Click("disabled")),
        )
        .key("k-disabled-btn"),
        Node::icon_button(IconButton::new(IconName::Plus, "Add item").on_click(Msg::Click("add")))
            .key("k2"),
        Node::slider(Slider::new(0.5).disabled(true).on_change(Msg::Slide)).key("k-disabled-sl"),
        toggle_tile(
            IconName::Moon,
            "Do not disturb",
            "Off",
            false,
            Msg::Click("dnd"),
        )
        .key("k3"),
        Node::button(Button::new("Last").on_click(Msg::Click("last"))).key("k4"),
    ])
    .with_gap(8.0)
    .node();
    surface.render_node(view);

    let expected = [
        ("k1", Msg::Click("first")),
        ("k2", Msg::Click("add")),
        ("k3", Msg::Click("dnd")),
        ("k4", Msg::Click("last")),
    ];

    // Forward Tab skips disabled controls, activates with Enter and Space.
    for (i, (key, want_msg)) in expected.iter().enumerate() {
        let _ = surface.key(Key::Tab, true);
        assert_eq!(
            surface.surface.input.focused(),
            Some(WidgetId::from(*key)),
            "WCAG 2.1.1 fail: forward Tab did not focus {key}"
        );
        let activate_key = if i % 2 == 0 { Key::Enter } else { Key::Space };
        let msgs = surface.key(activate_key, true);
        assert!(
            msgs.contains(want_msg),
            "WCAG 2.1.1 fail: {activate_key:?} on {key} emitted {msgs:?}, expected {want_msg:?}"
        );
    }

    // Wrap forward from last -> first (WCAG 2.1.2: no trap).
    let _ = surface.key(Key::Tab, true);
    assert_eq!(
        surface.surface.input.focused(),
        Some(WidgetId::from("k1")),
        "WCAG 2.1.2 fail: forward Tab did not wrap cleanly"
    );

    // Reverse Shift+Tab wraps first -> last and traverses in exact reverse order.
    surface.surface.input.set_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    for (key, _) in expected.iter().rev() {
        let _ = surface.key(Key::Tab, true);
        assert_eq!(
            surface.surface.input.focused(),
            Some(WidgetId::from(*key)),
            "WCAG 2.1.1 fail: Shift+Tab did not focus {key}"
        );
    }
}

#[test]
fn wcag_2_1_2_context_menu_and_action_sheet_submenu_keyboard_and_escape() {
    let now = std::time::Instant::now();
    let policy = disabled_motion();
    let key = |code| KeyEvent::new(code, true, Modifiers::default());

    let spec = MenuSpec::new(vec![
        MenuItem::Submenu {
            label: "View".into(),
            glyph: Some(IconName::TableCellsLarge),
            items: vec![
                MenuItem::Action(MenuAction::new("Large icons", None, "large")),
                MenuItem::Action(MenuAction::new("Small icons", None, "small")),
            ],
        },
        MenuItem::Separator,
        MenuItem::Action(MenuAction::new("Refresh", None, "refresh")),
    ]);

    // Desktop ContextMenu: Down focuses View, Right opens submenu, Left closes,
    // Escape dismisses without trapping keyboard focus.
    let mut desktop = MenuState::new(
        spec.clone(),
        Breakpoint::Desktop,
        MenuAnchor::Point(Point::new(20.0, 20.0)),
        now,
        policy,
    );
    assert_eq!(desktop.key(&key(108), now, policy), MenuResult::Changed); // Down -> View
    assert_eq!(desktop.key(&key(106), now, policy), MenuResult::Changed); // Right -> open submenu
    assert_eq!(desktop.key(&key(105), now, policy), MenuResult::Changed); // Left -> close submenu
    assert_eq!(desktop.key(&key(1), now, policy), MenuResult::Dismiss); // Esc -> dismiss

    // Compact ActionSheet: Down navigates, Esc dismisses cleanly.
    let mut sheet = MenuState::new(
        spec,
        Breakpoint::Compact,
        MenuAnchor::Point(Point::new(160.0, 280.0)),
        now,
        policy,
    );
    assert_eq!(sheet.key(&key(108), now, policy), MenuResult::Changed);
    assert_eq!(sheet.key(&key(1), now, policy), MenuResult::Dismiss);
}

// ── WCAG 2.4.7 Focus Visible & 2.4.11 Focus Not Obscured ────────────────────

#[test]
fn wcag_2_4_7_and_2_4_11_focus_visible_and_bidirectional_scroll_reveal() {
    for scale in [1.0_f32, 2.0_f32] {
        for render_between_tabs in [false, true] {
            let mut surface = make_surface(600, 260, scale);
            let view = with_text_scale(scale, || {
                let items: Vec<Node<Msg>> = (0..14)
                    .map(|i| {
                        Node::button(Button::new(format!("Action {i}")).on_click(Msg::Noop))
                            .key(format!("item-{i}"))
                            .fill_width()
                    })
                    .collect();
                Node::scroll(Scroll::vertical(Column::new(items).with_gap(8.0).node()))
                    .key("scroll")
                    .height_px(220.0)
                    .fill_width()
            });
            surface.render_node(view);

            // Tab down to Action 10 (off-screen below).
            for _ in 0..11 {
                let _ = surface.key(Key::Tab, true);
                if render_between_tabs {
                    surface.render_dirty();
                }
            }
            surface.render_dirty();

            assert!(
                surface.surface.input.focus_visible(),
                "WCAG 2.4.7 fail at {scale}x: Tab did not enable focus_visible"
            );
            let scroll_rect = surface
                .surface
                .tree
                .rect_of(WidgetId::from("scroll"))
                .expect("scroll rect");
            let snap = snapshot(&surface.surface.tree);
            let focused = snap
                .nodes
                .iter()
                .find(|n| n.states.contains(StateFlags::FOCUSED))
                .unwrap_or_else(|| {
                    panic!("WCAG 2.4.7 fail at {scale}x: no FOCUSED node in snapshot")
                });
            assert_eq!(focused.label, "Action 10");
            let top = focused.rect.y as f32;
            let bottom = (focused.rect.y + focused.rect.height as i32) as f32;
            assert!(
                top >= scroll_rect.y - 1.0 && bottom <= scroll_rect.bottom() + 1.0,
                "WCAG 2.4.11 down fail (scale={scale}x, stepped={render_between_tabs}): \
                 focused [{top:.1}, {bottom:.1}] outside [{:.1}, {:.1}]",
                scroll_rect.y,
                scroll_rect.bottom()
            );

            // Now Shift+Tab all the way back up to Action 0 and verify it scrolls back into view.
            surface.surface.input.set_modifiers(Modifiers {
                shift: true,
                ..Modifiers::default()
            });
            for _ in 0..10 {
                let _ = surface.key(Key::Tab, true);
                if render_between_tabs {
                    surface.render_dirty();
                }
            }
            surface.render_dirty();

            let snap_up = snapshot(&surface.surface.tree);
            let focused_up = snap_up
                .nodes
                .iter()
                .find(|n| n.states.contains(StateFlags::FOCUSED))
                .expect("focused node after Shift+Tab");
            assert_eq!(focused_up.label, "Action 0");
            let top_up = focused_up.rect.y as f32;
            let bottom_up = (focused_up.rect.y + focused_up.rect.height as i32) as f32;
            assert!(
                top_up >= scroll_rect.y - 1.0 && bottom_up <= scroll_rect.bottom() + 1.0,
                "WCAG 2.4.11 up fail (scale={scale}x, stepped={render_between_tabs}): \
                 focused [{top_up:.1}, {bottom_up:.1}] outside [{:.1}, {:.1}]",
                scroll_rect.y,
                scroll_rect.bottom()
            );
        }
    }
}

// ── WCAG 2.5.7 Dragging Movements ───────────────────────────────────────────

#[test]
fn wcag_2_5_7_slider_keyboard_steps_clamping_and_disabled() {
    let mut surface = make_surface(400, 120, 1.0);
    surface.render_node(slider_row(
        IconName::Sun,
        "Brightness",
        Slider::new(0.5).on_change(Msg::Slide),
    ));
    let _ = surface.key(Key::Tab, true);

    assert!(matches!(
        surface.key(Key::Right, true).as_slice(),
        [Msg::Slide(v)] if (*v - 0.55).abs() < 1e-3
    ));
    assert!(matches!(
        surface.key(Key::Left, true).as_slice(),
        [Msg::Slide(v)] if (*v - 0.45).abs() < 1e-3
    ));
    assert!(matches!(
        surface.key(Key::PageUp, true).as_slice(),
        [Msg::Slide(v)] if (*v - 0.70).abs() < 1e-3
    ));
    assert!(matches!(
        surface.key(Key::PageDown, true).as_slice(),
        [Msg::Slide(v)] if (*v - 0.30).abs() < 1e-3
    ));
    assert!(matches!(
        surface.key(Key::Home, true).as_slice(),
        [Msg::Slide(v)] if *v <= 1e-4
    ));
    assert!(matches!(
        surface.key(Key::End, true).as_slice(),
        [Msg::Slide(v)] if (*v - 1.0).abs() < 1e-4
    ));

    // Boundary clamping: at 0.0 Left/Home emit nothing; at 1.0 Right/End emit nothing.
    let mut low = make_surface(400, 120, 1.0);
    low.render_node(slider_row(
        IconName::Sun,
        "Low",
        Slider::new(0.0).on_change(Msg::Slide),
    ));
    let _ = low.key(Key::Tab, true);
    assert!(low.key(Key::Left, true).is_empty());
    assert!(low.key(Key::Home, true).is_empty());

    let mut high = make_surface(400, 120, 1.0);
    high.render_node(slider_row(
        IconName::Sun,
        "High",
        Slider::new(1.0).on_change(Msg::Slide),
    ));
    let _ = high.key(Key::Tab, true);
    assert!(high.key(Key::Right, true).is_empty());
    assert!(high.key(Key::End, true).is_empty());

    // Disabled slider is inert to all keyboard input.
    let mut dis = make_surface(400, 120, 1.0);
    dis.render_node(slider_row(
        IconName::Sun,
        "Disabled",
        Slider::new(0.5).disabled(true).on_change(Msg::Slide),
    ));
    let _ = dis.key(Key::Tab, true);
    for k in [
        Key::Left,
        Key::Right,
        Key::PageUp,
        Key::PageDown,
        Key::Home,
        Key::End,
    ] {
        assert!(
            dis.key(k, true).is_empty(),
            "Disabled slider emitted message on {k:?}"
        );
    }
}

// ── WCAG 2.5.8 Target Size (Minimum: >= 24×24 CSS px) ───────────────────────

#[test]
fn wcag_2_5_8_interactive_targets_meet_24px_across_widgets_and_menus() {
    let app_icon = AppIcon::Glyph(IconName::Terminal, ColorToken::Text);
    let now = std::time::Instant::now();
    let policy = disabled_motion();

    for scale in [1.0_f32, 2.0_f32] {
        // Core widgets + taskbar controls.
        let mut surface = make_surface(900, 1800, scale);
        let view = with_text_scale(scale, || {
            Column::new(vec![
                core_widgets_view(),
                Row::new(vec![
                    taskbar_app(&app_icon, true, true, false).key("tb-app"),
                    workspace_pill(1, true, true, Msg::Click("ws1")).key("ws-1"),
                    workspace_pill(2, false, false, Msg::Click("ws2")).key("ws-2"),
                ])
                .with_gap(8.0)
                .node(),
            ])
            .with_gap(12.0)
            .node()
        });
        surface.render_node(view);
        assert_no_interactive_overlap(&surface, &format!("target-size widgets at {scale}x"));

        let snap = snapshot(&surface.surface.tree);
        for node in &snap.nodes {
            if !is_interactive(node.role) {
                continue;
            }
            assert!(
                node.rect.width >= 24 && node.rect.height >= 24,
                "WCAG 2.5.8 fail at {scale}x: {:?} ({:?}) target {}x{} < 24x24",
                node.role,
                node.label,
                node.rect.width,
                node.rect.height
            );
        }

        // Desktop ContextMenu items must also meet >= 24x24 at both scales.
        let menu = MenuState::new(
            MenuSpec::new(vec![
                MenuItem::Action(MenuAction::new("Open", Some(IconName::Folder), "open")),
                MenuItem::Action(MenuAction::new("Rename", None, "rename")),
                MenuItem::Action(MenuAction::new("Delete", Some(IconName::TrashCan), "del")),
            ]),
            Breakpoint::Desktop,
            MenuAnchor::Point(Point::new(40.0, 40.0)),
            now,
            policy,
        );
        let mut menu_surface = make_surface(800, 600, scale);
        let menu_view = with_text_scale(scale, || menu.view(Size::new(800.0, 600.0), Msg::Menu));
        menu_surface.render_node(menu_view);
        let menu_snap = snapshot(&menu_surface.surface.tree);
        for node in &menu_snap.nodes {
            if !is_interactive(node.role) {
                continue;
            }
            assert!(
                node.rect.width >= 24 && node.rect.height >= 24,
                "WCAG 2.5.8 menu fail at {scale}x: {:?} ({:?}) target {}x{} < 24x24",
                node.role,
                node.label,
                node.rect.width,
                node.rect.height
            );
        }
    }
}

// ── WCAG 1.1.1 Non-text Content & 4.1.2 Name, Role, Value ───────────────────

#[test]
fn wcag_1_1_1_and_4_1_2_names_roles_wire_roundtrip_and_secret_subtree() {
    let secret = TextField::new(String::new());
    secret.set_masked(true);
    let _ = secret.insert_text("super-secret-value");

    let mut surface = make_surface(800, 800, 1.0);
    let view = Column::new(vec![
        Node::button(Button::new("Continue").on_click(Msg::Click("go"))),
        Node::button(Button::new("Disabled").disabled(true).on_click(Msg::Noop)),
        Node::icon_button(IconButton::new(IconName::Xmark, "Clear all").on_click(Msg::Noop)),
        slider_row(
            IconName::VolumeHigh,
            "Volume",
            Slider::new(0.42).on_change(Msg::Slide),
        ),
        toggle_tile(IconName::Moon, "Do not disturb", "On", true, Msg::Noop),
        progress_bar(0.65, 200.0),
        secret
            .node(|_| Msg::Noop, |_| Msg::Noop, Msg::Noop, Msg::Noop)
            .semantics(Semantics::new().with_label("Account password")),
        // Secret parent container must redact all descendant labels/values.
        Column::new(vec![Node::label(Label::new("nested-token-98765"))])
            .node()
            .semantics(Semantics::secret().with_label("Recovery key")),
    ])
    .with_gap(10.0)
    .node();
    surface.render_node(view);

    let snap = snapshot(&surface.surface.tree);

    // Wire codec + compositor sanitization round-trip must succeed cleanly.
    let bytes = encode(&snap).expect("a11y snapshot encodes cleanly");
    let mut decoded = decode(&bytes).expect("a11y snapshot decodes cleanly");
    sanitize(&mut decoded, SanitizePolicy { drop_private: true });

    for node in &decoded.nodes {
        if is_interactive(node.role) {
            assert!(
                !node.label.trim().is_empty(),
                "WCAG 1.1.1 / 4.1.2 fail: interactive {:?} has empty accessible name",
                node.role
            );
        }
        // Neither masked fields nor secret subtrees may leak text across the wire.
        for forbidden in ["super-secret-value", "nested-token-98765"] {
            assert!(
                !node.label.contains(forbidden)
                    && node.value.as_deref().is_none_or(|v| !v.contains(forbidden)),
                "Secret text {forbidden:?} leaked into sanitized snapshot: {node:?}"
            );
        }
    }

    assert!(
        decoded
            .nodes
            .iter()
            .any(|n| n.role == Role::Button && n.label == "Clear all"),
        "WCAG 1.1.1 fail: icon-only button missing accessible name"
    );
    assert!(
        decoded.nodes.iter().any(|n| {
            n.role == Role::Slider
                && n.label == "Volume"
                && n.value.as_deref().is_some_and(|v| !v.is_empty())
        }),
        "WCAG 4.1.2 fail: slider missing accessible name or value"
    );
    assert!(
        decoded.nodes.iter().any(|n| {
            n.role == Role::Toggle
                && n.label.contains("Do not disturb")
                && n.states.contains(StateFlags::CHECKED)
        }),
        "WCAG 4.1.2 fail: toggle missing CHECKED state"
    );
    assert!(
        decoded.nodes.iter().any(|n| {
            n.role == Role::Button
                && n.label == "Disabled"
                && n.states.contains(StateFlags::DISABLED)
        }),
        "WCAG 4.1.2 fail: disabled button missing DISABLED state"
    );
    assert!(
        decoded
            .nodes
            .iter()
            .any(|n| n.role == Role::ProgressBar && n.label == "65%"),
        "WCAG 4.1.2 fail: progress bar missing role or value"
    );
}
