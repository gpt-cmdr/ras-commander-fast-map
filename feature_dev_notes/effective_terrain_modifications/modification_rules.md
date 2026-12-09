# Modification rules

References: `RasTerrain.export_rasmapper_terrain(downsample_factor=1,
rasterize_modifications=True)`, HEC-RAS 7.0.1, on project copies. Ground lines
and ellipses now follow RasMapperLib 7.0.1's export arithmetic as described by
an interoperability study (prose findings only; no vendor code used or copied).
Polygons keep the fitted T14 rule.

Notation: Hi = SetIfHigher, Lo = SetIfLower, Set = SetValue. A ground line is
`Type=Levee` with `Subtype=Levee|Channel`; RAS Mapper ignores any other Type (a
layer written as `Type=Channel` leaves the export equal to the base export).

## General behaviour

- **The `.rasmap` `Checked` state is ignored by the export.** Every layer in the
  terrain HDF is applied (corpus A with layers unchecked equals all checked), and
  an HDF layer the `.rasmap` does not list is applied too.
- **Order:** layers stable-sorted by ascending Priority and applied in reverse,
  so Priority 0 is applied last and wins (synthetic W4: a Lo channel at
  Priority 0 cuts a 700 ft Set pad at Priority 1). Ground lines and ellipses
  in stored (ID) order; polygons per output tile in the layer's spatial-index
  order (below); each feature sees the result of the previous one.
- **Polygon order (spatial index):** `max(1, min(4096, round_half_even(n/32)))`
  bins over the union of the feature boxes (n counts every feature): rows =
  floor(sqrt(bins / aspect)), columns = floor(that root x aspect), square
  cells 1.01 x max(dy / rows, dx / columns), centred on the union. A feature is
  listed by its box in every bin it touches, so each bin lists IDs ascending.
  Each output tile visits the bins over its extent row by row from the top,
  columns left to right, and keeps each polygon's first appearance. Under 48
  polygons there is one bin: ID order. Synthetic 7.0.1 exports (64 polygons in
  two stacked bins; 96 in three bins in a row, one box edge between the 1.00
  and 1.01 bin boundaries): 0 differences. A polygon's TIN is built when a
  tile first draws it.
- **Combine, binary32:** a nodata terrain pixel takes the modification value;
  Set replaces; Hi / Lo replace when strictly higher / lower. Add would be
  terrain + modification on the unrounded terrain (not reproduced).
- **Rounding:** binary32, then 1/32 ties to even. RAS Mapper rounds once when it
  writes; for Set / Hi / Lo rounding after every feature gives the same result.
- **Per output tile:** the export rasterizes modifications per 256-pixel output
  tile, after the export TIN, with that tile's recomputed pixel geometry.

## Per type

| Type | Rule | Qualification | Status |
|---|---|---|---|
| Ground line, no System Name, Hi / Lo / Set | Ribbon TIN per feature. Profile: binary32 stations shifted to start at 0, clamped to the length when more than 0.01 beyond it (corpus L keeps one 0.00045 ft beyond; terrain E clamps one 32.3 ft beyond; the study's strict test, no tolerance, breaks L's 3 tie pixels: round 5), first value per station; every segment longer than 100 ft (100/3.281 m) adds stations every 100 from a running start that only advances over such long segments; the length is appended when the last station is more than 0.01 short; RAS Mapper's binary32 linear query (slope first), clamped at both ends. Offset lines: toes at Max Reach/2, ridges at Top Width/2, M = centerline station; joints meet at the offset-segment intersection (M averaged) or get the previous end, an arc (split while chord-mid/r < 0.95) and the next start; square ends; self-intersections trimmed; profile stations injected by M fraction. Centre/ridge z = profile, toe z = profile -/+ (MaxReach/2 - TopWidth/2)/slope (H:V, 0 read as 0.001). Five ribbons zipped by the shorter diagonal (not Delaunay); export rasterizer per tile, last triangle wins, clockwise triangles draw nothing. | Real A, B1-B4: no difference inside any footprint (B2 443 -> 0, B1 3 -> 0). Synthetic (blank System Name): channel 22.5 km, levee 21.2 km, combined case: 0 modified px; sharp bends/short segments/crossings/hairpin: 2 of 8,935 at 1/32 ft; short-segment levees: 0 of 2,384; Set: 0 of 5,282 | supported |
| Ground line, Max Reach <= Top Width | Same rule: the toes fold inside the ridges and their strips draw nothing; the crest remains. | Synthetic, 3 features (one with Max Reach = Top Width, one Lo): 0 of 1,325 | supported |
| Ground line, Top Width or Max Reach <= 0 | No change (RAS Mapper builds no TIN). | traced, not measured | supported |
| Ground line, NaN template or negative slope | A NaN Max Reach draws nothing (also with every template value NaN); a NaN slope is read as 3; a negative slope is used as is, so that toe lies on the other side of the crest. A NaN Top Width with a finite Max Reach makes the RAS Mapper export fail. | Synthetic: all-NaN feature skipped and the next feature in its layer drawn; NaN slopes 0 of 625; NaN Max Reach 0 px drawn; negative-slope channel 0 of 910 px | supported; NaN Top Width with finite Max Reach refused |
| Ground line without a profile, no control point in the layer | RAS Mapper's default profile: the unmodified terrain at the first and last vertex (render blocks, binary32, then the stored stitch TIN where no source answers) at stations 0 and the length, **not densified**. A template that draws nothing needs no profile; an end on no data is refused. 7.0.1 rule only. | Real Real terrain K (130 of 806 channels without a profile): seven windows, 400 modified px, 0 differences | supported (7.0.1); refused for named features; under 6.6 and 6.7 refused by default (6.6 compatibility path below) |
| Ground line with control points (unnamed) | The layer's points within the feature's Elev Pt Tolerance of the centerline set the profile at the station of their nearest centerline point (full search, first segment at the smallest distance; distance to the clamped nearest point, inclusive), after the stored stations so they win, in the order of RAS Mapper's control-point quadtree query (box = centerline extent + 2 x tolerance; the last point at a shared station wins); with no stored profile the ends take the elevation of the first and last such point (by station). Densification as usual. | Synthetic: stored profile + points, points only, beyond-tolerance point: 1 of 2,499 px at 1/32 ft; real E: a 14-feature layer with 2,862 points, 2 px at 1/32 ft (28 shared-station overwrites; the quadtree order picks the export's point at all of them) | supported |
| Ground line with a System Name (also a lone feature), Hi / Lo / Set | RAS Mapper's system path. **Joining:** in feature-ID order an unassigned named feature starts a system; same-name features with equal elevation type and Elev Pt Tolerance whose end is within 60 ft of the system's first point are prepended, those whose start is within 60 ft of its last point appended (nearest first). Centerline = members' vertices concatenated. **Profile:** member profiles concatenated with stations offset by the running last station; each member's first point becomes a control cross section (template of that member; Max Reach <= 0 read as 2 x Top Width) entered before the stored stations, so at a junction the next feature's start elevation wins and the previous feature's end elevation is dropped; densification every 100 ft (30.48 m SI); a closing cross section at the system end. **Sections:** cross-section lines perpendicular to the chord half a reach up and down the centerline carry the trapezoid (Top Width = Max Reach narrowed by 0.01); a changing template with Transition Percent > 0 ends its section Top Width x Transition Percent early and that station enters the centre profile (NaN: nothing); toe and ridge stream lines grown from the centerline to the cross-section points in 4-16 lateral steps (resample, smooth cubic blend, Douglas-Peucker, crossing trims); template values interpolated by station for the toe z. Same ribbon TIN and rasterizer; drawn once at the highest member feature ID. | Writer cases W3, W3n, W4, M2: 0 modified px differ (were 1,505-1,507 and 159 px, max 1,032 and 77 ft, under the unnamed rule). Synthetic systems: 3 joined channels with a 20 ft gap, Transition Percent 0 / 0.5 and a lone NaN-transition channel: 1 of 7,118 at 1/32 ft; levee systems split by elevation type, Transition Percent 1, a profile starting at station 10, SetValue members: 0 of 2,494; SetValue channel system in scrambled feature order: 0 of 4,567. Real C: a 3-feature system and two lone named features in two layers, 0 differences | supported |
| Ground line, Add | Terrain plus the template surface in binary32 on the unrounded terrain (the mosaic and export TIN now hold binary32 values; rounding to 1/32 happens once after every modification, as the TIFF writer does). | Synthetic Add levee (in G1): exact; real C: the Add levee layer, no difference | supported |
| Ground line with consecutive repeated vertices | Drawn as the line without the repeats; a line with one distinct vertex is refused. | Real L: three windows around culvert channels with 1-4 zero-length segments, 1,168 modified px, 0 differences | supported |
| Named ground line with control points or a NaN template | System path with control points not traced. | — | refused |
| Polygon, constant (Generate Boundary Elevations = 0), one ring | Pixel centre inside (even-odd), constant `Elevation Value`; a stored profile is **ignored**. | B: 108 px and 722 px; C: 10,759 / 17,828 / 6,626 px; synthetic W1/M1 46,8xx px: all 0 diff | supported (Set/Hi/Lo) |
| Polygon with a control point inside, or with boundary elevations (gen = 1) from perimeter control points or a stored profile, Set / Hi / Lo / Add | Perimeter TIN. Profile: with gen = 1, the layer's points within Elev Pt Tolerance of the perimeter (at their nearest perimeter station, first per station in the layer's control-point quadtree query order, box = polygon extent + 2 x tolerance); without such points the stored perimeter profile; with gen = 0 the constant Elevation Value. Douglas-Peucker filter at 0.01 ft (binary32 points, cross product in binary64). Perimeter points: the ring with the profile's stations injected and z from the profile; points before the first or after the last station interpolate across the ring start. TIN: the export TIN's Delaunay factory at 0.1 ft (binary32 widened): extent of perimeter and mass points (at least 10 x tolerance, 1:8) widened to three times the perimeter's extent, perimeter points, then the points inside the polygon as mass points (inserted in the same query order), perimeter enforced (an edge that fails stops the enforcement, as in RAS Mapper), triangles touching the super polygon deleted and the deletion flooded across non-perimeter edges. Rasterized per output tile, combined over the cells holding the polygon's extent. | Synthetic: interior points 0 of 2,500; stored profile 2 of 4,080 at 1/32 ft; three perimeter points 0 of 1,225; one perimeter point 0 of 2,500; Add 0 of 2,500; real C: 7 boundary-elevation polygons, no difference; real D: 202 boundary-elevation polygon layers with perimeter control points, 3 px at 1/32 ft | supported |
| Polygon with boundary elevations sampled from the terrain (gen = 1, no stored profile, no perimeter control point) | RAS Mapper's terrain profiler on the closed ring, without modifications (`src/terrain_profile.rs`): per source in priority order, segments binned to render-block tiles in first-touch order; per tile and segment the end points (four-triangle rule, binary32) and the crossings with the eight fan edges of every valid render block, each piece sorted (.NET introsort) and Douglas-Peucker thinned at 0.01 (cross product in binary64); the stored stitch TIN's profile (tolerance 0) appended; end stations (0 and the ring length when missing by > 0.001), sort, thin at 0.01 (in any units). Then as a stored profile (sort, filter 0.01 ft / 0.003048 m, perimeter TIN). 7.0.1 rule only. | Real E: 9 polygons (7 SetValue, 2 SetIfHigher), 4,776 px: 0 differences. Bald Eagle copy (20 / 36.5 ft sources, stitch TIN), three 1,900 ft polygons and one with the sampled profile stored: 0 of 2,441 modified px (were 27, 154, 372 and 162 with binary32 cross products). Real L: a whole 1,100 ft polygon, 225,638 px, 0 differences | supported (7.0.1); under 6.6 and 6.7 refused by default (explicit-sampling compatibility path below) |
| Polygon with shape Z | Vertex z storage not measured (a third point column makes RAS Mapper skip the layer). | — | refused |
| Multi-part polygon (an interior ring or several parts), any elevation form | RAS Mapper does not keep holes. It joins the feature's parts into one ring for its perimeter TIN. Holes and islands are filled in every winding and overlapping parts are joined. Disjoint parts and a leading hole ring leave triangulation artefacts (filled wedges, missing notches) that depend on part order and placement. See below. | Bald Eagle copy, 6.6 and 7.0.1: even-odd fill differed by 70-467 px per case | **refused** in `validate`, before any read or write; rare, such a terrain goes to RAS Mapper |
| Ellipse / circle, any rotation | Output-tile pixel centre: circle (equal radii) distance <= radius; ellipse `(c dx + s dy)^2/rx^2 + (s dx - c dy)^2/ry^2 <= 1`, c, s = cos, sin(-rotation in degrees). **Inclusive.** A positive rotation turns the RadiusX axis **clockwise** in map view (y up). | A: 86 px, 0 diff; synthetic five ellipses (exact circle boundary, rotations 0, 30, -63.5, 90): 0 of 1,005; Bald Eagle copy, eight rotations, 6.6 and 7.0.1: 0 of 2,889 (see below) | supported |

### Compatibility paths (outside the default qualification)

These paths keep 6.6 requests drawing forms that the default rules above
refuse. They are not part of any release's default-form qualification, and
`supported_forms` does not list 6.6 or 6.7 for these forms.

- **6.6 short profiles (`short_profiles`).** An unnamed ground line without a
  profile, in a layer without control points, in feet, on a schema-2 export
  with one source (no base overview), no `grid` and no downsample factor
  (factor 1): both end elevations come from the level-0 render blocks of
  that source and form a stored two-station profile, densified as usual. A
  one-station stored profile is a constant. This path never reads the
  stitch TIN. Under the 7.0.1 rule the terrain profiler's default profile
  applies instead.
- **Explicit boundary sampling (`sample_terrain_boundaries`).** A schema-2
  export request (export basis) may set `sample_terrain_boundaries: true`.
  Terrain-sampled polygon boundaries then come from the explicit sampler
  (level-0 sources and the stored stitch TIN) under any rule, including 6.6
  and 6.7. The field is experimental (`qualified: false` in the method
  record). Under 7.0.1, ground lines without a profile still take the terrain
  profiler's default profile; only polygons use the explicit sampler.

## Advertised forms (`effective_terrain.supported_forms`)

`ras2fim-batch method` lists the forms above under
`effective_terrain.supported_forms` (schema
`rasmapper-effective-terrain-forms/1`, `terrain_mods::forms_record`), so a
caller can lift its own refusal of a form without inferring it from the
engine version. Each entry in `forms` is keyed by a stable identifier (never
reused for another form; a form whose rule changes gets a new identifier) and
carries `kind`, `summary` and, for `kind: "modification"`, `hecras_rules`:
the `hecras_version` rules (`6.6`, `6.7`, `7.0.1`) under which the engine draws
the form and it was qualified. `kind: "source"` concerns the terrain sources,
not a layer, and does not depend on the rule. A caller lifts a refusal only
when the form is listed with the request's rule. An engine without
`supported_forms` predates it (0.22.0 and earlier): assume none of the forms
0.22.0 refused.

| Identifier | Kind | Rules | Form (table above) |
|---|---|---|---|
| `ground_line_stored_profile` | modification | 6.6, 6.7, 7.0.1 | unnamed ground line with a stored profile |
| `ground_line_control_points` | modification | 6.6, 6.7, 7.0.1 | unnamed ground line with control points |
| `named_ground_line_system` | modification | 7.0.1 | ground line with a System Name |
| `default_ground_line_profile` | modification | 7.0.1 | ground line without a profile, no control point in the layer |
| `repeated_ground_line_vertices` | modification | 7.0.1 | ground line with consecutive repeated vertices (the engine drops repeats under every rule; qualified on 7.0.1 exports only) |
| `polygon_constant` | modification | 6.6, 6.7, 7.0.1 | constant one-ring polygon |
| `polygon_interior_control_points` | modification | 6.6, 6.7, 7.0.1 | polygon with a control point inside |
| `perimeter_control_point_boundary` | modification | 6.6, 6.7, 7.0.1 | boundary elevations from perimeter control points |
| `stored_profile_boundary` | modification | 6.7, 7.0.1 | boundary elevations from a stored perimeter profile |
| `terrain_sampled_boundary` | modification | 7.0.1 | boundary elevations sampled from the terrain |
| `ellipse` | modification | 6.6, 6.7, 7.0.1 | ellipse / circle |
| `pinned_nad83_realization_source` | source | — | a source in another NAD83 realization pinned by `caller_verified_wkt` |

Elevation types, templates and the refusals in the table above still apply
within each form. `advertised_rules_match_the_engine` checks the rule-gated
modification forms against the engine.

## HEC-RAS 6.6 (`hecras_version: "6.6"`)

Exports with HEC-RAS 6.6 of the synthetic cases, against 7.0.1: identical base
terrain; identical modifications for unnamed ground lines (bends, short
segments, SetValue, narrow templates, control points, Add, NaN and negative
templates), constant polygons and ellipses. Different: ground lines whose Max
Reach is not wider than one cell are not drawn (15 and 20 ft on 20 ft cells:
skipped; 25 and 40 ft: drawn as in 7.0.1); named systems (486-990 px apart);
a boundary-elevation polygon with a stored profile (6.6 samples the terrain,
4,080 px apart; perimeter control points give the same profile as 7.0.1). The
engine follows 6.6 for the narrow skip (per output tile, Max Reach / cell <= 1)
and refuses the two other forms. Under 6.6 every accepted synthetic case
matches (2 of 8,935 and 1 of 2,499 px at 1/32 ft, the rest exact).

## Release labels and the 6.7 rule (per-release qualification, 2026-11-12)

`hecras_version` names a HEC-RAS release; the engine maps it to a rule and
refuses any release that is not listed (`effective_terrain.hecras_versions`).
RAS Mapper exports of 6.6, 6.7 Beta 4/5, 7.0, 7.0.1 and 7.0.2 (two repeats
each, identical) fall into three families, every modified export identical
within a family:

| Releases | Rule | Differs from the 7.0.1 rule |
|---|---|---|
| 7.0, 7.0.1, 7.0.2 | `7.0.1` | — |
| 6.7 Beta 4, 6.7 Beta 5 | `6.7` | narrow ground lines not drawn (as 6.6); named systems refused (6.7's 3-member channel system differs by 281 px from 7.0+); boundary elevations without a perimeter control point use the stored profile (as 7.0+, unlike 6.6) |
| 6.6 | `6.6` | as 6.7, and boundary elevations without a perimeter control point refused (6.6 samples the terrain) |

Under each release's rule, every accepted layer of the synthetic, Bald Eagle
and Helena cases matched both exports with 0 mask and 0 value differences
(6.6: 18 of 26 synthetic forms; 6.7: 23, including the five stored-profile
boundary polygons; 7.0.x: 26), including five polygons whose boundary comes
only from perimeter control points written by ras-commander's writer.
HEC-RAS 6.5 and earlier match neither rule (ground lines with control points
from 6.5; base interpolation at non-integer cell sizes, named systems and
ground lines below), so they are refused.

## Multi-part polygons and ellipse rotation (HEC-RAS 6.6 and 7.0.1)

This check follows the ras-commander notebook 321 writer round trip, where RAS
Mapper filled a written polygon's interior ring and turned `rotation=30`
clockwise. The cases are on a copy of Bald Eagle Creek (`Terrain50`, 20 ft),
written with ras-commander's `RasTerrainModWriter`: eight constant SetValue
polygon layers (outer 660 ft squares, holes 260 ft) and one SetValue ellipse
layer (420 x 110 ft). References: `export_rasmapper_terrain` over a 6,000 ft
square `extent` with `downsample_factor=1`, base and modified, each exported
twice. The repeats are identical, so no pixel is excluded. The engine ran a
schema 2 request built from `read_layers`, with the same `extent` (300 x 300
px). The base matches exactly outside the cases. HEC-RAS 6.6 and 7.0.1 exports
are identical pixel for pixel, base and modified.

| Case (parts in stored order) | RAS Mapper (6.6 = 7.0.1) | Even-odd engine (main d129189), mask / value px, 6.6 and 7.0.1 | After |
|---|---|---|---|
| P1 outer CCW, hole CW | hole filled (1,089 px = the full outer square) | 0 / 169 | refused |
| P2 outer CCW, hole CCW | hole filled | 0 / 169 | refused |
| P3 outer CW, hole CCW | hole filled | 0 / 169 | refused |
| P4 outer CW, hole CW | hole filled | 0 / 169 | refused |
| P5 two disjoint squares | both squares, plus a filled wedge between them and a missing notch in the second | 0 / 70 | refused |
| P6 two overlapping squares | union (overlap filled) | 0 / 220 | refused |
| P7 hole ring first, then outer | outer filled except a 298 px triangular wedge below the hole | 0 / 467 | refused |
| P8 outer, hole, island | everything filled | 0 / 336 | refused |

The rule found: RAS Mapper treats all of a feature's points as **one ring** and
draws that ring through its perimeter TIN. Flood deletion stops at every
perimeter edge, so every enclosed region is kept. An engine variant that did
the same (the engine's perimeter TIN on the joined ring) matched P1-P4, P6 and
P8 with 0 differences in both versions. It did not match P5 (70 px) or P7 (298
px, exactly RAS Mapper's unfilled wedge). Those artefacts come from RAS
Mapper's constraint enforcement on the joined ring's bridge edges and repeated
vertices, which was not reproduced. The engine therefore **refuses** any
polygon with more than one ring, in `validate`, before any read or write and
under both versions. It no longer draws holes that RAS Mapper does not draw.
A polygon with a hole drawn natively in RAS Mapper was not tested. The refusal
applies to the stored layout (more than one `Polygon Parts` entry for the
feature), however the polygon was authored.

This is a rare case. No terrain in the qualification corpora, the
ras-commander writers or the engine fixtures is known to hold a multi-part
modification polygon (ras-commander's writers emit one ring per feature).
The project engineer decided on 2026-11-11 to refuse it rather than look
further: a terrain holding one goes to RAS Mapper. ras-commander's
`read_layers` refuses the form up front with a reason, so callers such as
ras2cng route that terrain to the RAS Mapper export without asking the engine.

| Ellipse rotation (degrees) | 0 | 30 | 90 | -30 | 45 | 150 | 120 | -63.5 |
|---|---|---|---|---|---|---|---|---|
| RAS Mapper modified px (6.6 = 7.0.1) | 359 | 362 | 363 | 359 | 361 | 359 | 361 | 365 |
| Engine mask / value px, before and after (both versions) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| Footprint mismatch if rotation were counter-clockwise | 0 | 453 | 0 | 453 | 487 | 453 | 453 | 444 |

The engine's `sin(-rotation)` already turns the RadiusX axis clockwise in map
view, as RAS Mapper does, so no change was needed. The unit test
`positive_rotation_turns_the_ellipse_clockwise` now pins the direction.

## Real terrains (whole terrain vs export a, pixels where two exports differ excluded)

| Terrain | Before (fitted rule): mask / value / max | After: mask / value / max | Inside footprints after |
|---|---|---|---|
| A | 0 / 322 / 0.53 ft | 0 / 322 / 0.53 ft | 0 (the 39 "modified" px lie outside every footprint, where the base and modified exports' gap fills differ) |
| B1 | 2 / 3 / 1/32 ft | 2 / 0 / 0 | 0 |
| B2 | 2 / 443 / 1.47 ft (439 on modified px) | 2 / 0 / 0 | 0 |
| B3 | 2 / 0 / 0 | 2 / 0 / 0 | 0 |
| B4 | 0 / 0 / 0 | 0 / 0 / 0 | 0 |

Real terrain C (2 ft, 4 sources).
Scope: an HDF copy reduced to the 10 accepted layers (3 constant polygon
layers; 7 ground-line layers with 44 features, among them the named systems
one 3-feature system and named features that stay alone after joining, and a
SetValue channel layer; many slopes of 0 and Max Reach =
Top Width). Removed: an Add levee, polygons with boundary elevations, and a
levee layer with a NaN template. Two base and two modified exports of the
copy, which agree with each other. Before this change the named layers were
refused.

| Scope | Pixels | Mask | Value | Max |
|---|---|---|---|---|
| Whole terrain, source extent | 379.0M | 0 | 4 | 1/32 ft |
| Whole terrain, export grid (674.6M px; 73 modified pixels lie beyond the sources) | 674.6M | 0 | 4 | 1/32 ft |
| Each layer's footprint (engine run with the layer alone) | 0.4M | 0 | 0, except 1 in the SetValue channel layer | 1/32 ft |

The engine's base equals base export a on C.

With control points, boundary elevations, Add and NaN templates supported,
terrain C needs no reduction: all 13 layers, two modified exports (which
agree) against the earlier two base exports: 0 mask and 4 value differences
at 1/32 ft in 379.0M px (three lie outside every feature's extent).

Real terrain E (3 ft, 1.14G px; one source). Scope: an HDF copy without its
polygon layer whose boundary elevations are sampled from the terrain; kept:
a 14-feature levee layer with 2,862 control points (Hi and Set), SetIfHigher
levee layers, a channel and a constant polygon layer. Two base and two
modified exports, which agree with each other: 0 mask and 3 value differences, all at 1/32 ft and all inside the control-point levee layer; no pixel differs outside the modifications.

Real terrain D (one source, 924.6M px). Scope: an HDF copy without the one polygon layer whose
boundary elevations are sampled from the terrain; kept: 228 layers (202
boundary-elevation SetValue polygon layers with perimeter control points, 20
channel layers with control points, levees, channels, an ellipse layer). Two
base and two modified exports, which agree with each other: 0 mask and 3 value differences, all at 1/32 ft and all inside boundary-elevation polygons; no pixel differs outside the modifications.

The remaining mask pixels are not near any feature (base export-TIN pixels).

### How the ground-line rule was found

- T07-T14 fitted a triangulated template (bevel/miter joints, Delaunay quad
  diagonals, max/min overlap). It matched most corpora but left B2's
  channel/levee crossing (433-443 px) and the writer channel (1,502 px).
- The study's prose (offset lines with M, arc joints, trims, M-fraction
  injection, ribbon zipper, last-wins) was implemented from the description.
  Offset lines, M injection and the ribbon TIN were then checked against
  RasMapperLib 7.0.1 called as a black box through pythonnet on the same
  centerline: identical points and triangles; RasMapperLib's own rasterizer on
  that TIN gives the engine's pixels exactly.
- The writer-authored synthetic cases (W3, W3n, W4, M2) still differed, because
  ras-commander's writer stores `System Name = <layer name>` and RAS Mapper
  sends every named ground line through its system path. With the name blanked
  and the projects re-exported, they match.
- The system path was then implemented from the study's description and
  checked the same way: RasMapperLib's system ribbons for W3 and for terrain
  C's systems, obtained through pythonnet, equal the engine's point for point
  (except the 4 points below), and RasMapperLib's rasterization of its own
  system TIN reproduces the W3 export exactly.

## Open discrepancies (measured, not explained)

0. **RAS Mapper is not repeatable for polygon layers with control points**
   (2026-11-27). With several such polygons in view, repeat exports differ
   (terrain E: up to 10 ft) and sometimes fail in `QuadTree.Insert` under
   `ComputePolygonCtrlPts`; one polygon per layer is repeatable and the
   engine matches it exactly. Five identical exports of one E window gave
   three answers (see `2026-11-native-parity.md`, round 2). Repeat-export
   exclusion covers it only when the repeats disagree. A native defect: the
   engine keeps the single-threaded result. That window (`E_ab78`, 123 px up
   to 5.5 ft against a reference pair that agrees with itself) is a **known
   gap, not parity** (`2026-11-native-parity.md`, "Known gaps").
00. Resolved (round 2): the Bald Eagle perimeter-TIN differences came from
    the 0.01 profile filter, whose cross product RAS Mapper evaluates more
    precisely than binary32.

1. **Binary64 powers.** RasMapperLib computes distances and cubic blends with
   .NET Framework's `Math.Pow` (for example `Pow(x, 0.5)`), which is not
   correctly rounded: it differs from the correctly rounded square root or
   product on about 0.3% of inputs. The engine uses correctly rounded
   arithmetic. On terrain C's 3-feature system this moves 4 stream-line points
   by up to 6e-5 ft; no pixel changed in the measured cases.
2. **Isolated 1/32 ft roundings at exact ties** (2 px of 8,935 on the sharp-bend
   synthetic case, measured before the binary64 profile query; not re-run).
   RAS Mapper rounds the other way; a numeric difference in the last bits.
   Terrain E (rounds 3-4): two levee-slope pixels at inner bends whose
   binary64 TIN value lies about 2e-7 ft above a 1/32 tie, so the binary32
   cast lands on the tie and ties-to-even rounds down. RAS Mapper's writer
   also rounds the binary32 value, so its vertex values must be about one ulp
   higher. The engine's vertex Z values equal the study's expressions bit for
   bit, and five candidate input rules were refuted (round 4). Round 5:
   the study's inner-joint rules (L.2) were already the engine's; Pow-based
   distances and a segment search for the first injected fraction did not
   move them (the search breaks 191 other E pixels). Not changed. The
   whole-terrain result is therefore an **envelope, bound <= 0.03125 ft**
   (0 mask and 2 value differences out of 507,146 modified and 763,151,308
   valid px), not exact parity.
5. Resolved (round 4): **control points sharing a station** are taken in
   RAS Mapper's control-point quadtree query order, the last one winning. On
   terrain E's levee layer this picks the export's point at feature 11's
   start (20.96 ft, not the last stored, 20.97 ft) and keeps the other 27
   shared-station winners.
3. Resolved (round 5): **polygon control-point order.** Interior control
   points are inserted, and the first perimeter point per station is picked,
   in the layer's quadtree query order (polygon extent grown by 2 x Elev Pt
   Tolerance), as for ground lines. No retained case changed; only
   cocircular ties and shared perimeter stations depend on it. RAS Mapper's
   parallel polygon build can race on that tree (native defect N-1); the
   engine keeps the deterministic single-tree answer.
4. **Joining candidates.** RAS Mapper looks for the next feature through a
   spatial index bin around the end point; the engine tests every feature
   within 60 ft. A candidate in a different bin could join in the engine and
   not in RAS Mapper. Not observed.
