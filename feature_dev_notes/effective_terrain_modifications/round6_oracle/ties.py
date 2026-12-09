"""ties.py <ties.stderr> <engine.tif> <mod_a.tif> <mod_b.tif> <base.tif>: classify tie writes against the export."""
import sys, math, collections
if len(sys.argv) != 6:
    sys.exit('usage: ties.py <ties.stderr> <engine.tif> <mod_a.tif> <mod_b.tif> <base.tif>')
import rasterio
from rasterio.windows import Window
ties = []
for ln in open(sys.argv[1]):
    if ln.startswith('TIE '):
        _, x, y, z, f = ln.split()[:5]; ties.append((float(x), float(y), float(z), float(f)))
srcs = [rasterio.open(p) for p in sys.argv[2:6]]
t = srcs[0].transform
def px(ds, r, c): return float(ds.read(1, window=Window(c, r, 1, 1))[0, 0])
cnt = collections.Counter(); seen = set()
for x, y, z, f in ties:
    c = int(math.floor((x - t.c) / t.a)); r = int(math.floor((t.f - y) / -t.e))
    if (r, c) in seen: continue
    seen.add((r, c))
    e, a, b, base = (px(s, r, c) for s in srcs)
    lo, hi = math.floor(f * 32) / 32, math.ceil(f * 32) / 32
    even = lo if int(math.floor(f * 32)) % 2 == 0 else hi
    away = hi if f > 0 else lo
    from64 = round(z * 32) / 32 if abs(z * 32 - math.floor(z * 32) - 0.5) > 1e-12 else even
    if e not in (lo, hi):  # tie value overwritten / not final
        cnt['not final'] += 1; continue
    stable = a == b
    src = 'base' if a == base else 'mod'
    key = (src, 'stable' if stable else 'unstable', 'z64>tie' if z > f else ('z64<tie' if z < f else 'z64=tie'), 'export=' + ('hi' if a == hi else 'lo' if a == lo else 'other'), 'even=' + ('hi' if even == hi else 'lo'))
    cnt[key] += 1
    ok = {'even': even == a, 'away': away == a, 'from64': from64 == a}
    cnt[('rule-ok', src, tuple(sorted(k for k, v in ok.items() if v)))] += 1
    if not ok['even'] or not ok['from64']:
        print(f'  {src} pixel {r},{c} z64={z!r} f32={f!r} engine={e} export a={a} b={b} lo={lo} hi={hi} ok={ok}')
for k, v in sorted(cnt.items(), key=str): print(v, k)
