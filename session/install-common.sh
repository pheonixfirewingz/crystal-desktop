#!/bin/sh
# Shared helpers for session/install.sh and session/debug_install.sh.
# Sourced with cwd at the crystal-desktop workspace root.

CRYSTAL_BINS="crystal-comp crystal-shell crystal-lattice crystal-refract crystal-onyx crystal-beryl crystal-opal crystal-quartz crystal-greeter crystal-admin crystal-capture crystal-reader crystal-ime crystal-agent crystal-atspi"

crystal_install_usage() {
    script="$1"
    cat <<EOF
Usage: $script [OPTIONS]

  (no flags)        Build and install to ~/.local/lib/crystal and ~/.local/bin
  --system          Also install wayland-sessions entry, portal backend,
                    power udev rules, and Refract's Polkit helper (sudo)
  --greeter         Also install Crystal root-owned in /usr/lib/crystal with
                    crystal-greeter, PAM, sysusers, tmpfiles, systemd unit,
                    portal backend, and power udev rules (sudo)
  --enable-greeter  Implies --greeter, and switches the enabled display manager
                    to crystal-greeter.service (sudo; does not reboot)
  --switch-greeter  Alias for --enable-greeter
  -h, --help        Show this help
EOF
}

# Parses CLI flags into INSTALL_SYSTEM, INSTALL_GREETER, and ENABLE_GREETER.
crystal_parse_install_args() {
    script="$1"
    shift
    INSTALL_SYSTEM=0
    INSTALL_GREETER=0
    ENABLE_GREETER=0
    for arg in "$@"; do
        case "$arg" in
            --system)
                INSTALL_SYSTEM=1
                ;;
            --greeter)
                INSTALL_GREETER=1
                ;;
            --enable-greeter|--switch-greeter)
                INSTALL_GREETER=1
                ENABLE_GREETER=1
                ;;
            -h|--help)
                crystal_install_usage "$script"
                exit 0
                ;;
            *)
                echo "$script: unknown option: $arg" >&2
                crystal_install_usage "$script" >&2
                exit 2
                ;;
        esac
    done
}

# The /proc/cpuinfo flags a build for an x86-64 level needs (abm is LZCNT, pni
# is SSE3); fails for a level Crystal does not build. Keep in step with
# session/crystal-session.
crystal_level_flags() {
    v2="cx16 lahf_lm pni popcnt sse4_1 sse4_2 ssse3"
    v3="$v2 abm avx avx2 bmi1 bmi2 f16c fma movbe xsave"
    case "$1" in
        x86-64-v2) echo "$v2" ;;
        x86-64-v3) echo "$v3" ;;
        x86-64-v4) echo "$v3 avx512bw avx512cd avx512dq avx512f avx512vl" ;;
        *) return 1 ;;
    esac
}

# Whether this CPU can run a build for the level.
crystal_cpu_has() {
    needed="$(crystal_level_flags "$1")" || return 1
    [ "$(uname -m)" = x86_64 ] || return 1
    flags=" $(grep -m 1 '^flags' /proc/cpuinfo 2>/dev/null) "
    for flag in $needed; do
        case "$flags" in *" $flag "*) ;; *) return 1 ;; esac
    done
}

# Installs binaries and session wrappers into the current user's ~/.local.
crystal_install_user() {
    target="$1"
    level="$2"
    lib="$HOME/.local/lib/crystal"
    mkdir -p "$lib.new" "$HOME/.local/bin"
    for b in $CRYSTAL_BINS; do
        install -m 755 "$target/$b" "$lib.new/$b"
    done
    [ -n "$level" ] && echo "$level" >"$lib.new/cpu-level"
    # Swap the whole directory so a half-copied install never runs.
    rm -rf "$lib.old"
    [ -d "$lib" ] && mv "$lib" "$lib.old"
    mv "$lib.new" "$lib"
    rm -rf "$lib.old"
    # A running session's binaries now resolve to $lib.old/<name> (deleted),
    # and they find their siblings (apps, shell, helpers) next to that path.
    # Point it at the new install so the session keeps launching apps.
    ln -sn "$(basename "$lib")" "$lib.old"
    install -m 755 session/crystal-session "$HOME/.local/bin/crystal-session"
    install -m 755 session/crystal-vt-test "$HOME/.local/bin/crystal-vt-test"
    # AI clients start the AI connection as `crystal-agent` (an MCP server).
    ln -sf "$lib/crystal-agent" "$HOME/.local/bin/crystal-agent"
    crystal_install_opal_entry "$lib" "$HOME/.local/share/applications" ""
    crystal_install_lattice_entry "$lib" "$HOME/.local/share/applications" ""
}

# Opal's desktop entry, so xdg-open and Refract's Default Apps can open
# pictures with it. $1 is the binary's directory, $2 the applications
# directory, $3 "sudo" for a system install.
crystal_install_opal_entry() {
    sed "s|@LIB@|$1|g" session/crystal.opal.desktop >"${TMPDIR:-/tmp}/crystal.opal.desktop.$$"
    $3 install -Dm 644 "${TMPDIR:-/tmp}/crystal.opal.desktop.$$" "$2/crystal.opal.desktop"
    rm -f "${TMPDIR:-/tmp}/crystal.opal.desktop.$$"
}

# Lattice's desktop entry, so xdg-open (used by games and apps like Minecraft
# for "Open Folder") and Refract's Default Apps can open directories with it.
crystal_install_lattice_entry() {
    sed "s|@LIB@|$1|g" session/crystal.lattice.desktop >"${TMPDIR:-/tmp}/crystal.lattice.desktop.$$"
    $3 install -Dm 644 "${TMPDIR:-/tmp}/crystal.lattice.desktop.$$" "$2/crystal.lattice.desktop"
    rm -f "${TMPDIR:-/tmp}/crystal.lattice.desktop.$$"
    if [ -z "$3" ] && command -v xdg-mime >/dev/null 2>&1; then
        if [ -z "$(xdg-mime query default inode/directory 2>/dev/null)" ]; then
            xdg-mime default crystal.lattice.desktop inode/directory 2>/dev/null || true
        fi
    fi
}

# Installs Refract's root helper and its Polkit actions. pkexec trusts only a
# root-owned path, so the helper lives in /usr/lib/crystal even for a
# user-writable install.
crystal_install_admin_helper() {
    target="$1"
    sudo install -d -m 755 /usr/lib/crystal
    sudo install -m 755 "$target/crystal-admin" /usr/lib/crystal/crystal-admin.new
    sudo mv -f /usr/lib/crystal/crystal-admin.new /usr/lib/crystal/crystal-admin
    sudo install -Dm 644 session/org.crystal.admin.policy /usr/share/polkit-1/actions/org.crystal.admin.policy
    sudo install -Dm 644 session/50-crystal-timezone.rules /usr/share/polkit-1/rules.d/50-crystal-timezone.rules
    sudo install -Dm 644 session/90-crystal-geoclue.conf /etc/geoclue/conf.d/90-crystal.conf
    echo "installed /usr/lib/crystal/crystal-admin and its Polkit actions and rules"
}

# PAM services for the lock screen (password, security key, smart card) and
# for fingerprint login and unlock.
crystal_install_unlock_pam() {
    for service in crystal-lock crystal-fingerprint; do
        sudo install -Dm 644 "session/greeter/$service.pam" "/etc/pam.d/$service"
    done
    echo "installed PAM services crystal-lock and crystal-fingerprint"
}

# Installs the Crystal portal backend (`xdg-desktop-portal-crystal` and
# `crystal-capture`) and power/backlight udev rules. Callers pass 0 whenever
# crystal-greeter is (or is about to be) the enabled display manager. With $1 = 0 (crystal-greeter
# is the display manager), input devices get no seat ACL: the greeter's root
# worker hands the compositor its devices and revokes them on a VT switch, so
# no other process of the user can read the keyboard. With $1 = 1 (another
# display manager starts Crystal), 71-crystal-input.rules adds them to the seat
# ACL, which every process of the active user can then read.
crystal_install_system_extras() {
    input_acl="${1:-1}"
    sudo install -Dm 644 session/crystal.portal /usr/share/xdg-desktop-portal/portals/crystal.portal
    sudo install -Dm 644 session/crystal-portals.conf /usr/share/xdg-desktop-portal/crystal-portals.conf
    sudo install -Dm 644 session/crystal-capture.portal /usr/share/xdg-desktop-portal/portals/crystal-capture.portal
    sudo install -Dm 644 session/org.freedesktop.impl.portal.desktop.crystal.capture.service \
        /usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.crystal.capture.service
    echo "installed the Crystal portal backend"
    if [ "$input_acl" -eq 1 ]; then
        sudo install -Dm 644 session/71-crystal-input.rules /etc/udev/rules.d/71-crystal-input.rules
    else
        sudo rm -f /etc/udev/rules.d/71-crystal-input.rules
    fi
    sudo install -Dm 644 session/90-crystal-power.rules /etc/udev/rules.d/90-crystal-power.rules
    sudo udevadm control --reload-rules >/dev/null 2>&1 || true
    sudo udevadm trigger --subsystem-match=input >/dev/null 2>&1 || true
    sudo udevadm trigger --subsystem-match=backlight --subsystem-match=power_supply --subsystem-match=platform-profile --subsystem-match=cpu >/dev/null 2>&1 || true
    if [ -e /sys/power/state ]; then
        sudo chgrp video /sys/power/state && sudo chmod g+w /sys/power/state
    fi
    if [ "$input_acl" -eq 1 ]; then
        echo "installed /etc/udev/rules.d/71-crystal-input.rules (input for the active session;"
        echo "    any process of that user can read the keyboard: crystal-greeter avoids this)"
    else
        echo "removed /etc/udev/rules.d/71-crystal-input.rules: crystal-greeter hands Crystal its input"
        echo "    devices (an ACL already given stays until the next reboot)"
    fi
    echo "installed /etc/udev/rules.d/90-crystal-power.rules (video group)"
    case " $(id -nG 2>/dev/null) " in
        *" video "*) ;;
        *) echo "note: ${USER:-your user} is not in the video group (run: sudo usermod -aG video ${USER:-\$USER})" ;;
    esac
}

# Registers /usr/share/wayland-sessions/crystal.desktop pointing to $1.
crystal_install_wayland_session() {
    session_exec="$1"
    sed "s|@SESSION@|$session_exec|" session/crystal.desktop |
        sudo install -Dm 644 /dev/stdin /usr/share/wayland-sessions/crystal.desktop
    echo "registered /usr/share/wayland-sessions/crystal.desktop ($session_exec)"
}

# Installs the root-owned system copy in /usr/lib/crystal and crystal-greeter.
crystal_install_greeter() {
    target="$1"
    level="$2"
    enable_greeter="$3"

    # The login manager runs as root, so everything it starts comes from a
    # root-owned, read-only install. Replace each binary atomically inside
    # /usr/lib/crystal so a running crystal-greeter keeps its directory inode.
    sudo install -d -m 755 /usr/lib/crystal
    for b in $CRYSTAL_BINS; do
        sudo install -m 755 "$target/$b" "/usr/lib/crystal/$b.new"
        sudo mv -f "/usr/lib/crystal/$b.new" "/usr/lib/crystal/$b"
    done
    if [ -n "$level" ]; then
        echo "$level" | sudo install -m 644 /dev/stdin /usr/lib/crystal/cpu-level
    else
        sudo rm -f /usr/lib/crystal/cpu-level
    fi

    sudo install -m 755 session/crystal-session /usr/bin/crystal-session
    crystal_install_opal_entry /usr/lib/crystal /usr/share/applications sudo
    crystal_install_lattice_entry /usr/lib/crystal /usr/share/applications sudo
    # `crystal-greeter --set` (run by Refract's root helper) from a trusted path.
    sudo ln -sf /usr/lib/crystal/crystal-greeter /usr/bin/crystal-greeter
    # AI clients start the AI connection as `crystal-agent` (an MCP server).
    sudo ln -sf /usr/lib/crystal/crystal-agent /usr/bin/crystal-agent
    crystal_install_wayland_session /usr/bin/crystal-session

    for service in crystal-greeter crystal-greeter-greeter crystal-greeter-autologin; do
        sudo install -Dm 644 "session/greeter/$service.pam" "/etc/pam.d/$service"
    done
    crystal_install_unlock_pam
    sudo install -Dm 644 session/greeter/crystal-greeter.sysusers /usr/lib/sysusers.d/crystal-greeter.conf
    sudo install -Dm 644 session/greeter/crystal-greeter.tmpfiles /usr/lib/tmpfiles.d/crystal-greeter.conf
    if command -v systemd-sysusers >/dev/null 2>&1; then
        sudo systemd-sysusers crystal-greeter.conf
    elif ! id -u crystal-greeter >/dev/null 2>&1; then
        sudo useradd -r -s /usr/bin/nologin -d /var/lib/crystal-greeter -G video,input crystal-greeter
    fi
    if command -v systemd-tmpfiles >/dev/null 2>&1; then
        sudo systemd-tmpfiles --create crystal-greeter.conf
    else
        sudo install -d -m 0750 -o crystal-greeter -g crystal-greeter /var/lib/crystal-greeter
    fi
    [ -f /etc/crystal/greeter.conf ] ||
        sudo install -Dm 644 session/greeter/greeter.conf /etc/crystal/greeter.conf
    if [ -d /usr/lib/systemd/system ] || command -v systemctl >/dev/null 2>&1; then
        sudo install -Dm 644 session/greeter/crystal-greeter.service /usr/lib/systemd/system/crystal-greeter.service
    fi

    sudo install -Dm 644 session/org.crystal.admin.policy /usr/share/polkit-1/actions/org.crystal.admin.policy
    sudo install -Dm 644 session/50-crystal-timezone.rules /usr/share/polkit-1/rules.d/50-crystal-timezone.rules
    sudo install -Dm 644 session/90-crystal-geoclue.conf /etc/geoclue/conf.d/90-crystal.conf
    # Input devices need a seat ACL only while another display manager
    # starts Crystal.
    if [ "$enable_greeter" -eq 1 ] || (command -v systemctl >/dev/null 2>&1 && systemctl is-enabled --quiet crystal-greeter.service 2>/dev/null); then
        crystal_install_system_extras 0
    else
        crystal_install_system_extras 1
    fi
    if ! command -v systemctl >/dev/null 2>&1; then
        echo "installed Crystal to /usr/lib/crystal (non-systemd init: configure /usr/lib/crystal/crystal-greeter in your init manager)"
        return
    fi
    sudo systemctl daemon-reload
    echo "installed Crystal to /usr/lib/crystal with crystal-greeter.service"

    prev_dm="$(readlink -f /etc/systemd/system/display-manager.service 2>/dev/null || true)"
    prev_dm="${prev_dm##*/}"
    if [ "$enable_greeter" -eq 1 ]; then
        if [ -n "$prev_dm" ] && [ "$prev_dm" != "crystal-greeter.service" ]; then
            sudo systemctl disable "$prev_dm"
            echo "disabled $prev_dm"
        fi
        sudo systemctl enable --force crystal-greeter.service
        echo "enabled crystal-greeter.service (reboot to start it)"
        if [ -n "$prev_dm" ] && [ "$prev_dm" != "crystal-greeter.service" ]; then
            echo "go back:"
            echo "    sudo systemctl disable crystal-greeter.service && sudo systemctl enable $prev_dm && reboot"
            echo "    (then session/install.sh --system restores 71-crystal-input.rules for $prev_dm)"
        fi
    elif systemctl is-enabled --quiet crystal-greeter.service 2>/dev/null; then
        echo "crystal-greeter.service is already enabled (updates apply on next reboot)"
    else
        old_dm="${prev_dm:-greetd.service}"
        echo "switch to it (replaces $old_dm):"
        echo "    sudo systemctl disable $old_dm && sudo systemctl enable crystal-greeter.service && reboot"
        echo "or re-run with --enable-greeter"
        echo "go back:"
        echo "    sudo systemctl disable crystal-greeter.service && sudo systemctl enable $old_dm && reboot"
    fi
}

# Dispatches --system / --greeter / --enable-greeter after user install.
crystal_finish_install() {
    target="$1"
    level="$2"
    if [ "$INSTALL_GREETER" -eq 1 ]; then
        crystal_install_greeter "$target" "$level" "$ENABLE_GREETER"
    elif [ "$INSTALL_SYSTEM" -eq 1 ]; then
        crystal_install_wayland_session "$HOME/.local/bin/crystal-session"
        crystal_install_admin_helper "$target"
        crystal_install_unlock_pam
        # Never re-add the seat ACL while crystal-greeter is the display
        # manager: it would let every process of the user read the keyboard.
        if command -v systemctl >/dev/null 2>&1 && systemctl is-enabled --quiet crystal-greeter.service 2>/dev/null; then
            crystal_install_system_extras 0
        else
            crystal_install_system_extras 1
        fi
    fi
}
