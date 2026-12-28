"""Parametric mounting plate. Change BORE_MM and save to rebuild in Offshape."""

import build123d as bd

BORE_MM = 24


def build():
    with bd.BuildPart() as plate:
        with bd.BuildSketch():
            bd.RectangleRounded(80, 50, radius=3)
        bd.extrude(amount=6)
        with bd.Locations(plate.faces().sort_by(bd.Axis.Z)[-1]):
            bd.Hole(radius=BORE_MM / 2)
            with bd.GridLocations(64, 34, 2, 2):
                bd.Hole(radius=3)
    return {"mounting_plate": plate.part}
