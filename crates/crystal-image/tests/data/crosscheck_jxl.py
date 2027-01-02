"""Compare the JPEG XL expectations with a second decoder, jxl-oxide.

python3 crosscheck_jxl.py JXL_OXIDE_REF, the program tools/jxl_oxide_ref.rs built
with jxl-oxide. Prints each file whose largest difference (of premultiplied
8-bit channels) is over 1 and that KNOWN does not explain.
"""
import os
import struct
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

KNOWN = {
    "jxl_size_9x1_lossy": "jxl-oxide gives values over twice the source's; libjxl is within 2 of it",
    "jxl_nits": "jxl-oxide brightens the picture; libjxl is within 1 of the source",
}

HERE = os.path.dirname(os.path.abspath(__file__))


def premultiplied(p):
    p = p.astype(int)
    return np.concatenate([(2 * p[..., :3] * p[..., 3:] + 255) // 510, p[..., 3:]], -1)


def frames(path):
    raw, at = open(path, "rb").read(), 0
    while at < len(raw):
        w, h, _ = struct.unpack_from("<III", raw, at)
        p = np.frombuffer(raw, "<f4", w * h * 4, at + 12).reshape(h, w, 4)
        at += 12 + w * h * 16
        yield np.floor(np.clip(p, 0, 1) * 255.0 + 0.5)


agree = 0
out = tempfile.mktemp()
for line in open(os.path.join(HERE, "jxl.txt")):
    name, _, *pictures = line.split()
    run = subprocess.run([sys.argv[1], os.path.join(HERE, name + ".jxl"), out], capture_output=True, text=True)
    if run.returncode:
        print(name, "fails:", run.stderr.strip().splitlines()[1][:150])
        continue
    got = [premultiplied(p) for p in frames(out)]
    if "premultiplied" in name:  # jxl-oxide gives the samples as stored
        got = [p.astype(int) for p in frames(out)]
    want = [premultiplied(np.asarray(Image.open(os.path.join(HERE, p.split(":")[0])).convert("RGBA"))) for p in pictures]
    if [p.shape for p in got] != [p.shape for p in want]:
        print(name, "shapes", [p.shape for p in got], [p.shape for p in want])
        continue
    off = [abs(a - b) for a, b in zip(got, want)]
    worst = max(int(d.max()) for d in off)
    if worst > 1 and name in KNOWN:
        print(name, "is known:", KNOWN[name])
    elif worst > 1:
        print(name, "off by", worst, "in", sum(int((d.max(-1) > 1).sum()) for d in off), "pixels")
    else:
        agree += 1
print(agree, "agree")
