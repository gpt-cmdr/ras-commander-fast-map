"""Strict, blockwise Float32 terrain comparison; see docs/terrain-qualification.md."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import re
from pathlib import Path

import numpy as np
import rasterio
from rasterio.windows import Window

MAX_REFERENCES = 8
WINDOW_SIZE = 256
SAMPLE_LIMIT = 32


def validate_provenance(value):
    # Also catches overflowed JSON numbers (e.g. 1e999), which parse_constant
    # does not see, and nested nonfinite values in otherwise valid options.
    json.dumps(value, allow_nan=False)
    if not isinstance(value, dict):
        raise ValueError('provenance must be an object')
    for key in ('fixture', 'engine_revision', 'native_release'):
        if not isinstance(value.get(key), str) or not value[key].strip():
            raise ValueError('nonempty provenance string required: ' + key)
    if not isinstance(value.get('options'), dict):
        raise ValueError('options must be an object')
    for key in ('source_order', 'layer_inventory'):
        if not isinstance(value.get(key), list):
            raise ValueError(key + ' must be an ordered list')
        if any(not isinstance(v, str) or not v.strip() for v in value[key]):
            raise ValueError(key + ' entries must be nonempty portable identity strings')
    hashes = value.get('input_hashes')
    if not isinstance(hashes, dict) or not hashes:
        raise ValueError('input_hashes must be a nonempty identity-to-SHA256 object')
    for key, sha in hashes.items():
        if not isinstance(key, str) or not key.strip() or not isinstance(sha, str) or not re.fullmatch(r'[0-9a-fA-F]{64}', sha):
            raise ValueError('invalid input SHA256 entry')


def artifact(path):
    # GDAL reports the files participating in this dataset, including .msk and
    # .aux.xml. Reject nonlocal dependencies instead of incompletely binding them.
    root = Path(path).resolve().parent
    with rasterio.open(path) as dataset:
        files = dataset.files
        if not files:
            raise ValueError('dataset has no local participating files')
        result = []
        for name in files:
            file = Path(name).resolve()
            if not file.is_file() or file.parent != root:
                raise ValueError('dataset dependency must be a local sibling file')
            result.append(dict(identity=file.name, sha256=digest(file)))
        return sorted(result, key=lambda item: item['identity'])


def digest(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def metadata(d):
    return dict(shape=[d.height, d.width], transform=list(d.transform),
                crs=d.crs.to_wkt() if d.crs else None, bounds=list(d.bounds),
                nodata=None if d.nodata is None else float(d.nodata).hex(),
                count=d.count, dtypes=list(d.dtypes))


def append_samples(samples, selected, raster, window, masks, bits):
    # The window and the retained output both have fixed bounds.
    for r, c in np.argwhere(selected)[:SAMPLE_LIMIT-len(samples)]:
        row, col = int(r + window.row_off), int(c + window.col_off)
        x, y = raster.xy(row, col)
        samples.append(dict(row=row, col=col, x=x, y=y,
                            valid=[bool(m[r,c]) for m in masks],
                            bits=[int(b[r,c]) for b in bits]))


def compare(ours, references, *, absolute_tolerance=None, accept_within_tolerance=False):
    if accept_within_tolerance and absolute_tolerance is None:
        raise ValueError('tolerance acceptance requires an absolute tolerance')
    if absolute_tolerance is not None and (
        not np.isfinite(absolute_tolerance) or absolute_tolerance < 0
    ):
        raise ValueError('absolute tolerance must be finite and nonnegative')
    if not 2 <= len(references) <= MAX_REFERENCES:
        raise ValueError('qualification requires 2 through 8 reference exports')
    identities = [Path(p).resolve() for p in [ours, *references]]
    if len(set(identities)) != len(identities):
        raise ValueError('engine and reference paths must be distinct')
    for i, path in enumerate(identities):
        if any(path.samefile(other) for other in identities[:i]):
            raise ValueError('engine and reference files must be distinct')
    counts = dict(stable_pixels=0, variable_pixels=0, stable_mask_diff=0,
                  stable_bit_diff=0, variable_matches_any=0, variable_matches_none=0)
    samples = []
    numerical = None
    if absolute_tolerance is not None:
        tolerance_samples = dict(mask_mismatch=[], value_mismatch=[], native_spread=[],
                                 native_span_at_twice_tolerance=[])
        numerical = dict(tolerance=float(absolute_tolerance), stable_common_valid_pixels=0,
                         stable_above_tolerance=0, stable_max_abs_error=None,
                         native_common_valid_pixels=0, native_spread_above_twice_tolerance=0,
                         native_spread_equal_twice_tolerance=0,
                         native_max_spread=None, candidate_mask_mismatch=0,
                         candidate_value_mismatch=0, candidate_value_mismatch_outside_native_conflict=0,
                         candidate_max_abs_error=None)
    with ExitStack() as stack:
        ds = [stack.enter_context(rasterio.open(p)) for p in [ours, *references]]
        metas = [metadata(d) for d in ds]
        if any(d.count != 1 or d.dtypes != ('float32',) or d.crs is None for d in ds):
            raise ValueError('single-band Float32 with CRS required')
        fields = metas[0].keys() - {'crs'}
        if any(ds[i].crs != ds[0].crs or any(m[key] != metas[0][key] for key in fields)
               for i, m in enumerate(metas[1:], start=1)):
            raise ValueError('shape/transform/CRS/extent/nodata metadata mismatch')
        windows = (Window(col, row, min(WINDOW_SIZE, ds[0].width-col),
                          min(WINDOW_SIZE, ds[0].height-row))
                   for row in range(0, ds[0].height, WINDOW_SIZE)
                   for col in range(0, ds[0].width, WINDOW_SIZE))
        for window in windows:
            arrays = [d.read(1, window=window) for d in ds]
            masks = [d.read_masks(1, window=window) != 0 for d in ds]
            bits = [a.view(np.uint32) for a in arrays]
            def equal(i, j):
                return (masks[i] == masks[j]) & (~masks[i] | (bits[i] == bits[j]))
            stable = np.ones(arrays[0].shape, dtype=bool)
            for i in range(2, len(ds)):
                stable &= equal(1, i)
            mask_diff = stable & (masks[0] != masks[1])
            bit_diff = stable & masks[0] & masks[1] & (bits[0] != bits[1])
            matches = np.zeros_like(stable)
            for i in range(1, len(ds)):
                matches |= equal(0, i)
            for key, value in [('stable_pixels', stable), ('variable_pixels', ~stable),
                               ('stable_mask_diff', mask_diff), ('stable_bit_diff', bit_diff),
                               ('variable_matches_any', ~stable & matches),
                               ('variable_matches_none', ~stable & ~matches)]:
                counts[key] += int(value.sum())
            if numerical is not None:
                violations = accumulate_residuals(numerical, arrays, masks, bits, stable)
                for selected, retained in zip(violations, tolerance_samples.values()):
                    if len(retained) < SAMPLE_LIMIT:
                        append_samples(retained, selected, ds[0], window, masks, bits)
            if len(samples) < SAMPLE_LIMIT:
                append_samples(samples, mask_diff | bit_diff | (~stable & ~matches),
                               ds[0], window, masks, bits)
    failed = counts['stable_mask_diff'] or counts['stable_bit_diff'] or counts['variable_matches_none']
    result = dict(status='mismatching' if failed else 'exact' if not counts['variable_pixels'] else 'stable_match_native_variable',
                  accepted=not (failed or counts['variable_pixels']),
                  acceptance_policy='exact_every_reference',
                  metadata=metas[0], counts=counts, samples=samples)
    if numerical is not None:
        result['absolute_residuals'] = numerical
        result['absolute_samples'] = tolerance_samples
    if accept_within_tolerance:
        result['strict_status'] = result['status']
        passed = not (numerical['candidate_mask_mismatch'] or numerical['candidate_value_mismatch'])
        result['accepted'] = passed
        result['acceptance_policy'] = 'absolute_tolerance_every_reference'
        result['status'] = ('exact' if passed and not counts['variable_pixels'] and not failed
                            else 'within_absolute_tolerance' if passed else 'mismatching')
    return result


def accumulate_residuals(summary, arrays, masks, bits, stable):
    # Subtract in Float64. Masks marked valid can still contain nonfinite
    # payloads, which are covered by the strict bit comparison.
    native_finite = np.ones_like(stable)
    candidate_finite = np.isfinite(arrays[0])
    mask_mismatch = np.zeros_like(stable)
    value_mismatch = np.zeros_like(stable)
    for raster, mask, raw in zip(arrays[1:], masks[1:], bits[1:]):
        finite = np.isfinite(raster)
        native_finite &= mask & finite
        mask_mismatch |= masks[0] != mask
        both_valid = masks[0] & mask
        both_finite = both_valid & finite & candidate_finite
        value_mismatch |= both_valid & ~both_finite & (bits[0] != raw)
        if both_finite.any():
            error = np.abs(arrays[0][both_finite].astype(np.float64) - raster[both_finite])
            value_mismatch[both_finite] |= error > summary['tolerance']
            summary['candidate_max_abs_error'] = max(
                summary['candidate_max_abs_error'] or 0.0, float(error.max()))
    summary['candidate_mask_mismatch'] += int(mask_mismatch.sum())
    summary['candidate_value_mismatch'] += int(value_mismatch.sum())
    common = stable & native_finite & masks[0] & candidate_finite
    if common.any():
        error = np.abs(arrays[0][common].astype(np.float64) - arrays[1][common])
        summary['stable_common_valid_pixels'] += error.size
        summary['stable_above_tolerance'] += int(np.count_nonzero(error > summary['tolerance']))
        summary['stable_max_abs_error'] = max(summary['stable_max_abs_error'] or 0.0, float(error.max()))
    incompatible = np.zeros_like(stable)
    at_limit = np.zeros_like(stable)
    if native_finite.any():
        lo = hi = arrays[1][native_finite]
        for raster in arrays[2:]:
            values = raster[native_finite]
            lo = np.minimum(lo, values)
            hi = np.maximum(hi, values)
        spread = hi.astype(np.float64) - lo
        summary['native_common_valid_pixels'] += spread.size
        over_limit = spread * 0.5 > summary['tolerance']
        incompatible[native_finite] = over_limit
        # A positive span exactly twice the tolerance admits only its midpoint
        # in real arithmetic. Report it separately from infeasible conflicts.
        at_limit[native_finite] = (spread > 0) & (spread * 0.5 == summary['tolerance'])
        summary['native_spread_above_twice_tolerance'] += int(np.count_nonzero(over_limit))
        summary['native_spread_equal_twice_tolerance'] += int(at_limit.sum())
        summary['native_max_spread'] = max(summary['native_max_spread'] or 0.0, float(spread.max()))
    summary['candidate_value_mismatch_outside_native_conflict'] += int((value_mismatch & ~incompatible).sum())
    return mask_mismatch, value_mismatch, incompatible, at_limit


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('ours', type=Path)
    p.add_argument('references', nargs='+', type=Path)
    p.add_argument('--provenance', required=True, type=Path)
    p.add_argument('--receipt', required=True, type=Path)
    p.add_argument('--absolute-tolerance', type=float,
                   help='measure residuals and repeat spread in raster elevation units')
    p.add_argument('--accept-within-tolerance', action='store_true',
                   help='require exact masks and tolerance compliance against every reference')
    args = p.parse_args(argv)
    receipt = dict(schema='fast-map-terrain-qualification/1', status='error', accepted=False)
    try:
        def reject_constant(value):
            raise ValueError('nonfinite JSON constant: ' + value)

        provenance = json.loads(args.provenance.read_text(), parse_constant=reject_constant)
        validate_provenance(provenance)
        receipt['provenance'] = provenance
        receipt['artifacts'] = [dict(role='engine' if i == 0 else 'reference', files=artifact(path))
                                for i, path in enumerate([args.ours, *args.references])]
        receipt['harness_sha256'] = digest(__file__)
        receipt.update(compare(args.ours, args.references, absolute_tolerance=args.absolute_tolerance,
                               accept_within_tolerance=args.accept_within_tolerance))
        payload = json.dumps(receipt, indent=2, allow_nan=False) + '\n'
    except Exception as e:
        # Do not carry a successful comparison or unserializable metadata into
        # the error receipt. Serialize fully before creating the destination.
        receipt = dict(schema='fast-map-terrain-qualification/1', status='error',
                       accepted=False, error=type(e).__name__ + ': ' + str(e))
        payload = json.dumps(receipt, indent=2, allow_nan=False) + '\n'
    with args.receipt.open('x', encoding='utf-8') as f:
        f.write(payload)
    return 0 if receipt['accepted'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
