"""pix.py <tif> <tin.json> <row> <col> ...: replicate export_tin::rasterize at global pixels (exact f64)."""
import json, sys, math, struct
import numpy as np, rasterio
TILE = 256
with rasterio.open(sys.argv[1]) as d:
    t = d.transform; W, H = d.width, d.height
X0, Y0, cs = t.c, t.f, t.a
tx, ty = -(-W // TILE), -(-H // TILE)
max_x = X0 + tx * cs * TILE; min_y = Y0 - ty * cs * TILE
pitch = max((max_x - X0) / tx, (Y0 - min_y) / ty)
tin = json.load(open(sys.argv[2])); P = tin['points']; T = tin['triangles']
def f32(v): return struct.unpack('f', struct.pack('f', v))[0]
def tile(l, m):
    mnx = X0 + pitch * m; mxx = X0 + pitch * (m + 1); mny = Y0 - pitch * (l + 1); mxy = Y0 - pitch * l
    c = max((mxx - mnx) / TILE, (mxy - mny) / TILE)
    return mnx, mxx, mny, mxy, c
args = [int(v) for v in sys.argv[3:]]
for R, C in zip(args[::2], args[1::2]):
    l, i_t = divmod(R, TILE); m, j_t = divmod(C, TILE)
    mnx, mxx, mny, mxy, c = tile(l, m)
    col = lambda x: math.floor((x - mnx) / c); row = lambda y: math.floor((mxy - y) / c)
    ccx = lambda k: mnx + c * (k + 0.5); ccy = lambda k: mxy - c * (k + 0.5)
    print(f'pixel {R},{C}: tile ({l},{m}) in-tile ({i_t},{j_t}) centre ({ccx(j_t)!r}, {ccy(i_t)!r}) cs={c!r}')
    for k, tri in enumerate(T):
        (x0, y0, z0), (x1, y1, z1), (x2, y2, z2) = [P[v][:3] for v in tri[:3]]
        if (y0 == y1 == y2) or (x0 == x1 == x2): continue
        lo_x, hi_x, lo_y, hi_y = min(x0, x1, x2), max(x0, x1, x2), min(y0, y1, y2), max(y0, y1, y2)
        if lo_x > mxx or hi_x < mnx or lo_y > mxy or hi_y < mny: continue
        c0 = 0 if lo_x < mnx else col(lo_x); rb = TILE - 1 if lo_y < mny else row(lo_y)
        c1 = TILE - 1 if hi_x > mxx else col(hi_x); rt = 0 if hi_y > mxy else row(hi_y)
        if not (c0 <= j_t <= c1 and rt <= i_t <= rb): continue
        vx, vy = ccx(c0), ccy(rb)
        q0x, q0y, q1x, q1y, q2x, q2y = x0 - vx, y0 - vy, x1 - vx, y1 - vy, x2 - vx, y2 - vy
        a_dx, a_dy = q1y - q2y, q2x - q1x; a_s = (a_dx * 0.0 + a_dy * 0.0) + (q1x * q2y - q1y * q2x)
        b_dx, b_dy = q2y - q0y, q0x - q2x; b_s = (b_dx * 0.0 + b_dy * 0.0) + (q2x * q0y - q2y * q0x)
        c_dx, c_dy = q0y - q1y, q1x - q0x; c_s = (c_dx * 0.0 + c_dy * 0.0) + (q0x * q1y - q0y * q1x)
        s = a_s + b_s + c_s
        for _ in range(rb - i_t): a_s += a_dy * c; b_s += b_dy * c; c_s += c_dy * c
        w0, w1, w2 = a_s, b_s, c_s
        for _ in range(j_t - c0): w0 += a_dx * c; w1 += b_dx * c; w2 += c_dx * c
        if w0 >= 0 and w1 >= 0 and w2 >= 0:
            z = ((w0 * z0 + w1 * z1) + w2 * z2) / s
            # exact (non-stepped) barycentric at the centre for reference
            px, py = ccx(j_t), ccy(i_t)
            def e(ax, ay, bx, by): return (ax - px) * (by - py) - (ay - py) * (bx - px)
            ea, eb, ec = e(x1, y1, x2, y2), e(x2, y2, x0, y0), e(x0, y0, x1, y1)
            zx = (ea * z0 + eb * z1 + ec * z2) / (ea + eb + ec)
            print(f'  tri #{k} {tri[:3]} z64={z!r} f32={f32(z)!r} x32={f32(z)*32!r} | direct={zx!r} x32={zx*32!r} w=({w0:.6g},{w1:.6g},{w2:.6g}) s={s:.6g}')
