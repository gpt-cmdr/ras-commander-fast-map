"""Round 6 diagnostic oracle (read-only, in memory): TerrainLayer.Resample on an arbitrary RasterM.
Calls: load_clr; TerrainLayer(name, hdf, False); Modifications.LoadModificationsFromHDF5();
RasterM(rows, cols, maxX, minX, maxY, minY); TerrainLayer.Resample(raster, ref values, True).
usage: native_raster.py <hdf> <rows> <cols> <minx> <maxx> <miny> <maxy> <x> <y>
"""
import sys
from ras_commander.dotnet.clr_bootstrap import find_hecras_install, load_clr
load_clr(find_hecras_install("7.0.1"))
import RasMapperLib
hdf = sys.argv[1]; rows, cols = int(sys.argv[2]), int(sys.argv[3]); mnx, mxx, mny, mxy, x, y = map(float, sys.argv[4:10])
tl = RasMapperLib.TerrainLayer("t", hdf, False); tl.Modifications.LoadModificationsFromHDF5()
ras = RasMapperLib.RasterM(rows, cols, mxx, mnx, mxy, mny)
ok, vals = tl.Resample(ras, None, True)
cs = ras.CellSize; c = int((x - mnx) // cs); r = int((mxy - y) // cs)
if not (0 <= r < rows and 0 <= c < cols):
    sys.exit(f'location ({x}, {y}) is outside the {rows} x {cols} raster (pixel {r}, {c})')
print('cellsize', repr(cs), 'pixel', r, c, 'value', repr(float(vals[r * cols + c])))
