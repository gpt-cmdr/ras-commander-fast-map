"""Round 6 diagnostic oracle (read-only), after fast-preprocess scripts/closure_t/s3_native_tin.py.

Calls, in order, on a scratch copy of the terrain HDF:
  ras_commander.dotnet.clr_bootstrap.load_clr(find_hecras_install("7.0.1"))
  RasMapperLib.TerrainLayer(name, terrain_hdf, False)
  TerrainLayer.Modifications.LoadModificationsFromHDF5()
  ElevationModificationGroup.AllModifiers() -> the GroundLineModificationLayer named LAYER
  GroundLineModificationLayer.GetMaxReach(fid), GetTopWidth(fid), ComputeTin(fid)
  Tin: Count, get_X/get_Y/get_Z/get_M(i), Triangles[k].p0/p1/p2/EdgeType
Nothing is saved to the HDF. Output: one JSON per fid.
usage: native_tin.py <terrain.hdf> <layer> <out_prefix> <fid> [fid ...]
"""
import json, sys
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib
terrain, layer, prefix = sys.argv[1], sys.argv[2], sys.argv[3]
fids = [int(v) for v in sys.argv[4:]]
tl = RasMapperLib.TerrainLayer("t", terrain, False)
tl.Modifications.LoadModificationsFromHDF5()
gl = None
for m in tl.Modifications.AllModifiers():
    impl = getattr(m, "__implementation__", m)
    print("modifier", type(impl).__name__, impl.Name)
    if impl.Name == layer:
        gl = impl
assert gl is not None, "layer not found"
for fid in fids:
    print("fid", fid, "MaxReach", gl.GetMaxReach(fid), "TopWidth", gl.GetTopWidth(fid))
    tin = gl.ComputeTin(fid)
    pts = [[tin.get_X(i), tin.get_Y(i), tin.get_Z(i), tin.get_M(i)] for i in range(tin.Count)]
    tris = [[t.p0, t.p1, t.p2, int(t.EdgeType)] for t in tin.Triangles]
    json.dump({"layer": layer, "fid": fid, "points": pts, "triangles": tris}, open(f"{prefix}_f{fid}.json", "w"))
    print("  points", len(pts), "triangles", len(tris))
