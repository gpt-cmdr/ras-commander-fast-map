"""Round 6 diagnostic oracle (read-only): ComputeTin after the load sequence of ras-commander's
RasMapperTerrainExportHelper.cs (ras_commander/native), instead of TerrainLayer(name, hdf, False).

Calls, in order:
  load_clr(find_hecras_install("7.0.1"))
  System.Xml.XmlDocument().Load(rasmap)
  RasMapperLib.SharedData.RasMapFilename = rasmap
  RasMapperLib.SharedData.SRSFilename = RasMapperLib.RASMapperCom.GetSRSFromRasmapDoc(doc, rasmap)   [optional: skip with nosrs]
  RasMapperLib.TerrainLayer(name); TerrainLayer.XMLLoad(element)
  TerrainLayer.Modifications.AllModifiers() -> layer; GroundLineModificationLayer.ComputeTin(fid)
  [optional 'resample x y rows cols minx maxx miny maxy': RasterM(...), TerrainLayer.Resample(raster, ref values, True)]
usage: native_tin_rasmap.py <rasmap> <terrain> <layer> <out_prefix> <srs|nosrs> fid [fid ...] [resample ...]
"""
import sys, json
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib, System
from System.Xml import XmlDocument
rasmap, tname, layer, prefix, srs = sys.argv[1:6]
rest = sys.argv[6:]
fids = []
while rest and rest[0] != 'resample': fids.append(int(rest.pop(0)))
doc = XmlDocument(); doc.Load(rasmap)
RasMapperLib.SharedData.RasMapFilename = rasmap
if srs == 'srs':
    RasMapperLib.SharedData.SRSFilename = RasMapperLib.RASMapperCom.GetSRSFromRasmapDoc(doc, rasmap)
print('SRSFilename', RasMapperLib.SharedData.SRSFilename)
sel = next(e for e in doc.SelectNodes("/RASMapper/Terrains/Layer") if e.GetAttribute("Name") == tname)
tl = RasMapperLib.TerrainLayer(tname); tl.XMLLoad(sel)
gl = None
for m in tl.Modifications.AllModifiers():
    impl = getattr(m, "__implementation__", m)
    if impl.Name == layer: gl = impl
assert gl is not None
for fid in fids:
    tin = gl.ComputeTin(fid)
    pts = [[tin.get_X(i), tin.get_Y(i), tin.get_Z(i), tin.get_M(i)] for i in range(tin.Count)]
    tris = [[t.p0, t.p1, t.p2, int(t.EdgeType)] for t in tin.Triangles]
    json.dump({"layer": layer, "fid": fid, "points": pts, "triangles": tris}, open(f"{prefix}_f{fid}.json", "w"))
    print('fid', fid, 'points', len(pts), 'triangles', len(tris))
if rest:
    _, x, y, rows, cols, mnx, mxx, mny, mxy = rest
    rows, cols = int(rows), int(cols); x, y, mnx, mxx, mny, mxy = map(float, (x, y, mnx, mxx, mny, mxy))
    ras = RasMapperLib.RasterM(rows, cols, mxx, mnx, mxy, mny)
    ok, vals = tl.Resample(ras, None, True)
    c = int((x - mnx) // ras.CellSize); r = int((mxy - y) // ras.CellSize)
    print('Resample value', repr(float(vals[r * cols + c])))
