# Terrain qualification evidence

Audit baseline: public main `956068c5c7ebcd49ad248de2763e67e8e01230d1`.
Its expanded effective-terrain implementation accepts schema 2 modification
layers. Historical parked-branch or blanket “modifications/Add unimplemented”
notes are not current implementation status. Implementation is not qualification.
The method record still reports B-series mask residuals and A export-TIN value
residuals; repeated native exports demonstrate some variability, not an exemption
for every residual. No new native qualification was performed for this harness.

Run `python scripts/compare_terrain.py engine.tif ref1.tif ref2.tif
--provenance provenance.json --receipt new-receipt.json` (one shell line).
Stage requests through Commander for the current schema, execute the intended
engine build, and compare complete base and modified products separately.
The older `qualify_effective_terrain.py` staging path is schema 1 only; it does
not stage modification layers and cannot certify modified terrain.

Provenance must contain fixture, engine_revision, native_release, options,
source_order, layer_inventory and input_hashes. Supply complete ordered inventories,
input SHA256 hashes, build identity and export/request options; these are caller
attestations, not independently verified by the comparator. Use portable fixture
keys rather than private paths. Retain requests and native export receipts outside
Git. Receipt artifact hashes bind the compared TIFFs and harness source.

The comparator requires identical shape, transform, CRS, extent and nodata
metadata, single-band Float32 and an identified CRS. Raster masks and NaN validity
are combined. Valid samples compare uint32 patterns (including signed zero),
never subtraction. Invalid payload bits are irrelevant. References establish
stable pixels only where validity and valid bits agree across every repeat.
Variable pixels report engine matches to any observed native state separately.
Stable mask/bit errors, metadata errors, unreadable inputs and unobserved engine
states at variable pixels exit nonzero. A stable-only match is explicitly distinct
from exact equality. One reference cannot establish native repeatability.

Processing follows engine block windows, with at most 32 coordinate/bit diagnostic
samples. Residual cause attribution and diagnostic neighborhood exports still
require investigation; this harness does not guess source/TIN/order causes.
External TIFF mask sidecars should be retained with the fixtures; TIFF hashes
alone do not bind sidecars. Real-corpus, release/extent/concurrency matrices and
Windows/Linux installed-wheel qualification remain pending.

Synthetic checks: `python -m unittest discover -s scripts -p test_compare_terrain.py`.
