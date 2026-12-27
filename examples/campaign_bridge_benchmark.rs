//! Campaign mapping latency: file-staged sloping runs vs the resident
//! in-memory `MeshMapper`, over one synthetic quad mesh and DEM.
//!
//! ```text
//! cargo run --release --example campaign_bridge_benchmark
//! FAST_MAP_BENCH_NX=200 FAST_MAP_BENCH_NY=150 FAST_MAP_BENCH_STORMS=16 \
//!   cargo run --release --example campaign_bridge_benchmark
//! ```
//!
//! Paths measured, same request/values throughout:
//! A. one cold `sloping_session::run` per storm (write values file, run,
//!    read `depth.bin` back) — today's per-storm file round trip;
//! B. one `run_with_session` batch over staged values files — today's
//!    best file path;
//! C. `MeshMapper::map_wse_batch` over borrowed slices, plus an
//!    in-memory `exceedance` accumulation (no per-storm rasters kept).
//! C's rasters are asserted bit-identical to B's files before timing is
//! reported. Output is one JSON object.
use ras_commander_fast_map::{
    mesh_mapper::MeshMapper,
    sloping_session::{self, PreparedSession, Request},
};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Instant};

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn write(dir: &Path, name: &str, bytes: Vec<u8>) -> String {
    fs::write(dir.join(name), bytes).unwrap();
    name.to_string()
}
fn le_f32(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn le_pairs_f64(values: &[[f64; 2]]) -> Vec<u8> {
    values
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}
fn le_pairs_i32(values: &[[i32; 2]]) -> Vec<u8> {
    values
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}
fn csr(rows: &[Vec<usize>]) -> (Vec<[i32; 2]>, Vec<[i32; 2]>) {
    let mut info = Vec::new();
    let mut values = Vec::new();
    for row in rows {
        info.push([values.len() as i32, row.len() as i32]);
        values.extend(row.iter().map(|&f| [f as i32, -1]));
    }
    (info, values)
}
fn framed_polygon(ring: &[[f64; 2]]) -> Vec<u8> {
    let mut wkb = vec![1];
    for i in [3u32, 1, ring.len() as u32 + 1] {
        wkb.extend(i.to_le_bytes());
    }
    for point in ring.iter().chain(std::iter::once(&ring[0])) {
        for v in point {
            wkb.extend(v.to_le_bytes());
        }
    }
    let mut bytes = (wkb.len() as u32).to_le_bytes().to_vec();
    bytes.extend(wkb);
    bytes
}
fn terrain_at(x: f64, y: f64) -> f32 {
    (0.02 * x + 0.01 * y + 0.4 * (x * 0.031).sin() * (y * 0.023).cos()) as f32
}

#[allow(clippy::needless_range_loop)]
fn main() {
    let nx = env_usize("FAST_MAP_BENCH_NX", 200);
    let ny = env_usize("FAST_MAP_BENCH_NY", 150);
    let storms = env_usize("FAST_MAP_BENCH_STORMS", 16);
    let size = 4.0_f64;
    let dir = std::env::temp_dir().join(format!("fast-map-campaign-bench-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let v = |i: usize, j: usize| j * (nx + 1) + i;
    let c = |i: usize, j: usize| j * nx + i;

    use ras_commander_fast_map::effective_terrain::{self, Effective, Grid};
    let (width, height) = (nx * size as usize, ny * size as usize);
    effective_terrain::write_geotiff(
        &dir.join("terrain.tif"),
        Effective {
            grid: Grid {
                origin_x: 0.0,
                origin_y: height as f64,
                cell_size: 1.0,
                width,
                height,
            },
            values: (0..height)
                .flat_map(|r| (0..width).map(move |col| (r, col)))
                .map(|(r, col)| terrain_at(col as f64 + 0.5, height as f64 - r as f64 - 0.5))
                .collect(),
            report: Value::Null,
        },
        3857,
    )
    .unwrap();

    let mut vertices = Vec::new();
    for j in 0..=ny {
        for i in 0..=nx {
            let interior = i > 0 && i < nx && j > 0 && j < ny;
            let (dx, dy) = if interior && i >= nx / 2 {
                (
                    0.3 * (i as f64 * 0.17 + j as f64 * 0.09).sin(),
                    0.25 * (i as f64 * 0.06 - j as f64 * 0.13).cos(),
                )
            } else {
                (0.0, 0.0)
            };
            vertices.push([i as f64 * size + dx, j as f64 * size + dy]);
        }
    }
    let mut centers: Vec<[f64; 2]> = (0..ny)
        .flat_map(|j| (0..nx).map(move |i| (i, j)))
        .map(|(i, j)| {
            let p = [v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j + 1)].map(|k| vertices[k]);
            [
                p.iter().map(|q| q[0]).sum::<f64>() / 4.0,
                p.iter().map(|q| q[1]).sum::<f64>() / 4.0,
            ]
        })
        .collect();
    let mut cell_faces = vec![Vec::new(); nx * ny];
    let mut face_cells: Vec<[usize; 2]> = Vec::new();
    let mut face_vertices: Vec<[usize; 2]> = Vec::new();
    let mut horizontal = vec![vec![0; nx]; ny + 1];
    let mut vertical = vec![vec![0; ny]; nx + 1];
    let mut add = |cells: [Option<usize>; 2], ends: [usize; 2]| {
        let id = face_cells.len();
        let left = cells[0].unwrap();
        let right = cells[1].unwrap_or_else(|| {
            let m = [
                (vertices[ends[0]][0] + vertices[ends[1]][0]) * 0.5,
                (vertices[ends[0]][1] + vertices[ends[1]][1]) * 0.5,
            ];
            centers.push([2.0 * m[0] - centers[left][0], 2.0 * m[1] - centers[left][1]]);
            cell_faces.push(vec![id]);
            centers.len() - 1
        });
        face_cells.push([left, right]);
        face_vertices.push(ends);
        id
    };
    for j in 0..=ny {
        for i in 0..nx {
            let (p, q) = (v(i, j), v(i + 1, j));
            horizontal[j][i] = if j == 0 {
                add([Some(c(i, 0)), None], [p, q])
            } else if j == ny {
                add([Some(c(i, ny - 1)), None], [q, p])
            } else {
                add([Some(c(i, j)), Some(c(i, j - 1))], [p, q])
            };
        }
    }
    for i in 0..=nx {
        for j in 0..ny {
            let (p, q) = (v(i, j), v(i, j + 1));
            vertical[i][j] = if i == 0 {
                add([Some(c(0, j)), None], [q, p])
            } else if i == nx {
                add([Some(c(nx - 1, j)), None], [p, q])
            } else {
                add([Some(c(i - 1, j)), Some(c(i, j))], [p, q])
            };
        }
    }
    drop(add);
    for j in 0..ny {
        for i in 0..nx {
            cell_faces[c(i, j)] = vec![
                horizontal[j][i],
                vertical[i + 1][j],
                horizontal[j + 1][i],
                vertical[i][j],
            ];
        }
    }
    let mut vertex_faces = Vec::new();
    for j in 0..=ny {
        for i in 0..=nx {
            let mut ring = Vec::new();
            if i < nx {
                ring.push(horizontal[j][i]);
            }
            if j < ny {
                ring.push(vertical[i][j]);
            }
            if i > 0 {
                ring.push(horizontal[j][i - 1]);
            }
            if j > 0 {
                ring.push(vertical[i][j - 1]);
            }
            vertex_faces.push(ring);
        }
    }
    let physical = nx * ny;
    let minima: Vec<f32> = (0..physical)
        .map(|k| terrain_at(centers[k][0], centers[k][1]) - 0.6)
        .collect();
    let face_minima: Vec<f32> = face_cells
        .iter()
        .map(|&[a, _]| minima[a] + 0.15 * (a as f32 * 0.037).sin())
        .collect();
    let (cell_info, cell_faces_t) = csr(&cell_faces);
    let (vertex_info, vertex_faces_t) = csr(&vertex_faces);
    let face_info: Vec<[i32; 2]> = vec![[0, 0]; face_cells.len()];
    let arrays = json!({
        "centers":{"path":write(&dir,"centers.bin",le_pairs_f64(&centers)),"rows":centers.len()},
        "cell_info":{"path":write(&dir,"cell_info.bin",le_pairs_i32(&cell_info)),"rows":cell_info.len()},
        "cell_faces":{"path":write(&dir,"cell_faces.bin",le_pairs_i32(&cell_faces_t)),"rows":cell_faces_t.len()},
        "cell_minimum":{"path":write(&dir,"cell_minimum.bin",le_f32(&minima)),"rows":minima.len()},
        "face_vertices":{"path":write(&dir,"face_vertices.bin",le_pairs_i32(&face_vertices.iter().map(|e| [e[0] as i32,e[1] as i32]).collect::<Vec<_>>())),"rows":face_vertices.len()},
        "face_cells":{"path":write(&dir,"face_cells.bin",le_pairs_i32(&face_cells.iter().map(|e| [e[0] as i32,e[1] as i32]).collect::<Vec<_>>())),"rows":face_cells.len()},
        "face_info":{"path":write(&dir,"face_info.bin",le_pairs_i32(&face_info)),"rows":face_info.len()},
        "face_points":{"path":write(&dir,"face_points.bin",le_pairs_f64(&[])),"rows":0},
        "face_minimum":{"path":write(&dir,"face_minimum.bin",le_f32(&face_minima)),"rows":face_minima.len()},
        "vertices":{"path":write(&dir,"vertices.bin",le_pairs_f64(&vertices)),"rows":vertices.len()},
        "vertex_info":{"path":write(&dir,"vertex_info.bin",le_pairs_i32(&vertex_info)),"rows":vertex_info.len()},
        "vertex_faces":{"path":write(&dir,"vertex_faces.bin",le_pairs_i32(&vertex_faces_t)),"rows":vertex_faces_t.len()},
    });
    fs::write(
        dir.join("mesh.json"),
        json!({"schema":"ras-commander-sloping-mesh/1","arrays":arrays}).to_string(),
    )
    .unwrap();
    let owners: Vec<usize> = (0..physical).collect();
    let mut geometry = Vec::new();
    for &k in &owners {
        let (i, j) = (k % nx, k / nx);
        let ring = [v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j + 1)].map(|q| vertices[q]);
        geometry.extend(framed_polygon(&ring));
    }
    write(&dir, "owners.wkb", geometry);

    let profiles: Vec<Vec<f32>> = (0..storms)
        .map(|s| {
            let base = 0.6 + 0.11 * s as f32;
            let phase = 0.23 + 0.07 * s as f32;
            let mut wse: Vec<f32> = (0..physical)
                .map(|k| {
                    let (i, j) = ((k % nx) as f32, (k / nx) as f32);
                    minima[k]
                        + base
                        + 1.1 * (phase * i * 0.05).sin()
                        + 0.6 * (0.03 * j + phase).cos()
                })
                .collect();
            for g in physical..centers.len() {
                let face = cell_faces[g][0];
                wse.push(wse[face_cells[face][0]]);
            }
            wse
        })
        .collect();
    for (p, values) in profiles.iter().enumerate() {
        write(&dir, &format!("full-{p}.bin"), le_f32(values));
    }
    let request = |ids: &[usize]| -> Request {
        serde_json::from_value(json!({"schema":sloping_session::SCHEMA,
            "terrain":"terrain.tif","epsg":3857,"crs_identity":{"kind":"epsg"},
            "terrain_transform":[0.,1.,0.,(ny as f64)*size,0.,-1.],
            "window":[0,0,width,height],"geometry_file":"owners.wkb",
            "mesh_files":["mesh.json"],
            "owner_cells":owners.iter().map(|&c| [0,c]).collect::<Vec<_>>(),
            "profiles":ids.iter().map(|p| json!({"id":format!("p{p}"),"values_files":[format!("full-{p}.bin")]})).collect::<Vec<_>>(),
            "threads":8,"max_inflight_profiles":4,"max_working_bytes":8u64<<30}))
        .unwrap()
    };
    let all: Vec<usize> = (0..storms).collect();

    // B first (reference rasters), then C, verified, then A.
    let t = Instant::now();
    let mut session = PreparedSession::default();
    let report_b = sloping_session::run_with_session(
        &request(&all),
        &dir,
        &dir.join("batch"),
        Some(&mut session),
    )
    .unwrap();
    let b_seconds = t.elapsed().as_secs_f64();
    assert_eq!(report_b["status"], "complete");

    let owned: Vec<Vec<&[f32]>> = profiles.iter().map(|v| vec![v.as_slice()]).collect();
    let slices: Vec<&[&[f32]]> = owned.iter().map(|v| v.as_slice()).collect();
    let t = Instant::now();
    let mut mapper = MeshMapper::prepare(request(&all), &dir).unwrap();
    let c_batch = mapper.map_wse_batch(&slices).unwrap();
    let c_seconds = t.elapsed().as_secs_f64();
    for (p, mapped) in c_batch.iter().enumerate() {
        for (name, got) in [("depth", &mapped.depth), ("wse", &mapped.wse)] {
            let want = fs::read(dir.join(format!("batch/p{p}/{name}.bin"))).unwrap();
            assert_eq!(
                got.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                want.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b).to_bits())
                    .collect::<Vec<_>>(),
                "storm {p} {name}"
            );
        }
    }
    let t = Instant::now();
    let ex = mapper.exceedance(&slices, 0.75).unwrap();
    let c_exceedance_seconds = t.elapsed().as_secs_f64();
    let (terrain_prep, geometry_prep) = mapper.preparation_counts();

    let t = Instant::now();
    let mut a_readback = 0_usize;
    for p in &all {
        let out = dir.join(format!("cold-{p}"));
        let report = sloping_session::run(&request(&[*p]), &dir, &out).unwrap();
        assert_eq!(report["status"], "complete");
        a_readback += fs::read(out.join(format!("p{p}/depth.bin"))).unwrap().len();
    }
    let a_seconds = t.elapsed().as_secs_f64();

    println!(
        "{}",
        json!({
            "fixture": format!("synthetic quad grid {nx}x{ny} cells ({physical} physical, {} stored), terrain {width}x{height}px, cell size {size}",
                centers.len()),
            "storms": storms,
            "threads": 8,
            "a_file_cold_per_storm_seconds": a_seconds,
            "b_file_session_batch_seconds": b_seconds,
            "c_resident_batch_seconds": c_seconds,
            "c_resident_exceedance_seconds": c_exceedance_seconds,
            "c_preparation_counts": {"terrain": terrain_prep, "geometry": geometry_prep},
            "bit_identical_to_file_batch": true,
            "a_depth_readback_bytes": a_readback,
            "exceedance_wet_pixels_gt_0.75_any": ex.count.iter().filter(|&&c| c > 0).count(),
        })
    );
    let _ = fs::remove_dir_all(&dir);
}
