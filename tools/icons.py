"""Draws the mascot, Zip the hare: every icon size, and the setup program's artwork. Run from the repo root."""
import struct
import zlib

# . empty  k outline  o amber  d dark amber  c cream  t teal scarf  g dark teal  w white  p speed line
ART = """
........................
.kkkk...................
.kooookkk...............
..kdoooookkk............
...kkdoooooookk.........
.kkkkkkkddoooook........
.koooooookkkddook.......
..kkddoooooookkokkkk....
....kkkkddooooookoooook.
........kkkkddooooooooook
..........kkkoooooookwkok
...........koooooooookkokk
p.ppppp....kooooooooooocck
..........kkdoooooooccccck
.kttkkkkkktttdooocccccckk
kttttttttttttttkkkkkkkk.
.kkgggttttttttttk.......
pp.kkkkgggtttttgk.......
......kkkkkgggggk.......
..ppp.kooookkkkook......
.....kddooooookcook.....
.....kkkkddooookcck.....
.........kkkkkkkkk......
........................
""".strip("\n").split("\n")
W = max(map(len, ART))
ART = [r.ljust(W, ".") for r in ART]
INK = {"k": (43, 20, 56), "o": (255, 159, 28), "d": (214, 98, 20), "c": (255, 232, 194),
       "t": (32, 196, 178), "g": (16, 122, 122), "w": (255, 255, 255), "p": (255, 232, 194)}
TOP, BOTTOM, EDGE = (122, 48, 120), (222, 78, 92), (43, 20, 56)
GRID = 32
OX, OY = (GRID - W) // 2, (GRID - len(ART)) // 2


def cell(x, y):
    """Colour of one square on the 32 x 32 badge, or None outside its stepped corners."""
    a, b = min(x, GRID - 1 - x), min(y, GRID - 1 - y)
    if a + b < 3:
        return None
    if a == 0 or b == 0 or a + b == 3:
        return EDGE
    ax, ay = x - OX, y - OY
    if 0 <= ax < W and 0 <= ay < len(ART) and ART[ay][ax] in INK:
        return INK[ART[ay][ax]]
    band = (y * 6 // GRID) / 5
    return tuple(round(p + (q - p) * band) for p, q in zip(TOP, BOTTOM))


# Zip's head alone, for the browser toolbar, where the whole hare is too small to read
HEAD = """
................
.KKKK...........
.KoooKKK........
..KddoooKK......
.KKKKKdoooKKK...
.KoooKKKoooooK..
..KddooooooooooK
...KKKooooowKooK
.....KooooowKooK
.....KoooooooooK
.....KoooocccccK
.....KdoooccccK.
....KtKKKKKKKK..
...KtttttttK....
...KTttttttK....
...KTttttttK....
""".split()
HEAD_INK = {"K": (43, 20, 56), "o": (255, 159, 28), "d": (214, 98, 20), "c": (255, 232, 194), "w": (255, 255, 255), "t": (32, 196, 178), "T": (15, 120, 116)}


def head(n):
    """The toolbar icon at n pixels, a multiple of 16 so every square stays sharp."""
    k, raw = n // 16, b""
    bands = [(122, 48, 120), (150, 56, 111), (177, 65, 103), (208, 80, 92)]
    for j in range(16):
        row = b"".join((bytes(HEAD_INK.get(HEAD[j][i], bands[j // 4])) + (b"\0" if i in (0, 15) and j in (0, 15) else b"\xff")) * k for i in range(16))
        raw += (b"\0" + row) * k
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def png(n):
    k, raw = (1 if n % GRID == 0 else 6), b""
    for j in range(n):
        raw += b"\0"
        for i in range(n):
            px = [cell(int((i + (a + .5) / k) * GRID / n), int((j + (b + .5) / k) * GRID / n)) for a in range(k) for b in range(k)]
            on = [p for p in px if p]
            raw += bytes([sum(p[c] for p in on) // len(on) for c in range(3)] + [255 * len(on) // len(px)]) if on else bytes(4)
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


PANEL_W, PANEL_H = 41, 79
SKY = [(74, 30, 92), (122, 48, 120), (150, 56, 111), (177, 65, 103), (208, 80, 92), (236, 116, 74), (255, 159, 28)]
HILLS = [3, 4, 5, 6, 6, 7, 7, 6, 5, 4, 4, 5, 6, 7, 8, 9, 9, 10, 9, 8, 7, 6, 5, 5, 4, 5, 6, 7, 7, 8, 8, 7, 6, 5, 4, 4, 5, 6, 6, 5, 4]


def panel_cell(x, y):
    """One square of the setup window's side picture: Zip running past the sunset."""
    ground, hx, hy = 62, 8, 39
    ax, ay = x - hx, y - hy
    if 0 <= ax < W and 0 <= ay < len(ART) and ART[ay][ax] in INK:
        return INK[ART[ay][ax]]
    if y >= ground:
        # The app's progress bar, as the road
        if 67 <= y < 72 and 3 <= x < 38:
            if (x - 3) % 3 == 2:
                return EDGE
            block = (x - 3) // 3
            return INK["t"] if block < 7 else INK["o"] if block == 7 else (71, 42, 87)
        return INK["o"] if y == ground else EDGE
    if y >= ground - HILLS[x]:
        return (74, 30, 92)
    if (x - 27) ** 2 + (y - 21) ** 2 <= 90 and not (y > 21 and (y - 21) % 3 == 2):
        return INK["c"]
    if (x, y) in {(5, 5), (13, 11), (35, 4), (8, 20), (21, 4), (4, 30)}:
        return INK["w"]
    return SKY[min(y * len(SKY) // ground, len(SKY) - 1)]


def panel(k):
    """The side picture with squares of k pixels, cropped to the 164 x 314 shape Setup uses."""
    w, h = 41 * k, 314 * k // 4
    return rgb(w, [b"".join(bytes(panel_cell(i // k, j // k)) for i in range(w)) for j in range(h)])


def backdrop(sheet, bar, edge):
    """The setup window's background, laid out like the app: sunset header, page, bottom bar."""
    w, h, head, foot = 1592, 1150, 154, 1030
    bands = [(122, 48, 120), (150, 56, 111), (177, 65, 103), (194, 71, 95)]
    def row(y):
        if y < head - 8:
            return bands[y * 4 // (head - 8)]
        return edge if y < head or foot <= y < foot + 8 else bar if y >= foot else sheet
    return rgb(w, [bytes(row(y)) * w for y in range(h)])


def rgb(w, lines):
    """PNG from rows of raw RGB bytes."""
    h, rows = len(lines), [b"\0" + r for r in lines]
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b""))


def ico(sizes):
    head, body, off = struct.pack("<HHH", 0, 1, len(sizes)), b"", 6 + 16 * len(sizes)
    for n in sizes:
        p = png(n)
        head += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(p), off + len(body))
        body += p
    return head + body


def save(path, data):
    with open(path, "wb") as f:
        f.write(data)


if __name__ == "__main__":
    save("app/icons/icon.ico", ico([16, 24, 32, 48, 64, 128, 256]))
    save("app/icons/icon.png", png(256))
    save("app/ui/logo.png", png(64))
    for k in (4, 6, 8):
        save(f"setup/art/side-{k * 25}.png", panel(k))
    save("setup/art/back-light.png", backdrop((255, 250, 242), (234, 223, 240), (43, 20, 56)))
    save("setup/art/back-dark.png", backdrop((43, 20, 56), (28, 13, 38), (18, 7, 24)))
    for n in (64, 96, 128):
        save(f"setup/art/logo-{n}.png", png(n))
    for n in (16, 32, 48):
        save(f"extension/icon{n}.png", head(n))
    save("extension/icon128.png", png(128))
