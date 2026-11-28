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

Provenance must contain nonempty strings fixture, engine_revision, native_release,
an options object, ordered string lists source_order and layer_inventory, and a
nonempty input_hashes object mapping portable identities to 64-digit SHA256 hashes.
Empty inventories are permitted for cases where they are appropriate. Supply complete ordered inventories,
input SHA256 hashes, build identity and export/request options; these are caller
attestations, not independently verified by the comparator. Use portable fixture
keys rather than private paths. Retain requests and native export receipts outside
Git. Receipt artifact hashes bind every local sibling file reported by GDAL for
each dataset (including external masks and auxiliary metadata) and harness source.
Nonlocal dataset dependencies are refused. Inputs must remain immutable during
hashing and comparison. Record per-export run identities and options in provenance;
these attestations do not prove independent native execution.
Nonfinite JSON constants and overflowing numbers are rejected, including nested
options. Receipts are completely serialized before their destination is opened;
serialization failures produce an error receipt with `accepted=false`.

The comparator requires identical shape, transform, CRS, extent and nodata
metadata, single-band Float32 and an identified CRS. GDAL raster masks determine
validity, including explicit masks that mark NaNs valid. Valid samples compare
uint32 patterns (including signed zero, infinities and NaN payloads),
never subtraction. Invalid payload bits are irrelevant. References establish
stable pixels only where validity and valid bits agree across every repeat.
Variable pixels report engine matches to any observed native state separately.
Stable mask/bit errors, metadata errors, unreadable inputs and unobserved engine
states at variable pixels exit nonzero. A stable-only match is explicitly distinct
from exact equality. Qualification requires two through eight distinct reference
files, distinct from the engine file. Repeated paths and hard links are refused;
identical content hashes are permitted for independently produced exact exports.

Comparison uses fixed windows of at most 256 x 256 pixels and at most nine
resident dataset arrays, with at most 32 coordinate/bit diagnostic samples.
Samples include unobserved engine states at native-variable pixels.
NumPy temporary allocation is bounded independently of TIFF block dimensions;
GDAL decoder blocks and caches are additional overhead, not a hard RSS guarantee.
Residual cause attribution and diagnostic neighborhood exports still
require investigation; this harness does not guess source/TIN/order causes.
External TIFF mask sidecars must be retained with the fixtures. Real-corpus, release/extent/concurrency matrices and
Windows/Linux installed-wheel qualification remain pending.

Synthetic checks: `python -m unittest discover -s scripts -p test_compare_terrain.py`.
