# Terrain-sampled polygon boundary staging audit

Audit baseline: `956068c`, 2026-11-28. This is a dependency audit, not native
qualification or an implementation of terrain-sampled polygon boundaries.

## Existing interfaces

`terrain_mods::polygon_tin` receives polygon geometry, layer control points,
length units, layer name and the release's `samples_boundaries` flag. It has no
source terrain or stored stitch sampler. Perimeter control points take precedence;
without them, 6.6 refuses terrain sampling even if a stored profile is supplied.
The newer rule uses a nonempty stored profile and otherwise refuses. Preserve
these refusals until station generation and elevation sampling are established.

`effective_terrain::Request` already carries sources in highest-first priority,
their original float32 TIFF paths, and level-0 masks (`|u1 [tiles,65536]`). Its
optional `StitchTin` describes original HDF points (`<f8 [n,4]`, x/y/z/cell size)
and triangles (`<i4 [m,3]`). These descriptors are validated for shape but are
not consumed by the terrain computation; export and stored-map reports explicitly
say `used: false`. Supplying them does not enable polygon perimeter sampling.

Export-TIN gap filling is a separate reconstruction. The stored-map basis copies
source cells and applies modifications; selecting that basis does not connect a
stored stitch sampler to polygon preparation either. Boundary contour modules
consume stitch geometry for inundation contours, not modification profiles, and
do not establish the missing sampling semantics.

## Required staging and evidence

Commander must preserve original source order, TIFF identity/grid, level-0 masks,
stored stitch point and triangle order, CRS and units, complete layer/feature
order, polygon ring order, control points, stored profiles and explicit release.
The schema-2 modification count must still equal the supplied layer count.
The presence of those descriptors alone does not establish their sufficiency:
native evidence must resolve sample stations, seam priority, gaps/nodata,
duplicate stations, filtering and arithmetic before a sampler is connected.
Any new retained arrays and worker scratch require admission before reads.

The inspected Commander terrain API exposes explicit native terrain export and
native profile queries. Profile queries include modifications, so their output
cannot be assumed to be the base perimeter profile used during construction.
Reference generation must use copies and record precisely which layers were
enabled. The inspected Commander checkout did not expose the effective-terrain
wire staging fields in its Python sources; the exact staging checkout/revision
remains a dependency rather than an assumed available integration.

A subsequent inspection of a separate historical Commander baseline found
`ras_commander/fim/_effective_terrain.py::stage`: it writes source masks and
stored stitch points/triangles in the expected shapes. That module selects
schema/method `/1` and explicitly refuses modified terrains. This establishes
existing base-terrain staging machinery, but not the current schema-2 layer
reader or a qualified polygon boundary sampler. Recover the schema-2 staging
revision before treating the end-to-end modification path as integrated.

Further branch-history recovery identified Commander commit
`7b6be04ec25ec51457ef87ea60cb2b96a93f0220` on
`feat/fim-effective-terrain-modifications`. Its `_effective_terrain.py` stages
source masks and stored stitch descriptors, invokes `_terrain_mods.read_layers`,
and submits schema 2 with `modification_layers` and their count. The branch also
contains `tests/test_fim_terrain_mods.py`. This resolves the historical staging
revision search, not its current-release integration or missing-form qualification.
Inspect and test that reader against the current Rust fields before reusing it.

Qualification needs original and repeated native exports with release/options,
input hashes and complete layer inventories, including all 229 D layers and all
six E layers. Reduced-layer exports are diagnostic only. Synthetic references
must distinguish source seams, stored stitch triangles, gaps, tile boundaries,
overlapping modifications and 6.6 sampling despite an available stored profile.

## Discovery result

Inspection of local research, prototype, large-corpus and relocated workspace
directories found other terrain probes and hydraulic mapping references, but
did not identify the A–E/B1–B4 corpus key or original polygon-boundary reference
artifacts. This is a bounded search result, not evidence that the corpus is
absent. No native export was executed and no mask/bit qualification resulted.
No refusal or capability flag was changed. Fixture recovery remains a blocking
dependency; the recovered Commander staging revision needs compatibility testing.

## Replacement fixture results, 2026-11-28

Current Commander main at `4baa6268dbde47d4ca560ce1b434b5baf5f84446`
stages supported schema-2 layers and refuses the missing sampled-boundary
form. The focused Commander suite passed 149 tests with two skips. The
[qualification matrix](terrain-qualification.md#replacement-synthetic-corpus-2026-11-28)
records its end-to-end results through the installed Windows wheel.

On two single-source, 4-ft fixtures, profiles captured before rasterization
expose 1,250 raw rows and 925 unique Float32 station/elevation pairs each.
A prototype reproduced all 925 pairs on each fixture. Stations come from
perimeter vertices, crossings of pixel-center grid lines, and crossings of
both diagonal families of the four-triangle interpolation blocks. Accumulate
station in binary64 before converting to binary32.

Intermediate captures from HEC-RAS 6.6 split source profiles at tile runs
on the pixel-center lattice. Filtering at 0.01 ft per tile and ring edge
reproduced all 39 ramp and 866 nonseparable intermediate rows. Sorting by
station and filtering again yielded all 31 and 860 unique perimeter
stations, respectively. The mixed-resolution fixture distinguished binary64
cross-product distance from binary32 in the first filter. The engine's
existing stored-profile filter uses different arithmetic and must be
skipped after native terrain sampling.

On the mixed-source fixture, a same-path edit raised only the stored stitch
point elevations by 128 ft. Native base exports were bit-identical before
and after the edit on both releases. The modified exports differed in 1,300
valid cells with identical masks. Twelve raw profile rows rose by 128 ft
at stitch triangles, including stations shared with unshifted source samples.
The fine source supplied all sampled rows in the core overlap. The coarse
nodata hole contained no raw sample stations.

The mixed-source prototype reproduced all 1,515 raw rows as a multiset, both
before and after the stitch elevation edit. It used binary64 interpolation
fractions, retained source-block endpoint repeats, and consolidated internal
stitch edges with identical station/elevation pairs. The raised-stitch case
distinguished equal-station rows that a stable Float32 station sort would
order differently from Native Mapper. The multiset result excludes this
order difference.

In the mixed-source captures, the direct polygon profile retained the first
row per Float32 station after filtering, with four repeated ring junctions in
6.6. The raised stitch case included six unequal duplicate-station pairs in
the filtered public profile. Preserve duplicate rows through the filter until
the native ordering is established. HDF point order, triangle order, source
priority, masks, and both releases' profile behavior matter to the sampler.

The experimental Rust implementation visits source render blocks in source
priority order, stages filtered tile/edge profiles, appends stored stitch
samples, sorts with the legacy CLR station ordering, and filters before
deduplicating stations. It samples pristine source inputs, including when a
different modification has already been applied.

Fractional cell sizes and a perimeter lying on a block axis remain open
qualification cases. The current perimeter prototype projects onto the source's
uniform cell lattice. The base terrain path recomputes the tile lattice and can
choose another block on a near tie. Native probes need to establish the perimeter
rule for those coordinates before any production capability is advertised.
