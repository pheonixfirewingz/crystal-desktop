#!/bin/sh
# Builds a Crystal Linux disk image in distro/mkosi.output/.
#
#   distro/build.sh [--profile NAME[,NAME...]] [--cpu-level LEVEL]
#                   [--tree-only DIR] [-- MKOSI_ARGS...]
#
#   --profile     optional features: cjk, input-method, printing, nvidia,
#                 security-keys, network-shares, calendar (mkosi.profiles/)
#   --cpu-level   build Crystal for x86-64-v2, -v3, or -v4 (default: any
#                 x86-64 CPU)
#   --tree-only DIR  stop after staging Crystal's files into DIR (for
#                 tools/push-crystal)
#
# Needs mkosi 26 or newer (MKOSI=/path/to/mkosi to pick one) and the image
# key: run `mkosi -C distro genkey` once, and keep distro/mkosi.key and
# distro/mkosi.crt safe. Only UKIs signed with that key unlock an installed
# system's disk without its recovery key.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
cd "$here/.."
# shellcheck source=../session/install-common.sh
. ./session/install-common.sh

profiles=""
level=""
tree_only=""
while [ $# -gt 0 ]; do
    case "$1" in
        --profile) profiles="$2"; shift 2 ;;
        --cpu-level) level="$2"; shift 2 ;;
        --tree-only) tree_only="$2"; shift 2 ;;
        --) shift; break ;;
        -h|--help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "build.sh: unknown option: $1" >&2; exit 2 ;;
    esac
done
[ "$level" = baseline ] && level=""
if [ -n "$level" ] && ! crystal_level_flags "$level" >/dev/null; then
    echo "build.sh: --cpu-level is baseline, x86-64-v2, x86-64-v3, or x86-64-v4" >&2
    exit 2
fi
[ -f "$here/mkosi.key" ] && [ -f "$here/mkosi.crt" ] || {
    echo "build.sh: no image key; run: mkosi -C distro genkey" >&2
    exit 1
}
if [ -n "${MKOSI:-}" ]; then
    mkosi="$MKOSI"
elif [ -x "$here/../.tools/bin/mkosi" ]; then
    mkosi="$here/../.tools/bin/mkosi"
else
    mkosi="mkosi"
fi

# 1. Crystal, release build.
root="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
# shellcheck disable=SC2046
if [ -n "$level" ]; then
    RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=$level" \
        cargo build --release --locked --target-dir "$root/$level" $(for b in $CRYSTAL_BINS; do printf ' -p %s' "$b"; done)
    target="$root/$level/release"
else
    cargo build --release --locked $(for b in $CRYSTAL_BINS; do printf ' -p %s' "$b"; done)
    target="$root/release"
fi

# 2. Staged tree that mkosi copies over the packages.
stage="${tree_only:-$here/mkosi.output/crystal-tree}"
rm -rf "$stage"
mkdir -p "$stage"
"$here/stage-crystal.sh" "$target" "$level" "$stage"

# 3. Geist and Geist Mono (SIL OFL; not in the Arch repos).
geist_version=1.10.0
geist_sha256=d1d0044f445342e257e83689207d38c0ebb027906b37f353d31ffb773af13232
geist_zip="$here/mkosi.cache/geist-font-v$geist_version.zip"
mkdir -p "$here/mkosi.cache"
if [ ! -f "$geist_zip" ]; then
    curl -fL --proto '=https' -o "$geist_zip.part" \
        "https://github.com/vercel/geist-font/releases/download/v$geist_version/geist-font-v$geist_version.zip"
    mv "$geist_zip.part" "$geist_zip"
fi
echo "$geist_sha256  $geist_zip" | sha256sum -c --quiet
fonts="$stage/usr/share/fonts/geist"
mkdir -p "$fonts"
# Only the variable faces Crystal loads (crystal-renderer font.rs).
python3 -I - "$geist_zip" "$fonts" <<'PY'
import os, sys, zipfile
names = ["geist-font/Geist/variable/Geist[wght].ttf",
         "geist-font/GeistMono/variable/GeistMono[wght].ttf",
         "geist-font/OFL.txt"]
with zipfile.ZipFile(sys.argv[1]) as z:
    for name in names:
        with open(os.path.join(sys.argv[2], os.path.basename(name)), "wb") as out:
            out.write(z.read(name))
PY
chmod 644 "$fonts"/*

# 4. What crystal-update needs to rebuild this image on the machine: this
# build configuration (without keys, caches or output), the profiles, and
# the list of Crystal's own files to carry over from the running /usr.
share="$stage/usr/share/crystal-linux"
mkdir -p "$share/mkosi"
(cd "$here" && find . -mindepth 1 \
    \( -path ./mkosi.output -o -path ./mkosi.cache -o -path ./mkosi.tools -o -path ./.mkosi-private \
       -o -name mkosi.key -o -name 'mkosi.tools.manifest' -o -name '*.sock' \) -prune -o -print |
    cpio --quiet -pdm "$share/mkosi")
echo "$profiles" | tr ',' '\n' >"$share/profiles"
(cd "$stage" && find . -mindepth 1 \( -type f -o -type l \) -printf '%P\n' | sort) >"$share/crystal-tree.list"
echo usr/share/crystal-linux/crystal-tree.list >>"$share/crystal-tree.list"
if [ -n "$tree_only" ]; then
    echo "staged Crystal in $stage"
    exit 0
fi

# 5. The image.
# GPT partition names hold 36 characters, and the longest is
# CrystalLinux_<version>_verity_sig, so versions are at most 12: YYMMDD.HHMM.
version="$(date -u +%y%m%d.%H%M)"
set -- --directory "$here" --extra-tree "$stage" --image-version "$version" ${profiles:+--profile "$profiles"} "$@"
"$mkosi" "$@" --force build
echo "built Crystal Linux $version in $here/mkosi.output"
