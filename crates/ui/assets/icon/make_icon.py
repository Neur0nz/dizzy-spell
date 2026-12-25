"""Draw the Dizzy Spell icon and write every file the app and packagers use.

    python3 crates/ui/assets/icon/make_icon.py

Needs Pillow and Playwright's Chromium. The outputs are committed, so this runs only when the icon
changes. It writes, next to itself:

- dizzy-spell.svg, dizzy-spell-small.svg: the icon, and the simpler drawing used at 24 px and
  below, where the full spiral's turns run together.
- dizzy-spell.ico: Windows, 16 to 256 px, embedded in the exe by crates/ui/build.rs.
- png/dizzy-spell-<n>.png: full-colour PNGs for Linux (hicolor/<n>x<n>/apps) and other uses.
- tray/dizzy-spell-tray-{white,black}-<n>.png and .svg: one-colour tray glyphs for desktops
  that want a symbolic icon (white for dark panels, black for light ones).
- window-64.rgba, tray-32.rgba: raw RGBA that the app loads with include_bytes!, so it needs
  no image decoder.
- crates/android/app/src/main/res: the Android launcher icon as an adaptive icon (vector
  drawables, so no PNGs): the tile's gradient as the background layer, the spiral as the
  foreground, and the spiral alone as the monochrome layer that themed icons tint.

`python3 make_icon.py android` writes only the Android files (no Pillow or Chromium needed).
"""
import io, math, pathlib, subprocess, sys

from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent

# Colours from the design system (tokens.json): spell-fill blue for the tile, spark amber.
TILE_TOP, TILE_BOT = "#1d4fb3", "#0d2560"
AMBER = "#f2b544"


def tile():
    return (f'<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1">'
            f'<stop offset="0" stop-color="{TILE_TOP}"/><stop offset="1" stop-color="{TILE_BOT}"/>'
            f'</linearGradient></defs>'
            f'<rect x="16" y="16" width="224" height="224" rx="56" fill="url(#g)"/>'
            f'<rect x="17" y="17" width="222" height="222" rx="55" fill="none" stroke="#ffffff" '
            f'stroke-opacity=".10" stroke-width="2"/>')


def spiral(color, small, scale=0.86):
    """One stroke spiralling out of the centre that leaves as the magnifier's handle."""
    cx, cy, end = 112, 112, math.radians(45)
    r0, r1, turns, w = (30, 62, 0.78, 26) if small else (8, 64, 1.55, 21)
    t0 = end - 2 * math.pi * turns
    n = 240
    pts = []
    for i in range(n + 1):
        t = t0 + (end - t0) * i / n
        r = r0 + (r1 - r0) * i / n
        pts.append((cx + r * math.cos(t), cy + r * math.sin(t)))
    pts.append((206, 206))
    d = "M" + " L".join(f"{x:.2f},{y:.2f}" for x, y in pts)
    return (f'<g transform="translate(132 132) scale({scale}) translate(-128 -128)">'
            f'<path d="{d}" fill="none" stroke="{color}" stroke-width="{w}" '
            f'stroke-linecap="round" stroke-linejoin="round"/></g>')


def svg(body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">{body}</svg>\n'


def render(svgs):
    """Render (svg text, size) pairs to PIL images with Chromium, on a clear background."""
    import base64, json
    jobs = [{"src": "data:image/svg+xml;base64," + base64.b64encode(s.encode()).decode(), "size": n}
            for s, n in svgs]
    script = r"""
const { chromium } = require('playwright');
(async () => {
  const jobs = JSON.parse(require('fs').readFileSync(0, 'utf8'));
  const b = await chromium.launch();
  const p = await b.newPage({ deviceScaleFactor: 1 });
  const out = [];
  for (const j of jobs) {
    await p.setViewportSize({ width: j.size, height: j.size });
    await p.setContent(`<body style="margin:0;background:transparent"><img src="${j.src}" width="${j.size}" height="${j.size}" style="display:block"></body>`);
    await p.waitForFunction(() => document.images[0].complete);
    out.push((await p.screenshot({ omitBackground: true })).toString('base64'));
  }
  await b.close();
  process.stdout.write(JSON.stringify(out));
})();
"""
    res = subprocess.run(["node", "-e", script], input=json.dumps(jobs), capture_output=True,
                         text=True, check=True, cwd="/")
    return [Image.open(io.BytesIO(base64.b64decode(b))).convert("RGBA") for b in json.loads(res.stdout)]


def android():
    """The adaptive launcher icon. Its layers are 108 dp square; launchers mask them to a circle,
    squircle or rounded square of about 72 dp and promise only the middle 66 dp circle, so the
    spiral is scaled until its farthest point, stroke included, sits inside a 31 dp radius."""
    res = HERE.parents[2] / "android" / "app" / "src" / "main" / "res"
    cx, cy, end = 112, 112, math.radians(45)
    r0, r1, turns, w = 8, 64, 1.55, 21
    t0 = end - 2 * math.pi * turns
    pts = []
    for i in range(241):
        t = t0 + (end - t0) * i / 240
        r = r0 + (r1 - r0) * i / 240
        pts.append((cx + r * math.cos(t), cy + r * math.sin(t)))
    pts.append((206, 206))
    xs, ys = [x for x, _ in pts], [y for _, y in pts]
    mx, my = (min(xs) + max(xs)) / 2, (min(ys) + max(ys)) / 2
    reach = max(math.hypot(x - mx, y - my) for x, y in pts) + w / 2
    k = 31 / reach
    d = "M" + " L".join(f"{x:.2f},{y:.2f}" for x, y in pts)

    def glyph(color):
        return ('<?xml version="1.0" encoding="utf-8"?>\n'
                '<!-- Written by crates/ui/assets/icon/make_icon.py: edit that, not this. -->\n'
                '<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
                '    android:width="108dp" android:height="108dp"\n'
                '    android:viewportWidth="108" android:viewportHeight="108">\n'
                f'    <group android:scaleX="{k:.5f}" android:scaleY="{k:.5f}"\n'
                f'        android:translateX="{54 - k * mx:.4f}" android:translateY="{54 - k * my:.4f}">\n'
                f'        <path android:pathData="{d}"\n'
                f'            android:strokeColor="{color}" android:strokeWidth="{w}"\n'
                '            android:strokeLineCap="round" android:strokeLineJoin="round" />\n'
                '    </group>\n'
                '</vector>\n')

    background = ('<?xml version="1.0" encoding="utf-8"?>\n'
                  '<!-- Written by crates/ui/assets/icon/make_icon.py: edit that, not this. -->\n'
                  '<shape xmlns:android="http://schemas.android.com/apk/res/android">\n'
                  f'    <gradient android:angle="270" android:startColor="{TILE_TOP}"\n'
                  f'        android:endColor="{TILE_BOT}" />\n'
                  '</shape>\n')
    adaptive = ('<?xml version="1.0" encoding="utf-8"?>\n'
                '<!-- Written by crates/ui/assets/icon/make_icon.py: edit that, not this. -->\n'
                '<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">\n'
                '    <background android:drawable="@drawable/ic_launcher_background" />\n'
                '    <foreground android:drawable="@drawable/ic_launcher_foreground" />\n'
                '    <monochrome android:drawable="@drawable/ic_launcher_monochrome" />\n'
                '</adaptive-icon>\n')
    (res / "drawable").mkdir(parents=True, exist_ok=True)
    (res / "mipmap-anydpi-v26").mkdir(parents=True, exist_ok=True)
    (res / "drawable" / "ic_launcher_background.xml").write_text(background)
    (res / "drawable" / "ic_launcher_foreground.xml").write_text(glyph(AMBER))
    # Themed icons take only this layer's alpha and paint it in the wallpaper's colours.
    (res / "drawable" / "ic_launcher_monochrome.xml").write_text(glyph("#FFFFFF"))
    (res / "mipmap-anydpi-v26" / "ic_launcher.xml").write_text(adaptive)
    print("wrote the Android launcher icon to", res)


def main():
    if sys.argv[1:] == ["android"]:
        return android()
    full = svg(tile() + spiral(AMBER, small=False))
    small = svg(tile() + spiral(AMBER, small=True))
    (HERE / "dizzy-spell.svg").write_text(full)
    (HERE / "dizzy-spell-small.svg").write_text(small)
    pick = lambda n: small if n <= 24 else full

    png_sizes = [16, 22, 24, 32, 48, 64, 128, 256, 512]
    ico_sizes = [16, 20, 24, 32, 40, 48, 64, 256]
    tray_sizes = [16, 22, 24, 32, 48]
    tray = {c: svg(spiral(v, small=True, scale=1.06).replace("translate(132 132)", "translate(128 128)"))
            for c, v in [("white", "#ffffff"), ("black", "#1b1f26")]}

    jobs = [(pick(n), n) for n in png_sizes]
    jobs += [(pick(n), n) for n in ico_sizes]
    jobs += [(tray[c], n) for c in tray for n in tray_sizes]
    jobs += [(full, 64), (small, 32)]
    imgs = iter(render(jobs))

    (HERE / "png").mkdir(exist_ok=True)
    for n in png_sizes:
        next(imgs).save(HERE / "png" / f"dizzy-spell-{n}.png", optimize=True)
    ico = [next(imgs) for _ in ico_sizes]
    ico[-1].save(HERE / "dizzy-spell.ico", format="ICO", sizes=[(n, n) for n in ico_sizes],
                 append_images=ico[:-1])
    (HERE / "tray").mkdir(exist_ok=True)
    for c in tray:
        (HERE / "tray" / f"dizzy-spell-tray-{c}.svg").write_text(tray[c])
        for n in tray_sizes:
            next(imgs).save(HERE / "tray" / f"dizzy-spell-tray-{c}-{n}.png", optimize=True)
    (HERE / "window-64.rgba").write_bytes(next(imgs).tobytes())
    (HERE / "tray-32.rgba").write_bytes(next(imgs).tobytes())
    android()
    print("wrote icon files to", HERE)


if __name__ == "__main__":
    sys.exit(main())
