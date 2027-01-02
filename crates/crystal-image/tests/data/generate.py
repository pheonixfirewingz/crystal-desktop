"""Make the fixtures of crystal-image's specification tests.

Run from anywhere: python3 generate.py. Needs Pillow, NumPy, gcc, the libwebp
development files, and references/image/vp8-rfc6386.txt (references/image/fetch.sh).
The tests themselves need none of this: they read only the files written here.

Every expected picture is a PNG next to its fixture, RGBA and not premultiplied,
made by a decoder other than crystal-image:

* Lossy WebP: libwebp's default decoder (fancy chroma upsampling). The YUV
  planes under it are first checked, byte for byte, against the reference
  decoder printed in RFC 6386 section 20, so they are the specification's.
* Lossless WebP: the source picture itself, checked against libwebp.
* GIF: the source picture itself, checked against Pillow.
* JPEG: libjpeg-turbo through Pillow; the tests allow a tolerance. jpeg_kinds
  uses its programs cjpeg and jpegtran, for files that Pillow cannot make.
* PNG (deflate): the source picture itself, checked against Pillow.
* TIFF: the source picture itself, or libtiff through Pillow; needs tiffcp.
* JPEG XL: the source picture itself for lossless files, else libjxl; needs
  cjxl and the libjxl development files.

With names of sets (see SETS) it makes only those. crosscheck.py,
crosscheck_svg.py and crosscheck_jxl.py compare the expectations, also those
written by hand in the tests, with further decoders.
"""
import zlib
import io
import json
import os
import random
import struct
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.join(HERE, "tools")
sys.path.insert(0, TOOLS)
import build_dixie  # noqa: E402

RFC = os.path.join(HERE, "../../../../references/image/vp8-rfc6386.txt")
TMP = tempfile.mkdtemp(prefix="crystal-image-fixtures-")
LIBWEBP = os.path.join(TMP, "libwebp_ref")
DIXIE = os.path.join(TMP, "dixie", "dixie")
coverage = {"y": [0] * 5, "uv": [0] * 4, "seg": [0] * 4, "skip": [0] * 2, "b": [0] * 10}


def path(name):
    return os.path.join(HERE, name)


def tmp(name):
    return os.path.join(TMP, name)


def put(name, data):
    with open(name, "wb") as f:
        f.write(data)


def get(name):
    with open(name, "rb") as f:
        return f.read()


def save_expected(name, rgba):
    rgba = np.asarray(rgba, dtype=np.uint8)
    opaque = (rgba[..., 3] == 255).all()
    Image.fromarray(rgba[..., :3] if opaque else rgba).save(path(name + ".png"), optimize=True)


# --- Source pictures ---------------------------------------------------------


def smooth(w, h):
    """Gentle colour waves, no sharp edge."""
    y, x = np.mgrid[0:h, 0:w].astype(float)
    r = 128 + 100 * np.sin(x / 19 + y / 31)
    g = 128 + 100 * np.sin(y / 17 - x / 41)
    b = 128 + 100 * np.cos((x + y) / 23)
    return np.stack([r, g, b, np.full_like(r, 255)], -1).round().astype(np.uint8)


def scene(w, h, seed=1):
    """Waves with hard-edged shapes, stripes in several directions and noise."""
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:h, 0:w]
    p = smooth(w, h).astype(int)
    p[(x - w * 0.3) ** 2 + (y - h * 0.4) ** 2 < (min(w, h) * 0.25) ** 2] = (220, 40, 30, 255)
    for (cx, cy), stripe in zip(((0.6, 0.1), (0.8, 0.45), (0.55, 0.7), (0.05, 0.75)), (x + y, x - y, x + 2 * y, 2 * x - y)):
        box = (x > w * cx) & (x < w * (cx + 0.25)) & (y > h * cy) & (y < h * (cy + 0.25))
        p[box & (stripe // 4 % 2 == 0)] = (250, 250, 240, 255)
        p[box & (stripe // 4 % 2 == 1)] = (10, 30, 90, 255)
    noisy = (x > w * 0.75) & (y > h * 0.75)
    p[noisy, :3] += rng.integers(-60, 60, (h, w, 3))[noisy]
    return p.clip(0, 255).astype(np.uint8)


# --- WebP --------------------------------------------------------------------


def riff(chunks):
    body = b"WEBP" + b"".join(t + struct.pack("<I", len(d)) + d + b"\0" * (len(d) & 1) for t, d in chunks)
    return b"RIFF" + struct.pack("<I", len(body)) + body


def chunk(webp, tag):
    at = 12
    while at + 8 <= len(webp):
        size = struct.unpack("<I", webp[at + 4:at + 8])[0]
        if webp[at:at + 4] == tag:
            return webp[at + 8:at + 8 + size]
        at += 8 + size + (size & 1)
    return None


def libwebp_rgba(webp):
    put(tmp("in.webp"), webp)
    w, h = map(int, subprocess.check_output([LIBWEBP, "rgba", tmp("in.webp"), tmp("out.rgba")]).split())
    return np.frombuffer(get(tmp("out.rgba")), np.uint8).reshape(h, w, 4)


def decoders_agree(webp):
    """Whether the specification's decoder and libwebp agree on every YUV sample."""
    vp8 = chunk(webp, b"VP8 ")
    put(tmp("in.vp8"), vp8)
    put(tmp("in.webp"), riff([(b"VP8 ", vp8)]))
    stats = json.loads(subprocess.check_output([DIXIE, tmp("in.vp8"), tmp("dixie.yuv")]))
    subprocess.check_output([LIBWEBP, "yuv", tmp("in.webp"), tmp("libwebp.yuv")])
    return get(tmp("dixie.yuv")) == get(tmp("libwebp.yuv")) and stats


def check_vp8(name, webp):
    stats = decoders_agree(webp)
    assert stats, name
    for key, counts in stats.items():
        coverage[key] = [a + b for a, b in zip(coverage[key], counts)]


def encode(name, rgba, **options):
    h, w = rgba.shape[:2]
    put(tmp("in.rgba"), rgba.tobytes())
    args = [f"{k}={v}" for k, v in options.items()]
    subprocess.check_call([LIBWEBP, "enc", str(w), str(h), tmp("in.rgba"), path(name + ".webp"), *args])
    webp = get(path(name + ".webp"))
    decoded = libwebp_rgba(webp)
    if options.get("lossless"):
        assert (decoded == rgba).all(), name
    else:
        check_vp8(name, webp)
    save_expected(name, decoded)


class BoolEncoder:
    """The boolean entropy encoder of RFC 6386 section 7.3."""

    def __init__(self):
        self.out, self.range, self.bottom, self.bit_count = bytearray(), 255, 0, 24

    def put(self, bit, prob=128):
        split = 1 + (((self.range - 1) * prob) >> 8)
        if bit:
            self.bottom += split
            self.range -= split
        else:
            self.range = split
        while self.range < 128:
            self.range <<= 1
            if self.bottom & (1 << 31):
                i = len(self.out) - 1
                while self.out[i] == 255:
                    self.out[i] = 0
                    i -= 1
                self.out[i] += 1
            self.bottom = (self.bottom << 1) & 0xFFFFFFFF
            self.bit_count -= 1
            if not self.bit_count:
                self.out.append(self.bottom >> 24)
                self.bottom &= (1 << 24) - 1
                self.bit_count = 8

    def literal(self, value, bits):
        for i in reversed(range(bits)):
            self.put(value >> i & 1)

    def signed(self, value, bits):
        """A flag, then magnitude and sign, as the header's optional deltas."""
        self.put(value is not None)
        if value is not None:
            self.literal(abs(value), bits)
            self.put(value < 0)

    def finish(self):
        for _ in range(32):
            self.put(0)
        return bytes(self.out)


def syntax(name, w, h, q, *, simple=0, level=0, sharpness=0, log2_parts=0, segments=None, lf_deltas=None,
           q_deltas=(None,) * 5, scale=0, version=0, token_bytes=260):
    """The liveliest of a few random contents; see `syntax_variant`.

    About one try in 150 has a stretch of the largest coefficients, whose
    inverse transform leaves the 16 bits that section 14 works in. No encoder
    makes such a stream and decoders differ on it, so it is passed over.
    """
    best = None
    for variant in range(16):
        webp = syntax_variant(random.Random(f"{name}/{variant}"), w, h, q, simple, level, sharpness, log2_parts,
                              segments, lf_deltas, q_deltas, scale, version, token_bytes)
        if not decoders_agree(webp):
            print(f"{name}: variant {variant} overflows")
            continue
        decoded = libwebp_rgba(webp)
        colours = len(np.unique(decoded.reshape(-1, 4), axis=0))
        if best is None or colours > best[0]:
            best = colours, webp, decoded
    colours, webp, decoded = best
    assert colours >= min(100, w * h // 2), (name, colours)
    check_vp8(name, webp)
    put(path(name + ".webp"), webp)
    save_expected(name, decoded)


def syntax_variant(rng, w, h, q, simple, level, sharpness, log2_parts, segments, lf_deltas, q_deltas, scale,
                   version, token_bytes):
    """A VP8 key frame with a chosen header (section 19.2) and random contents.

    The boolean decoder gives a meaning to any bits, so random data after the
    header is a valid stream: probability updates, modes and coefficients come
    out as often as their probabilities say. No encoder is involved, and header
    fields that encoders leave alone can be set.
    """
    mbs = ((w + 15) // 16) * ((h + 15) // 16)
    e = BoolEncoder()
    e.literal(0, 2)  # color_space, clamping_type
    e.put(segments is not None)
    if segments is not None:
        quant, filters, absolute, probs = segments
        e.put(probs is not None)  # update_mb_segmentation_map
        e.put(1)  # update_segment_feature_data
        e.put(absolute)
        for v in quant:
            e.signed(v, 7)
        for v in filters:
            e.signed(v, 6)
        for p in probs or ():
            e.put(p is not None)
            if p is not None:
                e.literal(p, 8)
    e.put(simple)
    e.literal(level, 6)
    e.literal(sharpness, 3)
    e.put(lf_deltas is not None)
    if lf_deltas is not None:
        e.put(1)
        for v in lf_deltas:  # four by reference frame, four by mode
            e.signed(v, 6)
    e.literal(log2_parts, 2)
    e.literal(q, 7)
    for v in q_deltas:
        e.signed(v, 4)
    e.put(1)  # refresh_entropy_probs
    for _ in range(8 * (60 + 30 * mbs)):
        e.put(rng.getrandbits(1))
    first = e.finish()
    count = 1 << log2_parts
    rows = (h + 15) // 16
    sizes = [token_bytes * (mbs // rows) * len(range(i, rows, count)) + 16 for i in range(count)]
    parts = [rng.randbytes(size) for size in sizes]
    tag = len(first) << 5 | 1 << 4 | version << 1
    vp8 = struct.pack("<I", tag)[:3] + b"\x9d\x01\x2a" + struct.pack("<HH", w | scale << 14, h | scale << 14)
    vp8 += first + b"".join(struct.pack("<I", s)[:3] for s in sizes[:-1]) + b"".join(parts)
    return riff([(b"VP8 ", vp8)])


def lossy():
    for w, h in ((1, 1), (2, 1), (1, 2), (3, 5), (15, 17), (16, 16), (17, 33), (50, 7)):
        encode(f"lossy_{w}x{h}", scene(w, h), quality=80)
    pic = scene(75, 61)
    encode("lossy_q0", pic, quality=0)
    encode("lossy_q100", scene(48, 40), quality=100, method=6)
    encode("lossy_method0", pic, quality=50, method=0)
    encode("lossy_no_filter", pic, quality=20, filter_strength=0)
    encode("lossy_simple_filter", pic, quality=20, filter_type=0, filter_strength=60)
    encode("lossy_simple_filter_sharp", pic, quality=20, filter_type=0, filter_strength=80, filter_sharpness=6)
    for sharpness in (0, 3, 7):
        encode(f"lossy_normal_filter_sharp{sharpness}", pic, quality=15, filter_type=1, filter_strength=90,
               filter_sharpness=sharpness)
    encode("lossy_segments", scene(96, 64), quality=30, segments=4, sns_strength=100, method=4)
    for log2 in (1, 2, 3):
        encode(f"lossy_{1 << log2}_partitions", scene(24, 150), quality=50, partitions=log2)

    # Random syntax. The quantiser is moderate in most, so that the prediction
    # is not drowned in noise and the loop filter thresholds are met at times.
    syntax("vp8_plain", 64, 48, 0)
    syntax("vp8_plain_mid_q", 64, 48, 40)
    syntax("vp8_max_q", 48, 32, 127)
    syntax("vp8_cropped", 53, 35, 42)
    syntax("vp8_tiny", 5, 3, 60)
    syntax("vp8_column", 16, 80, 36)
    syntax("vp8_row", 80, 16, 36)
    syntax("vp8_simple_loop", 64, 48, 48, simple=1, level=40)
    syntax("vp8_simple_loop_sharp", 64, 48, 48, simple=1, level=63, sharpness=5)
    syntax("vp8_normal_loop_low", 64, 48, 42, level=12)  # high edge variance threshold 0
    syntax("vp8_normal_loop_mid", 64, 48, 48, level=30, sharpness=2)  # threshold 1
    syntax("vp8_normal_loop_high", 64, 48, 54, level=63, sharpness=7)  # threshold 2
    syntax("vp8_lf_deltas", 64, 48, 48, level=30, lf_deltas=(12, None, 5, -6, -25, 30, None, 9))
    syntax("vp8_lf_deltas_clamped", 64, 48, 48, level=60, lf_deltas=(40, 1, 1, 1, -63, 1, 1, 1))
    syntax("vp8_lf_deltas_simple", 64, 48, 48, simple=1, level=20, lf_deltas=(-8, 0, 0, 0, 16, 0, 0, 0))
    syntax("vp8_quant_deltas", 64, 48, 50, q_deltas=(-15, 15, -9, 12, -3))
    syntax("vp8_quant_deltas_low", 64, 48, 0, q_deltas=(-1, -15, -15, -15, 15))
    syntax("vp8_quant_deltas_high", 32, 32, 125, q_deltas=(15, 15, 15, 15, -15))
    probs = (120, 140, 90)
    syntax("vp8_segments_absolute", 64, 64, 60, level=20, segments=((25, 60, 40, None), (0, 63, 20, 7), 1, probs))
    syntax("vp8_segments_delta", 64, 64, 60, level=20, segments=((-20, 30, None, 5), (-30, 50, 10, None), 0, probs))
    syntax("vp8_segments_default_probs", 64, 48, 60, level=9, segments=((55, 41, 32, 23), (1, 12, 33, 50), 1, (100, None, None)))
    syntax("vp8_segments_no_map", 48, 48, 50, level=9, segments=((40, 90, 90, 90), (25, 0, 0, 0), 1, None))
    syntax("vp8_segments_lf_deltas", 64, 64, 60, level=33, sharpness=4, lf_deltas=(3, 0, 0, 0, 10, 0, 0, 0),
           segments=((4, 8, 0, 12), (-33, 10, 0, 30), 0, probs))
    syntax("vp8_8_partitions", 32, 170, 45, log2_parts=3, level=15)
    syntax("vp8_more_partitions_than_rows", 40, 40, 45, log2_parts=3)
    syntax("vp8_scale_bits", 40, 24, 45, scale=2)  # a hint for the viewer (9.1)
    for key, counts in coverage.items():
        assert min(counts) >= 10, (key, counts)
    print("VP8 coverage", coverage)


def lossless():
    encode("lossless_scene", scene(75, 61), lossless=1, quality=100, method=6)
    encode("lossless_fast", scene(75, 61), lossless=1, quality=0, method=0)
    encode("lossless_smooth", smooth(120, 90), lossless=1, quality=90, method=4)
    rng = np.random.default_rng(5)
    encode("lossless_noise", rng.integers(0, 256, (23, 37, 4), np.uint8), lossless=1, exact=1)
    alpha = scene(64, 64)
    alpha[..., 3] = np.arange(64) * 4
    encode("lossless_alpha", alpha, lossless=1, exact=1, quality=100, method=6)
    for colours in (2, 4, 16, 100):
        table = rng.integers(0, 256, (colours, 4), np.uint8)
        y, x = np.mgrid[0:41, 0:53]
        encode(f"lossless_{colours}_colours", table[(x * x // 7 + y * 3 // 2) % colours], lossless=1, exact=1, quality=80)


def alpha_plane():
    pic = scene(47, 39)
    y, x = np.mgrid[0:39, 0:47]
    pic[..., 3] = ((x * 5 + y * 3) % 256).clip(0, 255)
    pic[10:20, 10:30, 3] = 0
    for compression in (0, 1):
        for filtering in (0, 1, 2):
            encode(f"alpha_c{compression}_f{filtering}", pic, quality=60, alpha_compression=compression,
                   alpha_filtering=filtering)
    encode("alpha_quantised", pic, quality=60, alpha_quality=30)  # level reduction


def animation():
    """An animation from Pillow's encoder, as libwebp's own player shows it."""
    frames = []
    for i in range(6):
        p = np.zeros((40, 56, 4), np.uint8)
        p[4 + i * 4:18 + i * 4, 3 + i * 6:20 + i * 6] = (200, 30 * i, 90, 255)
        p[30:36, 5:50] = (20, 200, 40, 255)
        frames.append(Image.fromarray(p))
    out = io.BytesIO()
    frames[0].save(out, "WEBP", save_all=True, append_images=frames[1:], duration=[40, 50, 60, 70, 80, 90],
                   loop=3, lossless=True, minimize_size=True)
    put(path("animated_lossless.webp"), out.getvalue())
    text = subprocess.check_output([LIBWEBP, "anim", path("animated_lossless.webp"), tmp("anim.rgba")]).split()
    w, h, count, loops = map(int, text[:4])
    assert (w, h, count, loops) == (56, 40, 6, 3)
    strip = np.frombuffer(get(tmp("anim.rgba")), np.uint8).reshape(h * count, w, 4)
    assert (strip == np.concatenate([np.asarray(f) for f in frames])).all()
    save_expected("animated_lossless", strip)


# --- GIF ---------------------------------------------------------------------


def gif():
    rng = np.random.default_rng(9)
    palette = rng.integers(0, 256, 768, np.uint8).tolist()
    y, x = np.mgrid[0:97, 0:130]
    pictures = {
        "gif_noise": rng.integers(0, 256, (97, 130), np.uint8),  # fills the code table more than once
        "gif_pattern": ((x * y // 9 + x) % 200).astype(np.uint8),
    }
    for name, indices in pictures.items():
        im = Image.fromarray(indices, "P")
        im.putpalette(palette)
        im.save(path(name + ".gif"), interlace=int(name == "gif_pattern"), optimize=False)
        expected = np.array(palette, np.uint8).reshape(256, 3)[indices]
        assert (np.asarray(Image.open(path(name + ".gif")).convert("RGB")) == expected).all()
        indexed = Image.fromarray(indices, "P")
        indexed.putpalette(palette)
        indexed.save(path(name + ".png"), optimize=True)


# --- JPEG --------------------------------------------------------------------


def jpeg():
    def make(name, im, **options):
        im.save(path(name + ".jpg"), **options)
        decoded = Image.open(path(name + ".jpg"))
        if decoded.mode != "CMYK":
            Image.fromarray(np.asarray(decoded.convert("RGB"))).save(path(name + ".png"), optimize=True)

    sharp = Image.fromarray(scene(75, 61)[..., :3])
    soft = Image.fromarray(smooth(75, 61)[..., :3])
    make("jpeg_444", sharp, quality=90, subsampling=0)
    make("jpeg_444_low_quality", sharp, quality=15, subsampling=0)
    make("jpeg_422", soft, quality=95, subsampling=1)
    make("jpeg_420", soft, quality=95, subsampling=2)
    make("jpeg_grey", sharp.convert("L"), quality=85)
    make("jpeg_restart", sharp, quality=80, subsampling=0, restart_marker_blocks=3)
    make("jpeg_progressive_444", sharp, quality=85, subsampling=0, progressive=True)
    make("jpeg_progressive_420", soft, quality=95, subsampling=2, progressive=True)
    make("jpeg_progressive_grey", sharp.convert("L"), quality=85, progressive=True)
    make("jpeg_1x1", Image.new("RGB", (1, 1), (200, 100, 50)), quality=95)
    make("jpeg_17x9", Image.fromarray(smooth(17, 9)[..., :3]), quality=95, subsampling=2)
    exif = Image.Exif()
    exif[0x0112] = 6
    make("jpeg_exif_orientation6", Image.fromarray(smooth(24, 16)[..., :3]), quality=90, exif=exif)


def deflate():
    """zlib's own streams, for tests/spec/deflate.rs: pictures chosen so that each setting packs differently."""
    def png_file(name, rgb, level, strategy, window, memory):
        h, w = rgb.shape[:2]
        rows = b"".join(bytes([0]) + row.tobytes() for row in rgb)
        packer = zlib.compressobj(level, zlib.DEFLATED, window, memory, strategy)
        stream = packer.compress(rows) + packer.flush()
        out = b"\x89PNG\r\n\x1a\n"
        for tag, body in [(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)), (b"IDAT", stream), (b"IEND", b"")]:
            out += struct.pack(">I", len(body)) + tag + body + struct.pack(">I", zlib.crc32(tag + body))
        put(name + ".png", out)
        assert np.array_equal(np.asarray(Image.open(path(name + ".png"))), rgb)

    small = scene(40, 30, seed=5)[..., :3]
    for level in range(10):
        png_file(f"deflate_level{level}", small, level, zlib.Z_DEFAULT_STRATEGY, 15, 8)
    for name, strategy in [("filtered", zlib.Z_FILTERED), ("huffman", zlib.Z_HUFFMAN_ONLY), ("rle", zlib.Z_RLE),
                           ("fixed", zlib.Z_FIXED)]:
        png_file(f"deflate_{name}", small, 6, strategy, 15, 8)
    for window in range(9, 15):
        png_file(f"deflate_window{window}", small, 9, zlib.Z_DEFAULT_STRATEGY, window, 8)
    # Little memory makes many small blocks; repeats a full window apart need all of it.
    png_file("deflate_memory1", small, 6, zlib.Z_DEFAULT_STRATEGY, 15, 1)
    tile = np.random.default_rng(6).integers(0, 256, (1, 1000, 3), np.uint8)
    png_file("deflate_far", np.concatenate([np.roll(tile, 7 * (y % 9), axis=1) for y in range(27)]), 9,
             zlib.Z_DEFAULT_STRATEGY, 15, 9)


def tiff_file(tags, segments):
    """A little-endian TIFF with one directory; tags as {number: (type, values)}."""
    out = b"II*\0\0\0\0\0"
    offsets = []
    for segment in segments:
        offsets.append(len(out))
        out += segment + b"\0" * (len(segment) % 2)
    places = (324, 325) if 322 in tags else (273, 279)
    tags = dict(tags) | {places[0]: ("I", offsets), places[1]: ("I", [len(s) for s in segments])}
    entries = b""
    for tag in sorted(tags):
        kind, values = tags[tag]
        body = values if kind == "B" else struct.pack(f"<{len(values)}{kind}", *values)
        if len(body) > 4:
            at = len(out)
            out += body + b"\0" * (len(body) % 2)
            body = struct.pack("<I", at)
        entries += struct.pack("<HHI", tag, {"H": 3, "I": 4, "B": 7}[kind], len(values)) + body.ljust(4, b"\0")
    return out[:4] + struct.pack("<I", len(out)) + out[8:] + struct.pack("<H", len(tags)) + entries + b"\0" * 4


def tiff():
    """libtiff's encoders, through tiffcp, for tests/spec/tiff.rs."""
    def convert(name, image, *options):
        image.save(tmp("in.tif"))
        out = path(f"tiff_{name}.tif")
        subprocess.check_call(["tiffcp", *options, tmp("in.tif"), out])
        return out

    rng = np.random.default_rng(8)
    sharp = scene(150, 90, seed=8)[..., :3]
    # Bilevel: shapes and dithering, both kinds of rows a fax coder meets.
    bilevel = Image.fromarray(sharp).resize((400, 240)).convert("1")
    lines = np.asarray(bilevel).copy()
    lines[:120] = np.asarray(Image.fromarray(sharp).resize((400, 240)).convert("L"))[:120] > 120
    bilevel = Image.fromarray(lines)
    Image.fromarray(np.where(lines, 255, 0).astype(np.uint8)).save(path("tiff_bilevel.png"), optimize=True)
    for name, options in [("g3_1d", ["-c", "g3:1d"]), ("g3_2d", ["-c", "g3:2d", "-r", "50"]),
                          ("g3_2d_fill", ["-c", "g3:2d:fill", "-r", "40"]), ("g4", ["-c", "g4"]),
                          ("g4_tiles", ["-c", "g4", "-t", "-w", "64", "-l", "48"]),
                          ("g4_lsb", ["-c", "g4", "-f", "lsb2msb"])]:
        convert(name, bilevel, *options)
    picture = Image.fromarray(sharp)
    picture.save(path("tiff_rgb.png"), optimize=True)
    convert("lzw", picture, "-c", "lzw:1")
    convert("lzw_predictor", picture, "-c", "lzw:2", "-r", "16")
    convert("zip_predictor", picture, "-c", "zip:2", "-B")
    convert("packbits", picture, "-c", "packbits", "-r", "20")
    convert("separate_tiles", picture, "-c", "lzw:2", "-p", "separate", "-t", "-w", "48", "-l", "32")
    deep = (sharp[..., 0].astype(np.uint16) * 200 + rng.integers(0, 200, sharp.shape[:2])).astype(np.uint16)
    eight = ((deep.astype(np.uint32) * 2 + 257) // 514).astype(np.uint8)
    Image.fromarray(eight).save(path("tiff_deep.png"), optimize=True)
    convert("lzw_predictor16", Image.fromarray(deep), "-c", "lzw:2")
    convert("big_endian16", Image.fromarray(deep), "-c", "zip:2", "-B", "-t", "-w", "64", "-l", "64")

    def lossy_expected(name):
        decoded = Image.open(path(f"tiff_jpeg_{name}.tif"))
        Image.fromarray(np.asarray(decoded.convert("RGB"))).save(path(f"tiff_jpeg_{name}.png"), optimize=True)

    convert("jpeg_grey", picture.convert("L"), "-c", "jpeg:85", "-r", "32")
    lossy_expected("grey")
    convert("jpeg_rgb", picture, "-c", "jpeg:r:85", "-r", "32")
    lossy_expected("rgb")
    convert("jpeg_ycbcr_420", Image.fromarray(smooth(80, 64)[..., :3]), "-c", "jpeg:95", "-r", "32")
    assert Image.open(path("tiff_jpeg_ycbcr_420.tif")).tag_v2[262] == 6
    lossy_expected("ycbcr_420")

    def stream(rgb, kind):
        out = io.BytesIO()
        Image.fromarray(rgb).save(out, "JPEG", quality=85, subsampling=0, streamtype=kind)
        return out.getvalue()

    h, w = sharp.shape[:2]
    common = {256: ("H", [w]), 257: ("H", [h]), 258: ("H", [8, 8, 8]), 259: ("H", [7]), 262: ("H", [6]),
              277: ("H", [3]), 284: ("H", [1]), 530: ("H", [1, 1])}
    strips = [sharp[y:y + 32] for y in range(0, h, 32)]
    tables = {347: ("B", stream(sharp, 1))}
    put("tiff_jpeg_ycbcr.tif", tiff_file(common | tables | {278: ("I", [32])}, [stream(s, 2) for s in strips]))
    put("tiff_jpeg_own_tables.tif", tiff_file(common | {278: ("I", [32])}, [stream(s, 0) for s in strips]))
    padded = np.pad(sharp, ((0, -h % 48), (0, -w % 64), (0, 0)), mode="edge")
    tiles = [padded[y:y + 48, x:x + 64] for y in range(0, h, 48) for x in range(0, w, 64)]
    put("tiff_jpeg_ycbcr_tiles.tif", tiff_file(common | tables | {322: ("H", [64]), 323: ("H", [48])},
                                               [stream(t, 2) for t in tiles]))
    for name in ["ycbcr", "own_tables", "ycbcr_tiles"]:
        lossy_expected(name)


def quadrants(w, h):
    """Textured luma over four quadrants of different chroma, with nothing near 0 or 255 to clip."""
    y, x = np.mgrid[0:h, 0:w]
    luma = 128 + 24 * np.sin(x * 0.9 + y * 0.35) + 14 * np.cos(y * 1.3)
    chroma = np.array([[[-22, 25], [28, -18]], [[20, 24], [-26, -24]]])[(y >= h // 2).astype(int), (x >= w // 2).astype(int)]
    cb, cr = chroma[..., 0], chroma[..., 1]
    return np.stack([luma + 1.402 * cr, luma - 0.344136 * cb - 0.714136 * cr, luma + 1.772 * cb], -1).round().astype(np.uint8)


# Scan scripts as cjpeg reads them: components: first-last coefficient, Ah, Al (T.81 G.1.1.1).
SCRIPTS = {
    "separate": "0;1;2;",
    "luma_apart": "0;1,2;",
    "spectral": "0,1,2: 0-0, 0, 0; 0: 1-1, 0, 0; 0: 2-9, 0, 0; 2: 1-63, 0, 0; 1: 1-20, 0, 0; 0: 10-63, 0, 0; 1: 21-63, 0, 0;",
    "approximation": "0: 0-0, 0, 3; 1: 0-0, 0, 2; 2: 0-0, 0, 1; 0: 0-0, 3, 2; 0: 1-63, 0, 4; 1: 1-63, 0, 3; 2: 1-63, 0, 2;"
                     "0: 0-0, 2, 1; 0: 1-63, 4, 3; 0: 1-63, 3, 2; 1: 0-0, 2, 1; 0: 1-10, 2, 1; 0: 11-63, 2, 1; 0: 1-63, 1, 0;"
                     "1: 1-63, 3, 2; 1: 1-63, 2, 1; 1: 1-63, 1, 0; 2: 1-63, 2, 1; 2: 1-63, 1, 0; 0,1,2: 0-0, 1, 0;",
    # Never finished: some bits and coefficients are left out, which T.81 allows (they are then 0).
    "unfinished": "0,1,2: 0-0, 0, 1; 0: 1-63, 0, 2; 1: 1-5, 0, 1; 0: 1-63, 2, 1;",
}


def jpeg_kinds():
    """What Pillow's encoder does not make: libjpeg-turbo's cjpeg and jpegtran, for tests/spec/jpeg_kinds.rs."""
    def cjpeg(name, rgb, *options, keep=True):
        Image.fromarray(rgb).save(tmp("in.ppm"))
        with open(path(name + ".jpg"), "wb") as out:
            subprocess.check_call(["cjpeg", "-dct", "float", *options, tmp("in.ppm")], stdout=out)
        if keep:
            decoded = Image.open(path(name + ".jpg"))
            Image.fromarray(np.asarray(decoded.convert("RGB"))).save(path(name + ".png"), optimize=True)

    four = quadrants(128, 64)
    for sample in ["2x1", "1x2", "2x2", "4x1", "1x4", "4x2", "2x4", "2x2,2x1,1x2", "4x1,2x1,1x1", "2x2,1x1,2x2"]:
        cjpeg("jpeg_sample_" + sample.replace(",", "_"), four, "-quality", "92", "-sample", sample)
    sharp = scene(75, 61, seed=9)[..., :3]
    cjpeg("jpeg_wide_steps", sharp, "-quality", "3", "-sample", "1x1")
    assert data_has(path("jpeg_wide_steps.jpg"), b"\xff\xc1"), "16-bit steps need the extended process"
    cjpeg("jpeg_optimized", sharp, "-quality", "97", "-sample", "1x1", "-optimize", "-restart", "7B")
    # One component: its sampling factors must not matter (T.81 A.2.2).
    cjpeg("jpeg_grey_sample_2x2", sharp, "-quality", "90", "-grayscale", "-sample", "2x2")
    cjpeg("jpeg_rgb", sharp, "-quality", "90", "-rgb")
    for name, script in SCRIPTS.items():
        with open(tmp("scans"), "w") as out:
            out.write(script)
        for sample, picture in [("1x1", sharp), ("2x2", quadrants(97, 71) if name != "unfinished" else None)]:
            if picture is not None:
                extra = ["-restart", "3B"] if sample == "2x2" else []
                cjpeg(f"jpeg_scans_{name}_{sample}", picture, "-quality", "85", "-sample", sample, "-scans", tmp("scans"), *extra, keep=False)
    # The same coefficients in one scan. (libjpeg smooths blocks of unfinished files, so decoding those proves nothing.)
    for name in SCRIPTS:
        for sample in ["1x1", "2x2"]:
            file = path(f"jpeg_scans_{name}_{sample}.jpg")
            if os.path.exists(file):
                plain = Image.open(io.BytesIO(subprocess.check_output(["jpegtran", file])))
                want = f"jpeg_scans_unfinished_{sample}.png" if name == "unfinished" else f"jpeg_scans_{sample}.png"
                plain.convert("RGB").save(path(want), optimize=True)
    small = scene(20, 12, seed=10)[..., :3]
    cjpeg("jpeg_no_arithmetic", small, "-arithmetic", keep=False)
    cjpeg("jpeg_no_arithmetic_progressive", small, "-arithmetic", "-progressive", keep=False)
    cjpeg("jpeg_no_lossless", small, "-lossless", "1", keep=False)
    cjpeg("jpeg_no_12_bits", small, "-precision", "12", keep=False)


def data_has(name, marker):
    return marker in open(name, "rb").read()


# --- JPEG XL -----------------------------------------------------------------

JXL_TOOL = os.path.join(TMP, "jxl_tool")


def flat_shapes(w, h):
    """Few colours in large areas and a repeated mark: palettes, patches and long runs."""
    y, x = np.mgrid[0:h, 0:w]
    p = np.empty((h, w, 4), np.uint8)
    p[:] = (240, 235, 220, 255)
    p[(x // 40 + y // 32) % 3 == 1] = (30, 90, 160, 255)
    p[(x - w / 2) ** 2 + (y - h / 2) ** 2 < (min(w, h) / 4) ** 2] = (200, 40, 40, 255)
    mark = (x % 23 < 7) & (y % 19 < 9) & ((x % 23 == 0) | (y % 19 == 4) | (x % 23 == 6))
    p[mark] = (10, 10, 10, 255)
    return p


def with_alpha(rgba):
    """Alpha in every shape: a ramp, a hole, and a solid part."""
    h, w = rgba.shape[:2]
    y, x = np.mgrid[0:h, 0:w]
    p = rgba.copy()
    p[..., 3] = np.clip(x * 300 // w, 0, 255)
    p[(x - w / 2) ** 2 + (y - h / 2) ** 2 < (h / 5) ** 2, 3] = 0
    p[y > h * 0.8, 3] = 255
    return p


def jxl():
    """JPEG XL by libjxl (cjxl, and its library through tools/jxl_tool.c).

    Lossless files expect the source picture; every other one what libjxl's decoder
    gives as floats, rounded to 8 bits. jxl.txt lists each file, whether it must match
    exactly or closely, and its picture, or its frames with their milliseconds.
    """
    subprocess.check_call(["gcc", "-O1", os.path.join(TOOLS, "jxl_tool.c"), "-ljxl", "-ljxl_cms", "-o", JXL_TOOL])
    listing, written = [], {}

    def expect(rgba):
        """The name of a file with this picture. Equal pictures share one."""
        key = (rgba.shape, rgba.tobytes())
        if key not in written:
            written[key] = f"jxl_expected_{len(written)}"
            save_expected(written[key], rgba)
        return written[key] + ".png"

    def read(file):
        info = subprocess.check_output([JXL_TOOL, "read", file, tmp("read")], text=True).split()
        w, h, numerator, denominator, loops, orientation = map(int, info)
        raw, at, frames = get(tmp("read")), 0, []
        while at < len(raw):
            w, h, ticks = struct.unpack_from("<III", raw, at)
            p = np.frombuffer(raw, "<f4", w * h * 4, at + 12).reshape(h, w, 4)
            at += 12 + w * h * 16
            rgba = np.floor(np.clip(p, 0, 1) * 255.0 + 0.5).astype(np.uint8)
            rgba[rgba[..., 3] == 0] = 0
            frames.append((rgba, ticks * 1000 * denominator / numerator if numerator else 0))
        return frames, loops

    def add(name, source=None):
        """Lists a file. `source`: the picture it must give exactly, as 8 bits."""
        frames, loops = read(path(name + ".jxl"))
        if source is not None:
            source = source.copy()
            source[source[..., 3] == 0] = 0
            assert len(frames) == 1 and (frames[0][0] == source).all(), name
        if len(frames) == 1 and frames[0][1] == 0:
            listing.append(f"{name} {'exact' if source is not None else 'close'} {expect(frames[0][0])}")
        else:
            shown = " ".join(f"{expect(rgba)}:{ms:g}" for rgba, ms in frames)
            listing.append(f"{name} loops={loops} {shown}")

    def cjxl(name, picture, *options, lossless=False):
        source = tmp("in.png")
        if isinstance(picture, str):
            source = picture
        else:
            rgba = np.asarray(picture)
            opaque = rgba.shape[2] == 4 and (rgba[..., 3] == 255).all()
            Image.fromarray(rgba[..., :3] if opaque else rgba).save(source)
        if lossless:
            options = ("-d", "0", *options)
        subprocess.check_call(["cjxl", "--quiet", "--num_threads=0", source, path(name + ".jxl"), *options],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        add(name, picture if lossless else None)

    def make(name, *script, source=None):
        subprocess.run([JXL_TOOL, "make", path(name + ".jxl")], input="\n".join(script) + "\n", text=True, check=True)
        add(name, source)

    count = [0]

    def frame(samples, *, lossless=1, distance=0, ticks=0, at=(0, 0), blend=0, source=0, save=0, more="", planes=()):
        """A frame of jxl_tool: samples (h, w, channels), of 8 or 16 bits or float."""
        count[0] += 1
        samples = np.asarray(samples)
        file = tmp(f"frame{count[0]}")
        put(file, samples.tobytes() + b"".join(np.asarray(p).astype(samples.dtype).tobytes() for p in planes))
        h, w = samples.shape[:2]
        return f"frame {w} {h} {samples.itemsize * 8} {file} {lossless} {distance} {ticks} {at[0]} {at[1]} {blend} {source} {save} {more}"

    # Lossless ("modular") coding.
    small = scene(29, 23, seed=20)
    clear = with_alpha(small)
    for predictor in range(16):
        cjxl(f"jxl_predictor_{predictor}", small, "-m", "1", "-P", str(predictor), "-e", "7", "-C", "1", lossless=True)
    for transform in range(42):
        cjxl(f"jxl_transform_{transform}", small, "-m", "1", "-C", str(transform), "-e", "4", lossless=True)
    for effort in range(1, 11):
        cjxl(f"jxl_effort_{effort}", clear, "-e", str(effort), lossless=True)
        cjxl(f"jxl_effort_{effort}_shapes", flat_shapes(131, 70), "-e", str(effort), lossless=True)
    cjxl("jxl_modular_no_trees", small, "-I", "0", lossless=True)
    cjxl("jxl_modular_all_pixels_learned", small, "-I", "100", "-E", "3", "-e", "9", lossless=True)
    cjxl("jxl_modular_previous_channels", clear, "-E", "11", "-e", "8", "-C", "0", lossless=True)
    cjxl("jxl_modular_squeeze", small, "-R", "1", lossless=True)
    cjxl("jxl_modular_squeeze_alpha", with_alpha(scene(67, 41, seed=3)), "-R", "1", "-e", "5", lossless=True)
    cjxl("jxl_modular_no_palette", flat_shapes(60, 45), "--modular_palette_colors=0", "-X", "0", "-Y", "0", lossless=True)
    cjxl("jxl_modular_palette", flat_shapes(60, 45), "--modular_palette_colors=1024", lossless=True)
    cjxl("jxl_modular_palette_per_channel", (small // 16 * 16) | np.array([0, 0, 0, 255], np.uint8), "-X", "100", "-Y", "100", lossless=True)
    # Colours as small steps from predicted ones. (Files of lower efforts are refused by jxl-oxide, so they prove less.)
    cjxl("jxl_modular_delta_palette", scene(40, 30, seed=2), "-m", "1", "--modular_lossy_palette", "-d", "0", "-e", "9")
    cjxl("jxl_modular_delta_palette_smooth", smooth(29, 23), "-m", "1", "--modular_lossy_palette", "-d", "0", "-e", "9")
    for speed in range(1, 5):
        cjxl(f"jxl_modular_fast_decoding_{speed}", small, f"--faster_decoding={speed}", lossless=True)
    many = flat_shapes(300, 270)
    many[100:160, 200:290] = smooth(90, 60)
    for size in range(4):
        cjxl(f"jxl_groups_{size}", many, "-g", str(size), "-e", "5", lossless=True)
    cjxl("jxl_groups_squeeze", many, "-g", "0", "-R", "1", "-e", "5", lossless=True)
    cjxl("jxl_groups_from_the_middle", many, "-g", "0", "--group_order=1", "-e", "5", lossless=True)
    cjxl("jxl_groups_from_a_corner", many, "-g", "0", "--group_order=1", "--center_x=290", "--center_y=10", "-e", "5", lossless=True)
    cjxl("jxl_groups_fast", many, "-e", "1", lossless=True)
    cjxl("jxl_groups_alpha", with_alpha(many), "-g", "1", "-e", "3", lossless=True)
    cjxl("jxl_groups_wide", flat_shapes(2100, 20), "-g", "0", "-e", "3", lossless=True)
    cjxl("jxl_groups_tall", flat_shapes(20, 2100), "-e", "3", lossless=True)

    # Sizes: every way the size header writes them, and blocks cut off.
    ratios = [(30, 30), (36, 30), (40, 30), (45, 30), (80, 45), (50, 40), (60, 30), (31, 30), (30, 36)]
    eights = [(64, 64), (96, 80), (64, 48), (96, 64), (128, 72), (80, 64), (128, 64), (56, 8), (256, 8), (264, 8)]
    for w, h in [(1, 1), (1, 9), (9, 1), (2, 2), (7, 5), (8, 8), (17, 3), (513, 2), (2, 600), *ratios, *eights]:
        cjxl(f"jxl_size_{w}x{h}", flat_shapes(w, h), "-e", "3", lossless=True)
        if min(w, h) < 20 or (w, h) in [(30, 30), (40, 30)]:
            cjxl(f"jxl_size_{w}x{h}_lossy", smooth(w, h), "-d", "1", "-m", "0")

    # Sample kinds.
    y, x = np.mgrid[0:19, 0:27]
    ramp = np.stack([x / 26, y / 18, (x + y) / 44, 1 - x * y / 468], -1)

    def as_bytes(samples):
        return np.floor(samples * 255 + 0.5).astype(np.uint8)

    def rgba_of(v):
        if v.shape[2] in (1, 2):
            alpha = v[..., 1:] if v.shape[2] == 2 else np.ones_like(v)
            return np.concatenate([v[..., :1]] * 3 + [alpha], -1)
        return v if v.shape[2] == 4 else np.concatenate([v, np.ones_like(v[..., :1])], -1)

    for bits in [1, 2, 3, 4, 5, 7, 8, 9, 10, 12, 14, 15, 16]:
        top = (1 << bits) - 1
        whole = np.round(ramp * top)
        for kind, pick in [("rgb", [0, 1, 2]), ("rgba", [0, 1, 2, 3]), ("grey", [0]), ("grey_alpha", [0, 3])]:
            if kind != "rgb" and bits not in (1, 4, 8, 12, 16):
                continue
            stored = whole[..., pick]
            alpha = [f"alpha {bits} 0"] if 3 in pick else []
            make(f"jxl_samples_{kind}_{bits}", f"info 27 19 {bits} 0 {1 if 'grey' in kind else 3} 1 1", *alpha,
                 frame(stored.astype(np.uint8 if bits <= 8 else "<u2")), source=as_bytes(rgba_of(stored / top)))
    make("jxl_samples_alpha_of_1_bit", "info 27 19 8 0 3 1 1", "alpha 1 0",
         frame(np.concatenate([as_bytes(ramp[..., :3]), (ramp[..., 3:] > 0.5) * 255], -1).astype(np.uint8), more=""))
    for bits, exponent in [(32, 8), (16, 5), (24, 7)]:
        stored = ramp.astype("<f4")
        if (bits, exponent) == (16, 5):
            stored = ramp.astype("<f2").astype("<f4")
        if (bits, exponent) == (24, 7):
            stored = (np.round(ramp * 256) / 256).astype("<f4")
        make(f"jxl_samples_float_{bits}", f"info 27 19 {bits} {exponent} 3 1 1", frame(stored[..., :3]))
    beyond = (ramp * 2 - 0.5).astype("<f2").astype("<f4")
    make("jxl_samples_float_out_of_range", "info 27 19 16 5 3 1 1", frame(beyond[..., :3]))
    colors8, alpha8 = as_bytes(ramp[..., :3]), as_bytes(ramp[..., 3:])

    def multiply(p):
        return np.concatenate([np.round(p[..., :3] / 255.0 * p[..., 3:]).astype(np.uint8), p[..., 3:]], -1)

    multiplied = multiply(np.concatenate([colors8, alpha8], -1))
    make("jxl_premultiplied", "info 27 19 8 0 3 1 1", "alpha 8 1", frame(multiplied))
    make("jxl_premultiplied_lossy", "info 27 19 8 0 3 1 0", "alpha 8 1", frame(multiplied, lossless=0, distance=0.5))
    straight = np.concatenate([colors8, alpha8], -1)
    marks = (x // 5 % 2 * 255).astype(np.uint8)
    make("jxl_extra_depth", "info 27 19 8 0 3 1 1", "extra 1 8", frame(colors8, planes=[marks]), source=np.dstack([colors8, np.full((19, 27), 255, np.uint8)]))
    make("jxl_extra_after_alpha", "info 27 19 8 0 3 1 1", "alpha 8 0", "extra 1 8", "extra 3 8", "extra 6 8",
         frame(straight, planes=[marks, 255 - marks, marks]), source=straight)
    make("jxl_extra_spot_color", "info 27 19 8 0 3 1 1", "extra 2 8 1 0.25 0 0.75", frame(colors8, planes=[marks]))
    make("jxl_extra_spot_color_and_alpha", "info 27 19 8 0 3 1 1", "alpha 8 0", "extra 2 8 0 1 0 1", frame(straight, planes=[marks]))
    wide = with_alpha(smooth(48, 40))
    for factor in [2, 4, 8]:
        cjxl(f"jxl_alpha_resampled_{factor}", wide, "-d", "1", f"--ec_resampling={factor}")

    # Lossy ("VarDCT") coding.
    sharp, soft = scene(56, 44, seed=21), smooth(56, 44)
    for distance in ["0.05", "0.5", "1", "2", "4", "8", "25"]:
        cjxl(f"jxl_distance_{distance}", sharp, "-d", distance, "-m", "0")
    for effort in range(1, 11):
        cjxl(f"jxl_lossy_effort_{effort}", scene(40, 48, seed=30 + effort), "-d", "1.5", "-e", str(effort), "-m", "0")
    # Blocks of up to 256 x 256: the larger, the smoother the picture.
    cjxl("jxl_blocks_large", smooth(272, 264) // 2 + 60, "-d", "6", "-e", "9", "-m", "0")
    cjxl("jxl_blocks_mixed", scene(290, 130, seed=5), "-d", "4", "-e", "8", "-m", "0")
    # Fine diagonals, checkerboards, thin stripes and noise for small/AFV/Hornuss transforms.
    yy, xx = np.mgrid[0:128, 0:128]
    blocks_sharp = np.full((128, 128, 4), 255, np.uint8)
    blocks_sharp[:64, :64, 0] = ((xx[:64, :64] + yy[:64, :64]) % 2) * 220 + 20
    blocks_sharp[:64, :64, 1] = (((xx[:64, :64] // 2) + (yy[:64, :64] // 2)) % 2) * 200 + 30
    blocks_sharp[:64, :64, 2] = ((xx[:64, :64] % 4 == 0) | (yy[:64, :64] % 4 == 0)) * 240
    diag = (xx[:64, 64:] - 64) - yy[:64, 64:]
    blocks_sharp[:64, 64:, 0] = np.where((diag % 16) < 8, 240, 20)
    blocks_sharp[:64, 64:, 1] = np.where(((xx[:64, 64:] + yy[:64, 64:]) % 13) < 6, 230, 30)
    blocks_sharp[:64, 64:, 2] = 128
    blocks_sharp[64:, :64, 0] = np.where((xx[64:, :64] % 6) < 2, 250, 10)
    blocks_sharp[64:, :64, 1] = np.where((yy[64:, :64] % 6) < 2, 250, 10)
    blocks_sharp[64:, :64, 2] = np.where(((xx[64:, :64] // 3) ^ (yy[64:, :64] // 5)) & 1, 200, 40)
    blocks_sharp[64:, 64:, :3] = np.random.default_rng(42).integers(0, 256, (64, 64, 3), np.uint8)
    cjxl("jxl_blocks_sharp", blocks_sharp, "-d", "2", "-e", "9", "-m", "0")
    for level in range(4):
        cjxl(f"jxl_edge_filter_{level}", sharp, "-d", "3", f"--epf={level}", "-m", "0")
    for on in range(2):
        cjxl(f"jxl_gaborish_{on}", sharp, "-d", "2", f"--gaborish={on}", "--epf=0", "-m", "0")
    cjxl("jxl_noise_photon", soft, "-d", "1", "--photon_noise_iso=6400", "-m", "0")
    cjxl("jxl_noise_photon_groups", smooth(270, 20), "-d", "2", "--photon_noise_iso=12800", "-m", "0")
    dotted = soft.copy()
    dotted[5::9, 4::11, :3] = 250
    cjxl("jxl_dots", dotted, "-d", "3", "--dots=1", "-e", "8", "-m", "0")
    cjxl("jxl_patches", flat_shapes(131, 70), "-d", "1", "--patches=1", "-e", "8", "-m", "0")
    cjxl("jxl_patches_off", flat_shapes(131, 70), "-d", "1", "--patches=0", "-e", "8", "-m", "0")
    for factor in [2, 4, 8]:
        cjxl(f"jxl_resampled_{factor}", soft, "-d", "1", f"--resampling={factor}", "-m", "0")
        cjxl(f"jxl_resampled_modular_{factor}", soft, "-d", "1", f"--resampling={factor}", "-m", "1")
    for factor in [2, 4, 8]:  # with upsampling weights of its own
        cjxl(f"jxl_resampled_nearest_{factor}", scene(26, 20, seed=2), "-d", "1", f"--resampling={factor}", "--already_downsampled", "--upsampling_mode=0")
    cjxl("jxl_progressive", sharp, "-d", "1", "-p")
    cjxl("jxl_progressive_ac", sharp, "-d", "1", "--progressive_ac")
    cjxl("jxl_progressive_quantized", sharp, "-d", "1", "--qprogressive_ac")
    for level in [1, 2]:
        cjxl(f"jxl_progressive_dc_{level}", scene(290, 70, seed=6), "-d", "3", f"--progressive_dc={level}")
    cjxl("jxl_lossy_groups_from_the_middle", scene(290, 270, seed=7), "-d", "8", "--group_order=1")
    cjxl("jxl_lossy_wide", smooth(2100, 12), "-d", "3", "-e", "4")
    for speed in [1, 2, 4]:
        cjxl(f"jxl_lossy_fast_decoding_{speed}", sharp, "-d", "1", f"--faster_decoding={speed}", "-m", "0")
    cjxl("jxl_lossy_alpha", wide, "-d", "1", "-a", "2")
    cjxl("jxl_lossy_exact_alpha", wide, "-d", "2", "-a", "0")
    cjxl("jxl_modular_lossy", sharp, "-d", "1", "-m", "1")
    cjxl("jxl_modular_lossy_strong", sharp, "-d", "6", "-m", "1")
    grey = as_bytes(ramp)[..., :1]
    make("jxl_lossy_grey", "info 27 19 8 0 1 1 0", frame(grey, lossless=0, distance=1))
    make("jxl_lossy_grey_alpha", "info 27 19 8 0 1 1 0", "alpha 8 0", frame(as_bytes(ramp)[..., [0, 3]], lossless=0, distance=1))
    make("jxl_lossy_16_bits", "info 27 19 16 0 3 1 0", frame(np.round(ramp[..., :3] * 65535).astype("<u2"), lossless=0, distance=0.5))
    make("jxl_lossy_float", "info 27 19 32 8 3 1 0", frame(ramp[..., :3].astype("<f4"), lossless=0, distance=0.5))

    # JPEG files packed without loss.
    for sample in ["1x1", "2x1", "1x2", "2x2"]:
        subprocess.run(["cjpeg", "-quality", "90", "-sample", sample, "-outfile", tmp("in.jpg")], check=True,
                       input=b"P6\n53 37\n255\n" + quadrants(53, 37).tobytes())
        cjxl(f"jxl_from_jpeg_{sample}", tmp("in.jpg"), "-j", "1")
    subprocess.run(["cjpeg", "-quality", "80", "-grayscale", "-progressive", "-restart", "2B", "-outfile", tmp("in.jpg")], check=True,
                   input=b"P6\n53 37\n255\n" + quadrants(53, 37).tobytes())
    cjxl("jxl_from_jpeg_grey_progressive", tmp("in.jpg"), "-j", "1")
    subprocess.run(["cjpeg", "-quality", "90", "-rgb", "-outfile", tmp("in.jpg")], check=True, input=b"P6\n53 37\n255\n" + quadrants(53, 37).tobytes())
    cjxl("jxl_from_jpeg_rgb", tmp("in.jpg"), "-j", "1")
    cjxl("jxl_from_jpeg_no_reconstruction", tmp("in.jpg"), "-j", "1", "--allow_jpeg_reconstruction=0", "--jpeg_reconstruction_cfl=0")

    # Orientation. The expected picture is the turned one.
    for orientation in range(1, 9):
        make(f"jxl_orientation_{orientation}", f"info 29 23 8 0 3 {orientation} 1", frame(small[..., :3]))
    make("jxl_orientation_6_lossy_alpha", "info 48 40 8 0 3 6 0", "alpha 8 0", frame(wide, lossless=0, distance=1))

    # Colour encodings: space, white point, primaries, transfer, gamma (color_encoding.h).
    muted = as_bytes(ramp[..., :3] * 0.6 + 0.2)
    for name, color in {"srgb": "0 1 1 13 0", "linear": "0 1 1 8 0", "gamma": "0 1 1 65535 0.45455", "709": "0 1 1 1 0",
                        "p3": "0 1 11 13 0", "2020": "0 1 9 1 0", "dci_p3": "0 11 11 17 0", "white_e": "0 10 1 13 0"}.items():
        make(f"jxl_color_{name}", "info 27 19 8 0 3 1 1", f"color {color}", frame(muted))
        make(f"jxl_color_{name}_lossy", "info 27 19 8 0 3 1 0", f"color {color}", frame(muted, lossless=0, distance=0.3))
    make("jxl_color_grey_linear", "info 27 19 8 0 1 1 1", "color 1 1 1 8 0", frame(grey))
    make("jxl_color_grey_gamma", "info 27 19 8 0 1 1 1", "color 1 1 1 65535 0.45455", frame(grey))
    make("jxl_color_custom", "info 27 19 8 0 3 1 1", "custom_color 0.3457 0.3585 0.64 0.33 0.21 0.71 0.15 0.06 13", frame(muted))
    make("jxl_color_custom_lossy", "info 27 19 8 0 3 1 0", "custom_color 0.3457 0.3585 0.64 0.33 0.21 0.71 0.15 0.06 13", frame(muted, lossless=0, distance=0.3))
    srgb_icc = srgb_profile()
    make("jxl_color_icc_srgb", "info 27 19 8 0 3 1 1", f"icc {srgb_icc}", frame(muted))
    make("jxl_color_icc_srgb_lossy", "info 27 19 8 0 3 1 0", f"icc {srgb_icc}", frame(muted, lossless=0, distance=0.3))
    make("jxl_nits", "info 27 19 8 0 3 1 0", "nits 400", frame(muted, lossless=0, distance=1))

    # Frames laid over each other: without a duration they make one picture.
    base = with_alpha(smooth(30, 24))
    piece = with_alpha(scene(14, 11, seed=22))
    solid = piece | np.array([0, 0, 0, 255], np.uint8)
    head = ["info 30 24 8 0 3 1 1", "alpha 8 0"]
    for name, blend in {"replace": 0, "add": 1, "blend": 2, "multiply_add": 3, "multiply": 4}.items():
        for place, at in {"inside": (5, 6), "over_the_corner": (-4, -3), "over_the_end": (22, 18)}.items():
            make(f"jxl_layers_{name}_{place}", *head, frame(base, save=1), frame(piece, at=at, blend=blend, source=1))
    make("jxl_layers_premultiplied", "info 30 24 8 0 3 1 1", "alpha 8 1", frame(multiply(base), save=1), frame(multiply(piece), at=(5, 6), blend=2, source=1))
    make("jxl_layers_outside", *head, frame(base, save=1), frame(piece, at=(40, 3), blend=2, source=1))
    make("jxl_layers_alpha_mode_apart", *head, frame(base, save=1), frame(solid, at=(5, 6), blend=2, source=1, more="1000=0"))
    make("jxl_layers_no_alpha", "info 30 24 8 0 3 1 1", frame(base[..., :3], save=1), frame(piece[..., :3], at=(3, 3), blend=1, source=1))
    make("jxl_layers_lossy", "info 30 24 8 0 3 1 0", "alpha 8 0", frame(base, save=1, lossless=0, distance=1),
         frame(piece, at=(5, 6), blend=2, source=1, lossless=0, distance=1))
    make("jxl_layers_of_three", *head, frame(base, save=1), frame(solid, at=(1, 1), source=1, save=2), frame(piece, at=(12, 9), blend=2, source=2))
    make("jxl_layers_smaller_first", *head, frame(solid, at=(4, 5), save=1), frame(piece, at=(10, 9), blend=2, source=1))

    # Animations.
    make("jxl_animation", *head, "animation 100 1 3", frame(base, ticks=20, save=1), frame(piece, ticks=5, at=(2, 2), blend=2, source=1, save=1),
         frame(piece, ticks=30, at=(15, 12), blend=2, source=1))
    make("jxl_animation_forever", *head, "animation 1000 1 0", frame(base, ticks=40), frame(base[::-1].copy(), ticks=250))
    make("jxl_animation_film_speed", *head, "animation 24000 1001 0", frame(base, ticks=1), frame(base[::-1].copy(), ticks=24))
    make("jxl_animation_quick", *head, "animation 1000 1 0", frame(base, ticks=10), frame(base[::-1].copy(), ticks=11))
    make("jxl_animation_from_references", *head, "animation 10 1 0", frame(base, ticks=1, save=1), frame(solid, ticks=2, at=(3, 3), source=1, save=2),
         frame(piece, ticks=3, at=(9, 9), blend=2, source=1), frame(piece, ticks=4, at=(0, 0), blend=2, source=2, save=1), frame(piece, ticks=5, at=(8, 0), blend=2, source=1))
    make("jxl_animation_hidden_layers", *head, "animation 10 1 0", frame(base, ticks=0, save=1), frame(solid, ticks=2, at=(3, 3), source=1, save=1),
         frame(piece, ticks=0, at=(9, 9), blend=2, source=1, save=1), frame(piece, ticks=3, at=(0, 0), blend=2, source=1))
    make("jxl_animation_lossy", "info 56 44 8 0 3 1 0", "animation 10 1 2", frame(soft[..., :3], ticks=1, lossless=0, distance=1),
         frame(sharp[..., :3], ticks=2, lossless=0, distance=1))
    make("jxl_animation_turned", "info 30 24 8 0 3 8 1", "alpha 8 0", "animation 10 1 0", frame(base, ticks=1), frame(piece, ticks=1, at=(4, 4)))

    # Hand-assembled PreviewHeader and Splines codestreams, verified by libjxl.
    put(path("jxl_preview.jxl"), make_jxl_preview())
    add("jxl_preview")
    put(path("jxl_splines.jxl"), make_jxl_splines())
    add("jxl_splines")

    # Refused, or shown without a promise about the colours: not listed.
    def unlisted(name, *script):
        subprocess.run([JXL_TOOL, "make", path(name + ".jxl")], input="\n".join(script) + "\n", text=True, check=True)
    unlisted("jxl_other_cmyk", "info 27 19 8 0 3 1 1", "extra 4 8", f"icc {cmyk_profile()}", frame(colors8, planes=[marks]))
    unlisted("jxl_other_pq", "info 27 19 10 0 3 1 0", "color 0 1 9 16 0", "nits 1000", frame(np.round(ramp[..., :3] * 1023).astype("<u2"), lossless=0, distance=1))
    unlisted("jxl_other_hlg", "info 27 19 10 0 3 1 0", "color 0 1 9 18 0", frame(np.round(ramp[..., :3] * 1023).astype("<u2"), lossless=0, distance=1))
    unlisted("jxl_other_pq_lossless", "info 27 19 10 0 3 1 1", "color 0 1 9 16 0", "nits 1000", frame(np.round(ramp[..., :3] * 1023).astype("<u2"), lossless=1))
    unlisted("jxl_other_hlg_lossless", "info 27 19 10 0 3 1 1", "color 0 1 9 18 0", frame(np.round(ramp[..., :3] * 1023).astype("<u2"), lossless=1))

    dot = np.full((1, 1, 4), 255, np.uint8)
    unlisted("jxl_other_many_frames", "info 1024 1024 8 0 3 1 1", "alpha 8 0", "animation 10 1 0",
             *[frame(dot, ticks=1, at=(i, 0)) for i in range(400)])

    put(path("jxl.txt"), ("\n".join(listing) + "\n").encode())


def cmyk_profile():
    """A CMYK profile of the simplest kind: one table of two steps each way (ICC.1 10.10, lut8Type)."""
    identity = bytes(range(256))
    lab = b"".join(bytes([0 if k else 255 * (3 - c - m - y) // 3, 128, 128])
                   for c in range(2) for m in range(2) for y in range(2) for k in range(2))
    table = struct.pack(">4s4xBBBx9i", b"mft1", 4, 3, 2, *(65536 * (i % 4 == 0) for i in range(9)))
    table += identity * 4 + lab + identity * 3
    text = b"text\0\0\0\0none\0\0\0\0"
    description = b"desc\0\0\0\0" + struct.pack(">I", 5) + b"CMYK\0" + bytes(79)
    white = b"XYZ \0\0\0\0" + struct.pack(">3i", 63190, 65536, 54061)
    tags, body, at = b"", b"", 128 + 4 + 12 * 4
    for name, value in [(b"desc", description), (b"cprt", text), (b"wtpt", white), (b"A2B0", table)]:
        value += bytes(-len(value) % 4)
        tags += name + struct.pack(">II", at + len(body), len(value))
        body += value
    head = struct.pack(">I4sI4s4s4s12s4sIIIIQI3iI44x", at + len(body), b"\0" * 4, 0x02400000, b"prtr", b"CMYK", b"Lab ",
                       struct.pack(">6H", 2026, 1, 1, 0, 0, 0), b"acsp", 0, 0, 0, 0, 0, 0, 63190, 65536, 54061, 0)
    put(tmp("cmyk.icc"), head + struct.pack(">I", 4) + tags + body)
    return tmp("cmyk.icc")


def srgb_profile():
    from PIL import ImageCms
    put(tmp("srgb.icc"), ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes())
    return tmp("srgb.icc")


class JxlBits:
    def __init__(self):
        self.bits = []

    def put(self, val, n):
        for i in range(n):
            self.bits.append((val >> i) & 1)

    def copy(self, data, start, end):
        for p in range(start, end):
            self.bits.append((data[p >> 3] >> (p & 7)) & 1)

    def align(self):
        while len(self.bits) % 8:
            self.bits.append(0)

    def finish(self):
        self.align()
        out = bytearray()
        for i in range(0, len(self.bits), 8):
            b = 0
            for j in range(8):
                b |= self.bits[i + j] << j
            out.append(b)
        return bytes(out)


def make_jxl_preview():
    """16x16 codestream with an 8x8 PreviewHeader and preview frame before the main frame."""
    for size, color, tag in [(8, [220, 40, 40], "prev8"), (16, [40, 120, 220], "prev16")]:
        Image.fromarray(np.full((size, size, 3), color, np.uint8)).save(tmp(f"{tag}.png"))
        subprocess.check_call(["cjxl", "--quiet", "--num_threads=0", tmp(f"{tag}.png"), tmp(f"{tag}.jxl"),
                               "-d", "1", "-m", "1", "-e", "1"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    d8, d16 = open(tmp("prev8.jxl"), "rb").read(), open(tmp("prev16.jxl"), "rb").read()
    bw = JxlBits()
    bw.put(0x0aff, 16)
    bw.put(1, 1); bw.put(1, 5); bw.put(1, 3)  # SizeHeader 16x16
    bw.put(0, 1); bw.put(1, 1)  # all_default=0, extra_fields=1
    bw.put(0, 3); bw.put(0, 1); bw.put(1, 1)  # orientation=1, no intrinsic, have_preview=1
    bw.put(1, 1); bw.put(2, 2); bw.put(0, 5); bw.put(1, 3)  # PreviewHeader 8x8 (div8=1)
    bw.put(0, 1); bw.put(0, 1); bw.put(0, 2); bw.put(1, 1)  # no anim, 8-bit, mod16
    bw.put(0, 2); bw.put(1, 1); bw.put(1, 1); bw.put(1, 1)  # 0 extra, xyb, default color, default tone
    bw.put(0, 2); bw.put(1, 1)  # extensions=0, default_transform=1
    return bw.finish() + d8[4:] + d16[4:]


def make_jxl_splines():
    """32x32 codestream with two Catmull-Rom splines (varying color/sigma DCT and quant adjustment)."""
    Image.fromarray(np.full((32, 32, 3), [30, 30, 30], np.uint8)).save(tmp("sp32.png"))
    subprocess.check_call(["cjxl", "--quiet", "--num_threads=0", tmp("sp32.png"), tmp("sp32.jxl"),
                           "-d", "1", "-m", "1", "-e", "1"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    d = open(tmp("sp32.jxl"), "rb").read()
    sp = JxlBits()
    sp.put(0, 1); sp.put(1, 1); sp.put(0, 2); sp.put(1, 1)  # no lz77, simple ctx, 1 cluster, prefix
    sp.put(4, 4); sp.put(0, 3); sp.put(0, 3)  # HybridUint(4, 0, 0)
    sp.put(1, 1); sp.put(3, 4); sp.put(7, 3)  # alphabet_size = 16
    sp.put(1, 2); sp.put(3, 2)  # SimplePrefixCode: 4 symbols [0, 2, 10, 12]
    for s in [0, 2, 10, 12]:
        sp.put(s, 4)
    sp.put(0, 1)
    c0, c2, c10, c12 = 0, 2, 1, 3
    sp.put(c2, 2)  # num_splines = 1 + 2 = 3? Wait: with c2=2, num_splines=3 (2+1). Let's put 3 curved splines!
    sp.put(c10, 2); sp.put(c10, 2)  # spline 0 start: (10, 10)
    sp.put(c12, 2); sp.put(c2, 2)   # spline 1 delta: (+6, +1) -> (16, 11)
    sp.put(c2, 2); sp.put(c12, 2)   # spline 2 delta: (+1, +6) -> (17, 17)
    sp.put(c2, 2)  # quantization_adjustment = UnpackSigned(2) = +1
    # Spline 0: 2 control points, varying color & sigma DCT
    sp.put(c2, 2)
    sp.put(c12, 2); sp.put(c10, 2)
    sp.put(c10, 2); sp.put(c2, 2)
    for ch in range(3):
        sp.put(c12 if ch == 1 else c2, 2)
        sp.put(c2 if ch == 0 else c0, 2)
        for _ in range(30):
            sp.put(c0, 2)
    sp.put(c12, 2); sp.put(c2, 2)
    for _ in range(30):
        sp.put(c0, 2)
    # Spline 1: 2 control points (avoids 0-cp where libjxl and jxl-oxide disagree by 12)
    sp.put(c2, 2)
    sp.put(c2, 2); sp.put(c12, 2)
    sp.put(c12, 2); sp.put(c2, 2)
    for ch in range(3):
        sp.put(c12 if ch == 1 else c0, 2)
        for _ in range(31):
            sp.put(c0, 2)
    sp.put(c10, 2)
    for _ in range(31):
        sp.put(c0, 2)
    # Spline 2: 2 control points going the other way
    sp.put(c2, 2)
    sp.put(c2, 2); sp.put(c10, 2)
    sp.put(c10, 2); sp.put(c12, 2)
    for ch in range(3):
        sp.put(c10 if ch == 2 else c2, 2)
        for _ in range(31):
            sp.put(c0, 2)
    sp.put(c10, 2)
    for _ in range(31):
        sp.put(c0, 2)
    sp.copy(d, 80, len(d) * 8)
    sec = sp.finish()
    fw = JxlBits()
    fw.copy(d, 0, 36)
    fw.put(1, 2); fw.put(15, 4)  # flags = 16 (SPLINES)
    fw.copy(d, 38, 59)
    fw.put(0, 1); fw.put(0, 2); fw.put(len(sec), 10)  # TOC
    return fw.finish() + sec


SETS = [lossy, lossless, alpha_plane, animation, gif, jpeg, deflate, tiff, jpeg_kinds, jxl]

if __name__ == "__main__":
    # With names of sets, makes only those.
    chosen = [s for s in SETS if s.__name__ in sys.argv[1:]] if sys.argv[1:] else SETS
    if lossy in chosen or lossless in chosen or alpha_plane in chosen or animation in chosen:
        build_dixie.build(RFC, tmp("dixie"))
        subprocess.check_call(["gcc", "-O1", os.path.join(TOOLS, "libwebp_ref.c"), "-lwebp", "-lwebpdemux", "-o", LIBWEBP])
    for make_set in chosen:
        make_set()
