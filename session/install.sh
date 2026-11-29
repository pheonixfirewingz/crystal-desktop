#!/bin/sh
# Builds Crystal in release mode and installs it as a login session for the
# current user. Re-run after pulling changes; the running session keeps its
# own copy of the binaries until you log out.
#
#   session/install.sh           build, install binaries and launcher
#   session/install.sh --system  also register the session with the greeter
#                                (writes /usr/share/wayland-sessions, sudo)
#   session/install.sh --greeter also install Crystal system-wide in
#                                /usr/lib/crystal with its login manager,
#                                crystal-greeter (sudo; see the end of the
#                                output to switch from greetd)
#
# On a CPU with x86-64-v3 (AVX2, FMA, BMI2) the build targets it: software
# rendering runs about a third faster, with the same pixels. The level is
# recorded in the install, and crystal-session will not start it on a CPU
# without it. CRYSTAL_CPU_LEVEL=baseline builds for any x86-64 CPU.
#
# This install is user-writable, so the compositor starts no accessibility
# consumer (screen reader, agent) from it and counts none of its executables
# as Crystal apps: any process of the user could replace them. A secure
# install is root-owned and not group- or world-writable, such as
# /usr/lib/crystal (plan/accessibility_agent_spec.md, H1).
set -eu
cd "$(dirname "$0")/.."
bins="crystal-comp crystal-shell crystal-lattice crystal-refract crystal-onyx crystal-beryl crystal-quartz crystal-greeter"
root="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"

# The x86-64-v3 feature flags as /proc/cpuinfo names them (abm is LZCNT).
cpu_has_v3() {
    [ "$(uname -m)" = x86_64 ] || return 1
    flags=" $(grep -m 1 '^flags' /proc/cpuinfo 2>/dev/null) "
    for flag in avx avx2 bmi1 bmi2 f16c fma movbe abm xsave; do
        case "$flags" in *" $flag "*) ;; *) return 1 ;; esac
    done
}
level="${CRYSTAL_CPU_LEVEL:-}"
[ -z "$level" ] && cpu_has_v3 && level=x86-64-v3
[ "$level" = baseline ] && level=""
if [ -n "$level" ]; then
    # Its own target directory, so development builds are not rebuilt.
    RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=$level" \
        cargo build --release --target-dir "$root/$level" $(for b in $bins; do printf ' -p %s' "$b"; done)
    target="$root/$level/release"
else
    cargo build --release $(for b in $bins; do printf ' -p %s' "$b"; done)
    target="$root/release"
fi

lib="$HOME/.local/lib/crystal"
mkdir -p "$lib.new" "$HOME/.local/bin"
for b in $bins; do install -m 755 "$target/$b" "$lib.new/$b"; done
[ -n "$level" ] && echo "$level" >"$lib.new/cpu-level"
# Swap the whole directory so a half-copied install never runs.
rm -rf "$lib.old"; [ -d "$lib" ] && mv "$lib" "$lib.old"; mv "$lib.new" "$lib"; rm -rf "$lib.old"
install -m 755 session/crystal-session "$HOME/.local/bin/crystal-session"
install -m 755 session/crystal-vt-test "$HOME/.local/bin/crystal-vt-test"
# Release installs run without session logging; use session/debug_install.sh to enable it.
rm -f "${XDG_STATE_HOME:-$HOME/.local/state}/crystal/debug"
echo "installed ${level:-baseline x86-64} build to $lib and $HOME/.local/bin/crystal-session"
echo "note: a user-writable install runs no accessibility consumers (needs a root-owned install, e.g. /usr/lib/crystal)"

if [ "${1:-}" = "--system" ]; then
    sed "s|@SESSION@|$HOME/.local/bin/crystal-session|" session/crystal.desktop |
        sudo install -m 644 /dev/stdin /usr/share/wayland-sessions/crystal.desktop
    echo "registered /usr/share/wayland-sessions/crystal.desktop"
    sudo install -Dm 644 session/crystal.portal /usr/share/xdg-desktop-portal/portals/crystal.portal
    sudo install -Dm 644 session/crystal-portals.conf /usr/share/xdg-desktop-portal/crystal-portals.conf
    echo "installed the Crystal settings portal backend"
    sudo install -m 644 session/90-crystal-power.rules /etc/udev/rules.d/90-crystal-power.rules
    sudo udevadm control --reload-rules >/dev/null 2>&1 || true
    sudo udevadm trigger --subsystem-match=backlight --subsystem-match=power_supply >/dev/null 2>&1 || true
    if [ -e /sys/power/state ]; then
        sudo chgrp video /sys/power/state && sudo chmod g+w /sys/power/state
    fi
    echo "installed /etc/udev/rules.d/90-crystal-power.rules (video group)"
fi

if [ "${1:-}" = "--greeter" ]; then
    # The login manager runs as root, so everything it starts comes from a
    # root-owned, read-only install.
    sudo install -d -m 755 /usr/lib/crystal
    for b in $bins; do sudo install -m 755 "$target/$b" "/usr/lib/crystal/$b"; done
    [ -n "$level" ] && echo "$level" | sudo install -m 644 /dev/stdin /usr/lib/crystal/cpu-level
    sudo install -m 755 session/crystal-session /usr/bin/crystal-session
    # Refract runs `sudo crystal-greeter --set autologin …` from a trusted path.
    sudo ln -sf /usr/lib/crystal/crystal-greeter /usr/bin/crystal-greeter
    sed "s|@SESSION@|/usr/bin/crystal-session|" session/crystal.desktop |
        sudo install -Dm 644 /dev/stdin /usr/share/wayland-sessions/crystal.desktop
    for service in crystal-greeter crystal-greeter-greeter crystal-greeter-autologin; do
        sudo install -m 644 "session/greeter/$service.pam" "/etc/pam.d/$service"
    done
    sudo install -Dm 644 session/greeter/crystal-greeter.sysusers /usr/lib/sysusers.d/crystal-greeter.conf
    sudo install -Dm 644 session/greeter/crystal-greeter.tmpfiles /usr/lib/tmpfiles.d/crystal-greeter.conf
    sudo systemd-sysusers crystal-greeter.conf
    sudo systemd-tmpfiles --create crystal-greeter.conf
    [ -f /etc/crystal/greeter.conf ] ||
        sudo install -Dm 644 session/greeter/greeter.conf /etc/crystal/greeter.conf
    sudo install -Dm 644 session/greeter/crystal-greeter.service /usr/lib/systemd/system/crystal-greeter.service
    sudo install -Dm 644 session/crystal.portal /usr/share/xdg-desktop-portal/portals/crystal.portal
    sudo install -Dm 644 session/crystal-portals.conf /usr/share/xdg-desktop-portal/crystal-portals.conf
    sudo install -m 644 session/90-crystal-power.rules /etc/udev/rules.d/90-crystal-power.rules
    sudo udevadm control --reload-rules >/dev/null 2>&1 || true
    sudo udevadm trigger --subsystem-match=backlight --subsystem-match=power_supply >/dev/null 2>&1 || true
    if [ -e /sys/power/state ]; then
        sudo chgrp video /sys/power/state && sudo chmod g+w /sys/power/state
    fi
    sudo systemctl daemon-reload
    echo "installed Crystal to /usr/lib/crystal with crystal-greeter.service"
    echo "switch to it (replaces greetd):"
    echo "    sudo systemctl disable greetd.service && sudo systemctl enable crystal-greeter.service && reboot"
    echo "go back:"
    echo "    sudo systemctl disable crystal-greeter.service && sudo systemctl enable greetd.service && reboot"
fi
