#!/bin/sh
# Builds Crystal in release mode and installs it as a login session for the
# current user. Re-run after pulling changes; the running session keeps its
# own copy of the binaries until you log out.
#
#   session/install.sh                  build, install binaries and launcher
#   session/install.sh --system         also register wayland-sessions, portal,
#                                       and power udev rules (sudo)
#   session/install.sh --greeter        also install Crystal root-owned in
#                                       /usr/lib/crystal with crystal-greeter
#                                       (sudo; prints how to switch DMs)
#   session/install.sh --enable-greeter implies --greeter, and switches the
#                                       enabled display manager to
#                                       crystal-greeter.service (sudo)
#
# The build targets the best x86-64 level this CPU has, up to x86-64-v3
# (AVX2): software rendering then uses its vector instructions
# (crates/crystal-sys/src/simd.rs) and draws the same pixels sooner. The
# level is recorded in the install, and crystal-session will not start it on
# a CPU without it. CRYSTAL_CPU_LEVEL picks one: baseline (any CPU),
# x86-64-v2, x86-64-v3, or x86-64-v4 (AVX-512, never picked by itself).
#
# This install is user-writable, so the compositor starts no accessibility
# consumer (screen reader, agent) from it and counts none of its executables
# as Crystal apps: any process of the user could replace them. A secure
# install is root-owned and not group- or world-writable, such as
# /usr/lib/crystal (plan/accessibility.md, H1).
set -eu
cd "$(dirname "$0")/.."
# shellcheck source=session/install-common.sh
. ./session/install-common.sh

crystal_parse_install_args "session/install.sh" "$@"

root="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"

level="${CRYSTAL_CPU_LEVEL:-}"
if [ -z "$level" ]; then
    for candidate in x86-64-v3 x86-64-v2; do
        crystal_cpu_has "$candidate" && level="$candidate" && break
    done
fi
[ "$level" = baseline ] && level=""
if [ -n "$level" ] && ! crystal_cpu_has "$level"; then
    echo "install.sh: this CPU cannot run a CRYSTAL_CPU_LEVEL=$level build" >&2
    exit 2
fi
if [ -n "$level" ]; then
    # Its own target directory, so development builds are not rebuilt.
    # shellcheck disable=SC2046
    RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=$level" \
        cargo build --release --target-dir "$root/$level" $(for b in $CRYSTAL_BINS; do printf ' -p %s' "$b"; done)
    target="$root/$level/release"
else
    # shellcheck disable=SC2046
    cargo build --release $(for b in $CRYSTAL_BINS; do printf ' -p %s' "$b"; done)
    target="$root/release"
fi

crystal_install_user "$target" "$level"
# Release installs run without session logging; use session/debug_install.sh to enable it.
rm -f "${XDG_STATE_HOME:-$HOME/.local/state}/crystal/debug"
echo "installed ${level:-baseline $(uname -m)} build to $HOME/.local/lib/crystal and $HOME/.local/bin/crystal-session"
if [ "$INSTALL_GREETER" -eq 0 ]; then
    echo "note: a user-writable install runs no accessibility consumers (needs a root-owned install, e.g. /usr/lib/crystal)"
fi

crystal_finish_install "$target" "$level"
