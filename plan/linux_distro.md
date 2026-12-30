# Crystal on a Linux Distro

Exact host package set for a working Crystal desktop (Arch package names;
Crystal Linux in [distro/README.md](../distro/README.md) ships this list minus
optional rows as mkosi profiles). Crystal provides its own login manager, shell,
notifications, lock screen, idle handling, Bluetooth/Polkit agents, gestures,
portal backend, power modes, and login avatars—do not add `power-profiles-daemon`,
`tuned`, or `tlp`. Keep this list in step with code changes.

## Base & systemd

A minimal Arch base (`base`, `linux`, `linux-firmware`) supplies `systemd`
(logind, timedated, localed, coredump), `dbus`, `pam`, `cryptsetup`, `tzdata`,
`hwdata`, and `shared-mime-info`.

The compositor, shell, greeter, and apps run without systemd: DRM opens via
seat ACL or `video`; input comes from `crystal-greeter`'s root worker (or
`71-crystal-input.rules` under another DM); VT switching uses ioctls;
`crystal-greeter` calls `org.freedesktop.login1` over D-Bus (works with both
`systemd-logind` and `elogind`) and falls back to `crystal_sys::power`
(`/sys/power/state`, `zzz`, `loginctl`, `reboot`/`poweroff`, `systemctl`);
greeter PAM includes optional `pam_elogind.so` alongside `pam_systemd.so` with
an `XDG_RUNTIME_DIR` fallback; first-run setup falls back to `locale -a` and
direct `/etc/locale.conf`, `/etc/vconsole.conf`, `/etc/localtime` writes when
`localed`/`timedated` are absent; and `crystal-admin` + `crystal-refract`
support `/etc/elogind/{logind,sleep}.conf.d` drop-ins and SIGHUP reloads.

| systemd part | Used for | Non-systemd replacement |
|---|---|---|
| `logind` / `pam_systemd` | Session registration, Polkit subject (`GetSessionByPID`), backlight fallback, shutdown inhibitor warnings, lid/hibernate queries, greeter power | `elogind` + `pam_elogind` (supported natively) |
| `logind.conf.d` / `sleep.conf.d` | `crystal-admin lid` and `hibernate-delay` drop-ins + reload | `/etc/elogind/{logind,sleep}.conf.d` + SIGHUP (supported natively) |
| `timedated` / `localed` | Timezone, NTP, locale, keyboard layout (`SetLocale`, `SetX11Keyboard`) | `openrc-settingsd` or direct `/etc/locale.conf`, `/etc/vconsole.conf`, `/etc/localtime` fallbacks in greeter/setup |
| `systemd-coredump` / `coredumpctl` | Crash notifications & saved reports (`/var/lib/systemd/coredump`) | None (silent without it; new `crystal_sys::crash` backend needed) |
| `systemd-udevd` | Device nodes, `90-crystal-power.rules`, `/run/udev/data` phone names | `eudev` |
| PID 1 / user units | `crystal-greeter.service`, sysusers/tmpfiles, PipeWire/WirePlumber, Quartz service list | OpenRC/runit/s6 supervising greeter + `/run/crystal-greeter` + PipeWire |

## Packages

### Session, Display & Sound

| Package | Used for |
|---|---|
| `crystal` (`session/install.sh --greeter`) | Compositor, shell, apps, `crystal-greeter` |
| `libinput`, `libxkbcommon`, `xkeyboard-config` | Input devices and keymaps (loaded at runtime) |
| `vulkan-icd-loader` + `vulkan-intel` / `vulkan-radeon` / `nvidia-utils` | GPU composition (software fallback if absent) |
| `pipewire`, `pipewire-pulse`, `wireplumber` | Audio (shell and Refract speak PulseAudio protocol) |
| `polkit` | Admin actions via `pkexec /usr/lib/crystal/crystal-admin` |
| `xdg-desktop-portal`, `xdg-utils` | Portals (`crystal-shell` + `crystal-capture`, no GTK fallback) and `xdg-open` |
| `xwayland-satellite` (`xorg-xwayland`) | Optional: X11 apps/games (started on demand; no `DISPLAY` without it) |
| `gstreamer`, `gst-plugins-base`, `gst-plugins-bad`, `gst-plugin-pipewire`, `gst-plugins-good` | `crystal-capture` screen sharing and VP8/WebM recording (or H.264 plugin) |
| `fcitx5` (+ engines) or `ibus` (+ engines) | Optional: CJK/composed input via `crystal-ime` (emoji picker works without) |
| `espeak-ng` (or `speech-dispatcher`) | Speech for `crystal-reader` |
| `curl`, `evolution-data-server` | Optional: Today weather (HTTPS) and CalDAV agenda (local `.ics` works without EDS) |

### Fonts, Icons & Apps

| Package | Used for |
|---|---|
| Geist & Geist Mono (SIL OFL) | UI and terminal faces (shipped in `/usr/share/fonts/geist` on Crystal Linux) |
| `adwaita-fonts`, `noto-fonts`, `noto-fonts-cjk`, `noto-fonts-emoji` | UI fallback, scripts, and color emoji |
| `adwaita-cursors`, `hicolor-icon-theme`, `librsvg`, `squashfs-tools` | Cursors, icon base, SVG (`rsvg-convert`) and AppImage (`unsquashfs`) icons |
| `flatpak` | App store (Crystal Linux installs Bazaar `io.github.kolunmi.Bazaar` on first networked boot) |

### Security, Network & Devices

| Package | Used for |
|---|---|
| `gnome-keyring` | `org.freedesktop.secrets` (PAM-unlocked; encrypted `dh-ietf1024-sha256-aes128-cbc-pkcs7` via `crystal_sys::secret_session`, `plain` fallback only on `NotSupported`) |
| `fprintd`, `pam-u2f`, `pcsclite`/`ccid`/`opensc`/`pam_pkcs11` | Optional: fingerprint, FIDO2, and smart-card login/unlock |
| `networkmanager`, `dnsmasq` (do not enable service), VPN plugins | Wi-Fi, wired, airplane mode, VPNs (WireGuard needs no plugin), hotspot |
| `libproxy`, `glib-networking` | Proxy propagation to GLib apps and ProxyResolver portal |
| `bluez`, `geoclue`, `udisks2`, `gvfs` + `gvfs-smb`, `avahi` | Bluetooth, location/auto-tz, drives/LUKS, network shares, mDNS |
| `bolt`, `fwupd`, `cups` + `cups-pk-helper`, `sane` | Optional: Thunderbolt, firmware updates, printing, scanning |

## Units to Enable

- **System:** `crystal-greeter.service` (`display-manager.service`),
  `NetworkManager.service`, `bluetooth.service`, plus `avahi-daemon.socket` and
  `cups.socket` when needed. Never enable `NetworkManager-wait-online.service`.
- **User (global):** `pipewire.socket`, `pipewire-pulse.socket`,
  `wireplumber.service`. Everything else activates on demand via D-Bus/sockets.

## Installer & Files

```sh
session/install.sh                  # release build into ~/.local/lib/crystal
session/install.sh --system         # + wayland-sessions, portals, power rules, Polkit, unlock PAM (sudo)
session/install.sh --greeter        # root-owned install in /usr/lib/crystal + greeter
session/install.sh --enable-greeter # same, then switch display-manager to crystal-greeter
session/debug_install.sh            # debug build with session logging (~/.local/state/crystal/session.log)
```

`session/install.sh --greeter` (and `distro/stage-crystal.sh` at vendor paths)
installs:
- `/usr/lib/crystal/` (root-owned binaries), `/usr/bin/crystal-session`, `/usr/bin/crystal-greeter`, `/usr/bin/crystal-agent`, `/usr/share/wayland-sessions/crystal.desktop`
- PAM services: `crystal-greeter`, `crystal-greeter-greeter`, `crystal-greeter-autologin`, `crystal-lock`, `crystal-fingerprint`
- `crystal-greeter` sysusers, tmpfiles, systemd unit, and `/var/lib/crystal-greeter/setup-done` (written after first-run setup)
- Portals: `/usr/share/xdg-desktop-portal/{portals/crystal.portal,portals/crystal-capture.portal,crystal-portals.conf}` and `org.freedesktop.impl.portal.desktop.crystal.capture.service`
- Polkit & GeoClue: `org.crystal.admin.policy`, `50-crystal-timezone.rules`, `/etc/geoclue/conf.d/90-crystal.conf`
- `/etc/udev/rules.d/90-crystal-power.rules` (`video` group writes backlight, charge limit, suspend, `platform_profile`, EPP) and `/var/lib/AccountsService/icons/` (avatars written by `crystal-admin avatar`)

**Security & CPU notes:**
- **Root-owned binaries:** `crystal-admin`, `crystal-capture`, `crystal-atspi`,
  and a11y consumers (`crystal-reader`, `crystal-agent`) run only from a
  root-owned path with non-group/world-writable parents (`/usr/lib/crystal`). Personal installs (`~/.local/lib/crystal`) override
  binaries for dev but disable consumers/Crystal-app trust unless
  `--insecure-dev-consumers` is passed.
- **Input isolation:** Under `crystal-greeter`, the root worker passes
  `/dev/input/event*` over `CRYSTAL_INPUT_FD=3` and revokes fds (`EVIOCREVOKE`)
  on VT switch—nodes stay `root:input` 0660. `--system` without the greeter
  installs `71-crystal-input.rules` (seat ACL, known limit: any process of the
  active user can read input). Human accounts get `video`, never `input`.
- **x86-64-v3:** Builds target `x86-64-v3` into `target/x86-64-v3` when
  supported (`CRYSTAL_CPU_LEVEL=baseline` overrides); `crystal-session` checks
  `cpu-level` before launch.

## `crystal-greeter`

Root daemon running the login screen as unprivileged `crystal-greeter` on VT 1
(`crystal-comp --kiosk crystal-greeter --ui`):
- Authenticates via PAM (`crystal-greeter`), supports expired passwords,
  `PAM_USER` remapping, NSS enumeration + "Someone else…", staged avatars in
  `/run/crystal-greeter`, `vhangup` before/after sessions, parallel fingerprint
  (`crystal-fingerprint`), FIDO2 (`pam_u2f`), smart cards (`pam_pkcs11`),
  `pam_gnome_keyring`, and once-per-boot `autologin = USER` in
  `/etc/crystal/greeter.conf`.
- Sleeps in `poll`; session startup runs in a per-session worker (2-minute
  timeout returns to login screen). Updates take effect on next logout without
  restarting the daemon.
- **First-run setup security:** Until the first human account exists and
  `/var/lib/crystal-greeter/setup-done` is written, physical console access can
  create an administrator; once set up, the daemon rejects all setup requests.

## Crystal Linux

Immutable A/B erofs + dm-verity + signed UKI + TPM-sealed LUKS2 Arch image in
[distro/README.md](../distro/README.md). Keep `distro/stage-crystal.sh` in step
with `session/install-common.sh`.
