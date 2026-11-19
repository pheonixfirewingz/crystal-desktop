# Crystal Desktop v1 build notes

## Refract settings

Refract now uses Crystal UI for all 21 settings pages. Desktop navigation has
a searchable sidebar and back and forward history. Compact screens use a
PushStack with a settings list and detail pages. Only the active page is
built. The atomic command-line config editor remains available.

Quick Settings and the taskbar share preferences with Refract through the
watched config file. The trusted shell sends layout changes to the compositor.
The Linux integrations cover saved Wi-Fi profiles, link and address updates,
BlueZ discovery, PulseAudio output, backlight, battery, and the local clock.

### Verification

- Formatting, workspace tests for all targets, Clippy with warnings denied,
  and the dependency lockfile audit passed.
- All 21 pages rendered at desktop and phone widths. A nested trace confirmed
  the inotify layout change reached `crystal_shell_v1.set_layout_mode`.
- In a ten-second Crystal-hosted nested idle check, voluntary context switches
  held at 20 for the compositor and 8 for Refract.
- Notifications measured 11.75 MB resident and Wallpaper measured 11.60 MB
  after excluding shared window buffers.

### Remaining work

Wi-Fi can join saved profiles. Creating profiles and entering credentials
remain pending, along with audio input and device selection. Wallpaper files
can be set by PNG path. A graphical file chooser and custom thumbnails remain
pending. Storage cleanup, account administration, and software update actions
need native services. Live hardware operations still need end-to-end
verification. [Native backend coverage](plan/settings_design_spec.md#native-backend-coverage)
