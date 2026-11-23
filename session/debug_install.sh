#!/bin/sh
# Builds Crystal in debug mode, enables session debug logging, and installs it
# as a login session for the current user. Re-run `session/install.sh` to
# switch back to optimized release binaries with logging disabled.
#
#   session/debug_install.sh           build debug binaries, enable logging
#   session/debug_install.sh --system  also register the session with the greeter
#                                      (writes /usr/share/wayland-sessions, sudo)
set -eu
cd "$(dirname "$0")/.."
bins="crystal-comp crystal-shell crystal-lattice crystal-refract crystal-onyx crystal-beryl crystal-quartz"
cargo build $(for b in $bins; do printf ' -p %s' "$b"; done)
target="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug"

lib="$HOME/.local/lib/crystal"
state="${XDG_STATE_HOME:-$HOME/.local/state}/crystal"
mkdir -p "$lib.new" "$HOME/.local/bin" "$state"
for b in $bins; do install -m 755 "$target/$b" "$lib.new/$b"; done
# Swap the whole directory so a half-copied install never runs.
rm -rf "$lib.old"; [ -d "$lib" ] && mv "$lib" "$lib.old"; mv "$lib.new" "$lib"; rm -rf "$lib.old"
install -m 755 session/crystal-session "$HOME/.local/bin/crystal-session"
install -m 755 session/crystal-vt-test "$HOME/.local/bin/crystal-vt-test"
: >"$state/debug"
echo "installed debug build to $lib and enabled logging ($state/debug)"

if [ "${1:-}" = "--system" ]; then
    sed "s|@SESSION@|$HOME/.local/bin/crystal-session|" session/crystal.desktop |
        sudo install -m 644 /dev/stdin /usr/share/wayland-sessions/crystal.desktop
    echo "registered /usr/share/wayland-sessions/crystal.desktop"
fi
