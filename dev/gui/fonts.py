"""Makes the fonts in crates/gui/fonts from Allo, https://allo.joshpuckett.me:

  uv run --with fonttools==4.60.1 dev/gui/fonts.py

GPUI knows the weight of a font, but no other axis of a variable font. And the
fonts that come ready for that have a roundness of 50. So this makes some with the
roundness that the app wants.
"""
import hashlib, io, pathlib, sys, urllib.request, zipfile

from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

VERSION = "1.2.5"
URL = f"https://allo.joshpuckett.me/downloads/Allo-{VERSION}.zip"
SHA256 = "301c3bb758b13d5c4f1031a8f41642d2cd3132ec10540f6df68cc80afa5eb5a5"
PLACE = pathlib.Path(__file__).resolve().parents[2] / "crates/gui/fonts"

# Family, style, weight, roundness, and the size in points that it is drawn for.
FONTS = [
    ("Allo Sharp", "Regular", 400, 0, 14),
    ("Allo Sharp", "Medium", 500, 0, 14),
    ("Allo Sharp", "SemiBold", 600, 0, 14),
    ("Allo Round", "Bold", 700, 100, 32),
]


def rename(font, family, style):
    """An installed Allo has the same names, and would be used instead."""
    full, postscript = f"{family} {style}", f"{family}-{style}".replace(" ", "")
    names = {1: full, 2: "Regular", 3: f"{VERSION};{postscript}", 4: full, 6: postscript, 16: family, 17: style}
    table = font["name"]
    for number in {*names, 21, 22, 25}:
        table.removeNames(nameID=number)
    for number, name in names.items():
        table.setName(name, number, 3, 1, 0x409)


content = urllib.request.urlopen(
    urllib.request.Request(URL, headers={"User-Agent": "generic-client"}), timeout=60).read()
if hashlib.sha256(content).hexdigest() != SHA256:
    sys.exit(f"{URL} is not the file that was expected")
archive = zipfile.ZipFile(io.BytesIO(content))
PLACE.mkdir(parents=True, exist_ok=True)
(PLACE / "OFL.txt").write_bytes(archive.read(f"Allo-{VERSION}/OFL.txt"))
for family, style, weight, roundness, size in FONTS:
    font = TTFont(io.BytesIO(archive.read(f"Allo-{VERSION}/fonts/variable/AlloVariable.ttf")), recalcTimestamp=False)
    instantiateVariableFont(font, {"wght": weight, "ROND": roundness, "opsz": size}, inplace=True)
    font["OS/2"].usWeightClass = weight
    # It calls the roundness a style. Windows knows only weight, width and slope as styles,
    # and adds any other to the name of the family, which would be "Allo Sharp Sharp" then.
    del font["STAT"]
    rename(font, family, style)
    font.save(PLACE / f"{family}-{style}.ttf".replace(" ", ""))
