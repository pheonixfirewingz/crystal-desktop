#!/bin/sh
# Builds Crystal in debug mode, enables session debug logging, and installs it
# as a login session for the current user. Re-run `session/install.sh` to
# switch back to optimized release binaries with logging disabled.
#
#   session/debug_install.sh                  build debug binaries, enable logging
#   session/debug_install.sh --system         also register wayland-sessions,
#                                             portal, and power udev rules (sudo)
#   session/debug_install.sh --greeter        also install debug binaries
#                                             root-owned in /usr/lib/crystal
#                                             with crystal-greeter (sudo)
#   session/debug_install.sh --enable-greeter implies --greeter, and switches
#                                             the enabled display manager to
#                                             crystal-greeter.service (sudo)
set -eu
cd "$(dirname "$0")/.."
# shellcheck source=session/install-common.sh
. ./session/install-common.sh

crystal_parse_install_args "session/debug_install.sh" "$@"

# shellcheck disable=SC2046
cargo build $(for b in $CRYSTAL_BINS; do printf ' -p %s' "$b"; done)
target="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug"

crystal_install_user "$target" ""
state="${XDG_STATE_HOME:-$HOME/.local/state}/crystal"
mkdir -p "$state"
: >"$state/debug"
echo "installed debug build to $HOME/.local/lib/crystal and enabled logging ($state/debug)"

crystal_finish_install "$target" ""
