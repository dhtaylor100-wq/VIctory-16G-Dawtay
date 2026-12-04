import zlib, struct, math
S = 256
def png(px, w, h):
    raw = b''.join(b'\x00' + bytes(px[y*w*4:(y+1)*w*4]) for y in range(h))
    def chunk(t, d): return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b'')
# supersampled canvas
K = 4; W = S * K
img = [[(0, 0, 0, 0)] * W for _ in range(W)]
def blend(x, y, c):
    if 0 <= x < W and 0 <= y < W:
        r, g, b, a = c; R, G, B, A = img[y][x]
        na = a + A * (1 - a)
        if na == 0: return
        img[y][x] = ((r*a + R*A*(1-a))/na, (g*a + G*A*(1-a))/na, (b*a + B*A*(1-a))/na, na)
def rrect(x0, y0, x1, y1, rad, col):
    x0, y0, x1, y1, rad = [int(v * K) for v in (x0, y0, x1, y1, rad)]
    for y in range(max(0, y0), min(W, y1)):
        for x in range(max(0, x0), min(W, x1)):
            dx = max(x0 + rad - x, 0, x - (x1 - rad - 1)); dy = max(y0 + rad - y, 0, y - (y1 - rad - 1))
            if dx*dx + dy*dy <= rad*rad: blend(x, y, col(x / K, y / K) if callable(col) else col)
# background tile: deep violet to near-black diagonal gradient
def bg(x, y):
    t = (x + y) / (2 * S)
    return ((0.36 - 0.28*t), (0.12 - 0.08*t), (0.55 - 0.40*t), 1.0)
rrect(8, 8, 248, 248, 44, bg)
# glow behind the stick
for y in range(W):
    for x in range(W):
        d = math.hypot(x/K - 128, (y/K - 104) * 1.6)
        if d < 110: blend(x, y, (0.1, 0.9, 0.75, 0.22 * (1 - d / 110) ** 2))
# RAM stick: PCB
rrect(30, 70, 226, 138, 8, (0.05, 0.42, 0.30, 1))
rrect(34, 74, 222, 134, 6, (0.07, 0.55, 0.40, 1))
# chips
for i in range(6):
    x = 44 + i * 30
    rrect(x, 82, x + 22, 116, 3, (0.08, 0.09, 0.11, 1))
    rrect(x + 3, 85, x + 19, 89, 1, (0.25, 0.27, 0.32, 1))
# notch + gold pins
for i in range(30):
    x = 38 + i * 6
    if 120 <= x <= 128: continue
    rrect(x, 124, x + 4, 136, 1, (0.98, 0.78, 0.25, 1))
rrect(121, 128, 131, 140, 3, bg)
# "16GB" blocky font, 5x7
F = {'1': ["00100","01100","00100","00100","00100","00100","01110"],
     '6': ["00110","01000","10000","11110","10001","10001","01110"],
     'G': ["01110","10001","10000","10111","10001","10001","01111"],
     'B': ["11110","10001","10001","11110","10001","10001","11110"]}
text = "16GB"; cell = 10; gap = 8
tw = len(text) * 5 * cell + (len(text) - 1) * gap
x0 = (S - tw) / 2; y0 = 158
for n, ch in enumerate(text):
    for r, row in enumerate(F[ch]):
        for c, bit in enumerate(row):
            if bit == '1':
                bx = x0 + n * (5 * cell + gap) + c * cell; by = y0 + r * cell
                col = (0.2, 1.0, 0.82, 1) if ch in '16' else (1, 1, 1, 1)
                rrect(bx + 0.5, by + 0.5, bx + cell - 0.5, by + cell - 0.5, 2, col)
# downsample to sizes
def down(size):
    f = W // size; out = []
    for y in range(size):
        for x in range(size):
            acc = [0, 0, 0, 0]
            for yy in range(y*f, (y+1)*f):
                for xx in range(x*f, (x+1)*f):
                    r, g, b, a = img[yy][xx]; acc[0] += r*a; acc[1] += g*a; acc[2] += b*a; acc[3] += a
            a = acc[3] / (f*f)
            if acc[3] > 0: out += [round(min(1, acc[i]/acc[3]) * 255) for i in range(3)] + [round(a * 255)]
            else: out += [0, 0, 0, 0]
    return png(out, size, size)
sizes = [256, 64, 48, 32, 16]
pngs = {s: down(s) for s in sizes}
open('A:/victory-scratch/icon/icon.png', 'wb').write(pngs[256])
for s in sizes: open(f'A:/victory-scratch/icon/icon-{s}.png', 'wb').write(pngs[s])
# ICO with PNG entries
hdr = struct.pack('<HHH', 0, 1, len(sizes)); off = 6 + 16 * len(sizes); ents = b''; data = b''
for s in sizes:
    d = pngs[s]; ents += struct.pack('<BBBBHHII', s % 256, s % 256, 0, 0, 1, 32, len(d), off + len(data)); data += d
open('A:/victory-scratch/icon/icon.ico', 'wb').write(hdr + ents + data)
print('ok')
