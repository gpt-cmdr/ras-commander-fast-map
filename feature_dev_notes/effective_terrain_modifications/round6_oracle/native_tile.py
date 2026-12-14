"""Round 6 diagnostic oracle (read-only, in memory). Native rasterization of one output tile.

Calls, in order (after the native_tin.py load sequence):
  load_clr(find_hecras_install("7.0.1")); RasMapperLib.TerrainLayer(name, hdf, False)
  TerrainLayer.Modifications.LoadModificationsFromHDF5(); AllModifiers() -> layer LAYER
  RasMapperLib.RasterM(256, 256, maxX, minX, maxY, minY)
  (a) GroundLineModificationLayer.ComputeTin(fid).Rasterize(raster, Single[] values)   values pre-filled with NaN
  (b) GroundLineModificationLayer.ObstructRaster(raster, Single[] values, Boolean[] mask, getattr(ProgressReporter, "None")(), False, "", True)
      values pre-filled with BASE, mask all True
  (c) the same with forceRasterization=False
Prints the value at the in-tile pixel and writes both 256x256 float32 arrays (.npy). Nothing is written to the HDF.
usage: native_tile.py <hdf> <layer> <fid> <minx> <maxx> <miny> <maxy> <row> <col> <base> <out_prefix>
"""
import sys
import numpy as np
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from Utility.Progress import ProgressReporter
hdf, layer, fid = sys.argv[1], sys.argv[2], int(sys.argv[3])
mnx, mxx, mny, mxy = map(float, sys.argv[4:8]); r, c = int(sys.argv[8]), int(sys.argv[9]); base = float(sys.argv[10]); out = sys.argv[11]
tl = RasMapperLib.TerrainLayer("t", hdf, False)
tl.Modifications.LoadModificationsFromHDF5()
gl = next(getattr(m, "__implementation__", m) for m in tl.Modifications.AllModifiers() if getattr(m, "__implementation__", m).Name == layer)
ras = RasMapperLib.RasterM(256, 256, mxx, mnx, mxy, mny)
print('raster', ras.MinX, ras.MaxX, ras.MinY, ras.MaxY, ras.CellSize)
def arr(fill):
    a = System.Array.CreateInstance(System.Single, 65536)
    for k in range(65536): a[k] = fill
    return a
va = arr(float('nan'))
ok = gl.ComputeTin(fid).Rasterize(ras, va)
A = np.array(list(va), dtype=np.float32)
vb = arr(base); mask = System.Array.CreateInstance(System.Boolean, 65536)
for k in range(65536): mask[k] = True
gl.ObstructRaster(ras, vb, mask, getattr(ProgressReporter, "None")(), False, "", True)
B = np.array(list(vb), dtype=np.float32)
vc = arr(base)
gl.ObstructRaster(ras, vc, mask, getattr(ProgressReporter, "None")(), False, "", False)
C = np.array(list(vc), dtype=np.float32)
k = r * 256 + c
print(f'(c) ObstructRaster(force=False) value={float(C[k])!r}  differs from (b) at', int((C != B).sum()), 'px')
print(f'(a) Tin.Rasterize ok={ok} value={float(A[k])!r} x32={float(A[k])*32!r}')
print(f'(b) ObstructRaster value={float(B[k])!r} x32={float(B[k])*32!r}')
np.save(out + '_tinraster.npy', A.reshape(256, 256)); np.save(out + '_obstruct.npy', B.reshape(256, 256))
