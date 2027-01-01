#!/usr/bin/env python3
"""Writes the fonts that the tests read. Needs fontTools with brotli."""
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import newTable
from fontTools.ttLib.tables.TupleVariation import TupleVariation

HERE = Path(__file__).parent


def bar(width):
    pen = TTGlyphPen(None)
    pen.moveTo((50, 0))
    pen.lineTo((50, 700))
    pen.lineTo((50 + width, 700))
    pen.lineTo((50 + width, 0))
    pen.closePath()
    return pen.glyph()


def wider(by, **axes):
    # The last ones are the edges of the glyph.
    moves = [(0, 0), (0, 0), (by, 0), (by, 0), (0, 0), (by, 0), (0, 0), (0, 0)]
    return TupleVariation(axes, moves)


def font(medium):
    """A weight from 100 to 900 with one more drawing of B in the middle."""
    names = [".notdef", "space", "A", "B", "B.alt"]
    builder = FontBuilder(1000, isTTF=True)
    builder.setupGlyphOrder(names)
    builder.setupCharacterMap({0x20: "space", 0x41: "A", 0x42: "B"})
    empty = TTGlyphPen(None).glyph()
    builder.setupGlyf(
        {".notdef": bar(400), "space": empty, "A": bar(100), "B": bar(100), "B.alt": bar(200)}
    )
    builder.setupHorizontalMetrics(
        {".notdef": (500, 50), "space": (250, 0), "A": (200, 50), "B": (200, 50), "B.alt": (300, 50)}
    )
    builder.setupHorizontalHeader(ascent=800, descent=-200)
    builder.setupNameTable({"familyName": "Test", "styleName": "Regular"})
    builder.setupOS2()
    builder.setupPost()
    instances = [
        {"location": {"wght": weight}, "stylename": name}
        for name, weight in [("Thin", 100), ("Regular", 400), ("Black", 900)]
    ]
    builder.setupFvar([("wght", 100, 400, 900, "Weight")], instances)
    gvar = builder.font["gvar"] = newTable("gvar")
    gvar.version, gvar.reserved = 1, 0
    light = wider(-60, wght=(-1, -1, 0))
    heavy = wider(200, wght=(0, 1, 1))
    gvar.variations = {name: [light, heavy] for name in ["A", "B.alt"]}
    gvar.variations["B"] = [
        light,
        wider(medium, wght=(0, 0.5, 1)),
        wider(200, wght=(0.5, 1, 1)),
    ]
    builder.font["head"].created = builder.font["head"].modified = 0
    builder.font.recalcTimestamp = False
    return builder.font


first = font(100)
first.save(HERE / "weight.ttf")
first.flavor = "woff2"
first.save(HERE / "weight.woff2")
first.flavor = "woff"
first.save(HERE / "weight.woff")
font(140).save(HERE / "changed.ttf")
