#!/bin/sh
# Builds Crystal in release mode and installs it as a login session for the
# current user. Re-run after pulling changes; the running session keeps its
# own copy of the binaries until you log out.
#
#   session/install.sh           build, install binaries and launcher
#   session/install.sh --system  also register the session with the greeter
#                                (writes /usr/share/wayland-sessions, sudo)
set -eu
cd "$(dirname "$0")/.."
bins="crystal-comp crystal-shell crystal-lattice crystal-refract crystal-onyx crystal-beryl crystal-quartz"
cargo build --release $(for b in $bins; do printf ' -p %s' "$b"; done)
target="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/release"

lib="$HOME/.local/lib/crystal"
mkdir -p "$lib.new" "$HOME/.local/bin"
for b in $bins; do install -m 755 "$target/$b" "$lib.new/$b"; done
# Swap the whole directory so a half-copied install never runs.
rm -rf "$lib.old"; [ -d "$lib" ] && mv "$lib" "$lib.old"; mv "$lib.new" "$lib"; rm -rf "$lib.old"
install -m 755 session/crystal-session "$HOME/.local/bin/crystal-session"
install -m 755 session/crystal-vt-test "$HOME/.local/bin/crystal-vt-test"
# Release installs run without session logging; use session/debug_install.sh to enable it.
rm -f "${XDG_STATE_HOME:-$HOME/.local/state}/crystal/debug"
echo "installed to $lib and $HOME/.local/bin/crystal-session"

if [ "${1:-}" = "--system" ]; then
    sed "s|@SESSION@|$HOME/.local/bin/crystal-session|" session/crystal.desktop |
        sudo install -m 644 /dev/stdin /usr/share/wayland-sessions/crystal.desktop
    echo "registered /usr/share/wayland-sessions/crystal.desktop"
    sudo install -m 644 session/90-crystal-power.rules /etc/udev/rules.d/90-crystal-power.rules
    sudo udevadm control --reload-rules >/dev/null 2>&1 || true
    sudo udevadm trigger --subsystem-match=backlight >/dev/null 2>&1 || true
    if [ -e /sys/power/state ]; then
        sudo chgrp video /sys/power/state && sudo chmod g+w /sys/power/state
    fi
    echo "installed /etc/udev/rules.d/90-crystal-power.rules (video group)"
fi
