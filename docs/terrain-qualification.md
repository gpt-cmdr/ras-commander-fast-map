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

The comparator requires identical shape, transform, extent and nodata metadata,
single-band Float32, and equivalent identified CRSs as determined by Rasterio.
Equivalent GeoTIFF encodings may differ in authority labels and WKT text.
GDAL raster masks determine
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

## Replacement synthetic corpus, 2026-11-28

The replacement fixtures use NAD83 / Texas North (EPSG:2275) and synthetic
English-unit elevations. Full-extent, factor-1 exports were run twice per
case under HEC-RAS 6.6 and 7.0.1. Each of the 18 case/release pairs agreed
on its entire valid/nodata mask and all valid Float32 bits. The generated
fixtures, native export receipts, intermediate profiles and input hashes
are retained externally.

Commander `4baa6268dbde47d4ca560ce1b434b5baf5f84446` and the Windows x64
Fast-Map 0.22.0 wheel built from `ec3ed31e8c474c4884d9b712a85cb8c2947ed6d8`
ran the supported requests at one and four workers. The table records
stable valid-cell bit differences for each worker count. All successful
requests matched the native masks.

| Fixture and modification | 6.6 | 7.0.1 |
| --- | ---: | ---: |
| Single source ramp, base and constant boundary with interior control | 0 | 0 |
| Single source ramp, stored boundary profile | Refused | 0 |
| Single source nonseparable surface, base | 0 | 0 |
| Mixed 4/8-ft sources with stored stitch TIN and a nodata gap, base | 22 | 0 |
| Mixed sources, constant boundary with interior control | 6 | 4 |
| Any fixture, terrain-sampled boundary | Refused | Refused |

The native 6.6 ramp export ignores the supplied stored boundary profile and
matches the terrain-sampled boundary case. Native 7.0.1 uses the stored profile
when present. Supplying the captured 6.6 terrain-sampled profile to the 7.0.1
stored-profile path yielded a native raster identical to both 6.6 references.
Fast-Map matched that injected-profile case at one and four workers. This
isolates the missing sampler from polygon rasterization for that fixture.

The original A–E and B1–B4 corpus remains unavailable. These synthetic
results do not qualify all terrain modification forms or the Linux wheel.

### Experimental Rust boundary sampling

The qualification branch accepts `"sample_terrain_boundaries": true` on a
schema-2 export request. Existing requests keep their original refusals.
The installed baseline Commander reader also retains those refusals.
The experimental engine tests use direct schema-2 requests with the
Commander-staged source masks, stitch arrays and modification geometry.

On the two single-source fixtures, the optimized Windows x64 build matched
both full native repeats for HEC-RAS 6.6 and 7.0.1 at one and four workers.
It also matched the release precedence case with a supplied stored profile.
The mixed-source fixture, with original and raised stitch elevations, had
identical masks and six value differences against HEC-RAS 6.6 and four
against 7.0.1. All those cells lie outside the polygon in one base export-TIN
seam column. The sampled path preserves the 161 cells filled by the native
polygon in and around the nodata gap.

The sampled and constant polygons were tested in both layer orders under
HEC-RAS 7.0.1. Both orders matched the native repeats bit for bit at one
and four workers. Swapping priority affects exactly 298 overlapping cells.
The sampled polygon uses base terrain even where the earlier constant
polygon crosses its boundary.

### One-step export TIN seam tolerance

Export requests use `center-two-step-cocircular-diagonals/1` by default.
Set `"center_export_tin_ties": false` to reproduce the previous export
ordering rule. Stored-map requests omit this setting. The rule evaluates both diagonals
of convex, exactly cocircular pairs of live gap-fill triangles where the
shared edge is unconstrained and the alternate diagonal fits the existing
gap limit. A valid cell gets the midpoint if the rounded candidate
elevations span exactly two 1/32-ft steps. Other spreads and nodata cells
keep their original values. This is an elevation tolerance rule with a
measured scope.

On the mixed-source 4/8-ft EPSG:2275 fixture, the default reduced maximum
absolute error from 0.0625 ft to 0.03125 ft with identical complete masks.
The result held for HEC-RAS 6.6 and 7.0.1, full extent at factor 1, on base,
polygon-modified and raised-stitch variants. One and four workers produced
identical TIFFs. The rule acts on base terrain before modifications.
This fixture does not establish a tolerance for arbitrary modification
combinations, geometries or real terrains.

### Follow-up coverage

The Commander adapter can stage sampled boundaries explicitly when the
engine advertises that field. HEC-RAS 7.0.1 comparisons used real source
terrains in EPSG:2278, at factor 1:

- A 1,217 × 1,840 crop with all six original modification layers matched
  both native repeats for the full mask and all 2,239,280 valid Float32 values.
- Three geometry-enclosing crops with all 13 original layers matched both
  native repeats for their full base and modified masks and all 30,220,846
  valid modified Float32 values. This includes 10,525 edited values and
  66 cells made valid by the modifications.
- A 372 × 298 crop of a test copy retained the real polygon and 34 controls
  after removing three perimeter controls to exercise terrain sampling.
  Both native repeats matched the full mask and all 110,856 valid values.

On a full 11,261 × 11,430 single-layer export, preserving binary64 grid
coordinates in the Commander native export helper gave identical transforms,
full masks and all 112,736,627 valid Float32 values with the default Fast-Map
grid. The earlier native helper rounded the north origin down by one binary64
step, shifting source-block ownership and producing 13,586 mask differences.

Writer-authored single-ring shape-Z polygons with boundary generation
disabled matched all 56 comparisons on an EPSG:2275 synthetic fixture.
The matrix covered HEC-RAS 6.6 and 7.0.1, one and four workers, two native
exports, all four elevation modes, an interior mass point, and missing
or conflicting stored profiles.

For a long shape-Z rectangle, a 400,000.02-ft perimeter rounded to
400,000.03125 ft in the Float32 profile. HEC-RAS 6.6 and 7.0.1 both rejected
the export with a profile-length error. Fast-Map retains that refusal.

Coarse exports can use different registered overview levels for different
sources. Native perturbation tests at factors 2, 4 and 8 showed that the
base export follows the selected overview while the sampled polygon follows
the original terrain. In the mixed-source EPSG:2275 fixture, the 1× crops had
identical masks and stayed within 1/32 ft. Factors 2 and 8 matched exactly.
At factor 4, a full base export had up to six cells at 3/32 ft from both
native repeats. In a separate modified crop, the two native repeats at
7.0.1 differed by 3/32 ft at one cell. That spread exceeds the sum of the
1/32-ft tolerances for the two comparisons.

The experimental schema-2 `sources[0].base_overview` field supplies the
materialized overview TIFF and matching ownership mask for a full single-source
export. Terrain-sampled polygon boundaries still use the original source.
Commander validates the registered overview and aligned grid before calling
the engine. Two synthetic EPSG:2275 single-source fixtures exercised both
sampling paths. All 24 Commander builds at factors 2, 4 and 8, with one and
four workers on HEC-RAS 6.6 and 7.0.1, matched both native repeats bit for bit
on the complete mask and valid values. The test fixtures used a registered
level-1 overview. A separate EPSG:2275 single-source base fixture used
0.1-ft TIFF cells at an origin of (1,000,000, 1,000,000). The output used the
extent-derived cell size and matched the affine transform, mask and every
valid Float32 value in all 24 comparisons at factors 2, 4 and 8 against
two repeats each of HEC-RAS 6.6 and 7.0.1. Coarse mixed sources and coarse
crops are outside this experimental option.
