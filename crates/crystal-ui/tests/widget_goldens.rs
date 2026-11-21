//! Headless golden image tests for every basic `crystal-ui` widget (`Label`,
//! `Icon`, `Button`, `IconButton`, `Chip`, `Divider`, and `Row`/`Column`/`Grid`/
//! `Stack`/`Scroll`) on both Bright and Dim adaptive sides and at Desktop and
//! Compact (`< 640` logical px) breakpoints.
//!
//! Run with `CRYSTAL_UPDATE_GOLDENS=1` to regenerate golden PNGs under
//! `crates/crystal-ui/tests/goldens/`.

use crystal_renderer::{SoftwareFont, Tokens};
use crystal_ui::HeadlessSurface;
use crystal_ui::anim::MotionPolicy;
use crystal_ui::event::{Breakpoint, Key, KeyEvent, Modifiers, PointerButton};
use crystal_ui::geom::{Insets, Point, Radii, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Axis, Column, Grid, Justify, PanelBox, Row, Scroll, Stack};
use crystal_ui::text::{TextEngine, TextStyle};
use crystal_ui::theme::{ColorToken, GlassKind, WidgetGlass};
use crystal_ui::tree::{Node, WidgetId};
use crystal_ui::widgets::{
    Button, ButtonVariant, Chip, Divider, FileChooser, FileChooserMsg, FileFilter, Icon,
    IconButton, IconButtonVariant, Label, MenuAction, MenuAnchor, MenuEvent, MenuItem, MenuResult,
    MenuSpec, MenuState, Prompt,
};
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens")
}

fn encode_rgba_png(path: &Path, width: u32, height: u32, argb: &[u32]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = File::create(path).unwrap();
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let bytes = argb_to_rgba_bytes(argb);
    writer.write_image_data(&bytes).unwrap();
}

fn argb_to_rgba_bytes(argb: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(argb.len() * 4);
    for &pixel in argb {
        let a = ((pixel >> 24) & 255) as u8;
        let r = ((pixel >> 16) & 255) as u8;
        let g = ((pixel >> 8) & 255) as u8;
        let b = (pixel & 255) as u8;
        if a == 255 || a == 0 {
            out.extend_from_slice(&[r, g, b, a]);
        } else {
            let unpremul =
                |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            out.extend_from_slice(&[unpremul(r), unpremul(g), unpremul(b), a]);
        }
    }
    out
}

fn decode_rgba_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = File::open(path).unwrap_or_else(|e| {
        panic!(
            "missing golden {}: {e} (run with CRYSTAL_UPDATE_GOLDENS=1)",
            path.display()
        )
    });
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn assert_or_update_golden(name: &str, width: u32, height: u32, argb: &[u32]) {
    let path = golden_dir().join(name);
    if std::env::var_os("CRYSTAL_UPDATE_GOLDENS").is_some() {
        encode_rgba_png(&path, width, height, argb);
        return;
    }
    let (gw, gh, expected_rgba) = decode_rgba_png(&path);
    assert_eq!((gw, gh), (width, height), "dimension mismatch for {name}");
    let actual_rgba = argb_to_rgba_bytes(argb);
    assert_eq!(actual_rgba, expected_rgba, "pixel mismatch for {name}");
}

#[derive(Clone, Copy)]
struct Profile {
    tag: &'static str,
    width: u32,
    luma: f32,
    expected_bp: Breakpoint,
}

const PROFILES: [Profile; 4] = [
    Profile {
        tag: "bright_desktop",
        width: 720,
        luma: 0.84,
        expected_bp: Breakpoint::Desktop,
    },
    Profile {
        tag: "dim_desktop",
        width: 720,
        luma: 0.12,
        expected_bp: Breakpoint::Desktop,
    },
    Profile {
        tag: "bright_compact",
        width: 390,
        luma: 0.84,
        expected_bp: Breakpoint::Compact,
    },
    Profile {
        tag: "dim_compact",
        width: 390,
        luma: 0.12,
        expected_bp: Breakpoint::Compact,
    },
];

fn make_surface(width: u32, height: u32, luma: f32) -> HeadlessSurface<()> {
    let font = SoftwareFont::from_bytes(synthetic_ui_ttf()).unwrap();
    let mut surface = HeadlessSurface::new(width, height, Scale::ONE, font);
    let tokens = Tokens::derive(luma, None, None, true);
    surface.set_tokens(tokens);
    // Use solid adaptive window backdrop so headless golden pixels are fully opaque and readable.
    surface.set_clear_color(Some(tokens.window));
    surface
}

fn menu_fixture() -> MenuSpec<&'static str> {
    let action = |label, icon, msg| MenuAction::new(label, Some(icon), msg);
    let mut strip = vec![
        action("Cut", IconName::Scissors, "cut").with_shortcut("Ctrl+X"),
        action("Copy", IconName::Copy, "copy").with_shortcut("Ctrl+C"),
        action("Rename", IconName::ICursor, "rename").with_shortcut("F2"),
        action("Delete", IconName::TrashCan, "delete")
            .with_shortcut("Delete")
            .destructive(),
    ];
    for action in &mut strip {
        action.in_strip = true;
    }
    let mut preferred = action("Onyx", IconName::Terminal, "onyx");
    preferred.checked = true;
    let mut spec = MenuSpec::new(vec![
        MenuItem::Separator,
        strip[0].clone().into(),
        MenuItem::Separator,
        action("Open", IconName::FileLines, "open")
            .with_shortcut("Enter")
            .into(),
        MenuItem::Submenu {
            label: "Open with".into(),
            glyph: Some(IconName::WindowRestore),
            items: vec![
                preferred.into(),
                action("Beryl", IconName::PenToSquare, "beryl").into(),
            ],
        },
        MenuItem::Separator,
        action("Paste", IconName::Paste, "paste")
            .with_shortcut("Ctrl+V")
            .disabled()
            .into(),
        MenuItem::Separator,
        strip[1].clone().into(),
        MenuItem::Separator,
        action("Properties", IconName::CircleInfo, "properties")
            .with_shortcut("Alt+Enter")
            .into(),
        MenuItem::Separator,
    ])
    .with_header("notes.txt", IconName::FileLines);
    spec.subtitle = Some("Text document".into());
    spec.strip = strip;
    spec
}

fn key(code: u32) -> KeyEvent {
    KeyEvent::new(code, true, Modifiers::default())
}

#[test]
fn golden_shared_menu_on_both_sides_and_breakpoints() {
    for profile in PROFILES {
        let height = if profile.expected_bp.is_compact() {
            500
        } else {
            360
        };
        let mut surface = make_surface(profile.width, height, profile.luma);
        let viewport = Size::new(profile.width as f32, height as f32);
        let policy = MotionPolicy {
            animations: false,
            ..MotionPolicy::default()
        };
        let now = surface.now;
        let mut menu = MenuState::new(
            menu_fixture(),
            profile.expected_bp,
            MenuAnchor::Point(Point::new(viewport.width - 180.0, 32.0)),
            now,
            policy,
        );
        let form = if profile.expected_bp.is_compact() {
            "action_sheet"
        } else {
            "context_menu"
        };
        surface.render_node(menu.view(viewport, |_| ()));
        let mut labels = Vec::new();
        surface.surface.tree.visit_preorder(|node| {
            if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Label(label)) =
                &node.kind
            {
                labels.push(label.text.clone());
            }
        });
        assert_eq!(
            labels
                .iter()
                .filter(|label| label.as_str() == "Cut")
                .count(),
            usize::from(profile.expected_bp.is_compact())
        );
        assert!(labels.iter().any(|label| label == "Open"));
        assert_or_update_golden(
            &format!("{form}_{}.png", profile.tag),
            profile.width,
            height,
            surface.pixels(),
        );

        if !profile.expected_bp.is_compact() {
            assert_eq!(menu.key(&key(102), now, policy), MenuResult::Changed);
            let frame = surface.render_node(menu.view(viewport, |_| ()));
            assert!(frame.damage.iter().all(|r| r.width < profile.width));
            assert_or_update_golden(
                &format!("menu_tooltip_{}.png", profile.tag),
                profile.width,
                height,
                surface.pixels(),
            );
        }
        assert_eq!(menu.key(&key(102), now, policy), MenuResult::Changed);
        for _ in 0..5 {
            assert_eq!(menu.key(&key(108), now, policy), MenuResult::Changed);
        }
        assert_eq!(menu.key(&key(106), now, policy), MenuResult::Changed);
        surface.render_node(menu.view(viewport, |_| ()));
        if !profile.expected_bp.is_compact() {
            let [parent, flyout] = surface.surface.glass_regions() else {
                panic!("expected two menu cards");
            };
            assert!(flyout.rect.x < parent.rect.x);
            assert!(flyout.rect.x >= 8 && flyout.rect.y >= 8);
        }
        assert_or_update_golden(
            &format!("menu_submenu_{}.png", profile.tag),
            profile.width,
            height,
            surface.pixels(),
        );
        assert_eq!(menu.key(&key(105), now, policy), MenuResult::Changed);
        assert_eq!(menu.key(&key(108), now, policy), MenuResult::Changed); // skip disabled Paste
        assert_eq!(
            menu.key(&key(28), now, policy),
            MenuResult::Action("properties")
        );
        assert_eq!(menu.key(&key(1), now, policy), MenuResult::Dismiss);
    }
}

#[test]
fn compact_menu_opens_on_deadline_and_clicks_cancel() {
    let font = SoftwareFont::from_bytes(synthetic_ui_ttf()).unwrap();
    let mut surface = HeadlessSurface::new(390, 500, Scale::ONE, font);
    let viewport = Size::new(390.0, 500.0);
    let now = surface.now;
    let policy = MotionPolicy::default();
    let mut menu = MenuState::new(
        menu_fixture(),
        Breakpoint::Compact,
        MenuAnchor::Point(Point::ZERO),
        now,
        policy,
    );
    assert!(menu.next_deadline(policy).is_some());
    surface.render_node(menu.view(viewport, |event| event));
    assert!(surface.surface.glass_regions().is_empty());
    assert!(menu.advance(now + std::time::Duration::from_millis(260), policy));
    assert_eq!(menu.next_deadline(policy), None);
    surface.render_node(menu.view(viewport, |event| event));
    assert!(!surface.surface.glass_regions().is_empty());

    let click = |surface: &mut HeadlessSurface<MenuEvent>, x, y| {
        surface.pointer_move(x, y);
        surface.pointer_button(PointerButton::Left, true);
        let events = surface.pointer_button(PointerButton::Left, false);
        assert_eq!(events.len(), 1);
        events[0]
    };
    let event = click(&mut surface, 195.0, 465.0);
    assert_eq!(menu.update(event, now, policy), MenuResult::Dismiss);
    let event = click(&mut surface, 10.0, 20.0);
    assert_eq!(menu.update(event, now, policy), MenuResult::Dismiss);
}

#[test]
fn prompt_and_file_chooser_respect_glass_effect() {
    let make_font = || SoftwareFont::from_bytes(synthetic_ui_ttf()).unwrap();
    let viewport = Size::new(800.0, 600.0);

    let mut prompt_surface: HeadlessSurface<()> =
        HeadlessSurface::new(800, 600, Scale::ONE, make_font());
    let prompt_node = || {
        Prompt {
            title: "Run “demo.exe”?".into(),
            message: Some("Run it only if you trust where it came from.".into()),
            icon: Some(IconName::ShieldHalved),
            field: None,
            confirm: Some(("Run".into(), ())),
            cancel: ("Cancel".into(), ()),
            inside: (),
        }
        .view(viewport, Breakpoint::Desktop)
    };
    prompt_surface.set_tokens(Tokens::derive(0.15, None, None, true));
    prompt_surface.render_node(prompt_node());
    let prompt_regions = prompt_surface.surface.glass_regions();
    assert_eq!(prompt_regions.len(), 1);
    assert_eq!(prompt_regions[0].kind, GlassKind::Panel);
    let glass_on_pixels = prompt_surface.pixels().to_vec();

    prompt_surface.set_tokens(Tokens::derive(0.15, None, None, false));
    prompt_surface.render_node(prompt_node());
    assert_ne!(
        prompt_surface.pixels(),
        glass_on_pixels.as_slice(),
        "Prompt card should change appearance when glass is toggled"
    );

    let chooser = FileChooser::new("Choose wallpaper", "Choose", FileFilter::PNG, None);
    for (width, height, bp) in [
        (960, 640, Breakpoint::Desktop),
        (390, 640, Breakpoint::Compact),
    ] {
        let vp = Size::new(width as f32, height as f32);
        let mut chooser_surface: HeadlessSurface<FileChooserMsg> =
            HeadlessSurface::new(width, height, Scale::ONE, make_font());
        chooser_surface.set_tokens(Tokens::derive(0.15, None, None, true));
        chooser_surface.render_node(chooser.view(vp, bp));
        let regions = chooser_surface.surface.glass_regions();
        assert!(!regions.is_empty());
        assert_eq!(regions[0].kind, GlassKind::Panel);
        let expected_w = if bp == Breakpoint::Compact {
            width
        } else {
            (width - 32).min(860)
        };
        assert_eq!(regions[0].rect.width, expected_w);
        let on_pixels = chooser_surface.pixels().to_vec();

        chooser_surface.set_tokens(Tokens::derive(0.15, None, None, false));
        chooser_surface.render_node(chooser.view(vp, bp));
        assert_ne!(
            chooser_surface.pixels(),
            on_pixels.as_slice(),
            "FileChooser card should change appearance when glass is toggled ({bp:?})"
        );
    }
}

fn wrap_card(child: Node<()>) -> Node<()> {
    Node::panel_box(
        PanelBox::new(child)
            .with_radii(Radii::uniform(14.0))
            .with_padding(Insets::all(16.0))
            .with_glass(WidgetGlass::Panel),
    )
    .padding(Insets::all(12.0))
}

#[test]
fn golden_label_variants_and_tabular_digits() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 210, p.luma);
        assert_eq!(s.surface.breakpoint(), p.expected_bp);

        let root = wrap_card(Node::column(
            Column::new(vec![
                Node::label(Label::new("Crystal UI Title").with_style(TextStyle::title())),
                Node::label(
                    Label::new("Primary body label with adaptive foreground contrast")
                        .with_style(TextStyle::body()),
                ),
                Node::label(
                    Label::new("Secondary caption with ellipsis clamping when text overflows available width in a tight column")
                        .with_style(TextStyle::caption())
                        .secondary()
                        .wrap(Some(2))
                        .ellipsis(true),
                )
                .width_px(260.0),
                Node::row(
                    Row::new(vec![
                        Node::label(Label::new("12:57").tabular(true).accent()),
                        Node::label(Label::new("84%").tabular(true).secondary()),
                    ])
                    .with_gap(16.0),
                ),
            ])
            .with_gap(8.0),
        ));

        s.render_node(root);
        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("label_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn golden_icon_variants_and_data_colors() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 130, p.luma);
        let root = wrap_card(Node::row(
            Row::new(vec![
                Node::icon(
                    Icon::new(IconName::Terminal)
                        .with_size(24.0)
                        .with_box_size(32.0),
                ),
                Node::icon(
                    Icon::new(IconName::Folder)
                        .with_size(24.0)
                        .with_box_size(32.0)
                        .with_color(ColorToken::IconData(0x3d_8bf2)),
                ),
                Node::icon(
                    Icon::new(IconName::Gear)
                        .with_size(24.0)
                        .with_box_size(32.0)
                        .with_color(ColorToken::Text2),
                ),
                Node::icon(
                    Icon::new(IconName::PenToSquare)
                        .with_size(24.0)
                        .with_box_size(32.0)
                        .with_color(ColorToken::IconData(0xf0_a01c)),
                ),
                Node::icon(
                    Icon::new(IconName::Bluetooth)
                        .with_size(22.0)
                        .with_box_size(32.0)
                        .with_color(ColorToken::Accent),
                ),
                Node::icon(
                    Icon::new(IconName::CircleInfo)
                        .with_size(22.0)
                        .with_box_size(32.0),
                ),
                Node::icon(
                    Icon::new(IconName::Wifi)
                        .with_size(22.0)
                        .with_box_size(32.0)
                        .dimmed(true),
                ),
            ])
            .with_gap(12.0)
            .with_align(Align::Center),
        ));

        s.render_node(root);
        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("icon_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn golden_button_variants_and_focus_ring() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 190, p.luma);
        let root = wrap_card(Node::column(
            Column::new(vec![
                Node::row(
                    Row::new(vec![
                        Node::button(Button::new("Save").primary().with_icon(IconName::Check))
                            .key("btn_primary"),
                        Node::button(Button::new("Open").with_icon(IconName::Folder))
                            .key("btn_std"),
                        Node::button(Button::new("Cancel").ghost()).key("btn_ghost"),
                    ])
                    .with_gap(10.0)
                    .with_align(Align::Center),
                ),
                Node::row(
                    Row::new(vec![
                        Node::button(Button::new("Delete").danger().with_icon(IconName::TrashCan))
                            .key("btn_danger"),
                        Node::button(Button::new("Disabled").disabled(true)).key("btn_disabled"),
                        Node::button(Button::new("Compact").with_variant(ButtonVariant::Standard))
                            .key("btn_focused"),
                    ])
                    .with_gap(10.0)
                    .with_align(Align::Center),
                ),
            ])
            .with_gap(12.0),
        ));

        s.render_node(root);
        // Tab until btn_focused has keyboard focus ring visible!
        s.surface.input.set_focused(
            &mut s.surface.tree,
            Some(WidgetId::from_str("btn_focused")),
            true,
        );
        s.render_dirty();

        let btn_rect = s
            .surface
            .tree
            .rect_of(WidgetId::from_str("btn_std"))
            .unwrap();
        if p.expected_bp.is_compact() {
            assert!(btn_rect.height >= 44.0);
        } else {
            assert!(btn_rect.height >= 32.0 && btn_rect.height < 40.0);
        }

        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("button_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn golden_icon_button_variants_and_focus_ring() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 130, p.luma);
        let root = wrap_card(Node::row(
            Row::new(vec![
                Node::icon_button(IconButton::new(IconName::ChevronLeft, "Back")).key("ib_ghost"),
                Node::icon_button(IconButton::new(IconName::Plus, "New folder").surface())
                    .key("ib_surface"),
                Node::icon_button(IconButton::new(IconName::PowerOff, "Power").accent())
                    .key("ib_accent"),
                Node::icon_button(
                    IconButton::new(IconName::Gear, "Settings")
                        .with_variant(IconButtonVariant::Ghost)
                        .active(true),
                )
                .key("ib_active"),
                Node::icon_button(
                    IconButton::new(IconName::ChevronRight, "Forward")
                        .surface()
                        .disabled(true),
                )
                .key("ib_disabled"),
            ])
            .with_gap(12.0)
            .with_align(Align::Center),
        ));

        s.render_node(root);
        s.key(Key::Tab, true);
        s.key(Key::Tab, true);
        s.render_dirty();

        let ib_rect = s
            .surface
            .tree
            .rect_of(WidgetId::from_str("ib_ghost"))
            .unwrap();
        if p.expected_bp.is_compact() {
            assert_eq!(ib_rect.height, 44.0);
        } else {
            assert_eq!(ib_rect.height, 34.0);
        }

        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("icon_button_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn golden_chip_variants_and_focus_ring() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 130, p.luma);
        let root = wrap_card(Node::row(
            Row::new(vec![
                Node::chip(
                    Chip::new("Do not disturb")
                        .with_icon(IconName::Moon)
                        .selected(true),
                )
                .key("chip_sel"),
                Node::chip(Chip::new("Clear all")).key("chip_unsel"),
                Node::chip(Chip::new("Wi-Fi").with_icon(IconName::Wifi)).key("chip_focus"),
                Node::chip(Chip::new("Locked").disabled(true)).key("chip_dis"),
            ])
            .with_gap(10.0)
            .with_align(Align::Center),
        ));

        s.render_node(root);
        s.surface.input.set_focused(
            &mut s.surface.tree,
            Some(WidgetId::from_str("chip_focus")),
            true,
        );
        s.render_dirty();

        let chip_rect = s
            .surface
            .tree
            .rect_of(WidgetId::from_str("chip_sel"))
            .unwrap();
        if p.expected_bp.is_compact() {
            assert_eq!(chip_rect.height, 36.0);
        } else {
            assert_eq!(chip_rect.height, 28.0);
        }

        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("chip_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn golden_divider_horizontal_and_vertical() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 140, p.luma);
        let root = wrap_card(Node::column(
            Column::new(vec![
                Node::row(
                    Row::new(vec![
                        Node::label(Label::new("1 2 3")),
                        Node::divider(Divider::vertical().with_length(24.0)),
                        Node::icon(Icon::new(IconName::TableColumns).with_size(16.0)),
                    ])
                    .with_gap(10.0)
                    .with_align(Align::Center),
                ),
                Node::divider(Divider::horizontal().with_inset(4.0)),
                Node::label(Label::new("Below divider").secondary()),
            ])
            .with_gap(10.0),
        ));

        s.render_node(root);
        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("divider_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn golden_containers_grid_stack_and_scroll_with_scrollbar() {
    for p in PROFILES {
        let mut s = make_surface(p.width, 280, p.luma);
        let root = wrap_card(Node::column(
            Column::new(vec![
                Node::grid(
                    Grid::auto_fill(
                        110.0,
                        vec![
                            Node::chip(Chip::new("Aurora").selected(true)),
                            Node::chip(Chip::new("Midnight")),
                            Node::chip(Chip::new("Dusk")),
                            Node::chip(Chip::new("Snow")),
                        ],
                    )
                    .with_gap(8.0),
                ),
                Node::stack(
                    Stack::new(vec![
                        Node::panel_box(
                            PanelBox::new(Node::label(Label::new("")))
                                .with_background(ColorToken::Window2)
                                .with_border(ColorToken::Edge)
                                .with_radii(Radii::uniform(10.0)),
                        )
                        .fill_width()
                        .height_px(40.0),
                        Node::row(
                            Row::new(vec![
                                Node::icon(
                                    Icon::new(IconName::Bell).with_color(ColorToken::Accent),
                                ),
                                Node::label(
                                    Label::new("Stacked overlay").with_style(TextStyle::label()),
                                ),
                            ])
                            .with_gap(8.0)
                            .with_align(Align::Center),
                        ),
                    ])
                    .with_align(Align::Center, Align::Center),
                ),
                Node::scroll(Scroll::vertical(Node::column(
                    Column::new(
                        (1..=8)
                            .map(|i| {
                                Node::row(
                                    Row::new(vec![
                                        Node::icon(Icon::new(IconName::File).with_size(14.0)),
                                        Node::label(Label::new(format!("Item {i}"))),
                                    ])
                                    .with_gap(8.0)
                                    .with_align(Align::Center),
                                )
                            })
                            .collect(),
                    )
                    .with_gap(6.0),
                )))
                .fill_width()
                .height_px(96.0)
                .key("list_scroll"),
            ])
            .with_gap(12.0),
        ));

        s.render_node(root);
        // Trigger scroll so the thin auto-hiding scrollbar thumb is visible in the golden.
        let scroll_rect = s
            .surface
            .tree
            .rect_of(WidgetId::from_str("list_scroll"))
            .unwrap();
        s.pointer_move(scroll_rect.center().x, scroll_rect.center().y);
        s.scroll(Axis::Vertical, 12.0);
        // Advance just past the 80ms fade-in so opacity == 1.0 cleanly.
        s.advance(std::time::Duration::from_millis(90));
        s.render_dirty();

        let (w, h) = s.size_px();
        assert_or_update_golden(&format!("containers_{}.png", p.tag), w, h, s.pixels());
    }
}

#[test]
fn system_font_wraps_clamps_and_ellipsizes_when_installed() {
    let Ok(engine) = TextEngine::open_default() else {
        return;
    };
    let text = "Crystal Desktop builds frosted glass surfaces with zero idle CPU wakeups and bounded glyph caches";
    let laid = engine.layout_text(
        text,
        TextStyle::body()
            .with_wrap(crystal_ui::text::TextWrap::Word)
            .with_max_lines(Some(2))
            .with_ellipsis(true),
        Some(180.0),
        Scale::ONE_25,
    );
    assert_eq!(laid.lines.len(), 2);
    assert!(laid.truncated);
    assert!(laid.lines[1].ellipsized);
    assert!(laid.width_px <= Scale::ONE_25.to_physical_i32(180.0));
}

#[test]
fn bright_and_dim_renders_produce_opposite_text_contrast() {
    let mut bright = make_surface(320, 80, 0.90);
    let mut dim = make_surface(320, 80, 0.10);
    let node = || {
        wrap_card(Node::row(
            Row::new(vec![
                Node::button(Button::new("Action").primary()),
                Node::label(Label::new("Text")),
            ])
            .with_gap(10.0)
            .with_justify(Justify::Start),
        ))
    };
    bright.render_node(node());
    dim.render_node(node());
    assert_ne!(bright.pixels(), dim.pixels());
    let bt = bright.surface.theme.tokens();
    let dt = dim.surface.theme.tokens();
    assert!(
        crystal_renderer::rgb_luma([
            ((bt.text >> 16) & 255) as u8,
            ((bt.text >> 8) & 255) as u8,
            (bt.text & 255) as u8
        ]) < 0.5
    );
    assert!(
        crystal_renderer::rgb_luma([
            ((dt.text >> 16) & 255) as u8,
            ((dt.text >> 8) & 255) as u8,
            (dt.text & 255) as u8
        ]) > 0.5
    );
}

// --- Deterministic synthetic TrueType font (ASCII 0x20..=0x7E + '…' + GSUB tnum) ---

fn synthetic_ui_ttf() -> Vec<u8> {
    fn u16_be(out: &mut Vec<u8>, v: u16) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn i16_be(out: &mut Vec<u8>, v: i16) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn u32_be(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn encode_rect_glyph(x0: i16, y0: i16, x1: i16, y1: i16) -> Vec<u8> {
        let mut out = Vec::new();
        i16_be(&mut out, 1); // 1 contour
        i16_be(&mut out, x0);
        i16_be(&mut out, y0);
        i16_be(&mut out, x1);
        i16_be(&mut out, y1);
        u16_be(&mut out, 3); // endPtsOfContours[0]
        u16_be(&mut out, 0); // instructionLength
        out.extend_from_slice(&[0x01; 4]); // on-curve
        for dx in [x0, x1 - x0, 0, x0 - x1] {
            i16_be(&mut out, dx);
        }
        for dy in [y0, 0, y1 - y0, 0] {
            i16_be(&mut out, dy);
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }
    fn encode_boxes(boxes: &[(i16, i16, i16, i16)]) -> Vec<u8> {
        if boxes.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let (mut xmin, mut ymin, mut xmax, mut ymax) = (i16::MAX, i16::MAX, i16::MIN, i16::MIN);
        for &(x0, y0, x1, y1) in boxes {
            xmin = xmin.min(x0);
            ymin = ymin.min(y0);
            xmax = xmax.max(x1);
            ymax = ymax.max(y1);
        }
        i16_be(&mut out, boxes.len() as i16);
        i16_be(&mut out, xmin);
        i16_be(&mut out, ymin);
        i16_be(&mut out, xmax);
        i16_be(&mut out, ymax);
        for i in 0..boxes.len() {
            u16_be(&mut out, (i * 4 + 3) as u16);
        }
        u16_be(&mut out, 0);
        out.extend(std::iter::repeat_n(0x01, boxes.len() * 4));
        let mut px = 0i16;
        for &(x0, _, x1, _) in boxes {
            for x in [x0, x1, x1, x0] {
                i16_be(&mut out, x - px);
                px = x;
            }
        }
        let mut py = 0i16;
        for &(_, y0, _, y1) in boxes {
            for y in [y0, y0, y1, y1] {
                i16_be(&mut out, y - py);
                py = y;
            }
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    // Build glyphs:
    // 0: .notdef
    // 1..=95: ASCII 0x20..=0x7E
    // 96: '…' (0x2026)
    // 97..=106: tabular digits '0'..='9'
    let mut glyphs: Vec<(Vec<u8>, u16, i16)> = Vec::new();
    glyphs.push((encode_rect_glyph(80, 0, 420, 700), 500, 80)); // 0 = .notdef

    for cp in 0x20u16..=0x7Eu16 {
        let ch = char::from(cp as u8);
        let (boxes, adv): (&[(i16, i16, i16, i16)], u16) = match ch {
            ' ' => (&[], 280),
            ':' => (&[(110, 80, 190, 170), (110, 340, 190, 430)], 300),
            '.' => (&[(110, 0, 190, 90)], 300),
            '-' => (&[(80, 280, 320, 360)], 400),
            '%' => (
                &[
                    (60, 460, 180, 620),
                    (280, 40, 400, 200),
                    (120, 80, 340, 580),
                ],
                520,
            ),
            '0'..='9' => {
                let d = (ch as u8 - b'0') as i16;
                if ch == '1' {
                    return_glyph(
                        &mut glyphs,
                        encode_boxes(&[(140, 0, 240, 700), (80, 560, 180, 660)]),
                        380,
                        80,
                    );
                    continue;
                }
                let x_off = (d % 3) * 15;
                let boxes = vec![
                    (70, 0, 470, 110),
                    (70, 590, 470, 700),
                    (70, 0, 170, 700),
                    (370 - x_off, 0, 470 - x_off, 700),
                ];
                glyphs.push((encode_boxes(&boxes), 600, 70));
                continue;
            }
            c if c.is_ascii_uppercase() => {
                let n = (c as u8 - b'A') as i16;
                let mid_y = 260 + (n % 4) * 40;
                let boxes = vec![
                    (60, 0, 160, 700),
                    (420, 0, 520, 700),
                    (60, 600, 520, 700),
                    (60, mid_y, 520, mid_y + 90),
                ];
                glyphs.push((encode_boxes(&boxes), 580, 60));
                continue;
            }
            c if c.is_ascii_lowercase() => {
                let n = (c as u8 - b'a') as i16;
                let narrow = matches!(c, 'i' | 'l' | 't' | 'f' | 'r');
                let adv = if narrow { 300 } else { 480 };
                let right = adv as i16 - 60;
                let top = if matches!(c, 'b' | 'd' | 'f' | 'h' | 'k' | 'l' | 't') {
                    700
                } else {
                    520
                };
                let bar_y = 200 + (n % 3) * 60;
                let boxes = if narrow {
                    vec![(100, 0, 200, top)]
                } else {
                    vec![
                        (60, 0, 150, top),
                        (right - 90, 0, right, 520),
                        (60, 430, right, 520),
                        (60, bar_y, right, bar_y + 80),
                    ]
                };
                glyphs.push((encode_boxes(&boxes), adv, 60));
                continue;
            }
            _ => (&[(80, 100, 340, 580)], 440),
        };
        glyphs.push((encode_boxes(boxes), adv, 60));
    }

    // 96: '…'
    glyphs.push((
        encode_boxes(&[(70, 0, 160, 90), (230, 0, 320, 90), (390, 0, 480, 90)]),
        560,
        70,
    ));

    // 97..=106: tabular digits '0'..='9' (uniform advance 560)
    for d in 0..10i16 {
        let boxes = if d == 1 {
            vec![(230, 0, 330, 700), (160, 560, 260, 660)]
        } else {
            vec![
                (80, 0, 480, 110),
                (80, 590, 480, 700),
                (80, 0, 180, 700),
                (380, 0, 480, 700),
            ]
        };
        glyphs.push((encode_boxes(&boxes), 560, 80));
    }

    fn return_glyph(out: &mut Vec<(Vec<u8>, u16, i16)>, data: Vec<u8>, adv: u16, lsb: i16) {
        out.push((data, adv, lsb));
    }

    let num_glyphs = glyphs.len() as u16;
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    let mut hmtx = Vec::new();
    for (data, adv, lsb) in &glyphs {
        u32_be(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(data);
        u16_be(&mut hmtx, *adv);
        i16_be(&mut hmtx, *lsb);
    }
    u32_be(&mut loca, glyf.len() as u32);
    if glyf.is_empty() {
        glyf.resize(4, 0);
    }

    // cmap Format 4: seg 0 = 0x0020..=0x007E (delta = 1 - 0x20 = -31), seg 1 = 0x2026..=0x2026 (gid 96), seg 2 = 0xFFFF
    let mut cmap = Vec::new();
    u16_be(&mut cmap, 0);
    u16_be(&mut cmap, 1);
    u16_be(&mut cmap, 3);
    u16_be(&mut cmap, 1);
    u32_be(&mut cmap, 12);
    let segs: [(u16, u16, i16); 3] = [
        (0x0020, 0x007E, 1 - 0x0020),
        (0x2026, 0x2026, 96i16 - 0x2026i16),
        (0xFFFF, 0xFFFF, 1),
    ];
    let seg_count = segs.len() as u16;
    u16_be(&mut cmap, 4);
    u16_be(&mut cmap, 16 + seg_count * 8);
    u16_be(&mut cmap, 0);
    u16_be(&mut cmap, seg_count * 2);
    u16_be(&mut cmap, 4);
    u16_be(&mut cmap, 1);
    u16_be(&mut cmap, seg_count * 2 - 4);
    for &(_, end, _) in &segs {
        u16_be(&mut cmap, end);
    }
    u16_be(&mut cmap, 0);
    for &(start, _, _) in &segs {
        u16_be(&mut cmap, start);
    }
    for &(_, _, delta) in &segs {
        i16_be(&mut cmap, delta);
    }
    for _ in &segs {
        u16_be(&mut cmap, 0);
    }

    let mut head = Vec::new();
    u16_be(&mut head, 1);
    u16_be(&mut head, 0);
    u32_be(&mut head, 0x0001_0000);
    u32_be(&mut head, 0);
    u32_be(&mut head, 0x5F0F_3CF5);
    u16_be(&mut head, 0x0003);
    u16_be(&mut head, 1000);
    head.extend_from_slice(&[0; 16]);
    i16_be(&mut head, 0);
    i16_be(&mut head, 0);
    i16_be(&mut head, 600);
    i16_be(&mut head, 700);
    u16_be(&mut head, 0);
    u16_be(&mut head, 8);
    i16_be(&mut head, 2);
    i16_be(&mut head, 1);
    i16_be(&mut head, 0);

    let mut hhea = Vec::new();
    u16_be(&mut hhea, 1);
    u16_be(&mut hhea, 0);
    i16_be(&mut hhea, 800);
    i16_be(&mut hhea, -200);
    i16_be(&mut hhea, 0);
    u16_be(&mut hhea, 600);
    i16_be(&mut hhea, 0);
    i16_be(&mut hhea, 0);
    i16_be(&mut hhea, 600);
    i16_be(&mut hhea, 1);
    i16_be(&mut hhea, 0);
    i16_be(&mut hhea, 0);
    hhea.extend_from_slice(&[0; 8]);
    i16_be(&mut hhea, 0);
    u16_be(&mut hhea, num_glyphs);

    let mut maxp = Vec::new();
    u32_be(&mut maxp, 0x0001_0000);
    u16_be(&mut maxp, num_glyphs);
    u16_be(&mut maxp, 24);
    u16_be(&mut maxp, 6);
    maxp.resize(32, 0);

    // GSUB: map '0'..='9' (gid 17..=26) -> gid 97..=106 via SingleSubst Format2.
    let mut gsub = Vec::new();
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 10);
    u16_be(&mut gsub, 30);
    u16_be(&mut gsub, 44);
    u16_be(&mut gsub, 1);
    gsub.extend_from_slice(b"DFLT");
    u16_be(&mut gsub, 8);
    u16_be(&mut gsub, 4);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 0xFFFF);
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 1);
    gsub.extend_from_slice(b"tnum");
    u16_be(&mut gsub, 8);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 4);
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 0);
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 8);
    // SingleSubst Format2 for 10 digits:
    u16_be(&mut gsub, 2);
    u16_be(&mut gsub, 6 + 20); // coverageOffset
    u16_be(&mut gsub, 10);
    for g in 97u16..=106u16 {
        u16_be(&mut gsub, g);
    }
    // Coverage Format1: gid 17..=26 ('0'..='9')
    u16_be(&mut gsub, 1);
    u16_be(&mut gsub, 10);
    for g in 17u16..=26u16 {
        u16_be(&mut gsub, g);
    }

    let tables: [(&[u8; 4], Vec<u8>); 8] = [
        (b"GSUB", gsub),
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    let mut sfnt = Vec::new();
    u32_be(&mut sfnt, 0x0001_0000);
    u16_be(&mut sfnt, tables.len() as u16);
    u16_be(&mut sfnt, 128);
    u16_be(&mut sfnt, 3);
    u16_be(&mut sfnt, 0);
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(*tag);
        u32_be(&mut sfnt, 0);
        u32_be(&mut sfnt, offset as u32);
        u32_be(&mut sfnt, data.len() as u32);
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    sfnt
}
