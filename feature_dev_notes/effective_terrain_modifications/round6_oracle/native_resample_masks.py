"""Round 6 diagnostic oracle (read-only, in memory): TerrainLayer.Resample(raster, ref values, ref vecModMask, ref stitchMask, doingSerialResample, tiffFiles).
Calls: load_clr; TerrainLayer(name, hdf, False); Modifications.LoadModificationsFromHDF5(); RasterM(256,256,...);
reflection: TerrainLayer.GetMethods() -> the 6-parameter Resample overload; MethodInfo.Invoke with a new empty tiffFiles Dictionary.
usage: native_resample_masks.py <hdf> <minx> <maxx> <miny> <maxy> <row> <col> <serial 0|1>
"""
import sys
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
hdf = sys.argv[1]; mnx, mxx, mny, mxy = map(float, sys.argv[2:6]); r, c = int(sys.argv[6]), int(sys.argv[7]); serial = sys.argv[8] == '1'
tl = RasMapperLib.TerrainLayer("t", hdf, False); tl.Modifications.LoadModificationsFromHDF5()
ras = RasMapperLib.RasterM(256, 256, mxx, mnx, mxy, mny)
m = next(m for m in tl.GetType().GetMethods() if m.Name == 'Resample' and len(m.GetParameters()) == 6 and m.GetParameters()[2].ParameterType.Name.startswith('Boolean'))
ps = m.GetParameters(); print('overload', ', '.join(p.ParameterType.ToString() for p in ps))
dict_t = ps[5].ParameterType
args = System.Array[System.Object]([ras, None, None, None, System.Boolean(serial), System.Activator.CreateInstance(dict_t)])
m.Invoke(tl, args)
vals, vm, sm = args[1], args[2], args[3]
k = r * 256 + c
print('value', repr(float(vals[k])), 'x32', float(vals[k]) * 32, 'vecModMask', vm[k] if vm is not None else None, 'stitchMask', sm[k] if sm is not None else None)
