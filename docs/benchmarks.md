# Benchmarks: Fast-Map vs. HEC-RAS RASMapper & v0.24.0 / v0.25.0 Acceleration

This document consolidates the repository's measured timing comparisons against
native **HEC-RAS 7.0.1 RASMapper**, direct single-pass GeoTIFF delivery
observations, and the **v0.24.0** / **v0.25.0** SIMD and pure-Rust `wgpu` GPU
benchmarks.

Every numerical claim states its exact fixture, software versions, options,
hardware host, clock boundary, and numerical parity gate. Separate campaigns
and synthetic kernel measurements are kept distinct and **must not be
multiplied together** to extrapolate an unmeasured end-to-end speedup.

---

## 1. Matched End-to-End Comparison: HEC-RAS `7.0.1` vs. Fast-Map `v0.23.0` vs. `v0.24.0` (2026-12-10)

### Three-Warm-Sample Alternating Medians (`CLB08`, 4 CPUs)

Measured on `CLB08` (11th Gen Intel Core i9-11900KF, 8C/16T, runtime `avx512f`,
Windows x64) comparing published PyPI wheels **`ras-commander-fast-map 0.23.0`**
and **`0.24.0`** (default CPU builds via `ras-commander 0.126.0` `RasFim`)
against native **HEC-RAS `7.0.1` RASMapper** (`RasMap.store_all_maps`,
`render_mode="sloping"`, `native_cpu_limit=4`, `gdal_num_threads_per_helper=1`,
fresh native PostProcessing cache cleared before every run).

Each workload ran **1 warm-up round followed by 3 alternating timed rounds**
(`7.0.1 -> 0.23 -> 0.24`, `0.24 -> 7.0.1 -> 0.23`, `0.23 -> 0.24 -> 7.0.1`).
All **15 delivered GeoTIFFs** across all 6 workloads passed **exact `0` mask
and `0` Float32 bit equality** (`max_abs = 0.0`) against **both** HEC-RAS
`7.0.1` and `v0.23.0`.

| Workload (`BaldEagleCrkMulti2D`, 20-ft terrain, 4 CPUs) | Wet Pixels / Product | HEC-RAS `7.0.1` | Fast-Map `v0.23.0` (vs. `7.0.1`) | Fast-Map `v0.24.0` (vs. `7.0.1`) | `v0.24.0` vs. `v0.23.0` | Parity vs. `7.0.1` & `v0.23.0` |
|---|---:|---:|---:|---:|---:|---|
| **Max Depth & WSE** (`p05`, pure 2D, `final_format` `[2,4]` ovr, 32.5M-px grid) | 968,379 | 7.750 s | 1.283 s (6.04×) | **1.274 s (6.08×)** | 1.01× | `0` mask / `0` bit diff |
| **Max Depth, WSE & Velocity** (`p05`, pure 2D, 32.5M-px grid) | 968,379 | 11.257 s | 1.870 s (6.02×) | **1.954 s (5.76×)** | 0.96× | `0` mask / `0` bit diff |
| **Derived Max (`D×V`, `D×V²`, Froude)** (`p05`, pure 2D, all 433 times, 4 in-flight) | 968,348 | 367.362 s | 137.057 s (2.68×) | **116.855 s (3.14×)** | **1.17×** | `0` mask / `0` bit diff |
| **Arrival, Duration & Percent** (`p05`, pure 2D, all 433 times, 0.5 ft, 198.8M-px grid) | 955,529 | 79.575 s | 17.009 s (4.68×) | **12.581 s (6.33×)** | **1.35×** | `0` mask / `0` bit diff |
| **Max Depth & WSE + Storage Area** (`p04`, 2D + `Reservoir Pool`, 198.8M-px grid) | 1,176,226 | 7.826 s | 2.473 s (3.16×) | **2.092 s (3.74×)** | **1.18×** | `0` mask / `0` bit diff |
| **Arrival & Percent + Storage Area** (`p04`, all 865 times, 0.5 ft, 198.8M-px grid) | 1,164,161 | 73.506 s | 174.118 s (0.42×) | **57.942 s (1.27×)** | **3.01×** | `0` mask / `0` bit diff |

### Fixture, Clock & Observation Notes (`CLB08`, 2026-12-10)

- **Clock boundary (exact `time.perf_counter()` start and stop)**:
  - **HEC-RAS `7.0.1` (`RasMap.store_all_maps`)**: Starts immediately before `RasMap.store_all_maps(...)` (after deleting prior `*.PostProcessing*` caches and outside `init_ras_project()`) and stops when `store_all_maps` returns with all stored GeoTIFFs written to disk. Includes `.rasmap` render-mode update, `RasStoreMapHelper.exe` / `RASMapperLib` subprocess startup, PostProcessing cache generation, raster rendering, GeoTIFF writing, and georeference repair; excludes `init_ras_project()`, Python imports, and post-run parity checks. For `p04` 865-time Arrival/Percent and `p05` 433-time Derived Max, `StoreMapPerformanceOptions(memory_policy="warn")` was used so Windows commit-headroom preflight (`22.9 GiB` estimate vs. `5.2–7.6 GiB` commit headroom with `36 GiB` physical RAM free) did not block `7.0.1` launch.
  - **Fast-Map `v0.23.0` & `v0.24.0` (`RasFim.map_sloping_profiles`, `map_derived_max`, `map_whole_simulation`)**: Starts immediately before the `RasFim.map_*()` call (inside the same already-imported Python process) and stops when it returns with all delivered GeoTIFFs written to disk. Includes HDF mesh/results reading, request & binary input staging, `ras2fim-batch` subprocess launch, terrain/ownership/hydraulic preparation, raster computation, and GeoTIFF writing (`product_writer="native"` with `final_format` full-grid `DEFLATE`-256 + `[2, 4]` average overviews for `p05` Max Depth & WSE; `product_writer="rasterio"` with `writer_threads=4` for the other five workloads). Excludes Python interpreter startup/imports and post-run parity checks.
- **Official HEC-RAS `7.0.1` example project**: `BaldEagleCrkMulti2D`, computed fresh in HEC-RAS `7.0.1` (`RasCmdr.compute_plan`, `num_cores=4`):
  - `p05` (`Single 2D area with Bridges FEQ`): pure 2D mesh, `26,265` cells, `433` saved output times. `Max Depth & WSE`, `Max Depth, WSE & Velocity`, and `Derived Max` ran directly on the original top-priority `Terrain50.dtm_20ft.tif` (`6,705 × 4,852 = 32,532,660` px, EPSG:2271) with `Terrain50.hdf`.
  - **Wet-pixel count reconciliation (`968,379` vs. `973,902`)**: This benchmark computed `BaldEagleDamBrk.p05.hdf` fresh in HEC-RAS `7.0.1`, producing `968,379` wet Max Depth/WSE/Velocity pixels (with `0` mask and `0` Float32 bit differences between `7.0.1`, `v0.23.0`, and `v0.24.0`). The historical `973,902` wet-pixel figure in `README.md` was measured on a different, older pre-computed `p05` plan HDF (from an earlier HEC-RAS solver build), where Fast-Map likewise matched native `7.0.1` RASMapper bit for bit on that HDF.
  - `p04` (`SA to 2D Area Conn - 2D Levee Structure`): `15,503` 2D cells + `Reservoir Pool` storage area, `865` saved output times. Because 28 pixels span into the secondary terrain source, `p04` workloads and `p05` whole-simulation ran on a matched single-source 20-ft effective terrain (`Effective50.tif`, `15,777 × 12,599 = 198,774,423` px) registered into HEC-RAS `7.0.1` (`Effective50.hdf`) so all three runners mapped on the identical single-source terrain.
- **Raw 3-round timings (seconds)**:
  - `p05` Max Depth & WSE: `7.0.1` `[7.888, 7.714, 7.750]`; `v0.23.0` `[1.218, 1.283, 1.354]`; `v0.24.0` `[1.274, 1.262, 1.431]`.
  - `p05` Max Depth, WSE & Velocity: `7.0.1` `[11.257, 11.211, 11.706]`; `v0.23.0` `[1.970, 1.809, 1.870]`; `v0.24.0` `[1.954, 1.957, 1.936]`.
  - `p05` Derived Max (433 times): `7.0.1` `[367.362, 391.925, 365.538]`; `v0.23.0` `[157.121, 128.070, 137.057]`; `v0.24.0` `[137.742, 106.699, 116.855]`.
  - `p05` Arrival, Duration & Percent (433 times): `7.0.1` `[35.707, 144.172, 79.575]`; `v0.23.0` `[12.346, 57.920, 17.009]`; `v0.24.0` `[12.581, 12.793, 10.433]`.
  - `p04` Max Depth & WSE + Storage: `7.0.1` `[7.826, 7.893, 7.363]`; `v0.23.0` `[2.734, 2.323, 2.473]`; `v0.24.0` `[2.092, 2.092, 2.107]`.
  - `p04` Arrival & Percent + Storage (865 times): `7.0.1` `[84.188, 69.769, 73.506]`; `v0.23.0` `[151.065, 174.866, 174.118]`; `v0.24.0` `[41.849, 57.942, 59.169]`.
- **Key takeaways**:
  - **Every single real-model workload is now faster than HEC-RAS `7.0.1`** at `0` mask / `0` bit difference, including `p04` 865-time Arrival & Percent + Storage where `v0.24.0`'s parallel `storage_area` + SoA SIMD `whole_simulation` delivered a **3.01× speedup over `v0.23.0`** (flipping `0.42×` vs. `7.0.1` into **`1.27×` faster than `7.0.1`**).
  - Pure 2D multi-timestep maps saw large end-to-end gains from `v0.23.0` to `v0.24.0`: **1.35×** on 433-step Whole-Simulation (`4.68× -> 6.33×` vs. `7.0.1`) and **1.17×** on 433-step Derived Max (`2.68× -> 3.14×` vs. `7.0.1`, where `sloping` + `velocity` rendering dominates the remaining wall time outside the fused derived reduction).
  - Single-profile Max Depth/WSE (`6.08×` vs. `7.0.1`) and Max Depth/WSE/Velocity (`5.76×` vs. `7.0.1`) remain near parity with `v0.23.0` (`1.01×` / `0.96×`), as `src/sloping.rs` pixel interpolation itself was not yet SIMD-vectorized or GPU-offloaded.
  - These tests used the default CPU wheels (`default = []`), not `--features gpu` or single-pass `plan-bundle`.

---

## 1b. `v0.25.0` Sloping CSR+SIMD & Resident `0 ULP` GPU Benchmarks (`CLB08`, 2026-12-11)

Measured on `CLB08` (Intel Core i9-11900KF, 4 CPUs pinned, runtime `avx512f` +
NVIDIA Quadro P2200 5 GB Vulkan, default `512 MiB` GPU budget) on the exact
same fresh HEC-RAS `7.0.1` `BaldEagleCrkMulti2D` (`p05` / `p04`) 20-ft
single-source effective terrain fixtures as Section 1.

### End-to-End `RasFim.map_derived_max` (`p05`, 433 times, 4 CPUs, CPU Default)

Clock wraps `RasFim.map_derived_max(...)` in an already-imported Python process
(1 warm-up + 2 timed runs `[19.369, 15.933]`, median `17.651 s`, identical
options to Section 1):

| Runner (`p05` Derived Max, `D×V` / `D×V²` / Froude, 433 times, 968,348 wet px) | End-to-End Wall (s) | Speedup vs. `7.0.1` | Speedup vs. `v0.24.0` | Parity |
|---|---:|---:|---:|---|
| HEC-RAS `7.0.1` RASMapper (Section 1 median) | 367.362 s | 1.00× | — | Reference |
| Fast-Map `v0.23.0` CPU (Section 1 median) | 137.057 s | 2.68× | — | `0` mask / `0` bit diff |
| Fast-Map `v0.24.0` CPU (Section 1 median) | 116.855 s | 3.14× | 1.00× | `0` mask / `0` bit diff |
| **Fast-Map `v0.25.0` CPU (CSR+SIMD)** | **17.651 s** | **20.81×** | **6.62×** | **`0` mask / `0` bit diff** |

### Engine-Only `ras2fim-batch` CPU vs. Resident GPU (`Quadro P2200` Vulkan, Default `512 MiB` Budget)

Clock wraps the `ras2fim-batch` subprocess on pre-staged `RasFim` requests
(1 warm-up + 3 alternating warm rounds, 4 threads; excludes Python HDF staging
and GeoTIFF post-writing):

| Workload (`BaldEagleCrkMulti2D`, 20-ft terrain, 4T) | `v0.24.0` CPU (s) | `v0.25.0` CPU CSR+SIMD (s) | `v0.25.0` Resident GPU (`gpu_strict`) | GPU Speedup | Parity (vs. `v0.24.0` & CPU) |
|---|---:|---:|---:|---|---|
| **Derived Max (`D×V`, `D×V²`, Froude)** (`p05`, 433t, 968,348 wet px) | 58.080 s | **9.413 s** (`[9.413, 8.676, 10.881]`) | **6.477 s** (`[6.321, 6.477, 7.990]`; 33.0 ms compute, 224 MiB VRAM, 55 dispatches) | **8.97×** vs. `v0.24.0` (**1.45×** vs. `v0.25.0` CPU) | **`0` mask / `0` bit diff (`0 ULP`)** |
| **Arrival, Duration & Percent** (`p05`, 433t, 0.5 ft, 955,529 wet px) | — | 2.870 s (`[3.475, 2.870, 2.805]`) | **1.428 s** (`[1.527, 1.428, 1.400]`) | **2.01×** vs. 4T AVX-512 | **`0` mask / `0` bit diff (`0 ULP`)** |
| **Arrival & Percent + Storage** (`p04`, 865t, 0.5 ft, 1,164,161 wet px) | — | 5.314 s (`[5.314, 5.133, 6.273]`) | **1.573 s** (`[1.573, 1.561, 1.880]`) | **3.38×** vs. 4T AVX-512 | **`0` mask / `0` bit diff (`0 ULP`)** |

- **Why GPU achieved `0 ULP` on `p05` Derived Max**: Without an FMA barrier, Vulkan SPIR-V contracted `delta + w * diff` and `vx + nx * w` into `FFMA`, introducing 1–3 ULP diffs on 259,660 wet pixels (`0` mask diffs). Adding a runtime-uniform `no_fma_mul` barrier (`bitcast<f32>(bitcast<u32>(a * b) ^ params.zero_u32)`) plus exact 64-bit integer `sqrt_f32_exact` and 96-bit `froude_ds` eliminated every single bit difference (`0` mask / `0` bit diffs across all 2,905,044 wet pixels) at `< 2 ms` compute cost.

---

## 2. Historical Matched RASMapper Rerun: Spring River, Bald Eagle (100-ft) & Davis (`0.11.0`, 2026-11-07)

Source receipt: [Matched RASMapper rerun (2026-11-07)](performance-comparison-rerun.md)
and [expanded corpus fixture specs](expanded-corpus-qualification.md).

Six real-model configurations completed three warm alternating pairs on `CLB01`
and `CLB09` using HEC-RAS `7.0.1` vs. private `fast-map 0.11.0` + `ras-commander
0.113.0` with legacy `rasterio` DEFLATE-256 + `2×`/`4×` overview post-formatting
(**168 exact base/overview array checks**, `0` mask and `0` Float32 bit
differences):

| Workload & Fixture | Model Scale | Host | Logical CPUs / In-Flight | HEC-RAS `7.0.1` RASMapper (s) | Fast-Map `0.11.0` (vs. `7.0.1`) | Exact Checks |
|---|---|---|---:|---:|---:|---|
| **Spring River**: Max Depth/WSE (`p02`, `100Yr`, plain sloping) | 422,715 2D cells; 28,916 × 26,316 grid (760.95M px, 56.82M valid px/band) | CLB01 | 4 / 1 | 324.664 | **138.653 (2.34×)** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Bald Eagle**: Arrival Time & Percent, all 865 times + storage (`p07`, 0.5 ft) | 87,039 2D cells + storage pool; 1,192 × 819 prepared 100-ft grid | CLB09 | 1 / 1 | 57.401 | **19.815 (2.90×)** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Davis**: Derived Max (`D×V`, `D×V²`, Froude), all 217 times (`p02`, plain sloping) | 2,716 2D cells; 681 × 569 original grid | CLB09 | 1 / 1 | 38.250 | **14.740 (2.60×)** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Davis**: Derived Max (`D×V`, `D×V²`, Froude), all 217 times (`p02`, plain sloping) | 2,716 2D cells; 681 × 569 original grid | CLB09 | 4 / 4 | 23.218 | **10.061 (2.31×)** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Bald Eagle**: Max Depth/WSE (`p07`, plain sloping + storage) | 87,039 2D cells + storage pool; 1,192 × 819 prepared 100-ft grid | CLB09 | 1 / 1 | 12.361 | **8.245 (1.50×)** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| **Bald Eagle**: Saved Timestep 300 Depth/WSE (`p07`, plain sloping + storage) | 87,039 2D cells + storage pool; 1,192 × 819 prepared 100-ft grid | CLB09 | 1 / 1 | 11.480 | **8.272 (1.39×)** | 0 mask / 0 bit diff (base + `2×`/`4×`) |

- **Spring Creek note**: Spring Creek (`24,003 × 18,643`, 447.49M px, 107.93M valid px/band) passed all 6 base/overview checks on its initial pair, then stopped on its first warm pair when native HEC-RAS `7.0.1` itself varied across 19 base pixels between repeats while Fast-Map remained bit-identical across repeats (see [Creek repeat-variation failure](performance-comparison-rerun.md#creek-repeat-variation-failure)).

---

## 3. Direct Single-Pass `final_format` Delivery vs. Rasterio Post-Formatting

Source receipt: [Performance implementation evaluation — Final-format single-pass writer](performance-improvements.md#final-format-single-pass-writer).

Single loaded-workstation observations on `CLB01` (8-core Intel i7-11700K,
20,011 × 20,003 delivery grid, 17,371 × 13,229 window, 32,083,460 valid pixels,
DEFLATE-256, zlevel 6, `[2, 4]` average overviews, `0` mask and `0` Float32 bit
differences across all three levels vs. `rasterio 1.4.4 / GDAL 3.10.3`):

| Delivery Writer | Threads | Wall Time (s) | Relative to Rasterio | Parity |
|---|---:|---:|---:|---|
| Legacy `rasterio` `normalize()` (reads LZW window) | 1 | 39.8 | 1.00× | Reference |
| Native `final_format` writer (in-memory window) | 1 | **7.5** | **5.3×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |
| Native `final_format` writer (in-memory window) | 4 | **3.9** | **10.2×** | 0 mask / 0 bit diff (base + `2×`/`4×`) |

---

## 4. Isolated `v0.24.0` Kernel & Opt-In GPU Benchmarks (vs. `v0.23.0`)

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

## 5. Follow-Up Qualification Roadmap

- **Large-grid Spring River (`p02`, 761M px) `v0.25.0` vs. `7.0.1` rerun**: Re-measure Spring River with `final_format`, `plan-bundle`, and resident GPU on `CLB01` once the Spring River archive is staged.
- **UMA & modern cloud GPU benchmarking**: Measure the GPU-enabled `v0.25.0` wheel on Apple Silicon (`Metal` UMA) and modern cloud GPUs (`RTX 4090` / `L40S` / `A100` / `H100`) to quantify resident multi-storm catalog throughput and zero-copy UMA performance.
- **Commander `RasFim` `"accelerator"` pass-through**: Expose `accelerator="auto" | "gpu" | "gpu_strict"` in `ras-commander`'s `RasFim.map_derived_max` and `RasFim.map_whole_simulation` so Python callers can select the bundled GPU kernels directly.
