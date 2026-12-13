#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow"]
# ///
"""Cut a nautilus-mcp content pack out of real screenshots.

    packtool.py init  <dir> --title T [--app PKG] [--ref 1336x752]
    packtool.py shot  <out.png> [--serial S] [--ref 1336x752]
    packtool.py grid  <shot> <out.png> [--rect x1,y1,x2,y2] [--scale N] [--step N]
    packtool.py runs  <shot> <x1,y1,x2,y2> --ink light|dark [--level N]
    packtool.py cut   <shot> <x1,y1,x2,y2> <out.png> [--mask none|light|dark|circle|border:N] [--level N] [--rim N]
    packtool.py case  <shot> <x1,y1,x2,y2> <out.png> [--blank x1,y1,x2,y2]...
    packtool.py add   <dir> <name> <file> <x1,y1,x2,y2> <score> [scales]
    packtool.py expect <dir> <case.png> <template> yes|no

Coordinates are always the pack's reference pixels (the screenshot as
`shot` saved it), and rectangles are x1,y1,x2,y2 with x2/y2 exclusive.
"""

import argparse
import re
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

# The matcher refuses a template whose opaque pixels vary less than this
# (standard deviation over R, G and B together): it would match any flat patch.
MIN_SPREAD = 8.0


def rect(s):
    n = [int(v) for v in s.split(",")]
    if len(n) != 4 or n[0] >= n[2] or n[1] >= n[3]:
        raise argparse.ArgumentTypeError(f"{s!r}: want x1,y1,x2,y2 with x1<x2, y1<y2")
    return tuple(n)


def size(s):
    m = re.fullmatch(r"(\d+)x(\d+)", s)
    if not m:
        raise argparse.ArgumentTypeError(f"{s!r}: want WxH")
    return int(m[1]), int(m[2])


def load(path):
    return Image.open(path).convert("RGBA")


def lum(px):
    r, g, b = px[:3]
    return 0.299 * r + 0.587 * g + 0.114 * b


def ink_mask(img, ink, level):
    """A 1-bit mask of the text pixels: light ones at or above `level`, dark
    ones at or below."""
    grey = img.convert("L")
    if ink == "light":
        return grey.point(lambda v: 255 if v >= level else 0)
    return grey.point(lambda v: 255 if v <= level else 0)


def default_level(ink):
    return 180 if ink == "light" else 90


def spread(img):
    """Standard deviation of the opaque pixels' channels, as the matcher sees it."""
    b = img.tobytes()
    vals = [v for i in range(0, len(b), 4) if b[i + 3] >= 128 for v in b[i : i + 3]]
    if not vals:
        return 0.0, 0
    mean = sum(vals) / len(vals)
    var = sum((v - mean) ** 2 for v in vals) / len(vals)
    return var**0.5, len(vals) // 3


# ---------------------------------------------------------------------------


def cmd_init(a):
    d = Path(a.dir)
    name = d.name
    if not re.fullmatch(r"[a-z0-9_-]{1,32}", name):
        sys.exit(f"{name!r}: a pack's directory is its name: up to 32 of a-z, 0-9, - and _")
    if (d / "pack.toml").exists():
        sys.exit(f"{d}/pack.toml exists; not overwriting")
    (d / "templates").mkdir(parents=True, exist_ok=True)
    (d / "cases").mkdir(exist_ok=True)
    w, h = a.ref
    lines = [f'name = "{name}"', f'title = "{a.title}"']
    if a.app:
        lines.append(f'app = "{a.app}"')
    lines += [
        "# The screen every area here is measured on; shots of another size are resampled to it.",
        f"reference = [{w}, {h}]",
        "# Templates pack.tap must never press: anything that spends, attacks or cannot be undone.",
        "no_tap = []",
    ]
    (d / "pack.toml").write_text("\n".join(lines) + "\n")
    (d / "templates.tsv").write_text(
        "# name\tfile (under templates/)\tarea x1,y1,x2,y2 (reference px)\tmin score\t[scales]\n"
    )
    (d / "screens.tsv").write_text(
        "# screen\ttemplates that must all be found\t[templates that must not be]\n"
        "# First match wins: overlays before what they cover.\n"
    )
    (d / "cases" / "cases.tsv").write_text("# case crop\ttemplate\tyes|no\n")
    print(f"created {d}: pack.toml, templates.tsv, screens.tsv, templates/, cases/cases.tsv")


def cmd_shot(a):
    cmd = ["adb"] + (["-s", a.serial] if a.serial else []) + ["exec-out", "screencap", "-p"]
    png = subprocess.run(cmd, capture_output=True, timeout=30, check=True).stdout
    out = Path(a.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(png)
    img = Image.open(out)
    native = img.size
    if native != a.ref:
        # Nearest-neighbour, as the hub resamples, so templates cut from this
        # are the pixels the matcher will be given.
        img.convert("RGBA").resize(a.ref, Image.NEAREST).save(out)
    print(f"{out}: {a.ref[0]}x{a.ref[1]}" + (f" (resampled from {native[0]}x{native[1]})" if native != a.ref else ""))


def cmd_grid(a):
    img = load(a.shot)
    x0, y0 = 0, 0
    if a.rect:
        x0, y0 = a.rect[0], a.rect[1]
        img = img.crop(a.rect)
    k = a.scale
    big = img.resize((img.width * k, img.height * k), Image.NEAREST).convert("RGB")
    d = ImageDraw.Draw(big)
    step = a.step or (50 if k == 1 else max(5, 50 // k))
    first_x = (x0 + step - 1) // step * step
    for x in range(first_x, x0 + img.width, step):
        px = (x - x0) * k
        d.line([(px, 0), (px, big.height)], fill=(255, 0, 255), width=1)
        d.text((px + 2, 2), str(x), fill=(255, 255, 0))
    first_y = (y0 + step - 1) // step * step
    for y in range(first_y, y0 + img.height, step):
        py = (y - y0) * k
        d.line([(0, py), (big.width, py)], fill=(0, 255, 255), width=1)
        d.text((2, py + 2), str(y), fill=(255, 255, 0))
    big.save(a.out)
    print(f"{a.out}: {big.width}x{big.height}, lines every {step} px, labels in reference px")


def cmd_runs(a):
    img = load(a.shot).crop(a.rect)
    level = a.level if a.level is not None else default_level(a.ink)
    m = ink_mask(img, a.ink, level)
    w, h = m.size
    px = m.load()
    cols = [any(px[x, y] for y in range(h)) for x in range(w)]
    rows = [any(px[x, y] for x in range(w)) for y in range(h)]

    def runs(flags, base):
        out, start = [], None
        for i, f in enumerate(flags + [False]):
            if f and start is None:
                start = i
            elif not f and start is not None:
                out.append((base + start, base + i))
                start = None
        return out

    cr, rr = runs(cols, a.rect[0]), runs(rows, a.rect[1])
    if not cr:
        print(f"no {a.ink} ink at level {level} in {a.rect}; try --level")
        return
    print(f"{a.ink} ink at level {level}:")
    print(f"  bounds  {cr[0][0]},{rr[0][0]},{cr[-1][1]},{rr[-1][1]}")
    print(f"  columns {' '.join(f'{s}-{e}' for s, e in cr)}")
    print(f"  rows    {' '.join(f'{s}-{e}' for s, e in rr)}")


def cmd_cut(a):
    img = load(a.shot).crop(a.rect)
    mode = a.mask
    if mode in ("light", "dark"):
        level = a.level if a.level is not None else default_level(mode)
        m = ink_mask(img, mode, level)
        if a.rim > 0:
            m = m.filter(ImageFilter.MaxFilter(2 * a.rim + 1))
        img.putalpha(m)
    elif mode == "circle":
        m = Image.new("L", img.size, 0)
        ImageDraw.Draw(m).ellipse([0, 0, img.width - 1, img.height - 1], fill=255)
        img.putalpha(m)
    elif mode.startswith("border:"):
        n = int(mode.split(":", 1)[1])
        m = Image.new("L", img.size, 0)
        ImageDraw.Draw(m).rectangle([n, n, img.width - 1 - n, img.height - 1 - n], fill=255)
        img.putalpha(m)
    elif mode != "none":
        sys.exit(f"--mask {mode}: none, light, dark, circle or border:N")
    out = Path(a.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    img.save(out)
    sd, n = spread(img)
    total = img.width * img.height
    warn = ""
    if sd < MIN_SPREAD:
        warn = f"  TOO FLAT (spread {sd:.1f} < {MIN_SPREAD}): the matcher will refuse it"
    elif n < total * 0.08:
        warn = "  very few opaque pixels: check the mask level"
    print(f"{out}: {img.width}x{img.height}, {n}/{total} opaque, spread {sd:.1f}{warn}")


def cmd_case(a):
    img = load(a.shot)
    if a.blank:
        d = ImageDraw.Draw(img)
        for r in a.blank:
            # Flat mid-grey: a name or avatar painted out matches nothing.
            d.rectangle([r[0], r[1], r[2] - 1, r[3] - 1], fill=(128, 128, 128, 255))
    out = Path(a.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    img.crop(a.rect).convert("RGB").save(out)
    print(f"{out}: {a.rect[2] - a.rect[0]}x{a.rect[3] - a.rect[1]}")


def append_line(path, line, key):
    text = path.read_text() if path.exists() else ""
    rows = [l for l in text.splitlines() if l and not l.startswith("#")]
    if any(l.split("\t")[: len(key)] == key for l in rows):
        sys.exit(f"{path.name} already has a line for {' / '.join(key)}; edit it by hand")
    if text and not text.endswith("\n"):
        text += "\n"
    path.write_text(text + line + "\n")


def cmd_add(a):
    d = Path(a.dir)
    if not (d / "templates" / a.file).is_file():
        sys.exit(f"{d}/templates/{a.file} does not exist; cut it first")
    if not re.fullmatch(r"[a-z0-9_-]{1,32}", a.name):
        sys.exit(f"{a.name!r}: use a-z, 0-9, - and _")
    area = ",".join(map(str, a.area))
    cols = [a.name, a.file, area, f"{a.score}"] + ([a.scales] if a.scales else [])
    append_line(d / "templates.tsv", "\t".join(cols), [a.name])
    print(f"templates.tsv += {' | '.join(cols)}")


def cmd_expect(a):
    d = Path(a.dir)
    case = Path(a.case).name
    if not (d / "cases" / case).is_file():
        sys.exit(f"{d}/cases/{case} does not exist; cut it with `case` first")
    if a.want not in ("yes", "no"):
        sys.exit("want is yes or no")
    append_line(d / "cases" / "cases.tsv", f"{case}\t{a.template}\t{a.want}", [case, a.template])
    print(f"cases.tsv += {case} {a.template} {a.want}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("init", help="scaffold a pack directory")
    s.add_argument("dir")
    s.add_argument("--title", required=True)
    s.add_argument("--app")
    s.add_argument("--ref", type=size, default=(1336, 752))

    s = sub.add_parser("shot", help="screenshot the device, at the reference size")
    s.add_argument("out")
    s.add_argument("--serial")
    s.add_argument("--ref", type=size, default=(1336, 752))

    s = sub.add_parser("grid", help="zoom a region with a labelled grid, to read coordinates off")
    s.add_argument("shot")
    s.add_argument("out")
    s.add_argument("--rect", type=rect)
    s.add_argument("--scale", type=int, default=1)
    s.add_argument("--step", type=int)

    s = sub.add_parser("runs", help="where the ink is in a region: tight bounds for a crop")
    s.add_argument("shot")
    s.add_argument("rect", type=rect)
    s.add_argument("--ink", choices=["light", "dark"], required=True)
    s.add_argument("--level", type=int)

    s = sub.add_parser("cut", help="cut a template, masking what must be ignored")
    s.add_argument("shot")
    s.add_argument("rect", type=rect)
    s.add_argument("out")
    s.add_argument("--mask", default="none")
    s.add_argument("--level", type=int)
    s.add_argument("--rim", type=int, default=2)

    s = sub.add_parser("case", help="crop a test case from a screenshot")
    s.add_argument("shot")
    s.add_argument("rect", type=rect)
    s.add_argument("out")
    s.add_argument("--blank", type=rect, action="append", help="paint out a region first (names, avatars, chat)")

    s = sub.add_parser("add", help="add a template line to templates.tsv")
    s.add_argument("dir")
    s.add_argument("name")
    s.add_argument("file")
    s.add_argument("area", type=rect)
    s.add_argument("score", type=float)
    s.add_argument("scales", nargs="?")

    s = sub.add_parser("expect", help="add a yes/no line to cases/cases.tsv")
    s.add_argument("dir")
    s.add_argument("case")
    s.add_argument("template")
    s.add_argument("want")

    a = p.parse_args()
    globals()[f"cmd_{a.cmd}"](a)


if __name__ == "__main__":
    main()
