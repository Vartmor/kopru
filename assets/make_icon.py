"""Köprü uygulama simgesini çizer: assets/icon.png (1024x1024)."""
from PIL import Image, ImageDraw

S = 2048  # 2x çizip küçültünce kenarlar yumuşar
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))

# çapraz gradyanlı yuvarlak kare
grad = Image.new("RGBA", (S, S))
gd = ImageDraw.Draw(grad)
a, b = (20, 184, 166), (15, 95, 115)
for i in range(2 * S):
    t = i / (2 * S - 1)
    c = tuple(round(a[k] + (b[k] - a[k]) * t) for k in range(3)) + (255,)
    gd.line([(i, 0), (0, i)], fill=c, width=2)
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle([96, 96, S - 96, S - 96], radius=420, fill=255)
img.paste(grad, (0, 0), mask)

d = ImageDraw.Draw(img)
W = (255, 255, 255, 255)

def bezier(p0, p1, p2, n=200):
    return [
        ((1 - t) ** 2 * p0[0] + 2 * (1 - t) * t * p1[0] + t ** 2 * p2[0],
         (1 - t) ** 2 * p0[1] + 2 * (1 - t) * t * p1[1] + t ** 2 * p2[1])
        for t in (i / n for i in range(n + 1))
    ]

arch = bezier((340, 1220), (1024, 420), (1708, 1220))
d.line(arch, fill=W, width=128, joint="curve")
for x, y in (arch[0], arch[-1]):
    d.ellipse([x - 64, y - 64, x + 64, y + 64], fill=W)

def arch_y(x):
    return min(arch, key=lambda p: abs(p[0] - x))[1]

for x in (674, 1024, 1374):  # askılar
    d.line([(x, arch_y(x)), (x, 1220)], fill=W, width=68)
d.rounded_rectangle([300, 1200, S - 300, 1328], radius=64, fill=W)  # yol

# su dalgası
wave = []
for i in range(6):
    x0 = 460 + i * 188
    wave += bezier((x0, 1560), (x0 + 47, 1490), (x0 + 94, 1560), 40)
    wave += bezier((x0 + 94, 1560), (x0 + 141, 1630), (x0 + 188, 1560), 40)
d.line(wave, fill=(204, 251, 241, 200), width=60, joint="curve")

img.resize((1024, 1024), Image.LANCZOS).save("assets/icon.png")
