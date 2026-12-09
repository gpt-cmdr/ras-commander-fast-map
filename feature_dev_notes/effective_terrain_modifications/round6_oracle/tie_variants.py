"""tie_variants.py <ties.stderr> <engine.tif> <mod_a.tif> <mod_b.tif>: score rasterizer arithmetic variants on final tie pixels."""
import sys, math, collections
import numpy as np, rasterio
from rasterio.windows import Window
F = np.float32
def q32(v):  # f32 value -> 1/32 ties-even
    return float(np.round(np.float64(F(v)) * 32) / 32)
recs = []
for ln in open(sys.argv[1]):
    if not ln.startswith('TIE '): continue
    a = ln.split()
    x, y, z, f = map(float, a[1:5]); V = list(map(float, a[6:15])); g = a[16:23]; W = list(map(float, a[24:28]))
    recs.append(dict(x=x, y=y, z=z, f=f, V=V, minx=float(g[0]), maxy=float(g[1]), cs=float(g[2]), c0=int(g[3]), rb=int(g[4]), i=int(g[5]), j=int(g[6]), W=W))
srcs = [rasterio.open(p) for p in sys.argv[2:5]]; t = srcs[0].transform
def px(ds, r, c): return float(ds.read(1, window=Window(c, r, 1, 1))[0, 0])
last = {}
for k, r in enumerate(recs):
    c = int(math.floor((r['x'] - t.c) / t.a)); rr = int(math.floor((t.f - r['y']) / -t.e)); r['rc'] = (rr, c); last[(rr, c)] = r
cases = []
for rc, r in last.items():
    e, a, b = (px(s, *rc) for s in srcs)
    if e != q32(r['f']) or a != b: continue
    r['export'] = a; cases.append(r)
print('final stable tie pixels', len(cases))
def variants(r):
    x0, y0, z0, x1, y1, z1, x2, y2, z2 = r['V']; cs = r['minx'], r['maxy'], r['cs']
    px_ = r['x']; py_ = r['y']; w0, w1, w2, s = r['W']
    out = {}
    out['engine'] = ((w0 * z0 + w1 * z1) + w2 * z2) / s
    out['w_f32'] = float(((F(w0) * F(z0) + F(w1) * F(z1)) + F(w2) * F(z2)) / F(s))
    out['z_f32_mul'] = float((F(w0 * z0) + F(w1 * z1) + F(w2 * z2)) / F(s))
    b0, b1, b2 = w0 / s, w1 / s, w2 / s
    out['bary_f32'] = float(F(b0) * F(z0) + F(b1) * F(z1) + F(b2) * F(z2))
    out['bary_f32_b'] = float(F(z0) + F(b1) * (F(z1) - F(z0)) + F(b2) * (F(z2) - F(z0)))
    # f32 relative coordinates, f32 edge functions at the pixel
    X = [F(x0 - px_), F(x1 - px_), F(x2 - px_)]; Y = [F(y0 - py_), F(y1 - py_), F(y2 - py_)]
    ea = X[1] * Y[2] - Y[1] * X[2]; eb = X[2] * Y[0] - Y[2] * X[0]; ec = X[0] * Y[1] - Y[0] * X[1]
    out['edge_f32'] = float((ea * F(z0) + eb * F(z1) + ec * F(z2)) / (ea + eb + ec))
    # plane equation in f32 relative to vertex 0
    ux, uy, uz = F(x1 - x0), F(y1 - y0), F(z1 - z0); vx, vy, vz = F(x2 - x0), F(y2 - y0), F(z2 - z0)
    nx = uy * vz - uz * vy; ny = uz * vx - ux * vz; nz = ux * vy - uy * vx
    out['plane_f32'] = float(F(z0) - (nx * F(px_ - x0) + ny * F(py_ - y0)) / nz)
    nx, ny, nz = (y1-y0)*(z2-z0)-(z1-z0)*(y2-y0), (z1-z0)*(x2-x0)-(x1-x0)*(z2-z0), (x1-x0)*(y2-y0)-(y1-y0)*(x2-x0)
    out['plane_f64'] = z0 - (nx * (px_ - x0) + ny * (py_ - y0)) / nz
    return out
score = collections.Counter(); bad = collections.defaultdict(list)
for r in cases:
    for k, v in variants(r).items():
        ok = q32(v) == r['export']; score[k] += ok
        if not ok: bad[k].append(r['rc'])
for k in score: print(f'{k:12s} ok {score[k]}/{len(cases)} miss {bad[k][:8]}')
