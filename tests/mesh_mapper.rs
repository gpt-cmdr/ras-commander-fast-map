//! Resident in-memory mapping (`mesh_mapper::MeshMapper`) renders the same
//! bits as the file-staged sloping run, accumulates exceedance in memory,
//! and encodes final-format GeoTIFF bytes identical to the file writer.
//! Fixture: a jittered quad grid over analytic terrain, staged exactly like
//! `staged_cells.rs` (complete mesh, AOI-masked owners).
use ras_commander_fast_map::{
    final_tiff,
    mesh_mapper::{MeshMapper, Product},
    native_output::FinalFormat,
    sloping_session::{self, Request},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const NX: usize = 6;
const NY: usize = 5;
const SIZE: f64 = 4.0;

fn v(i: usize, j: usize) -> usize {
    j * (NX + 1) + i
}
fn c(i: usize, j: usize) -> usize {
    j * NX + i
}
fn terrain_at(x: f64, y: f64) -> f32 {
    (0.1 * x + 0.05 * y + 0.4 * (x * 0.31).sin() * (y * 0.23).cos()) as f32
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

struct Model {
    fixture: Fixture,
    profiles: Vec<Vec<f32>>,
    request: Value,
}

#[allow(clippy::needless_range_loop)]
fn model() -> Model {
    let dir = std::env::temp_dir().join(format!(
        "fast-map-mesh-mapper-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    use ras_commander_fast_map::effective_terrain::{self, Effective, Grid};
    let (width, height) = (NX * SIZE as usize, NY * SIZE as usize);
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
    // Quad mesh with jittered interior vertices, ghost cells on the perimeter.
    let mut vertices = Vec::new();
    for j in 0..=NY {
        for i in 0..=NX {
            let interior = i > 0 && i < NX && j > 0 && j < NY;
            let (dx, dy) = if interior && i >= 3 {
                (
                    0.3 * (i as f64 * 1.7 + j as f64 * 0.9).sin(),
                    0.25 * (i as f64 * 0.6 - j as f64 * 1.3).cos(),
                )
            } else {
                (0.0, 0.0)
            };
            vertices.push([i as f64 * SIZE + dx, j as f64 * SIZE + dy]);
        }
    }
    let mut centers: Vec<[f64; 2]> = (0..NY)
        .flat_map(|j| (0..NX).map(move |i| (i, j)))
        .map(|(i, j)| {
            let p = [v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j + 1)].map(|k| vertices[k]);
            [
                p.iter().map(|q| q[0]).sum::<f64>() / 4.0,
                p.iter().map(|q| q[1]).sum::<f64>() / 4.0,
            ]
        })
        .collect();
    let mut cell_faces = vec![Vec::new(); NX * NY];
    let mut face_cells: Vec<[usize; 2]> = Vec::new();
    let mut face_vertices: Vec<[usize; 2]> = Vec::new();
    let mut face_points: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut horizontal = vec![vec![0; NX]; NY + 1];
    let mut vertical = vec![vec![0; NY]; NX + 1];
    let mut add = |cells: [Option<usize>; 2], ends: [usize; 2], interior: Vec<[f64; 2]>| {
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
        face_points.push(interior);
        id
    };
    for j in 0..=NY {
        for i in 0..NX {
            let (p, q) = (v(i, j), v(i + 1, j));
            horizontal[j][i] = if j == 0 {
                add([Some(c(i, 0)), None], [p, q], vec![])
            } else if j == NY {
                add([Some(c(i, NY - 1)), None], [q, p], vec![])
            } else {
                add([Some(c(i, j)), Some(c(i, j - 1))], [p, q], vec![])
            };
        }
    }
    for i in 0..=NX {
        for j in 0..NY {
            let (p, q) = (v(i, j), v(i, j + 1));
            vertical[i][j] = if i == 0 {
                add([Some(c(0, j)), None], [q, p], vec![])
            } else if i == NX {
                add([Some(c(NX - 1, j)), None], [p, q], vec![])
            } else {
                add([Some(c(i - 1, j)), Some(c(i, j))], [p, q], vec![])
            };
        }
    }
    drop(add);
    for j in 0..NY {
        for i in 0..NX {
            cell_faces[c(i, j)] = vec![
                horizontal[j][i],
                vertical[i + 1][j],
                horizontal[j + 1][i],
                vertical[i][j],
            ];
        }
    }
    let mut vertex_faces = Vec::new();
    for j in 0..=NY {
        for i in 0..=NX {
            let mut ring = Vec::new();
            if i < NX {
                ring.push(horizontal[j][i]);
            }
            if j < NY {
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
    let physical = NX * NY;
    let minima: Vec<f32> = (0..physical)
        .map(|k| terrain_at(centers[k][0], centers[k][1]) - 0.6)
        .collect();
    let face_minima: Vec<f32> = face_cells
        .iter()
        .map(|&[a, _]| minima[a.min(physical - 1)] + 0.15 * (a as f32 * 0.37).sin())
        .collect();
    let (cell_info, cell_faces_t) = csr(&cell_faces);
    let (vertex_info, vertex_faces_t) = csr(&vertex_faces);
    let mut face_info = Vec::new();
    let mut interior = Vec::new();
    for points in &face_points {
        face_info.push([interior.len() as i32, points.len() as i32]);
        interior.extend(points.iter().copied());
    }
    let arrays = json!({
        "centers":{"path":write(&dir,"centers.bin",le_pairs_f64(&centers)),"rows":centers.len()},
        "cell_info":{"path":write(&dir,"cell_info.bin",le_pairs_i32(&cell_info)),"rows":cell_info.len()},
        "cell_faces":{"path":write(&dir,"cell_faces.bin",le_pairs_i32(&cell_faces_t)),"rows":cell_faces_t.len()},
        "cell_minimum":{"path":write(&dir,"cell_minimum.bin",le_f32(&minima)),"rows":minima.len()},
        "face_vertices":{"path":write(&dir,"face_vertices.bin",le_pairs_i32(&face_vertices.iter().map(|e| [e[0] as i32,e[1] as i32]).collect::<Vec<_>>())),"rows":face_vertices.len()},
        "face_cells":{"path":write(&dir,"face_cells.bin",le_pairs_i32(&face_cells.iter().map(|e| [e[0] as i32,e[1] as i32]).collect::<Vec<_>>())),"rows":face_cells.len()},
        "face_info":{"path":write(&dir,"face_info.bin",le_pairs_i32(&face_info)),"rows":face_info.len()},
        "face_points":{"path":write(&dir,"face_points.bin",le_pairs_f64(&interior)),"rows":interior.len()},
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
    let owners: Vec<usize> = (1..NY - 1)
        .flat_map(|j| (1..NX - 1).map(move |i| c(i, j)))
        .collect();
    let mut geometry = Vec::new();
    for &k in &owners {
        let (i, j) = (k % NX, k / NX);
        let ring = [v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j + 1)].map(|q| vertices[q]);
        geometry.extend(framed_polygon(&ring));
    }
    write(&dir, "owners.wkb", geometry);
    write(
        &dir,
        "aoi.wkb",
        framed_polygon(&[[3.0, 3.0], [21.0, 4.0], [20.0, 17.0], [4.0, 16.0]]),
    );
    let profiles: Vec<Vec<f32>> = [(1.0_f32, 0.7_f32), (0.4, 1.3), (1.6, 0.2)]
        .iter()
        .map(|&(base, phase)| {
            let mut wse: Vec<f32> = (0..physical)
                .map(|k| {
                    let (i, j) = ((k % NX) as f32, (k / NX) as f32);
                    minima[k] + base + 1.1 * (phase * i).sin() + 0.6 * (0.5 * j + phase).cos()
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
    let request = json!({"schema":sloping_session::SCHEMA,
        "terrain":"terrain.tif","epsg":3857,"crs_identity":{"kind":"epsg"},
        "terrain_transform":[0.,1.,0.,(NY as f64)*SIZE,0.,-1.],
        "window":[0,0,NX*SIZE as usize,NY*SIZE as usize],"geometry_file":"owners.wkb",
        "aoi_file":"aoi.wkb","mesh_files":["mesh.json"],
        "owner_cells":owners.iter().map(|&c| [0,c]).collect::<Vec<_>>(),
        "profiles":(0..3).map(|p| json!({"id":format!("p{p}"),"values_files":[format!("full-{p}.bin")]})).collect::<Vec<_>>(),
        "threads":2,"max_working_bytes":512u64<<20});
    Model {
        fixture: Fixture(dir),
        profiles,
        request,
    }
}

fn bits(a: &[f32]) -> Vec<u32> {
    a.iter().map(|v| v.to_bits()).collect()
}
fn read_bin(path: &Path) -> Vec<f32> {
    fs::read(path)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

#[test]
fn resident_mapper_matches_file_outputs_bit_for_bit() {
    let m = model();
    let dir = &m.fixture.0;
    let req: Request = serde_json::from_value(m.request.clone()).unwrap();
    let report = sloping_session::run(&req, dir, &dir.join("file-run")).unwrap();
    assert_eq!(report["status"], "complete");

    let mut mapper = MeshMapper::prepare(req, dir).unwrap();
    assert_eq!(mapper.cell_counts(), None);
    for (p, values) in m.profiles.iter().enumerate() {
        let mapped = mapper.map_wse(&[values.as_slice()]).unwrap();
        assert_eq!(
            bits(&mapped.depth),
            bits(&read_bin(&dir.join(format!("file-run/p{p}/depth.bin"))))
        );
        assert_eq!(
            bits(&mapped.wse),
            bits(&read_bin(&dir.join(format!("file-run/p{p}/wse.bin"))))
        );
        assert_eq!((mapped.width, mapped.height), (NX * 4, NY * 4));
    }
    assert_eq!(mapper.cell_counts(), Some([m.profiles[0].len()].as_slice()));
    // Geometry and terrain were prepared once across every resident call.
    assert_eq!(mapper.preparation_counts(), (1, 1));

    let owned: Vec<Vec<&[f32]>> = m.profiles.iter().map(|v| vec![v.as_slice()]).collect();
    let storms: Vec<&[&[f32]]> = owned.iter().map(|v| v.as_slice()).collect();
    let batch = mapper.map_wse_batch(&storms).unwrap();
    for (p, mapped) in batch.iter().enumerate() {
        assert_eq!(
            bits(&mapped.depth),
            bits(&read_bin(&dir.join(format!("file-run/p{p}/depth.bin"))))
        );
        assert_eq!(
            bits(&mapped.wse),
            bits(&read_bin(&dir.join(format!("file-run/p{p}/wse.bin"))))
        );
    }
    assert_eq!(mapper.preparation_counts(), (1, 1));

    // Exceedance accumulated in memory matches an independent reduction of
    // the batch rasters, bit for bit.
    let threshold = 0.75_f32;
    let ex = mapper.exceedance(&storms, threshold).unwrap();
    assert_eq!(ex.storms, 3);
    for i in 0..ex.count.len() {
        let mut count = 0u32;
        let mut max_d = f32::NAN;
        let mut max_w = f32::NAN;
        for mapped in &batch {
            let (d, w) = (mapped.depth[i], mapped.wse[i]);
            if d.is_finite() && d > threshold {
                count += 1;
            }
            if d.is_finite() && (max_d.is_nan() || d > max_d) {
                max_d = d;
            }
            if w.is_finite() && (max_w.is_nan() || w > max_w) {
                max_w = w;
            }
        }
        assert_eq!(ex.count[i], count, "pixel {i}");
        assert_eq!(ex.probability[i].to_bits(), (count as f32 / 3.0).to_bits());
        assert_eq!(ex.max_depth[i].to_bits(), max_d.to_bits());
        assert_eq!(ex.max_wse[i].to_bits(), max_w.to_bits());
    }
}

#[test]
fn geotiff_bytes_match_the_final_file_writer() {
    let m = model();
    let dir = &m.fixture.0;
    let req: Request = serde_json::from_value(m.request.clone()).unwrap();
    let mut mapper = MeshMapper::prepare(req, dir).unwrap();
    let format: FinalFormat =
        serde_json::from_value(json!({"nodata":-9999.0,"block_size":16,"zlevel":6})).unwrap();
    let (summary, bytes) = mapper
        .geotiff_bytes(&[m.profiles[0].as_slice()], Product::Depth, &format)
        .unwrap();
    let mapped = mapper.map_wse(&[m.profiles[0].as_slice()]).unwrap();
    let layout =
        final_tiff::Layout::new(&format, mapped.width, mapped.height, mapped.geo_transform)
            .unwrap();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let path = dir.join("expected.tif");
    let expected = final_tiff::write(&path, &mapped.depth, &layout, 3857, &pool).unwrap();
    assert_eq!(summary.valid_pixels, expected.valid_pixels);
    assert_eq!(summary.file_bytes, expected.file_bytes);
    assert_eq!(bytes, fs::read(&path).unwrap());
    // The bytes are a readable TIFF holding the depth raster (nodata recoded).
    let got = dir.join("got.tif");
    fs::write(&got, &bytes).unwrap();
    let mut raster = terrio::LazyRaster::open_tiff(got.to_str().unwrap())
        .unwrap()
        .unwrap();
    let win = terrio::Window {
        x: 0,
        y: 0,
        width: raster.width(),
        height: raster.height(),
    };
    let ds = raster
        .read_window(
            win,
            &terrio::WindowOptions {
                bands: vec![1],
                overview: None,
            },
        )
        .unwrap();
    let terrio::raster::RasterData::F32(values) = ds.raster.data else {
        panic!("not Float32")
    };
    for (got, want) in values.iter().zip(&mapped.depth) {
        if want.is_nan() {
            assert_eq!(*got, -9999.0);
        } else {
            assert_eq!(got.to_bits(), want.to_bits());
        }
    }
}

#[test]
fn resident_mapper_refuses_bad_values_and_unsupported_requests() {
    let m = model();
    let dir = &m.fixture.0;
    let req: Request = serde_json::from_value(m.request.clone()).unwrap();
    let mut mapper = MeshMapper::prepare(req, dir).unwrap();
    let short = vec![1.0_f32; 3];
    assert_eq!(
        mapper.map_wse(&[short.as_slice()]).unwrap_err().kind(),
        "invalid"
    );
    let mut nan = m.profiles[0].clone();
    nan[0] = f32::NAN;
    assert_eq!(
        mapper.map_wse(&[nan.as_slice()]).unwrap_err().kind(),
        "invalid"
    );
    assert!(mapper.map_wse_batch(&[]).is_err());

    let mut velocity = m.request.clone();
    velocity["velocity_normals_files"] = json!(["normals.bin"]);
    let req: Request = serde_json::from_value(velocity).unwrap();
    assert_eq!(
        MeshMapper::prepare(req, dir).unwrap_err().kind(),
        "unsupported"
    );
}

fn mapper_with(m: &Model, changes: &[(&str, Value)]) -> Result<MeshMapper, String> {
    let mut request = m.request.clone();
    for (key, value) in changes {
        request[*key] = value.clone();
    }
    let req: Request = serde_json::from_value(request).unwrap();
    MeshMapper::prepare(req, &m.fixture.0).map_err(|e| e.kind().to_string())
}

#[test]
fn thread_count_is_checked_before_a_pool_starts() {
    let m = model();
    for threads in [0, 65, 1_000_000] {
        let refused = mapper_with(&m, &[("threads", json!(threads))]);
        assert_eq!(refused.unwrap_err(), "invalid", "{threads}");
    }
    assert!(mapper_with(&m, &[("threads", json!(64))]).is_ok());
}

#[test]
fn last_report_belongs_to_the_latest_call() {
    let m = model();
    let mut mapper = mapper_with(&m, &[]).unwrap();
    let good = m.profiles[0].as_slice();
    mapper.map_wse(&[good]).unwrap();
    assert_eq!(mapper.last_report().unwrap()["status"], "complete");

    let mut nan = m.profiles[0].clone();
    nan[0] = f32::NAN;
    assert!(mapper.map_wse(&[nan.as_slice()]).is_err());
    let aborted = mapper.last_report().expect("the aborted report is kept");
    assert_ne!(aborted["status"], "complete");
    assert!(!aborted["error"].is_null());

    mapper.map_wse(&[good]).unwrap();
    assert!(mapper.map_wse(&[&good[1..]]).is_err());
    assert!(mapper.last_report().is_none(), "refused before a report");
}

#[test]
fn retained_batch_rasters_count_towards_the_budget() {
    let m = model();
    let good = m.profiles[0].as_slice();
    let mut mapper = mapper_with(&m, &[]).unwrap();
    mapper.map_wse(&[good]).unwrap();
    let planned = mapper.last_report().unwrap()["planned_bytes"]
        .as_u64()
        .unwrap();
    let pair = (NX * NY * (SIZE * SIZE) as usize * 8) as u64;

    // Room for the work and one raster pair, but not for a batch of them.
    let budget = ("max_working_bytes", json!(planned + pair));
    let mut mapper = mapper_with(&m, &[budget]).unwrap();
    mapper.map_wse(&[good]).unwrap();
    let storm: &[&[f32]] = &[good];
    let refused = mapper.map_wse_batch(&[storm; 3]).unwrap_err();
    assert_eq!(refused.kind(), "budget");
    // More rasters than the whole budget are refused without rendering.
    let storms = vec![storm; ((planned + pair) / pair) as usize + 1];
    assert_eq!(mapper.map_wse_batch(&storms).unwrap_err().kind(), "budget");
    assert!(mapper.last_report().is_none());
}

#[test]
fn geotiff_writers_are_admitted_before_they_allocate() {
    let m = model();
    let good = m.profiles[0].as_slice();
    // A small window inside a grid whose overview state alone takes gigabytes.
    let huge: FinalFormat = serde_json::from_value(json!({
        "nodata": -9999.0, "block_size": 256, "zlevel": 6,
        "overview_factors": [2], "overview_resampling": "area_matched",
        "full_grid": {"width": 100_000, "height": 100_000, "row_offset": 0,
            "col_offset": 0, "transform": [0., 1., 0., NY as f64 * SIZE, 0., -1.]}}))
    .unwrap();
    let mut mapper = mapper_with(&m, &[]).unwrap();
    let refused = mapper.geotiff_bytes(&[good], Product::Depth, &huge);
    assert_eq!(refused.unwrap_err().kind(), "budget");
    assert_eq!(
        mapper.preparation_counts(),
        (0, 0),
        "refused before mapping"
    );

    let rasters = mapper.map_wse(&[good]).unwrap();
    let path = m.fixture.0.join("huge.tif");
    let refused = mapper.write_geotiff(&rasters, Product::Depth, &huge, &path);
    assert_eq!(refused.unwrap_err().kind(), "budget");
    assert!(!path.exists());
}

#[test]
fn encoded_bytes_never_outgrow_their_limit() {
    let format: FinalFormat =
        serde_json::from_value(json!({"nodata":-9999.0,"block_size":16,"zlevel":6})).unwrap();
    let values: Vec<f32> = (0..64 * 64).map(|i| (i as f32 * 0.37).sin()).collect();
    let layout = final_tiff::Layout::new(&format, 64, 64, [0., 1., 0., 64., 0., -1.]).unwrap();
    let crs = ras_commander_fast_map::crs::OutputCrs::Epsg(3857);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let encode = |limit| final_tiff::write_crs_to_bytes(&values, &layout, &crs, &pool, limit);
    let (_, bytes) = encode(u64::MAX).unwrap();
    let exact = bytes.len() as u64;
    let (_, again) = encode(exact).unwrap();
    assert_eq!(again, bytes);
    assert!(again.capacity() <= bytes.len());
    assert_eq!(encode(exact - 1).unwrap_err().kind(), "budget");
    assert_eq!(encode(0).unwrap_err().kind(), "budget");
}
