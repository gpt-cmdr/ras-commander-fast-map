import tempfile
import unittest
from pathlib import Path
import numpy as np
import rasterio
from rasterio.transform import from_origin
from compare_terrain import compare, main


class TerrainComparison(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def raster(self, name, values, mask=None, **kwargs):
        path = self.root / (name + '.tif')
        profile = dict(driver='GTiff', width=len(values), height=1, count=1,
                       dtype='float32', crs='EPSG:26915', transform=from_origin(0, 1, 1, 1), nodata=-9999)
        profile.update(kwargs)
        with rasterio.open(path, 'w', **profile) as d:
            d.write(np.array([values], dtype='float32'), 1)
            if mask is not None:
                d.write_mask(np.array([mask], dtype='uint8'))
        return path

    def test_bits_and_masks(self):
        a = self.raster('a', [0, 1, 2])
        b = self.raster('b', [-0., np.nextafter(np.float32(1), np.float32(2)), 2], [255,255,0])
        r = compare(a, [b])
        self.assertEqual(r['counts']['stable_bit_diff'], 2)
        self.assertEqual(r['counts']['stable_mask_diff'], 1)
        self.assertFalse(r['accepted'])

    def test_variability_cannot_hide_stable_error(self):
        a = self.raster('a', [1, 9])
        b = self.raster('b', [1, 2])
        c = self.raster('c', [3, 2])
        r = compare(a, [b,c])
        self.assertEqual(r['counts']['variable_pixels'], 1)
        self.assertEqual(r['counts']['stable_bit_diff'], 1)
        self.assertFalse(r['accepted'])
        self.assertTrue(compare(b, [b,c])['accepted'])

    def test_nan_and_metadata(self):
        a = self.raster('a', [float('nan')], nodata=float('nan'))
        self.assertTrue(compare(a, [a])['accepted'])
        b = self.raster('b', [float('nan')], nodata=float('nan'), crs='EPSG:4326')
        with self.assertRaises(ValueError):
            compare(a, [b])

    def test_error_receipt_exit(self):
        receipt = self.root / 'receipt.json'
        self.assertEqual(main(['missing', 'missing', '--provenance', 'missing', '--receipt', str(receipt)]), 1)
        self.assertIn('"accepted": false', receipt.read_text())


if __name__ == '__main__':
    unittest.main()
