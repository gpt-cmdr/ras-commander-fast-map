//! Effective terrain (`rasmapper-effective-terrain/2`): priority, footprint,
//! export-TIN gap fill, rounding, lattice, terrain modifications and refusals on small synthetic
//! sources.
use ras_commander_fast_map::effective_terrain::{
    self, Effective, Grid, METHOD_ID, NODATA, Request, quantize, snap_grid,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const EPSG: u32 = 26915;

fn scratch() -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "fast-map-effective-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn write_source(dir: &Path, name: &str, grid: Grid, values: Vec<f32>) {
    let effective = Effective {
        grid,
        values,
        report: Value::Null,
    };
    effective_terrain::write_geotiff(&dir.join(name), effective, EPSG).unwrap();
}

/// Level-0 tile mask with bit 0 set where `f(row, col)`.
fn write_mask(dir: &Path, name: &str, w: usize, h: usize, f: impl Fn(usize, usize) -> bool) {
    let (tx, ty) = (w.div_ceil(256), h.div_ceil(256));
    let mut m = vec![0_u8; tx * ty * 65536];
    for r in 0..h {
        for c in 0..w {
            if f(r, c) {
                m[((r / 256) * tx + c / 256) * 65536 + (r % 256) * 256 + c % 256] = 1;
            }
        }
    }
    fs::write(dir.join(name), m).unwrap();
}

/// Level-0 tile mask as terrain creation writes it: bit 0 where block
/// `valid(row, col)`, plus bits 16/8/4/2 on valid blocks whose neighbour
/// above/left/right/below is off (or outside the raster).
fn write_mask_with_edges(
    dir: &Path,
    name: &str,
    w: usize,
    h: usize,
    valid: impl Fn(usize, usize) -> bool,
) {
    let (tx, ty) = (w.div_ceil(256), h.div_ceil(256));
    let mut m = vec![0_u8; tx * ty * 65536];
    let on = |r: Option<usize>, c: Option<usize>| match (r, c) {
        (Some(r), Some(c)) if r < h && c < w => valid(r, c),
        _ => false,
    };
    for r in 0..h {
        for c in 0..w {
            if !valid(r, c) {
                continue;
            }
            let mut b = 1_u8;
            if !on(r.checked_sub(1), Some(c)) {
                b |= 16;
            }
            if !on(Some(r), c.checked_sub(1)) {
                b |= 8;
            }
            if !on(Some(r), Some(c + 1)) {
                b |= 4;
            }
            if !on(Some(r + 1), Some(c)) {
                b |= 2;
            }
            m[((r / 256) * tx + c / 256) * 65536 + (r % 256) * 256 + c % 256] = b;
        }
    }
    fs::write(dir.join(name), m).unwrap();
}

fn mask(name: &str, w: usize, h: usize) -> Value {
    json!({"path": name, "dtype": "|u1", "shape": [w.div_ceil(256) * h.div_ceil(256), 65536]})
}

fn request(sources: Value, extra: Value) -> Request {
    let mut v = json!({
        "schema": "ras-commander-effective-terrain-request/1",
        "sources": sources, "epsg": EPSG, "crs_identity": {"kind": "epsg"},
        "modifications": 0, "threads": 2, "max_working_bytes": 1u64 << 28,
    });
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    serde_json::from_value(v).unwrap()
}

fn grid(x: f64, y: f64, cell: f64, w: usize, h: usize) -> Grid {
    Grid {
        origin_x: x,
        origin_y: y,
        cell_size: cell,
        width: w,
        height: h,
    }
}

#[test]
fn capped_pier_renders_on_qualified_grids_and_refuses_other_cell_sizes() {
    let dir = scratch();
    let (x, y) = (740_000.0, 3_800_000.0);
    let epsg = 2275;
    write_mask(&dir, "pier.u1", 8, 8, |_, _| true);
    for cell in [2.0, 4.0, 8.0, 3.0] {
        let g = grid(x, y, cell, 8, 8);
        let path = format!("pier-{cell}.tif");
        effective_terrain::write_geotiff(
            &dir.join(&path),
            Effective {
                grid: g,
                values: vec![100.0; 64],
                report: Value::Null,
            },
            epsg,
        )
        .unwrap();
        let req = request(
            json!([{"path":path, "mask":mask("pier.u1", 8, 8)}]),
            json!({
                "schema": effective_terrain::SCHEMA,
                "epsg": epsg,
                "hecras_version": "6.6",
                "modifications": 1,
                "modification_layers": [{
                    "kind":"pier", "name":"pier", "priority":0,
                    "features":[{
                        "center":[x + 4.0 * cell, y - 4.0 * cell],
                        "width":2.0 * cell, "height":2.0 * cell,
                        "top":{"kind":"ellipse", "length":2.0 * cell},
                        "bottom":{"kind":"triangle", "length":cell},
                        "elevation_type":"SetValue", "elevation":110.0
                    }]
                }]
            }),
        );
        let result = effective_terrain::compute(&req, &dir);
        if cell == 3.0 {
            let error = match result {
                Ok(_) => panic!("unqualified pier grid accepted"),
                Err(error) => error,
            };
            assert!(error.to_string().contains("2-, 4-, or 8-ft"));
            continue;
        }
        let out = result.unwrap();
        for row in 0..8 {
            for col in 0..8 {
                let expected = if row == 7 || col == 7 {
                    NODATA
                } else if (1..=5).contains(&row) && (3..=4).contains(&col) {
                    110.0
                } else {
                    100.0
                };
                assert_eq!(
                    out.values[row * 8 + col],
                    expected,
                    "cell {cell}, ({row}, {col})"
                );
            }
        }
    }
}

#[test]
fn terrain_sampled_polygon_is_explicit_and_uses_the_source_elevation() {
    let dir = scratch();
    let g = grid(0.0, 8.0, 1.0, 8, 8);
    write_source(&dir, "source.tif", g, vec![100.0; 64]);
    write_mask(&dir, "source.mask", 8, 8, |r, c| r < 7 && c < 7);
    let sources = json!([{"path":"source.tif", "mask":mask("source.mask", 8, 8)}]);
    let extra = json!({
        "schema": effective_terrain::SCHEMA,
        "modifications": 1,
        "modification_layers": [{
            "kind":"polygon", "name":"sampled", "priority":0,
            "features":[{
                "rings":[[[1.25,6.75],[6.75,6.75],[6.75,1.25],[1.25,1.25]]],
                "generate_boundary":true, "elevation_type":"SetValue", "elevation":0.0
            }],
            "control_points":[{"x":3.5,"y":4.5,"elevation":50.0}]
        }]
    });
    let mut req = request(sources, extra);
    // 7.0.1 qualifies terrain-sampled polygon boundaries by default via the terrain profiler.
    let computed_default = effective_terrain::compute(&req, &dir).unwrap();
    assert_eq!(computed_default.values[3 * 8 + 3], 50.0);
    assert_eq!(computed_default.values[0], 100.0);
    // Under 6.6, terrain-sampled boundaries still require explicit opt-in.
    req.hecras_version = Some("6.6".into());
    assert!(matches!(
        effective_terrain::compute(&req, &dir),
        Err(ras_commander_fast_map::MapError::Unsupported(_))
    ));
    req.sample_terrain_boundaries = true;
    let computed = effective_terrain::compute(&req, &dir).unwrap();
    assert_eq!(computed.values[3 * 8 + 3], 50.0);
    assert_eq!(computed.values[0], 100.0);
    req.hecras_version = None;
    req.basis = Some("stored_map".into());
    assert!(req.validate().is_err());
    req.basis = None;
    let ras_commander_fast_map::terrain_mods::Layer::Polygon { features, .. } =
        &mut req.modification_layers[0]
    else {
        unreachable!()
    };
    features[0].rings[0][2][0] = 1.0e40;
    let error = effective_terrain::compute(&req, &dir).err().unwrap();
    assert!(error.to_string().contains("Float32 station range"));
    fs::remove_dir_all(dir).unwrap();
}

/// Plane z = 100 + 0.5 x + 0.25 y sampled at pixel centres, already on the 1/32 grid.
fn plane(g: &Grid) -> Vec<f32> {
    let mut v = Vec::with_capacity(g.width * g.height);
    for r in 0..g.height {
        for c in 0..g.width {
            let x = g.origin_x + (c as f64 + 0.5) * g.cell_size;
            let y = g.origin_y - (r as f64 + 0.5) * g.cell_size;
            v.push(quantize(100.0 + 0.5 * x + 0.25 * y));
        }
    }
    v
}

#[test]
fn rounding_is_binary32_then_one_thirty_second_ties_even() {
    assert_eq!(quantize(1.0 / 64.0), 0.0);
    assert_eq!(quantize(3.0 / 64.0), 2.0 / 32.0);
    assert_eq!(quantize(700.28125 + 0.0001), 700.28125);
    assert_eq!(quantize(-0.999), -1.0);
}

#[test]
fn lattice_snaps_outward() {
    let g = snap_grid([5.0, -3.0, 31.0, 19.0], 0.0, 0.0, 10.0).unwrap();
    assert_eq!(g, grid(0.0, 20.0, 10.0, 4, 3));
    // Exact multiples within tolerance do not grow the grid.
    let g = snap_grid([0.0, 0.0, 30.000000000001, 20.0], 0.0, 0.0, 10.0).unwrap();
    assert_eq!((g.width, g.height), (3, 2));
}

#[test]
fn single_source_interior_is_source_and_edges_need_a_full_quad() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    let values = plane(&g);
    write_source(&dir, "a.tif", g, values.clone());
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    let req = request(
        json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]),
        json!({}),
    );
    let out = effective_terrain::compute(&req, &dir).unwrap();
    assert_eq!(out.grid, g);
    for r in 0..12 {
        for c in 0..20 {
            let v = out.values[r * 20 + c];
            if r == 11 || c == 19 {
                // The quad of the last row/column leaves the raster.
                assert_eq!(v, NODATA, "({r},{c})");
            } else {
                assert_eq!(v, values[r * 20 + c], "({r},{c})");
            }
        }
    }
    // Schema 1 runs the /2 rule, so the receipt names /2.
    assert_eq!(out.report["method_id"], METHOD_ID);
}

#[test]
fn coarse_source_uses_the_two_diagonal_mean() {
    let dir = scratch();
    // 3 x 3 coarse source; one fine-lattice pixel inside its first quad.
    let g = grid(0.0, 30.0, 10.0, 3, 3);
    let v = vec![0.0, 32.0, 0.0, 64.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    write_source(&dir, "c.tif", g, v);
    write_mask(&dir, "c.u1", 3, 3, |_, _| true);
    let req = request(
        json!([{"path": "c.tif", "mask": mask("c.u1", 3, 3)}]),
        json!({"grid": {"origin_x": 0.0, "origin_y": 30.0, "cell_size": 2.0, "width": 15, "height": 15}}),
    );
    let out = effective_terrain::compute(&req, &dir).unwrap();
    // Pixel (row 3, col 4): x = 9, y = 23 -> tx = 0.4, ty = 0.2 in quad (0,0).
    let (tx, ty) = (0.4_f64, 0.2_f64);
    let (v00, v01, v10, v11) = (0.0, 32.0, 64.0, 0.0);
    let t0 = v00 + tx * (v01 - v00) + ty * (v11 - v01);
    let t1 = v00 + tx * (v01 - v00) + ty * (v10 - v00);
    let bilinear = (v00 * (1.0 - tx) + v01 * tx) * (1.0 - ty) + (v10 * (1.0 - tx) + v11 * tx) * ty;
    let got = out.values[3 * 15 + 4];
    assert_eq!(got, quantize((t0 + t1) / 2.0));
    assert_ne!(got, quantize(bilinear));
}

/// Two sources on one lattice: the high source has a hole; the low source
/// fills it, and its own pixels under the high source never show. Masks are
/// per render block (the quad between four cell centres), as terrain
/// creation writes them: a block is on when its four corners are valid and
/// no higher-priority source owns it.
#[test]
fn priority_footprint_and_fall_through() {
    let dir = scratch();
    let g = grid(0.0, 200.0, 10.0, 20, 20);
    let hole = |r: usize, c: usize| (8..12).contains(&r) && (8..12).contains(&c);
    let high: Vec<f32> = (0..400)
        .map(|i| if hole(i / 20, i % 20) { -9999.0 } else { 500.0 })
        .collect();
    let low = vec![100.0_f32; 400];
    write_source(&dir, "high.tif", g, high);
    write_source(&dir, "low.tif", g, low);
    let corners_valid = |r: usize, c: usize| {
        r + 1 < 20
            && c + 1 < 20
            && [(r, c), (r, c + 1), (r + 1, c), (r + 1, c + 1)]
                .iter()
                .all(|&(a, b)| !hole(a, b))
    };
    write_mask(&dir, "high.u1", 20, 20, corners_valid);
    // The low source owns only blocks the high source leaves off.
    write_mask(&dir, "low.u1", 20, 20, |r, c| {
        r + 1 < 20 && c + 1 < 20 && !corners_valid(r, c)
    });
    let srcs = json!([
        {"path": "high.tif", "mask": mask("high.u1", 20, 20)},
        {"path": "low.tif", "mask": mask("low.u1", 20, 20)},
    ]);
    let out = effective_terrain::compute(&request(srcs, json!({})), &dir).unwrap();
    let at = |r: usize, c: usize| out.values[r * 20 + c];
    assert_eq!(at(2, 2), 500.0);
    assert_eq!(at(5, 14), 500.0);
    assert_eq!(at(9, 9), 100.0, "hole filled from the lower source");
    assert_eq!(at(10, 10), 100.0);
    // Pixel (7,7) sits on a block corner: whichever adjacent block the
    // lattice picks, one of the two sources answers.
    assert!([100.0, 500.0].contains(&at(7, 7)));
    // Reversed priority with a mask that owns nothing: the low source never shows.
    write_mask(&dir, "none.u1", 20, 20, |_, _| false);
    let srcs = json!([
        {"path": "low.tif", "mask": mask("low.u1", 20, 20)},
        {"path": "high.tif", "mask": mask("none.u1", 20, 20)},
    ]);
    let out = effective_terrain::compute(&request(srcs, json!({})), &dir).unwrap();
    assert!(out.values.iter().all(|v| *v == 100.0 || *v == NODATA));
    assert_eq!(out.report["sources"][1]["pixels"], 0);
}

/// The request's stored stitch TIN is accepted for compatibility but no
/// longer part of the rule: RAS Mapper's export does not use it.
#[test]
fn stored_stitch_tin_is_accepted_and_not_used() {
    let dir = scratch();
    let g = grid(0.0, 100.0, 10.0, 10, 10);
    write_source(&dir, "a.tif", g, vec![50.0; 100]);
    write_mask(&dir, "a.u1", 10, 10, |_, _| true);
    let pts: [[f64; 4]; 3] = [
        [0.0, 100.0, 10.0, 10.0],
        [40.0, 100.0, 50.0, 10.0],
        [0.0, 60.0, 10.0, 10.0],
    ];
    let bytes: Vec<u8> = pts.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
    fs::write(dir.join("p.f8"), bytes).unwrap();
    let tri: Vec<u8> = [0_i32, 1, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
    fs::write(dir.join("t.i4"), tri).unwrap();
    let tin = json!({"points": {"path": "p.f8", "dtype": "<f8", "shape": [3, 4]},
                     "triangles": {"path": "t.i4", "dtype": "<i4", "shape": [1, 3]}});
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 10, 10)}]);
    let out = effective_terrain::compute(&request(srcs.clone(), json!({"stitch_tin": tin})), &dir)
        .unwrap();
    assert_eq!(out.values[0], 50.0);
    assert_eq!(out.values[1], 50.0);
    assert_eq!(out.report["stitch_tin"]["supplied"], true);
    assert_eq!(out.report["stitch_tin"]["used"], false);
    // Still validated.
    let bad = json!({"points": {"path": "p.f8", "dtype": "<f4", "shape": [3, 4]},
                     "triangles": {"path": "t.i4", "dtype": "<i4", "shape": [1, 3]}});
    let err = effective_terrain::compute(&request(srcs, json!({"stitch_tin": bad})), &dir);
    assert_eq!(err.err().unwrap().kind(), "invalid");
}

/// A nodata source column `gap` cells wide: one cell (two off render
/// blocks) is bridged by the per-tile export TIN with the linear value
/// across the gap; two cells are not.
fn gap_terrain(gap: usize) -> (Vec<f32>, Vec<f32>) {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    let plane_values = plane(&g);
    let hole = |c: usize| (8..8 + gap).contains(&c);
    let values: Vec<f32> = (0..240)
        .map(|i| {
            if hole(i % 20) {
                NODATA
            } else {
                plane_values[i]
            }
        })
        .collect();
    write_source(&dir, "a.tif", g, values);
    write_mask_with_edges(&dir, "a.u1", 20, 12, |r, c| {
        r + 1 < 12 && c + 1 < 20 && !hole(c) && !hole(c + 1)
    });
    let req = request(
        json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]),
        json!({}),
    );
    let out = effective_terrain::compute(&req, &dir).unwrap();
    assert!(out.report["export_tin"]["segments"].as_u64().unwrap() > 0);
    assert_eq!(out.report["export_tin"]["failed_tiles"], 0);
    (out.values, plane_values)
}

#[test]
fn export_tin_bridges_a_one_cell_gap() {
    let (out, plane_values) = gap_terrain(1);
    for r in 1..11 {
        for c in [7, 8] {
            let i = r * 20 + c;
            assert_eq!(out[i], plane_values[i], "({r},{c})");
        }
    }
}

#[test]
fn export_tin_leaves_a_two_cell_gap() {
    let (out, _) = gap_terrain(2);
    for r in 0..12 {
        for c in [8, 9] {
            assert_eq!(out[r * 20 + c], NODATA, "({r},{c})");
        }
    }
}

#[test]
fn refusals_before_reads() {
    let dir = scratch();
    let srcs = json!([{"path": "missing.tif", "mask": mask("m.u1", 10, 10)}]);
    let mods = request(srcs.clone(), json!({"modifications": 1}));
    assert_eq!(
        effective_terrain::compute(&mods, &dir)
            .err()
            .unwrap()
            .kind(),
        "unsupported"
    );
    let schema = request(srcs.clone(), json!({"schema": "x"}));
    assert_eq!(
        effective_terrain::compute(&schema, &dir)
            .err()
            .unwrap()
            .kind(),
        "invalid"
    );
    let bad_mask = request(
        json!([{"path": "missing.tif", "mask": {"path": "m.u1", "dtype": "|u1", "shape": [1, 10]}}]),
        json!({}),
    );
    assert_eq!(
        effective_terrain::compute(&bad_mask, &dir)
            .err()
            .unwrap()
            .kind(),
        "invalid"
    );
    let none = request(json!([]), json!({}));
    assert!(effective_terrain::compute(&none, &dir).is_err());
}

#[test]
fn mask_shape_and_budget_are_checked() {
    let dir = scratch();
    let g = grid(0.0, 100.0, 10.0, 10, 10);
    write_source(&dir, "a.tif", g, vec![1.0; 100]);
    write_mask(&dir, "a.u1", 10, 10, |_, _| true);
    let wrong =
        json!([{"path": "a.tif", "mask": {"path": "a.u1", "dtype": "|u1", "shape": [2, 65536]}}]);
    assert_eq!(
        effective_terrain::compute(&request(wrong, json!({})), &dir)
            .err()
            .unwrap()
            .kind(),
        "invalid"
    );
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 10, 10)}]);
    let tiny = request(srcs, json!({"max_working_bytes": 64}));
    assert_eq!(
        effective_terrain::compute(&tiny, &dir)
            .err()
            .unwrap()
            .kind(),
        "budget"
    );
}

#[test]
fn run_writes_tiled_geotiff_and_report() {
    let dir = scratch();
    let g = grid(0.0, 100.0, 10.0, 10, 10);
    write_source(&dir, "a.tif", g, plane(&g));
    write_mask(&dir, "a.u1", 10, 10, |_, _| true);
    let req = request(
        json!([{"path": "a.tif", "mask": mask("a.u1", 10, 10)}]),
        json!({}),
    );
    let out = dir.join("out");
    let report = effective_terrain::run(&req, &dir, &out).unwrap();
    assert_eq!(report["status"], "complete");
    let info = ras_commander_fast_map::terrain::inspect(
        out.join("effective_terrain.tif").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!((info.width, info.height), (10, 10));
    assert_eq!(info.nodata, Some(NODATA as f64));
    assert_eq!(info.block, (256, 256));
    assert!(out.join("report.json").is_file());
}

/// Schema 2: modification layers are applied after the mosaic, Priority 0
/// last (it wins), and every result is rounded like the terrain.
#[test]
fn modifications_follow_priority_and_round() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "a.tif", g, vec![50.0; 20 * 12]);
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    // A SetValue pad (Priority 1) and a SetIfLower pad (Priority 0) over the
    // same cells: Priority 0 is applied last, so the lower value survives.
    let ring = json!([[
        [1040.0, 1920.0],
        [1120.0, 1920.0],
        [1120.0, 1980.0],
        [1040.0, 1980.0]
    ]]);
    let req = request(
        json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]),
        json!({
            "schema": "ras-commander-effective-terrain-request/2",
            "modifications": 2,
            "modification_layers": [
                {"kind": "polygon", "name": "cut", "priority": 0,
                 "features": [{"elevation_type": "SetIfLower", "elevation": 40.01, "rings": ring}]},
                {"kind": "polygon", "name": "pad", "priority": 1,
                 "features": [{"elevation_type": "SetValue", "elevation": 60.0, "rings": ring}]}
            ]
        }),
    );
    let out = effective_terrain::compute(&req, &dir).unwrap();
    // Pixel (row 5, col 6): centre (1065, 1945) is inside both pads.
    assert_eq!(out.values[5 * 20 + 6], quantize(40.01));
    assert_eq!(out.values[0], 50.0);
    let layers = out.report["modifications"]["layers"].as_array().unwrap();
    assert_eq!(layers[0]["name"], "pad");
    assert_eq!(layers[1]["name"], "cut");
    assert_eq!(out.report["method_id"], METHOD_ID);
}

#[test]
fn prepared_levee_requires_a_matching_factor_one_export() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "a.tif", g, vec![50.0; 20 * 12]);
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    let sources = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]);
    let extra = json!({
        "schema": "ras-commander-effective-terrain-request/2",
        "modifications": 1, "hecras_version": "6.6",
        "modification_layers": [{"kind": "prepared_levee", "name": "levee", "priority": 0,
            "release": "6.6", "features": [{
                "points": [[1040.0, 1920.0, 70.0], [1120.0, 1920.0, 70.0], [1040.0, 1980.0, 70.0]],
                "triangles": [[0, 1, 2]]
            }]}]
    });
    let out = effective_terrain::compute(&request(sources.clone(), extra.clone()), &dir).unwrap();
    assert_eq!(out.values[5 * 20 + 6], 70.0);
    assert_eq!(out.values[0], 50.0);
    let mut padded = extra.clone();
    padded["hecras_version"] = json!(" 6.6 ");
    let padded = effective_terrain::compute(&request(sources.clone(), padded), &dir).unwrap();
    assert_eq!(padded.values, out.values);

    for (field, value) in [
        ("hecras_version", json!("7.0.1")),
        ("basis", json!("stored_map")),
        ("downsample_factor", json!(2)),
    ] {
        let mut unsupported = extra.clone();
        unsupported[field] = value;
        assert!(
            request(sources.clone(), unsupported)
                .validate()
                .unwrap_err()
                .to_string()
                .contains("prepared levee")
        );
    }
}

#[test]
fn ordinary_disjoint_extent_returns_the_snapped_nodata_grid() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 4.0, 4, 4);
    write_source(&dir, "a.tif", g, vec![50.0; 16]);
    write_mask(&dir, "a.u1", 4, 4, |_, _| true);
    let sources = json!([{"path": "a.tif", "mask": mask("a.u1", 4, 4)}]);
    let extra =
        json!({"schema": effective_terrain::SCHEMA, "extent": [1032.0,1984.0,1048.0,2000.0]});
    let output =
        effective_terrain::compute(&request(sources.clone(), extra.clone()), &dir).unwrap();
    assert_eq!(output.grid, grid(1032.0, 2000.0, 4.0, 4, 4));
    assert!(output.values.iter().all(|&z| z == NODATA));

    let mut coarse = extra;
    coarse["downsample_factor"] = json!(2);
    assert!(
        effective_terrain::compute(&request(sources, coarse), &dir)
            .err()
            .expect("disjoint native coarse export must refuse")
            .to_string()
            .contains("does not intersect")
    );
}

/// Every accepted HEC-RAS release label gives the same pixels as its rule,
/// the report names both, and the method record advertises the table.
#[test]
fn hecras_release_labels_follow_their_rule() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "a.tif", g, vec![50.0; 20 * 12]);
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    let ring = json!([[
        [1040.0, 1920.0],
        [1120.0, 1920.0],
        [1120.0, 1980.0],
        [1040.0, 1980.0]
    ]]);
    let build = |version: Option<&str>| {
        let mut extra = json!({
            "schema": "ras-commander-effective-terrain-request/2",
            "modifications": 1,
            "modification_layers": [{"kind": "polygon", "name": "pad", "priority": 0,
                "features": [{"elevation_type": "SetValue", "elevation": 60.0, "rings": ring}]}]
        });
        if let Some(v) = version {
            extra["hecras_version"] = json!(v);
        }
        let req = request(
            json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]),
            extra,
        );
        effective_terrain::compute(&req, &dir).unwrap()
    };
    let default = build(None);
    assert_eq!(default.report["modifications"]["hecras_rule"], "7.0.1");
    assert_eq!(
        default.report["modifications"]["hecras_version"],
        Value::Null
    );
    let record = effective_terrain::method_record();
    let table = record["hecras_versions"].as_object().unwrap();
    let legacy_edge_rule = &record["export_tin_legacy_edges"]["rule_id"];
    assert_eq!(legacy_edge_rule, "rasmapper-export-tin-legacy-edge/1");
    assert!(default.report["export_tin"]["legacy_edge_rule"].is_null());
    for (label, rule) in [
        ("6.6", "6.6"),
        ("6.7", "6.7"),
        ("6.7 Beta 4", "6.7"),
        ("6.7 Beta 5", "6.7"),
        ("7.0", "7.0.1"),
        ("7.0.0", "7.0.1"),
        ("7.0.1", "7.0.1"),
        ("7.0.2", "7.0.1"),
    ] {
        assert_eq!(table[label], rule, "{label}");
        let out = build(Some(label));
        assert_eq!(out.report["modifications"]["hecras_rule"], rule);
        assert_eq!(out.report["modifications"]["hecras_version"], label);
        if label == "6.6" {
            assert_eq!(
                &out.report["export_tin"]["legacy_edge_rule"],
                legacy_edge_rule
            );
            assert_eq!(out.report["export_tin"]["legacy_edge_pixels"], 0);
            assert_eq!(out.report["export_tin"]["legacy_edge_failed_tiles"], 0);
            assert_eq!(out.report["export_tin"]["legacy_edge_failures"], json!([]));
        } else {
            assert!(out.report["export_tin"]["legacy_edge_rule"].is_null());
        }
        assert!(
            out.values
                .iter()
                .zip(&default.values)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
    assert_eq!(table.len(), 8);
}

#[test]
fn unqualified_hecras_version_is_refused_before_reads() {
    // The source does not exist: the refusal must come before any read.
    let dir = scratch();
    let srcs = json!([{"path": "missing.tif", "mask": mask("m.u1", 10, 10)}]);
    for schema in [
        "ras-commander-effective-terrain-request/1",
        "ras-commander-effective-terrain-request/2",
    ] {
        for version in ["6.5", "6.4.1", "7.1", "7.0.3", "6.60", "latest"] {
            let req = request(
                srcs.clone(),
                json!({"schema": schema, "hecras_version": version}),
            );
            let err = effective_terrain::compute(&req, &dir).err().unwrap();
            assert_eq!(err.kind(), "unsupported", "{err:?}");
            let text = format!("{err:?}");
            assert!(
                text.contains("not a qualified HEC-RAS release") && text.contains(version),
                "{text}"
            );
        }
    }
}

#[test]
fn multi_part_polygon_is_refused_before_reads() {
    // The source does not exist: the refusal must come before any read.
    let dir = scratch();
    let srcs = json!([{"path": "missing.tif", "mask": mask("m.u1", 10, 10)}]);
    let outer = json!([[0.0, 0.0], [60.0, 0.0], [60.0, 60.0], [0.0, 60.0]]);
    let hole = json!([[20.0, 20.0], [20.0, 40.0], [40.0, 40.0], [40.0, 20.0]]);
    for version in ["7.0.1", "6.6", "6.7", "7.0.2"] {
        let req = request(
            srcs.clone(),
            json!({"schema": "ras-commander-effective-terrain-request/2", "modifications": 1,
                   "hecras_version": version, "modification_layers": [
                {"kind": "polygon", "name": "pad", "priority": 0,
                 "features": [{"elevation_type": "SetValue", "elevation": 1.0, "rings": [outer, hole]}]}]}),
        );
        let err = effective_terrain::compute(&req, &dir).err().unwrap();
        assert_eq!(err.kind(), "unsupported", "{err:?}");
        assert!(format!("{err:?}").contains("multi-part"), "{err:?}");
    }
}

#[test]
fn modification_count_must_match_and_v1_refuses_layers() {
    let dir = scratch();
    let srcs = json!([{"path": "missing.tif", "mask": mask("m.u1", 10, 10)}]);
    let layer = json!([{"kind": "ellipse", "name": "e", "priority": 0,
        "features": [{"elevation_type": "SetValue", "elevation": 1.0, "center": [0.0, 0.0], "radius_x": 1.0, "radius_y": 1.0}]}]);
    let mismatch = request(
        srcs.clone(),
        json!({"schema": "ras-commander-effective-terrain-request/2", "modifications": 2, "modification_layers": layer.clone()}),
    );
    assert_eq!(
        effective_terrain::compute(&mismatch, &dir)
            .err()
            .unwrap()
            .kind(),
        "invalid"
    );
    let v1 = request(
        srcs.clone(),
        json!({"modifications": 1, "modification_layers": layer}),
    );
    assert_eq!(
        effective_terrain::compute(&v1, &dir).err().unwrap().kind(),
        "unsupported"
    );
    let ground_line_set_value = request(
        srcs,
        json!({"schema": "ras-commander-effective-terrain-request/2", "modifications": 1, "modification_layers": [
            {"kind": "ground_line", "name": "g", "priority": 0, "subtype": "levee", "features": [
                {"elevation_type": "SetValue", "top_width": 2.0, "left_slope": 1.0, "right_slope": 1.0,
                 "max_reach": 10.0, "points": [[0.0, 0.0], [5.0, 0.0]], "profile": [[0.0, 1.0], [5.0, 1.0]]}]}]}),
    );
    assert_eq!(
        effective_terrain::compute(&ground_line_set_value, &dir)
            .err()
            .unwrap()
            .kind(),
        "unsupported"
    );
}

#[test]
fn level_zero_serial_export_order_uses_the_measured_id_and_disables_centering() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "a.tif", g, vec![50.0; 20 * 12]);
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    let sources = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]);
    for (version, type_id, coordinates) in [("6.6", 93, "AXYZM"), ("7.0.1", 95, "AX")] {
        let mut req = request(
            sources.clone(),
            json!({"schema": effective_terrain::SCHEMA, "hecras_version": version,
                   "serial_export_tin_hash_type_id": type_id}),
        );
        let output = effective_terrain::compute(&req, &dir).unwrap();
        let tin = &output.report["export_tin"];
        assert_eq!(
            tin["serial_order_rule"],
            "rasmapper-native-serial-segment-order/1"
        );
        assert_eq!(tin["hash_type_id"], type_id);
        assert_eq!(tin["collect_workers"], 1);
        assert_eq!(tin["segment_hash_coordinates"], coordinates);
        assert_eq!(tin["edge_scan"], "visited_block_tiles");
        assert!(tin["tie_rule"].is_null());
        req.center_export_tin_ties = Some(true);
        assert!(req.validate().is_err());
        req.center_export_tin_ties = None;
        req.basis = Some("stored_map".into());
        assert!(req.validate().is_err());
        req.basis = None;
        req.schema = effective_terrain::SCHEMA_V1.into();
        assert!(req.validate().is_err());
        req.schema = effective_terrain::SCHEMA.into();
        req.hecras_version = None;
        assert!(req.validate().is_err());
    }
}

/// Stored-map basis: the source's own cells, its last row and column
/// included (the export leaves them nodata), source nodata kept, no rounding.
#[test]
fn stored_map_basis_is_the_source_cells() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    // Off the 1/32 grid, so rounding would show.
    let mut values: Vec<f32> = (0..20 * 12).map(|i| 100.0 + i as f32 * 0.01).collect();
    values[3 * 20 + 4] = NODATA;
    values[7 * 20 + 9] = f32::NAN;
    write_source(&dir, "a.tif", g, values.clone());
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]);
    let export = effective_terrain::compute(&request(srcs.clone(), json!({})), &dir).unwrap();
    assert_eq!(export.report["basis"], "export");
    assert_eq!(
        export.report["export_tin"]["tie_rule"],
        "center-two-step-cocircular-diagonals/1"
    );
    let opt_out = request(srcs.clone(), json!({"center_export_tin_ties": false}));
    let previous = effective_terrain::compute(&opt_out, &dir).unwrap();
    assert!(previous.report["export_tin"]["tie_rule"].is_null());
    let invalid = request(
        srcs.clone(),
        json!({"basis": "stored_map", "center_export_tin_ties": true}),
    );
    assert!(invalid.validate().is_err());
    let out =
        effective_terrain::compute(&request(srcs, json!({"basis": "stored_map"})), &dir).unwrap();
    assert_eq!(out.grid, g);
    assert_eq!(out.report["basis"], "stored_map");
    assert_eq!(
        out.report["basis_rule_id"],
        "rasmapper-stored-map-terrain/1"
    );
    assert_eq!(out.report["method_id"], METHOD_ID);
    for (i, (&v, &s)) in out.values.iter().zip(&values).enumerate() {
        let want = if s.is_nan() { NODATA } else { s };
        assert_eq!(v.to_bits(), want.to_bits(), "pixel {i}");
    }
    assert_eq!(out.report["valid_pixels"], 20 * 12 - 2);
    // The export answers neither the last row nor the last column.
    assert_eq!(export.values[11 * 20 + 3], NODATA);
    assert_eq!(export.values[2 * 20 + 19], NODATA);
    assert_eq!(out.values[11 * 20 + 3], values[11 * 20 + 3]);
    assert_eq!(out.values[2 * 20 + 19], values[2 * 20 + 19]);
}

/// Stored-map basis with modifications: the same footprint as the export,
/// but binary32 values without the 1/32 rounding.
#[test]
fn stored_map_basis_keeps_modifications_unrounded() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "a.tif", g, vec![50.0; 20 * 12]);
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    // Touches the last row and column.
    let ring = json!([[
        [1040.0, 1875.0],
        [1205.0, 1875.0],
        [1205.0, 1980.0],
        [1040.0, 1980.0]
    ]]);
    let extra = |basis: Option<&str>| {
        let mut v = json!({
            "schema": "ras-commander-effective-terrain-request/2",
            "modifications": 2,
            "modification_layers": [
                {"kind": "polygon", "name": "cut", "priority": 0,
                 "features": [{"elevation_type": "SetIfLower", "elevation": 40.01, "rings": ring}]},
                {"kind": "polygon", "name": "pad", "priority": 1,
                 "features": [{"elevation_type": "SetValue", "elevation": 60.0, "rings": ring}]}
            ]
        });
        if let Some(b) = basis {
            v["basis"] = b.into();
        }
        v
    };
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]);
    let export = effective_terrain::compute(&request(srcs.clone(), extra(None)), &dir).unwrap();
    let stored =
        effective_terrain::compute(&request(srcs, extra(Some("stored_map"))), &dir).unwrap();
    assert_eq!(stored.values[5 * 20 + 6], 40.01_f32);
    assert_eq!(export.values[5 * 20 + 6], quantize(40.01));
    let mut modified = 0;
    for r in 0..12 {
        for c in 0..20 {
            let (e, s) = (export.values[r * 20 + c], stored.values[r * 20 + c]);
            if r == 11 || c == 19 {
                // The export leaves these nodata; the modification still sets
                // them (a nodata pixel takes the modification value).
                assert!(s == 50.0 || s == 40.01_f32, "({r},{c}) {s}");
                if s != 50.0 {
                    modified += 1;
                }
                continue;
            }
            if e == 50.0 {
                assert_eq!(s, 50.0, "({r},{c})");
            } else {
                assert_eq!(e, quantize(40.01), "({r},{c})");
                assert_eq!(s, 40.01_f32, "({r},{c})");
            }
        }
    }
    assert!(modified > 0, "the ring covers last-row/column pixels");
    assert_eq!(
        stored.report["modifications"]["layers"],
        export.report["modifications"]["layers"]
    );
}

#[test]
fn stored_map_basis_refusals() {
    let dir = scratch();
    let g = grid(1000.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "a.tif", g, plane(&g));
    write_source(&dir, "b.tif", g, plane(&g));
    write_mask(&dir, "a.u1", 20, 12, |_, _| true);
    let one = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)}]);
    let two = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)},
                     {"path": "b.tif", "mask": mask("a.u1", 20, 12)}]);
    let kind = |srcs: &Value, extra: Value| {
        effective_terrain::compute(&request(srcs.clone(), extra), &dir)
            .err()
            .map(|e| (e.kind(), format!("{e:?}")))
    };
    // Two sources on one lattice compose (see the composition test); a source
    // on another cell size or off the lattice cannot share one raster.
    assert!(kind(&two, json!({"basis": "stored_map"})).is_none());
    let coarse = grid(1000.0, 2000.0, 20.0, 10, 6);
    write_source(&dir, "c.tif", coarse, plane(&coarse));
    write_mask(&dir, "c.u1", 10, 6, |_, _| true);
    let shifted = grid(1005.0, 2000.0, 10.0, 20, 12);
    write_source(&dir, "d.tif", shifted, plane(&shifted));
    for other in ["c", "d"] {
        let (w, h) = if other == "c" { (10, 6) } else { (20, 12) };
        let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 20, 12)},
                          {"path": format!("{other}.tif"), "mask": mask(if other == "c" {"c.u1"} else {"a.u1"}, w, h)}]);
        let (k, msg) = kind(&srcs, json!({"basis": "stored_map"})).unwrap();
        assert_eq!(k, "unsupported", "{other}");
        assert!(msg.contains("its own grid"), "{other}: {msg}");
    }
    let (k, _) = kind(
        &one,
        json!({"basis": "stored_map", "grid": {"origin_x": 1000.0, "origin_y": 2000.0,
               "cell_size": 10.0, "width": 20, "height": 12}}),
    )
    .unwrap();
    assert_eq!(k, "unsupported");
    let (k, _) = kind(
        &one,
        json!({"basis": "stored_map", "extent": [1000.0, 1880.0, 1200.0, 2000.0]}),
    )
    .unwrap();
    assert_eq!(k, "unsupported");
    let (k, _) = kind(&one, json!({"basis": "renderer"})).unwrap();
    assert_eq!(k, "invalid");
    // Two sources stay valid on the export basis, named or by default.
    assert!(kind(&two, json!({"basis": "export"})).is_none());
}

#[test]
fn method_record_advertises_the_bases() {
    let r = effective_terrain::method_record();
    assert_eq!(r["bases"], json!(["export", "stored_map"]));
    assert_eq!(r["default_basis"], "export");
    assert_eq!(r["stored_map"]["rule_id"], "rasmapper-stored-map-terrain/1");
    assert_eq!(
        r["stored_map"]["multi_source"]["composition_rule_id"],
        "rasmapper-stored-map-composition/2"
    );
}

#[test]
fn method_record_advertises_the_supported_forms() {
    let r = effective_terrain::method_record();
    let f = &r["supported_forms"];
    assert_eq!(f["schema"], "rasmapper-effective-terrain-forms/1");
    for id in [
        "terrain_sampled_boundary",
        "default_ground_line_profile",
        "repeated_ground_line_vertices",
    ] {
        assert_eq!(f["forms"][id]["kind"], "modification", "{id}");
        assert_eq!(f["forms"][id]["hecras_rules"], json!(["7.0.1"]), "{id}");
    }
    assert_eq!(
        f["forms"]["pinned_nad83_realization_source"]["kind"],
        "source"
    );
    // `ras2fim-batch method` serves the same record.
    let registry = ras_commander_fast_map::engine_method_record();
    assert_eq!(registry["effective_terrain"]["supported_forms"], *f);
}

/// The composition rule, written independently: priority order, a lower
/// source hidden under a higher source's 8-connected interior, and on a
/// higher source's edge ring unless interior itself. Clamp neighborhood
/// coordinates at the union grid's exterior bounds.
fn compose_reference(
    sources: &[(usize, usize, usize, usize, &[f32])],
    w: usize,
    h: usize,
) -> Vec<f32> {
    let valid_at = |s: &(usize, usize, usize, usize, &[f32]), r: isize, c: isize| {
        let (c0, r0, sw, sh, v) = *s;
        let (lr, lc) = (r - r0 as isize, c - c0 as isize);
        lr >= 0
            && lc >= 0
            && (lr as usize) < sh
            && (lc as usize) < sw
            && v[lr as usize * sw + lc as usize] != NODATA
    };
    let interior = |s: &(usize, usize, usize, usize, &[f32]), r: isize, c: isize| {
        (-1..=1).all(|dr| {
            let row = (r + dr).clamp(0, h as isize - 1);
            (-1..=1).all(|dc| valid_at(s, row, (c + dc).clamp(0, w as isize - 1)))
        })
    };
    let mut out = vec![NODATA; w * h];
    for (k, s) in sources.iter().enumerate() {
        for r in 0..h as isize {
            for c in 0..w as isize {
                if !valid_at(s, r, c) {
                    continue;
                }
                let higher = &sources[..k];
                if higher.iter().any(|t| interior(t, r, c)) {
                    continue;
                }
                if higher.iter().any(|t| valid_at(t, r, c)) && !interior(s, r, c) {
                    continue;
                }
                let (c0, r0, sw, _, v) = *s;
                out[r as usize * w + c as usize] = v[(r as usize - r0) * sw + c as usize - c0];
            }
        }
    }
    out
}

/// Several sources on one lattice compose as RAS Mapper's stored maps do;
/// one source keeps the single-source path; modifications apply on top.
#[test]
fn stored_map_basis_composes_aligned_sources() {
    let dir = scratch();
    // A: columns 0..15 with a nodata hole; B: columns 15..30, adjacent to A;
    // C: columns 5..25 under the A/B seam and the hole. 300 rows span two
    // block rows.
    let (h, cell) = (300, 10.0);
    let make = |c0: usize, w: usize, offset: f32, hole: bool| {
        let g = grid(1000.0 + c0 as f64 * cell, 5000.0, cell, w, h);
        let mut v: Vec<f32> = plane(&g).into_iter().map(|x| x + offset + 0.003).collect();
        if hole {
            for r in 100..110 {
                for c in 8..12 {
                    v[r * w + c] = NODATA;
                }
            }
        }
        (g, v)
    };
    let (ga, va) = make(0, 15, 0.0, true);
    let (gb, vb) = make(15, 15, 0.25, false);
    let (gc, vc) = make(5, 20, 0.5, false);
    for (n, g, v) in [("a", ga, &va), ("b", gb, &vb), ("c", gc, &vc)] {
        write_source(&dir, &format!("{n}.tif"), g, v.clone());
        write_mask(&dir, &format!("{n}.u1"), g.width, h, |_, _| true);
    }
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 15, h)},
                      {"path": "b.tif", "mask": mask("b.u1", 15, h)},
                      {"path": "c.tif", "mask": mask("c.u1", 20, h)}]);
    let out =
        effective_terrain::compute(&request(srcs.clone(), json!({"basis": "stored_map"})), &dir)
            .unwrap();
    assert_eq!(out.grid, grid(1000.0, 5000.0, cell, 30, h));
    let want = compose_reference(
        &[(0, 0, 15, h, &va), (15, 0, 15, h, &vb), (5, 0, 20, h, &vc)],
        30,
        h,
    );
    for (i, (v, w)) in out.values.iter().zip(&want).enumerate() {
        assert_eq!(v.to_bits(), w.to_bits(), "pixel ({}, {})", i / 30, i % 30);
    }
    assert_eq!(
        out.report["composition"]["rule_id"],
        "rasmapper-stored-map-composition/2"
    );
    // The seam (A's last and B's first column) continues to the union's
    // exterior. C also shows through on the hole's ring.
    let at = |r: usize, c: usize| out.values[r * 30 + c];
    assert_eq!(at(50, 14), vc[50 * 20 + 9]);
    assert_eq!(at(50, 15), vc[50 * 20 + 10]);
    assert_eq!(at(0, 14), vc[9]);
    assert_eq!(at(h - 1, 15), vc[(h - 1) * 20 + 10]);
    assert_eq!(at(105, 9), vc[105 * 20 + 4]);
    assert_eq!(at(99, 8), vc[99 * 20 + 3]);
    assert_eq!(at(98, 8), va[98 * 15 + 8]);
    assert_eq!(at(50, 20), vb[50 * 15 + 5]);
    let sources = out.report["sources"].as_array().unwrap();
    assert_eq!(sources[0]["hidden_by_higher_priority"], 0);
    assert!(sources[2]["hidden_by_higher_priority"].as_u64().unwrap() > 0);
    let legacy = effective_terrain::compute(
        &request(
            srcs.clone(),
            json!({"basis": "stored_map", "hecras_version": "6.6"}),
        ),
        &dir,
    )
    .unwrap();
    assert_eq!(legacy.values[14], va[14]);
    assert_eq!(
        legacy.report["composition"]["rule_id"],
        "rasmapper-stored-map-composition/1"
    );
    // Modifications on the composed lattice, unrounded.
    let ring = json!([[
        [1100.0, 4500.0],
        [1200.0, 4500.0],
        [1200.0, 4600.0],
        [1100.0, 4600.0]
    ]]);
    let mods = json!({"schema": "ras-commander-effective-terrain-request/2", "basis": "stored_map", "modifications": 1,
        "modification_layers": [{"kind": "polygon", "name": "cut", "priority": 0,
            "features": [{"elevation_type": "SetValue", "elevation": 40.01, "rings": ring}]}]});
    let modified = effective_terrain::compute(&request(srcs, mods), &dir).unwrap();
    let mut changed = 0;
    for (i, (m, o)) in modified.values.iter().zip(&out.values).enumerate() {
        if m != o {
            assert_eq!(*m, 40.01_f32, "pixel {i}");
            changed += 1;
        }
    }
    assert!(changed > 0);
}

/// A source a whole number of rows below the others, and a NaN cell (invalid,
/// like nodata): the composition follows the reference on both axes.
#[test]
fn stored_map_basis_composes_a_vertically_offset_source() {
    let dir = scratch();
    let (cell, w) = (10.0, 12);
    let ga = grid(1000.0, 5000.0, cell, w, 280);
    let gb = grid(1000.0, 5000.0 - 260.0 * cell, cell, w, 40);
    let mut va: Vec<f32> = plane(&ga).into_iter().map(|x| x + 0.003).collect();
    va[100 * w + 5] = f32::NAN;
    let vb: Vec<f32> = plane(&gb).into_iter().map(|x| x + 0.253).collect();
    write_source(&dir, "a.tif", ga, va.clone());
    write_source(&dir, "b.tif", gb, vb.clone());
    write_mask(&dir, "a.u1", w, 280, |_, _| true);
    write_mask(&dir, "b.u1", w, 40, |_, _| true);
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", w, 280)},
                      {"path": "b.tif", "mask": mask("b.u1", w, 40)}]);
    let out =
        effective_terrain::compute(&request(srcs, json!({"basis": "stored_map"})), &dir).unwrap();
    assert_eq!(out.grid, grid(1000.0, 5000.0, cell, w, 300));
    assert_eq!(out.report["sources"][1]["lattice_offset"], json!([0, 260]));
    let mut a_ref = va.clone();
    for v in a_ref.iter_mut() {
        if v.is_nan() {
            *v = NODATA;
        }
    }
    let want = compose_reference(&[(0, 0, w, 280, &a_ref), (0, 260, w, 40, &vb)], w, 300);
    for (i, (v, x)) in out.values.iter().zip(&want).enumerate() {
        assert_eq!(v.to_bits(), x.to_bits(), "pixel ({}, {})", i / w, i % w);
    }
    // B shows on A's last row (an edge ring cell, B interior there) and below A.
    assert_eq!(out.values[279 * w + 5], vb[19 * w + 5]);
    assert_eq!(out.values[290 * w + 5], vb[30 * w + 5]);
    assert_eq!(out.values[278 * w + 5], va[278 * w + 5]);
    assert_eq!(out.values[100 * w + 5], NODATA);
}

/// Several sources reserve one block cache each.
#[test]
fn stored_map_composition_reserves_every_source_cache() {
    let dir = scratch();
    let g = grid(1000.0, 5000.0, 10.0, 64, 64);
    for n in ["a", "b", "c"] {
        write_source(&dir, &format!("{n}.tif"), g, plane(&g));
        write_mask(&dir, &format!("{n}.u1"), 64, 64, |_, _| true);
    }
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 64, 64)},
                      {"path": "b.tif", "mask": mask("b.u1", 64, 64)},
                      {"path": "c.tif", "mask": mask("c.u1", 64, 64)}]);
    // Each cache gets the 1 MiB floor; output and composition flags are small.
    let fits = (3u64 << 20) + 64 * 64 * 4 + 2 * 64 * 64 + 1;
    let ok = effective_terrain::compute(
        &request(
            srcs.clone(),
            json!({"basis": "stored_map", "max_working_bytes": fits}),
        ),
        &dir,
    );
    assert!(ok.is_ok(), "{:?}", ok.err());
    let short = effective_terrain::compute(
        &request(
            srcs,
            json!({"basis": "stored_map", "max_working_bytes": (2u64 << 20) + 64 * 64 * 8}),
        ),
        &dir,
    );
    assert_eq!(short.err().unwrap().kind(), "budget");
}

/// The stored-map basis plans no export TIN, so a budget the export TIN
/// would refuse still admits it.
#[test]
fn stored_map_basis_needs_no_export_tin_budget() {
    let dir = scratch();
    let g = grid(0.0, 100.0, 10.0, 10, 10);
    write_source(&dir, "a.tif", g, plane(&g));
    write_mask(&dir, "a.u1", 10, 10, |_, _| true);
    let srcs = json!([{"path": "a.tif", "mask": mask("a.u1", 10, 10)}]);
    // The output (400 bytes) plus the source cache's 1 MiB floor: enough for
    // the stored-map basis, short of one export-TIN tile share.
    let tight = json!({"max_working_bytes": (1u64 << 20) + 400});
    let export = effective_terrain::compute(&request(srcs.clone(), tight.clone()), &dir);
    assert_eq!(export.err().unwrap().kind(), "budget");
    let mut extra = tight;
    extra["basis"] = "stored_map".into();
    let out = effective_terrain::compute(&request(srcs.clone(), extra), &dir).unwrap();
    assert_eq!(out.report["valid_pixels"], 100);
    // Below the floor the source cache alone could exceed the budget: refused.
    let small = json!({"max_working_bytes": 4096, "basis": "stored_map"});
    let refused = effective_terrain::compute(&request(srcs, small), &dir);
    assert_eq!(refused.err().unwrap().kind(), "budget");
}
