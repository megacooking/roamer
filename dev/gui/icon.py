"""Makes dist/roamer.svg, the first letter of the wordmark, and dist/roamer.ico from it.
It needs ImageMagick:

  uv run --with fonttools==4.60.1 dev/gui/icon.py
"""
import pathlib
import struct
import subprocess

from fontTools.misc.transform import Transform
from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

ROOT = pathlib.Path(__file__).resolve().parents[2]
SIZE, LETTER = 128, 68

glyphs = TTFont(ROOT / "crates/gui/fonts/AlloRound-Bold.ttf").getGlyphSet()
bounds = BoundsPen(glyphs)
glyphs["r"].draw(bounds)
left, bottom, right, top = bounds.bounds
scale = LETTER / (top - bottom)
middle = Transform(scale, 0, 0, -scale, SIZE / 2 - scale * (left + right) / 2, SIZE / 2 + scale * (bottom + top) / 2)
path = SVGPathPen(glyphs, ntos=lambda number: f"{number:.2f}".rstrip("0").rstrip("."))
glyphs["r"].draw(TransformPen(path, middle))
(ROOT / "dist/roamer.svg").write_text(
    f'<svg xmlns="http://www.w3.org/2000/svg" width="{SIZE}" height="{SIZE}" viewBox="0 0 {SIZE} {SIZE}">\n'
    f'  <path fill="#171717" d="M8 8h112v112H8z"/>\n  <path fill="#fafafa" d="{path.getCommands()}"/>\n</svg>\n')

# Each picture is drawn in its own size, so that it is sharp.
SIDES = [16, 32, 48, 96]
pictures = [subprocess.run(["magick", "-background", "none", "-density", str(96 * side / SIZE),
                            ROOT / "dist/roamer.svg", "-strip", "PNG32:-"], check=True, stdout=subprocess.PIPE).stdout
            for side in SIDES]
ico, start = struct.pack("<HHH", 0, 1, len(SIDES)), 6 + 16 * len(SIDES)
for side, picture in zip(SIDES, pictures):
    assert struct.unpack(">II", picture[16:24]) == (side, side)
    ico += struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(picture), start)
    start += len(picture)
(ROOT / "dist/roamer.ico").write_bytes(ico + b"".join(pictures))
