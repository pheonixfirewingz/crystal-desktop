# Crystal on a Linux distro

The exact host package set for a fully working Crystal desktop: nothing
more, nothing less. Package names are Arch's. Crystal Linux, the immutable
image in `distro/`, ships this list (see "Crystal Linux" at the end).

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
them: login sessions and power; time zone and keyboard layout; crash
reports; disk password changes; GPU names; file types.

## systemd

The compositor, shell, and apps run without systemd. They open DRM
through logind's seat ACL for the active session or the `video` group.
Under crystal-greeter, input devices come from the session's root worker
(below); under another display manager, `71-crystal-input.rules` adds them
to the seat ACL. They switch VTs with their own
ioctls, and suspend by writing `/sys/power/state` (then `zzz`, then
`systemctl suspend`), with `reboot` and `poweroff` before `systemctl`.
Everything else Crystal takes from systemd is below.

| Part | What Crystal uses it for | Replacement |
|---|---|---|
| logind (`org.freedesktop.login1`) and `pam_systemd` | The greeter registers each session (`XDG_SESSION_ID`, `XDG_RUNTIME_DIR`). The Polkit agent names its subject by session (`GetSessionByPID`). The backlight falls back to `Session.SetBrightness` when sysfs is not writable. Shut down and Restart warn about `ListInhibitors` blockers. Refract › Battery reads `CanHibernate` and `HandleLidSwitch*`. | elogind: same D-Bus API, and `pam_elogind` comes in through `include login`. |
| logind configuration | `crystal-admin lid` writes `/etc/systemd/logind.conf.d/60-crystal.conf` and sends logind `SIGHUP` through `systemctl kill`. | elogind reads `/etc/elogind/logind.conf.d`; needs code changes (below). |
| `systemd-sleep` | `crystal-admin hibernate-delay` writes `/etc/systemd/sleep.conf.d/60-crystal.conf` for Sleep, then hibernate. | elogind reads `/etc/elogind/sleep.conf.d`; needs code changes (below). |
| timedated (`org.freedesktop.timedate1`) | Refract › Date & Time sets the time zone and network time (`SetTimezone`, `SetNTP`). Automatic time zone and first-run setup set the zone. | A standalone `timedate1` service such as `openrc-settingsd`. `SetNTP` needs an NTP service it can switch. Without one these controls fail with an error. |
| localed (`org.freedesktop.locale1`) | First-run setup sets the language and keyboard (`SetLocale`, `SetX11Keyboard`). The login screen reads the keyboard layout from `/etc/X11/xorg.conf.d/00-keyboard.conf` or `/etc/vconsole.conf`. | A standalone `locale1` service such as `openrc-settingsd`. The login screen only reads files. |
| `systemd-coredump` and `coredumpctl` | Crash notifications and saved reports (`/var/lib/systemd/coredump`). | None. Without it nothing is reported and nothing wakes. Another store needs a new `crystal_sys::crash` backend. |
| `systemd-udevd` | Device nodes and their permissions, the `90-crystal-power.rules` rule, and `/run/udev/data` for phone detection in Lattice. | eudev, with the same rule syntax. mdev and smdev lose the power rule and phone names. |
| The service manager (PID 1) | `crystal-greeter.service` (`Restart=always`, `RuntimeDirectory=crystal-greeter`, alias `display-manager.service`). `systemd-sysusers` and `systemd-tmpfiles` at install. User units for PipeWire and WirePlumber. `crystal-session` imports the session environment with `systemctl --user` and stops conflicting user units; it skips this without `systemctl`. Quartz lists services with `systemctl list-units`. | OpenRC, runit, or s6 need a greeter service that restarts it and creates `/run/crystal-greeter`. Use `opensysusers` and `opentmpfiles`, or create the user and directory by hand. Start PipeWire from the session. Quartz shows no services. |

**Code changes a systemd-free build needs** (tracked in `roadmap_1_0.md`,
Distro Portability):

- The greeter's Sleep, Restart, and Shut down buttons run `systemctl
  suspend|reboot|poweroff` with no fallback. Call logind's `Suspend`,
  `Reboot`, and `PowerOff` over D-Bus instead, which elogind also serves.
- `crystal-admin lid` and `hibernate-delay` hard-code the
  `/etc/systemd/...` drop-in paths and the `systemctl kill` reload.
- `crystal-greeter-greeter.pam` names `pam_systemd.so`. It is optional
  (`-session`), so the greeter still runs, but its session is not
  registered with elogind until it names `pam_elogind.so`.

So the smallest working non-systemd base is elogind, eudev, a
`timedate1`/`locale1` service, and an init that supervises
`crystal-greeter`. It has no crash reports.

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
| `xdg-desktop-portal` | Portal frontend; `crystal-shell` serves `xdg-desktop-portal-crystal` with no GTK fallback, and `crystal-capture` serves Screenshot and ScreenCast |
| `xdg-utils` | `xdg-open` for links and files |
| `xwayland-satellite` (pulls in `xorg-xwayland`) | X11 apps and games (Steam, Wine/Proton, older Flatpaks). Optional: started only when an X11 client connects; without it Crystal sets no `DISPLAY` |
| `gstreamer`, `gst-plugins-base`, `gst-plugins-bad`, `gst-plugin-pipewire` | `crystal-capture` screen sharing (a PipeWire video node) and recording |
| `gst-plugins-good` | VP8/WebM for recordings (or any H.264 encoder: `gst-plugin-va`, `gst-plugins-ugly`). Without one, recording is unavailable; sharing still works |
| `fcitx5` (with `fcitx5-chinese-addons`, `fcitx5-mozc`, `fcitx5-hangul`, ...) or `ibus` (with its engines) | Composed input for CJK and other scripts through `crystal-ime`. Optional: without one, keys go straight to apps and only the emoji picker is available |
| `curl` | The Today view's weather (Open-Meteo over HTTPS; Crystal has no TLS of its own). Only used when weather is turned on |
| `evolution-data-server` | Calendar agenda in Today (GNOME Calendar, Evolution, and CalDAV accounts). Optional: Evolution's local `.ics` files are read without it |

### Fonts and themes

| Package | Used for |
|---|---|
| Geist and Geist Mono | UI and terminal faces (SIL OFL). Not in the Arch repos: Crystal Linux ships them in `/usr/share/fonts/geist` |
| `adwaita-fonts` | First UI fallback (Adwaita Sans) |
| `noto-fonts`, `noto-fonts-cjk`, `noto-fonts-emoji` | Fallback for other scripts and emoji (the picker draws Noto Color Emoji) |
| `adwaita-cursors` | The pointer theme Crystal sets for apps |
| `hicolor-icon-theme` | Base directory for app icons |
| `librsvg` | SVG app icons (`rsvg-convert`) |
| `squashfs-tools` | AppImage icons (`unsquashfs`) |

### Sound

| Package | Used for |
|---|---|
| `pipewire`, `pipewire-pulse`, `wireplumber` | Sound. The shell and Refract speak the PulseAudio protocol |

### Accessibility

| Package | Used for |
|---|---|
| `espeak-ng` | Speech for `crystal-reader`, the screen reader. `speech-dispatcher` is used instead when it is installed (its own voices and audio) |

### Security and accounts

| Package | Used for |
|---|---|
| `gnome-keyring` | The Secret Service (`org.freedesktop.secrets`) behind apps' passwords and Crystal's Secret portal. PAM unlocks it at login. The portal moves keys over an encrypted `dh-ietf1024-sha256-aes128-cbc-pkcs7` session (`crystal_sys::secret_session`), and over `plain` only when the daemon answers `NotSupported` |
| `fprintd` | Fingerprint login and unlock. Only with a fingerprint reader |
| `pam-u2f` | FIDO2 security keys at login and unlock |
| `pcsclite`, `ccid`, `opensc`, `pam_pkcs11` (AUR) | Smart cards at login and unlock |

### Network and devices

| Package | Used for |
|---|---|
| `networkmanager` | Wi-Fi, wired, airplane mode, VPNs, the hotspot (`nmcli` imports VPN files) |
| `dnsmasq` | The hotspot: NetworkManager runs it for addresses and DNS. Do not enable its service |
| `networkmanager-openvpn`, `networkmanager-openconnect`, `networkmanager-vpnc`, … | Optional: the VPN plugins for the protocols people use. WireGuard needs none |
| `libproxy`, `glib-networking` | GLib apps and the ProxyResolver portal follow Crystal's proxy (Refract › Network) |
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
| `flatpak` | App store, updates, sandboxed apps. Crystal Linux installs Bazaar (`io.github.kolunmi.Bazaar`) from Flathub as its store, once, on the first boot with a network (`crystal-linux-default-apps.service`). On Arch it pulls in `accountsservice` (through `libmalcontent`); Crystal does not use it, but it cannot be removed while Flatpak is installed |

System updates go through the distro's own package manager (`pacman`),
which the base already has.

## Units to enable

System:

```sh
systemctl enable crystal-greeter.service      # display-manager.service
systemctl enable NetworkManager.service
systemctl enable bluetooth.service
systemctl enable avahi-daemon.socket          # with printing or network shares
systemctl enable cups.socket                  # with printing
```

Per user (global enable): `pipewire.socket`, `pipewire-pulse.socket`,
`wireplumber.service`. Everything else starts on demand through D-Bus or
socket activation: `geoclue`, `udisks2`, `fwupd`, `bolt`,
`fprintd`, the portals and `gnome-keyring` (started by
`pam_gnome_keyring`).

Do not enable `NetworkManager-wait-online.service`.

## Files the installer adds

`session/install.sh --greeter` installs these, and so does Crystal Linux
(`distro/stage-crystal.sh`, at vendor paths):

- `/usr/lib/crystal/` (root-owned binaries), `/usr/bin/crystal-session`,
  `/usr/share/wayland-sessions/crystal.desktop`
- PAM services `crystal-greeter`, `crystal-greeter-greeter`,
  `crystal-greeter-autologin`, `crystal-lock`, `crystal-fingerprint`
- `crystal-greeter` sysusers, tmpfiles and systemd unit
- `/usr/share/xdg-desktop-portal/{portals/crystal.portal,portals/crystal-capture.portal,crystal-portals.conf}`
  and `/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.crystal.capture.service`
- `/usr/lib/crystal/crystal-capture` must stay root-owned: the compositor
  starts only that binary, with its own connection, for screen pixels
  (`crystal_capture_v1`); the D-Bus service runs it only to ask the
  compositor
- `/var/lib/crystal-greeter/setup-done`: written once first-run setup has
  made the first account (the greeter offers setup only while no person's
  account exists and this file is missing)
- No `71-crystal-input.rules`: under crystal-greeter the session's root
  worker opens `/dev/input/event*` for its compositor while the session's
  VT is on screen (descriptor 3, `CRYSTAL_INPUT_FD`), and revokes every
  descriptor it gave out (`EVIOCREVOKE`) when another VT comes up. The
  device nodes stay `root:input` 0660, so no other process of the user can
  read the keyboard, and nothing opened survives a switch. Only the
  `crystal` session and the login screen get the broker. `--system`
  without the greeter (greetd and other display managers) installs the rule
  instead, which lets any process of the active user read every key (a
  known limit under other display managers: they hand Crystal no input
  devices, and Crystal uses no logind API to take them). `--system` on a
  machine where crystal-greeter is enabled never installs it; an install
  that turns the greeter on removes it (an ACL already given stays
  until the next reboot). The seat-ACL paragraph below applies only
  then.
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

Accounts get the `video` group (backlight, power modes, sleep through
`90-crystal-power.rules`): `crystal-admin add-user` adds it, and on Crystal
Linux `crystal-linux-accounts.service` adds it to older accounts at boot.
They do not get `input`: keyboards and mice come from the seat ACL, which
only the foreground session holds, so a background session cannot open
them. The ACL governs opening only: a descriptor opened while the session
was in front keeps reading after a VT switch, since logind revokes only
descriptors it handed out itself. crystal-comp closes its devices when its
VT goes to the background; other processes of the same user are not
covered.

## Installing from the source tree

```sh
session/install.sh                    # release build into ~/.local/lib/crystal
session/install.sh --system           # also wayland-sessions, portals, power udev rules,
                                      # the Polkit helper, and the unlock PAM services (sudo)
session/install.sh --greeter          # root-owned install in /usr/lib/crystal (the list above)
session/install.sh --enable-greeter   # same, then disable the current display manager and
                                      # enable crystal-greeter.service (reboot to switch)
session/debug_install.sh              # debug build with session logging, same flags
```

- The login manager starts `crystal-session`, which runs the DRM backend
  and logs to `~/.local/state/crystal/session.log` (the previous run is kept
  as `session.log.old`). The personal install (`~/.local/lib/crystal`) wins
  over `/usr/lib/crystal`, so development builds keep working under the
  greeter.
- On an x86-64-v3 CPU (AVX2, FMA, BMI2) the build targets that level into
  `target/x86-64-v3`: software frames take about a third less time with
  identical pixels. The level is saved as `~/.local/lib/crystal/cpu-level`,
  and `crystal-session` refuses that install on an older CPU.
  `CRYSTAL_CPU_LEVEL=baseline` builds for any x86-64 CPU.
- **Root-owned binaries.** `crystal-admin`, `crystal-capture`, and the
  accessibility consumers work only from a root-owned install whose every
  parent directory is root-owned and not group- or world-writable
  (`/usr/lib/crystal`). The personal install gets no consumers and no
  Crystal-app trust (`accessibility_agent_spec.md`, H1); for development
  only, `crystal-comp --insecure-dev-consumers` lifts the check with a
  warning. `--system` and `--greeter` always put `crystal-admin` in
  `/usr/lib/crystal`; without it Refract's administrator controls say so.
- Back to greetd: `sudo systemctl disable crystal-greeter.service && sudo
  systemctl enable greetd.service`, then `session/install.sh --system` for
  `71-crystal-input.rules` (input through the seat ACL, readable by any
  process of the active user). Under greetd, add the `pam_gnome_keyring.so`
  lines to `/etc/pam.d/greetd`.

## crystal-greeter

A small root daemon (`crystal-greeter.service`, aliased to
`display-manager.service`). It runs the login screen as the unprivileged
`crystal-greeter` user in a logind greeter session (`crystal-comp --kiosk
crystal-greeter --ui` on VT 1), so the screen never sees a person's
session.

- Passwords go through PAM service `crystal-greeter`, including expired
  passwords and any other prompt PAM asks. The session opens through
  `pam_systemd` and starts the chosen `wayland-sessions` entry through the
  person's login shell, as the account PAM settled on (`PAM_USER`, which
  LDAP or `pam_mapuser` may map from the name typed). The last person and
  each person's installed session ID are kept in
  `/var/lib/crystal-greeter/state`, replaced atomically.
- The login screen lists the accounts NSS enumerates; **Someone else…**
  takes a typed user name for accounts it does not list (LDAP, SSSD,
  systemd-homed). It shows only pictures the daemon read as their owner
  and staged in `/run/crystal-greeter`; it never opens users' files.
- The VT is hung up (`vhangup`) before a session gets it and after the
  session ends, so nothing left from a previous session keeps a
  descriptor to it; it goes back to root if the session cannot start.
- While someone is selected, a second worker runs `crystal-fingerprint`
  (`pam_fprintd`) beside the password; either logs in. `crystal-greeter`
  and `crystal-lock` ask a registered FIDO2 key (`pam_u2f`) or smart card
  (`pam_pkcs11`) first. Missing modules are skipped.
- `pam_gnome_keyring` unlocks the login keyring with the password; after a
  key, card, fingerprint, or automatic login, the keyring asks on first use.
- Automatic login is `autologin = USER` in `/etc/crystal/greeter.conf`, set
  by Refract through `crystal-admin` (`crystal-greeter --set autologin
  USER|none`). It applies once per boot.
- Administrator changes in Refract run `pkexec /usr/lib/crystal/crystal-admin
  ACTION`; Polkit matches `org.crystal.admin.policy`, the shell's agent
  asks for an administrator, and the helper checks every argument.
- The daemon sleeps in `poll`. Starting the login screen or a session
  (`pam_open_session`, which may mount a network home) runs in that
  session's worker while the daemon keeps serving the other sessions; a
  session that has not started after 2 minutes is stopped and the login
  screen comes back. Its other timer is the restart back-off for a login
  screen that keeps crashing or does not start.
- Installing an update does not restart the daemon: it starts its workers
  and the login screen from the path it was started from, so logging out
  shows the new login screen.

## Crystal Linux

`distro/` builds Crystal Linux: an immutable, image-based Arch with mkosi
(`distro/README.md`). It takes the packages above, minus the optional
rows, which become mkosi profiles (`cjk`, `input-method`, `printing`,
`security-keys`, `network-shares`, `calendar`, and `nvidia` for
`vulkan-nouveau` with its firmware). On top of the list it adds
only what an image-based system needs: `linux`, `linux-firmware` (without
`-nvidia`),
microcode, `sof-firmware`, `cryptsetup`, `tpm2-tss`, `btrfs-progs`,
`zram-generator`, `nftables`, `mesa` with `vulkan-intel` and
`vulkan-radeon`, and the tools `crystal-update` uses to rebuild the image
from Arch's repositories (`mkosi`, `pacman`, `erofs-utils`, `systemd-ukify`,
`dosfstools`, `mtools`, `cpio`, `zstd`, `openssl`). It has no `sudo`
(`run0`) and no `sshd`.

- `/usr` is read-only erofs under signed dm-verity, in A/B slots.
  `crystal-update` rebuilds the image on the machine from Arch's own mirror,
  signs it with the TPM-sealed image key, and systemd-sysupdate installs
  it. `crystal-admin system-upgrade` starts it, and `remove-package`
  refuses. The image has no pacman database, so it carries its package list
  in `/usr/lib/crystal-linux/packages` (`mkosi.postinst.chroot`), and
  `crystal-update` writes the staged image's list to
  `/var/lib/crystal-linux/staged`; Refract compares them with Arch's
  repositories to list updates. `/etc`, `/var` and `/home` share one LUKS2
  root partition, made on first boot and sealed to the TPM by the UKI's
  signed PCR 11 policy.
- `distro/stage-crystal.sh` installs the files from "Files the installer
  adds" at vendor paths: PAM in `/usr/lib/pam.d`, udev rules in
  `/usr/lib/udev/rules.d`. Keep it in step with `session/install-common.sh`.
- `/etc` starts empty. Image configuration is linked from
  `/usr/share/factory/etc`. Only `/etc/crystal/greeter.conf` is copied,
  because `crystal-admin` edits it.
- First-run setup happens at the login screen (`systemd.firstboot=no`).
  Root has no password.
- **The first administrator.** Until the first account exists and
  `/var/lib/crystal-greeter/setup-done` is written, whoever is at the
  keyboard can create an administrator from the login screen. So can the
  greeter user's processes: a compromised login screen holds that power
  too. This is intended (the person installing the machine owns it) but it
  means a machine must not be left at first-run setup where others can
  reach it. The daemon applies setup requests only while no person's
  account exists and the marker is missing, so once set up, the login
  screen can never create accounts.
