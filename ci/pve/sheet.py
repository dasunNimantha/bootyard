#!/usr/bin/env python3
"""Turn a byt.sh run's frames into one contact sheet (time-labelled)."""
import pathlib, sys
from PIL import Image, ImageDraw

run = pathlib.Path(sys.argv[1])
frames = sorted((run / "frames").glob("*.ppm"))
if not frames:
    sys.exit("no frames")
W, H, cols = 480, 300, 3
rows = (len(frames) + cols - 1) // cols
sheet = Image.new("RGB", (W * cols, (H + 18) * rows), "white")
d = ImageDraw.Draw(sheet)
for i, f in enumerate(frames):
    img = Image.open(f).convert("RGB")
    img.thumbnail((W, H))
    x, y = (i % cols) * W, (i // cols) * (H + 18)
    sheet.paste(img, (x, y + 18))
    t = f.stem.split("_")[1]
    d.text((x + 4, y + 3), f"#{i+1}  t={t}s", fill="black")
out = run / "sheet.png"
sheet.save(out)
print(out)
