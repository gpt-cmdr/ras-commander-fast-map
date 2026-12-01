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
        diagnostic = compare(d, [b, c])
        self.assertEqual(diagnostic['status'], 'stable_match_native_variable')
        self.assertEqual(diagnostic['counts']['variable_matches_any'], 1)
        self.assertFalse(diagnostic['accepted'])

    def test_variable_native_mask_cannot_pass(self):
        candidate = self.raster('candidate', [1.0])
        valid = self.raster('valid', [1.0])
        masked = self.raster('masked', [1.0], [0])
        result = compare(candidate, [valid, masked])
        self.assertEqual(result['status'], 'stable_match_native_variable')
        self.assertEqual(result['acceptance_policy'], 'exact_every_reference')
        self.assertFalse(result['accepted'])

    def test_absolute_tolerance_measures_without_changing_strict_result(self):
        a = self.raster('a', [1.03125, 2.0625, 3.0, 1.0, -9999.0])
        b = self.raster('b', [1.0, 2.0, 3.0, 1.0, 1.0])
        c = self.raster('c', [1.0, 2.0, 3.09375, 1.0625, 1.0])
        r = compare(a, [b, c], absolute_tolerance=1/32)
        self.assertFalse(r['accepted'])
        self.assertEqual(r['absolute_residuals'], {
            'tolerance': 1/32, 'stable_common_valid_pixels': 2,
            'stable_above_tolerance': 1, 'stable_max_abs_error': 1/16,
            'native_common_valid_pixels': 5,
            'native_spread_above_twice_tolerance': 1, 'native_spread_equal_twice_tolerance': 1,
            'native_max_spread': 3/32,
            'candidate_mask_mismatch': 1, 'candidate_value_mismatch': 3,
            'candidate_value_mismatch_outside_native_conflict': 2,
            'candidate_max_abs_error': 3/32,
        })
        witnesses = r['absolute_samples']
        self.assertEqual([s['col'] for s in witnesses['mask_mismatch']], [4])
        self.assertEqual([s['col'] for s in witnesses['value_mismatch']], [1, 2, 3])
        self.assertEqual([s['col'] for s in witnesses['native_spread']], [2])
        self.assertEqual([s['col'] for s in witnesses['native_span_at_twice_tolerance']], [3])
        self.assertEqual(witnesses['mask_mismatch'][0]['valid'], [False, True, True])
        self.assertEqual([s['col'] for s in r['samples']], [0, 1, 4])
        exact = self.raster('exact', [1.03125, 2.0, 3.0, 1.0, 1.0])
        within = compare(exact, [b, c], absolute_tolerance=1/32)
        self.assertFalse(within['accepted'])
        self.assertEqual(within['absolute_residuals']['stable_above_tolerance'], 0)

    def test_tolerance_acceptance_requires_every_native_reference(self):
        a = self.raster('a', [10.03125, 20.03125])
        b = self.raster('b', [10.0, 20.0625])
        c = self.raster('c', [10.0625, 20.0])
        opts = dict(absolute_tolerance=1/32, accept_within_tolerance=True)
        result = compare(a, [b, c], **opts)
        self.assertEqual(result['status'], 'within_absolute_tolerance')
        self.assertEqual(result['strict_status'], 'mismatching')
        self.assertTrue(result['accepted'])
        # One passing repeat cannot hide an out-of-tolerance value in another.
        bad = self.raster('beyond', [10.09375, 20.0])
        self.assertFalse(compare(a, [b, bad], **opts)['accepted'])
        masked = self.raster('masked', [10.0625, 20.0], [0, 255])
        self.assertFalse(compare(a, [b, masked], **opts)['accepted'])
        with self.assertRaisesRegex(ValueError, 'requires an absolute tolerance'):
            compare(a, [b, c], accept_within_tolerance=True)

    def test_exact_canonical_endpoint_can_fail_every_repeat_tolerance(self):
        canonical = self.raster('canonical', [816.90625])
        historical = self.raster('historical', [816.84375])
        endpoint = self.raster('endpoint', [816.90625])
        midpoint = self.raster('midpoint', [816.875])
        self.assertTrue(compare(endpoint, self.refs(canonical))['accepted'])
        options = dict(absolute_tolerance=1/32, accept_within_tolerance=True)
        endpoint_result = compare(endpoint, [canonical, historical], **options)
        self.assertFalse(endpoint_result['accepted'])
        self.assertEqual(endpoint_result['absolute_residuals']['native_spread_above_twice_tolerance'], 0)
        self.assertEqual(endpoint_result['absolute_residuals']['native_spread_equal_twice_tolerance'], 1)
        self.assertEqual(endpoint_result['absolute_residuals']['candidate_value_mismatch_outside_native_conflict'], 1)
        self.assertTrue(compare(midpoint, [canonical, historical], **options)['accepted'])
        self.assertFalse(compare(midpoint, self.refs(canonical))['accepted'])

    def test_cli_accuracy_receipt_has_both_results(self):
        candidate = self.raster('candidate', [8.03125])
        reference = self.raster('reference', [8.0])
        provenance = self.root / 'provenance.json'
        provenance.write_text(json.dumps(dict(
            fixture='fixture', engine_revision='revision', native_release='7.0.1',
            options={}, source_order=[], layer_inventory=[], input_hashes={'input': 'a'*64},
        )))
        receipt = self.root / 'receipt.json'
        cmd = [str(candidate), *map(str, self.refs(reference)), '--provenance', str(provenance),
               '--receipt', str(receipt), '--absolute-tolerance', '0.03125',
               '--accept-within-tolerance']
        self.assertEqual(main(cmd), 0)
        output = json.loads(receipt.read_text())
        self.assertEqual(output['status'], 'within_absolute_tolerance')
        self.assertEqual(output['acceptance_policy'], 'absolute_tolerance_every_reference')
        self.assertEqual(output['strict_status'], 'mismatching')
        self.assertEqual(output['absolute_residuals']['candidate_max_abs_error'], 1/32)

    def test_absolute_tolerance_excludes_nonfinite_values(self):
        a = self.raster('a', [float('inf')], [255])
        b = self.raster('b', [float('inf')], [255])
        refs = self.refs(b)
        result = compare(a, refs, absolute_tolerance=1/32)
        self.assertTrue(result['accepted'])
        self.assertIsNone(result['absolute_residuals']['stable_max_abs_error'])
        self.assertIsNone(result['absolute_residuals']['native_max_spread'])
        for tolerance in (-1, float('nan'), float('inf')):
            with self.assertRaisesRegex(ValueError, 'tolerance'):
                compare(a, refs, absolute_tolerance=tolerance)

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
