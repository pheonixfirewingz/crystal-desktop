"""Extract the reference VP8 decoder printed in RFC 6386 section 20 and build it.

Usage: build_dixie.py rfc6386.txt BUILD_DIR   (prints nothing; makes BUILD_DIR/dixie)

Two misprints and two missing headers keep the text from compiling as it is;
the fixes below touch no decoding step.
"""
import os
import re
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
UNITS = "dixie dixie_loopfilter idct_add modemv predict tokens vpx_image".split()


def build(rfc, out):
    lines = open(rfc, encoding="latin-1").read().split("\n")
    start = next(i for i, l in enumerate(lines) if l.startswith("20.") and "Attachment One" in l)
    files, name, inside = {}, None, False
    for line in lines[start:]:
        if line.startswith("21."):
            break
        heading = re.match(r"20\.\d+\.\s+(\S+)$", line)
        if heading:
            name = heading.group(1)
            files[name] = []
        elif "Begin code block" in line:
            inside = True
        elif "End code block" in line:
            inside = False
        elif re.match(r"^Bankoski, et al\.|^RFC 6386 |^\f$", line):
            if inside:
                files[name].append("\0")  # page break
        elif inside:
            files[name].append(line.replace("\f", ""))
    os.makedirs(os.path.join(out, "vpx"), exist_ok=True)
    for name, text in files.items():
        text = re.sub(r"\n+\0\n+\0?\n*(?:\0\n*)*", "\n", "\n".join(text)).replace("\0", "")
        if name == "tokens.c":  # a "*" is missing from the declaration
            text = text.replace("short              coeffs = tokens", "short             *coeffs = tokens")
        if name == "vpx_image.c":  # the header calls it VPX_IMGFMT_RGB555
            text = text.replace("VPX_IMG_FMT_RGB555:", "VPX_IMGFMT_RGB555:")
        with open(os.path.join(out, name), "w") as f:
            f.write(text + "\n")
    shutil.copy(os.path.join(HERE, "dixie_shim.h"), os.path.join(out, "vpx_codec_internal.h"))
    shutil.copy(os.path.join(HERE, "dixie_main.c"), out)
    open(os.path.join(out, "vpx_config.h"), "w").close()
    for name in ("vpx_image.h", "vpx_integer.h"):
        shutil.copy(os.path.join(out, name), os.path.join(out, "vpx", name))
    subprocess.check_call(
        ["gcc", "-std=gnu99", "-O1", "-w", "-fno-strict-aliasing", "-fwrapv", "-I.", "dixie_main.c"]
        + [u + ".c" for u in UNITS] + ["-o", "dixie"], cwd=out)


if __name__ == "__main__":
    build(sys.argv[1], sys.argv[2])
