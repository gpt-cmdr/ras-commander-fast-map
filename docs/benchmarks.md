# Benchmarks: Fast-Map vs. HEC-RAS RASMapper & v0.24.0 Acceleration

This document consolidates the repository's measured timing comparisons against
native **HEC-RAS 7.0.1 RASMapper**, direct single-pass GeoTIFF delivery
observations, and the **v0.24.0** SIMD / opt-in GPU kernel benchmarks.

Every numerical claim states its exact fixture, software versions, options,
hardware host, clock boundary, and numerical parity gate. Historical real-model
RASMapper timings and newer kernel speedups are kept separate and **must not be
multiplied together** to extrapolate an unmeasured end-to-end speedup.

---

## 1. End-to-End Matched HEC-RAS 7.0.1 RASMapper vs. Fast-Map

Source receipt: [Matched RASMapper rerun (2026-11-07)](performance-comparison-rerun.md)
and [expanded corpus fixture specs](expanded-corpus-qualification.md).

### Three-Warm-Sample Alternating Medians

Six real-model configurations completed an initial warm-up pair followed by
three warm alternating pairs (`RASMapper` vs. `Fast-Map`) on Windows CLB hosts.
Every accepted pair passed **100% mask and Float32 bit equality** across all
base rasters and direct `2×` / `4×` average overviews (**168 exact
base/overview array comparisons**, zero mask or bit differences).

| Workload & Fixture | Model Scale | Host | Logical CPUs / In-Flight | HEC-RAS 7.0.1 RASMapper (s) | Fast-Map 0.11.0 (s) | Speedup (Native / Fast) | Exact Checks |
|---|---|---|---:|---:|---:|---:|---|
| **Spring River**: Max Depth/WSE (`p02`, `100Yr`, plain sloping) | 422,715 2D cells; 28,916 × 26,316 grid (760.95M px, 56.82M valid px/band) | CLB01 | 4 / 1 | **324.664** | **138.653** | **2.34×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Bald Eagle**: Arrival Time & Percent Inundated, all 865 times + storage (`p07`, 0.5 ft threshold) | 87,039 2D cells + storage pool; 1,192 × 819 prepared 100-ft grid | CLB09 | 1 / 1 | **57.401** | **19.815** | **2.90×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Davis**: Derived Max (`D×V`, `D×V²`, Froude), all 217 times (`p02`, plain sloping) | 2,716 2D cells; 681 × 569 original grid | CLB09 | 1 / 1 | **38.250** | **14.740** | **2.60×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Davis**: Derived Max (`D×V`, `D×V²`, Froude), all 217 times (`p02`, plain sloping) | 2,716 2D cells; 681 × 569 original grid | CLB09 | 4 / 4 | **23.218** | **10.061** | **2.31×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Bald Eagle**: Max Depth/WSE (`p07`, plain sloping + storage) | 87,039 2D cells + storage pool; 1,192 × 819 prepared 100-ft grid | CLB09 | 1 / 1 | **12.361** | **8.245** | **1.50×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Bald Eagle**: Saved Timestep 300 Depth/WSE (`p07`, plain sloping + storage) | 87,039 2D cells + storage pool; 1,192 × 819 prepared 100-ft grid | CLB09 | 1 / 1 | **11.480** | **8.272** | **1.39×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |

### Exact Protocol & Scope of the Matched RASMapper Rerun

- **Software pinned during the 2026-11-07 rerun**: Native HEC-RAS `7.0.1` (`RASMapperLib` SHA256 `8f246aae...`), `ras-commander 0.113.0`, and private `ras-commander-fast-map 0.11.0` (SHA256 `6f426083...`).
- **End-to-end clock**: Includes fresh process startup/import, per-run input SHA256 verification, public HDF preparation, mapping execution, and identical final full-grid Float32 GeoTIFF formatting (`DEFLATE`, 256 × 256 tiles, nodata `-9999`, `2×`/`4×` average overviews). Excludes external model cloning and post-run array verification.
- **Delivery path tested**: The 2026-11-07 rerun used the legacy **rasterio** post-formatting writer (`row_stream_rows = 0`, pre-`final_format`, pre-`terrio 0.10.0`, and pre-`v0.24.0` SIMD/GPU/`plan-bundle`). That means **both** Fast-Map's subsequent single-pass GeoTIFF writer (`final_format`) and the `v0.24.0` acceleration improvements sit on top of this baseline.
- **Spring Creek note**: Spring Creek (`24,003 × 18,643`, 447.49M px, 107.93M valid px/band) passed all 6 base/overview checks on its initial pair, then stopped on its first warm pair when native HEC-RAS `7.0.1` itself varied by up to 1 ULP in WSE across 19 base pixels between repeats while Fast-Map remained bit-identical across repeats. No Spring Creek timing median is claimed (see [Creek repeat-variation failure](performance-comparison-rerun.md#creek-repeat-variation-failure)).
- **Single-pair pre-rerun observations**: Earlier single cold/warm qualification pairs on the same fixtures recorded `461.307 s` vs. `181.300 s` (Spring River, 4 CPUs) and `58.162 s` vs. `20.400 s` (Bald Eagle 865-time arrival/percent, 1 CPU); see [expanded corpus qualification](expanded-corpus-qualification.md#verified-results).

---

## 2. Direct Single-Pass `final_format` Delivery vs. Rasterio Post-Formatting

Source receipt: [Performance implementation evaluation — Final-format single-pass writer](performance-improvements.md#final-format-single-pass-writer).

In the matched 2026-11-07 RASMapper runs above, Fast-Map wrote intermediate
LZW windows and ran a separate single-threaded `rasterio` / GDAL `normalize()`
pass to pad to the full grid, compress tiled DEFLATE-256, and build `[2, 4]`
average overviews. `final_format` (`src/final_tiff.rs`) replaces that post-pass
with a single-pass Rust writer.

Single loaded-workstation observations on `CLB01` (8-core Intel i7-11700K,
20,011 × 20,003 delivery grid, 17,371 × 13,229 window, 32,083,460 valid pixels,
DEFLATE-256, zlevel 6, `[2, 4]` average overviews, `0` mask and `0` Float32 bit
differences across all three levels vs. `rasterio 1.4.4 / GDAL 3.10.3`):

| Delivery Writer | Threads | Wall Time (s) | Relative to Rasterio | Parity |
|---|---:|---:|---:|---|
| Legacy `rasterio` `normalize()` (reads LZW window) | 1 | 39.8 | 1.00× | Reference |
| Native `final_format` writer (in-memory window) | 1 | **7.5** | **5.3×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| Native `final_format` writer (in-memory window) | 4 | **3.9** | **10.2×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |

*(Single-sample writer-stage observations on a loaded host; they exclude mapping
and HDF staging and do not substitute for a matched end-to-end Spring River
rerun.)*

---

## 3. `v0.24.0` Kernel & Opt-In GPU Speedups (vs. `v0.23.0`)

Source receipt: [`BENCHMARKS_AND_PARITY_RECEIPTS.md`](../feature_dev_notes/igpu_and_simd_acceleration/BENCHMARKS_AND_PARITY_RECEIPTS.md).

Measured with `cargo run --release --example accel_benchmark` on `CLB08`
(11th Gen Intel Core i9-11900KF, 8C/16T, runtime `avx512f` via `pulp 0.22.3`,
`#![forbid(unsafe_code)]` + NVIDIA Quadro P2200 5 GB Vulkan for `--features gpu`):

### Universal CPU SIMD & `storage_area` Overhaul (Default Build)

| Synthetic Workload (`examples/accel_benchmark.rs`) | Threads | `v0.23.0` (s) | `v0.24.0` (s) | Speedup vs. `v0.23.0` | Parity |
|---|---:|---:|---:|---:|---|
| `storage_area` prepare (`4096 × 4096`, 1 complex poly, 3.14M px) | 1 / 4 / 8 | 0.1592 / 0.1542 / 0.2463 | **0.0616 / 0.0215 / 0.0203** | **2.58× / 7.17× / 12.13×** | `0` pixel diffs vs. `terrio` |
| `storage_area` prepare (`4096 × 4096`, 4 polys, 2.03M px) | 1 / 4 / 8 | 0.1239 / 0.1037 / 0.2024 | **0.0380 / 0.0192 / 0.0187** | **3.26× / 5.40× / 10.82×** | `0` pixel diffs vs. `terrio` |
| `storage_area` apply (`4096 × 4096`, 3.14M px, 1.57M visible) | 1 / 4 / 8 | 0.0111 / 0.0111 / 0.0162 | **0.0060 / 0.0048 / 0.0048** | **1.85× / 2.31× / 3.38×** | `0 ULP` |
| `derived_reduce_max` (`1M px × 64 steps`, `D×V`, `D×V²`, Froude) | 1 / 4 / 8 | 1.0996 / 0.5522 / 3.1164 | **0.2230 / 0.0778 / 0.0679** | **4.93× / 7.10× / 45.90×** | `0 ULP` |
| `whole_simulation` CPU (`1024 × 1024`, 16,384 cells, 256 times, all 3) | 1 / 4 / 8 | 3.8128 / 1.2779 / 1.4605 | **0.8166 / 0.7955 / 0.7017** | **4.67× / 1.61× / 2.08×** | `0 ULP`, `0` mask diffs |
| `final_tiff` (`4096 × 4096`, DEFLATE-256, `average` ovr `[2,4,8]`) | 1 / 4 / 8 | 0.4121 / 0.1077 / 0.1792 | **0.1007 / 0.0805 / 0.0628** | **4.09× / 1.34× / 2.85×** | Bit-identical TIFF bytes |

### Opt-In Pure-Rust `wgpu` GPU Compute (`--features gpu`, Quadro P2200 Vulkan)

| GPU Kill-Test Workload | `v0.23.0` CPU (4T) | `v0.24.0` AVX-512 (4T) | `v0.24.0` GPU (`gpu_strict`) | Speedup | Parity Receipt |
|---|---:|---:|---:|---|---|
| **0A: `whole_simulation`** (`1024 × 1024`, 16,384 cells, 256 times, all 3 products) | 1.2779 s | 0.7955 s | **0.3010 s** (3.0 ms compute, 18.3 ms upload, 38.3 ms readback) | **2.64×** vs. 4T AVX-512 (**4.25×** vs. `v0.23.0` 4T) | **`0 ULP`, `0` mask diffs** |
| **0B: `derived_reduce_max`** (`1M px × 64 steps`, `D×V`, `D×V²`, Froude) | 0.5522 s | **0.0778 s** (0.1662 s cold) | 0.3970 s (18.9 ms compute; PCIe 3.0 upload/drain bound) | 0.20× vs. warm 4T AVX-512 (0.42× vs. cold) on discrete PCIe | `0 ULP` (96-bit int Froude); `"auto"` offloads only on UMA iGPUs |
| **0C: GPU Froude ULP Audit** (`1M` samples × 64 steps, `g = 32.174`) | Exact `f64` ref | Exact `f64` AVX-512 | Plain `f32`: 257,000 1-ULP diffs; **96-bit int (`vec3<u32>`): 0 diffs** | +8% shader cost vs. plain `f32` | **100.0000% `0 ULP` exact** |

---

## 4. Qualification Boundaries & Planned `v0.24.0` vs. RASMapper Reruns

- **No cross-benchmark multiplication**: Section 1 reports matched end-to-end
  `0.11.0` vs. HEC-RAS `7.0.1` RASMapper medians (`1.39×`–`2.90×`, using legacy
  rasterio delivery); Sections 2 and 3 report isolated writer and kernel gains
  introduced in subsequent releases through `v0.24.0`. Do not multiply these
  tables together to claim an unmeasured end-to-end `v0.24.0` vs. RASMapper
  factor.
- **Next matched real-model campaign**: Matched alternating `v0.24.0` (with
  `final_format`, `terrio 0.10.0`, runtime SIMD, single-pass `plan-bundle`, and
  opt-in GPU) vs. HEC-RAS `7.0.1` RASMapper reruns on Spring River (`p02`),
  Bald Eagle (`p05` / `p07`), and Davis (`p02`), plus UMA Apple Silicon Metal
  and modern cloud GPU (`RTX 4090` / `L40S` / `A100` / `H100`) benchmarks, are
  scheduled as follow-up qualification work.
