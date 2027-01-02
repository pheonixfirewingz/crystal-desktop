"""Render with other programs the drawings of tests/spec/svg.rs.

    mkdir DIR
    CRYSTAL_IMAGE_SPEC_DUMP=DIR cargo test -p crystal-image --test '*' svg::
    python3 crosscheck_svg.py DIR [RESVG_REF]

Compares the points the tests look at with what librsvg (rsvg-convert) draws
and, given the program built from tools/resvg_ref.rs, with resvg. This checks
the tests, not crystal-image. A point that neither of them confirms needs a look
at the specification.
"""
import os
import re
import subprocess
import sys

import numpy as np
from PIL import Image

# Points where the expectation is the specification's and a renderer departs, by a pattern of the name.
KNOWN = {}


def compare(program, directory, name):
    out = os.path.join(directory, "out.png")
    if os.path.exists(out):
        os.remove(out)
    file = os.path.join(directory, name + ".svg")
    command = ["rsvg-convert", file, "-o", out] if program == "rsvg" else [program, file, out]
    done = subprocess.run(command, capture_output=True, text=True, timeout=60)
    if done.returncode or not os.path.exists(out):
        return ["refused: " + done.stderr.strip()[-120:]]
    image = np.asarray(Image.open(out).convert("RGBA")).astype(float)
    lines = open(os.path.join(directory, name + ".probes")).read().split("\n")
    w, h, tolerance = map(int, lines[0].split())
    problems = []
    for line in filter(None, lines[1:]):
        x, y, *want = map(float, line.split())
        rows, columns = image.shape[:2]
        got = image[min(int(y * rows / h), rows - 1), min(int(x * columns / w), columns - 1)]
        want = np.array(want)
        off = np.abs(np.append(got[:3] * got[3] / 255, got[3]) - np.append(want[:3] * want[3] / 255, want[3])).max()
        if off > tolerance + 1.5:
            problems.append(f"({x:g}, {y:g}): expected {want.astype(int).tolist()}, got {got.astype(int).tolist()}")
    if (image.shape[1], image.shape[0]) != (w, h):
        problems.append(f"size {image.shape[1]}x{image.shape[0]}, expected {w}x{h}")
    return problems


def main(directory, *others):
    names = sorted(n[:-4] for n in os.listdir(directory) if n.endswith(".svg"))
    unconfirmed = 0
    for name in names:
        results = {os.path.basename(p): compare(p, directory, name) for p in ("rsvg", *others)}
        if not any(results.values()):
            continue
        reason = next((why for pattern, why in KNOWN.items() if re.search(pattern, name)), None)
        alone = all(results.values()) and reason is None
        unconfirmed += alone
        print(f"{name}{' CONFIRMED BY NONE' if alone else ''}" + (f"\n    {reason}" if reason else ""))
        for program, problems in results.items():
            if problems:
                print(f"    {program}: " + "; ".join(problems[:3]))
    print(f"{len(names)} drawings, {unconfirmed} confirmed by none")
    return unconfirmed


if __name__ == "__main__":
    sys.exit(bool(main(*sys.argv[1:])))
