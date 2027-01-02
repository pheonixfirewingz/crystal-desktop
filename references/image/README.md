# Picture format specifications

What `crystal-image` is written from. Run `./fetch.sh` to download them here;
they are other people's documents, so git keeps only this index and the script.

| Format | Files | Notes | Status |
|---|---|---|---|
| WebP | `webp-rfc9649.txt`, `vp8-rfc6386.txt` | Container and lossless; lossy (VP8 key frames) | Own decoder |
| GIF | `gif89a.txt` | The loop count is Netscape's extension, not in the specification | Own decoder |
| QOI | `qoi.pdf` | | Own decoder |
| JPEG | `jpeg-t81.pdf`, `jfif-1.02.pdf` | | Own decoder; no arithmetic coding, lossless, or 12-bit |
| BMP | `bmp-infoheader.html`, `bmp-v5header.html`, `bmp-compression.html` | | Own decoder |
| PNG, APNG | `png-3.html`, `zlib-rfc1950.txt`, `deflate-rfc1951.txt` | | Own decoder and encoder |
| JPEG XL | `jxl-draft-1908.03565.pdf`, `jxl-format-overview.md`, `jxl-overview-2506.05987.pdf`, `brotli-rfc7932.txt` | ISO/IEC 18181 is sold, not free. The draft is from 2019, before the format was final, and differs from it | Own decoder |
| SVG, SVGZ | `svg-1.1.pdf`, `svg-2.html`, `gzip-rfc1952.txt` | | Own renderer; no scripts, animation, or complex text shaping |
| AVIF | `avif.html`, `av1.pdf` | The HEIF container (ISO/IEC 23008-12) is sold, not free | Not read |
| TIFF | `tiff-6.0.pdf` | Deflate and JPEG (7) came after it; it only refers to CCITT T.4 and T.6 for fax coding in two dimensions | Own decoder; first page, no old-style JPEG, no floating point |
| ICO | `ico.html` | | Own decoder |
| Netpbm | `pbm.txt`, `pgm.txt`, `ppm.txt`, `pam.txt` | | Own decoder |
| Colour profiles | `icc-v4.pdf` | Embedded profiles are ignored: pictures are taken as sRGB | Not read |
