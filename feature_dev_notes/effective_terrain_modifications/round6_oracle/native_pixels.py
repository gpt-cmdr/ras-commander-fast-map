"""Round 6 diagnostic oracle (read-only, in memory): TerrainLayer.Resample(raster, ref values, True) per output tile.

Calls: load_clr; TerrainLayer(name, hdf, False); Modifications.LoadModificationsFromHDF5();
RasterM(256, 256, maxX, minX, maxY, minY); TerrainLayer.Resample(raster, ref Single[] values, True).
usage: native_pixels.py <hdf> <tif> <out.json> r,c [r,c ...]
"""
import sys, json, collections
import rasterio
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib
hdf, tif, out = sys.argv[1], sys.argv[2], sys.argv[3]
pix = [tuple(map(int, a.split(','))) for a in sys.argv[4:]]
with rasterio.open(tif) as d: t = d.transform; W, H = d.width, d.height
X0, Y0, cs = t.c, t.f, t.a; tx, ty = -(-W // 256), -(-H // 256)
mx = X0 + tx * cs * 256; my = Y0 - ty * cs * 256; p = max((mx - X0) / tx, (Y0 - my) / ty)
tl = RasMapperLib.TerrainLayer("t", hdf, False); tl.Modifications.LoadModificationsFromHDF5()
by = collections.defaultdict(list)
for r, c in pix: by[(r // 256, c // 256)].append((r, c))
res = {}
for (l, m), ps in by.items():
    ras = RasMapperLib.RasterM(256, 256, X0 + p * (m + 1), X0 + p * m, Y0 - p * l, Y0 - p * (l + 1))
    ok, vals = tl.Resample(ras, None, True)
    for r, c in ps: res[f'{r},{c}'] = float(vals[(r % 256) * 256 + (c % 256)])
json.dump(res, open(out, 'w'), indent=0); print(len(res), 'pixels')
