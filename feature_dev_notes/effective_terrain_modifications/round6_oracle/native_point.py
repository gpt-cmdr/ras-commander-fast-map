"""Round 6 diagnostic oracle (read-only, in memory): native point evaluation at pixel centres.
Calls: load_clr; TerrainLayer(name, hdf, False); Modifications.LoadModificationsFromHDF5(); AllModifiers();
GroundLineModificationLayer.ComputeTin(fid); Tin.TriangleBarycentricCoordinates(px, py, t, out l0, l1, l2);
Tin.ComputePointElevations(IPoints, Single[] z, Single[] m) with RasMapperLib.PointMs;
GroundLineModificationLayer.GetLayerValueAtPoint(PointM, False/True).
usage: native_point.py <hdf> <layer> <fid> <tri> <px> <py>
"""
import sys, struct
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
hdf, layer, fid, tri = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]); px, py = float(sys.argv[5]), float(sys.argv[6])
tl = RasMapperLib.TerrainLayer("t", hdf, False); tl.Modifications.LoadModificationsFromHDF5()
gl = next(getattr(m, "__implementation__", m) for m in tl.Modifications.AllModifiers() if getattr(m, "__implementation__", m).Name == layer)
tin = gl.ComputeTin(fid)
l0, l1, l2 = tin.TriangleBarycentricCoordinates(px, py, tri, 0.0, 0.0, 0.0)
t = tin.Triangles[tri]; z = [tin.get_Z(t.p0), tin.get_Z(t.p1), tin.get_Z(t.p2)]
zb = l0 * z[0] + l1 * z[1] + l2 * z[2]
f32 = lambda v: struct.unpack('f', struct.pack('f', v))[0]
print('bary', repr(l0), repr(l1), repr(l2), 'sum', repr(l0 + l1 + l2), 'z', repr(zb), 'f32', repr(f32(zb)), 'x32', f32(zb) * 32)
pm = RasMapperLib.PointM(px, py)
pts = RasMapperLib.PointMs(); pts.Add(pm)
zz = System.Array.CreateInstance(System.Single, 1); mm = System.Array.CreateInstance(System.Single, 1)
tin.ComputePointElevations(pts, zz, mm); print('Tin.ComputePointElevations', repr(float(zz[0])), 'x32', float(zz[0]) * 32)
for u in (False, True):
    v = gl.GetLayerValueAtPoint(pm, u); print('GetLayerValueAtPoint', u, repr(float(v)), 'x32', float(v) * 32)
