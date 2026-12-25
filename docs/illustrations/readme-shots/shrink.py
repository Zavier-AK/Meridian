"""Shrink the captured screenshots for the README: 1,800 px wide at most, 256 colours.

    pip install pillow imagequant
    python3 docs/illustrations/readme-shots/shrink.py <captured folder> docs/screenshots

libimagequant rather than Pillow's own quantisers: those either grey out small spots of
colour (project dots, badges) or tint the dark panels.
"""
import sys
from pathlib import Path

import imagequant
from PIL import Image

source, target = map(Path, sys.argv[1:3])
for path in sorted(source.glob("*.png")):
    image = Image.open(path).convert("RGBA")
    width = min(image.width, 1200 if path.name.startswith("background-") else 1800)
    image = image.resize((width, round(image.height * width / image.width)), Image.LANCZOS)
    imagequant.quantize_pil_image(image, dithering_level=0.6, max_colors=256).save(target / path.name)
