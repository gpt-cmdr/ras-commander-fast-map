# iGPU (`wgpu`) & 11th Gen AVX2/AVX-512 SIMD Acceleration — Benchmarks & Parity Receipts

## Purpose & Real-World Impact

HEC-RAS solves 2D hydraulics on an unstructured vector mesh, yet those vector
results must be rasterized to produce inundation maps, regulatory deliverables,
and actionable **real-time flood forecasting** products. Historically,
vector-to-raster export has been one of the central operational bottlenecks:
even when a hydraulic model executes rapidly, exporting full-resolution rasters
was slow enough to force severe downsampling (degrading flood-depth accuracy at
roads, structures, and levees) or delay life-safety warnings.

The SIMD, `wgpu` GPU, single-pass `plan-bundle`, and native `area_matched` COG
methods implemented and verified here directly attack that mapping bottleneck at
strict **`0 ULP` Float32 parity**, helping unlock full-resolution, timely,
life-saving flood forecasting in production without sacrificing numerical
fidelity.

---

- **Branch**: `feat/igpu-simd-acceleration` (released in `v0.24.0`)
- **Host Hardware (`CLB08`)**: 11th Gen Intel Core i9-11900KF (8C / 16T, runtime `avx512f`, 16×`f32` / 8×`f64` lanes) + NVIDIA Quadro P2200 (5 GB VRAM, Vulkan backend)
- **Safety & Dependency Invariants**: `#![forbid(unsafe_code)]` preserved; zero C/C++ dependencies; `terrio` uses the CLB fork `0.10.0` (`47580aa1`, `docs/terrio-pin.md`), while `src/gpu.rs` is cleanly isolated behind opt-in `--features gpu`.
- **Default Numerical Contract**: Strict **`0 ULP`** IEEE-754 Float32 bitwise parity and `0` valid/nodata mask differences across all CPU SIMD, GPU, and single-pass `plan-bundle` paths.
- **Matched HEC-RAS 7.0.1 RASMapper End-to-End Comparison**: See [`docs/benchmarks.md`](../../docs/benchmarks.md) and [`docs/performance-comparison-rerun.md`](../../docs/performance-comparison-rerun.md) for the three-warm-sample alternating medians comparing Fast-Map against native HEC-RAS `7.0.1` RASMapper (`1.39×`–`2.90×` faster on `0.11.0` + legacy rasterio across Spring River, Bald Eagle, and Davis, 168/168 exact base+overview checks). The tables below measure the additional `v0.23.0 -> v0.24.0` kernel and GPU speedups separately without extrapolating onto the historical RASMapper medians.

---

## 1. Phase 0 vs Phase 1 — Universal AVX2/AVX-512 SIMD & `storage_area` Overhaul

Benchmark harness: `examples/accel_benchmark.rs` (`--release`, `CARGO_TARGET_DIR` on local SSD, `pulp 0.22.3` runtime-dispatched `avx512f`).

| Workload & Scope | Threads | Baseline `v0.23.0` | Phase 1 (SIMD + Overhaul) | Speedup | Parity |
|---|---:|---:|---:|---:|---|
| `storage_area` prepare (`4096×4096`, 1 complex poly, 3.14M px) | 1 | 0.1592 s | **0.0616 s** | **2.58×** | `0` pixel diffs vs terrio |
| `storage_area` prepare (`4096×4096`, 1 complex poly, 3.14M px) | 4 | 0.1542 s | **0.0215 s** | **7.17×** | `0` pixel diffs vs terrio |
| `storage_area` prepare (`4096×4096`, 1 complex poly, 3.14M px) | 8 | 0.2463 s | **0.0203 s** | **12.13×** | `0` pixel diffs vs terrio |
| `storage_area` prepare (`4096×4096`, 4 polys, 2.03M px) | 1 | 0.1239 s | **0.0380 s** | **3.26×** | `0` pixel diffs vs terrio |
| `storage_area` prepare (`4096×4096`, 4 polys, 2.03M px) | 4 | 0.1037 s | **0.0192 s** | **5.40×** | `0` pixel diffs vs terrio |
| `storage_area` prepare (`4096×4096`, 4 polys, 2.03M px) | 8 | 0.2024 s | **0.0187 s** | **10.82×** | `0` pixel diffs vs terrio |
| `storage_area` apply (`4096×4096`, 3.14M px, 1.57M vis) | 1 / 4 / 8 | 0.0111 / 0.0111 / 0.0162 s | **0.0060 / 0.0048 / 0.0048 s** | **1.85× / 2.31× / 3.38×** | `0 ULP` |
| `derived_reduce_max` (`1M px × 64 steps`, `d*v`, `d*v²`, `froude`) | 1 | 1.0996 s (est 433: 7.44 s) | **0.2230 s** (est 433: **1.51 s**) | **4.93×** | `0 ULP` (`sum=240712709.1`) |
| `derived_reduce_max` (`1M px × 64 steps`, `d*v`, `d*v²`, `froude`) | 4 | 0.5522 s (est 433: 3.74 s) | **0.0778 s** (est 433: **0.53 s**) | **7.10×** | `0 ULP` (`sum=240712709.1`) |
| `derived_reduce_max` (`1M px × 64 steps`, `d*v`, `d*v²`, `froude`) | 8 | 3.1164 s (est 433: 21.08 s) | **0.0679 s** (est 433: **0.46 s**) | **45.90×** | `0 ULP` (`sum=240712709.1`) |
| `whole_simulation` CPU (`1024×1024`, 16,384 cells, 256 times, all 3) | 1 | 3.8128 s | **0.8166 s** | **4.67×** | `0 ULP`, `0` mask diffs |
| `whole_simulation` CPU (`1024×1024`, 16,384 cells, 256 times, all 3) | 4 | 1.2779 s | **0.7955 s** | **1.61×** | `0 ULP`, `0` mask diffs |
| `whole_simulation` CPU (`1024×1024`, 16,384 cells, 256 times, all 3) | 8 | 1.4605 s | **0.7017 s** | **2.08×** | `0 ULP`, `0` mask diffs |
| `final_tiff` (`4096×4096`, DEFLATE-256, `average` ovr `[2,4,8]`) | 1 | 0.4121 s | **0.1007 s** | **4.09×** | Bit-identical TIFF bytes |
| `final_tiff` (`4096×4096`, DEFLATE-256, `average` ovr `[2,4,8]`) | 4 | 0.1077 s | **0.0805 s** | **1.34×** | Bit-identical TIFF bytes |
| `final_tiff` (`4096×4096`, DEFLATE-256, `average` ovr `[2,4,8]`) | 8 | 0.1792 s | **0.0628 s** | **2.85×** | Bit-identical TIFF bytes |

### Root Causes Eliminated
- **`storage_area.rs` (Bald Eagle p07 bottleneck)**: Replaced double WKB load + double single-threaded `terrio` burn (`RAYON_NUM_THREADS=1`) + full-window `Vec<u32>` allocations + sequential `select()` + `O(N log N)` sort in `read_ground` with a single-pass parallel GDAL-exact scanline rasterizer on the caller's Rayon pool, parallel `read_ground_in_pool`, and AVX2/AVX-512 `storage_area_apply_slice`.
- **`derived_reduce_max`**: Replaced 3× full-grid `.par_iter().collect()` allocations/timestep + 6 memory sweeps with fused zero-allocation `velocity::accumulate_derived_max_in_pool` using `f64` AVX-512/AVX2 SIMD for `froude` and `f32` SIMD for `d*v` / `(d*v)*v`.
- **`whole_simulation.rs`**: Converted 24 B/px AoS `Acc` to 16 B/px SoA (`first`, `last`, `count`, `state`), cached `pulp::Arch`, hoisted overflow checks out of per-vector inner loops, and added uniform-cell splat + dry-cell skip fast paths.

---

## 2. Phase 0/2 — Empirical GPU Kill-Tests (`--features gpu`, `wgpu 30.0.2`, Quadro P2200 Vulkan)

| Kill-Test | Workload | CPU (4T AVX-512) | GPU (`gpu_strict`) | Speedup | Parity Receipt | Gate Decision |
|---|---|---:|---:|---:|---|---|
| **0A: `whole_simulation`** | `1024×1024`, 16,384 cells, 256 times, all 3 products | 0.7955 s | **0.3010 s** (upload 18.3 ms, compute 3.0 ms, readback 38.3 ms; 8 batched dispatches) | **2.64×** vs 4T AVX-512 (**4.25×** vs `v0.23.0` 4T) | **`max_ulp = 0`, `mask_diff = 0`** across `arrival_time`, `duration`, `percent_inundated` | **PASS** — enabled for `auto`, `gpu`, `gpu_strict` |
| **0B: `derived_reduce_max`** | `1,000,000 px × 64 steps`, `d*v`, `d*v²`, `froude` | **0.0778 s** (0.1662 s cold) | 0.3970 s (upload 97.2 ms, compute 18.9 ms, readback/drain 277.9 ms; 64 dispatches) | 0.20× warm / 0.42× cold (PCIe upload-bound) | `dv_ulp = 0`, `dv2_ulp = 0`, `froude_ulp = 0` | **DISCRETE AUTO-OFFLOAD DISABLED** — `auto` keeps `derived_reduce_max` on fused AVX-512 CPU on discrete PCIe GPUs and only auto-offloads on UMA shared-memory iGPUs (`gpu`/`gpu_strict` remain explicitly callable) |
| **0C: Froude ULP Audit** | `1,000,000` samples × 64 steps, `g = 32.174` | Exact `f64` reference | Plain `f32` `v/sqrt(g*d)`: `max_ulp = 1`, **`257,000` diffs (25.7%)**; Exact 96-bit int midpoint (`vec3<u32>`): **`max_ulp = 0`, `0` diffs (0.0%)** | +8% shader cost vs plain `f32` | **100.0000% `0 ULP` exact** immune to DX12/Vulkan/Metal fast-math | **PASS** — exact 96-bit integer midpoint rounding ships as default GPU Froude |

### GPU Budget & Capabilities Contract
- Advertised under `engine.gpu_acceleration` in `ras2fim-batch method` (alongside `engine.simd`).
- Wire fields `"accelerator": "cpu" | "auto" | "gpu" | "gpu_strict"` (default `"cpu"`) and `"gpu_budget_bytes": u64 | null` accepted on `whole_simulation`, `horizontal`, `sloping`, and `plan_bundle`.
- UMA iGPUs (`uma_shared_memory == true`) charge GPU allocations against `max_working_bytes - cpu_planned_bytes` before reads.

---

## 3. Phase 3 — Native `area_matched` Overviews & Single-Pass `plan-bundle`

- **Phase 3A (`area_matched` Overviews in `src/final_tiff.rs`)**:
  - Added `"overview_resampling": "area_matched"` matching `ras2cng/cog.py` (`area_matched_mean`, coverage histogram threshold, 4-neighbor coherence, SplitMix64 `_dither(index, factor * 0x2545F491)`, `<GDALMetadata>` provenance tags `rio_overview` `resampling=area_matched_mean`, `overview_method`, `overview_factors`, `overview_base_valid_pixels`, `overview_area_ratios`).
  - Verified by `final_tiff::tests::area_matched_overviews_preserve_wet_area_and_are_thread_batch_invariant`: exact byte-for-byte invariance across thread counts (1 vs 4) and odd row batching, wet-area preservation across factors `[2, 4, 8]`, and shared-nodata handling on all-dry grids.
- **Phase 3B (Single-Pass `plan-bundle`, `ras-commander-plan-bundle/1`, `ras2fim-batch plan-bundle`)**:
  - Single terrain open/decode + single 2D/storage-area ownership burn + single mesh/stencil preparation emitting any subset of all 10 raster stored maps (`depth`, `wse`, `velocity`, `shear_stress`, `depth_x_velocity`, `depth_x_velocity_squared`, `froude`, `arrival_time`, `duration`, `percent_inundated`) in raw `.bin` or single-pass `final_format` (`average` or `area_matched`) GeoTIFFs.
  - Verified by `tests/plan_bundle.rs`: **exact `0 ULP` bitwise parity** on all 10 products vs separate `sloping` (Max + `reduce_max`) and `whole_simulation` invocations, on both CPU and `--features gpu` (`gpu_strict`), plus single-pass `area_matched` GeoTIFF emission for all 10 products.

---

## 4. Phase 4 Roadmap — Unified Memory Architectures (UMA) & Cloud Modern GPU Benchmarking

Empirical Kill-Test 0A & 0B on `CLB08` (2019 Pascal Quadro P2200 over PCIe 3.0) proved that actual GPU compute is already **4×–250× faster** than CPU (`3.0 ms` for `whole_simulation`, `18.9 ms` for `derived_reduce_max`), while PCIe 3.0 transfer overhead dominated `derived_reduce_max` (`375 ms` upload/drain vs `18.9 ms` compute). Two high-upside hardware classes remain to be benchmarked directly:

1. **Unified Memory Architectures (UMA) — Zero PCIe Copy Hop**:
   - **Apple Silicon (`Metal`, up to 400–546 GB/s UMA, 64–128 GB shared RAM)**: Run `accel_benchmark --features gpu -- 1,4,8`, `ras2fim-batch method`, and `cargo test --locked --features gpu --test plan_bundle` to verify `0 ULP` parity on Metal and measure `derived_reduce_max` / `whole_simulation` / large resident-terrain sweeps without PCIe transfer overhead.
   - **Intel 11th Gen+ iGPUs (`CLB01`/`CLB09` UHD 750/P750, Tiger Lake Iris Xe) & AMD Strix Halo (`256 GB/s` UMA)**: Calibrate `"accelerator": "auto"` break-even thresholds and evaluate zero-copy `wgpu` staging ring buffers on shared host memory.
2. **Cloud Modern Discrete GPUs (PCIe Gen4/Gen5 & 1–3+ TB/s VRAM)**:
   - Provision short-lived cloud benchmark runs on modern GPUs (**NVIDIA RTX 4090 / L40S / A100 / H100**, Vulkan/DX12) over large 50M–500M pixel eBFE / Spring River-scale domains to quantify resident multi-storm catalog and `plan-bundle` throughput and verify cross-vendor `0 ULP` parity.
3. **Matched Real-Model RASMapper Qualification**:
   - Execute matched alternating reruns against HEC-RAS `7.0.1` on Bald Eagle p05/p07, Davis p02, and Spring River on CLB self-hosted hosts to qualify opt-in `--features gpu` and single-pass `plan-bundle` on external real models (the synthetic parity suite and 53 `parity_harness` digests verify `0 ULP` parity in CI).

