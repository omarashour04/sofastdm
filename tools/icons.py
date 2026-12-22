"""Draws the mascot, Zip the hare, and writes every icon size. Run from the repo root."""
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
    for n in (16, 48, 128):
        save(f"extension/icon{n}.png", png(n))
