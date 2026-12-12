#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""deeprusting desktop - "simplest line" app icon build.

Single source of truth for the mark: one stroke-only ring with a gap plus one
straight slash.  From that geometry the script writes

  mark.svg            transparent mark, viewBox 0 0 100 100 (top-bar logo)
  icon.svg            1024 tile: #0E0F12 rounded square + the same mark
  icon.png            1024 tile
  128x128.png         128 tile
  128x128@2x.png      256 tile
  32x32.png           32 tile
  icon.ico            7 frames: 16 24 32 48 64 128 256
  icon-preview.png    512/256/128/64/32/16 on #0E0F12 and #F7F8FA
  icon-variants.png   A / B / C marks at 256/32/16, transparent vs dark

Bitmaps are rasterized from the SVGs with headless Edge (16x supersampling,
2x for the 1024 source) and Lanczos-downscaled - never hand-drawn.

Run:  <runtime-python> build-icons.py
"""
import io
import math
import os
import struct
import subprocess
import sys
import tempfile

from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
TMP = os.path.join(tempfile.gettempdir(), "deeprusting-line-icons")

# ------------------------------------------------------------------ palette
MARK_HEX = "#F5F6F7"
MARK_RGB = (0xF5, 0xF6, 0xF7)
TILE_HEX = "#0E0F12"
TILE_RGB = (0x0E, 0x0F, 0x12)
LIGHT_RGB = (0xF7, 0xF8, 0xFA)

# ----------------------------------------------------------------- geometry
# 100 x 100 mark canvas, ring centre (50, 50), stroke centre radius 37 =>
# bbox 8.5 .. 91.5 (83% of the canvas, i.e. ~8.5% safe margin on the tile).
CANVAS = 100.0
CENTER = 50.0
RING_R = 37.0
W_LARGE = 9.0          # >= 48 px renders
W_SMALL = 10.2         # <= 32 px renders: a hair thicker so 16 px keeps shape
GAP_DEG = 26.0         # ring gap, centred on the slash exit
TIP_LONG = 52.0        # slash tip beyond the ring (beam end)
TIP_SHORT = 47.0       # opposite end (short tail)

TILE_SIZE = 1024
TILE_RX = 0.22 * TILE_SIZE - 0.5

TILE_SIZES = (16, 24, 32, 48, 64, 128, 256, 512, 1024)
SS = {16: 32, 24: 16, 32: 16, 48: 16, 64: 16, 128: 16, 256: 8, 512: 4, 1024: 2}

VARIANTS = {
    "A": {"gap": 45.0, "slash": 45.0,
          "desc": ("gap top-right", "slash bottom-left \u2192 top-right")},
    "B": {"gap": 225.0, "slash": 135.0,
          "desc": ("gap bottom-left", "slash top-left \u2192 bottom-right")},
    "C": {"gap": 45.0, "slash": None,
          "desc": ("gap top-right", "no slash (conservative)")},
}
CHOSEN = "A"

FONT_REG = "C:/Windows/Fonts/segoeui.ttf"
FONT_SEMI = "C:/Windows/Fonts/seguisb.ttf"
EDGE_CANDIDATES = (
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
)


# --------------------------------------------------------------------- svg
def _pt(radius, deg):
    a = math.radians(deg)
    return (CENTER + radius * math.cos(a), CENTER - radius * math.sin(a))


def ring_d(gap_center, gap_deg=GAP_DEG):
    """Long arc (butt ends) that leaves a gap of gap_deg centred on gap_center."""
    x0, y0 = _pt(RING_R, gap_center + gap_deg / 2.0)
    x1, y1 = _pt(RING_R, gap_center - gap_deg / 2.0)
    return "M {:.3f} {:.3f} A {:.3f} {:.3f} 0 1 0 {:.3f} {:.3f}".format(
        x0, y0, RING_R, RING_R, x1, y1)


def slash_d(axis):
    x0, y0 = _pt(TIP_SHORT, axis + 180.0)
    x1, y1 = _pt(TIP_LONG, axis)
    return "M {:.3f} {:.3f} L {:.3f} {:.3f}".format(x0, y0, x1, y1)


def mark_group(variant, stroke):
    v = VARIANTS[variant]
    parts = ["<path d=\"{}\" stroke-linecap=\"butt\"/>".format(ring_d(v["gap"]))]
    if v["slash"] is not None:
        parts.append("<path d=\"{}\"/>".format(slash_d(v["slash"])))
    body = "\n    ".join(parts)
    return ("<g fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" "
            "stroke-linecap=\"round\">\n    {}\n  </g>").format(MARK_HEX, stroke, body)


def svg_mark(variant=CHOSEN, stroke=W_LARGE, px=100):
    return ("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\" "
            "width=\"{0}\" height=\"{0}\">\n  {1}\n</svg>\n").format(
        px, mark_group(variant, stroke))


def svg_tile(stroke=W_LARGE, px=TILE_SIZE):
    return ("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1024 1024\" "
            "width=\"{0}\" height=\"{0}\">\n"
            "  <rect x=\"0.5\" y=\"0.5\" width=\"1023\" height=\"1023\" rx=\"{1:.2f}\" "
            "fill=\"{2}\" stroke=\"#ffffff12\" stroke-width=\"1\"/>\n"
            "  <g transform=\"translate(512 512) scale(10.24) translate(-50 -50)\">\n"
            "    {3}\n  </g>\n</svg>\n").format(px, TILE_RX, TILE_HEX, mark_group(CHOSEN, stroke))


# ------------------------------------------------------------------ render
EDGE = None


def find_edge():
    for p in EDGE_CANDIDATES:
        if os.path.exists(p):
            return p
    raise SystemExit("headless Edge not found")


def shoot(svg_text, px, out_png):
    os.makedirs(TMP, exist_ok=True)
    html = os.path.join(TMP, "render.html")
    with open(html, "w", encoding="utf-8") as fh:
        fh.write("<!doctype html><html><head><meta charset=\"utf-8\"><style>"
                 "html,body{margin:0;padding:0;background:transparent;overflow:hidden}"
                 "svg{display:block}</style></head><body>" + svg_text + "</body></html>")
    if os.path.exists(out_png):
        os.remove(out_png)
    cmd = [EDGE, "--headless=new", "--disable-gpu", "--hide-scrollbars",
           "--no-first-run", "--no-default-browser-check", "--disable-sync",
           "--user-data-dir=" + os.path.join(TMP, "profile"),
           "--default-background-color=00000000",
           "--window-size={0},{0}".format(px),
           "--screenshot=" + out_png,
           "file:///" + html.replace("\\", "/")]
    res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         timeout=180)
    if not os.path.exists(out_png):
        raise RuntimeError("Edge render failed: " +
                           res.stderr.decode("utf-8", "replace")[-600:])
    return out_png


def downscale(im, size, kind):
    """Lanczos downscale.  Marks: resize alpha only (fixed colour, no halo).

    Tiles: premultiplied resize so the rounded corners do not pick up a dark
    fringe from the transparent (0,0,0,0) outside.
    """
    import numpy as np
    rgba = im.convert("RGBA")
    arr = np.asarray(rgba, dtype=np.float32)
    alpha = arr[..., 3] / 255.0
    if kind == "mark":
        a = Image.fromarray(alpha).resize(size, Image.LANCZOS)
        a8 = np.clip(np.asarray(a, dtype=np.float32) * 255.0, 0, 255).astype(np.uint8)
        out = Image.new("RGBA", size, MARK_RGB + (255,))
        out.putalpha(Image.fromarray(a8, "L"))
        return out
    prem = arr[..., :3] * alpha[..., None]
    chans = []
    for c in range(3):
        chans.append(np.asarray(Image.fromarray(prem[..., c])
                                .resize(size, Image.LANCZOS), dtype=np.float32))
    a = np.asarray(Image.fromarray(alpha).resize(size, Image.LANCZOS),
                   dtype=np.float32)
    af = np.maximum(a, 1e-6)[..., None]
    rgb = np.stack(chans, axis=-1) / af
    # keep every composited pixel inside the two-colour palette ramp, so the
    # rounded-corner edge cannot pick up a 1-off gray from float rounding
    for c, (lo, hi) in enumerate(((TILE_RGB[0], MARK_RGB[0]),
                                  (TILE_RGB[1], MARK_RGB[1]),
                                  (TILE_RGB[2], MARK_RGB[2]))):
        rgb[..., c] = np.clip(rgb[..., c], lo, hi)
    out = np.dstack([rgb, np.clip(a, 0.0, 1.0) * 255.0]).astype(np.uint8)
    return Image.fromarray(out, "RGBA")


def build_tile_png(px):
    stroke = W_SMALL if px <= 32 else W_LARGE
    ss = SS[px]
    raw = shoot(svg_tile(stroke, px * ss), px * ss,
                os.path.join(TMP, "tile_%d.png" % px))
    im = Image.open(raw)
    if im.size != (px * ss, px * ss):
        raise RuntimeError("tile %d: Edge produced %s" % (px, im.size))
    return downscale(im, (px, px), "tile")


def build_mark_png(variant, px):
    stroke = W_SMALL if px <= 32 else W_LARGE
    ss = SS[px]
    raw = shoot(svg_mark(variant, stroke, px * ss), px * ss,
                os.path.join(TMP, "mark_%s_%d.png" % (variant, px)))
    im = Image.open(raw)
    if im.size != (px * ss, px * ss):
        raise RuntimeError("mark %s/%d: Edge produced %s" % (variant, px, im.size))
    return downscale(im, (px, px), "mark")


# ---------------------------------------------------------------- ICO file
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)


def build_ico(tiles, out_path):
    base = tiles[256]
    extra = [tiles[s] for s in ICO_SIZES if s != 256]
    base.save(out_path, format="ICO", sizes=[(s, s) for s in ICO_SIZES],
              append_images=extra)


def read_ico_frames(path):
    with open(path, "rb") as fh:
        data = fh.read()
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    if (reserved, kind) != (0, 1):
        raise AssertionError("not an ICO: %r %r" % (reserved, kind))
    frames = []
    for i in range(count):
        off = 6 + i * 16
        w, h = data[off], data[off + 1]
        w = 256 if w == 0 else w
        h = 256 if h == 0 else h
        nbytes, offset = struct.unpack_from("<II", data, off + 8)
        frame = Image.open(io.BytesIO(data[offset:offset + nbytes]))
        frames.append((w, h, frame.size, frame.mode))
    return count, frames


# ------------------------------------------------------------------ sheets
def load_font(path, size):
    try:
        return ImageFont.truetype(path, size)
    except OSError:
        return ImageFont.load_default(size)


def build_preview(tiles, out_path):
    sizes = [512, 256, 128, 64, 32, 16]
    W, H = 1360, 1420
    page = Image.new("RGBA", (W, H), TILE_RGB + (255,))
    d = ImageDraw.Draw(page)
    f_title = load_font(FONT_SEMI, 44)
    f_sub = load_font(FONT_REG, 21)
    f_cap = load_font(FONT_SEMI, 24)
    f_size = load_font(FONT_REG, 20)
    d.text((56, 40), "Simplest-line app icon", font=f_title, fill=MARK_RGB + (255,))
    d.text((56, 104),
           "single stroke  #F5F6F7  /  tile #0E0F12  /  1024 design  /  raster 512 \u2192 16 px",
           font=f_sub, fill=MARK_RGB + (255,))

    def row(caption, top, fill):
        d.text((56, top), caption, font=f_cap, fill=fill + (255,))
        base = top + 34
        x = 56
        for s in sizes:
            y = base + (512 - s) // 2
            page.alpha_composite(tiles[s], (x, y))
            d.text((x + s / 2, base + 512 + 14), "%d px" % s, font=f_size,
                   fill=fill + (255,), anchor="ma")
            x += s + 48
        return base + 512 + 14 + 30

    y = row("on #0E0F12  (tile; 1 px #ffffff12 inner edge)", 152, MARK_RGB)
    light_top = y + 26
    d.rectangle([0, light_top, W, H], fill=LIGHT_RGB + (255,))
    row("on #F7F8FA  (light page)", light_top + 22, TILE_RGB)
    page.convert("RGB").convert("RGBA").save(out_path)


def checkerboard(w, h, cell=16):
    a, b = (36, 38, 44), (24, 25, 30)
    img = Image.new("RGB", (w, h), a)
    dd = ImageDraw.Draw(img)
    for yy in range(0, h, cell):
        for xx in range(0, w, cell):
            if ((xx // cell) + (yy // cell)) & 1:
                dd.rectangle([xx, yy, xx + cell - 1, yy + cell - 1], fill=b)
    return img


def build_variants(marks, out_path):
    W, H = 1300, 1250
    page = Image.new("RGBA", (W, H), TILE_RGB + (255,))
    d = ImageDraw.Draw(page)
    f_title = load_font(FONT_SEMI, 40)
    f_sub = load_font(FONT_REG, 20)
    f_letter = load_font(FONT_SEMI, 40)
    f_tag = load_font(FONT_SEMI, 18)
    f_desc = load_font(FONT_REG, 18)
    f_size = load_font(FONT_REG, 18)
    d.text((56, 44), "Line mark - variants A / B / C", font=f_title,
           fill=MARK_RGB + (255,))
    d.text((56, 98),
           "single stroke  #F5F6F7  /  sizes 256 - 32 - 16 px  /  transparent vs #0E0F12",
           font=f_sub, fill=MARK_RGB + (255,))
    band_top = 156
    band_h = 356
    for i, key in enumerate("ABC"):
        v = VARIANTS[key]
        y0 = band_top + i * band_h
        d.text((56, y0 + 4), key, font=f_letter, fill=MARK_RGB + (255,))
        if key == CHOSEN:
            d.text((56 + 40, y0 + 18), "chosen", font=f_tag, fill=MARK_RGB + (255,))
        d.text((56, y0 + 64), v["desc"][0], font=f_desc, fill=MARK_RGB + (255,))
        d.text((56, y0 + 90), v["desc"][1], font=f_desc, fill=MARK_RGB + (255,))
        for ci, (cx, caption) in enumerate(((
                420, "transparent (alpha checker)"), (860, "dark #0E0F12"))):
            cell_x, cell_y, cell_w, cell_h = cx, y0 + 6, 380, 330
            if ci == 0:
                page.paste(checkerboard(cell_w, cell_h), (cell_x, cell_y))
            else:
                d.rectangle([cell_x, cell_y, cell_x + cell_w - 1, cell_y + cell_h - 1],
                            fill=TILE_RGB + (255,), outline=(52, 55, 62, 255))
            d.text((cell_x + 12, cell_y + 10), caption, font=f_tag,
                   fill=MARK_RGB + (255,))
            mark_bottom = cell_y + 292
            pos = ((16, 256), (296, 32), (346, 16))
            for dx, s in pos:
                page.alpha_composite(marks[(key, s)], (cell_x + dx, mark_bottom - s))
                d.text((cell_x + dx + s / 2, cell_y + 298), str(s), font=f_size,
                       fill=MARK_RGB + (255,), anchor="ma")
    page.convert("RGB").convert("RGBA").save(out_path)


# ---------------------------------------------------------------- checks
def audit_tile_colors(img, label):
    import numpy as np
    arr = np.asarray(img.convert("RGBA"), dtype=np.float64)
    solid = arr[..., 3] > 0
    r, g, b = arr[..., 0], arr[..., 1], arr[..., 2]
    spread = (np.maximum.reduce([r, g, b]) - np.minimum.reduce([r, g, b]))
    if float(spread[solid].max()) > 8.0:
        raise AssertionError("%s: non-neutral colour (channel spread > 8)" % label)
    tr = (r - TILE_RGB[0]) / float(MARK_RGB[0] - TILE_RGB[0])
    tg = (g - TILE_RGB[1]) / float(MARK_RGB[1] - TILE_RGB[1])
    tb = (b - TILE_RGB[2]) / float(MARK_RGB[2] - TILE_RGB[2])
    body = solid & (arr[..., 3] >= 64)
    dev = np.maximum.reduce([np.abs(tr - tg), np.abs(tg - tb), np.abs(tr - tb)])
    if float(dev[body].max()) > 0.03:
        raise AssertionError("%s: colour is not a #0E0F12->#F5F6F7 blend" % label)
    if int(r[solid].min()) < 12 or int(b[solid].max()) > 249:
        raise AssertionError("%s: colour out of palette range" % label)
    bright = int(((r > 150) & solid).sum())
    if bright < img.size[0] * img.size[1] * 0.08:
        raise AssertionError("%s: mark looks empty (%d bright px)" % (label, bright))
    return bright


def audit_svg(path):
    text = open(path, encoding="utf-8").read()
    for bad in ("http://", "https://", "url(", "font-family", "@font-face"):
        if bad in text.replace("http://www.w3.org/2000/svg", ""):
            raise AssertionError("%s: external/foreign reference %r" % (path, bad))
    if "#F5F6F7" not in text:
        raise AssertionError("%s: missing mark colour" % path)
    return text


def main():
    global EDGE
    EDGE = find_edge()
    os.makedirs(TMP, exist_ok=True)

    mark_svg_text = svg_mark(CHOSEN, W_LARGE, 100)
    tile_svg_text = svg_tile(W_LARGE, TILE_SIZE)
    with open(os.path.join(HERE, "mark.svg"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(mark_svg_text)
    with open(os.path.join(HERE, "icon.svg"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(tile_svg_text)

    tiles = {}
    for px in TILE_SIZES:
        tiles[px] = build_tile_png(px)
        print("tile %4d px rendered" % px)

    out = os.path.join(HERE, "icon.png")
    tiles[1024].save(out)
    tiles[128].save(os.path.join(HERE, "128x128.png"))
    tiles[256].save(os.path.join(HERE, "128x128@2x.png"))
    tiles[32].save(os.path.join(HERE, "32x32.png"))
    build_ico(tiles, os.path.join(HERE, "icon.ico"))

    marks = {}
    for key in VARIANTS:
        for px in (256, 32, 16):
            marks[(key, px)] = build_mark_png(key, px)
            print("mark %s %3d px rendered" % (key, px))

    build_preview(tiles, os.path.join(HERE, "icon-preview.png"))
    build_variants(marks, os.path.join(HERE, "icon-variants.png"))

    # ---- verification
    expect = {"icon.png": (1024, 1024), "128x128.png": (128, 128),
              "128x128@2x.png": (256, 256), "32x32.png": (32, 32),
              "icon-preview.png": (1360, 1420), "icon-variants.png": (1300, 1250)}
    for name, size in expect.items():
        p = os.path.join(HERE, name)
        im = Image.open(p)
        assert im.size == size, (name, im.size, size)
        assert im.mode == "RGBA", (name, im.mode)
        if name.endswith(".png") and name not in ("icon-preview.png", "icon-variants.png"):
            audit_tile_colors(im, name)
        print("%-20s %4dx%-4d %-6s %7d bytes" % (name, im.size[0], im.size[1],
                                                  im.mode, os.path.getsize(p)))

    count, frames = read_ico_frames(os.path.join(HERE, "icon.ico"))
    assert count == 7, "ICO has %d frames" % count
    for w, h, real, mode in frames:
        assert (w, h) == real, ("frame mismatch", w, h, real)
        assert mode == "RGBA", ("frame without alpha", real, mode)
    ico = Image.open(os.path.join(HERE, "icon.ico"))
    assert sorted(ico.info["sizes"]) == [(s, s) for s in ICO_SIZES], ico.info["sizes"]
    print("icon.ico             frames=%d sizes=%s %7d bytes" % (
        count, [w for w, _, _, _ in frames], os.path.getsize(os.path.join(HERE, "icon.ico"))))

    for name in ("mark.svg", "icon.svg"):
        audit_svg(os.path.join(HERE, name))
    print("svg                   ok (no external refs, palette locked)")
    print("ALL CHECKS PASSED")


if __name__ == "__main__":
    main()
