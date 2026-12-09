# Native parity round, 2026-11-27

Branch `feat/terrain-mods-native-parity` (from `upstream/main` 956068c, v0.22.0).
Reference: HEC-RAS 7.0.1 RAS Mapper exports through
`RasTerrain.export_rasmapper_terrain(downsample_factor=1)` (ras-commander
`main` bc26a3701, the fast-preprocess validation clone), on project copies,
two repeats each; pixels where the repeats disagree are excluded, as in
`reproduction.md`. Engine runs used request schema 2, staged by ras-commander's
`read_layers` with its two terrain-sampling refusals lifted, so the engine
decides those forms.

The algorithm description used is the interoperability study
`ras-commander/.claude/outputs/hecras-code-archaeologist/2026-11-27-terrain-mods-preprocess-and-export-7.0.1.md`
(prose only). No reconstructed or decompiled source was read. The terrain
profiler is ported from ras-commander-fast-preprocess's Stage 1 port (MIT),
which was derived from native outputs.

## What changed

1. **Boundary elevations sampled from the terrain** (roadmap item 1). A
   polygon with Generate Boundary Elevations on, no stored perimeter profile
   and no control point within Elev Pt Tolerance of its perimeter now samples
   the unmodified terrain along its closed ring with RAS Mapper's terrain
   profiler (`src/terrain_profile.rs`): per source in priority order, segments
   binned to render-block tiles in first-touch order, the end points (binary32
   four-triangle rule) and the crossings with the eight fan edges of every
   valid render block, each piece sorted (.NET introsort) and thinned
   (Douglas-Peucker 0.01); then the stored stitch TIN's profile (tolerance 0);
   end stations, sort, thin at 0.01 (in any units). The polygon then sorts and
   filters that profile (0.01 ft / 0.003048 m) and builds its perimeter TIN as
   for a stored profile. 7.0.1 rule only; 6.6 and 6.7 still refuse.
2. **Ground lines without a profile** in a layer without control points
   (K's 130 channels, corpus F's one). RAS Mapper's default
   profile: the unmodified terrain at the first and last vertex (render
   blocks, binary32, then the stored stitch TIN) at stations 0 and the length,
   **not densified**. 7.0.1 rule only; refused under 6.6/6.7, for named
   features, and when an end lies on no data. A template that draws nothing
   (Max Reach or Top Width <= 0, NaN Max Reach) needs no profile.
3. The engine reads the request's `stitch_tin` only when a layer samples the
   terrain (the export mosaic still does not use it). A mask or value read
   failure in the profiler is an error, never an invalid block.

## Results

| Case | Form | Modified px | Mask | Value | Max |
|---|---|---:|---:|---:|---|
| E, 7 boundary-elevation polygons (one or two per extent) | sampled boundary, SetValue | 867 | 0 | 0 | 0 |
| E, 2 boundary-elevation polygons | sampled boundary, SetIfHigher | 3,748 | 0 | 9 | 1/32 ft |
| E, 4 boundary-elevation polygons with control points, one polygon per layer (4, 7, 8, 12) | perimeter + interior control points (existing rule) | 1,056 | 0 | 0 | 0 |
| E, polygons 12 and 13 together as stored | control points | 622 | 0 | 0 | 0 |
| E, polygons 4 / 7 / 8-9 together as stored | control points | 774 / 123 / 168 | 0 | 0 after excluding 774 / — / 61 unstable px; 7 (`E_ab78`): known gap, not parity (see Known gaps) | — |
| E writer polygon, 3 perimeter points (stored profile / deleted / plus an interior point / without the group `Type` attribute or `Elevations` dataset) | existing rule | 1,316 each | 0 | 0 | 0 |
| K, six windows around profile-less channels | default ground-line profile | 278 | 0 | 0 | 0 |
| K, 1.86M px window (profiled, bent and profile-less channels) | all | 122 | 0 | 0 | 0 |
| Bald Eagle copy, 5-vertex polygons of about 1,900 ft perimeter | sampled boundary | 609-613 each | 0 | 27 / 154 / 372 | 0.47 / 1.22 / 5.06 ft |
| Bald Eagle, the 372 px case with the engine's sampled profile stored instead | stored profile (existing rule) | 610 | 0 | 162 | 1.38 ft |
| E, whole terrain (1.14G px, all 6 layers, two modified exports and one base export) | all | 507,146 | 0 | 12 (9 in the SetIfHigher pair) | 1/32 ft (59 px where the exports differ excluded) |

(Pixel totals are sums over the extents; E is 3 ft, K 3.28 ft, Bald Eagle
20 ft and 36.5 ft sources with a stored stitch TIN.)

### RAS Mapper's export is not deterministic for polygon layers with control points

Terrain E's boundary-elevation polygon layer has 14 polygons and 36 control points. Repeat
exports of the same extent differ on every modified pixel of some polygons
(feature 4: 774 px; feature 7: three of five repeats fill it with a single
control point's 7.22 ft), and exports sometimes fail with
`ArgumentOutOfRangeException` in `QuadTree.Insert` under
`PolygonElevationModificationLayer.ComputePolygonCtrlPts` /
`UpdateTINsInParallel` (1 of 2 whole-terrain exports; every extent export
whose window did not hold all of the layer's points). With the same polygon
alone in its layer the export is repeatable and the engine matches it
exactly (features 4, 7, 8, 9, 12). The control-point quadtree appears to be
built concurrently by the parallel polygon TIN workers. The engine gives the
deterministic result; repeat-export exclusion removes the affected pixels.
This is also why the earlier E qualification removed the layer.

### Open: perimeter TINs on long densely injected edges (resolved in round 2)

On a Bald Eagle copy the sampled-boundary polygons differ inside the polygon
by up to 5 ft. Writing the engine's own sampled profile into the layer as a
stored profile leaves 162 px different, so the profile-to-TIN step (shared
with the stored-profile form) does not reproduce RAS Mapper on these
polygons: five long straight edges (about 400 ft) with about 150 profile
stations injected. Ruled out: vertex-station tolerance (1e-5 to 0.1),
dropping the closing segment, piece-level thinning, filter tolerances 0 / 0.1
/ 1, vertex-only sampling, the stitch TIN (needed: without it 311 px), the
second source alone, HDF `Perimeter` vs TIFF cells (identical). The sampled
profile agrees with a bilinear check of the source within 0.21 ft along the
whole perimeter. Real terrains measured (E, K; C and D earlier with stored
profiles) match. Until explained, a terrain whose boundary-elevation polygons
have long straight edges may differ from RAS Mapper inside those polygons.

### Not reachable from this host

Corpora A, B1-B4, C and D (and the T14 references) are on the build host's
work drive, which was offline from the workstation used here. They were not
re-exported. The engine's output for them is unchanged by this branch unless
a layer samples the terrain: A, B and C were accepted whole before, so they
have none; D's one refused polygon layer (a boundary sampled from the
terrain) would now be drawn.

## Spec checks (interoperability study, section D/E)

| Item | Finding |
|---|---|
| Boundary elevations from the terrain profiler at 0.01, no modifications | Confirmed on E (exact); see the open item above for long edges |
| Default ground-line profile, not densified | Confirmed (K, 7 windows, exact) |
| Ground-line station clamp (unshifted station beyond the length -> the length) | Already the engine's rule; unchanged |
| Ellipses inclusive (`<= 1`) | Already the engine's rule; unchanged |
| Add = original + mod in binary32; a -9999 mod never writes | Already the engine's rule; unchanged |
| Perimeter control points within tolerance, interior points as mass points | Confirmed on E one polygon per layer; see the non-determinism above |
| Polygons in spatial-bin order | Matters only for overlapping SetValue polygons with different values in one layer; not measured. With RAS Mapper's bin rule `max(1, min(4096, round(n/32)))`, layers under 48 polygons have one bin, i.e. ID order, which the engine uses |
| Constant polygons drawn through the TIN (inclusive edges) vs even-odd | Differs only for pixel centres exactly on an edge; output-lattice centres are not exactly representable, so not measured |
| Encroachment Polygon, Levee1, Pier, Tree, Rectangle, Triangle | Still refused (the reader does not stage them; the request has no such kind) |
| Named ground lines with control points or without a profile | Still refused |

## Questions for the interoperability study

1. Is `PointFeatureLayer.EnsureQuadtree` / `CreateQuadTree` guarded when
   `UpdateTINsInParallel` computes several polygon caches at once? The
   exports above look like a race on the control-point quadtree.
2. Does `MakePolylineZFromProfile` or the polygon's `DelaunayTINFactory(0.1)`
   drop, merge or reorder perimeter points that are collinear or close along
   an edge (for example points within the 0.1 tolerance of the constraint,
   or a Douglas-Peucker on the XYZ perimeter)? That is the remaining suspect
   for the Bald Eagle polygons.
3. Which bin count does the polygon layer's spatial index use (the stitch
   TIN's `round(n/32)` rule, or another), and in which order does
   `GetElements` return bins for a raster extent?

## Reproduction

The driver scripts stayed with the local scratch (not committed; the local
corpus key names it): a project copy holding only the terrain layer, reduced
HDF copies (control points clipped to the export window, polygon layers
reduced to one feature), the export through
`RasTerrain.export_rasmapper_terrain`, the engine request staged with
ras-commander's helpers plus an explicit `extent`, and the comparison of
`reproduction.md`. Two traps: an HDF copy must keep its modification datasets
chunked (RAS Mapper ignores contiguous ones, so a rewritten layer silently
drops out, and its control points are silently ignored), and staging a
terrain with very large sources writes each source's whole level-0 mask
(tens of GB).

## Round 2 (2026-11-27, same branch)

Same references and comparison as round 1 (HEC-RAS 7.0.1 exports through
`RasTerrain.export_rasmapper_terrain`, two repeats, pixels where the repeats
disagree excluded). Worked from the interoperability study's section F
(prose) and native exports only; no decompiled source was read.

### Findings

1. **Profile filters: the cross product is not binary32.** On the Bald Eagle
   polygons, RAS Mapper's TIN uses the engine's own vertices (every
   differing pixel fits a triangle on them) but not all of them: section F's
   quick check failed (native equals the base terrain on 2 of 372 differing
   pixels, so enforcement did not stop early), the native TIN was
   non-Delaunay for the engine's vertex set (vertex 101 lies 0.057 ft inside
   the circumcircle of a native triangle), and dropping single vertices from
   a Delaunay emulation took the stored-profile case from 165 to 9 px
   (vertex 101 alone), then 3. Those vertices are the profile stations a
   Douglas-Peucker at 0.01 drops when its cross product is evaluated in
   binary64 and keeps in binary32: the six binary32 products of stations
   near 1,350 and elevations near 1,650 ft err by up to 0.25, enough to keep
   a point 0.0008 ft off its chord. With binary64 cross products (points
   still binary32, chord length still the binary32 cast) in both the
   perimeter-profile filter and the terrain profiler's thinning, all four
   Bald Eagle cases are exact, and E's two terrain-sampled SetIfHigher
   polygons lose their 9 one-step pixels. Real terrains near sea level (E,
   K) hide the difference.
2. **Polygon order: the spatial index, top row first.** Implemented as in
   F.3 (bin count, bin raster, box-based listing, per-tile row-major query,
   first appearance kept), with polygon layers drawn tile by tile. Two
   synthetic exports confirm the medium-confidence points: O1 (64 polygons,
   two stacked bins; ID order would give B over A, the export gives A, and D
   over C) shows row 0 is the top row; O2 (96 polygons, three bins in a row,
   G's left edge at x = 399 between the 1.01 boundary 398 and the 1.00
   boundary 400) shows columns run left to right and the cell is 1.01 x the
   span. No real corpus has overlapping polygons with different values in a
   layer of 48 or more: L's 121-polygon layer has none.
3. **Control-point polygons: a native race.** Five identical exports of E's
   window around features 7 and 8 gave three answers: two fill all 123
   modified px with one control point's 7.219 ft, two equal the engine on
   all 123 px, one equals it on 67 px. One polygon per layer is repeatable
   and exact (features 4, 7, 8, 9, 12). This matches F.2 (an unguarded
   control-point quadtree built by parallel polygon workers). The engine
   keeps the single-threaded result; this is a RAS Mapper defect, not an
   engine difference, and repeat-export exclusion catches it only when the
   repeats happen to disagree.
4. **Corpus L.**
   - *Repeated vertices* (28 culvert channels with 1-4 zero-length
     segments at profile stations): RAS Mapper draws the line without the
     repeats. Three windows, 30 / 343 / 795 modified px, 0 differences.
     The engine now drops repeats; a line with one distinct vertex is still
     refused. ras-commander's `read_layers` still refuses repeated vertices
     and must be changed separately.
   - *A source in another CRS:* one source is tagged with the NAD83(2011)
     realization of a state-plane zone in US feet, the others with the NAD83
     realization of the same zone (two EPSG codes, same projection and
     units). A 400 ft window filled only by that source (71,824
     px) matches the export exactly with its pixels used as they are. The
     engine now accepts a source whose EPSG code differs from the session's
     when the caller pins that source's WKT hash (`caller_verified_wkt`);
     without a pin it still refuses. This does not distinguish "no
     reprojection" from a null datum shift (both NAD83 realizations), so the
     caller should pin only same-projection, same-unit NAD83 realizations.
     ras-commander's `_source_identities` refuses the source by PROJ
     equality and must be changed separately.
   - *Polygon TINs built lazily:* RAS Mapper builds a polygon's cache only
     for tiles that query it; the engine built every TIN up front, so a
     window refused polygons it did not touch whose perimeters fell outside
     the staged masks. Now a TIN is built when a tile first draws it.
   - Five windows with all nine layers: the 121-polygon constant layer
     751 px, a whole terrain-sampled polygon 225,638 px, a culvert-channel
     layer 1,030 px and a fill-channel layer 2,645 px exact; a single long
     channel's window 3 of 254,197 px one 1/32 step apart.

### Results (round 2 build)

| Case | Form | Modified px | Mask | Value | Max |
|---|---|---:|---:|---:|---|
| Bald Eagle, three sampled-boundary polygons | sampled boundary | 609 / 609 / 613 | 0 | 0 / 0 / 0 (were 154 / 372 / 27) | 0 |
| Bald Eagle, the sampled profile stored | stored profile | 610 | 0 | 0 (was 162) | 0 |
| E, SetIfHigher boundary polygons | sampled boundary | 3,748 | 0 | 0 (was 9) | 0 |
| E, other polygon windows and one-polygon layers (11 cases) | all polygon forms | 3,487 | 0 | 0 | 0 (E 4 and 8-9: 774 and 61 unstable px excluded) |
| E, features 7-8 together (`E_ab78`) | control points | 123 | 0 | 123 | 5.5 ft: known gap, not parity (see Known gaps) |
| Writer polygons (6 variants) | existing rule | 1,316 each | 0 | 0 | 0 |
| K, seven windows | default and stored ground-line profiles | 400 | 0 | 0 | 0 |
| O1, O2 synthetic order layers | constant SetValue, 64 / 96 polygons | 299 / 192 | 0 | 0 (O1 was 28 under ID order) | 0 |
| L, NAD83(2011) source only | base | 0 of 71,824 | 0 | 0 | 0 |
| L, repeated-vertex channels (3 windows) | ground lines | 1,168 | 0 | 0 | 0 |
| L, all layers (5 windows) | all | 484,261 | 0 | 3 | 1/32 ft |
| E, whole terrain (1.14G px, all 6 layers) | all | 507,146 | 0 | 3 (was 12) | 1/32 ft; 952 px where the two exports differ excluded (the race; 2 of 4 modified exports failed in `QuadTree.Insert`) |

### Spec discrepancies (questions for the interoperability study)

1. F.1 step 1 and B.2 give the profile filter's cross terms "in binary32".
   Exports need binary64 products and sums (or an equivalent wider
   evaluation) in both the polygon perimeter-profile `Filter(0.01)` and the
   terrain profiler's thinning. Is the profile point type a double pair, or
   is the expression evaluated in double? Does `Filter(0)` in B.2 (Stage 1
   cuts) use the same evaluation? fast-preprocess's Stage 1 validation would
   then hide the difference only because its terrains are low.
2. F.1's quick check (unflagged perimeter edges flooding the interior) does
   not apply here: no enforcement crossing occurs on these polygons. The
   stale-t3 and early-stop rules are implemented as described but no
   corpus exercises them.
3. F.3's row direction (medium confidence) is confirmed: row 0 is the top
   row, columns left to right, cell factor 1.01. The fallbacks when a bin
   raster has 0 rows or columns are not stated; the engine uses one row of
   `bins` columns (or the transpose), unmeasured.
4. F.3 says n counts every feature including invalid ones; the engine
   counts the features the caller sends (ras-commander's reader drops none
   that it accepts). Unmeasured.
5. Not in the study: repeated ground-line vertices (dropped) and a terrain
   source tagged with another NAD83 realization (drawn unchanged). Does the
   offset-line builder skip zero-length segments, or does RAS Mapper remove
   repeats when it reads the layer? Does the export reproject a source
   whose CRS differs from the terrain's, and with which transformation?

### Still not reachable

A, B1-B5, C and D (and the T14 references) are stored on the offline build
host's reference archive, which was unreachable from the test host on
2026-11-27. Re-qualify them there with this branch's engine. M still lacks its
external source links.

## Round 3 (2026-11-28, same branch)

Same references and comparison as rounds 1 and 2. No new exports: every
case below reuses the retained HEC-RAS 7.0.1 exports of rounds 1-2. Worked
from native exports and engine dumps only; no decompiled source was read.

### Machine-readable forms

`ras2fim-batch method` now advertises `effective_terrain.supported_forms`
(schema `rasmapper-effective-terrain-forms/1`; see `modification_rules.md`).
ras-commander's caller gates each lifted refusal on it instead of on the
engine version.

### Profile query in binary64 (corpus L, window 4)

The three pixels of L window 4 lie on one straight two-vertex channel
(SetIfLower, a two-station stored profile, no control points). Each was a
1/32 tie flip of about 1.3e-6 ft. The ribbon vertex heights come from the
profile's linear query, applied twice: once for the 100 ft densified
stations, then at each vertex station. Eight evaluations of that query were
run over every retained case:

| Variant | L window 4 | Every other case |
|---|---:|---|
| binary32 `a + (b - a) / (s1 - s0) * (x - s0)` (the earlier rule) | 3 | 0 |
| binary32, product before the division | 3 | 0 |
| binary32 fraction `a + t (b - a)` | 3 | 0 |
| binary32 `a (1 - t) + b t` | 6 | — |
| binary32 slope, binary64 product and sum | 5 | — |
| binary64 `a + (b - a) / (s1 - s0) * (x - s0)`, rounded once | **0** | 0 |
| binary64 fraction `a + t (b - a)`, rounded once | **0** | 0 |

"Every other case": E's 14 windows and one-polygon layers, the Bald Eagle
sampled and stored boundaries, the writer polygons, the O1 and O2 order
layers, K's seven windows (staged with full masks: sparse masks blank the
channel ends outside the window), L's other windows, three repeated-vertex
windows and the NAD83(2011) window. Each case keeps its round-2 result (E
features 7-8 together, `E_ab78`, stay a known gap). E whole terrain: 3 differences
with every variant (below).

The engine now evaluates the query on the binary32 stations and values in
binary64 and rounds once (the first binary64 form). The two binary64 forms
agree on every case, so the exact native expression is open (question 1).

### Terrain E, the last three pixels

All three lie in the levee layer with 2,862 control points (SetIfHigher),
on side slopes between the ridge and the toe. Each is one 1/32 ft step.

| Pixel (row, col) | Export | Engine | Raw engine value | Explanation |
|---|---:|---:|---:|---|
| 24127, 11789 | 11.46875 | 11.4375 | 11.4531251887 (binary64) | 1/32 tie: binary64 value 1.9e-7 above 11.453125; the binary32 cast is the tie itself, ties-to-even goes down. Rounding the binary64 value gives the export |
| 24756, 12433 | 9.84375 | 9.8125 | 9.8281251989 (binary64) | the same: 2.0e-7 above 9.828125 |
| 22049, 8941 | 19.84375 | 19.875 | 19.8639297 | not a tie: a control-point choice at a shared station (below) |

**Pixel 22049, 8941.** It is drawn by feature 11 alone (stored profile
19.93 / 18.27 ft over 3,880 ft, Elev Pt Tolerance 50 ft) in a triangle of
two ridge vertices at station 0 and 1.19 (20.97 and 19.84 ft) and a toe
vertex. Five control points (stored indices 401-405, 20.12 / 20.36 / 20.68
/ 20.96 / 20.97 ft) lie 9.0-49.1 ft beyond the feature's first vertex,
along the adjoining feature 12, so their nearest centreline point is the
first vertex and all take station 0. The engine keeps the last in stored
order (405, 20.97 ft). With the station-0 elevation Z, the pixel is
19.8639 + 0.575 (Z - 20.97), because the ridge and toe vertices at station 0
both move. The export's 19.84375 needs Z in [20.907, 20.962]. Of the
candidates (the five points and the stored 19.93), only point 404 (20.96 ft,
39.1 ft away) fits: with it the pixel is 19.85818, which rounds to the
export's 19.84375. The layer has 19 other shared-station groups with
differing elevations. In all of them the stored-order last point matches the
export, including groups where it differs from the others by 0.2-0.4 ft
(feature 9's start, feature 13's start with the last point 34.8 ft away).
Point 405 is the only last point that close to the tolerance (49.1 of 50 ft)
whose choice shows in a pixel (feature 12's start has one at 47.5 ft, 0.04 ft
from the previous). The native rule is not determined (question 2); the
engine is unchanged.

### Results (round 3 build)

| Case | Modified px | Mask | Value | Max |
|---|---:|---:|---:|---|
| L, all layers (5 windows) | 484,261 | 0 | 0 (was 3) | 0 |
| L, repeated-vertex windows (3) and the NAD83(2011) window | 1,168 / 0 of 71,824 | 0 | 0 | 0 |
| K, seven windows | 400 | 0 | 0 | 0 |
| E, windows and one-polygon layers (13 cases; `E_ab78` is a known gap, not counted) | 7,235 | 0 | 0 | 0 |
| Bald Eagle sampled and stored boundaries (5 cases) | 2,441 | 0 | 0 | 0 |
| Writer polygons (6 variants) | 1,316 each | 0 | 0 | 0 |
| O1, O2 synthetic order layers | 299 / 192 | 0 | 0 | 0 |
| E, whole terrain (1.14G px, all 6 layers) | 507,146 | 0 | 3 | 1/32 ft (952 unstable px excluded) |

### Status

| Corpus | Status |
|---|---|
| E (whole) | 3 px at 1/32 ft, explained above (2 binary32 ties, 1 control-point choice) |
| K | exact (7 windows) |
| L | exact (5 windows, all layers; 3 repeated-vertex windows; pinned source) |
| Bald Eagle copy | exact (sampled and stored boundaries) |
| O1, O2 (synthetic order) | exact |
| Writer polygons | exact |
| A, B1-B4, C, D, T-series | not re-qualified: the build host was unreachable (expected next Tuesday). The binary64 query and filter change their arithmetic; re-run before release |
| M | still lacks its external source links |

### Questions for the interoperability study (round 3)

1. **Profile query.** For a ground-line profile (binary32 stations and
   elevations), how is the value at a station computed: the expression, its
   operand order, and its precision (a double profile point type, or binary32
   operands widened)? `z0 + (z1 - z0) / (s1 - s0) * (s - s0)` and
   `z0 + (s - s0) / (s1 - s0) * (z1 - z0)`, both in binary64 and rounded
   once, fit every export; the binary32 forms do not. Is the station
   argument itself binary64 (M fraction times the centre-line length) or
   cast to binary32 first?
2. **Control points sharing a station.** When several control points within
   a ground line's Elev Pt Tolerance have the same nearest centre-line point
   (here the first vertex, so all take station 0), which one sets the
   profile at that station? In which order are they enumerated (the layer's
   point quadtree query, stored order, distance), and does the first or the
   last win? Is the tolerance test a strict distance on the clamped nearest
   point, or does a point beyond the end vertex use another measure (here 49.1
   ft against 50 ft)?
3. **Ribbon value written to the raster.** Where a modification TIN pixel's
   binary64 value lies just above a 1/32 tie and its binary32 cast is the
   tie, the export rounds up. Is the TIN value kept in binary64 until the
   1/32 rounding, or is the binary32 value computed differently (for example
   the barycentric sum in another order)? For SetIfHigher, is the comparison
   with the terrain in binary32 or binary64?

## Round 4 (2026-11-28, same branch)

Same references and comparison as rounds 1-3 (retained HEC-RAS 7.0.1
exports; no new exports). Worked from sections H (P-1), I and J of the
interoperability study (prose only) and native exports; no decompiled source
or IL was read. The control-point quadtree is ported from
ras-commander-fast-preprocess's workstream R (`feat/stage2-ring-containment`,
MIT), which implemented section H.2's prose.

### I.1 Profile query: binary32 as the IL; the clamp has a tolerance

The query is now RAS Mapper's literal binary32 form: `slope = (y2 - y1) /
(x2 - x1)`, `d = x - x1`, `y1 + slope * d`, every operation binary32. The
stations were already binary32 casts (`(float)(M x length)` for ribbon
points, `(float)(running start + k x 100)` for densified stations).

Alone, the literal form leaves corpus L window 4's 3 pixels (as round 3
found), whether the ribbon station is M times the centre-ribbon length or M
times the line length. The difference is in the profile, not the query. The
window's channel has a stored end station of 1,464.90002 ft on a line of
1,464.89957 ft (0.00045 ft beyond it). Clamped to the length (the study's
rule D.6.1), the densified knots at 600, 900 and 1,300 ft are 1-2 ulps below
the native ones; left unclamped, every densified knot matches and all 3
pixels clear. On terrain E, though, a flood-control channel feature's stored
end lies 32.3 ft beyond its line, and RAS Mapper does clamp it: never
clamping gives 69 one-step pixels on E, clamping after the densification
55, and densifying from the stored profile alone (ignoring control points)
6,521, up to 5.1 ft. So the clamp is real but does not catch a station just
beyond the length. The engine clamps only stations more than 0.01 beyond
the length (the profile's closing-station tolerance); the retained data bound
the threshold to (0.00045, 32.3] ft. No retained case has an excess between
0.004 and 20 ft.

Result: the literal query plus the tolerant clamp gives the same pixels as
round 3's binary64 query on every retained case (below). The study's
diagnosis holds: the binary64 query fixed L by accident (it moves the same
knots up by an ulp). Discrepancy for the study: D.6.1 states an exact
`station > length` test.

### I.2 Shared station 0: the quadtree order (confirmed)

`control_point_stations` now visits the layer's control points in the order
of RAS Mapper's quadtree rectangle query (box = centre-line extent grown by
2 x Elev Pt Tolerance): about 1024 square root bins over the points' extent
(row 0 at the bottom), insertion in stored order with leaf splits above 100
items (SD of x or y above min(1% of the side, 0.1)), a rebuild that
re-inserts in traversal order when a point lands within 1e-4 of the grid max,
children UL, UR, LL, LR, then fully covered leaves first, followed by the
box-filtered points of partly covered leaves. The last point at a shared
binary32 station wins. The tolerance test (distance to the nearest
centre-line point, clamped at the ends, `<=`) was already the engine's.

Terrain E's levee layer (14 features, 2,862 points) has 28 stations where a
later point overwrites a different value (the 20 control-point groups of
round 3, plus stored stations overwritten by points). The quadtree order
gives the same winner as stored order at 27 of them. At feature 11's station
0 it picks point 404 (20.96 ft) over 405 (20.97 ft), which is the export's
choice. Pixel 22049, 8941 goes from 19.863930 to 19.858175 and is written as
19.84375, as exported. No other E pixel changed.

### I.3 The two tie pixels: not resolved

Both pixels (24127, 11789 and 24756, 12433) lie in a triangle on a levee's
side slope, on the inside of a bend. The triangle is the inner toe point and
the inner ridge point at a centre-line vertex, plus a ridge knot point just
past the previous vertex. Vertex Z, bit for bit, against the study's
expressions:

| Pixel | Vertex | Engine Z | Native expression | Same bits |
|---|---|---|---|---|
| 24127, 11789 | inner toe | 6.2466144561767578 | (double)q - (double)(22.5f) x (1/(double)2f), q = Query((float)(M L)) = 17.496614 | yes (the drop, 11.25, is exact) |
| | ridge knot (2,920.386 ft, a control point) | 17.0750007629394531 | (float)17.075 | yes |
| | inner ridge | 17.4966144561767578 | Query((float)(M L)), knots (2,920.386, 17.075) and (2,967.764, 17.497) | yes, binary32 or binary64 |
| 24756, 12433 | ridge knot (831.390 ft, a control point) | 16.5760002136230469 | (float)16.576 | yes |
| | inner toe | 5.37285995483398438 | (double)q - 11.25, q = 16.622860 | yes |
| | inner ridge | 16.6228599548339844 | Query((float)(M L)), knots (831.390, 16.576) and (879.873, 16.623) | yes |

The rasterizer is as I.3 describes (stepped binary64 edge functions, S at
the first pixel, left-to-right sum, explicit binary32 cast). 24756's
triangle is not clipped by its tile, so the stepping origin is not the
cause. The exact values of the two inner-ridge queries lie 0.21 and 0.30 ulp
below a binary32 rounding midpoint, so no evaluation order lifts either one
a step: native must hold different inputs.

The hypotheses below were tested with a tile oracle: the levee layer alone
over the 26 tiles around the pixels, with its 65,987 levee-set pixels
compared against the export.

| Hypothesis | 24127 | 24756 | Other pixels broken |
|---|---|---|---|
| Control-point station from a binary32 running sum of segment lengths | fixed | not | 3 |
| Station measured from the previous segment's start when the projection lands just past a vertex | not | not | — |
| Inner-joint M from the next (or the previous) segment instead of the average | — | — | many |
| Injected knot points skipped within 0.02 ft of the previous ribbon point | not | fixed | 1 |
| Ribbon station as M x line length instead of M x centre-ribbon length | not | not | 0 |

Both pixels need native's inner toe and ridge, or the knot just past them,
about one ulp higher. Closing that gap would take a station shift at the
vertex of 1.7e-4 ft (24127) or 1.4e-3 ft (24756), or the upper knot 1-7 ulps
lower. None of the rounding rules tried here produces either. The engine is
unchanged, and the two pixels stay a known difference (question 3 below).

### Results (round 4 build)

| Case | Modified px | Mask | Value | Max |
|---|---:|---:|---:|---|
| E, whole terrain (1.14G px, all 6 layers) | 507,146 | 0 | 2 (was 3) | 1/32 ft (952 unstable px excluded) |
| E, windows and one-polygon layers (13 cases; `E_ab78` is a known gap, not counted) | 7,235 | 0 | 0 | 0 |
| L, all layers (5 windows), 3 repeated-vertex windows, the NAD83(2011) window | 484,261 / 1,168 / 0 of 71,824 | 0 | 0 | 0 |
| K, seven windows | 400 | 0 | 0 | 0 |
| Bald Eagle sampled and stored boundaries (5 cases) | 2,441 | 0 | 0 | 0 |
| Writer polygons (6 variants) | 1,316 each | 0 | 0 | 0 |
| O1, O2 synthetic order layers | 299 / 192 | 0 | 0 | 0 |

### Status

| Corpus | Status |
|---|---|
| E (whole) | 2 px at 1/32 ft: the two ties above (unresolved) |
| K | exact (7 windows) |
| L | exact (5 windows, all layers; 3 repeated-vertex windows; pinned source) |
| Bald Eagle copy | exact |
| O1, O2 | exact |
| Writer polygons | exact |
| A, B1-B4, C, D, T-series | **need a re-run** (the host is offline until Tuesday). The binary32 query, the clamp tolerance and the quadtree order all change arithmetic these corpora exercise: C and D have control-point layers, and D's channels with control points are the first real test of the quadtree order outside E |
| M | still lacks its external source links |

### Questions for the interoperability study (round 4)

1. **Station clamp.** Corpus L keeps a stored station 0.00045 ft beyond the
   line length unclamped; terrain E clamps one 32.3 ft beyond. What is the
   exact test in `ComputeLeveeProfile`: a tolerance, a comparison against
   another length (a binary32 one, or the shape's stored length), or a clamp
   applied elsewhere?
2. **Shared station:** confirmed (feature 11, point 404). The polygon
   layer's first-per-station perimeter rule and its interior mass-point
   insertion order presumably use the same query order. The engine still uses
   stored order there (no retained case depends on it).
3. **Inner-bend vertices.** At a levee's inner joint, how are the offset
   point's M and the M-fraction injection near a vertex computed? This covers
   the intersection's M, any tolerance for injecting a profile station close
   to a vertex, and the dedupe distance and its comparison. Both remaining
   pixels need the inner toe/ridge value, or the knot point just past the
   previous vertex, slightly higher than the engine's.

## Round 5 (2026-11-28, same branch)

Same references and comparison as rounds 1-4 (retained HEC-RAS 7.0.1
exports; no new exports). Worked from section L of the interoperability
study (prose only), native exports and engine dumps; no decompiled source or
IL was read. Variants were tested through environment switches in an
uncommitted probe copy of the crate; only item 3 changed the engine.

### L.1 Strict station clamp: refuted on corpus L (tolerance kept)

L.1 states the test as `(double)station > Polyline.Length`, strict, where
Length is the binary64 sum of Pow-based segment lengths over all stored
vertices. Its check: if L's channel (`FWB_mod`) measures at least
1,464.90002 ft on its raw vertices, the strict test explains both corpora.

- `FWB_mod` stores 2 vertices (one part, no repeats) and a 2-point profile
  (0, -17.31) / (1,464.90002, -14.780978).
- The Pow sum over those raw vertices is **1,464.8995737 ft** (sqrt gives
  the same value to 1 ulp). That is 0.00045 ft below the stored end station.
- The terrain HDF's SRS and the project's differ only in datum name (NAD83
  against NAD83(2011); identical Lambert parameters, US feet), so a
  reprojection cannot change the length by 3e-7 relative.
- Corpus L has many other features whose stored end lies 0.0001-0.005 ft
  beyond their length (two-decimal stations). Under the strict test they
  are clamped too; none shows in a pixel.

Retained sweep with the strict test (all 43 window cases and E whole):
only L window 4 changes, back to its 3 tie pixels (358,583 / 381,555 /
500,418, each 1/32 ft). E's 32.3 ft channel is clamped under either rule.
The 0.01 tolerance stays, and its rationale now records this test.
Discrepancy for the study: native keeps that station, which the strict test
on the stored polyline would clamp.

### L.2 Inner joints: the engine already holds the rules; the two pixels remain

Every L.2 formula was already the engine's:
- offset M from a binary64 running sum over the de-duplicated centreline;
- joint M the average of the two segments' interpolated Ms, divided by the
  centreline length;
- injection at `(float)(run + distance)` with the 1e-5 vertex snap, else
  PointAtDistance with M = fraction;
- the 0.01 inclusive ribbon de-duplication, keeping the earlier point.

The binary32 cast has been in the engine since the ribbon port. Tested on
the 26-tile levee oracle (65,987 levee-set pixels), then on E whole:

| Variant | 24127, 11789 | 24756, 12433 | Oracle | E whole |
|---|---|---|---|---|
| Engine (L.2 as already implemented) | 11.453125 (export 11.46875) | 9.828125 (export 9.84375) | 2 | 2 |
| Pow-based distances everywhere (`Pow(Pow(dx,2)+Pow(dy,2),0.5)`) | unchanged | unchanged | 2 | — |
| Injection distance kept in binary64 (cast removed) | unchanged | unchanged | 3 (22421, 8471 breaks) | — |
| First fraction: search for its segment (L.2 step 1, literal) | unchanged | unchanged | 2 | **193** |

The last row is a second discrepancy. The engine measures the first
injected fraction on the first non-constant offset segment, without the
segment search that L.2 describes, and that matches the export (2 px). The
literal search moves 191 more pixels away. The engine is unchanged.

What the dumps show at the two triangles:

- **24127, 11789** (feature of 4,663.1 ft). The triangle is the inner toe
  and inner ridge at the joint of vertex 69, plus the ridge knot at
  control-point station 2,920.386, injected 0.17 ft past an outer arc.
  - The joint's M x centre length is 2,967.720654; its binary32 is
    2,967.720703, and the exact value lies 0.20 ulp below it.
  - The pixel's sensitivities: dz/dZ 0.54 (toe), 0.42 (ridge), 0.04 (knot).
    One ulp more on the ridge's or toe's query would clear the tie.
  - A station one binary32 ulp higher (+2.4e-4 ft) gives that ulp
    (17.4966164 instead of 17.4966145).
  - Moving the knot along the ribbon would need about 8e-4 ft (1.6 ulps of
    the binary32 distance), beyond half-ulp quantisation.
- **24756, 12433** (feature of 9,993.2 ft). The triangle is the ridge knot
  at control-point station 831.390, plus the inner toe and ridge at the
  joint of vertex 24 (879.730332, 0.23 ulp below its binary32).
  - A station one ulp higher does not change the query here (the slope is
    9.7e-4), so the joint inputs cannot explain it alone.
  - The outer arc just before the knot is 9e-4 ft long, so the ribbon
    de-duplication drops its second point (as L.2 describes). The knot lies
    0.0146 ft past the first.
  - The pixel is sensitive mainly to the knot's Z (0.60) and the toe's
    (0.36).

So the input native holds differently is still unidentified. It is not the
injection distance's quantisation, which the engine already applies.

### L.3 Polygon layers in quadtree query order (implemented)

`polygon_tin` now visits the layer's control points in the order of the
quadtree query over the polygon's extent grown by 2 x Elev Pt Tolerance. It
uses `src/cp_quadtree.rs`, with one tree per layer built on first use.
- Interior points become mass points, and Delaunay insertions, in that
  order.
- On the perimeter, the first point in that order wins a station.

A unit test pins the order: the stored-order winner loses. No retained case
changed. E's features 7-8 (`E_ab78`, 123 px) stay a known gap, not parity;
the engine's answer is the deterministic single-tree order.

### Results (round 5 build)

| Case | Modified px | Mask | Value | Max |
|---|---:|---:|---:|---|
| E, whole terrain (1.14G px, all 6 layers) | 507,146 | 0 | 2 | 1/32 ft (952 unstable px excluded) |
| E, windows and one-polygon layers (13 cases; `E_ab78` is a known gap, not counted) | 7,235 | 0 | 0 | 0 |
| L, all layers (5 windows), 3 repeated-vertex windows, the NAD83(2011) window | 484,261 / 1,168 / 0 of 71,824 | 0 | 0 | 0 |
| K, seven windows | 400 | 0 | 0 | 0 |
| Bald Eagle sampled and stored boundaries (5 cases) | 2,441 | 0 | 0 | 0 |
| Writer polygons (6 variants) | 1,316 each | 0 | 0 | 0 |
| O1, O2 synthetic order layers | 299 / 192 | 0 | 0 | 0 |

Tests: `cargo test --release` gives 469 passed, 0 failed, 19 ignored;
`cargo fmt --check` is clean.

### Status

| Corpus | Status |
|---|---|
| E (whole) | envelope <= 0.03125 ft: 2 of 507,146 modified px, the two inner-bend ties (unresolved; L.2's rules are already in place) |
| K | exact (7 windows) |
| L | exact (needs the 0.01 clamp tolerance; the strict test gives 3 px) |
| Bald Eagle copy | exact |
| O1, O2 | exact |
| Writer polygons | exact |
| A, B1-B4, C, D, T-series | **need a re-run** on the build host (offline until Tuesday), for the binary32 query, the clamp tolerance and the ground-line quadtree order (round 4), and now the polygon quadtree order (round 5). C's 7 boundary-elevation polygons and D's 202 polygon layers with perimeter control points are the first real test of the polygon query order; D's ground-line control points are the first outside E for the line order |
| M | still lacks its external source links |

### Questions for the interoperability study (round 5)

1. **Clamp (L.1).** `FWB_mod` (2 stored vertices) measures 1,464.8995737 ft
   by the Pow sum. Its stored end station is 1,464.90002, and the export
   keeps it unclamped (clamping it changes 3 pixels). Does the test compare
   against a Length cached from another polyline (the line before an edit,
   a reprojected copy, the centre ribbon)? Or is it applied to another value
   (the shifted station, a binary32 Length)?
2. **First injected fraction (L.2 step 1).** Is the segment search run for
   the first fraction, or does the walk start on the first segment with
   distinct end Ms? The export fits the second (the literal search gives
   193 px on E instead of 2).
3. **The two inner-bend ties.** Every L.2 formula is in place.
   - At 24127, the remaining difference is equivalent to the inner joint's
     station being one binary32 ulp higher.
   - At 24756, it is in the knot or toe just past a 9e-4 ft arc that the
     ribbon de-duplication collapses.

   Does the ribbon de-duplication compare against the previous kept point
   or the previous input point? Do arc points with equal M get any other
   treatment (dropped, or their lengths left out of `run` or the vertex
   cumulative length)?

## Round 6 (2026-11-28, same branch)

Same retained HEC-RAS 7.0.1 exports, plus four new 101 x 101 native window
exports around the two tie pixels (through `RasTerrain.export_rasmapper_terrain`).
No decompiled source or IL was read. This round adds a **diagnostic oracle**,
allowed by the maintainer for diagnosis only. It is read-only, runs on scratch
copies of the terrain HDFs (deleted afterwards), and loads through
ras-commander's `load_clr` / `find_hecras_install`. No workflow or test is
built on it. The scripts are in `round6_oracle/`, and each lists the calls it
makes.

### F.1 Native `ComputeTin` against the engine's ribbon TIN

The calls follow fast-preprocess workstream T section 4.1:
`TerrainLayer(name, hdf, False)`, `Modifications.LoadModificationsFromHDF5()`,
`AllModifiers()`, `GroundLineModificationLayer.ComputeTin(fid)`, then `Tin.Count`,
`get_X/Y/Z/M`, `Triangles[k].p0/p1/p2/EdgeType`. The engine side used an
uncommitted, ignored dump test of `ground_line_tin`.

| Feature | Native points / triangles | Engine | Diff |
|---|---|---|---|
| E `Levee Elevation` 9 (pixel 24127, 11789) | 1,332 / 2,098 | same | **every x, y, z bit-identical; triangles identical in order** |
| E `Levee Elevation` 4 (pixel 24756, 12433) | 2,502 / 3,942 | same | **bit-identical, same order** |
| E, all 27 ground-line features (14 levee, 11 flood-control channels, channels, fill) | | | all bit-identical, same order (this includes the channel whose stored end is 32.3 ft beyond its line, so the clamp is there too) |
| L `FWB_mod` 0 | 80 / 120 | same xy, same triangles | **35 of 80 z one binary32 step higher in native** (every point at a densified station, for example 600 ft: -16.274150848 against -16.274152756; M = 1: -14.780978203, the stored end value, against -14.780979157) |

The same comparison through the load sequence of ras-commander's
`RasMapperTerrainExportHelper.cs` gives the same result:
`SharedData.RasMapFilename`, `SharedData.SRSFilename =
RASMapperCom.GetSRSFromRasmapDoc`, then `TerrainLayer(name).XMLLoad(element)`.

### F.2 The two E pixels are not in the TIN, the rasterizer or the combine

- The engine's binary64 value is just above the tie at both pixels:
  11.4531251887 and 9.8281251989. Each casts to the tie in binary32 (366.5/32
  and 314.5/32), and ties-to-even rounds both down. The export holds the step
  above.
- Native in-memory rasterization of the same tile gives exactly the engine's
  binary32 tie at both pixels, through every route tried:
  - `ComputeTin(fid).Rasterize(RasterM(256, 256, tile extent), Single[])`;
  - `GroundLineModificationLayer.ObstructRaster(..., forceRasterization = True
    / False)`;
  - `ElevationModificationGroup.ObstructRaster`;
  - `TerrainLayer.Resample(raster, ref values, True / False)` and its
    `vecModMask`/`stitchMask` overload;
  - `Tin.ComputePointElevations`, `Tin.TriangleBarycentricCoordinates`,
    `Tin.TrianglePlane(t).Z`, and `GetLayerValueAtPoint`.

  This holds on the output tile and on the native window export's own
  101 x 101 raster.
- Native window exports (cell 3) reproduce the step above: 11.46875 and
  9.84375. They do so with all six layers and with the levee layer alone. The
  base terrain (10.375 and 8.156) is well below, and no other feature reaches
  either pixel.
- The writer rounds exact ties to even. That covers all 75 base-terrain ties
  on E, and 20 of the 22 modified pixels where native's in-memory value is an
  exact tie. Only these two round up. Neither parity, tile position, base
  value nor the size of the binary64 excess separates them. No single rule
  covering all 98 final tie pixels fits:
  - rounding from binary64 misses 11;
  - ties away from zero misses 11;
  - binary32 rasterizer arithmetic misses 1 to 8, depending on the form.

So RAS Mapper's terrain export (`GenerateNewRasTerrain`, overlay step) holds,
at these two pixels, a modification value one binary32 step above what
RasMapperLib's public TIN and rasterization calls produce from the same HDF.
The engine reproduces the public calls exactly. No rule was changed, and no
regression test was added: there is no export-derived rule to pin. The two
pixels stay a known difference, with an updated `known_differences` text.

### F.3 The clamp (corpus L): native `ComputeTin` is strict, the export is not

Native `ComputeTin` clamps `FWB_mod`'s stored end, 1,464.90002, to the
line length, 1,464.8995737. Its 35 differing points equal, bit for bit, the
profile whose end station is binary32(length). That is the study's strict
test (L.1). The export instead matches the unclamped profile: 0 px on all five
L windows, against 3 px for the strict rule. On E, `ComputeTin` and the export
agree, since every E feature matches and the 32.3 ft case is clamped by both.
So the export does not build this profile as `ComputeTin` does, and native's
`ComputeTin` stations cannot replace the tolerance. **The 0.01 tolerance is
kept.** It remains export-inferred, bounded to (0.00045, 32.3] ft, and its
rationale in `STATION_CLAMP_TOLERANCE` now records this.

In both corpora the difference sits where the export and `ComputeTin`
disagree. Terrain E's feature 9 stores its end station as binary32(length),
1.76e-4 ft short of the binary64 length. That is close to round 4's "station
shift of 1.7e-4 ft", but none of the scalings tried (M divided by the stored
end station, and similar) moves the joint station far enough: they give at
most 1.1e-4 against the 1.71e-4 needed. That lead was not adopted.

### Results (round 6 build: comment and receipt-text changes only)

See the table in the status section of the final report (`sweep_r6.log`,
`results.jsonl` labels `:r6`).

### Questions for the interoperability study (round 6)

1. Which TIN does `GenerateNewRasTerrain`'s overlay step rasterize? On corpus
   L it does not apply `ComputeTin`'s strict end-station clamp. On terrain E
   it yields one binary32 step more than `ComputeTin` + `Tin.Rasterize` at two
   inner-bend pixels.
2. Does the export compute ground-line profiles or M from a different
   polyline length, for example the stored profile end or a binary32 length,
   or does it use a cached or edited copy of the feature?

## Decision (2026-11-28): terrain E's two pixels are accepted

The maintainer accepted the two terrain E pixels (24127, 11789 and 24756,
12433; one 1/32 ft step each) as a documented known difference. They do not
block release. The engine reproduces RasMapperLib's public `ComputeTin` and
rasterization calls bit for bit at both pixels (F.1, F.2). Only the terrain
export's overlay step holds the value one binary32 step higher, and before
the writer's 1/32 rounding the engine's value is within about 2e-7 ft of that
tie. The `known_differences` text in `src/terrain_mods.rs` records the
acceptance. Round 6's interoperability questions stay open for information
only.

## Known gaps (2026-12-08 review)

Neither case below counts toward parity, here or in any other note.

### `E_ab78`: terrain E, features 7 and 8 drawn together

- **Difference.** All 123 of 123 modified px differ from the reference export
  pair (`ref/E_ab78/mod_a.tif`, `mod_b.tif`), by up to 5.5 ft; 0 mask
  differences (`sweep_r6.log`, label `E_ab78:r6`). The pair agree, so the
  repeat-export rule excludes nothing (`unstable_excluded: 0`).
- **Native repeat receipts.** Five retained HEC-RAS 7.0.1 exports of the same
  window, each with its `.receipt.json`, under `ref/E_ab78/` in the parity
  workspace (SHA-256 of the TIFFs):

  | Export | SHA-256 | Pixels differing from `mod_a` (of 123 modified) | Max |
  |---|---|---:|---:|
  | `mod_a.tif` | `0758fd76533b521007fc4d95c1b4d30f0594869bd4161017a444567205166e40` | — | — |
  | `mod_b.tif` | `0758fd76533b521007fc4d95c1b4d30f0594869bd4161017a444567205166e40` | 0 | 0 |
  | `mod_c.tif` | `87f52a7e9a19820c4e4ce1e76ce3505a2446419a53fbc9ea8ddc536254ebe515` | 123 | 5.5 ft |
  | `mod_d.tif` | `0f230888d803d6614276ddebdb4ae1f8a6584febf72704201c13edeb5cb7938a` | 123 | 4.96875 ft |
  | `mod_e.tif` | `87f52a7e9a19820c4e4ce1e76ce3505a2446419a53fbc9ea8ddc536254ebe515` | 123 | 5.5 ft |

  The base exports `base_a.tif` and `base_b.tif` are identical
  (`8995daeb3994a5d8d2329cda7437c0a4b85526416145b53868b01b5df4d9b12e`).
  Identical inputs gave three different native answers on exactly the
  modified pixels. The engine output of this branch (2026-12-08 build) equals `mod_c` and `mod_e` on every pixel of the window, differs from `mod_d` on 56 px (max 0.71875 ft), and from `mod_a`/`mod_b` on the 123 modified px.
- **Cause.** The repeats measure native non-repeatability on this window,
  consistent with the control-point polygon race (native defect N-1). The
  repeats do not identify which native answer is correct, and the parity
  harness compares against the `mod_a`/`mod_b` pair only. The case therefore
  stays a known gap, not parity, until a deterministic native reference (or a
  harness that scores every retained repeat) exists.

### Terrain E whole terrain (`E_full`): an envelope, not exact

- **Bound: <= 0.03125 ft** (one 1/32 ft step). 0 mask differences and 2 value
  differences out of 507,146 modified and 763,151,308 valid px
  (1,138,828,365 px; 952 px where the two reference exports differ
  excluded; `sweep_r6.log`, label `E_full:r6`).
- Both differences are the inner-bend ties on levee side slopes (pixels
  24127, 11789 and 24756, 12433), accepted on 2026-11-28 as a documented
  known difference. They are reported as an envelope, not as exact parity.
