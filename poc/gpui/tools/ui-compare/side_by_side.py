"""Junta as capturas da v1 e da v2 lado a lado, com rótulo, para comparar.

    python3 side_by_side.py PASTA_V1 PASTA_V2 SAÍDA
"""
import os
import sys

from PIL import Image, ImageDraw

v1, v2, out = sys.argv[1:4]
os.makedirs(out, exist_ok=True)
for name in sorted(os.listdir(v1)):
    if not name.endswith(".png") or not os.path.exists(os.path.join(v2, name)):
        continue
    a, b = Image.open(os.path.join(v1, name)), Image.open(os.path.join(v2, name))
    w, h = a.width + b.width + 12, max(a.height, b.height) + 28
    img = Image.new("RGB", (w, h), (128, 128, 128))
    img.paste(a, (0, 28))
    img.paste(b, (a.width + 12, 28))
    draw = ImageDraw.Draw(img)
    draw.text((8, 8), f"v1 (Chrome) · {name}", fill=(0, 0, 0))
    draw.text((a.width + 20, 8), f"v2 (GPUI) · {name}", fill=(0, 0, 0))
    img.save(os.path.join(out, name))
    print(os.path.join(out, name))
