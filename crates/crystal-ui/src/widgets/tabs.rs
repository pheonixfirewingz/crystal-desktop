//! Floating glass pill [`Tabs`] widget (`plan/apps.md`,
//! "Tab Management") and the [`TabSet`] model behind it.

use crate::a11y::{Role, Semantics};
use crate::event::{Breakpoint, Key, KeyEvent};
use crate::geom::{Insets, Radii};
use crate::icon::IconName;
use crate::layout::{Align, PanelBox, PressStyle, Row, Scroll};
use crate::text::{FontWeight, TextStyle};
use crate::theme::ColorToken;
use crate::tree::{Node, WidgetId};
use crate::widgets::{Icon, Label};

/// Logical height of the pill tab bar on desktop (`>= 640px`).
pub const PILL_BAR_HEIGHT_DESKTOP: f32 = 38.0;
/// Logical height of the pill tab bar on compact/phone viewports (`< 640px`).
pub const PILL_BAR_HEIGHT_COMPACT: f32 = 44.0;

/// Visual variant for [`Tabs`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TabStyle {
    /// Floating glass pills (`plan/apps.md`).
    #[default]
    Pill,
    Attached,
}

/// One tab entry passed to [`Tabs`].
#[derive(Clone, Debug)]
pub struct TabItem<Msg> {
    pub id: WidgetId,
    pub label: String,
    pub icon: Option<IconName>,
    pub on_select: Msg,
    pub on_close: Option<Msg>,
    pub on_hover: Option<(Msg, Msg)>,
}

impl<Msg> TabItem<Msg> {
    pub fn new(id: impl Into<WidgetId>, label: impl Into<String>, on_select: Msg) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            on_select,
            on_close: None,
            on_hover: None,
        }
    }

    pub fn with_icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn on_close(mut self, msg: Msg) -> Self {
        self.on_close = Some(msg);
        self
    }

    pub fn on_hover(mut self, enter: Msg, leave: Msg) -> Self {
        self.on_hover = Some((enter, leave));
        self
    }
}

/// Tab strip widget (`TabStyle::Pill` floating glass pills or `TabStyle::Attached`
/// browser-like attached tabs).
#[derive(Clone, Debug)]
pub struct Tabs<Msg> {
    pub style: TabStyle,
    pub items: Vec<TabItem<Msg>>,
    pub active: usize,
    pub hovered: Option<usize>,
    pub drop_target: Option<usize>,
    pub hide_single: bool,
    pub on_new: Option<Msg>,
}

impl<Msg: Clone> Tabs<Msg> {
    /// Height of the floating pill tab bar when visible for `breakpoint`,
    /// growing with the text size.
    pub fn bar_height(breakpoint: Breakpoint) -> f32 {
        crate::text::control_scale()
            * if breakpoint.is_compact() {
                PILL_BAR_HEIGHT_COMPACT
            } else {
                PILL_BAR_HEIGHT_DESKTOP
            }
    }

    /// Creates a floating glass pill tab strip (`hide_single` defaults to `true`).
    pub fn pills(items: Vec<TabItem<Msg>>, active: usize) -> Self {
        Self {
            style: TabStyle::Pill,
            items,
            active,
            hovered: None,
            drop_target: None,
            hide_single: true,
            on_new: None,
        }
    }

    /// Creates an attached tab strip for a toolbar below a window titlebar.
    pub fn attached(items: Vec<TabItem<Msg>>, active: usize) -> Self {
        Self {
            style: TabStyle::Attached,
            ..Self::pills(items, active)
        }
    }

    /// Index of the currently hovered tab (reveals its close `'X'` button).
    pub fn hovered(mut self, hovered: Option<usize>) -> Self {
        self.hovered = hovered;
        self
    }

    /// Index of the tab currently highlighted as a drag-and-drop target.
    pub fn drop_target(mut self, drop_target: Option<usize>) -> Self {
        self.drop_target = drop_target;
        self
    }

    /// Whether to hide the entire tab bar when at most one tab exists.
    pub fn hide_single(mut self, hide_single: bool) -> Self {
        self.hide_single = hide_single;
        self
    }

    /// Optional `'+'` pill button shown after the tabs when the bar is visible.
    pub fn on_new(mut self, on_new: Msg) -> Self {
        self.on_new = Some(on_new);
        self
    }

    /// Builds the tab bar node, returning `None` when hidden (`hide_single` and
    /// `items.len() <= 1`).
    pub fn build(self, breakpoint: Breakpoint) -> Option<Node<Msg>> {
        if self.hide_single && self.items.len() <= 1 {
            return None;
        }
        let compact = breakpoint.is_compact();
        let attached = self.style == TabStyle::Attached;
        let bar_h = Self::bar_height(breakpoint);
        // Pills and close buttons grow with the text (icons do on their own).
        let grow = crate::text::control_scale();
        let pill_h = grow
            * if compact {
                34.0
            } else if attached {
                30.0
            } else {
                28.0
            };
        let close_sz = if compact { 24.0 } else { 18.0 } * grow;
        let pad = if attached {
            Insets::new(4.0, 8.0, 0.0, 8.0)
        } else if compact {
            Insets::new(5.0, 8.0, 5.0, 8.0)
        } else {
            Insets::new(6.0, 8.0, 4.0, 8.0)
        };
        let label_style = if compact {
            TextStyle::body()
        } else {
            TextStyle::small()
        };

        let mut pills = Vec::with_capacity(self.items.len() + usize::from(self.on_new.is_some()));
        for (idx, item) in self.items.into_iter().enumerate() {
            let is_active = idx == self.active;
            let is_hovered = self.hovered == Some(idx);
            let show_close = item.on_close.is_some() && (attached || is_active || is_hovered);

            let mut row_children = Vec::new();
            if let Some(icon) = item.icon {
                row_children.push(Node::icon(
                    Icon::new(icon)
                        .with_size(12.0)
                        .with_box_size(14.0)
                        .with_color(if is_active {
                            ColorToken::Text
                        } else {
                            ColorToken::Text2
                        }),
                ));
            }
            let mut label_node = Node::label(
                Label::new(item.label)
                    .with_style(
                        label_style
                            .with_weight(if is_active {
                                FontWeight::Medium
                            } else {
                                FontWeight::Regular
                            })
                            .with_ellipsis(true),
                    )
                    .with_color(if is_active {
                        ColorToken::Text
                    } else {
                        ColorToken::Text2
                    }),
            );
            label_node.layout.max_width = Some(super::settings::content_width(180.0));
            row_children.push(label_node);

            if let Some(close_msg) = item.on_close.clone() {
                if show_close {
                    let close_btn = Node::panel_box(
                        PanelBox::new(Node::icon(
                            Icon::new(IconName::Xmark)
                                .with_size(10.0)
                                .with_box_size(close_sz / grow)
                                .with_color(if is_active {
                                    ColorToken::Text
                                } else {
                                    ColorToken::Text2
                                }),
                        ))
                        .pressable(PressStyle::Hover)
                        .with_radii(Radii::uniform(close_sz * 0.5)),
                    )
                    .width_px(close_sz)
                    .height_px(close_sz)
                    .key(WidgetId::structural(item.id, 99, 0x7a01))
                    .on_click(close_msg.clone())
                    .on_middle(close_msg)
                    .semantics(Semantics::role(Role::Button).with_label("Close tab"));
                    row_children.push(close_btn);
                } else {
                    // Reserve close-button width so hovering never resizes pills.
                    row_children.push(Node::row(Vec::new()).width_px(close_sz).height_px(close_sz));
                }
            }

            let pill_pad = Insets::new(
                0.0,
                if item.on_close.is_some() { 5.0 } else { 12.0 },
                0.0,
                12.0,
            );
            let is_drop_target = self.drop_target == Some(idx);
            let panel = PanelBox::new(
                Row::new(row_children)
                    .with_gap(6.0)
                    .with_align(Align::Center)
                    .node(),
            )
            .pressable(if attached {
                PressStyle::Hover
            } else {
                PressStyle::GlassPill
            })
            .selected(is_active)
            .with_radii(if attached {
                Radii::new(8.0, 8.0, 0.0, 0.0)
            } else {
                Radii::uniform(pill_h * 0.5)
            })
            .with_padding(pill_pad);
            let panel = if attached {
                let p = panel.with_background(if is_active {
                    ColorToken::WindowPage
                } else {
                    ColorToken::Hover
                });
                if is_drop_target {
                    p.with_border(ColorToken::Accent)
                } else {
                    p
                }
            } else if is_drop_target {
                panel.with_border(ColorToken::Accent)
            } else {
                panel
            };
            let mut pill = Node::panel_box(panel)
                .height_px(pill_h)
                .key(item.id)
                .on_click(item.on_select)
                .semantics(Semantics::role(Role::Tab));
            if let Some(close_msg) = item.on_close {
                pill = pill.on_middle(close_msg);
            }
            if let Some((enter, leave)) = item.on_hover {
                pill = pill.on_hover(enter, leave);
            }
            pills.push(pill);
        }

        if let Some(new_msg) = self.on_new {
            let add_pill =
                Node::panel_box(
                    PanelBox::new(Node::icon(
                        Icon::new(IconName::Plus)
                            .with_size(12.0)
                            .with_box_size(pill_h)
                            .with_color(ColorToken::Text2),
                    ))
                    .pressable(if attached {
                        PressStyle::Hover
                    } else {
                        PressStyle::GlassPill
                    })
                    .with_radii(Radii::uniform(if attached { 8.0 } else { pill_h * 0.5 })),
                )
                .width_px(pill_h)
                .height_px(pill_h)
                .key("tabs_new")
                .on_click(new_msg)
                .semantics(Semantics::role(Role::Button).with_label("New tab"));
            pills.push(add_pill);
        }

        let row = Row::new(pills)
            .with_gap(6.0)
            .with_padding(pad)
            .with_align(if attached { Align::End } else { Align::Center })
            .node();
        Some(
            Node::scroll(Scroll::horizontal(row))
                .fill_width()
                .height_px(bar_h)
                .key("tabs_bar")
                .semantics(Semantics::role(Role::TabList)),
        )
    }
}

/// The open tabs behind a [`Tabs`] strip: at least one and at most
/// `limit` tabs, the active one, and the hovered one.
///
/// It derefs to a slice, so apps index and change tabs in place but only
/// [`Self::open`] and [`Self::close`] change how many there are. Those
/// keep the active index on the same tab, or on its neighbour once it is
/// closed, and drop the hover, whose index may now name another tab.
#[derive(Clone, Debug)]
pub struct TabSet<T> {
    tabs: Vec<T>,
    active: usize,
    hovered: Option<usize>,
    limit: usize,
}

impl<T> TabSet<T> {
    /// One tab, the active one. `limit` is at least 1.
    pub fn new(first: T, limit: usize) -> Self {
        let limit = limit.max(1);
        let mut tabs = Vec::with_capacity(limit.min(8));
        tabs.push(first);
        Self {
            tabs,
            active: 0,
            hovered: None,
            limit,
        }
    }

    /// Restored tabs, past `limit` dropped, with `active` clamped to them.
    /// `None` when there are none.
    pub fn from_vec(mut tabs: Vec<T>, active: usize, limit: usize) -> Option<Self> {
        let limit = limit.max(1);
        tabs.truncate(limit);
        let last = tabs.len().checked_sub(1)?;
        Some(Self {
            tabs,
            active: active.min(last),
            hovered: None,
            limit,
        })
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn current(&self) -> &T {
        &self.tabs[self.active]
    }

    pub fn current_mut(&mut self) -> &mut T {
        &mut self.tabs[self.active]
    }

    /// The tab under the pointer, which shows its close button.
    pub fn hovered(&self) -> Option<usize> {
        self.hovered
    }

    pub fn is_full(&self) -> bool {
        self.tabs.len() >= self.limit
    }

    /// Adds `tab` after the others and selects it, or hands it back when
    /// the set is full.
    pub fn open(&mut self, tab: T) -> Result<usize, T> {
        if self.is_full() {
            return Err(tab);
        }
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.hovered = None;
        Ok(self.active)
    }

    /// Selects tab `index`. False when it is already active or not a tab.
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() || index == self.active {
            return false;
        }
        self.active = index;
        true
    }

    /// Removes tab `index`. The last tab stays: closing it is the app's
    /// choice (quit, or put a fresh tab in its place).
    pub fn close(&mut self, index: usize) -> Option<T> {
        if index >= self.tabs.len() || self.tabs.len() == 1 {
            return None;
        }
        let removed = self.tabs.remove(index);
        if index < self.active || self.active == self.tabs.len() {
            self.active -= 1;
        }
        self.hovered = None;
        Some(removed)
    }

    /// Records the tab under the pointer. True when that changed.
    pub fn set_hovered(&mut self, hovered: Option<usize>) -> bool {
        let hovered = hovered.filter(|&index| index < self.tabs.len());
        if self.hovered == hovered {
            return false;
        }
        self.hovered = hovered;
        true
    }

    /// The tab after (or before) the active one, wrapping around.
    pub fn neighbour(&self, forward: bool) -> usize {
        let len = self.tabs.len();
        if forward {
            (self.active + 1) % len
        } else {
            (self.active + len - 1) % len
        }
    }

    /// The tab a tab-switching shortcut moves to: Ctrl+Tab and
    /// Ctrl+PageDown the next, Ctrl+Shift+Tab and Ctrl+PageUp the
    /// previous, wrapping around. `None` for any other key. With one tab
    /// it is the active tab, so the shortcut is still taken.
    pub fn switch_key(&self, key: &KeyEvent) -> Option<usize> {
        let mods = key.modifiers;
        if !key.pressed || !mods.ctrl || mods.alt || mods.super_key {
            return None;
        }
        let forward = match key.key {
            Key::Tab => !mods.shift,
            Key::PageDown if !mods.shift => true,
            Key::PageUp if !mods.shift => false,
            _ => return None,
        };
        Some(self.neighbour(forward))
    }
}

impl<T> std::ops::Deref for TabSet<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.tabs
    }
}

impl<T> std::ops::DerefMut for TabSet<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.tabs
    }
}

impl<'a, T> IntoIterator for &'a TabSet<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.tabs.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut TabSet<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.tabs.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HeadlessSurface;
    use crate::event::PointerButton;
    use crate::geom::{Point, Scale};
    use crystal_renderer::{SoftwareFont, Tokens};

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Msg {
        Select(usize),
        Close(usize),
        Hover(Option<usize>),
        New,
    }

    fn minimal_ttf() -> Vec<u8> {
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12];
        let u16_be = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_be_bytes());
        let i16_be = |b: &mut Vec<u8>, v: i16| b.extend_from_slice(&v.to_be_bytes());
        let u32_be = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_be_bytes());
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 32);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x007A);
        u16_be(&mut cmap, 0xFFFF);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        i16_be(&mut cmap, -31);
        i16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0);

        let mut head = vec![
            0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x5F, 0x0F, 0x3C, 0xF5, 0, 3,
        ];
        u16_be(&mut head, 1000);
        head.resize(54, 0);
        head[51] = 1;

        let mut hhea = vec![0, 1, 0, 0];
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        hhea.resize(34, 0);
        u16_be(&mut hhea, 2);

        let mut hmtx = Vec::new();
        u16_be(&mut hmtx, 500);
        i16_be(&mut hmtx, 0);
        u16_be(&mut hmtx, 450);
        i16_be(&mut hmtx, 0);

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 2);
        maxp.resize(32, 0);

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", vec![0; 4]),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", vec![0; 12]),
            (b"maxp", maxp),
        ];
        let mut out = Vec::new();
        u32_be(&mut out, 0x0001_0000);
        u16_be(&mut out, tables.len() as u16);
        u16_be(&mut out, 64);
        u16_be(&mut out, 2);
        u16_be(&mut out, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            u32_be(&mut out, 0);
            u32_be(&mut out, offset as u32);
            u32_be(&mut out, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    fn make_items(count: usize) -> Vec<TabItem<Msg>> {
        (0..count)
            .map(|i| {
                TabItem::new(format!("tab_{i}"), format!("Tab {}", i + 1), Msg::Select(i))
                    .on_close(Msg::Close(i))
                    .on_hover(Msg::Hover(Some(i)), Msg::Hover(None))
            })
            .collect()
    }

    #[test]
    fn pill_tabs_render_active_ring_hover_close_and_middle_click() {
        assert!(
            Tabs::pills(make_items(1), 0)
                .build(Breakpoint::Desktop)
                .is_none()
        );
        assert!(
            Tabs::pills(make_items(1), 0)
                .build(Breakpoint::Compact)
                .is_none()
        );
        assert!(
            Tabs::pills(make_items(1), 0)
                .hide_single(false)
                .build(Breakpoint::Desktop)
                .is_some()
        );
        assert!(
            Tabs::pills(make_items(2), 0)
                .build(Breakpoint::Desktop)
                .is_some()
        );

        for (width, luma) in [(720, 0.84), (390, 0.12)] {
            let font = SoftwareFont::from_bytes(minimal_ttf()).unwrap();
            let mut s: HeadlessSurface<Msg> = HeadlessSurface::new(width, 60, Scale::ONE, font);
            let tokens = Tokens::derive(luma, None, None, true);
            s.set_tokens(tokens);
            s.set_clear_color(Some(tokens.window));
            let bp = s.surface.breakpoint();

            let tree_node = Tabs::pills(make_items(2), 0)
                .on_new(Msg::New)
                .build(bp)
                .unwrap();
            s.render_node(tree_node);

            // Active tab (0) has close button, inactive tab (1) does not.
            let close_0 = WidgetId::structural(WidgetId::from_str("tab_0"), 99, 0x7a01);
            let close_1 = WidgetId::structural(WidgetId::from_str("tab_1"), 99, 0x7a01);
            assert!(s.surface.tree.contains(close_0));
            assert!(!s.surface.tree.contains(close_1));

            // Active pill carries accent ring pixels; inactive pill does not.
            let r0 = s.surface.tree.rect_of(WidgetId::from_str("tab_0")).unwrap();
            let r1 = s.surface.tree.rect_of(WidgetId::from_str("tab_1")).unwrap();
            let has_accent = |rect: crate::geom::Rect| {
                let y = rect.y as usize;
                let x0 = (rect.x + rect.width * 0.5) as usize;
                let px = s.pixels()[y * width as usize + x0];
                px == tokens.accent
            };
            assert!(has_accent(r0));
            assert!(!has_accent(r1));

            // Hovering inactive tab reveals its close button when state updates.
            let hover_msgs = s.pointer_move(r1.center().x, r1.center().y);
            assert_eq!(hover_msgs, vec![Msg::Hover(Some(1))]);
            let tree_hovered = Tabs::pills(make_items(2), 0)
                .hovered(Some(1))
                .on_new(Msg::New)
                .build(bp)
                .unwrap();
            s.render_node(tree_hovered);
            assert!(s.surface.tree.contains(close_1));

            // Middle-click anywhere on pill 1 (both body and its close button) closes tab 1.
            let c1 = s.surface.tree.rect_of(close_1).unwrap();
            s.pointer_move(c1.center().x, c1.center().y);
            s.pointer_button(PointerButton::Middle, true);
            assert_eq!(
                s.pointer_button(PointerButton::Middle, false),
                vec![Msg::Close(1)]
            );
            s.pointer_move(r1.x + 12.0, r1.center().y);
            s.pointer_button(PointerButton::Middle, true);
            assert_eq!(
                s.pointer_button(PointerButton::Middle, false),
                vec![Msg::Close(1)]
            );

            // '+' pill triggers New.
            let new_rect = s
                .surface
                .tree
                .rect_of(WidgetId::from_str("tabs_new"))
                .unwrap();
            s.pointer_move(new_rect.center().x, new_rect.center().y);
            s.pointer_button(PointerButton::Left, true);
            assert_eq!(s.pointer_button(PointerButton::Left, false), vec![Msg::New]);
            let _ = Point::ZERO;
        }
    }

    #[test]
    fn tab_set_keeps_the_active_tab_through_open_close_and_switch_keys() {
        use crate::event::Modifiers;
        let mut set = TabSet::new('a', 3);
        assert_eq!(set.open('b'), Ok(1));
        assert_eq!(set.open('c'), Ok(2));
        assert!(set.is_full());
        assert_eq!(set.open('d'), Err('d'));
        assert_eq!((set.active(), *set.current()), (2, 'c'));

        // Closing a tab before the active one keeps the same tab active.
        assert!(set.select(1));
        assert!(!set.select(1));
        assert!(!set.select(9));
        assert!(set.set_hovered(Some(2)));
        assert!(!set.set_hovered(Some(2)));
        assert_eq!(set.close(0), Some('a'));
        assert_eq!(
            (set.active(), *set.current(), set.hovered()),
            (0, 'b', None)
        );
        // Closing the active last tab moves to its left neighbour.
        set.select(1);
        assert_eq!(set.close(1), Some('c'));
        assert_eq!((set.active(), *set.current()), (0, 'b'));
        // The last tab stays.
        assert_eq!(set.close(0), None);
        assert_eq!(&*set, &['b']);

        let key = |code, ctrl, shift| {
            KeyEvent::new(
                code,
                true,
                Modifiers {
                    ctrl,
                    shift,
                    ..Modifiers::default()
                },
            )
        };
        const TAB: u32 = 15;
        const PAGE_UP: u32 = 104;
        const PAGE_DOWN: u32 = 109;
        assert_eq!(set.switch_key(&key(TAB, true, false)), Some(0));
        set.open('x').unwrap();
        set.open('y').unwrap();
        set.select(0);
        assert_eq!(set.switch_key(&key(TAB, true, false)), Some(1));
        assert_eq!(set.switch_key(&key(PAGE_DOWN, true, false)), Some(1));
        assert_eq!(set.switch_key(&key(TAB, true, true)), Some(2));
        assert_eq!(set.switch_key(&key(PAGE_UP, true, false)), Some(2));
        assert_eq!(set.switch_key(&key(TAB, false, false)), None);
        assert_eq!(set.switch_key(&key(PAGE_UP, true, true)), None);

        let restored = TabSet::from_vec(vec![1, 2, 3, 4], 7, 3).unwrap();
        assert_eq!((restored.len(), restored.active()), (3, 2));
        assert!(TabSet::<u8>::from_vec(Vec::new(), 0, 3).is_none());
    }

    #[test]
    fn a_drop_finds_the_tab_under_it_by_its_key() {
        let font = SoftwareFont::from_bytes(minimal_ttf()).unwrap();
        let mut s: HeadlessSurface<Msg> = HeadlessSurface::new(720, 60, Scale::ONE, font);
        let bp = s.surface.breakpoint();
        s.render_node(Tabs::pills(make_items(2), 0).build(bp).unwrap());
        let tab_0 = WidgetId::from_str("tab_0");
        let tab_1 = WidgetId::from_str("tab_1");
        let r1 = s.surface.tree.rect_of(tab_1).unwrap();
        let path = s
            .surface
            .tree
            .path_at(Point::new(r1.x + 2.0, r1.y + r1.height * 0.5));
        assert!(path.contains(&tab_1) && !path.contains(&tab_0));
        // The close button is inside its tab: innermost first.
        let close_0 = WidgetId::structural(tab_0, 99, 0x7a01);
        let rc = s.surface.tree.rect_of(close_0).unwrap();
        let path = s
            .surface
            .tree
            .path_at(Point::new(rc.x + rc.width * 0.5, rc.y + rc.height * 0.5));
        let at = |id| path.iter().position(|&p| p == id).unwrap();
        assert!(at(close_0) < at(tab_0));
        assert!(s.surface.tree.path_at(Point::new(-5.0, -5.0)).is_empty());
    }
}
