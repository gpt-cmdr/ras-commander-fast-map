"""Round 6 diagnostic oracle (read-only, in memory): Tin.TrianglePlane(t) -> PlaneM members (reflection) and its value.
Calls: load_clr; TerrainLayer(name, hdf, False); Modifications.LoadModificationsFromHDF5(); AllModifiers();
GroundLineModificationLayer.ComputeTin(fid); Tin.TrianglePlane(tri); PlaneM public fields/properties/methods (reflection);
PlaneM Z-evaluation methods taking (double x, double y).
usage: native_plane.py <hdf> <layer> <fid> <tri> <px> <py>
"""
import sys, struct
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from System.Reflection import BindingFlags
hdf, layer, fid, tri = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]); px, py = float(sys.argv[5]), float(sys.argv[6])
tl = RasMapperLib.TerrainLayer("t", hdf, False); tl.Modifications.LoadModificationsFromHDF5()
gl = next(getattr(m, "__implementation__", m) for m in tl.Modifications.AllModifiers() if getattr(m, "__implementation__", m).Name == layer)
tin = gl.ComputeTin(fid); pl = tin.TrianglePlane(tri); T = pl.GetType()
f32 = lambda v: struct.unpack('f', struct.pack('f', v))[0]
for f in T.GetFields(BindingFlags.Public | BindingFlags.Instance): print('field', f.FieldType.Name, f.Name, repr(f.GetValue(pl)))
for p in T.GetProperties(BindingFlags.Public | BindingFlags.Instance):
    try: print('prop', p.PropertyType.Name, p.Name, repr(p.GetValue(pl)))
    except Exception as e: print('prop', p.Name, 'err')
for m in T.GetMethods(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly):
    ps = m.GetParameters(); sig = ', '.join(f'{q.ParameterType.Name} {q.Name}' for q in ps)
    print('method', m.ReturnType.Name, m.Name, '(' + sig + ')')
    if len(ps) == 2 and all(q.ParameterType.Name == 'Double' for q in ps) and m.ReturnType.Name in ('Double', 'Single'):
        v = m.Invoke(pl, [System.Double(px), System.Double(py)])
        print('   ->', repr(float(v)), 'f32', repr(f32(float(v))), 'x32', f32(float(v)) * 32)
