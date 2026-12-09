# Terrio pin

Decided: 2026-12-08. Scope: the `ras-commander-fast-map` library, `ras2fim-batch`, and `prepare/` (`fast-map-prepare`).

## Decision

| Item | Value |
|---|---|
| Crate | `terrio`, from the CLB Engineering fork (git dependency, `package = "terrio"`) |
| Repository | https://github.com/CLB-Engineering-Corporation/terrio |
| Revision | `47580aa1255e86529fa234ac5d890d1ce8dc0f25` (fork `main`; package version 0.10.0) |
| Features | `default-features = false`, `features = ["geotiff"]` |
| Previous pin | crates.io `=0.8.0`, same features |
| C dependencies | none |
| License (crate manifest) | `MIT AND MPL-2.0 AND Apache-2.0`; `licenses/terrio-LICENSE.txt`, `licenses/dependencies/terrio-0.10.0/` |

A git revision is used, not a crates.io release, because the APIs below exist only in the fork.
crates.io publishing of this crate is blocked until they are released upstream, and `cargo package`
refuses a git dependency without a version (`all dependencies must have a version requirement
specified when packaging`). CI skips the publish dry run, with a warning, while `Cargo.toml` holds a
git dependency. See "Release blockers" below.

## APIs used

| Need | API | Where |
|---|---|---|
| Terrain block reads | `LazyRaster::read_geotiff_samples_into_with_threads(window, 1, None, 1, &mut buf)` on one shared `&LazyRaster`: serial decode on the calling worker with `max_threads == 1` (terrio's pool is never entered), block tables cached once per level, samples placed in the cache buffer | `src/terrain.rs` |
| Fallback block reads | `LazyRaster::read_window_with_threads(window, .., 1)` for sources the positioned read refuses (`Error::Unsupported`) and masked terrain | `src/terrain.rs` |
| Band-typed NoData | `LazyRaster::band_nodata_f32(1, None)`: must equal the declared NoData cast to float32, else the terrain is refused | `src/terrain.rs` |
| Ownership burns | `ops::rasterize::burn_polygons_u32` with `PolygonRing` (no raster dataset or WKB per burn; deterministic row-band parallelism on terrio's pool, so the call still runs through `terrio_pool::call`) | `src/ownership.rs` (callers: horizontal, sloping, sloping sessions, storage areas, boundary sessions, velocity) |
| step05 warps | `ops::warp::warp` with `WarpOptions { grid_invariant: false, .. }` | `src/step05.rs` |
| step05 lookup | one `ops::warp::warp` of a u32 index plane (NoData `u32::MAX`) with the product warps' options | `src/step05.rs` |
| Product GeoTIFFs | `GeoTiffWriter` row streaming (unchanged) | `src/geotiff.rs` |
| Effective-terrain GeoTIFF | `write_raster_dataset` (unchanged) | `src/effective_terrain.rs` |
| Thread budget | unchanged: terrio's pool is one thread (`RAYON_NUM_THREADS=1`), calls that can reach it run on a helper thread, its block cache is off (`terrio::block_cache::set_max_bytes(0)`) | `src/terrio_pool.rs` |

## Output parity

`src/parity_harness.rs` (`terrio_upgrade_preserves_every_migrated_output`, part of `cargo test`)
pins 53 digests. They were recorded by the same module compiled against terrio `=0.8.0` (the tree
before this pin, in its own commit) over deterministic synthetic fixtures, and are identical across
two runs and across freshly written fixtures. The migrated tree reproduces all 53, also when it
reads fixtures that terrio 0.8.0 wrote and when terrio 0.10 writes the fixtures:

- decoded terrain of six layouts and codecs (LZW/DEFLATE with floating-point predictor/none;
  tiles of 128 to 512, strips of 1 and 16 rows; NoData -9999, NaN and the inexact -9999.9), serial
  against 8-worker reads, with the reported NoData, dry and sentinel counts;
- 1D terrain windows (`one_d_terrain`) over the same six files;
- ownership labels for a mesh tessellation with vertices on pixel centres, 300 overlapping holed
  star polygons, 120 features with overlapping MultiPolygon parts, and 300 carry rings, at 1 and 8
  workers;
- product GeoTIFF bytes (LZW and uncompressed) for four sizes;
- effective-terrain GeoTIFFs: decoded pixels, georeferencing, block layout and NoData (see the
  DEFLATE note below);
- step05 lookups and warps for whole and chunked (4 KiB, 64 KiB) memory limits;
- CRS labels written to effective-terrain and product GeoTIFFs (EPSG code, code 0, verbatim
  GeoKeys): decoded pixels, georeferencing and the GeoKey identity, plus whole-file bytes for
  products;
- every binary output of a 5-profile horizontal run with AOI and storage areas, and of two
  whole-simulation runs (arrival/percent with storage areas, and arrival/duration/percent).

Differences found and how they are handled:

| Difference | Cause | Handling |
|---|---|---|
| step05 nearest warps and lookups change in all four harness configurations | terrio 0.10's warp defaults to grid-invariant sampling (`TERRIO_WARP_GRID=STABLE`); 0.8.0 sampled with GDAL's chunk-dependent spans | `grid_invariant: false`: all digests match 0.8.0, whole and chunked |
| Tiled-DEFLATE effective-terrain GeoTIFF files differ in the compressed bytes of some tiles (the 5 x 3 file keeps its length; the 300 x 257 file grows by one byte, the 513 x 700 file shrinks by 46); pixels, tags other than `TileByteCounts`/`TileOffsets`, georeferencing and block layout are equal | terrio's DEFLATE encoder codes repeated rows as copies of the row above and retains long matches across periodic runs, so it can choose a different valid zlib stream; no option restores 0.8.0's stream | **Not byte-identical.** Lossless and pixel-identical, so the harness pins decoded pixels and layout for this one product; LZW and uncompressed product GeoTIFFs stay byte-identical |
| `NearestWarpPlan` lookups would differ from the chunked product warp | the plan is always built as one resident pass; with GDAL sampling the product warp depends on its chunks | Not used: the lookup is one u32 index warp with the product warps' options and chunks (0 differences against the retired f32 24-bit passes, whole and chunked), which also retires the 24-bit-per-pass limit |
| Multi-part ownership burned as one even-odd ring set differs from `rasterize` | `rasterize` burns each part of a MultiPolygon on its own in replace mode (GDAL) | `burn` hands every part over as its own `PolygonRing`: 0 differences |
| Reported terrain `nodata` for an inexact Float32 tag (`-9999.9` is now `-9999.900390625`); `nodata_f32_exact` is true for every Float32 terrain with a declared NoData tag and `null` when none is declared | terrio 0.10 rounds a Float32 band's declared NoData to Float32 when it reads the tag, as GDAL does | Reported as is; every comparison was and is in Float32, so pixels are unchanged |
| `epsg: 0` effective-terrain output: terrio 0.10 refuses `CrsInfo::from_epsg(0)` ("the CRS has no WKT definition"), which earlier made `write_geotiff_crs` fail | The raster is written without a CRS and the code-0 GeoKeys that 0.8.0 wrote are added after the file closes (`geotiff::finish_crs`); the label digests match. A product written with code 0 (unreachable through the API, which refuses `epsg: 0` upstream) has the same keys and pixels, but its tag layout is not 0.8.0's, so the harness pins labels and pixels, not whole-file bytes, for that one case |
| `ops::warp::suggested_grid` can move in the 12th significant digit | CRS engine changes | Not used in production (the caller supplies `dest_grid`); the harness pins the snapped grid |
| step05 report `lookup.passes` is 1 and the lookup cache key names the u32 index and terrio's version | the u32 lookup is one pass | Report metadata only; products are unchanged |

## Fork gaps (reported, not worked around in terrio)

- `NearestWarpPlan` has no memory limit or chunk emulation, so with `grid_invariant: false` it
  cannot reproduce a chunked warp; it also exposes no index accessor (a caller that needs the
  indices applies it to an index plane).
- The DEFLATE encoder offers no switch to reproduce the previous zlib stream.
- No accessor for the declared NoData text or value before Float32 rounding.
- None of these APIs is on crates.io yet.

## Release blockers

`cargo package --locked` and `cargo publish --locked` cannot succeed while `Cargo.lock` contains a
`source = "git+"` dependency (tracked in issue #70). Both `.github/workflows/ci.yml` and
`.github/workflows/release.yml` gate crate packaging/publishing through the shared
`scripts/crates_publish_gate.py` check:

- `ci.yml` skips `cargo publish --locked --dry-run` with `::warning::crates.io publish skipped: git dependency (see #70)`.
- `release.yml` skips `cargo package --locked`, `cp target/package/*.crate dist/`, `*.crate` in `SHA256SUMS`, and the `crates` publish job (which ends `skipped`) with the same warning.
- Wheels, the Python source distribution (`maturin sdist`), GitHub Releases, and PyPI publishing stay unaffected because `CLB-Engineering-Corporation/terrio` is public.

Crates.io publishing remains blocked until either upstream `terrio` releases these APIs or the fork is published under a distinct crate name (#70).

## Performance

Not re-measured for this pin: the build host was shared. The migrated paths avoid per-read table
copies, a reader pool, a raster dataset and WKB per burn, and a multi-pass lookup; measure with
`cargo test --release --lib bench_migration -- --ignored --nocapture --test-threads=1` before
quoting numbers.

Re-run the parity harness and review this file whenever the pin changes.
