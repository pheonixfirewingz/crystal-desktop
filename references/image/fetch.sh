#!/bin/sh
# Downloads the image format specifications listed in README.md into this
# directory. They are other people's copyrighted documents, so git ignores
# them; only this script and the index are committed.
cd "$(dirname "$0")" || exit 1
failed=0
# Some servers answer a refused request with a web page and status 200.
is_expected() {
    case "$1" in
    *.pdf) [ "$(head -c 4 "$1.part")" = "%PDF" ] ;;
    *) [ -s "$1.part" ] ;;
    esac
}
while read -r name url; do
    [ -n "$name" ] || continue
    [ -s "$name" ] && continue
    if curl -sSL --fail --max-time 120 -A 'Mozilla/5.0' -o "$name.part" "$url" &&
        is_expected "$name"; then
        mv "$name.part" "$name"
    else
        rm -f "$name.part"
        echo "failed: $name $url" >&2
        failed=1
    fi
done <<'LIST'
png-3.html https://www.w3.org/TR/png-3/
zlib-rfc1950.txt https://www.rfc-editor.org/rfc/rfc1950.txt
deflate-rfc1951.txt https://www.rfc-editor.org/rfc/rfc1951.txt
gzip-rfc1952.txt https://www.rfc-editor.org/rfc/rfc1952.txt
jpeg-t81.pdf https://www.w3.org/Graphics/JPEG/itu-t81.pdf
jfif-1.02.pdf https://www.w3.org/Graphics/JPEG/jfif3.pdf
webp-rfc9649.txt https://www.rfc-editor.org/rfc/rfc9649.txt
vp8-rfc6386.txt https://www.rfc-editor.org/rfc/rfc6386.txt
gif89a.txt https://www.w3.org/Graphics/GIF/spec-gif89a.txt
brotli-rfc7932.txt https://www.rfc-editor.org/rfc/rfc7932.txt
jxl-draft-1908.03565.pdf https://arxiv.org/pdf/1908.03565
jxl-overview-2506.05987.pdf https://arxiv.org/pdf/2506.05987
jxl-format-overview.md https://raw.githubusercontent.com/libjxl/libjxl/main/doc/format_overview.md
svg-1.1.pdf https://www.w3.org/TR/SVG11/REC-SVG11-20110816.pdf
svg-2.html https://www.w3.org/TR/SVG2/single-page.html
avif.html https://aomediacodec.github.io/av1-avif/
av1.pdf https://aomediacodec.github.io/av1-spec/av1-spec.pdf
tiff-6.0.pdf https://download.osgeo.org/libtiff/doc/TIFF6.pdf
qoi.pdf https://qoiformat.org/qoi-specification.pdf
bmp-infoheader.html https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-bitmapinfoheader
bmp-v5header.html https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ns-wingdi-bitmapv5header
bmp-compression.html https://learn.microsoft.com/en-us/windows/win32/gdi/bitmap-compression
ico.html https://learn.microsoft.com/en-us/previous-versions/ms997538(v=msdn.10)
icc-v4.pdf https://www.color.org/specification/ICC.1-2022-05.pdf
pbm.txt https://man.archlinux.org/man/pbm.5.en.txt
pgm.txt https://man.archlinux.org/man/pgm.5.en.txt
ppm.txt https://man.archlinux.org/man/ppm.5.en.txt
pam.txt https://man.archlinux.org/man/pam.5.en.txt
LIST
exit "$failed"
