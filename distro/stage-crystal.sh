#!/bin/sh
# Stages a root-owned Crystal install into DEST for the Crystal Linux image:
# the same files as `session/install.sh --greeter` (plan/linux_distro.md,
# "Files the installer adds"), at their vendor paths under /usr so they are
# sealed in the read-only /usr. Keep the two lists in step.
#
#   stage-crystal.sh TARGET_DIR LEVEL DEST
#
# TARGET_DIR holds the release binaries, LEVEL is "" or an x86-64 level.
set -eu
target="$1"
level="$2"
dest="$3"
cd "$(dirname "$0")/.."
# shellcheck source=../session/install-common.sh
. ./session/install-common.sh

lib="$dest/usr/lib/crystal"
install -d -m 755 "$lib"
for b in $CRYSTAL_BINS; do
    install -m 755 "$target/$b" "$lib/$b"
done
[ -n "$level" ] && echo "$level" >"$lib/cpu-level"

install -Dm 755 session/crystal-session "$dest/usr/bin/crystal-session"
ln -sf ../lib/crystal/crystal-greeter "$dest/usr/bin/crystal-greeter"
ln -sf ../lib/crystal/crystal-agent "$dest/usr/bin/crystal-agent"
install -d -m 755 "$dest/usr/share/applications"
sed "s|@LIB@|/usr/lib/crystal|g" session/crystal.opal.desktop >"$dest/usr/share/applications/crystal.opal.desktop"
sed "s|@LIB@|/usr/lib/crystal|g" session/crystal.lattice.desktop >"$dest/usr/share/applications/crystal.lattice.desktop"
install -d -m 755 "$dest/usr/share/wayland-sessions"
sed "s|@SESSION@|/usr/bin/crystal-session|; s|(LunaOS, dogfood build)|(Crystal Linux)|" \
    session/crystal.desktop >"$dest/usr/share/wayland-sessions/crystal.desktop"

# PAM: mkosi.postinst.chroot moves /etc/pam.d to /usr/lib/pam.d anyway.
for service in crystal-greeter crystal-greeter-greeter crystal-greeter-autologin crystal-lock crystal-fingerprint; do
    install -Dm 644 "session/greeter/$service.pam" "$dest/usr/lib/pam.d/$service"
done
install -Dm 644 session/greeter/crystal-greeter.sysusers "$dest/usr/lib/sysusers.d/crystal-greeter.conf"
install -Dm 644 session/greeter/crystal-greeter.tmpfiles "$dest/usr/lib/tmpfiles.d/crystal-greeter.conf"
install -Dm 644 session/greeter/crystal-greeter.service "$dest/usr/lib/systemd/system/crystal-greeter.service"
install -Dm 644 session/greeter/greeter.conf "$dest/etc/crystal/greeter.conf"

install -Dm 644 session/org.crystal.admin.policy "$dest/usr/share/polkit-1/actions/org.crystal.admin.policy"
install -Dm 644 session/50-crystal-timezone.rules "$dest/usr/share/polkit-1/rules.d/50-crystal-timezone.rules"
install -Dm 644 session/90-crystal-geoclue.conf "$dest/etc/geoclue/conf.d/90-crystal.conf"
install -Dm 644 session/crystal.portal "$dest/usr/share/xdg-desktop-portal/portals/crystal.portal"
install -Dm 644 session/crystal-capture.portal "$dest/usr/share/xdg-desktop-portal/portals/crystal-capture.portal"
install -Dm 644 session/crystal-portals.conf "$dest/usr/share/xdg-desktop-portal/crystal-portals.conf"
install -Dm 644 session/org.freedesktop.impl.portal.desktop.crystal.capture.service \
    "$dest/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.crystal.capture.service"
# No 71-crystal-input.rules: crystal-greeter's worker hands the compositor its
# input devices and revokes them on a VT switch, so they need no seat ACL.
install -Dm 644 session/90-crystal-power.rules "$dest/usr/lib/udev/rules.d/90-crystal-power.rules"
