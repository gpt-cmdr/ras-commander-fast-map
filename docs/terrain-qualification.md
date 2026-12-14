# Terrain qualification evidence

## Implemented terrain modifications

The candidate Fast-Map and Commander worktrees reproduce the terrain
modification forms below through the schema-2 effective-terrain export.
The 1/32-ft full-parity release gate remains open.

| RAS Mapper form | Supported scope |
| --- | --- |
| High Ground and Channel | Single-part `Type=Levee` lines with subtype `Levee` or `Channel`. Admitted forms include stored profiles, unnamed control-point profiles, short profiles and sampled endpoints for eligible single-source exports, and finite-template named systems with eligible controls in 7.0.1 and the narrower 6.6 and explicit 6.7 Beta 4/5 forms below. |
| Polygon | Constant elevations include pixel centers exactly on the edge and admit one strictly nested ring for eligible SetValue exports. Other admitted forms include stored perimeter profiles, perimeter controls, interior controls, and writer-style XYZ rings with generated boundaries off. Terrain-sampled boundaries require an explicit export opt-in. |
| Circle and rotated ellipse | Single shape with finite center, positive radii and a finite rotation. Supports replace, raise, and lower. |
| Rectangle, triangle and pier | Native affine shape tables with finite geometry, tested rotations, and replace, raise or lower. Piers support a rectangular body and optional elliptical or triangular noses. Capped piers require a full, single-source, factor-1 export on a 2-, 4-, or 8-ft grid in projected US survey feet, using HEC-RAS 6.6 or 7.0.1. |
| Tree | Rectangular trunk and root wad with distinct rendered elevations. Supports replace, raise, and lower. |
| Cached encroachment polygon | One stored native SetIfHigher TIN on a source-derived factor-1 export, with the results files unavailable. |

Ground lines and polygons also support `Add` alongside replace
(`SetValue`), raise (`SetIfHigher`), and lower (`SetIfLower`).
The engine applies modifications to the unrounded Float32 base in reverse
layer priority order, with priority 0 applied last. The export rounds once to
the nearest 1/32 of the elevation unit, with ties to even. In the English-unit
fixtures, one step is 1/32 ft. In a meter-valued raster, one step is 1/32 m.

USACE describes shape modifications, complex lines, and polygons in the RAS
Mapper manual. Its cross-section terrain interpolation workflow creates a
separate source raster and is outside vector modification rasterization.
[USACE Terrain Modification manual](https://www.hec.usace.army.mil/confluence/rasdocs/rmum/latest/terrain-modification)

## Real-project coverage

The recent receipt-backed campaign traced its inputs to **two distinct RAS
Mapper project registrations**. It used HEC-RAS 7.0.1, factor-1 exports, and
NAD83 / Texas South Central in US survey feet (EPSG:2278). Every comparison
below matched the complete valid/nodata mask and every valid Float32 bit
against the stated native repeats.

| Project | Terrain and comparison window | Raster rows × columns | Valid cells | Native repeats |
| --- | --- | ---: | ---: | ---: |
| 1 | Candidate B1 crop. All six layers staged. | 1,217 × 1,840 | 2,239,280 | 2 |
| 1 | Candidate B2 crop enclosing all modification geometry. Six original layers. | 5,138 × 2,185 | 11,226,093 | 2 |
| 1 | Candidate B3 crop enclosing all modification geometry. Four original layers. | 4,884 × 2,147 | 10,485,948 | 2 |
| 1 | Candidate B4 crop enclosing all modification geometry. Three original layers. | 4,622 × 1,841 | 8,508,805 | 2 |
| 2 | Full original terrain. One polygon with 37 control points. | 11,261 × 11,430 | 112,736,627 | 3 |
| 2 | Sampled-boundary test copy. Three perimeter controls removed, with 34 controls retained. | 372 × 298 | 110,856 | 2 |

The four Project 1 terrains are alternatives in the same project. Their
inventories contain 70 features in 19 original layers: 40 constant polygons,
12 unnamed levees, and 18 unnamed channels. The crops covered 32,460,126 valid
cells. The B1 bounds establish parity only within that window. The B2–B4 base
and modified crops also matched independently, including 10,525 elevations
changed by the modifications and 66 cells made valid. A Windows release-build
recheck with four Fast-Map workers matched both native repeats across the
complete B2 base and modified grids, each covering 11,226,530 cells.
The Project 2 test copy
exercises the sampled-boundary path on a real source, with an intentional
control-point edit. The recent campaign lacked an unedited real-project
sampled-boundary case. Coverage of rotated ellipses, named-system stress
cases, and shape-Z relies on synthetic, writer-authored, model-derived, or
historical cases.

### Historical real-terrain results

The older [engine method record](../src/terrain_mods.rs) reports additional
factor-1 HEC-RAS 7.0.1 results. The original A–E/B1–B4 corpus key and complete
input set remain unavailable. The four recent alternatives were identified
as candidates by their layer and feature signatures. A distinct-project count
for the historical cases remains unverified. The retained runs leave the
original 11-terrain campaign open as a full-corpus audit.

| Historical case | Coverage and residuals |
| --- | --- |
| A and B1–B4 | Full-terrain comparisons excluded pixels that varied between native repeats. Remaining discrepancies outside every modification footprint included 322 values on A, up to 0.53 ft, and two mask cells each on B1, B2, and B3. |
| C | All 13 layers, 2-ft grid and about 379 million cells in the source extent. No mask differences and four values differed by 1/32 ft. |
| D | 228 layers after omitting a terrain-sampled polygon, about 925 million cells in the source extent. No mask differences and three values differed by 1/32 ft. |
| E | Terrain-sampled polygon omitted, 3-ft grid and about 1.14 billion cells in the source extent. The remaining layers included a levee layer with 2,862 controls. No mask differences and three values differed by 1/32 ft. |
| Bald Eagle and Helena | The release matrix also reports exact results for the admitted forms in Bald Eagle Terrain50 windows with rotated ellipses and notebook-authored modifications, and on a Helena 1-m terrain with two channels. These are fixture-specific results. |

### East Louisiana Coastal terrain-sampled boundary

The unedited LWI East Louisiana Coastal registration contains six layers on a
single 3-ft source. Its 23 polygons and 27 ground lines match the historical E
feature counts. Original input fingerprints are unavailable. The 109 by 117
factor-1 crop targets a generated-boundary polygon with zero saved perimeter
stations, zero eligible perimeter controls, and no shape Z elevations.

With terrain boundary sampling enabled and all six original layers staged,
the installed Windows x64 Fast-Map 0.22.0 candidate matched both native
repeats in HEC-RAS 6.6 and 7.0.1 at one and four workers. The base diagnostic
also matched both repeats. For each release the modifications changed 1,433
valid elevations and zero mask cells. Every comparison covered the complete
crop mask and all valid Float32 bits.

### Bayou Cocodrie, Upper Guadalupe, and Reese Bayou crops

On the unedited Bayou Cocodrie LWI calibration registration, a factor-1 crop
covered 7,533 grid cells. All seven polygons and two ground lines were staged.
On Upper Guadalupe UPGU3, a factor-1 crop targeting a channel with no saved
profile covered 7,068 grid cells. All 806 ground lines were staged, including
130 with zero saved stations. The Windows x64 Fast-Map 0.22.0 candidate
matched both native repeats for the complete base and modified crops in
HEC-RAS 6.6 and 7.0.1, at one and four workers. Native modifications changed
201 valid elevations on Cocodrie and 281 on UPGU3 in each release.

Reese Bayou's factor-4 crop covers 3,876 cells. The Commander overview
check now accepts a rounded GDAL factor when the actual internal overview
dimensions match the nominal power of two. The deepest overview's reported
factor is 127 and its dimensions match the registered 128x level. Using the
registered level 2 for this crop, the base and modified exports matched both
native repeats in 6.6 and 7.0.1 at one and four workers. The modifications
changed 30 valid elevations in each release.

On a factor-1 crop of the same extent, covering 60,116 cells, the 7.0.1
base and modified comparisons both matched exactly at one and four workers. The 6.6 repeats both retained one valid source cell at the end
of a 256-row source tile that Fast-Map marked nodata. That cell was unchanged
by modifications. All common valid elevation bits matched in 6.6, including
the 455 elevations changed by the native modifications. Two additional
crops placed that source-edge cell near the centre and near the edge of
the output. In both crops the 6.6 repeats kept it at 163.875 ft, while
7.0.1 and Fast-Map marked it nodata. The discrepancy follows the source
cell and persists as the output origin changes. The 6.6 single-source
factor-1 path keeps the primary TIN and attempts a direct-only deletion
replay for remaining nodata. The replay fills a gap only when a triangle
covers the cell away from its vertices. The isolated replay recovered
163.875 ft and excluded the spurious vertex hit in the 60,116-cell crop.
Across 18 retained factor-1 base comparisons covering 241,244 cells, the
release-gated replay matched both native repeats in masks and Float32 bits.
Enabling the rule for 7.0.1 added a false valid cell in each Reese crop.
The optimized executable and Commander then matched both retained native
repeats on all eight Reese comparisons, including the original base and
modified crop and the two shifted base crops in each release. Each 6.6
build recovered exactly one pixel and reported zero fallback failures.

### Lake Maurepas and Whisky Chitto

A factor-1 crop of the seven-source east-bank LWI registration covered
11,856 cells on a 1-ft output grid. All 13 original layers were staged with
terrain boundary sampling enabled. The Windows x64 Fast-Map 0.22.0 candidate
matched the complete base and modified masks and Float32 elevations against
both native repeats in HEC-RAS 6.6 and 7.0.1 at one and four workers. The
native modifications changed 1,025 valid elevations in each release.

The two-source west-bank registration matched in the same 11,856-cell
window. All eight layers were staged with terrain boundary sampling enabled,
and the Windows candidate matched the base and modified repeats in both
releases at four workers. The native modifications changed 1,029 valid
elevations in each release.

The factor-1 Whisky Chitto base crop matched both repeats in HEC-RAS 6.6 and
7.0.1 across 8,322 cells at four workers. Both native modified crops changed
184 valid elevations. Commander refused the modified build under both
releases because the original channel layer contains consecutive repeated
vertices in three features. A one-worker base attempt exceeded its
120-second engine timeout. The four-worker comparisons used staged mask
files reused across requests on the same unchanged registration.

In a tighter Whisky Chitto window around feature 9, the two original 6.6
modified exports changed 1,337 of 13,689 cells from the base. The maximum
change was 4.84375 ft, with 1,323 cells above 1/32 ft and no mask differences.
The first derivative changed the point dataset from chunked gzip to
contiguous storage, and native reported a chunk-layout failure. With chunked
registration preserved, positive straight and bent channel controls showed
that a single duplicate at the start, interior or end preserves the complete
native mask and Float32 bits in both releases. A separate mixed-layer
control changed 4,583 elevations and stayed exact after adding two
one-point channels.

Commander now handles those layouts for eligible unnamed channels.
The production replay of unedited Whisky Chitto matched both native masks
on each of six original factor-1 crop and release combinations. The crops
around features 9, 104 and 172 differed at one, one and two valid values per
release, respectively. All differences were exactly 1/32 ft.

In a separate 320 × 112 synthetic single-source 4-ft fixture, an unnamed
ground line with one stored elevation and no layer controls matched a
two-endpoint constant profile across the complete mask and every valid
Float32 value in both native releases. Fast-Map now gives that one-station
form a constant profile. The optimized executable and Commander matched
both retained native one-station repeats in each release across all 35,840
cells per raster.

### HEC-RAS 6.6 named levee transition

In the measured native TIN, both releases placed the lateral crest at
the shortened position near station 534 ft. HEC-RAS 6.6 assigned the
nominal 542-ft measure and elevation to that section and omitted a
separate shortened centerline control. The public Commander and Fast-Map
path matched both native repeats in each release for all three 320 × 112
cases: no control, one first-member interior control, and the same added
elevation as a stored profile station. The scope requires equal reach and
side slopes, distinct crest widths, and two ordered members with finite
templates. The 6.6 engine gate also requires the tested full single-source
4-ft EPSG:2275 export.

## Exceptions and remaining parity work

For feature and request refusals, the Commander effective-terrain API raises
an error. Callers that need a native result can use the RAS Mapper export.

| Exception | Current behavior and work needed |
| --- | --- |
| Levee1 | For one SetIfHigher levee system with saved trapezoidal cross sections, Commander uses the matching installed HEC-RAS 6.6 or 7.0.1 to prepare the development TIN. Fast-Map rasterizes it on a factor-1 export of one US-survey-foot source. The public build matched both native repeats per release across the complete mask and all valid Float32 values, 35,409 in the full export and 3,564 in the crop. Each release changed 1,385 base cells. Across releases, 568 values differed, 558 by more than 1/32 ft, with a maximum of 4.75 ft. Multiple systems or layers, channels, other elevation modes or cross-section types, covered terrain voids, coarse exports, stored-map terrain, and real-project qualification remain open. |
| Rectangle, triangle and pier forms | The admitted rectangle, triangle and nose-free rectangular pier use finite geometry, rotation from −360° to 360°, and `SetValue`, `SetIfHigher`, or `SetIfLower`. Full single-source factor-1 EPSG:2275 exports at 4-ft spacing use measured native edge coverage. Rectangles and pier bodies use the eight-vertex ring. Triangles use binary64 barycentric weights after native Float32 rotation. Pixel-center edge hits outside that affine scope remain refused. Capped piers reproduce the native pier-specific coverage rules in the tested export matrix. Other releases, grid sizes, cropped and coarse exports, stored maps, and real-project capped-pier qualification remain open. |
| Tree | Rectangular-trunk trees with positive finite dimensions support three elevation modes and distinct trunk and root-wad values. Both releases offer RectangleFeature as the trunk type. For full, single-source, factor-1 4-ft EPSG:2275 exports, the 6.6 and 7.0.1 rules now use the native Float32 small-sine rectangle rotation and shared trunk/root pivot. Public builds matched both native repeats at 180° and 0.02° across all 35,840 mask cells and valid Float32 values per export. Exact ties on skew rotations and other layouts remain refused. A fixture that edited nodata cells after registration differed in three mask cells. After re-registration, Fast-Map matched both native repeats across all 35,840 base and modified cells in each release. |
| Encroachment Polygon | A factor-1 export can apply one native cached SetIfHigher TIN when both results files are unavailable. With both results present, Commander prepares the TIN on scratch copies using HEC-RAS 6.6 or 7.0.1. On one USACE-derived EPSG:2278 crop of 136,800 cells, 6.6 matched both native repeats exactly. 7.0.1 matched one repeat exactly and differed by 1/32 ft at four cells in the other. All masks matched. The output transform differed from the native transform by at most 0.0000000019 ft in an affine coefficient. Original scratch inputs retained their timestamps, sizes and SHA-256 hashes through the public build. Multiple features, other elevation modes, covered voids, other releases, mixed layers and wider project coverage remain open. |
| Multipart geometry | For constant SetValue polygons on factor-1 exports, Commander stages the exterior of a polygon with one strictly contained second ring and no elevation controls or generated elevations. For full, single-source, 4-ft EPSG:2275 SetValue exports in 6.6 and 7.0.1, Commander also admits two disjoint closed axis-aligned rectangles without a profile, or an axis-aligned first rectangle followed by a disjoint closed oblique parallelogram. The oblique form accepts an empty profile or a dormant constant profile whose binary32 stations exactly match the first rectangle's cumulative edge lengths. Both forms require the measured gzip HDF layout with no controls, shape Z or generated elevations. Commander paints the first ring and the native-derived second footprint as ordered constant features. All six public builds matched both native repeats across the complete masks and valid Float32 values. Contiguous point storage caused native to skip the layer and remains refused in this scope. Other disjoint, touching or overlapping rings, multipart lines, additional nesting and multipart TIN polygons remain open. |
| Ground-line subtypes and profiles | Unnamed single-part lines in eligible factor-1, single-source foot exports now support an empty profile through level-zero endpoint sampling, or a constant profile from one stored station. The tested releases were 6.6 and 7.0.1. Invalid endpoint support still causes a refusal. For unnamed SetIfLower or SetValue channels on eligible factor-1 US-survey-foot exports, Commander skips verified one-point no-ops and removes one consecutive duplicate when the HDF has the tested gzip layout and the feature has two saved stations and no layer controls. Other repeated vertices, unknown subtypes inferred from slopes, and sampled line profiles across multiple sources or on the stored-map basis remain open. Layer elevation controls and stored profiles retain their own precedence rules. A NaN top width with finite maximum reach also fails in native export. For unnamed lines, NaN slope uses the native default of 3 and NaN maximum reach is a no-op. |
| Named systems | The tested 7.0.1 rule applies interior controls to stations on the joined line, including connector gaps. Named-system template fields and the control-point tolerance must be finite. Controls landing at a system endpoint or a template station remain refused. The 6.6 transition builds its lateral section at the shortened XY position and assigns the nominal station and elevation. It omits the shortened centerline control. The admitted 6.6 case has two joined, two-vertex SetIfHigher levees in a full single-source 4-ft EPSG:2275 export, with finite templates and zero or one eligible interior control. Explicit 6.7 Beta 4 and Beta 5 use the same named geometry rule in that scope while retaining their own polygon and unnamed-line rules. Both releases matched all three fixtures through Commander against two repeats each. Generic 6.7, wider legacy layouts, stored-map terrain and real-project named-control cases remain open. |
| Polygon boundary precedence | Under 6.6, a polygon with generated boundaries and no usable outside-perimeter control samples the terrain even if a stored profile exists. Under the 6.7 and 7.0.1 rules, the stored perimeter profile is used when available. Interior controls act as mass points. In cases that need terrain samples, opt in via `sample_terrain_boundaries=True` on a schema-2 export with the matching engine capability. The public modification preflight and stored-map basis have no sampling opt-in. Empty or unsupported profiles and triangulations can still be refused. |
| Shape-Z encoding and lengths | The qualified case uses a single writer-style XYZ ring with generated boundaries off. Missing, nonfinite, incorrectly encoded, or out-of-range vertex Z data and mismatched repeated closure elevations fail validation. With generated boundaries on, the vertex Z and boundary precedence combination has limited qualification and the reader still requires a valid vertex Z payload if the flag is set. Overlong perimeter profiles are refused. Both native releases rejected the long-ring case where a 400,000.02-ft perimeter rounded to 400,000.03125 ft in its Float32 profile. |
| Elevation modes and malformed inputs | Commander refuses ellipse `Add` and any elevation mode outside the advertised list for that family. Invalid coordinates, inconsistent geometry or profile arrays, invalid radii or control data, and infinities fail validation. The sampled path can also stop when a profile exceeds the configured memory, triangulation, or filtering work budget. |
| Layer order and registration | Missing or duplicate layer priorities are unqualified. When a rasmap is supplied, its terrain registration must be readable and match the HDF. A rasmap-listed layer missing from the HDF is refused. RAS Mapper requires the terrain group name `Modifications` and ignores individual `Checked` flags for export. A missing or misnamed group therefore applies no layers. Omitting the rasmap leaves that registration unverified. |
| Native loader no-ops | Under the measured loader rules, unknown type strings such as the obsolete writer's `Type=Channel`, layers without an `Attributes` table, and polygons or ellipses with a NaN elevation are skipped. A dataset named only `Profile` does not supply the native ground-line profile. These are loader behaviors and carry no qualification for new layer types. |
| HEC-RAS releases and units | Release tests cover 6.6, 6.7 Beta 4 and 5, 7.0, 7.0.1, and 7.0.2 for their admitted forms. 6.6 and the 6.7 rule skip lines whose reach is no wider than one output-tile cell. The 6.5 and earlier arithmetic differs, and other release families lack a qualified rule. Conflicting project units require resolution. The recent real-project campaign was in US survey feet, with separate metric fixture evidence. |
| Source grids and masks | Export needs registered north-up square Float32 sources in an equivalent identifiable CRS, known source priority, and valid matching terrain-HDF masks. The Rust terrain renderer performs no reprojection. Missing sources, inconsistent HDF/VRT priority, unsuitable CRS metadata, and stale or malformed masks can prevent parity or cause a refusal. |
| Empty or outside crops | Commander exports and standalone coarse Rust requests refuse export bounds completely outside the terrain. The standalone factor-1 Rust request can still return a snapped all-nodata frame. An intersecting export with zero valid rendered cells is refused by default. With `empty_extent="nodata"`, a level-zero coverage scan must confirm that the window contains no valid source cells before an all-nodata raster and receipt are published. A between-source gap reproduced the native default refusal and the 7.0.1 all-nodata grid and mask. |
| Coarse exports | Experimental factors 2, 4, and 8 stage levels independently for full exports and crops in projected US survey feet. The base uses each source's first available level at least as coarse as the output within 0.00001 ft, capped at the last registered level. Partial edges use nominal spacing and each tile's east and south edges use the registered HDF perimeter. Sampled boundaries use level zero. The tested real crops matched. Registered level spacing uses the original extent-derived cell size multiplied by the overview factor. On a five-source nonplanar 4× fixture of 2,077,894 cells, that corrected six values per release against both native repeats, with exact masks. The real native export assigns segment hash type ID 65 in the measured context. Its 6.6 key uses the A endpoint's X, Y, Z and measure; its 7.0.1 key uses X. Applying this ordering to successfully staged registered overviews fixed the remaining four 6.6 and two 7.0.1 elevations across the full fixture and matched both repeats on fourteen crop layouts. Production holdouts covered fractional and odd-size overviews, mixed-source base and modified outputs, and three real Project 1 overview factors. Exports without a staged overview retain the prior ordering; the separate level-zero seam remains open. External or irregular pyramids and wider real-project coverage remain open. |
| Export seams and tolerance | The default midpoint rule addresses eligible two-step TIN diagonal ties. Scope remains fixture-specific. A mixed-source 4× case had up to six stable cells at 3/32 ft of error. Two 7.0.1 repeats differed by 3/32 ft at three base-crop cells and at one modified-crop cell. Even an unrounded candidate has a worst-case error of at least 3/64 ft at those cells. Quantizing to 1/32 ft raises the best attainable worst-case error to 2/32 ft. Two additional base-crop cells appeared stable in the retained pair. Native tracing reproduced the engine's two values together in an eight-worker process using the same input segment multiset. Across 18 runs, equal-hash traversal produced 11 ordered lists and six triangulations. Rust matched all 18 triangulations when supplied the identical segment order. One-worker native collection produced a reproducible observed alternative, and every historical reference remains in the gate. |
| Floating-point arithmetic | The older terrain C case measured four named-system streamline points displaced by up to 0.00006 ft because native binary64 distance arithmetic uses .NET `Math.Pow`. This changed zero pixels in those runs. |
| Stored-map terrain composition | Fast-Map maps stored results using the unrounded stored-map terrain basis. The original single-source Helena terrain with two channels matched the native Depth/WSE masks, with one value difference of about 0.0000305 ft in the 7.0.1 sloping comparison. The earlier aligned two- and three-source variants differed at 27 and 68 stored Depth seam pixels respectively out of 6,865,021 wet cells. Composition rule `/2` in the 7.0.1 family clamps the mask neighborhood at the combined lattice's outer bounds, addressing the three measured corner cells. A separate replay using native WSE and per-source wet/dry checks recovered the other 92 rendered Depth differences. That wet-first composition still needs to be integrated and qualified through the mapping engine. The composed terrain basis supports aligned equal-resolution sources and refuses crops, explicit grids, and off-lattice or mixed-resolution composition. |
| Production and build coverage | `ras2cng` currently uses RAS Mapper for modified terrain and refuses Rust boundaries for it. Product-level qualification must include source masks, ordering, stored-map terrain, hydraulic products and fallback behavior. The Windows candidate wheel passed installed smoke and five native replays. The MSVC debug CLI now reserves an 8 MiB stack and matched the formerly failing fractional 4× fixture. Linux qualification of these changes remains open. |

Full parity requires extending `Levee1` support, implementing the outstanding
shape and result-generated forms, and qualifying original projects across
the supported release and layout matrix. Repeat the native exports before
setting acceptance tolerances. Qualify stored products on modified terrain
before expanding the production route.

In the focused coarse-hole investigation, the standalone Rust probe first reproduced all 11 differing cells of the production run. Changing segment order alone could not produce the native result at five of those cells across the 1,072 orders tested. With alternate circumcircle tests in the sweep, the best candidates still missed two cells per release and were scored only on the 11 known differences. The production export rule is unchanged.

## Comparison harness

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
validity, including explicit masks that mark NaNs valid. The strict comparison
uses uint32 patterns for valid samples, including signed zero, infinities
and NaN payloads. Invalid payload bits are irrelevant. References establish
stable pixels only where validity and valid bits agree across every repeat.
Variable pixels report engine matches to any observed native state separately.
The default `exact_every_reference` policy requires exact masks and valid bits
against every reference. A `stable_match_native_variable` status is diagnostic and
exits nonzero, including when a candidate matches an observed value at every
variable pixel. Qualification requires two through eight distinct reference
files, distinct from the engine file. Repeated paths and hard links are refused;
identical content hashes are permitted for independently produced exact exports.

Use `--absolute-tolerance 0.03125` to measure the 1/32-ft criterion
on terrain with elevations in feet. The optional receipt fields give the
maximum error and exceedance count for finite cells with stable native
elevations. They also report the range across native repeats where all
have valid finite values. A native range greater than twice the tolerance
makes that tolerance unattainable against every repeat at that cell.
The receipt counts positive spans exactly twice the tolerance separately.
Their midpoint is the only real-valued elevation within tolerance of both
endpoints. The receipt also counts candidate errors outside the incompatible
native spans so closable errors are visible alongside infeasible ones.
The CLI exit status defaults to the strict mask and bit comparison.
For an accuracy gate, add `--accept-within-tolerance`. The
`absolute_tolerance_every_reference` policy requires an exact validity mask and
an error within tolerance against every native repeat.
Valid nonfinite samples still require equal bits. The receipt retains the
strict status alongside the accuracy result.

Comparison uses fixed windows of at most 256 x 256 pixels and at most nine
resident dataset arrays. The strict comparison keeps up to 32 coordinate
and bit samples, including unobserved engine states at native-variable
pixels. When a tolerance is supplied, the separate accuracy samples keep
up to 32 witnesses each for mask mismatch, value mismatch against any
repeat, and native spread beyond or exactly twice the tolerance.
NumPy temporary allocation is bounded independently of TIFF block dimensions;
GDAL decoder blocks and caches are additional overhead, not a hard RSS guarantee.
Residual cause attribution and diagnostic neighborhood exports still
require investigation; this harness does not guess source/TIN/order causes.
Retain external TIFF mask sidecars with the fixtures. Record which build,
release, extent, and worker counts each comparison covers.

Synthetic checks: `python -m unittest discover -s scripts -p test_compare_terrain.py`.

### Qualifying a parallel native reference

1. Freeze and hash the registered terrain, project mapping file, participating
   tiles and sidecars, ordered sources and modification layers, export request,
   native executable and assemblies, and helper build. Record the release,
   platform, actual worker count, export grid, units and precision. Run fresh
   processes on identical inputs and keep every output and receipt, including
   outliers. Compare complete validity masks and Float32 bits first, then measure
   the spread across valid elevations. A mask disagreement blocks acceptance.
2. Find where the outputs first diverge. For a terrain seam, capture the input
   segment multiset, hash seed, ordered segment stream, triangle set and raw
   samples before export rounding. Equal segment multisets can produce different
   triangulations when parallel collection changes the order of equal hash keys.
   Check raster precision separately. The HEC-RAS 7.0.1 level-zero 4× crop had
   three base-crop cells with 3/32 ft of spread and one of the same locations in
   the modified crop. The TIFFs already used 1/32-ft precision. A standalone
   Rust replay matched six distinct triangulations across 18 traces given the
   captured order. The production collector still has to reproduce that order.
3. Establish a reproducible reference through the actual native export helper.
   Verify that the worker control reaches native collection and record the
   helper's hash seed and order. Check fresh single-worker processes against
   each other on base and modified crops for every release in scope. For the
   seam study, plan at least 30 independent exports per release and mode.
   A second raster hash fails the reproducibility check until the cause is
   established. Process affinity and a library worker setting are separate
   controls. Record which one was applied and what the native collector used.
4. Require Fast-Map to collect and sort its own segments, then compare its
   order and raster against the reference. Freeze inputs, predictions and any
   ambiguity flags before inspecting native holdout results. Use a different
   seam geometry and a real multi-source window. Check Windows and Linux builds
   independently. Keep a captured-order replay for diagnosis.
5. Require exact masks against all retained repeats and bit-exact values against
   the reproducible single-worker reference. Run the 1/32-ft comparison against
   the parallel references separately and retain its actual pass or fail status.
   Report any incompatible cells, all candidate exceedances, and the maximum
   spread. Predicted ambiguity flags are useful for diagnosing new differences.
   Tie the evidence to the tested build, inputs and grid, and investigate each
   new difference before extending the qualification. The release claim covers
   the qualified single-worker reference. The parallel tolerance comparison
   continues to evaluate every supplied reference.

Report canonical agreement and historical tolerance independently. Even a
historical spread of exactly twice the tolerance can make the combined gate
unattainable if the canonical value is an endpoint. In the 7.0.1 base crop,
row 16, column 2 of the zero-based raster gives 816.84375 and 816.90625 ft.
Only the midpoint, 816.875 ft, is within 1/32 ft of both. An exact match to
either endpoint therefore fails the historical tolerance at that cell. Record
that failure alongside the exact single-worker result.
For a separate tolerance-oriented delivery method, evaluate each candidate
triangulation through source selection, terrain modifications and final rounding
before considering a midpoint. For example, measured in units of the rounding
step, raw alternatives of 0.25 and 2.25 yield final alternatives of 1 and 3
after an Add of 0.375 followed by rounding. The existing early-centering rule
first rounds the raw alternatives to 0 and 2, then uses their midpoint of 1.
After the Add and final rounding that path still yields 1. The only final
elevation within one step of both alternatives is 2.

In a follow-up on the same fixture, the Rust collector took the registered
terrain and reproduced the 433-segment order from the earlier one-worker
trace using that trace's process-specific hash type ID. A probe of legal
diagonal flips predicted all three historical base-crop conflicts beyond
twice the tolerance and the one such modified-crop conflict. It also flagged
four locations in the base crop where the retained repeats agreed. A prediction
is evidence of sensitivity. The measured repeat spread quantifies the actual
limitation of the parallel comparison. The trace alone cannot establish the
hash type ID or output of a different helper process.

The follow-up isolated the actual Windows export helper in a single-worker
task scheduler and verified its native work ran on that scheduler. Thirty
fresh processes per release and mode produced identical TIFF bytes within
each of the four HEC-RAS 6.6 and 7.0.1 base and modified groups. For those
helper builds, traces measured hash type ID 93 with AXYZM hashing in 6.6 and
95 with AX hashing in 7.0.1. Treat these IDs as process evidence. An earlier
direct-method trace used ID 79.

For a schema-2 level-zero export, pass an explicit `hecras_version` of `6.6`
or `7.0.1` and the measured `serial_export_tin_hash_type_id` in the Fast-Map
request. The `rasmapper-native-serial-segment-order/1` report records the
selected ID, hashed coordinates and single-worker collection policy. It uses
uncentered TIN ties. On the 24 × 36, 16-ft EPSG:2275 seam crop it matched the
reproducible native reference's complete validity mask and all valid Float32
bits for both releases, with and without modifications. The 7.0.1 outputs
still fail the 1/32-ft check against the historical parallel repeats at four
base-crop cells and one modified-crop cell. This is a scoped serial reference
result. Broader layout and platform qualification remains open.

The same rule matched all 11,856 elevations and the complete mask in a real
114 × 104, 1-ft, two-source Maurepas West base crop for both releases. Its
measured type IDs were 97 in 6.6 and 111 in 7.0.1. The same 7.0.1 trace
launcher measured 95 on the synthetic seam. The request therefore takes a
measured ID for each export context. The Fast-Map serial collector inspects
only the registered mask tiles visited by the export TIN, so qualifying a
small crop can reuse existing source masks without a complete mask scan.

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

This November 28 matrix was run before the real-project follow-up. Its
results apply to the named synthetic fixtures and Windows build.

### Experimental Rust boundary sampling

The experimental engine tests below use direct schema-2 export requests
with `"sample_terrain_boundaries": true`, Commander-staged source masks,
stitch arrays and modification geometry. The merged Commander builder can
stage the same route when the installed engine advertises the field.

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

In the full Project 2 export, preserving binary64 grid coordinates in the
Commander native export helper aligned the native transform with the default
Fast-Map grid. The earlier native helper rounded the north origin down by one
binary64 step, shifting source-block ownership and producing 13,586 mask
differences.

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

RAS Mapper's `Rounding (Precision)` setting in the New Terrain Layer dialog
applies when creating the registered terrain from input rasters. Both registered
source TIFFs in the seam fixture and all four retained HEC-RAS 7.0.1 crop exports
carry `DECIMAL_PRECISION=ThirtySeconds`. The native export uses the registered
terrain, and Fast-Map's effective-terrain export already rounds to 1/32 ft after
interpolation and modifications. Every valid sample in the four native crops
lies on that grid. A native trace with the same registered sources shows the
seam values diverging before output rounding as the segment order changes. The
qualification covers the 1/32-ft setting for this seam fixture.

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
crops were outside that first experimental option.

### Per-source overview staging for full and cropped exports

The follow-up implementation selects each source's registered level
independently. Output framing comes from the original source registration
and the requested extent. Terrain-sampled boundaries use level zero of
every registered source.

On the synthetic mixed 4/8-ft EPSG:2275 terrain, the selected levels for
the fine and coarse sources were [1, 0] at 2×, [2, 1] at 4×, and [2, 2]
at 8×. The full and cropped base builds matched all 36
comparisons with HEC-RAS 6.6 and 7.0.1 across the transform, valid/nodata
mask and valid Float32 values. The crop tests used two native repeats per
release and factor. Fast-Map used one and four workers.

A second crop crossed the fine source boundary and contained a
terrain-sampled polygon with an interior control point. On the same input
registration, all 24 comparisons at factors 2, 4 and 8 matched both
repeats of HEC-RAS 6.6 and 7.0.1. A separate 4× fixture without source
overviews retains its seam discrepancy. Switching the existing two-step
tie rule on or off left the five tested three-step residual cells unchanged.

For a 641 × 513 source with 4-ft cells and a two-level registered pyramid,
RAS Mapper anchored the partial edge cells at the nominal level spacing.
The GeoTIFF overview view instead reported 7.987538940809969 ft across
columns and 7.98443579766537 ft across rows at level 1. Staging preserves the
stored overview values and uses the nominal spacing with the registered
HDF mask. All 24 full-export comparisons at factors 2, 4 and 8 matched
the grid, valid/nodata mask and valid Float32 values in two HEC-RAS 6.6
and two 7.0.1 repeats per factor with one and four Fast-Map workers.

On a real Project 1 crop with two nearly equal fractional source
resolutions, 3.280833333000146 and 3.2808333333330104 ft, strict level
comparison left the larger source at level 0 for a 2× export. The grid
and mask matched, while 468,187 of 560,280 elevations differed. Of those
cells, 315,100 exceeded 1/32 ft, with a maximum of 3.125 ft. In a
diagnostic direct replay, choosing the matching levels for both sources
gave exact mask and Float32 equality against the first HEC-RAS 7.0.1 base
reference at each factor. The selected levels were [1, 1], [2, 2] and
[3, 3]. The 4× and 8× source overviews had partial edge cells.

The public Commander replay matched both HEC-RAS 7.0.1 repeats for base
and modified crops at each factor, 12 comparisons in all. Project 2's
unedited 37-control polygon crop independently matched at 4× with both
native repeats and with one and four Fast-Map workers. All 6,975 valid
cells in that crop matched bit for bit.

Flat terrains with deliberately shifted overview values exposed a cache
dependency. Before applying the native tile-edge elevations, the largest
4× fixture had 19,492 different values out of 4,633,600 and one case reached
16 ft, equal to the level marker. Staging the HDF east and south tile
perimeters eliminated every difference in all eight marked comparisons.

A separate five-source terrain with unaltered, nonplanar DEMs and interior
voids retained an exact grid and mask on all 857,010 valid 4× cells. Two
native repeats per release and one or four Fast-Map workers reproduced
10 different elevations in 6.6 and eight in 7.0.1, with a maximum of
11.0625 ft. Measured pixels lie near void corners and are consistent with
different diagonals among nearby TIN vertices. This exceeds the 1/32-ft
acceptance threshold.

### Short ground-line profiles

For single-source factor-1 foot exports, an unnamed line without layer
controls uses the two level-zero render-block samples as the end stations
of an empty profile. The renderer keeps the binary32 interpolation
fractions, endpoint elevations and line-length station. A one-station
stored profile is constant. A finite HDF Top Elevation did not override
the terrain samples in the measured empty-profile case.

The public Commander path matched both native repeats in HEC-RAS 6.6
and 7.0.1, with one and four Fast-Map workers, for the empty levee,
empty levee with a fixed Top Elevation, empty channel, nonplanar terrain
and one-station cases. All 40 comparisons matched the transform, mask and
35,409 valid elevations of each 320 × 112 export. An off-grid endpoint and
an endpoint above a source void caused explicit refusals.

Eight additional comparisons used an absent profile dataset and also
matched exactly. A separate 7.0.1 joined-system fixture matched all 12
comparisons for zero, one and two interior controls using both native
repeats and one and four Fast-Map workers. With both controls, geometric
stationing puts the second control at about 816.3833 ft. Stationing it
using member-profile offsets puts it at about 812.1406 ft and changes
3,317 valid elevations.

### Rectangle, triangle and nose-free pier

The rotated rectangle and triangle overlap, nose-free rectangular pier,
and interior-nodata fixtures used synthetic EPSG:2275 terrain. The 48
comparisons through Commander and the direct CLI matched the transform,
valid/nodata mask and all valid Float32 values from two native exports in
each of HEC-RAS 6.6 and 7.0.1, with one and four Fast-Map workers.
The 6.6 nodata fixture restored 251 cells and changed 969 previously valid
elevations. A later full-grid matrix exercised 12 affine features per shape type, including exact edges, cardinal angles, small rotations and a tile crossing. All six Commander builds matched both native repeats across 35,840 cells each.

### Capped piers

The Commander public build matched both native repeats for each of 16
fixture/release combinations. Comparisons covered the entire 112 × 320 grid,
including its valid/nodata mask and every valid Float32 bit. The factor-1
exports used one source in EPSG:2275, one Fast-Map worker and either HEC-RAS
6.6 or 7.0.1. Six 4-ft fixtures covered mixed noses, voids, an angle sweep,
persisted cap offsets, near-threshold rotations and a translated holdout whose
predictions were saved before native export. For each release the angle sweep
also matched at 2-ft and 8-ft source spacing. The installed Windows x64
candidate wheel reproduced all 16 comparisons. The separate Rust integration
test checks both nose shapes across all three spacings and rejects a 3-ft grid.

The rectangle and triangular noses rotate local offsets through the measured
x86 Float32 point transform. Elliptical noses use the world-coordinate
Float32 transform of the first visible ellipse on each tile for the
half-ellipse test. The full ellipse equation uses the original Float64 center
of the output cell. Preserve the separate arithmetic and tile order.

### Tree and cached encroachment

The 32 comparisons for Tree shapes, elevation modes, axis-aligned edges,
and varied trunk and root dimensions matched exactly. The eight Tree
void comparisons matched every common valid elevation. The unmodified
Fast-Map and native masks differ by 15 cells in that fixture. Applying the
trees resolves 12 of those differences, leaving three base-mosaic mask
differences. Both renderers changed 375 cells already valid in both base
and modified versions.

An isolated derivative of the USACE 2D floodway example reused a saved
encroachment TIN with no results files available. All eight comparisons
through Commander matched the grid, mask and all 136,800 valid Float32
values in the same 285 × 480 crop. Tests used HEC-RAS 6.6 and 7.0.1, two
fresh native repeats per release, and one and four Fast-Map workers.
The result-backed 7.0.1 route changed 18,413 elevations and differed by
one 1/32-ft step at four cells between native repeats. That route remains
outside the cached qualification.

### Constant polygon edges and nested rings

HEC-RAS 6.6 and 7.0.1 used the exterior footprint for each of five
constant SetValue polygons with a strictly contained second ring. The
matrix included both interior windings, a hole one cell from the exterior
edge, a concave exterior, and triangular rings. All 20 comparisons to
native exterior-only references were exact. Commander normalizes this
layout to the tested exterior footprint on the factor-1 export path.

Constant polygon rasterization includes centers exactly on an edge,
including the right edge that the previous half-open predicate missed.
The aligned rectangle and diamond fixtures included 182 and 221 cells,
respectively, in each native repeat. Eight comparisons of the edge matrix
and eight comparisons of the nested-ring matrix matched complete grids,
masks and valid Float32 elevations. A real Project 1 crop rechecked with
the updated rule matched both original 7.0.1 repeats across 2,239,280
valid cells.
