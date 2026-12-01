# Crystal on a Linux distro

The exact host package set for a fully working Crystal desktop: nothing
more, nothing less. It is the package list for a future installer ISO.
Package names are Arch's.

Every entry is here because a Crystal feature uses it. Anything not listed
is not needed. Crystal provides its own login manager, shell, notifications,
lock screen, idle handling, Bluetooth agent, Polkit agent, gestures,
portal backend, power modes and login-screen pictures, so do not add
packages for those (no `power-profiles-daemon`, `tuned` or `tlp`). When an
integration is added to or dropped from the code, update this list in the
same change.

## Base

A minimal Arch base (`base`, `linux`, `linux-firmware`) already provides
`systemd` (logind, timedated, localed, coredump), `dbus`, `pam`,
`cryptsetup`, `tzdata`, `hwdata` and `shared-mime-info`. Crystal uses all of
them: seat, session, VT switching and suspend; time zone and keyboard layout;
crash reports; disk password changes; GPU names; file types.

## Packages

### Session and display

| Package | Used for |
|---|---|
| `crystal` (this workspace, `session/install.sh --greeter`) | Compositor, shell, apps, `crystal-greeter` |
| `libinput` | Input devices (loaded at runtime) |
| `libxkbcommon`, `xkeyboard-config` | Keymaps and the layout list |
| `vulkan-icd-loader` | GPU composition (loaded at runtime) |
| `vulkan-intel` / `vulkan-radeon` / `nvidia-utils` | The GPU's Vulkan driver. Pick by the detected GPU. Without one, Crystal renders in software |
| `polkit` | Admin actions through `pkexec /usr/lib/crystal/crystal-admin` |
| `xdg-desktop-portal` | Portal frontend; `crystal-shell` is the backend, and `crystal-capture` for Screenshot and ScreenCast |
| `xdg-desktop-portal-gtk` | Portal fallback for interfaces Crystal does not serve yet (app chooser) |
| `xdg-utils` | `xdg-open` for links and files |
| `gstreamer`, `gst-plugins-base`, `gst-plugins-bad`, `gst-plugin-pipewire` | `crystal-capture` screen sharing (a PipeWire video node) and recording |
| `gst-plugins-good` | VP8/WebM for recordings (or any H.264 encoder: `gst-plugin-va`, `gst-plugins-ugly`). Without one, recording is unavailable; sharing still works |
| `curl` | The Today view's weather (Open-Meteo over HTTPS; Crystal has no TLS of its own). Only used when weather is turned on |
| `evolution-data-server` | Calendar agenda in Today (GNOME Calendar, Evolution, and CalDAV accounts). Optional: Evolution's local `.ics` files are read without it |

### Fonts and themes

| Package | Used for |
|---|---|
| Geist and Geist Mono | UI and terminal faces (SIL OFL). Not in the Arch repos: the ISO ships them in `/usr/share/fonts/geist` |
| `adwaita-fonts` | First UI fallback (Adwaita Sans) |
| `noto-fonts`, `noto-fonts-cjk`, `noto-fonts-emoji` | Fallback for other scripts and emoji |
| `adwaita-cursors` | The pointer theme Crystal sets for apps |
| `hicolor-icon-theme` | Base directory for app icons |
| `librsvg` | SVG app icons (`rsvg-convert`) |
| `squashfs-tools` | AppImage icons (`unsquashfs`) |

### Sound

| Package | Used for |
|---|---|
| `pipewire`, `pipewire-pulse`, `wireplumber` | Sound. The shell and Refract speak the PulseAudio protocol |

### Security and accounts

| Package | Used for |
|---|---|
| `gnome-keyring` | The Secret Service (`org.freedesktop.secrets`) behind apps' passwords and Crystal's Secret portal. PAM unlocks it at login |
| `fprintd` | Fingerprint login and unlock. Only with a fingerprint reader |
| `pam-u2f` | FIDO2 security keys at login and unlock |
| `pcsclite`, `ccid`, `opensc`, `pam_pkcs11` (AUR) | Smart cards at login and unlock |

### Network and devices

| Package | Used for |
|---|---|
| `networkmanager` | Wi-Fi, wired, airplane mode |
| `bluez` | Bluetooth |
| `geoclue` | Location services, automatic time zone, Location portal |
| `udisks2` | Drives, mounting, unlocking encrypted disks (Lattice) |
| `gvfs`, `gvfs-smb` | Network shares in Lattice |
| `avahi` | Finding network printers and shares by name |
| `bolt` | Thunderbolt device authorisation. Only with Thunderbolt |
| `fwupd` | Firmware updates |
| `cups`, `cups-pk-helper` | Printing; `cups-pk-helper` lets non-admins change printers |
| `sane` | Scanners |

### Apps and updates

| Package | Used for |
|---|---|
| `flatpak` | App store, updates, sandboxed apps. On Arch it pulls in `accountsservice` (through `libmalcontent`); Crystal does not use it, but it cannot be removed while Flatpak is installed |

System updates go through the distro's own package manager (`pacman`),
which the base already has.

## Units to enable

System:

```sh
systemctl enable crystal-greeter.service      # display-manager.service
systemctl enable NetworkManager.service
systemctl enable bluetooth.service
systemctl enable avahi-daemon.socket
systemctl enable cups.socket
```

Per user (global enable): `pipewire.socket`, `pipewire-pulse.socket`,
`wireplumber.service`. Everything else starts on demand through D-Bus or
socket activation: `geoclue`, `udisks2`, `fwupd`, `bolt`,
`fprintd`, the portals and `gnome-keyring` (started by
`pam_gnome_keyring`).

Do not enable `NetworkManager-wait-online.service`.

## Files the installer adds

`session/install.sh --greeter` installs these; the ISO must do the same:

- `/usr/lib/crystal/` (root-owned binaries), `/usr/bin/crystal-session`,
  `/usr/share/wayland-sessions/crystal.desktop`
- PAM services `crystal-greeter`, `crystal-greeter-greeter`,
  `crystal-greeter-autologin`, `crystal-lock`, `crystal-fingerprint`
- `crystal-greeter` sysusers, tmpfiles and systemd unit
- `/usr/share/xdg-desktop-portal/{portals/crystal.portal,portals/crystal-capture.portal,crystal-portals.conf}`
  and `/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.crystal.capture.service`
- `/usr/lib/crystal/crystal-capture` must stay root-owned: the compositor
  offers `crystal_capture_v1` (screen pixels) to no other executable
- `/var/lib/crystal-greeter/setup-done`: written once first-run setup has
  made the first account (the greeter offers setup only while no person's
  account exists and this file is missing)
- `/etc/udev/rules.d/90-crystal-power.rules`: lets the `video` group write
  backlight, charge limit, suspend, and the power mode (the ACPI
  `platform_profile` and each CPU's `energy_performance_preference`), which
  Crystal switches itself
- `/var/lib/AccountsService/icons/`: login-screen pictures, written by
  `crystal-admin avatar` (the AccountsService layout, so the daemon is not
  needed)
- `/usr/share/polkit-1/actions/org.crystal.admin.policy`,
  `/usr/share/polkit-1/rules.d/50-crystal-timezone.rules`
- `/etc/geoclue/conf.d/90-crystal.conf`

Users get the `video` and `input` groups.
