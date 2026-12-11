"""Generate the frame embedded by the Inkplate 5V2 monochrome diagnostic.

Requires Pillow and DejaVu Sans. Usage: python3 generate-inkplate-departures.py
"""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

SIZE = (640, 360)
BASE = Path(__file__).resolve().parent
FONT_DIR = Path("/usr/share/fonts/truetype/dejavu")
image = Image.new("1", SIZE, 1)
draw = ImageDraw.Draw(image)


def text_at(x, y, value, size, *, bold=False, fill=0, anchor="lt"):
    family = "DejaVuSans-Bold.ttf" if bold else "DejaVuSans.ttf"
    font = ImageFont.truetype(str(FONT_DIR / family), size)
    draw.text((x, y), value, font=font, fill=fill, anchor=anchor)


def line(points, width=1, fill=0):
    draw.line(points, fill=fill, width=width)


# Station board header and footer.
draw.rectangle((0, 0, 639, 45), fill=0)
text_at(22, 14, "SLPANEL  /  PENDELTÅG", 14, bold=True, fill=1)
text_at(618, 14, "STOCKHOLM  ·  18:42", 14, fill=1, anchor="rt")
text_at(22, 66, "Stockholm City", 36, bold=True)
text_at(23, 112, "NÄSTA AVGÅNGAR", 12, bold=True)
line((22, 134, 618, 134), 2)
line((22, 313, 618, 313), 2)
text_at(22, 330, "TESTBILD  /  INKPLATE 5 GEN 2", 12, bold=True)
text_at(618, 330, "SVARTVIT E-PAPPERSSKÄRM", 12, anchor="rt")

# A perspective view of an original commuter train, drawn in one-bit ink.
line((23, 294, 130, 251), 2)
line((23, 307, 151, 257), 2)
line((196, 266, 329, 309), 3)
line((223, 266, 324, 294), 2)
for x, y, w in [(27, 298, 26), (62, 286, 21), (92, 274, 16),
                (239, 281, 31), (267, 290, 35), (295, 301, 34)]:
    line((x, y, x + w, y), 2)

# Overhead line, portal and station platform in the background.
line((25, 173, 260, 145, 328, 164))
line((43, 252, 43, 173, 94, 173), 2)
line((94, 173, 94, 185))
line((297, 238, 297, 155), 2)
line((282, 161, 314, 161), 2)
line((24, 261, 105, 261))
line((265, 256, 327, 256))

# Body silhouette and bright belt line.
draw.polygon([
    (32, 219), (50, 201), (158, 177), (218, 172), (280, 176),
    (306, 189), (317, 214), (315, 248), (303, 266), (290, 273),
    (231, 278), (195, 273), (174, 258), (31, 245),
], fill=0)
draw.polygon([(34, 227), (181, 207), (187, 219), (34, 235)], fill=1)
draw.polygon([(40, 216), (97, 204), (97, 213), (40, 223)], fill=1)
draw.polygon([(104, 203), (130, 197), (130, 208), (104, 212)], fill=1)
draw.polygon([(138, 195), (165, 189), (171, 201), (138, 206)], fill=1)
line((100, 217, 101, 236), 2, 1)
line((133, 211, 135, 242), 2, 1)
line((169, 208, 175, 249), 2, 1)

# Cab glass, highlights and headlamps.
draw.rounded_rectangle((186, 183, 301, 248), radius=18, fill=1)
draw.rounded_rectangle((192, 189, 295, 227), radius=11, fill=0)
line((204, 216, 226, 195), 2, 1)
line((215, 220, 241, 195), 1, 1)
text_at(244, 234, "X60", 10, bold=True, anchor="mt")
draw.ellipse((193, 252, 204, 261), fill=1)
draw.ellipse((291, 251, 302, 260), fill=1)
line((217, 260, 277, 261), 2, 1)

# Static departures aligned like an actual board.
line((347, 147, 347, 300), 1)
text_at(366, 149, "LINJE  /  MOT", 10, bold=True)
text_at(618, 149, "AVGÅR", 10, bold=True, anchor="rt")
for y, route, destination, track, when in [
    (175, "40", "Uppsala C", "Spår 3", "2 min"),
    (220, "41", "Märsta", "Spår 3", "7 min"),
    (265, "43", "Bålsta", "Spår 4", "12 min"),
]:
    draw.rounded_rectangle((366, y, 397, y + 22), radius=4, fill=0)
    text_at(382, y + 4, route, 12, bold=True, fill=1, anchor="mt")
    text_at(409, y, destination, 16, bold=True)
    text_at(409, y + 21, track, 10)
    text_at(618, y + 1, when, 14, bold=True, anchor="rt")
    if route != "43":
        line((366, y + 37, 618, y + 37))

# Pillow's PBM writer stores MSB-first black bits with one fixed P4 header.
image.save(BASE / "inkplate-departures.pbm")
image.save(BASE / "inkplate-departures.png")

# Eight-level version of the same scene. Add shade to the sky, car body and
# windscreen while preserving the original high-contrast type and details.
gray = Image.new("L", SIZE, 7)
mono_pixels = image.load()
gray_pixels = gray.load()
for y in range(310):
    for x in range(SIZE[0]):
        if mono_pixels[x, y]:
            if 22 <= x <= 328 and 142 <= y <= 172:
                gray_pixels[x, y] = 5 + (y - 142) // 11
            continue
        shade = 0
        if y < 46:
            shade = 1
        elif 34 <= x <= 313 and 177 <= y <= 276:
            if 191 <= x <= 296 and 187 <= y <= 227:
                shade = 2 if y < 208 else 3
            elif 97 <= x <= 295 and 230 <= y <= 267:
                shade = 1 + (y - 230) // 14
        gray_pixels[x, y] = shade

draw = ImageDraw.Draw(gray)
line((22, 305, 618, 305), 1)
text_at(22, 312, "GRÅSKALA  /  ÅTTA NIVÅER", 11, bold=True)
for level in range(8):
    x = 22 + level * 75
    draw.rectangle((x, 330, x + 70, 352), fill=level, outline=0)
    text_at(x + 35, 336, str(level), 11, bold=True,
            fill=7 if level < 4 else 0, anchor="mt")

levels = gray.tobytes()
packed = bytes((left << 4) | right for left, right in zip(levels[::2], levels[1::2]))
(BASE / "inkplate-departures-gray.bin").write_bytes(packed)
gray.point([round(min(level, 7) * 255 / 7) for level in range(256)]).save(
    BASE / "inkplate-departures-gray.png"
)
