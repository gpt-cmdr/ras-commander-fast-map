import tempfile
import shutil
import json
import unittest
from pathlib import Path
from xml.sax.saxutils import escape
import numpy as np
import rasterio
from rasterio.transform import from_origin
from compare_terrain import compare, main, artifact, validate_provenance


class TerrainComparison(unittest.TestCase):
    def refs(self, path):
        other = path.with_name(path.stem + '_repeat.tif')
        shutil.copyfile(path, other)
        for suffix in ('.msk', '.aux.xml'):
            sidecar = Path(str(path) + suffix)
            if sidecar.exists():
                shutil.copyfile(sidecar, str(other) + suffix)
        return [path, other]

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
        r = compare(a, self.refs(b))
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
        d = self.raster('d', [1, 2])
        self.assertTrue(compare(d, [b,c])['accepted'])

    def test_nan_and_metadata(self):
        a = self.raster('a', [float('nan')], nodata=float('nan'))
        ref = self.raster('ref', [float('nan')], nodata=float('nan'))
        self.assertTrue(compare(a, self.refs(ref))['accepted'])
        b = self.raster('b', [float('nan')], nodata=float('nan'), crs='EPSG:4326')
        with self.assertRaises(ValueError):
            compare(a, self.refs(b))

    def test_equivalent_crs_encodings_and_different_units(self):
        epsg = rasterio.crs.CRS.from_epsg(2275)
        # Native Mapper exports the projected definition without an authority.
        unlabelled = epsg.to_wkt(version='WKT1_GDAL').rsplit(',AUTHORITY', 1)[0] + ']'
        ours = self.raster('authority', [1], crs=epsg)
        native = self.raster('definition', [1], crs=None)
        # GDAL versions can infer the missing authority when writing GeoKeys.
        # A PAM definition preserves the distinct WKT for this regression.
        native.with_suffix('.tif.aux.xml').write_text(
            f'<PAMDataset><SRS>{escape(unlabelled)}</SRS></PAMDataset>', encoding='utf-8')
        with rasterio.open(ours) as a, rasterio.open(native) as b:
            self.assertNotEqual(a.crs.to_wkt(), b.crs.to_wkt())
        self.assertTrue(compare(ours, self.refs(native))['accepted'])
        meters = self.raster('meters', [1], crs='EPSG:32137')
        with self.assertRaisesRegex(ValueError, 'CRS'):
            compare(meters, self.refs(native))

    def test_explicit_nan_masks_and_payloads(self):
        a = self.raster('a', [float('nan')], [255])
        b = self.raster('b', [float('nan')], [0])
        r = compare(a, self.refs(b))
        self.assertEqual(r['counts']['stable_mask_diff'], 1)
        self.assertFalse(r['accepted'])
        payload = np.array([0x7fc00001], dtype='uint32').view('float32')[0]
        c = self.raster('c', [payload], [255])
        self.assertEqual(compare(a, self.refs(c))['counts']['stable_bit_diff'], 1)

    def test_reference_count_and_identity(self):
        a = self.raster('a', [1])
        b = self.raster('b', [1])
        for refs in ([b], [b,b], [a,b], [b]*9):
            with self.assertRaises(ValueError):
                compare(a, refs)

    def test_provenance_and_sidecars(self):
        valid = dict(fixture='fixture', engine_revision='revision', native_release='7.0.1',
                     options={}, source_order=[], layer_inventory=[], input_hashes={'input': 'a'*64})
        validate_provenance(valid)
        for key in valid:
            with self.assertRaises(ValueError):
                validate_provenance(dict(valid, **{key: None}))
        # Force external masks independently of the installed GDAL default.
        with rasterio.Env(GDAL_TIFF_INTERNAL_MASK=False):
            a = self.raster('a', [1], [255])
        before = artifact(a)
        self.assertTrue(any(v['identity'].endswith('.msk') for v in before))
        with rasterio.Env(GDAL_TIFF_INTERNAL_MASK=False):
            with rasterio.open(a, 'r+') as dataset:
                dataset.write_mask(np.array([[0]], dtype='uint8'))
        self.assertNotEqual(before, artifact(a))

    def test_valid_infinity_bits(self):
        a = self.raster('a', [float('inf')], [255])
        b = self.raster('b', [float('inf')], [255])
        self.assertTrue(compare(a, self.refs(b))['accepted'])

    def test_fixed_windows_and_sample_limit(self):
        a = self.raster('a', [1]*600)
        b = self.raster('b', [2]*600)
        result = compare(a, self.refs(b))
        self.assertEqual(result['counts']['stable_bit_diff'], 600)
        self.assertEqual(len(result['samples']), 32)
        self.assertEqual(result['samples'][-1]['col'], 31)

    def test_error_receipt_exit(self):
        receipt = self.root / 'receipt.json'
        self.assertEqual(main(['missing', 'missing', '--provenance', 'missing', '--receipt', str(receipt)]), 1)
        self.assertIn('"accepted": false', receipt.read_text())

    def test_nonfinite_provenance_produces_valid_error_receipt(self):
        a = self.raster('a', [1])
        b = self.raster('b', [1])
        refs = self.refs(b)
        provenance = dict(fixture='fixture', engine_revision='revision', native_release='7.0.1',
                          options={'nested': [0]}, source_order=[], layer_inventory=[],
                          input_hashes={'input': 'a'*64})
        for index, token in enumerate(('NaN', 'Infinity', '-Infinity', '1e999')):
            with self.subTest(token=token):
                source = self.root / f'provenance{index}.json'
                source.write_text(json.dumps(provenance).replace('[0]', '[' + token + ']'))
                destination = self.root / f'receipt{index}.json'
                code = main([str(a), *map(str, refs), '--provenance', str(source),
                             '--receipt', str(destination)])
                result = json.loads(destination.read_text())
                self.assertEqual(code, 1)
                self.assertEqual(result['status'], 'error')
                self.assertFalse(result['accepted'])
                self.assertIn('error', result)

    def test_variable_only_failure_has_sample(self):
        a = self.raster('a', [3])
        b = self.raster('b', [1])
        c = self.raster('c', [2])
        result = compare(a, [b, c])
        self.assertFalse(result['accepted'])
        self.assertEqual(result['counts']['variable_matches_none'], 1)
        self.assertEqual(len(result['samples']), 1)
        self.assertEqual(result['samples'][0]['col'], 0)


if __name__ == '__main__':
    unittest.main()
