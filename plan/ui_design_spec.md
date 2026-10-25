# Crystal Desktop — UI/UX Design Specification

## Design Language: Glassmorphism + Deep Space

> Frosted glass panels floating over a deep space backdrop.
> Crystal-clear, cold, premium. Inspired by the name itself.

---

## Color System

### Dark Mode Palette (Default)

```
Background layers:
  Base:       #0a0b0f   ← near-black, deep space
  Surface:    #12141f   ← midnight blue-black
  Surface+1:  #1a1d2e   ← slightly lighter panels
  Surface+2:  #222540   ← elevated cards, dropdowns

Glass overlays (applied on top of background via alpha):
  Glass:      rgba(255, 255, 255, 0.06)   ← frosted panel fill
  Glass-md:   rgba(255, 255, 255, 0.10)   ← hover state
  Glass-hi:   rgba(255, 255, 255, 0.15)   ← active/selected

Glass border (inner highlight):
  Border:     rgba(255, 255, 255, 0.15)   ← top+left edges only (1px)
  Border-dim: rgba(255, 255, 255, 0.07)   ← other edges / unfocused

Accent (primary):
  Cyan:       #00d4ff   ← primary accent
  Cyan-dim:   #0099bb   ← pressed state
  Cyan-glow:  rgba(0, 212, 255, 0.25)   ← glow/shadow color

Text:
  Primary:    #e8eaf0   ← main text
  Secondary:  #9ba3b5   ← labels, placeholders
  Disabled:   #4d5568   ← inactive elements
  On-accent:  #0a0b0f   ← text on cyan button fills

Semantic:
  Success:    #00e676   ← green
  Warning:    #ffab00   ← amber
  Error:      #ff5252   ← red
  Info:       #00d4ff   ← same as accent

Shadow:
  Shadow:     rgba(0, 0, 0, 0.50)   ← universal drop shadow
```

### Light Mode Palette

```
Background layers:
  Base:       #f0f4ff   ← pale blue-white
  Surface:    #ffffff   ← clean white panels
  Surface+1:  #e8eef8   ← inset areas
  Surface+2:  #dde5f5   ← elevated cards

Glass overlays:
  Glass:      rgba(255, 255, 255, 0.70)
  Glass-md:   rgba(255, 255, 255, 0.85)
  Glass-hi:   rgba(255, 255, 255, 0.95)

Glass border:
  Border:     rgba(0, 0, 0, 0.10)
  Border-dim: rgba(0, 0, 0, 0.05)

Accent: same cyan (#00d4ff) — works on light too

Text:
  Primary:    #1a1d2e
  Secondary:  #4d5568
  Disabled:   #9ba3b5
  On-accent:  #0a0b0f
```

---

## Blur System

Blur intensity is **configurable** as a scale factor in `config.json`:

```json
"blur": {
  "enabled": true,
  "scale": 1.0
}
```

| Scale | Blur Radius (Gaussian σ) | Feel |
|---|---|---|
| 0.0 | 0px | Disabled (flat) |
| 0.5 | 6px | Subtle hint |
| 1.0 | 12px | **Default — moderate** |
| 1.5 | 18px | Heavy frosted glass |
| 2.0 | 24px | Maximum immersion |

The compositor's render pass samples the background framebuffer before drawing each glass surface, applies the Gaussian blur to that region, then composites the glass overlay on top.

---

## Typography

**Font**: JetBrains Mono (FreeType2, loaded from user config path)

Default font path in config:
```json
"font": "/usr/share/fonts/JetBrainsMonoNerdFont-Regular.ttf",
"font_scale": 1.0
```

**Type Scale** (multiplied by `font_scale`):

| Token | Base Size | Use |
|---|---|---|
| `text-xs` | 11px | Captions, tooltips |
| `text-sm` | 12px | Labels, badges |
| `text-base` | 13px | Body text, buttons |
| `text-md` | 15px | Panel titles, section headers |
| `text-lg` | 18px | Dialog titles |
| `text-xl` | 22px | Large display text |

Font weight: 400 Regular for body, 500 Medium for titles, 700 Bold for emphasis.

---

## Spacing System

4px base grid. All layout values are multiples:

| Token | Value | Use |
|---|---|---|
| `space-1` | 4px | Inline padding, icon gaps |
| `space-2` | 8px | Button padding, list item gaps |
| `space-3` | 12px | Card inner padding (small) |
| `space-4` | 16px | Card inner padding (default) |
| `space-6` | 24px | Section spacing |
| `space-8` | 32px | Large gaps |
| `space-12` | 48px | Panel padding |
| `space-16` | 64px | Page-level spacing |

---

## Corner Radii

| Token | Value | Applied to |
|---|---|---|
| `radius-sm` | 4px | Inputs, tags, small chips |
| `radius-md` | 8px | Buttons |
| `radius-lg` | 12px | **Windows, panels, dialogs** |
| `radius-xl` | 16px | Launcher overlay, notifications |
| `radius-full` | 9999px | Pill shapes (dock, badges) |

---

## Shadow System

Single universal shadow level for all floating surfaces:

```
box-shadow: 0 8px 32px rgba(0, 0, 0, 0.50)
```

Focused windows additionally get an accent glow:
```
glow: 0 0 0 2px #00d4ff, 0 0 24px rgba(0, 212, 255, 0.25)
```

---

## Animations

Animations are **configurable** in `config.json`:

```json
"animations": {
  "enabled": true,
  "speed_scale": 1.0
}
```

At `speed_scale: 1.0`:

| Action | Duration | Easing |
|---|---|---|
| Button hover | 100ms | ease-out |
| Button press | 80ms | ease-in |
| Window open | 220ms | cubic-bezier(0.34, 1.56, 0.64, 1) — spring |
| Window close | 160ms | ease-in |
| Workspace switch | 280ms | ease-in-out |
| Notification in | 300ms | spring |
| Notification out | 200ms | ease-in |
| Focus ring appear | 120ms | ease-out |
| Panel hover | 100ms | ease-out |

When `enabled: false`, all transitions are instant (0ms). `speed_scale` multiplies all durations.

### Window Open/Close

- **Open**: scale from 95% → 100%, opacity 0 → 1. Origin: center of window.
- **Close**: scale from 100% → 93%, opacity 1 → 0.

---

## Widget Specifications

### Button

```
Variants:
  Primary:   glass fill (Glass) + cyan border (1px) + cyan label
  Secondary: glass fill (Glass) + border (Border) + primary text
  Ghost:     transparent + border on hover only
  Danger:    glass fill + red border + red label

Geometry:
  Height:    32px (default), 24px (compact), 40px (large)
  Padding:   8px 16px horizontal
  Radius:    8px (radius-md)
  Border:    1px

States:
  Rest:      Glass fill + Border (rgba white 0.15)
  Hover:     Glass-md fill + scale(1.03) + accent glow shadow + brightness +10%
  Active:    Glass-hi fill + scale(0.98) + instant
  Disabled:  opacity 0.35, no interaction
  Focus:     2px cyan outline + glow ring
```

### Text Input

```
Geometry:
  Height:    36px
  Padding:   8px 12px
  Radius:    4px (radius-sm)
  Border:    1px rgba(255,255,255,0.15)
  Background: rgba(0,0,0,0.3)

States:
  Rest:      dark bg + dim border
  Focus:     2px cyan border + rgba(0,212,255,0.15) glow
  Error:     2px red border + rgba(255,82,82,0.15) glow
  Disabled:  opacity 0.35

Text:
  Color: Primary (#e8eaf0)
  Placeholder: Secondary (#9ba3b5)
  Cursor: 1px cyan blinking (500ms on/off cycle)
  Selection: rgba(0,212,255,0.3) highlight
```

### Scrollbar

```
Track: transparent (4px wide, appears on scroll)
Thumb: rgba(255,255,255,0.25) — 4px wide
Thumb hover: rgba(255,255,255,0.40) — expands to 8px
Thumb radius: radius-full (pill shape)
Fade out: 1.5s after last scroll event
```

### List / Menu Item

```
Height: 36px (default), 28px (compact)
Padding: 8px 12px
Rest: transparent background
Hover: Glass-md (rgba white 0.10) + accent dot (4px circle, left edge, color: cyan)
Selected: Glass-hi + accent dot + accent-colored text
Keyboard nav: same as hover state
Separator: 1px rgba(255,255,255,0.08) horizontal line
```

### Context Menu

```
Container: glass panel (Glass fill + Border + radius-lg + shadow)
Min width: 200px
Padding: 4px (vertical around items)
Items: List item spec above
```

---

## Server-Side Window Decorations

### Title Bar

```
Height:     28px
Background: Glass fill (rgba white 0.06) — slightly more opaque than window body
Border-bottom: 1px rgba(255,255,255,0.08)
Blur region: same as window blur

Layout (left to right):
  [8px gap] [16px app icon] [6px gap] [window title text-sm] [flex grow] [control buttons] [8px gap]

Window title:
  Font: text-sm (12px), color: Secondary (#9ba3b5)
  Active window: color: Primary (#e8eaf0)

Draggable: full title bar except control button hit zones
```

### Window Control Buttons

```
Style: Text symbols only — no background at rest
Symbols: – (U+2013 en dash), □ (U+25A1 white square), × (U+00D7 multiplication sign)
Font size: 12px, JetBrains Mono
Spacing: 16px between each symbol
Padding: 4px (hit zone extends to full title bar height)

Colors at rest: Secondary (#9ba3b5)
Minimize hover: #ffab00 (warning amber)
Maximize hover: #00e676 (success green)  
Close hover:    #ff5252 (error red)

Transition: color change 80ms ease-out
```

### Focus State

```
Focused window:   2px solid #00d4ff border + 0 0 24px rgba(0,212,255,0.25) glow
Unfocused window: border: rgba(255,255,255,0.07), no glow, title text: Disabled color
```

---

## Shell (crystal-shell)

### Panel

```
Position: Bottom edge, full width
Height: 48px
Background: Full-width unified glass panel (Glass-md + blur)
Border-top: 1px border
Shadow: 0 -4px 24px rgba(0,0,0,0.3)

Layout:
  Left area: [Workspace Indicator — horizontal dots]
  Center area: [Launcher button] [App icons...]
  Right area: [Tray status icons] [Clock]

Dock / App Icons:
  Size: 36x36px
  Spacing: 4px
  Background at rest: Transparent
  Hover: Glass-hi background + scale(1.1) + translateY(-2px)
  Open indicator: 6px wide, 3px high grey pill below icon
  Active indicator: 16px wide, 3px high cyan pill below icon + cyan glow
```



### App Launcher (Super key)

```
Trigger: Super key or click launcher button
Style: Full-screen frosted glass overlay (blur everything behind)
Background: rgba(10, 11, 15, 0.85) + backdrop blur (heavy — scale * 1.5)

Layout:
  Top: Search bar (full-width, glass input, radius-xl) — auto-focused
  Below: Grid of app icons
  Bottom: Recent/pinned app section

Grid:
  Icon size: 64px (squircle masked, 22px radius)
  Grid cell: 88px × 88px
  Label: text-xs below icon, Secondary color
  Hover: glass highlight + scale(1.08) + glow

Animation:
  Open: fade + scale from 97% in 220ms
  Close: fade + scale to 97% in 160ms
  Icon entrance: stagger 20ms per icon, slide up 8px + fade
```

### Notifications

```
Position: Top-center, 8px below top edge
Style: Full-width glass pill — width: min(480px, screen-width - 32px)
Background: Glass-md + blur + border + radius-xl
Shadow: universal shadow + subtle accent glow

Content:
  [16px gap] [App icon 24px] [12px gap] [Title text-sm bold] [flex] [timestamp text-xs secondary]
  Second line: [offset to icon] [Body text text-sm secondary]

Behavior:
  Slide in: from y=-100% → y=0 over 300ms (spring easing)
  Auto-dismiss: after 4 seconds (progress indicator — thin cyan bar at bottom)
  Swipe up: dismiss with velocity tracking
  Click: open associated app
  Stack: multiple notifications stack vertically with 8px gap
```

---

## Wallpaper

```
Config schema:
{
  "wallpaper": {
    "mode": "static" | "schedule" | "url",
    "path": "/path/to/image.jpg",
    "schedule": [
      { "month": 1, "path": "/wallpapers/january.jpg" },
      { "month": 6, "path": "/wallpapers/summer.jpg" }
    ],
    "url": "https://source.unsplash.com/random/1920x1080",
    "url_refresh": "first_boot" | "daily" | "weekly"
  }
}
```

Wallpaper is rendered as the bottom-most compositor layer before any glass surfaces.
The compositor reads the image, uploads to a VkImage, and draws it scaled-to-fill.

---

## Desktop

```
Right-click on empty desktop: glass context menu appears at cursor position
Items:
  • Change Wallpaper   → opens wallpaper picker dialog
  • Open Launcher      → same as Super key
  • Settings           → opens system settings app
```

---

## Design Token Summary (Zig constants in theme.zig)

```zig
pub const dark = Theme{
    // Backgrounds
    .base          = color(0x0a0b0f),
    .surface       = color(0x12141f),
    .surface_1     = color(0x1a1d2e),
    .surface_2     = color(0x222540),

    // Glass
    .glass         = rgba(255, 255, 255, 0.06),
    .glass_md      = rgba(255, 255, 255, 0.10),
    .glass_hi      = rgba(255, 255, 255, 0.15),
    .border        = rgba(255, 255, 255, 0.15),
    .border_dim    = rgba(255, 255, 255, 0.07),

    // Accent
    .accent        = color(0x00d4ff),
    .accent_dim    = color(0x0099bb),
    .accent_glow   = rgba(0, 212, 255, 0.25),

    // Text
    .text_primary   = color(0xe8eaf0),
    .text_secondary = color(0x9ba3b5),
    .text_disabled  = color(0x4d5568),
    .text_on_accent = color(0x0a0b0f),

    // Semantic
    .success       = color(0x00e676),
    .warning       = color(0xffab00),
    .error         = color(0xff5252),

    // Shadow
    .shadow        = rgba(0, 0, 0, 0.50),
};
```
