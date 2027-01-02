"""Decode with Pillow, and TIFF with libtiff, the streams that the tests assemble themselves.

    mkdir DIR
    CRYSTAL_IMAGE_SPEC_DUMP=DIR cargo test -p crystal-image --test '*'
    python3 crosscheck.py DIR

This checks the tests, not crystal-image: a stream that Pillow (libwebp,
its own GIF, libjpeg-turbo, its own BMP, QOI and PNG code) reads as the
test expects was built right. Differences need a look at the specification,
since Pillow departs from it in places; those known are listed below.
"""
import ctypes
import ctypes.util
import os
import re
import struct
import sys

import numpy as np
from PIL import Image, ImageSequence

# Where Pillow and not the expectation departs, by the start of the name.
KNOWN = {
    "ico_no_alpha": "Pillow and GdkPixbuf show nothing; with no alpha in any pixel, Windows takes the mask",
    "jpeg_1x65535": "libjpeg stops at 65500; T.81 B.2.2 has 65535",
    "jpeg_65535x1": "libjpeg stops at 65500; T.81 B.2.2 has 65535",
    "jpeg_sampling_": "libjpeg enlarges by whole factors only; T.81 A.1.1 allows any",
    "netpbm_P7": "neither reads PAM this far; pam.txt",
    'netpbm_header_"P7': "neither reads PAM this far; pam.txt",
    'netpbm_header_"P': "neither allows a comment right after a number; ppm.txt, pbm.txt",
    "alph_first_byte": "libwebp refuses reserved bits; RFC 9649 2.7.1.2: readers MUST ignore them",
    "apng_dispose_2_blend_1": "Pillow leaves the opaque pixels of the disposed frame; PNG 11.3.6.2 reverts them",
    "apng_static_image_apart": "Pillow counts the static image as a frame; PNG 4.9.1 does not",
    "bmp_32_bit_masks": "Pillow knows only a few mask layouts",
    "bmp_565_masks": "Pillow widens 5 and 6 bits by cutting, one step apart at most",
    "gif_disposal_2": "Pillow restores to the background colour, Crystal to transparent",
    "gif_part_of_the_screen": "as gif_disposal_2, for the area no image covers",
    "gif_restore_to_previous": "as gif_disposal_2, for the area no image covers",
    "png_color_0_depth_16": "Pillow clips 16-bit grey instead of scaling it; PNG 13.12",
    "png_grey_tRNS": "Pillow compares the transparent sample after or without scaling; PNG 11.3.1.1",
    "png_rgb_tRNS_depth_16": "Pillow compares only 8 bits; PNG 11.3.1.1",
    "qoi_index_after_a_run": "Pillow does not index a run's pixel; the format indexes every pixel seen",
    "vp8l_alpha_hint_off": "Pillow drops the alpha; RFC 9649 3.4 calls the bit a hint, and libwebp itself decodes it",
    "webp_junk_after_alpha": "libwebp refuses; RFC 9649 2.7: unknown chunks MAY appear out of order",
    "webp_longer_VP8X": "libwebp refuses; RFC 9649 2.7: unknown fields MUST be ignored",
    "webp_reserved_bits": "libwebp's demuxer refuses; RFC 9649 2.7: readers MUST ignore them",
    "webp_stray_ANIM": "libwebp's demuxer refuses; RFC 9649 2.7.1.1: the chunk MUST be ignored",
}


# The same for libtiff, whose RGBA interface does not show everything its codecs read.
KNOWN_TIFF = {
    r"(rgb_|3x|predictor_3x)[24]_bits": "libtiff shows no RGB of 2 or 4 bits",
    r"alpha_\w+_2x": "libtiff drops the alpha of grey pictures",
    r"alpha_unspecified_4x|predictor_4x": "libtiff takes an unspecified fourth sample for alpha",
    r"extra_samples_\[0,_2": "libtiff looks at the first extra sample only; section 8 gives each one its kind",
    r"8x8_.*Huffman": "libtiff misses the last run when it ends in the strip's last bits; section 10 pads to a byte only",
    r"ycbcr_reference_range": "libtiff scales chroma in integers",
}


def expected_frames(path):
    data = open(path, "rb").read()
    at = 0
    while at < len(data):
        w, h, delay = struct.unpack_from("<IIQ", data, at)
        at += 16
        yield np.frombuffer(data, np.uint8, w * h * 4, at).reshape(h, w, 4).astype(int), delay
        at += w * h * 4


def libtiff(path):
    """The first page through TIFFReadRGBAImage, which gives premultiplied RGBA."""
    lib = ctypes.CDLL(ctypes.util.find_library("tiff"))
    lib.TIFFOpen.restype = ctypes.c_void_p
    lib.TIFFSetErrorHandler(None)
    lib.TIFFSetWarningHandler(None)
    handle = ctypes.c_void_p(lib.TIFFOpen(path.encode(), b"r"))
    if not handle:
        raise ValueError("libtiff refuses")
    w, h = ctypes.c_uint32(), ctypes.c_uint32()
    lib.TIFFGetField(handle, 256, ctypes.byref(w))
    lib.TIFFGetField(handle, 257, ctypes.byref(h))
    raster = np.zeros((h.value, w.value), "<u4")
    top_left, stop = 1, 1
    done = lib.TIFFReadRGBAImageOriented(handle, w, h, raster.ctypes.data_as(ctypes.c_void_p), top_left, stop)
    lib.TIFFClose(handle)
    if not done:
        raise ValueError("libtiff does not show it")
    return raster.view(np.uint8).reshape(h.value, w.value, 4).astype(int)


def gdk_pixbuf_agrees(path, want):
    """A second opinion, where Pillow refuses or differs: GdkPixbuf, to within one step."""
    try:
        import gi
        gi.require_version("GdkPixbuf", "2.0")
        from gi.repository import GdkPixbuf
        pixbuf = GdkPixbuf.Pixbuf.new_from_file(path)
    except Exception:
        return False
    w, h, n, stride = pixbuf.get_width(), pixbuf.get_height(), pixbuf.get_n_channels(), pixbuf.get_rowstride()
    if (h, w, 4) != want.shape:
        return False
    samples = np.frombuffer(pixbuf.get_pixels(), np.uint8)
    got = np.full((h, w, 4), 255)
    for y in range(h):
        got[y, :, :n] = samples[y * stride:y * stride + w * n].reshape(w, n)
    return np.abs(premultiplied(got) - premultiplied(want)).max() <= 1


def premultiplied(p):
    a = p[..., 3:]
    return np.concatenate([(2 * p[..., :3] * a + 255) // 510, a], -1)


def main(directory):
    names = sorted(n[:-5] for n in os.listdir(directory) if n.endswith(".file"))
    good = bad = unexplained = 0
    for name in names:
        want = list(expected_frames(os.path.join(directory, name + ".expected")))
        try:
            if name.startswith("tiff"):
                off = np.abs(libtiff(os.path.join(directory, name + ".file")) - premultiplied(want[0][0])).max()
                if off > 2:
                    raise ValueError(f"differs by {off}")
                good += 1
                continue
            im = Image.open(os.path.join(directory, name + ".file"))
            got = [np.asarray(f.convert("RGBA")).astype(int) for f in ImageSequence.Iterator(im)]
            if len(got) != len(want):
                problem = f"{len(got)} frames, expected {len(want)}"
            else:
                off = [np.abs(premultiplied(g) - premultiplied(w)).max() if g.shape == w.shape else 999
                       for g, (w, _) in zip(got, want)]
                problem = f"differs by {off}" if max(off) > (2 if name.startswith(("png", "bmp")) and "16" in name or name.startswith("bmp_5") else 0) else ""
        except Exception as error:
            problem = f"{type(error).__name__}: {error}"
        if problem and len(want) == 1 and not name.startswith("tiff") and gdk_pixbuf_agrees(os.path.join(directory, name + ".file"), want[0][0]):
            problem = ""
        if problem:
            bad += 1
            reason = next((why for part, why in KNOWN_TIFF.items() if re.match("tiff_" + f"({part})", name)), None)
            reason = reason or next((why for start, why in KNOWN.items() if name.startswith(start)), None)
            unexplained += reason is None
            print(f"{name}: {problem}\n    " + (reason or "NOT EXPLAINED"))
        else:
            good += 1
    print(f"{good} agree, {bad} differ, {unexplained} of them unexplained")
    return unexplained


if __name__ == "__main__":
    sys.exit(bool(main(sys.argv[1])))
