"""Generate the macOS menu-bar template from the desktop SVG.

Run after editing icon.svg: python3 src-tauri/icons/tray-icon-template.gen.py
Requires the project's Tauri CLI (`pnpm tauri`).
"""

import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path


ICONS_DIR = Path(__file__).resolve().parent
REPO_ROOT = ICONS_DIR.parents[1]
SVG_NS = "http://www.w3.org/2000/svg"
SIZE = 44
INSET = 3


def main():
    ET.register_namespace("", SVG_NS)
    artwork = ET.parse(ICONS_DIR / "icon.svg").getroot()
    body = SIZE - 2 * INSET
    artwork.attrib.update(x=str(INSET), y=str(INSET), width=str(body), height=str(body))

    # AppKit tints by alpha. Use the dark tile as the visible silhouette
    # and punch the three white bars through it with a luminance mask.
    for shape in artwork.iter(f"{{{SVG_NS}}}rect"):
        shape.set("fill", "black" if shape.get("fill") == "#FFFFFF" else "white")

    svg = (
        f'<svg xmlns="{SVG_NS}" width="{SIZE}" height="{SIZE}">'
        f'<mask id="tray" mask-type="luminance">{ET.tostring(artwork, encoding="unicode")}</mask>'
        f'<rect width="{SIZE}" height="{SIZE}" fill="black" mask="url(#tray)"/>'
        "</svg>"
    )
    output = ICONS_DIR / "tray-icon-template.png"
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        source = tmp_dir / "tray.svg"
        source.write_text(svg, encoding="utf-8")
        subprocess.run(
            ["pnpm", "tauri", "icon", str(source), "--png", str(SIZE), "-o", tmp],
            cwd=REPO_ROOT,
            check=True,
        )
        shutil.copyfile(tmp_dir / f"{SIZE}x{SIZE}.png", output)


if __name__ == "__main__":
    main()
