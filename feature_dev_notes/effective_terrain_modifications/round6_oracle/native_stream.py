"""Round 6 diagnostic oracle (read-only, in memory): Tin.Stream round trip, then Tin.Rasterize.
Calls: load_clr; TerrainLayer(name, hdf, False); Modifications.LoadModificationsFromHDF5(); AllModifiers();
GroundLineModificationLayer.ComputeTin(fid); Tin.Stream(BinaryWriter(MemoryStream)); Tin.Clone().Stream(BinaryReader);
RasterM(256,256,...); Tin.Rasterize(raster, Single[] values).
usage: native_stream.py <hdf> <layer> <fid> <minx> <maxx> <miny> <maxy> <row> <col>
"""
import sys
import numpy as np
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from System.IO import MemoryStream, BinaryWriter, BinaryReader
hdf, layer, fid = sys.argv[1], sys.argv[2], int(sys.argv[3]); mnx, mxx, mny, mxy = map(float, sys.argv[4:8]); r, c = int(sys.argv[8]), int(sys.argv[9])
tl = RasMapperLib.TerrainLayer("t", hdf, False); tl.Modifications.LoadModificationsFromHDF5()
gl = next(getattr(m, "__implementation__", m) for m in tl.Modifications.AllModifiers() if getattr(m, "__implementation__", m).Name == layer)
tin = gl.ComputeTin(fid)
ms = MemoryStream(); bw = BinaryWriter(ms); tin.Stream(bw); bw.Flush(); print('stream bytes', ms.Length, 'points', tin.Count)
ms.Position = 0; t2 = tin.Clone().Stream(BinaryReader(ms))
d = [(i, tin.get_X(i) - t2.get_X(i), tin.get_Y(i) - t2.get_Y(i), tin.get_Z(i) - t2.get_Z(i)) for i in range(tin.Count)]
nd = [x for x in d if any(v != 0 for v in x[1:])]
print('points changed by round trip', len(nd), nd[:5], 'tri count', t2.TriangleCount())
ras = RasMapperLib.RasterM(256, 256, mxx, mnx, mxy, mny)
for name, T in [('original', tin), ('round-trip', t2)]:
    v = System.Array.CreateInstance(System.Single, 65536)
    for k in range(65536): v[k] = float('nan')
    T.Rasterize(ras, v); print(name, 'value', repr(float(v[r * 256 + c])))
