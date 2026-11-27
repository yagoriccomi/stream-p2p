"""Verify window-only T20 run.py snapshots: python t20_preview.py SNAPSHOT_DIR."""
import sys
from pathlib import Path

from PIL import Image


def check(folder):
    a = ((255, 0, 0), (0, 255, 255))
    b = ((255, 255, 0), (0, 0, 255))
    for step, pattern, stage in [(1, b, False), (3, a, True), (5, b, False),
                                 (6, a, True), (8, b, False), (9, b, True)]:
        path = folder / f'{step:02}.png'
        with Image.open(path) as image:
            area = image.width * image.height
            counts = {color: n for n, color in image.convert('RGB').getcolors(area)}
        for color in pattern:
            fraction = counts.get(color, 0) / area
            assert (fraction > .05 if stage else .0002 < fraction < .02), (path, color, fraction)
        other = b if pattern == a else a
        assert all(counts.get(color, 0) < area * .0002 for color in other), path


if __name__ == '__main__':
    check(Path(sys.argv[1]))
