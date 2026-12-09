# Roadmap

## Bar for un-parking

The effective terrain may replace the HEC-RAS export for a terrain only when, on the
real corpora, whole terrains (base plus modifications) match the export with an
identical valid mask and identical values, except pixels where RAS Mapper itself
varies between identical exports (shown by repeat exports). Callers keep sending
every modified terrain to RAS Mapper until the user approves a change against this
evidence.

## Status (2026-11-27)

Whole terrains with all modification layers, HEC-RAS 7.0.1, pixels where repeat
exports disagree excluded. A–D were not re-exported in this round (their
references are on the offline build host); their rows are the
2026-11-11 results. This branch changes them only where a layer samples the
terrain, holds 48 or more overlapping polygons, or filters a perimeter profile
at high elevations; D's polygons (perimeter control points) do filter one.

| Terrain | Layers applied | Mask diff | Value diff | Max | Where |
|---|---|---:|---:|---:|---|
| B4 | all | 0 | 0 | 0 | meets the bar |
| B1, B2, B3 | all | 2 | 0 | 0 | export-TIN gap-fill edges |
| A | all | 0 | 322 | 0.53 ft | export-TIN cocircular ties (hash order); 39 on modified pixels |
| C | 13 of 13 | 0 | 4 | 1/32 ft | |
| D | 228 of 229 (2026-11-11) | 0 | 3 | 1/32 ft | the 229th (boundary from the terrain) is now drawn but not re-qualified |
| **E** | **6 of 6** (whole terrain, round 6) | 0 | 2 | 0.03125 ft | an envelope (<= 0.03125 ft), not exact: 2 of 507,146 modified px (763,151,308 valid), the two inner-bend ties; 952 px where the two exports differ excluded (RAS Mapper's control-point polygon race) |
| K (806 channels, 130 without a profile) | 1 of 1, seven windows, 1.9M px | 0 | 0 | 0 | |
| L (9 layers, 8 sources) | windows (2026-11-27), the caller's two refusals lifted: five with all 9 layers, three with the repeated-vertex layer, one base | 0 | 3 | 1/32 ft | 1.61M px, 485,429 modified; the 3 in one long channel's window |
| Bald Eagle synthetic polygons | 4 cases | 0 | 0 | 0 | were 27-372 px, up to 5.06 ft |

Known gaps (not parity):
- **`E_ab78`** (terrain E, features 7 and 8 drawn together): 123 of 123
  modified px differ, by up to 5.5 ft, from a reference pair that agrees with
  itself. Three further native repeats disagree with that pair on the same
  pixels (`2026-11-native-parity.md`, "Known gaps"). Not counted toward
  parity.
- **E whole terrain:** an envelope of <= 0.03125 ft (2 inner-bend ties), not
  exact parity.

Done: the base rule, control points, boundary-elevation polygons (control
points, stored profiles, and now profiles sampled from the terrain), named and
joined ground lines, ground lines without a profile, SetValue/Add, Max Reach <=
Top Width, rotated ellipses, NaN templates and negative slopes, the HEC-RAS
6.6/6.7 rules. Contract `/2` is advertised.

## Remaining work, in order of payoff

1. Done (round 2): perimeter TINs on long densely injected edges, polygon
   spatial-index order, repeated ground-line vertices, a source in another
   EPSG code pinned by the caller.
2. **Callers.** Commander's `read_layers` must send the new fields
   (`modification_rules.md`), and must stop refusing terrain-sampled boundaries
   and ground lines without a profile (7.0.1 rule) once an engine release
   supports them; it must also stop refusing repeated ground-line vertices,
   and may pin a source whose CRS differs from the first source's only in
   the NAD83 realization (same projection and units), which RAS Mapper draws
   unchanged; ras2cng's policy check still sends every modified terrain to
   RAS Mapper and must be changed explicitly.
3. **Shape-Z and multi-part polygons** (RAS Mapper joins the parts into one
   perimeter-TIN ring; reproducing its artefacts for disjoint parts and a
   leading hole ring needs its constraint enforcement on that ring). **Named ground lines with control points or
   NaN templates, and under 6.6.** No corpus needs them yet.
4. **Export-TIN ties on A.** They move with RAS Mapper's hash seed, so a fixed
   order cannot reproduce every export.
5. **Memory.** Write strips instead of holding the grid.
6. **Boundaries.** Rust inundation boundaries need a single-source terrain HDF;
   emitting one from the effective terrain was not attempted.
7. **Untested:** downsample factors 2/4/8 and `extent` against the export; HEC-RAS
   7.0.2; non-square cells are refused; sources in different CRSs are refused
   unless the caller pins them (measured only for NAD83 vs NAD83(2011) with the
   same projection, corpus L).

## When a type qualifies

Advertise it in `ras2fim-batch method` under the effective-terrain contract, keep
every other form refused with a reason, and record the evidence (pixels compared,
differences and where) in `modification_rules.md`. Callers decide separately
whether to use it; ras2cng's policy check must be changed explicitly.
