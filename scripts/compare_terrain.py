"""Strict, blockwise Float32 terrain comparison; see docs/terrain-qualification.md."""
import argparse
from contextlib import ExitStack
import hashlib
import json
from pathlib import Path

import numpy as np
import rasterio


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


def compare(ours, references):
    if not references:
        raise ValueError('at least one reference required')
    counts = dict(stable_pixels=0, variable_pixels=0, stable_mask_diff=0,
                  stable_bit_diff=0, variable_matches_any=0, variable_matches_none=0)
    samples = []
    with ExitStack() as stack:
        ds = [stack.enter_context(rasterio.open(p)) for p in [ours, *references]]
        metas = [metadata(d) for d in ds]
        if any(d.count != 1 or d.dtypes != ('float32',) or d.crs is None for d in ds):
            raise ValueError('single-band Float32 with CRS required')
        if any(m != metas[0] for m in metas[1:]):
            raise ValueError('shape/transform/CRS/extent/nodata metadata mismatch')
        for _, window in ds[0].block_windows(1):
            arrays = [d.read(1, window=window) for d in ds]
            masks = [(d.read_masks(1, window=window) != 0) & ~np.isnan(a)
                     for d, a in zip(ds, arrays)]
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
            for r, c in np.argwhere(mask_diff | bit_diff)[:max(0, 32-len(samples))]:
                row, col = int(r + window.row_off), int(c + window.col_off)
                x, y = ds[0].xy(row, col)
                samples.append(dict(row=row, col=col, x=x, y=y,
                                    valid=[bool(m[r,c]) for m in masks],
                                    bits=[int(b[r,c]) for b in bits]))
    failed = counts['stable_mask_diff'] or counts['stable_bit_diff'] or counts['variable_matches_none']
    return dict(status='mismatching' if failed else 'exact' if not counts['variable_pixels'] else 'stable_match_native_variable',
                accepted=not bool(failed), metadata=metas[0], counts=counts, samples=samples)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('ours', type=Path)
    p.add_argument('references', nargs='+', type=Path)
    p.add_argument('--provenance', required=True, type=Path)
    p.add_argument('--receipt', required=True, type=Path)
    args = p.parse_args(argv)
    receipt = dict(schema='fast-map-terrain-qualification/1', status='error', accepted=False)
    try:
        provenance = json.loads(args.provenance.read_text())
        for key in ('fixture', 'engine_revision', 'native_release', 'options', 'source_order', 'layer_inventory', 'input_hashes'):
            if key not in provenance:
                raise ValueError('missing provenance: ' + key)
        receipt['provenance'] = provenance
        receipt['artifacts'] = [dict(role='engine' if i == 0 else 'reference', sha256=digest(path))
                                for i, path in enumerate([args.ours, *args.references])]
        receipt['harness_sha256'] = digest(__file__)
        receipt.update(compare(args.ours, args.references))
    except Exception as e:
        receipt['error'] = type(e).__name__ + ': ' + str(e)
    with args.receipt.open('x', encoding='utf-8') as f:
        json.dump(receipt, f, indent=2, allow_nan=False)
        f.write('\n')
    return 0 if receipt['accepted'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
