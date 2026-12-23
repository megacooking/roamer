"""Makes dist/roamer.svg, the first letter of the wordmark:

  uv run --with fonttools==4.60.1 dev/gui/icon.py
"""
import pathlib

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
