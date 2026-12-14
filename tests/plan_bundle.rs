//! End-to-end 0-ULP parity verification of single-pass `plan-bundle` against separate
//! `sloping` (Max, velocity, shear_stress, derived reduce_max) and `whole-simulation`
//! invocations, plus native `area_matched` GeoTIFF delivery and GPU parity.
use ras_commander_fast_map::{
    final_tiff, native_output, plan_bundle, sloping_session, whole_simulation,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "fast-map-plan-bundle-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn write_f64_pairs(path: &Path, pairs: &[[f64; 2]]) {
    let mut buf = Vec::with_capacity(pairs.len() * 16);
    for &[a, b] in pairs {
        buf.extend_from_slice(&a.to_le_bytes());
        buf.extend_from_slice(&b.to_le_bytes());
    }
    fs::write(path, buf).unwrap();
}

fn write_i32_pairs(path: &Path, pairs: &[[i32; 2]]) {
    let mut buf = Vec::with_capacity(pairs.len() * 8);
    for &[a, b] in pairs {
        buf.extend_from_slice(&a.to_le_bytes());
        buf.extend_from_slice(&b.to_le_bytes());
    }
    fs::write(path, buf).unwrap();
}

fn write_f32s(path: &Path, vals: &[f32]) {
    let mut buf = Vec::with_capacity(vals.len() * 4);
    for &v in vals {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    fs::write(path, buf).unwrap();
}

fn read_f32s(path: &Path) -> Vec<f32> {
    let raw = fs::read(path).unwrap();
    assert_eq!(raw.len() % 4, 0);
    raw.chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}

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

fn assert_f32_zero_ulp(label: &str, got: &[f32], expected: &[f32]) {
    assert_eq!(got.len(), expected.len(), "{label}: length mismatch");
    for (i, (&a, &b)) in got.iter().zip(expected).enumerate() {
        assert_eq!(
            a.is_nan(),
            b.is_nan(),
            "{label}: NaN mask mismatch at {i}: got={a} exp={b}"
        );
        if !a.is_nan() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "{label}: ULP mismatch at {i}: got={a} ({:#x}) exp={b} ({:#x})",
                a.to_bits(),
                b.to_bits()
            );
        }
    }
}

/// Build a 2x2 physical square-cell mesh over [0..64] x [0..64] (each cell 32x32)
/// with 8 virtual boundary cells, 12 faces, 9 vertices, terrain GeoTIFF, normals,
/// shear tables, and 6 ordered timesteps + Max profile.
fn build_fixture(dir: &Path) {
    let width = 64_usize;
    let height = 64_usize;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();

    // Gently sloping terrain from 10.0 to 13.0 across 64x64 grid.
    let mut ground = vec![0.0_f32; width * height];
    for r in 0..height {
        for c in 0..width {
            ground[r * width + c] = 10.0 + (c as f32) * 0.03 + (r as f32) * 0.02;
        }
    }
    let fmt = native_output::FinalFormat {
        nodata: -9999.0,
        block_size: 32,
        zlevel: 1,
        full_grid: None,
        overview_factors: vec![],
        overview_resampling: native_output::OverviewResampling::Average,
    };
    let layout =
        final_tiff::Layout::new(&fmt, width, height, [0.0, 1.0, 0.0, 64.0, 0.0, -1.0]).unwrap();
    final_tiff::write(&dir.join("terrain.tif"), &ground, &layout, 26915, &pool).unwrap();

    // 9 vertices on 3x3 lattice: x in {0, 32, 64}, y in {0, 32, 64}.
    // v(row, col): 0:(0,0), 1:(32,0), 2:(64,0), 3:(0,32), 4:(32,32), 5:(64,32), 6:(0,64), 7:(32,64), 8:(64,64)
    let vertices: Vec<[f64; 2]> = vec![
        [0.0, 0.0],
        [32.0, 0.0],
        [64.0, 0.0],
        [0.0, 32.0],
        [32.0, 32.0],
        [64.0, 32.0],
        [0.0, 64.0],
        [32.0, 64.0],
        [64.0, 64.0],
    ];
    // 4 physical cells:
    // c0: [0,32]x[0,32]   center (16,16)
    // c1: [32,64]x[0,32]  center (48,16)
    // c2: [0,32]x[32,64]  center (16,48)
    // c3: [32,64]x[32,64] center (48,48)
    // 8 virtual cells (4..11), one per outer boundary face.
    // 12 faces (4 interior + 8 boundary):
    // Interior:
    //  f0: c0-c1, v1->v4 (vertical at x=32, y=0..32)
    //  f1: c2-c3, v4->v7 (vertical at x=32, y=32..64)
    //  f2: c0-c2, v3->v4 (horiz at y=32, x=0..32)
    //  f3: c1-c3, v4->v5 (horiz at y=32, x=32..64)
    // Boundary (physical cell first, virtual cell second):
    //  f4: c0-c4, v0->v1 (bottom-left)
    //  f5: c1-c5, v1->v2 (bottom-right)
    //  f6: c1-c6, v2->v5 (right-bottom)
    //  f7: c3-c7, v5->v8 (right-top)
    //  f8: c3-c8, v8->v7 (top-right)
    //  f9: c2-c9, v7->v6 (top-left)
    //  f10: c2-c10, v6->v3 (left-top)
    //  f11: c0-c11, v3->v0 (left-bottom)
    let centers: Vec<[f64; 2]> = vec![
        [16.0, 16.0],
        [48.0, 16.0],
        [16.0, 48.0],
        [48.0, 48.0],
        [16.0, -16.0],
        [48.0, -16.0],
        [80.0, 16.0],
        [80.0, 48.0],
        [48.0, 80.0],
        [16.0, 80.0],
        [-16.0, 48.0],
        [-16.0, 16.0],
    ];
    let face_cells: Vec<[i32; 2]> = vec![
        [0, 1],
        [2, 3],
        [0, 2],
        [1, 3],
        [0, 4],
        [1, 5],
        [1, 6],
        [3, 7],
        [3, 8],
        [2, 9],
        [2, 10],
        [0, 11],
    ];
    let face_vertices: Vec<[i32; 2]> = vec![
        [1, 4],
        [4, 7],
        [3, 4],
        [4, 5],
        [0, 1],
        [1, 2],
        [2, 5],
        [5, 8],
        [8, 7],
        [7, 6],
        [6, 3],
        [3, 0],
    ];
    // Cell face lists in CCW order around each cell
    let cell_face_lists: Vec<Vec<i32>> = vec![
        vec![4, 0, 2, 11],
        vec![5, 6, 3, 0],
        vec![2, 1, 9, 10],
        vec![3, 7, 8, 1],
        vec![4],
        vec![5],
        vec![6],
        vec![7],
        vec![8],
        vec![9],
        vec![10],
        vec![11],
    ];
    // Vertex incident face lists in CCW order around each vertex
    let vertex_face_lists: Vec<Vec<i32>> = vec![
        vec![4, 11],      // v0 (0,0)
        vec![5, 0, 4],    // v1 (32,0)
        vec![6, 5],       // v2 (64,0)
        vec![2, 10, 11],  // v3 (0,32)
        vec![3, 1, 2, 0], // v4 (32,32)
        vec![7, 3, 6],    // v5 (64,32)
        vec![10, 9],      // v6 (0,64)
        vec![9, 1, 8],    // v7 (32,64)
        vec![8, 7],       // v8 (64,64)
    ];

    let mut cell_info = Vec::new();
    let mut cell_faces = Vec::new();
    for list in &cell_face_lists {
        cell_info.push([cell_faces.len() as i32, list.len() as i32]);
        for &f in list {
            cell_faces.push([f, 1]);
        }
    }
    let mut vertex_info = Vec::new();
    let mut vertex_faces = Vec::new();
    for list in &vertex_face_lists {
        vertex_info.push([vertex_faces.len() as i32, list.len() as i32]);
        for &f in list {
            vertex_faces.push([f, 1]);
        }
    }
    let face_info: Vec<[i32; 2]> = vec![[0, 0]; 12];
    let face_points: Vec<[f64; 2]> = Vec::new();
    let cell_min: Vec<f32> = vec![10.0, 10.96, 10.64, 11.6];
    let face_min: Vec<f32> = vec![10.5; 12];

    write_f64_pairs(&dir.join("centers.bin"), &centers);
    write_i32_pairs(&dir.join("cell_info.bin"), &cell_info);
    write_i32_pairs(&dir.join("cell_faces.bin"), &cell_faces);
    write_f32s(&dir.join("cell_minimum.bin"), &cell_min);
    write_i32_pairs(&dir.join("face_vertices.bin"), &face_vertices);
    write_i32_pairs(&dir.join("face_cells.bin"), &face_cells);
    write_i32_pairs(&dir.join("face_info.bin"), &face_info);
    write_f64_pairs(&dir.join("face_points.bin"), &face_points);
    write_f32s(&dir.join("face_minimum.bin"), &face_min);
    write_f64_pairs(&dir.join("vertices.bin"), &vertices);
    write_i32_pairs(&dir.join("vertex_info.bin"), &vertex_info);
    write_i32_pairs(&dir.join("vertex_faces.bin"), &vertex_faces);

    let mesh_header = json!({
        "schema": "ras-commander-sloping-mesh/1",
        "arrays": {
            "centers": {"path": "centers.bin", "rows": centers.len()},
            "cell_info": {"path": "cell_info.bin", "rows": cell_info.len()},
            "cell_faces": {"path": "cell_faces.bin", "rows": cell_faces.len()},
            "cell_minimum": {"path": "cell_minimum.bin", "rows": cell_min.len()},
            "face_vertices": {"path": "face_vertices.bin", "rows": face_vertices.len()},
            "face_cells": {"path": "face_cells.bin", "rows": face_cells.len()},
            "face_info": {"path": "face_info.bin", "rows": face_info.len()},
            "face_points": {"path": "face_points.bin", "rows": face_points.len()},
            "face_minimum": {"path": "face_minimum.bin", "rows": face_min.len()},
            "vertices": {"path": "vertices.bin", "rows": vertices.len()},
            "vertex_info": {"path": "vertex_info.bin", "rows": vertex_info.len()},
            "vertex_faces": {"path": "vertex_faces.bin", "rows": vertex_faces.len()}
        }
    });
    fs::write(
        dir.join("mesh.json"),
        serde_json::to_vec(&mesh_header).unwrap(),
    )
    .unwrap();

    // Cell polygons WKB (4 physical cells)
    let polys = vec![
        vec![
            [0.0, 0.0],
            [32.0, 0.0],
            [32.0, 32.0],
            [0.0, 32.0],
            [0.0, 0.0],
        ],
        vec![
            [32.0, 0.0],
            [64.0, 0.0],
            [64.0, 32.0],
            [32.0, 32.0],
            [32.0, 0.0],
        ],
        vec![
            [0.0, 32.0],
            [32.0, 32.0],
            [32.0, 64.0],
            [0.0, 64.0],
            [0.0, 32.0],
        ],
        vec![
            [32.0, 32.0],
            [64.0, 32.0],
            [64.0, 64.0],
            [32.0, 64.0],
            [32.0, 32.0],
        ],
    ];
    fs::write(dir.join("cells.wkb"), polygon_wkb(&polys)).unwrap();

    // Face normals (nx, ny, length = 32.0) pointing from cell A to cell B
    let mut normals = Vec::with_capacity(12 * 3);
    for &[ca, cb] in &face_cells {
        let dx = (centers[cb as usize][0] - centers[ca as usize][0]) as f32;
        let dy = (centers[cb as usize][1] - centers[ca as usize][1]) as f32;
        let len = (dx * dx + dy * dy).sqrt();
        normals.extend_from_slice(&[dx / len, dy / len, 32.0_f32]);
    }
    write_f32s(&dir.join("normals.f32"), &normals);

    // Shear face hydraulic tables: 3 rows per face (elev 10.5, 13.0, 18.0)
    let mut t_info = Vec::with_capacity(12);
    let mut t_vals = Vec::new();
    for f in 0..12_i32 {
        t_info.push([f * 3, 3]);
        // (elevation, area, wetted_perimeter, mannings_n)
        t_vals.extend_from_slice(&[10.5_f32, 0.0, 0.0, 0.035]);
        t_vals.extend_from_slice(&[13.0_f32, 80.0, 37.0, 0.035]);
        t_vals.extend_from_slice(&[18.0_f32, 240.0, 47.0, 0.035]);
    }
    write_i32_pairs(&dir.join("tables_info.bin"), &t_info);
    write_f32s(&dir.join("tables_values.bin"), &t_vals);

    // 6 timesteps (rise then fall) + Max profile
    let wse_series: Vec<Vec<f32>> = vec![
        vec![
            10.8, 11.2, 11.0, 11.7, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        vec![
            12.2, 12.6, 12.4, 12.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        vec![
            14.5, 14.8, 14.2, 14.6, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        vec![
            15.2, 15.0, 14.9, 14.7, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        vec![
            13.1, 13.4, 13.0, 13.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
        vec![
            10.9, 11.1, 10.9, 11.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
    ];
    let mut shear_ws_all = Vec::new();
    let mut shear_fv_all = Vec::new();
    let mut max_wse = vec![f32::NEG_INFINITY; 12];
    let mut max_fv = vec![0.0_f32; 12];

    for (t, wse) in wse_series.iter().enumerate() {
        let fv: Vec<f32> = (0..12)
            .map(|f| {
                if f < 4 {
                    0.5 + (t as f32) * 0.45 + (f as f32) * 0.15
                } else {
                    0.0
                }
            })
            .collect();
        write_f32s(&dir.join(format!("t{t}_wse.f32")), wse);
        // Physical-cell-only file for standalone whole_simulation request
        write_f32s(&dir.join(format!("t{t}_wse_phys.f32")), &wse[..4]);
        write_f32s(&dir.join(format!("t{t}_fv.f32")), &fv);
        shear_ws_all.extend_from_slice(wse);
        shear_fv_all.extend_from_slice(&fv);
        for c in 0..12 {
            max_wse[c] = max_wse[c].max(wse[c]);
        }
        for f in 0..12 {
            max_fv[f] = max_fv[f].max(fv[f]);
        }
    }
    write_f32s(&dir.join("max_wse.f32"), &max_wse);
    write_f32s(&dir.join("max_fv.f32"), &max_fv);
    write_f32s(&dir.join("shear_ws_all.f32"), &shear_ws_all);
    write_f32s(&dir.join("shear_fv_all.f32"), &shear_fv_all);
}

#[test]
fn single_pass_plan_bundle_matches_all_10_separate_products_bit_for_bit() {
    let dir = scratch("all10");
    build_fixture(&dir);

    let owner_cells = json!([[0, 0], [0, 1], [0, 2], [0, 3]]);
    let shear_cfg = json!({
        "units": "US Customary",
        "meshes": [{
            "normals_file": "normals.f32",
            "tables_info_file": "tables_info.bin",
            "tables_values_file": "tables_values.bin",
            "table_rows": 36,
            "times": 6,
            "water_surface_file": "shear_ws_all.f32",
            "face_velocity_file": "shear_fv_all.f32"
        }]
    });

    // 1. Reference: separate sloping Max (depth, wse, velocity, shear_stress)
    let ref_max_req: sloping_session::Request = serde_json::from_value(json!({
        "schema": "ras-commander-sloping-request/1",
        "terrain": "terrain.tif",
        "epsg": 26915,
        "crs_identity": {"kind": "epsg"},
        "terrain_transform": [0.0, 1.0, 0.0, 64.0, 0.0, -1.0],
        "window": [0, 0, 64, 64],
        "geometry_file": "cells.wkb",
        "mesh_files": ["mesh.json"],
        "owner_cells": owner_cells,
        "velocity_normals_files": ["normals.f32"],
        "shear_stress": shear_cfg,
        "profiles": [{"id": "max", "values_files": ["max_wse.f32"], "face_velocity_files": ["max_fv.f32"]}],
        "threads": 2,
        "max_working_bytes": 536870912_u64
    }))
    .unwrap();
    let ref_max_out = dir.join("ref_max");
    let r = sloping_session::run(&ref_max_req, &dir, &ref_max_out).unwrap();
    assert_eq!(r["status"], "complete");

    // 2. Reference: separate sloping reduce_max (depth_x_velocity, depth_x_velocity_squared, froude)
    let ts_profiles: Vec<_> = (0..6)
        .map(|t| {
            json!({
                "id": format!("t{t}"),
                "values_files": [format!("t{t}_wse.f32")],
                "face_velocity_files": [format!("t{t}_fv.f32")]
            })
        })
        .collect();
    let ref_derived_req: sloping_session::Request = serde_json::from_value(json!({
        "schema": "ras-commander-sloping-request/1",
        "terrain": "terrain.tif",
        "epsg": 26915,
        "crs_identity": {"kind": "epsg"},
        "terrain_transform": [0.0, 1.0, 0.0, 64.0, 0.0, -1.0],
        "window": [0, 0, 64, 64],
        "geometry_file": "cells.wkb",
        "mesh_files": ["mesh.json"],
        "owner_cells": owner_cells,
        "velocity_normals_files": ["normals.f32"],
        "derived_products": ["depth_x_velocity", "depth_x_velocity_squared", "froude"],
        "gravity": 32.174,
        "reduce_max": true,
        "profiles": ts_profiles,
        "threads": 2,
        "max_working_bytes": 536870912_u64
    }))
    .unwrap();
    let ref_derived_out = dir.join("ref_derived");
    let r = sloping_session::run(&ref_derived_req, &dir, &ref_derived_out).unwrap();
    assert_eq!(r["status"], "complete");

    // 3. Reference: separate whole_simulation (arrival_time, duration, percent_inundated)
    let ws_profiles: Vec<_> = (0..6)
        .map(|t| json!({"id": format!("t{t}"), "values_file": format!("t{t}_wse_phys.f32")}))
        .collect();
    let ref_ws_req: whole_simulation::Request = serde_json::from_value(json!({
        "schema": "ras-commander-whole-simulation-request/1",
        "horizontal": {
            "schema": "ras2fim-horizontal-request/1",
            "terrain": "terrain.tif",
            "epsg": 26915,
            "crs_identity": {"kind": "epsg"},
            "terrain_transform": [0.0, 1.0, 0.0, 64.0, 0.0, -1.0],
            "window": [0, 0, 64, 64],
            "geometry_file": "cells.wkb",
            "cell_count": 4,
            "profiles": ws_profiles,
            "min_depth": 0.0,
            "threads": 2,
            "max_working_bytes": 536870912_u64
        },
        "times_hours": [0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
        "threshold": 0.5,
        "cell_minimum_file": "cell_minimum.bin",
        "products": ["arrival_time", "duration", "percent_inundated"]
    }))
    .unwrap();
    let ref_ws_out = dir.join("ref_ws");
    let r = whole_simulation::run(&ref_ws_req, &dir, &ref_ws_out).unwrap();
    assert_eq!(r["status"], "complete");

    // 4. Single-pass plan-bundle emitting ALL 10 products in raw .bin mode
    let bundle_json = json!({
        "schema": "ras-commander-plan-bundle-request/1",
        "terrain": "terrain.tif",
        "epsg": 26915,
        "crs_identity": {"kind": "epsg"},
        "terrain_transform": [0.0, 1.0, 0.0, 64.0, 0.0, -1.0],
        "window": [0, 0, 64, 64],
        "geometry_file": "cells.wkb",
        "mesh_files": ["mesh.json"],
        "owner_cells": owner_cells,
        "products": [
            "depth", "wse", "velocity", "shear_stress",
            "depth_x_velocity", "depth_x_velocity_squared", "froude",
            "arrival_time", "duration", "percent_inundated"
        ],
        "max_profile": {"id": "max", "values_files": ["max_wse.f32"], "face_velocity_files": ["max_fv.f32"]},
        "velocity_normals_files": ["normals.f32"],
        "gravity": 32.174,
        "shear_stress": shear_cfg,
        "timesteps": ts_profiles,
        "times_hours": [0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
        "threshold": 0.5,
        "reduce_max": true,
        "threads": 2,
        "max_working_bytes": 536870912_u64
    });
    let bundle_req: plan_bundle::Request = serde_json::from_value(bundle_json.clone()).unwrap();
    let bundle_out = dir.join("bundle_bin");
    let report = plan_bundle::run(&bundle_req, &dir, &bundle_out).unwrap();
    assert_eq!(report["status"], "complete");
    assert_eq!(report["products"].as_array().unwrap().len(), 10);

    // Verify 0-ULP bitwise parity on EVERY SINGLE ONE of the 10 products!
    for name in ["depth", "wse", "velocity", "shear_stress"] {
        assert_f32_zero_ulp(
            name,
            &read_f32s(&bundle_out.join(format!("{name}.bin"))),
            &read_f32s(&ref_max_out.join("max").join(format!("{name}.bin"))),
        );
    }
    for name in ["depth_x_velocity", "depth_x_velocity_squared", "froude"] {
        assert_f32_zero_ulp(
            name,
            &read_f32s(&bundle_out.join(format!("{name}.bin"))),
            &read_f32s(&ref_derived_out.join("max").join(format!("{name}.bin"))),
        );
    }
    for name in ["arrival_time", "duration", "percent_inundated"] {
        assert_f32_zero_ulp(
            name,
            &read_f32s(&bundle_out.join(format!("{name}.bin"))),
            &read_f32s(
                &ref_ws_out
                    .join("whole_simulation")
                    .join(format!("{name}.bin")),
            ),
        );
    }

    // 5. Single-pass plan-bundle with native `area_matched` GeoTIFF delivery!
    let mut tif_json = bundle_json.clone();
    tif_json["final_format"] = json!({
        "nodata": -9999.0,
        "block_size": 32,
        "zlevel": 6,
        "overview_factors": [2, 4],
        "overview_resampling": "area_matched"
    });
    let tif_req: plan_bundle::Request = serde_json::from_value(tif_json).unwrap();
    let tif_out = dir.join("bundle_tif");
    let tif_report = plan_bundle::run(&tif_req, &dir, &tif_out).unwrap();
    assert_eq!(tif_report["status"], "complete");
    for name in plan_bundle::ALL_PRODUCTS {
        let p = tif_out.join(format!("{name}.tif"));
        assert!(p.is_file(), "missing GeoTIFF for {name}");
        let bytes = fs::read(&p).unwrap();
        let ascii = String::from_utf8_lossy(&bytes);
        assert!(
            ascii.contains("area_matched_mean"),
            "{name}.tif missing area_matched_mean metadata"
        );
    }

    // 6. When compiled with `--features gpu` and GPU is available, verify 0-ULP GPU parity!
    #[cfg(feature = "gpu")]
    if ras_commander_fast_map::gpu::capabilities()["available"] == true {
        let mut gpu_json = bundle_json;
        gpu_json["accelerator"] = json!("gpu_strict");
        let gpu_req: plan_bundle::Request = serde_json::from_value(gpu_json).unwrap();
        let gpu_out = dir.join("bundle_gpu");
        let gpu_report = plan_bundle::run(&gpu_req, &dir, &gpu_out).unwrap();
        assert_eq!(gpu_report["status"], "complete");
        assert_eq!(
            gpu_report["gpu_telemetry"]["whole_simulation"]["executed"],
            "gpu"
        );
        assert_eq!(
            gpu_report["gpu_telemetry"]["derived_reduce_max"]["executed"],
            "gpu"
        );
        for name in plan_bundle::ALL_PRODUCTS {
            assert_f32_zero_ulp(
                &format!("gpu_{name}"),
                &read_f32s(&gpu_out.join(format!("{name}.bin"))),
                &read_f32s(&bundle_out.join(format!("{name}.bin"))),
            );
        }
    }

    fs::remove_dir_all(dir).unwrap();
}
