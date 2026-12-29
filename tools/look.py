#!/usr/bin/env python3
"""Pictures of what keel shows: tools/look.py OUT_DIR

Runs the `look` example of keel-tui and draws it as a terminal would, in light
and in dark, wide and narrow, with a browser that opens no window. The sixteen
colours are those of Roots' Evergreen palette, as in Irie; any other terminal
brings its own. KEEL_LOOK_BROWSER names the browser (a Chromium).
"""

import glob
import html
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# https://github.com/irie-people/roots, palettes/evergreen.json (Apache-2.0):
# ground, ink, muted, needs, done, paused, accent, frozen.
THEMES = {
    "light": ("#FBFBF6", "#1E2B22", "#56635A", "#892319", "#2C7043", "#8C5500", "#264D3A", "#00566B"),
    "dark": ("#0E1410", "#ECF0E6", "#B3BFB5", "#FF9585", "#9CC5A1", "#EFC468", "#B3D6B8", "#86E0FD"),
}


def screen(text):
    """The rows left on the screen once every live row was taken back."""
    return [line.split("\r\x1b[2K")[-1] for line in text.split("\n")]


def cells(text):
    """Every sign in a cell of its own width, as a terminal sets it."""
    return "".join(
        html.escape(c) if c.isascii() else f"<i>{c}</i>" for c in text
    )


def to_html(rows, theme):
    ground, ink, muted, red, green, yellow, accent, cyan = THEMES[theme]
    colors = {"31": red, "32": green, "33": yellow, "35": accent, "36": cyan}
    out = []
    for row in rows:
        line, style = "", ""
        for part in re.split(r"(\x1b\[[0-9;]*m)", row):
            code = re.fullmatch(r"\x1b\[([0-9;]*)m", part)
            if not code:
                if part:
                    line += f'<span style="{style}">{cells(part)}</span>'
                continue
            style = ""
            for n in code.group(1).split(";"):
                style += {
                    "1": "font-weight:700;",
                    "2": f"color:{muted};",
                    "3": "font-style:italic;",
                    "4": "text-decoration:underline;",
                    "7": f"color:{ground};background:{ink};",
                }.get(n, f"color:{colors[n]};" if n in colors else "")
        out.append(line or " ")
    return f"""<meta charset="utf-8"><style>
body{{margin:0;padding:18px 22px;background:{ground};color:{ink}}}
pre{{margin:0;font:14px/20px Menlo,"DejaVu Sans Mono",monospace;font-variant-ligatures:none}}
i{{display:inline-block;width:1ch;height:20px;vertical-align:top;font-style:inherit;white-space:pre}}
</style><pre>{chr(10).join(out)}</pre>"""


def browser():
    named = os.environ.get("KEEL_LOOK_BROWSER")
    cached = os.path.expanduser("~/Library/Caches/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell")
    found = [named] if named else sorted(glob.glob(cached))
    if not found:
        sys.exit("look.py: set KEEL_LOOK_BROWSER to a Chromium to draw with")
    return found[-1]


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    out = os.path.abspath(sys.argv[1])
    os.makedirs(out, exist_ok=True)
    shell = browser()
    for width in (92, 60):
        run = ["cargo", "run", "-q", "-p", "keel-tui", "--example", "look", "--", str(width)]
        text = subprocess.run(run, cwd=ROOT, check=True, capture_output=True).stdout.decode("utf-8")
        rows = screen(text)
        for theme in THEMES:
            name = os.path.join(out, f"keel-{width}-{theme}")
            with open(name + ".html", "w", encoding="utf-8") as f:
                f.write(to_html(rows, theme))
            size = f"{int(width * 8.43) + 44},{len(rows) * 20 + 36}"
            subprocess.run(
                [shell, "--headless", "--hide-scrollbars", "--force-device-scale-factor=2",
                 f"--window-size={size}", f"--screenshot={name}.png", f"file://{name}.html"],
                check=True, capture_output=True,
            )
            os.remove(name + ".html")
            print(name + ".png")


if __name__ == "__main__":
    main()
