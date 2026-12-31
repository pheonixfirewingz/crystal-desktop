# Crystal on a Linux Distro

Exact host package set for a working Crystal desktop (Arch package names;
Crystal Linux in [distro/README.md](../distro/README.md) ships this list minus
optional rows as mkosi profiles). Crystal provides its own login manager, shell,
notifications, lock screen, idle handling, Bluetooth/Polkit agents, gestures,
portal backend, power modes, and login avatars—do not add `power-profiles-daemon`,
`tuned`, or `tlp`. Keep this list in step with code changes.

## Base, Kernel Direct Paths & Privilege Boundaries

A minimal Arch base (`base`, `linux`, `linux-firmware`) supplies `systemd`
(logind, timedated, localed, coredump), `dbus`, `pam`, `cryptsetup`, `tzdata`,
`hwdata`, and `shared-mime-info`.

Crystal's design rule is **direct kernel/filesystem first**: anything that does
not require root privilege or multi-session coordination is handled directly by
Crystal through `crystal-sys` and standard kernel interfaces, with zero systemd
requirement. Privileged or cross-session boundaries are isolated and documented
explicitly below.

### Handled Directly by Crystal / Kernel (Unprivileged, No systemd Required)

| Capability | Where in codebase | Direct mechanism |
|---|---|---|
| Display scan-out, modesetting, HDR, gamma, CTM, hotplug | `crystal-sys::drm`, `crystal-comp/src/drm/` | `/dev/dri/card*` KMS ioctls + `NETLINK_KOBJECT_UEVENT` |
| VT switching & active-VT tracking | `crystal-sys::vt`, `crystal-greeter/src/worker.rs` | `/dev/tty` ioctls + `/sys/class/tty/tty0/active` (`POLLPRI`) |
| Input devices & VT revocation | `crystal-sys::input`, `crystal-greeter/src/worker.rs` | `crystal-greeter`'s own root input broker + `EVIOCREVOKE` (never relies on `logind` `TakeDevice`) |
| Battery, backlight (when writable), platform power profile | `crystal-sys::power`, `crystal-shell`, `crystal-refract` | `/sys/class/power_supply`, `/sys/class/backlight`, `/sys/firmware/acpi/platform_profile` |
| Radio kill switches (Wi-Fi / Bluetooth) | `crystal-sys::rfkill`, `crystal-shell`, `crystal-refract`, `crystal-greeter` | `/dev/rfkill` |
| Network links & hostname | `crystal-sys::route`, `crystal-shell`, `crystal-refract` | Linux `rtnetlink` + `uname` |
| Audio mixer fallback | `crystal-sys::alsa` | `/dev/snd/controlC*` |
| Process/cgroup/CPU/GPU/disk telemetry & PTYs | `crystal-sys::{system, pty}`, `crystal-quartz`, `crystal-onyx` | `/proc`, `/sys/fs/cgroup`, `/sys/devices/system/cpu`, `/dev/ptmx` |
| Installed locales, current timezone, keyboard defaults | `crystal-greeter/src/setup.rs`, `crystal-refract/src/live.rs`, `crystal-config/src/xkb.rs` | POSIX `locale -a` + `/etc/locale.gen`, `/etc/localtime` symlink + `/etc/timezone`, `/etc/vconsole.conf` / `00-keyboard.conf` |
| Kernel suspend/hibernate capability & lid policy reads | `crystal-refract/src/power.rs` | `/sys/power/state`, `/proc/swaps`, and direct drop-in reads when `login1` is absent |
| Service listing in Quartz | `crystal-quartz/src/telemetry.rs` | Auto-detects systemd, OpenRC (`rc-status`), runit (`/var/service`, `/run/runit/service`), or s6 (`/run/service`) |
| App sandboxing & thumbnailer confinement | `crystal-sys::process::spawn_confined`, `crystal-lattice` | `unshare(CLONE_NEWUSER \| CLONE_NEWNET)`, `prlimit64`, `PR_SET_NO_NEW_PRIVS` |

### Where Privilege or Multi-Session Coordination Is Required (and Why)

| Capability | Where in codebase | Why unprivileged/kernel-only isn't enough | Handled by (systemd / non-systemd) |
|---|---|---|---|
| Session registration & Polkit `allow_active` | `crystal-greeter` PAM, `crystal-shell/src/polkit.rs` | Polkit (external daemon used by NetworkManager, `udisks2`, `fwupd`, `cups-pk-helper`, `pkexec`) requires a seat manager (`GetSessionByPID`) because the Linux kernel has no concept of an "active local graphical session". | `systemd-logind` + `pam_systemd.so`, or `elogind` + `pam_elogind.so`; `crystal-greeter/src/worker.rs` creates `XDG_RUNTIME_DIR` directly if neither ran. |
| Sleep/shutdown inhibitors & multi-user checks | `crystal-shell/src/session_end.rs`, `crystal-greeter/src/daemon.rs`, `crystal-ui/src/dbus/system.rs` | Calling `/sys/power/state` or `reboot(2)` directly skips other apps' sleep/shutdown inhibitors and other logged-in users, and requires `root`/`CAP_SYS_BOOT`. | `org.freedesktop.login1` D-Bus (`systemd-logind` or `elogind`) first; `crystal-greeter` falls back directly to `crystal_sys::power` (`/sys/power/state`, `zzz`, `loginctl`, `reboot`/`poweroff`). |
| Lid-switch & hibernate-delay policy writes | `crystal-admin/src/main.rs`, `crystal-refract/src/power.rs` | Writing `/etc/*` requires root; on systems running `logind`/`elogind`, that daemon owns `SW_LID` across VTs, login screens, and RTC wakealarms so Crystal configures it instead of double-suspending. | `pkexec crystal-admin` writes `/etc/systemd/{logind,sleep}.conf.d/60-crystal.conf` or `/etc/elogind/{logind,sleep}.conf.d/60-crystal.conf` + `SIGHUP`. |
| Changing system timezone, NTP, locale, console keymap | `crystal-refract/src/hardware.rs`, `crystal-shell/src/location.rs`, `crystal-greeter/src/setup.rs` | Mutating `/etc/localtime`, `/etc/locale.conf`, `/etc/vconsole.conf`, and `clock_settime` requires root / `CAP_SYS_TIME`. | `org.freedesktop.timedate1` / `org.freedesktop.locale1` (`systemd-timedated`/`localed` or `openrc-settingsd`); `crystal-greeter`'s root daemon falls back directly to writing `/etc/locale.conf`, `/etc/vconsole.conf`, and `/etc/localtime`. |
| Backlight write fallback (no udev rule) | `crystal-ui/src/dbus/system.rs`, `session/90-crystal-power.rules` | `/sys/class/backlight/*/brightness` is root-owned by default unless a udev/eudev rule grants write access. | Direct sysfs write first; `org.freedesktop.login1.Session.SetBrightness` (`logind`/`elogind`) only when sysfs is not writable. |
| System coredump notifications | `crystal-sys/src/linux/crash.rs`, `crystal-shell/src/crash.rs` | The Linux kernel has a single global `/proc/sys/kernel/core_pattern` pipe handler. | `systemd-coredump` + `coredumpctl` when present; degrades cleanly to silent without it. |
| Boot-time greeter supervision & user daemons | `session/greeter/crystal-greeter.service`, `session/install-common.sh` | PID 1 owns starting the display manager on boot and supervising services like PipeWire/WirePlumber. | systemd units on systemd distros; OpenRC / runit / s6 service scripts on non-systemd distros (`install-common.sh` skips `systemctl` cleanly and uses `useradd`/`install -d` fallbacks). |
| Image-based OS updates & LUKS recovery enrollment | `crystal-refract/src/updates/image.rs`, `crystal-greeter/src/setup.rs`, `crystal-admin/src/main.rs` | Writing A/B OS partitions and enrolling LUKS2/TPM2 slots require root and Crystal Linux's image tooling. | Optional Crystal Linux only (`systemd-sysupdate`, `crystal-update-run`, `crystal-secure-setup`); unused on package-based or non-systemd distros. |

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
- **CPU levels:** Builds target the CPU's x86-64 level up to v3 into
  `target/<level>` (`CRYSTAL_CPU_LEVEL` picks `baseline`, `x86-64-v2`, `-v3`,
  or `-v4`); `crystal-session` checks `cpu-level` before launch. The level
  chooses the software renderer's vector code when it is compiled
  (`crystal-sys/src/simd.rs`); nothing tests the CPU at run time.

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
