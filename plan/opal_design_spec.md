# Opal (Image Viewer) — UI Design Specification

Opal is Crystal's image viewer: one picture at a time, fast to open, quiet
when idle. Its glyph is `opal`, Crystal's own (an oval opal
cabochon framing a landscape, with a glint), in `#a855f7`; its app ID is `crystal.opal`.

## Formats
- **PNG** (and animated PNG), **JPEG**, and **BMP** are decoded by
  `crystal-renderer`; APNG frames are composited there (blend and dispose
  ops per the APNG spec). JPEG
  (baseline and progressive Huffman, any chroma subsampling, restart
  intervals, greyscale, YCbCr, RGB, CMYK, YCCK) and BMP (1–32 bits per
  pixel, palettes, bit fields, top-down) are Crystal's own decoders.
- **WebP** (`image-webp`), **JPEG XL** (`jxl-oxide`, single-threaded,
  converted to sRGB), and **SVG/SVGZ** (`resvg`) use registry crates that
  only Opal may depend on. `crystal-acceptance --audit-lock` lists them
  (`OPAL_ONLY_PACKAGES`) and fails if another crate reaches them. The audit
  also fails on any package from git or another registry, and on any path
  package that is not a workspace member.
- Arithmetic-coded, lossless, and
  12-bit JPEG, RLE BMP, and CMYK JPEG XL are refused with a message.
- The format comes from the file's first bytes, not its extension.
- EXIF orientation in JPEG is honoured as a view transform; the pixels are
  never turned in memory.
- SVG text uses the system fonts (read once, only when a drawing has text),
  with `sans-serif`, `serif`, and `monospace` mapped to DejaVu, Noto, or
  Liberation. Embedded raster images and external files are not loaded
  (an `href` naming any path, absolute ones included, resolves to
  nothing), so an SVG cannot make Opal read other files. An SVG is drawn with its longer
  side between 2048 and 4096 pixels so it stays sharp when shown large.
- Limits: 256 MB files and 64 megapixels (256 MiB decoded). All frames of
  an animation share that budget; a longer animation shows its first frame
  only.
- Only regular files are read: a FIFO or device named like a picture is
  refused without blocking.
- A JPEG at least twice the picture area (in the side that fits) is
  decoded reduced by ½, ¼ or ⅛ through DCT scaling, at the largest
  reduction that still keeps it twice the area. The info line still gives
  its own size, and 100% still means one of its pixels per screen pixel:
  zooming in until reduced pixels would be enlarged decodes it at full
  size (a window grown past the reduced size decodes it less reduced).
  Copy copies the pixels shown. Baseline files then use 1/4 to 1/64 of
  the memory. Progressive ones keep only the coefficients the reduced
  size shows (and a bit per other one, which refinement scans need), so
  an 8000×6000 4:2:0 file decoded at 1/8 peaks at 24 MB instead of
  152 MB; the result is the reduced picture of those frequencies, within
  a level or two of the exact average.

## Animation
- Animated PNG, WebP, and JPEG XL play with their own frame delays and
  loop counts (a delay of 10 ms or less plays at 100 ms, as in browsers).
  A finished animation stays on its last frame.
- Every frame is decoded once, up front, so looping costs no decoding.
- The next frame is scheduled only after the current one reached the
  screen, so a minimized or covered window gets no wakeups.
- Animations start by themselves only when motion is on: not with
  `animations = false`, `--no-animations`, or Power saver. Play/Pause on
  the toolbar (and P) always works; turning motion off pauses playback.

## Layout
- **Toolbar** (40px, 44px compact) on `Panel` glass: Open, Previous, Next,
  the file name with "3 of 12 · 4032 × 3024 · JPEG" under it, then Zoom
  out, the zoom percentage (click: 100% ↔ fit), Zoom in, Rotate left,
  Rotate right, Copy, Play/Pause (animations only), and Fullscreen. The
  info line adds the frame count for animations. Compact keeps Open,
  Previous, Next, the name, Rotate right, Play/Pause, and Fullscreen.
- **Picture** on the reading layer (`Read` glass), centred. While it is
  larger than the window it can be dragged; its edges never come inside
  the window.
- **Fullscreen** hides the toolbar; the picture fills the screen.
- **Empty**: "No picture open", "Open a picture, or drop one here.", and an
  Open button. A picture that cannot be read shows why, with "Open another
  picture"; Previous and Next still work.
- The file chooser lists pictures by extension.

## Zoom
- **Fit** shows the whole picture and never enlarges it past 100%.
- 100% is one picture pixel per screen pixel; for SVG it is the drawing's
  own size.
- Wheel zooms 1.25× per notch around the pointer; double-click switches
  between 100% (at the pointer) and fit. Zoom runs from 1/64 to 32×.
- Sampling: box-averaged when shrinking, bilinear up to 3×, sharp pixels
  beyond, so pixels can be inspected.
- Rotating fits the picture again.

## Navigation
- The folder is listed on a short-lived thread, so the picture starts
  decoding at once and a large or hung folder never holds up the window.
- Previous and Next walk the picture's folder in natural name order
  (`IMG_9` before `IMG_10`, case-insensitive), wrapping around. Hidden files
  are skipped; at most 10,000 entries are listed.
- Swiping horizontally changes pictures when the picture fits.
- Opening a folder shows its first picture. Dropping a file opens it.

## Keys
| Key | Action |
|---|---|
| ← → (picture fits), Page Up/Down, Backspace, Space | Previous / next |
| ← → ↑ ↓ (picture larger than the window) | Pan |
| Home / End | First / last picture |
| + − (or Ctrl), 0 / Ctrl+0, 1 | Zoom in, out, fit, 100% |
| R, Shift+R | Rotate right, left |
| F, F11, Esc | Fullscreen, leave fullscreen |
| P | Play / pause an animation |
| Ctrl+C | Copy the picture as shown (turned, current frame) as PNG |
| Ctrl+O, Ctrl+W, Ctrl+Q | Open, close |

## Energy and memory
- No timers but a playing animation's next frame. Idle, Opal waits on the
  Wayland socket, the decode waker, and the configuration file's inotify
  watch only. It follows the configuration for text size, bold text, and
  reduced transparency.
- Only the picture on screen is decoded; neighbours are not preloaded. It
  is drawn straight into the damaged area, without a scaled copy.
- Decoding runs on one thread that exists only while there is work and
  keeps just the latest request, so flicking through a folder never queues
  several large decodes. The old picture stays on screen until the new one
  is ready (briefly two pictures in memory, to avoid a blank flash).
- Copying encodes the PNG on its own short-lived thread.
- Acceptance: the idle run opens Opal on a 1920×1080 picture; budget 20 MB
  resident excluding window buffers in a release build (15.8 MB measured, 8.3 MB of it the
  picture).

## Integration
- Start lists Opal as "Image Viewer". Lattice offers it under Open with for
  pictures.
- Its desktop entry (`session/crystal.opal.desktop`, installed with
  Crystal) lists only the types Opal reads, so it can be chosen in Refract
  › Default Apps › Images without taking GIF, HEIF, AVIF, or TIFF.
