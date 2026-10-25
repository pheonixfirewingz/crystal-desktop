# Crystal Desktop — Final Implementation Plan

A complete Linux desktop environment built from scratch in **Zig 0.16.0**.

> [!CAUTION]
> **MANDATORY DIRECTIVE FOR ALL LLM AGENTS**: 
> You MUST strictly adhere to the UI/UX specifications defined in the `plan/` directory (`ui_design_spec.md`, `lattice_design_spec.md`, `settings_design_spec.md`, `tray_widgets_design_spec.md`) and visually match the behavior of the `web-demo`. Do NOT hallucinate UI designs, padding, colors, or behaviors. Always read the corresponding spec before implementing any frontend component.

---

## ✅ All Design Decisions Resolved

| Decision | Choice |
|---|---|
| Language | Zig 0.16.0 (pinned) |
| Compositor framework | **From scratch** — Wayland wire protocol in Zig |
| Rendering (compositor) | **Vulkan** — VK_KHR_display (DRM) / VK_KHR_wayland_surface (nested) |
| Rendering (apps) | **Vulkan** — each app gets VK_KHR_wayland_surface |
| Buffer sharing | **DMA-BUF zero-copy** from day one (zwp_linux_dmabuf_v1) |
| Window layout | **Floating only** initially; tiling added later |
| Workspaces | **Yes** — Super+1–9 keyboard switching |
| Window decorations | **Server-side** (zxdg_decoration_manager_v1) by default |
| Shell architecture | **Separate process** — crystal-shell via wlr-layer-shell |
| Font rendering | **FreeType2** via `@cImport` |
| Keyboard layout | **libxkbcommon** via `@cImport` (maps evdev scancodes → keysyms) |
| Cursor | **Software cursor** rendered by compositor |
| Multi-monitor | **Single monitor Phase 1**, multi-monitor later |
| XWayland | **Deferred** — Wayland-native first |
| Input | **evdev direct** — read `/dev/input/event*`, no libinput |
| Session/privileges | **`input` + `video` group membership** — no root, no seatd |
| VT switching | **Yes** — SIGRTMIN + VT_SETMODE ioctls in DRM backend |
| Config format | **JSON** parsed via `std.json` |
| Theme | **Dark default, light option** — dual theme token sets |
| Shaders | **GLSL → SPIR-V at build time** via `glslc`, embedded with `@embedFile` |
| Vulkan validation | **Debug builds only** (`zig build -Ddebug`) |
| Render loop | **Frame-callback driven** with damage tracking |
| Nested mode dependency | `libwayland-client.so` accepted as **Vulkan WSI runtime requirement** |

---

## Dependency Policy

| Allowed | Role | How used |
|---|---|---|
| **Zig std** | Core runtime | Everything |
| **`vk.zig`** (vendored, generated once from `vk.xml`) | Vulkan API declarations | `@import("vulkan")` |
| **`libvulkan.so`** | Vulkan loader | Runtime dynamic link |
| **`libwayland-client.so`** | Vulkan WSI platform (nested mode only) | GPU driver loads it; we never call it |
| **`libxkbcommon`** | Scancode → keysym mapping | `@cImport` |
| **`freetype2`** | TTF font rasterization | `@cImport` |
| **`glslc`** | GLSL → SPIR-V compilation | **Build-time tool only**, not linked |

**Everything else is implemented from scratch in Zig.**

---

## Architecture Diagram

```
┌──────────────────────────────────────────────────────────────────────┐
│                         CRYSTAL DESKTOP                              │
│                                                                      │
│  ┌────────────────────────────────────────────────────────────────┐  │
│  │                   crystal-comp (compositor)                     │  │
│  │                                                                │  │
│  │  WAYLAND SERVER (pure Zig, no libwayland-server)               │  │
│  │  wl_compositor · wl_surface · wl_seat · wl_output              │  │
│  │  xdg_wm_base · xdg_toplevel · zxdg_decoration_manager_v1      │  │
│  │  zwp_linux_dmabuf_v1 · zwlr_layer_shell_v1                    │  │
│  │                                                                │  │
│  │  WINDOW MANAGER           VULKAN RENDERER                      │  │
│  │  Floating layout          DMA-BUF → VkImage import             │  │
│  │  Workspaces (Super+1–9)   Textured quad compositing            │  │
│  │  Server-side decorations  Frame-callback damage tracking       │  │
│  │  Click-to-focus           SPIR-V shaders (@embedFile)          │  │
│  │                                                                │  │
│  │  INPUT                    BACKENDS                             │  │
│  │  evdev direct             NESTED: VK_KHR_wayland_surface       │  │
│  │  libxkbcommon keymap      DRM: VK_KHR_display + VT switching   │  │
│  │  Software cursor          Config: JSON via std.json            │  │
│  └────────────────────────────────────────────────────────────────┘  │
│                         │  $WAYLAND_DISPLAY                          │
│          ┌──────────────┬──────────────┬──────────────┐              │
│          │ crystal-shell│     onyx     │   lattice    │              │
│          │ layer-shell  │ xdg-toplevel │ xdg-toplevel │              │
│          └──────────────┴──────────────┴──────────────┘              │
│     All use crystal-ui: Vulkan GPU rendering + FreeType2 fonts        │
│     DMA-BUF zero-copy buffer sharing with compositor                 │
└──────────────────────────────────────────────────────────────────────┘
```

---

## Phased Build Plan

### Phase 1 — Wayland Client & Vulkan Initialization (DONE)
**Goal**: Project compiles. A custom, from-scratch Wayland client connects to the host compositor (e.g., GNOME/Sway) and renders a Vulkan triangle.
- **Sub-goal 1: Build System**: `build.zig` linking `libxkbcommon`, `freetype2`, and `libvulkan` (no libwayland-client). Vendor `vk.zig`.
- **Sub-goal 2: Wayland Wire Protocol**: FROM SCRATCH implementation of Wayland client protocol. Connect to `$WAYLAND_DISPLAY`.
- **Sub-goal 3: Wayland Globals**: Bind `wl_registry`, `wl_compositor`, `xdg_wm_base`, and create a `wl_surface`.
- **Sub-goal 4: Vulkan Setup**: Initialize Vulkan, create `VK_KHR_wayland_surface`, setup swapchain.
- **Sub-goal 5: Render Loop**: Compile shaders via `glslc` and render a basic triangle to verify the pipeline.

### Phase 2 — crystal-ui Framework (DONE)
**Goal**: A retained-mode (DOM-like) Vulkan GPU-accelerated widget toolkit.
- **Sub-goal 1: Node Tree & Layout**: Implement `ui/tree.zig` for retained-mode DOM structure and a flexbox-like layout engine.
- **Sub-goal 2: 2D Renderer**: Implement `ui/paint.zig` with Vulkan shaders for rounded rects, borders, and glassmorphism blur.
- **Sub-goal 3: Text Rendering**: Implement `ui/font.zig` using FreeType2 for glyph rasterization, texture atlasing, and GPU blitting.
- **Sub-goal 4: Base Widgets**: Build `Container`, `Label`, `Button`, `ScrollView`, and `TextInput` components.
- **Sub-goal 5: Input Routing**: Map Wayland pointer/keyboard events from the windowing layer into the UI tree.

### Phase 3 — Lattice (File Manager)
**Goal**: Fully build the Lattice file manager using `crystal-ui` to battle-test the framework.
- **Sub-goal 1: Scaffolding**: Build the main window, floating left sidebar, and breadcrumb topbar.
- **Sub-goal 2: File System IO**: Implement `std.fs.Dir.iterate()` to read local directories and populate the UI state.
- **Sub-goal 3: Grid & Selection**: Build the file grid view with selection highlighting and drag-to-select capabilities.
- **Sub-goal 4: Tabs & Context Menus**: Implement browser-style attached tabs and custom right-click context menus.
- **Milestone**: Lattice runs perfectly as a standalone application on the host Linux desktop.

### Phase 4 — Onyx (Terminal) & Refract (Settings)
**Goal**: Complete half the core application suite.
- **Sub-goal 1: Onyx PTY**: Spawn shell via `posix_openpt()` and handle read/write.
- **Sub-goal 2: Onyx VT Parsing**: Parse basic VT100 escapes (colors, cursor positioning).
- **Sub-goal 3: Onyx Rendering**: Render the text grid using `crystal-ui`'s text engine.
- **Sub-goal 4: Refract UI**: Build settings UI for themes (dark/light) and preferences, updating the global config.

### Phase 5 — Beryl (Editor) & Calcite (Calculator)
**Goal**: Complete second half the core application suite.

### Phase 6 — Compositor Foundation (Wire & Registry)
**Goal**: The Wayland server boots, listens on a socket, and handles basic client handshakes.
- **Sub-goal 1: Socket & Wire**: Create Unix socket at `$XDG_RUNTIME_DIR/wayland-crystal-0` and implement message framing with `SCM_RIGHTS`.
- **Sub-goal 2: Object Registry**: Implement the object ID table and the event dispatch loop.
- **Sub-goal 3: Global Announcements**: Implement `wl_display` and `wl_registry`.
- **Milestone**: A client can connect and read the registry without crashing.

### Phase 7 — Compositor Surfaces & SHM Rendering
**Goal**: The server can allocate memory buffers and map them to window surfaces.
- **Sub-goal 1: Surface Creation**: Implement `wl_compositor` (`create_surface`, `create_region`).
- **Sub-goal 2: SHM Buffers**: Implement `wl_shm` and `wl_shm_pool` for CPU-based pixel buffers.
- **Sub-goal 3: Buffer Lifecycle**: Implement `wl_buffer` and texture uploading.
- **Sub-goal 4: Damage Tracking**: Track surface damage and trigger redraws.
- **Milestone**: The compositor can receive pixel data from a client like `weston-simple-shm`.

### Phase 8 — Window Management (xdg-shell)
**Goal**: Clients can map actual application windows to the screen.
- **Sub-goal 1: XDG Basics**: Implement `xdg_wm_base` (ping/pong) and `xdg_surface`.
- **Sub-goal 2: Toplevels**: Implement `xdg_toplevel` (configure events, close).
- **Sub-goal 3: Floating Layout**: Implement `wm/space.zig` to assign physical coordinates to mapped toplevels.
- **Sub-goal 4: Frame Callbacks**: Dispatch `wl_surface.frame` to notify clients when to render.
- **Milestone**: `weston-terminal` or `lattice` window appears on screen (read-only, no input).

### Phase 9 — Input & Interaction (wl_seat)
**Goal**: The user can click on and type into the mapped windows.
- **Sub-goal 1: Evdev Polling**: Read `/dev/input/event*` using `epoll`.
- **Sub-goal 2: XKB Integration**: Bind `libxkbcommon` to convert scancodes to keysyms.
- **Sub-goal 3: Seat Protocol**: Implement `wl_seat`, `wl_pointer`, and `wl_keyboard`.
- **Sub-goal 4: Focus Logic**: Implement click-to-focus and raise-on-click window management logic.
- **Milestone**: The user can type into the terminal and click buttons in the file manager.

### Phase 10 — Hardware Acceleration & Decorations
**Goal**: Zero-copy GPU rendering and window chrome.
- **Sub-goal 1: DMA-BUF Protocol**: Implement `zwp_linux_dmabuf_v1`.
- **Sub-goal 2: Vulkan Import**: Import DMA-BUF fds into `VkImage` using `VK_EXT_external_memory_dma_buf`.
- **Sub-goal 3: Server-side Decorations**: Implement `zxdg_decoration_manager_v1`.
- **Sub-goal 4: Titlebar Rendering**: Draw the window titlebars via the compositor's Vulkan renderer.
- **Milestone**: `lattice` renders via zero-copy GPU memory, complete with a server-drawn window titlebar.

### Phase 11 — The Desktop Shell (layer-shell)
**Goal**: Build the UI components that make it a true desktop environment.
- **Sub-goal 1: Layer Shell Protocol**: Implement `zwlr_layer_shell_v1` to allow special surface anchoring.
- **Sub-goal 2: Panel UI**: Build `crystal-shell`'s top panel (clock, launcher button) using `crystal-ui`.
- **Sub-goal 3: Launcher UI**: Build the full-screen app launcher overlay.
- **Milestone**: The desktop has a functional taskbar and an app launcher.

### Phase 12 — Bare Metal (DRM Backend)
**Goal**: Remove the host OS entirely. Boot directly from a TTY.
- **Sub-goal 1: KMS/DRM Setup**: Open `/dev/dri/card0`, parse connectors and CRTCs.
- **Sub-goal 2: Vulkan Display**: Bind Vulkan directly to the hardware display controller via `VK_KHR_display`.
- **Sub-goal 3: Page Flipping**: Implement `DRM_IOCTL_MODE_PAGE_FLIP` with `VkFence` sync.
- **Sub-goal 4: VT Switching**: Handle `VT_SETMODE` and `SIGRTMIN`/`SIGRTMIN+1`.
- **Sub-goal 5: Software Cursor**: Render the mouse pointer texture on top of everything.
- **Final Milestone**: `zig build run -- --backend drm` boots Crystal Desktop entirely standalone!

---

## Config File Schema (`~/.config/crystal/config.json`)
```json
{
  "theme": "dark",
  "font": "/usr/share/fonts/TTF/FiraCode-Regular.ttf",
  "font_size": 13,
  "keybinds": {
    "terminal": "Super+T",
    "launcher": "Super+R",
    "close_window": "Super+Q",
    "workspace_1": "Super+1"
  },
  "autostart": [
    "crystal-shell"
  ]
}
```

---

## Server-Side Decoration Protocol

`zxdg_decoration_manager_v1` is implemented in `xdg_decoration.zig`:
- Compositor announces `zxdg_decoration_manager_v1` global in the registry
- When a client creates a toplevel, compositor creates a `zxdg_toplevel_decoration_v1`
- Compositor sends `configure(mode=server_side)` — the default
- Client may request `client_side`; compositor is **allowed to ignore this** and enforce server-side
- The server-side decoration is rendered by `wm/decoration.zig` using the compositor's own Vulkan pipeline — outside the client's surface

---

## Verification Plan

```sh
# Build everything
zig build

# Run validation layers (debug)
zig build -Ddebug run -- --backend nested

# Phase 1: see Vulkan output
zig build run -- --backend nested

# Phase 2–3: run external client
WAYLAND_DISPLAY=wayland-crystal-0 weston-simple-shm
WAYLAND_DISPLAY=wayland-crystal-0 foot

# Phase 4: DRM mode (from TTY2)
zig build -Doptimize=ReleaseFast
./zig-out/bin/crystal-comp --backend drm

# Phase 5+: run our own apps
WAYLAND_DISPLAY=wayland-crystal-0 ./zig-out/bin/onyx
WAYLAND_DISPLAY=wayland-crystal-0 ./zig-out/bin/lattice
```
