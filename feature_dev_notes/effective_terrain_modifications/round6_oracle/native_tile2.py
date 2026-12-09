"""Round 6 diagnostic oracle (read-only, in memory): group- and terrain-level tile values.

Calls (after load_clr / TerrainLayer(name, hdf, False) / Modifications.LoadModificationsFromHDF5()):
  RasMapperLib.RasterM(256, 256, maxX, minX, maxY, minY)
  (d) ElevationModificationGroup.ObstructRaster(raster, Single[] values=BASE, Boolean[] mask=True, ProgressReporter.None(), False, "", True)
  (e) TerrainLayer.Resample(raster, ref Single[] values, True)   (terrain with vector modifications)
  (f) TerrainLayer.Resample(raster, ref Single[] values, False)  (terrain alone)
usage: native_tile2.py <hdf> <minx> <maxx> <miny> <maxy> <row> <col> <base> <out_prefix>
"""
import sys, struct
import numpy as np
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from Utility.Progress import ProgressReporter
hdf = sys.argv[1]; mnx, mxx, mny, mxy = map(float, sys.argv[2:6]); r, c = int(sys.argv[6]), int(sys.argv[7]); base = float(sys.argv[8]); out = sys.argv[9]
tl = RasMapperLib.TerrainLayer("t", hdf, False)
tl.Modifications.LoadModificationsFromHDF5()
ras = RasMapperLib.RasterM(256, 256, mxx, mnx, mxy, mny)
def arr(fill):
    a = System.Array.CreateInstance(System.Single, 65536)
    for k in range(65536): a[k] = fill
    return a
k = r * 256 + c
vd = arr(base); mask = System.Array.CreateInstance(System.Boolean, 65536)
for i in range(65536): mask[i] = True
tl.Modifications.ObstructRaster(ras, vd, mask, getattr(ProgressReporter, "None")(), False, "", True)
D = np.array(list(vd), dtype=np.float32); print(f'(d) group ObstructRaster value={float(D[k])!r} x32={float(D[k])*32!r}')
for flag, tag in [(True, 'e'), (False, 'f')]:
    res = tl.Resample(ras, None, flag)
    ok, vals = res if isinstance(res, tuple) else (res, None)
    E = np.array(list(vals), dtype=np.float32)
    print(f'({tag}) Resample(vecMods={flag}) ok={ok} value={float(E[k])!r} x32={float(E[k])*32!r}')
    np.save(f'{out}_resample_{tag}.npy', E.reshape(256, 256))
np.save(out + '_group.npy', D.reshape(256, 256))
