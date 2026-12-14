//! Phase 0–3 empirical benchmark & parity probe for CPU scalar, 11th Gen AVX2/AVX-512 SIMD,
//! and optional wgpu GPU kernels.
//!
//! Run with:
//!   cargo run --release --example accel_benchmark -- [threads]
use ras_commander_fast_map::{
    final_tiff, native_output, storage_area,
    velocity::{self, DERIVED},
};
use std::{fs, path::PathBuf, time::Instant};
use terrio::ops::rasterize::Grid;

fn polygon_wkb(rings: &[Vec<[f64; 2]>]) -> Vec<u8> {
    let mut out = Vec::new();
    for ring in rings {
        let mut wkb = vec![1_u8];
        wkb.extend(3_u32.to_le_bytes());
        wkb.extend(1_u32.to_le_bytes());
        wkb.extend((ring.len() as u32).to_le_bytes());
        for p in ring {
            wkb.extend(p[0].to_le_bytes());
            wkb.extend(p[1].to_le_bytes());
        }
        out.extend((wkb.len() as u32).to_le_bytes());
        out.extend(wkb);
    }
    out
}

fn make_ring(cx: f64, cy: f64, rx: f64, ry: f64, sides: usize) -> Vec<[f64; 2]> {
    let mut pts = Vec::with_capacity(sides + 1);
    for i in 0..sides {
        let theta = 2.0 * std::f64::consts::PI * (i as f64) / (sides as f64);
        let r_mod = 1.0 + 0.15 * (5.0 * theta).sin();
        pts.push([cx + rx * r_mod * theta.cos(), cy + ry * r_mod * theta.sin()]);
    }
    pts.push(pts[0]);
    pts
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fast-map-accel-bench-{}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn bench_storage_area(pool: &rayon::ThreadPool, threads: usize) {
    // 4096 x 4096 window (~16.78M px), realistic complex storage-area polygon (256 vertices)
    // similar to Bald Eagle p07 reservoir + 2D grid scale.
    let cols = 4096_usize;
    let rows = 4096_usize;
    let n = cols * rows;
    let dir = scratch("storage");
    let wkb_path = dir.join("sa.wkb");
    let ring = make_ring(1400.0, 2200.0, 900.0, 1100.0, 256);
    fs::write(&wkb_path, polygon_wkb(&[ring])).unwrap();

    let grid = Grid {
        geo_transform: [0.0, 1.0, 0.0, rows as f64, 0.0, -1.0],
        cols,
        rows,
        crs: Default::default(),
    };
    let owner = vec![0_u32; n];

    let t0 = Instant::now();
    let mut sa = storage_area::prepare(&wkb_path, 1, &grid, &owner, None, pool).unwrap();
    let prepare_s = t0.elapsed().as_secs_f64();

    // Populate synthetic ground elevations
    for (k, g) in sa.ground.iter_mut().enumerate() {
        *g = 500.0 + ((k % 1000) as f32) * 0.05;
    }
    let mut depth = vec![f32::NAN; n];
    let mut wse = vec![f32::NAN; n];
    let t1 = Instant::now();
    let visible = storage_area::apply(&sa, &[525.0], 0.0, &mut depth, &mut wse).unwrap();
    let apply_s = t1.elapsed().as_secs_f64();

    // Also benchmark 4 disjoint storage areas (overlap check path)
    let wkb4_path = dir.join("sa4.wkb");
    let rings4 = vec![
        make_ring(800.0, 800.0, 400.0, 400.0, 128),
        make_ring(3000.0, 800.0, 400.0, 400.0, 128),
        make_ring(800.0, 3000.0, 400.0, 400.0, 128),
        make_ring(3000.0, 3000.0, 400.0, 400.0, 128),
    ];
    fs::write(&wkb4_path, polygon_wkb(&rings4)).unwrap();
    let t2 = Instant::now();
    let sa4 = storage_area::prepare(&wkb4_path, 4, &grid, &owner, None, pool).unwrap();
    let prepare4_s = t2.elapsed().as_secs_f64();

    println!(
        "[storage_area] threads={threads} grid={cols}x{rows} sa1_px={} prepare_1={prepare_s:.4}s apply_1={apply_s:.4}s (vis={visible}) sa4_px={} prepare_4={prepare4_s:.4}s",
        sa.pixels.len(),
        sa4.pixels.len()
    );
    let _ = fs::remove_dir_all(&dir);
}

fn bench_derived_reduce_max(pool: &rayon::ThreadPool, threads: usize) {
    // 1M pixels x 64 output times (scaled from Davis 217 / Bald Eagle 433 times)
    let n = 1_000_000_usize;
    let steps = 64_usize;
    let names: Vec<String> = DERIVED.iter().map(|s| (*s).to_string()).collect();
    let depth: Vec<f32> = (0..n)
        .map(|i| {
            if i % 5 == 0 {
                f32::NAN
            } else {
                0.05 + ((i * 37) % 1000) as f32 * 0.015
            }
        })
        .collect();
    let vel: Vec<f32> = (0..n)
        .map(|i| {
            if i % 5 == 0 {
                f32::NAN
            } else {
                0.1 + ((i * 53) % 500) as f32 * 0.02
            }
        })
        .collect();

    let mut max_acc = vec![vec![f32::NAN; n]; names.len()];
    let t0 = Instant::now();
    for _ in 0..steps {
        let derived = velocity::derive_all_in_pool(&names, &depth, &vel, 32.174, pool).unwrap();
        for (acc, vals) in max_acc.iter_mut().zip(&derived) {
            velocity::accumulate_max_in_pool(acc, vals, pool);
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let per_step_ms = (elapsed / steps as f64) * 1000.0;

    let mut max_fused = vec![vec![f32::NAN; n]; names.len()];
    let t1 = Instant::now();
    for _ in 0..steps {
        velocity::accumulate_derived_max_in_pool(
            &names,
            &depth,
            &vel,
            32.174,
            &mut max_fused,
            pool,
        )
        .unwrap();
    }
    let elapsed_fused = t1.elapsed().as_secs_f64();
    let per_step_fused_ms = (elapsed_fused / steps as f64) * 1000.0;

    // Verify exact 0 ULP bitwise parity between separate and fused passes.
    for (a, b) in max_acc.iter().zip(&max_fused) {
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "fused mismatch at {i}");
        }
    }
    let checksum: f64 = max_acc
        .iter()
        .map(|v| {
            v.iter()
                .filter(|x| x.is_finite())
                .map(|&x| f64::from(x))
                .sum::<f64>()
        })
        .sum();
    println!(
        "[derived_reduce_max] threads={threads} px={n} steps={steps} split={elapsed:.4}s ({per_step_ms:.2}ms/step) fused={elapsed_fused:.4}s ({per_step_fused_ms:.2}ms/step, est_433={:.2}s) sum={checksum:.1}",
        per_step_fused_ms * 433.0 / 1000.0
    );
}

fn bench_final_tiff(pool: &rayon::ThreadPool, threads: usize) {
    let width = 4096_usize;
    let height = 4096_usize;
    let n = width * height;
    let dir = scratch("final_tiff");
    let tif = dir.join("out.tif");
    let data: Vec<f32> = (0..n)
        .map(|i| {
            let r = i / width;
            let c = i % width;
            if (r as isize - 2048).pow(2) + (c as isize - 2048).pow(2) < 1200_isize.pow(2) {
                0.5 + ((r * 7 + c * 13) % 1000) as f32 * 0.01
            } else {
                f32::NAN
            }
        })
        .collect();
    let fmt = native_output::FinalFormat {
        nodata: -9999.0,
        block_size: 256,
        zlevel: 6,
        full_grid: None,
        overview_factors: vec![2, 4, 8],
        overview_resampling: native_output::OverviewResampling::Average,
    };
    let layout = final_tiff::Layout::new(
        &fmt,
        width,
        height,
        [0.0, 1.0, 0.0, height as f64, 0.0, -1.0],
    )
    .unwrap();
    let t0 = Instant::now();
    let summary = final_tiff::write(&tif, &data, &layout, 26915, pool).unwrap();
    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "[final_tiff] threads={threads} grid={width}x{height} ovr=[2,4,8] total={elapsed:.4}s valid={} tiles={} shared={} bytes={}",
        summary.valid_pixels, summary.tiles, summary.shared_nodata_tiles, summary.file_bytes
    );
    let _ = fs::remove_dir_all(&dir);
}

fn bench_whole_simulation(pool: &rayon::ThreadPool, threads: usize) {
    // 1024 x 1024 = 1,048,576 px, 16,384 cells, 256 output times (Bald Eagle p05 pixel scale)
    let width = 1024_usize;
    let height = 1024_usize;
    let n = width * height;
    let cell_count = 16_384_usize;
    let times = 256_usize;
    let dir = scratch("whole_sim");
    let tif = dir.join("terrain.tif");
    let ground: Vec<f32> = (0..n)
        .map(|i| 100.0 + ((i % width) as f32) * 0.01 + ((i / width) as f32) * 0.005)
        .collect();
    let fmt = native_output::FinalFormat {
        nodata: -9999.0,
        block_size: 256,
        zlevel: 1,
        full_grid: None,
        overview_factors: vec![],
        overview_resampling: native_output::OverviewResampling::Average,
    };
    let layout = final_tiff::Layout::new(
        &fmt,
        width,
        height,
        [0.0, 1.0, 0.0, height as f64, 0.0, -1.0],
    )
    .unwrap();
    final_tiff::write(&tif, &ground, &layout, 26915, pool).unwrap();

    // Precomputed owner file (1..=cell_count)
    let mut owner_bytes = Vec::with_capacity(n * 4);
    for r in 0..height {
        for c in 0..width {
            let cell = (r / 8) * 128 + (c / 8) + 1;
            owner_bytes.extend_from_slice(&(cell as u32).to_le_bytes());
        }
    }
    fs::write(dir.join("owner.u32"), &owner_bytes).unwrap();

    let mut min_bytes = Vec::with_capacity(cell_count * 4);
    for c in 0..cell_count {
        let m = 100.0 + ((c % 128) as f32) * 0.08;
        min_bytes.extend_from_slice(&m.to_le_bytes());
    }
    fs::write(dir.join("cell_min.f32"), &min_bytes).unwrap();

    let mut profiles = Vec::with_capacity(times);
    let mut times_hours = Vec::with_capacity(times);
    let mut wse_buf = vec![0_u8; cell_count * 4];
    for t in 0..times {
        let phase = (t as f32 / times as f32) * std::f32::consts::PI;
        let wave = phase.sin();
        for c in 0..cell_count {
            let base = 100.0 + ((c % 128) as f32) * 0.08;
            let val = base + wave * 12.0 - 0.5;
            wse_buf[c * 4..c * 4 + 4].copy_from_slice(&val.to_le_bytes());
        }
        let fname = format!("t_{t:04}.f32");
        fs::write(dir.join(&fname), &wse_buf).unwrap();
        profiles.push(serde_json::json!({"id": format!("t{t}"), "values_file": fname}));
        times_hours.push(t as f64 * 0.25);
    }

    let req_json = serde_json::json!({
        "schema": "ras-commander-whole-simulation-request/1",
        "horizontal": {
            "schema": "ras2fim-horizontal-request/1",
            "terrain": "terrain.tif",
            "epsg": 26915,
            "crs_identity": {"kind": "epsg"},
            "terrain_transform": [0.0, 1.0, 0.0, height as f64, 0.0, -1.0],
            "window": [0, 0, width, height],
            "owner_file": "owner.u32",
            "cell_count": cell_count,
            "profiles": profiles,
            "min_depth": 0.0,
            "threads": threads,
            "max_working_bytes": 1_073_741_824_u64
        },
        "times_hours": times_hours,
        "threshold": 0.5,
        "cell_minimum_file": "cell_min.f32",
        "products": ["arrival_time", "duration", "percent_inundated"]
    });
    let req: ras_commander_fast_map::whole_simulation::Request =
        serde_json::from_value(req_json).unwrap();
    let out = dir.join("out");
    let t0 = Instant::now();
    let report = ras_commander_fast_map::whole_simulation::run(&req, &dir, &out).unwrap();
    let total = t0.elapsed().as_secs_f64();
    println!(
        "[whole_simulation] threads={threads} grid={width}x{height} cells={cell_count} times={times} total={total:.4}s product_s={:.4}s wet_px={}",
        report["whole_simulation"]["product_seconds"]
            .as_f64()
            .unwrap_or(0.0),
        report["whole_simulation"]["wet_pixels"]
            .as_u64()
            .unwrap_or(0),
    );

    #[cfg(feature = "gpu")]
    if threads == 4 {
        let mut gpu_req = req;
        gpu_req.accelerator = ras_commander_fast_map::gpu::Accelerator::GpuStrict;
        let out_gpu = dir.join("out_gpu");
        let t_g = Instant::now();
        let gpu_report =
            ras_commander_fast_map::whole_simulation::run(&gpu_req, &dir, &out_gpu).unwrap();
        let gpu_total = t_g.elapsed().as_secs_f64();
        let mut max_ulp = 0_u32;
        let mut mask_diff = 0_u64;
        for prod in ["arrival_time", "duration", "percent_inundated"] {
            let a = fs::read(out.join("whole_simulation").join(format!("{prod}.bin"))).unwrap();
            let b = fs::read(out_gpu.join("whole_simulation").join(format!("{prod}.bin"))).unwrap();
            assert_eq!(a.len(), b.len());
            for (ca, cb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
                let fa = f32::from_le_bytes(ca.try_into().unwrap());
                let fb = f32::from_le_bytes(cb.try_into().unwrap());
                if fa.is_nan() != fb.is_nan() {
                    mask_diff += 1;
                } else if !fa.is_nan() {
                    max_ulp = max_ulp.max(fa.to_bits().abs_diff(fb.to_bits()));
                }
            }
        }
        println!(
            "[kill_test_0A_whole_sim_gpu] total={gpu_total:.4}s (cpu_4t={total:.4}s, speedup={:.2}x) max_ulp={max_ulp} mask_diff={mask_diff} telemetry={}",
            total / gpu_total,
            gpu_report["gpu_telemetry"],
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(feature = "gpu")]
fn bench_gpu_derived_kill_tests(pool: &rayon::ThreadPool) {
    let n = 1_000_000_usize;
    let steps = 64_usize;
    let gravity = 32.174_f32;
    let names: Vec<String> = DERIVED.iter().map(|s| (*s).to_string()).collect();
    let depth: Vec<f32> = (0..n)
        .map(|i| {
            if i % 5 == 0 {
                f32::NAN
            } else {
                0.05 + ((i * 37) % 1000) as f32 * 0.015
            }
        })
        .collect();
    let vel: Vec<f32> = (0..n)
        .map(|i| {
            if i % 5 == 0 {
                f32::NAN
            } else {
                0.1 + ((i * 53) % 500) as f32 * 0.02
            }
        })
        .collect();

    let mut cpu_max = vec![vec![f32::NAN; n]; names.len()];
    let t_cpu = Instant::now();
    for _ in 0..steps {
        velocity::accumulate_derived_max_in_pool(&names, &depth, &vel, gravity, &mut cpu_max, pool)
            .unwrap();
    }
    let cpu_s = t_cpu.elapsed().as_secs_f64();

    // Kill-Test 0B: GPU double-single Froude + exact f32 dv / dv2
    let t_gpu = Instant::now();
    let mut sess = ras_commander_fast_map::gpu::DerivedMaxSession::new(
        ras_commander_fast_map::gpu::Accelerator::GpuStrict,
        512 << 20,
        n,
        &names,
        gravity,
    )
    .unwrap();
    for _ in 0..steps {
        sess.push_step(&depth, &vel).unwrap();
    }
    let (gpu_ds, tel_ds) = sess.finish().unwrap();
    let gpu_ds_s = t_gpu.elapsed().as_secs_f64();

    // Kill-Test 0C: plain f32 Froude audit
    let t_f32 = Instant::now();
    let mut sess_f32 = ras_commander_fast_map::gpu::DerivedMaxSession::new_with_mode(
        ras_commander_fast_map::gpu::Accelerator::GpuStrict,
        512 << 20,
        n,
        &names,
        gravity,
        true,
    )
    .unwrap();
    for _ in 0..steps {
        sess_f32.push_step(&depth, &vel).unwrap();
    }
    let (gpu_f32, _) = sess_f32.finish().unwrap();
    let gpu_f32_s = t_f32.elapsed().as_secs_f64();

    let audit = |a: &[f32], b: &[f32]| -> (u32, u64) {
        let mut max_ulp = 0_u32;
        let mut diffs = 0_u64;
        for (&x, &y) in a.iter().zip(b) {
            if x.is_nan() != y.is_nan() {
                diffs += 1;
                max_ulp = u32::MAX;
            } else if !x.is_nan() {
                let u = x.to_bits().abs_diff(y.to_bits());
                if u > 0 {
                    diffs += 1;
                    max_ulp = max_ulp.max(u);
                }
            }
        }
        (max_ulp, diffs)
    };
    let (dv_ulp, dv_diff) = audit(&cpu_max[0], &gpu_ds[0]);
    let (dv2_ulp, dv2_diff) = audit(&cpu_max[1], &gpu_ds[1]);
    let (fr_ds_ulp, fr_ds_diff) = audit(&cpu_max[2], &gpu_ds[2]);
    let (fr_f32_ulp, fr_f32_diff) = audit(&cpu_max[2], &gpu_f32[2]);
    println!(
        "[kill_test_0B_derived_gpu] px={n} steps={steps} cpu_4t={cpu_s:.4}s gpu_ds={gpu_ds_s:.4}s ({:.2}x) gpu_f32={gpu_f32_s:.4}s dv_ulp={dv_ulp}({dv_diff}) dv2_ulp={dv2_ulp}({dv2_diff}) tel={}",
        cpu_s / gpu_ds_s,
        serde_json::to_string(&tel_ds).unwrap(),
    );
    println!(
        "[kill_test_0C_froude_audit] samples={n} double_single_max_ulp={fr_ds_ulp} (diffs={fr_ds_diff}) plain_f32_max_ulp={fr_f32_ulp} (diffs={fr_f32_diff})"
    );
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "4".to_string());
    let thread_list: Vec<usize> = arg
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let thread_list = if thread_list.is_empty() {
        vec![4]
    } else {
        thread_list
    };
    println!(
        "=== ras-commander-fast-map accel_benchmark (simd={}, gpu={}) ===",
        ras_commander_fast_map::simd::capabilities(),
        ras_commander_fast_map::gpu::capabilities(),
    );
    for threads in thread_list {
        println!("--- threads={threads} ---");
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        bench_storage_area(&pool, threads);
        bench_derived_reduce_max(&pool, threads);
        bench_whole_simulation(&pool, threads);
        bench_final_tiff(&pool, threads);
        #[cfg(feature = "gpu")]
        if threads == 4 {
            bench_gpu_derived_kill_tests(&pool);
        }
    }
}
