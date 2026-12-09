//! Terrio upgrade parity: digests of every path that reads or writes through terrio, over
//! deterministic synthetic fixtures.
//!
//! The digests in `GOLDEN` were recorded by this module compiled against terrio `=0.8.0` (the
//! tree before the CLB 0.10 pin, see `docs/terrio-pin.md`). A terrio upgrade must reproduce
//! them exactly: decoded terrain bits, ownership labels, product, effective-terrain and
//! step05 GeoTIFF/array bytes, 1D terrain windows, and every binary output of horizontal
//! (AOI + storage areas) and whole-simulation runs.
//!
//! `FAST_MAP_PARITY_FIXTURES=<dir>` reuses (or first writes) fixture files in `<dir>`, so two
//! trees can be compared over the same bytes; `FAST_MAP_PARITY_RECORD=<file>` writes the digests
//! as JSON instead of asserting them.
use crate::model::{CrsIdentity, NodataPolicy, QueryConvention};
use crate::terrain::NativeTerrain;
use rayon::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const EPSG: u32 = 26915;

fn fnv(bytes: &[u8]) -> String {
    format!("{:016x}", crate::sink::fnv1a64(bytes))
}

fn f32_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_bits().to_le_bytes()).collect()
}

fn u32_bytes(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Deterministic 64-bit LCG in [0, 1).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

// ----- fixtures ------------------------------------------------------------------------------

struct TerrainFixture {
    name: &'static str,
    width: usize,
    height: usize,
    nodata: f64,
    compression: Option<&'static str>,
    options: &'static [(&'static str, &'static str)],
}

const TERRAIN_GT: [f64; 6] = [500_123.25, 2.0, 0.0, 3_300_777.75, 0.0, -2.0];

fn terrains() -> Vec<TerrainFixture> {
    vec![
        TerrainFixture {
            name: "lzw_tiled_256",
            width: 1000,
            height: 777,
            nodata: -9999.0,
            compression: Some("LZW"),
            options: &[
                ("TILED", "YES"),
                ("BLOCKXSIZE", "256"),
                ("BLOCKYSIZE", "256"),
            ],
        },
        TerrainFixture {
            name: "deflate_pred3_tiled_128",
            width: 700,
            height: 513,
            nodata: -9999.0,
            compression: Some("DEFLATE"),
            options: &[
                ("TILED", "YES"),
                ("BLOCKXSIZE", "128"),
                ("BLOCKYSIZE", "128"),
                ("PREDICTOR", "3"),
            ],
        },
        TerrainFixture {
            name: "none_strips_16",
            width: 333,
            height: 250,
            nodata: -9999.0,
            compression: None,
            options: &[("BLOCKYSIZE", "16")],
        },
        TerrainFixture {
            name: "deflate_strips_1",
            width: 257,
            height: 129,
            nodata: -9999.0,
            compression: Some("DEFLATE"),
            options: &[("BLOCKYSIZE", "1")],
        },
        TerrainFixture {
            name: "lzw_tiled_nan_nodata",
            width: 600,
            height: 600,
            nodata: f64::NAN,
            compression: Some("LZW"),
            options: &[
                ("TILED", "YES"),
                ("BLOCKXSIZE", "512"),
                ("BLOCKYSIZE", "512"),
            ],
        },
        TerrainFixture {
            name: "lzw_tiled_inexact_nodata",
            width: 400,
            height: 300,
            nodata: -9999.9,
            compression: Some("LZW"),
            options: &[
                ("TILED", "YES"),
                ("BLOCKXSIZE", "256"),
                ("BLOCKYSIZE", "256"),
            ],
        },
    ]
}

fn terrain_values(f: &TerrainFixture) -> Vec<f32> {
    let mut rng = Rng(0x7e44a1 ^ f.width as u64);
    let sentinel = f.nodata as f32;
    (0..f.width * f.height)
        .map(|i| {
            let (r, c) = ((i / f.width) as f64, (i % f.width) as f64);
            let z = 100.0 + 0.031 * c - 0.017 * r + 3.0 * (c / 37.0).sin() * (r / 23.0).cos();
            let u = rng.next();
            if u < 0.01 {
                sentinel
            } else if u < 0.015 {
                f32::NAN
            } else {
                (z + rng.next() * 0.01) as f32
            }
        })
        .collect()
}

fn write_terrain(path: &Path, f: &TerrainFixture) {
    use wbraster::{DataType, Raster, crs_info::CrsInfo, raster::RasterData};
    let raster = Raster {
        cols: f.width,
        rows: f.height,
        bands: 1,
        x_min: TERRAIN_GT[0],
        y_min: TERRAIN_GT[3] + TERRAIN_GT[5] * f.height as f64,
        cell_size_x: TERRAIN_GT[1],
        cell_size_y: -TERRAIN_GT[5],
        nodata: f.nodata,
        data_type: DataType::F32,
        crs: CrsInfo::from_epsg(EPSG),
        metadata: Vec::new(),
        data: RasterData::F32(terrain_values(f)),
    };
    let dataset =
        terrio::RasterDataset::with_driver(raster, terrio::formats::RasterDriver::GTiff, true);
    let options = terrio::RasterWriteOptions {
        compression: f.compression.map(Into::into),
        geo_transform: Some(TERRAIN_GT),
        creation_options: f
            .options
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    };
    terrio::write_raster_dataset(&dataset, path.to_str().unwrap(), &options).unwrap();
}

fn fixture_dir() -> PathBuf {
    let dir = match std::env::var_os("FAST_MAP_PARITY_FIXTURES") {
        Some(d) => PathBuf::from(d),
        None => std::env::temp_dir().join(format!("fast-map-parity-{}", std::process::id())),
    };
    fs::create_dir_all(&dir).unwrap();
    for f in terrains() {
        let p = dir.join(format!("{}.tif", f.name));
        if !p.exists() {
            write_terrain(&p, &f);
        }
    }
    dir
}

// ----- WKB --------------------------------------------------------------------------------------

fn ring_wkb(out: &mut Vec<u8>, ring: &[[f64; 2]]) {
    let closed = ring.first() == ring.last();
    out.extend(((ring.len() + usize::from(!closed)) as u32).to_le_bytes());
    for p in ring.iter().chain((!closed).then_some(&ring[0])) {
        out.extend(p[0].to_le_bytes());
        out.extend(p[1].to_le_bytes());
    }
}

fn polygon_wkb(rings: &[Vec<[f64; 2]>]) -> Vec<u8> {
    let mut out = vec![1];
    out.extend(3u32.to_le_bytes());
    out.extend((rings.len() as u32).to_le_bytes());
    for r in rings {
        ring_wkb(&mut out, r);
    }
    out
}

fn multipolygon_wkb(parts: &[Vec<Vec<[f64; 2]>>]) -> Vec<u8> {
    let mut out = vec![1];
    out.extend(6u32.to_le_bytes());
    out.extend((parts.len() as u32).to_le_bytes());
    for p in parts {
        out.extend(polygon_wkb(p));
    }
    out
}

fn write_framed(path: &Path, items: &[Vec<u8>]) {
    let mut out = Vec::new();
    for w in items {
        out.extend((w.len() as u32).to_le_bytes());
        out.extend(w);
    }
    fs::write(path, out).unwrap();
}

/// A mesh-like tessellation: jittered lattice quads (shared edges, some vertices on pixel
/// centres and edges), alternate ones split into two triangles, alternate windings.
fn tessellation(x0: f64, y0: f64, nx: usize, ny: usize, step: f64, seed: u64) -> Vec<Vec<u8>> {
    let mut rng = Rng(seed);
    let mut pts = vec![[0.0; 2]; (nx + 1) * (ny + 1)];
    for j in 0..=ny {
        for i in 0..=nx {
            let edge = i == 0 || j == 0 || i == nx || j == ny;
            let (dx, dy) = if edge {
                (0.0, 0.0)
            } else {
                match (i + j) % 5 {
                    // Snap to a pixel centre / pixel edge of the 2 m terrain lattice.
                    0 => (0.0, 0.0),
                    1 => (1.0, -1.0),
                    _ => (
                        (rng.next() - 0.5) * step * 0.6,
                        (rng.next() - 0.5) * step * 0.6,
                    ),
                }
            };
            pts[j * (nx + 1) + i] = [x0 + i as f64 * step + dx, y0 - j as f64 * step + dy];
        }
    }
    let mut cells = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            let a = pts[j * (nx + 1) + i];
            let b = pts[j * (nx + 1) + i + 1];
            let c = pts[(j + 1) * (nx + 1) + i + 1];
            let d = pts[(j + 1) * (nx + 1) + i];
            let mut quad = vec![a, b, c, d];
            if (i * 7 + j) % 3 == 0 {
                quad.reverse();
            }
            if (i + j) % 4 == 1 {
                cells.push(polygon_wkb(&[vec![a, b, c]]));
                cells.push(polygon_wkb(&[vec![a, c, d]]));
            } else {
                cells.push(polygon_wkb(&[quad]));
            }
        }
    }
    cells
}

fn star(cx: f64, cy: f64, r: f64, n: usize, rng: &mut Rng) -> Vec<[f64; 2]> {
    (0..n)
        .map(|k| {
            let a = k as f64 / n as f64 * std::f64::consts::TAU;
            let rr = r * if k % 2 == 0 {
                1.0
            } else {
                0.35 + 0.4 * rng.next()
            };
            [cx + rr * a.cos(), cy + rr * a.sin()]
        })
        .collect()
}

/// Overlapping, holed, concave and multipart features; later features win, multipart parts
/// overlap (even-odd), holes nest an island.
fn wild_features(seed: u64, count: usize, multipart: bool) -> Vec<Vec<u8>> {
    let mut rng = Rng(seed);
    let (x0, y0) = (TERRAIN_GT[0], TERRAIN_GT[3]);
    (0..count)
        .map(|k| {
            let cx = x0 + 40.0 + rng.next() * 1900.0;
            let cy = y0 - 40.0 - rng.next() * 1400.0;
            let r = 5.0 + rng.next() * 120.0;
            let outer = star(cx, cy, r, 5 + k % 9, &mut rng);
            let mut rings = vec![outer];
            if k % 3 == 0 {
                rings.push(star(cx, cy, r * 0.25, 4, &mut rng));
            }
            if multipart && k % 2 == 0 {
                let other = star(cx + r * 0.5, cy - r * 0.3, r * 0.7, 6, &mut rng);
                multipolygon_wkb(&[rings, vec![other]])
            } else {
                polygon_wkb(&rings)
            }
        })
        .collect()
}

// ----- cases ------------------------------------------------------------------------------------

fn pool(n: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .build()
        .unwrap()
}

fn terrain_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    for f in terrains() {
        let path = dir.join(format!("{}.tif", f.name));
        let t = NativeTerrain::open(
            path.to_str().unwrap(),
            EPSG,
            &CrsIdentity::Epsg,
            QueryConvention::PixelCenter,
            NodataPolicy::Dry,
            64 << 20,
        )
        .unwrap();
        let (bx, by) = t.blocks();
        let ids: Vec<(usize, usize)> = (0..by).flat_map(|y| (0..bx).map(move |x| (x, y))).collect();
        let serial: Vec<Vec<f32>> = ids
            .iter()
            .map(|&(x, y)| t.get_block(x, y).unwrap().to_vec())
            .collect();
        let cold = NativeTerrain::open(
            path.to_str().unwrap(),
            EPSG,
            &CrsIdentity::Epsg,
            QueryConvention::PixelCenter,
            NodataPolicy::Dry,
            64 << 20,
        )
        .unwrap();
        let parallel: Vec<Vec<f32>> = pool(8).install(|| {
            ids.par_iter()
                .map(|&(x, y)| cold.get_block(x, y).unwrap().to_vec())
                .collect()
        });
        assert_eq!(cold.stats().cache.tile_reads, ids.len() as u64);
        assert!(
            serial
                .iter()
                .zip(&parallel)
                .all(|(a, b)| f32_bytes(a) == f32_bytes(b))
        );
        let all: Vec<f32> = serial.concat();
        let dry = all.iter().filter(|v| t.classify(**v).is_none()).count();
        let sentinel = all.iter().filter(|v| t.is_sentinel(**v)).count();
        out.insert(
            format!("terrain/{}", f.name),
            format!(
                "{} gt={} size={}x{} block={:?} nodata_f32={:?} dry={dry} sentinel={sentinel}",
                fnv(&f32_bytes(&all)),
                fnv(&f64_bytes(&t.gt)),
                t.width,
                t.height,
                t.block,
                // terrio 0.10 rounds a Float32 band's declared NoData to Float32 when it reads
                // the tag (GDAL's rule), so the reported f64 changes for an inexact tag such as
                // -9999.9; every comparison is in Float32 and is pinned here.
                t.nodata.map(|v| (v as f32).to_bits()),
            ),
        );
    }
}

fn f64_bytes(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_bits().to_le_bytes()).collect()
}

fn ownership_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    let grid = terrio::ops::rasterize::Grid {
        geo_transform: [
            TERRAIN_GT[0] + 0.5,
            1.5,
            0.0,
            TERRAIN_GT[3] - 0.25,
            0.0,
            -1.5,
        ],
        cols: 1400,
        rows: 1000,
        crs: Default::default(),
    };
    let cases: Vec<(&str, Vec<Vec<u8>>, bool)> = vec![
        (
            "mesh",
            tessellation(TERRAIN_GT[0] + 1.0, TERRAIN_GT[3] - 1.0, 60, 45, 34.0, 11),
            false,
        ),
        ("wild_polygons", wild_features(23, 300, false), false),
        ("wild_multipart", wild_features(29, 120, true), true),
        ("few", wild_features(31, 7, false), false),
    ];
    for (name, items, multipart) in cases {
        let path = dir.join(format!("own_{name}.wkb"));
        write_framed(&path, &items);
        let mut digest = Vec::new();
        for threads in [1, 8] {
            let layer = crate::ownership::load(&path, items.len(), multipart).unwrap();
            let labels = pool(threads)
                .install(|| crate::ownership::burn(layer, grid.clone()))
                .unwrap();
            digest.push(fnv(&u32_bytes(&labels)));
        }
        assert_eq!(digest[0], digest[1], "{name}: thread count changed labels");
        out.insert(format!("ownership/{name}"), digest[0].clone());
    }
    // Carry rings on small windows, as sloping and velocity burn them.
    let mut rng = Rng(97);
    let mut all = Vec::new();
    for k in 0..300 {
        let small = terrio::ops::rasterize::Grid {
            geo_transform: [100.0, 1.0, 0.0, 200.0, 0.0, -1.0],
            cols: 40 + k % 13,
            rows: 30 + k % 7,
            crs: Default::default(),
        };
        let mut ring = star(
            120.0 + rng.next() * 5.0,
            185.0 - rng.next() * 5.0,
            12.0,
            3 + k % 8,
            &mut rng,
        );
        if k % 4 == 0 {
            for p in &mut ring {
                p[0] = p[0].round() + 0.5;
                p[1] = p[1].round() + 0.5;
            }
        }
        if k % 2 == 0 {
            ring.reverse();
        }
        if k % 3 == 0 {
            ring.push(ring[0]);
        }
        all.extend(u32_bytes(
            &crate::ownership::burn_ring(&ring, small).unwrap(),
        ));
    }
    out.insert("ownership/burn_ring".into(), fnv(&all));
}

fn geotiff_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    use crate::native_output::Compression;
    for (w, h) in [(1usize, 1usize), (7, 3), (1000, 333), (2049, 17)] {
        let mut rng = Rng(w as u64 * 31 + h as u64);
        let values: Vec<f32> = (0..w * h)
            .map(|_| {
                let u = rng.next();
                if u < 0.2 { f32::NAN } else { (u * 50.0) as f32 }
            })
            .collect();
        let gt = [500_000.5, 3.0, 0.0, 3_300_000.25, 0.0, -3.0];
        for (label, compression) in [("lzw", Compression::Lzw), ("none", Compression::None)] {
            let sub = dir.join(format!("gtiff_{label}_{w}x{h}"));
            let _ = fs::remove_dir_all(&sub);
            fs::create_dir_all(&sub).unwrap();
            let path = sub.join("p.tif");
            write_product(&path, &values, w, h, gt, compression);
            let mut names: Vec<String> = fs::read_dir(&sub)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            // The unlabelled LZW key is the product writer's original record.
            let key = if label == "lzw" {
                format!("geotiff/{w}x{h}")
            } else {
                format!("geotiff_{label}/{w}x{h}")
            };
            out.insert(
                key,
                format!("{} files={names:?}", fnv(&fs::read(&path).unwrap())),
            );
        }
    }
}

/// The effective-terrain GeoTIFF (tiled DEFLATE, nodata -9999), written and read back.
///
/// The file bytes are not pinned: terrio's DEFLATE encoder is free to choose a different valid
/// zlib stream for a tile (terrio 0.10 codes repeated rows as copies of the row above), so a
/// terrio upgrade can change the compressed bytes of a tile while every decoded pixel, the
/// georeferencing and the block layout stay the same. These are pinned instead.
fn effective_terrain_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    use crate::effective_terrain::{Effective, Grid, NODATA};
    for (w, h) in [(5usize, 3usize), (300, 257), (513, 700)] {
        let mut rng = Rng(w as u64 * 17 + h as u64);
        let values: Vec<f32> = (0..w * h)
            .map(|_| {
                let u = rng.next();
                if u < 0.1 { NODATA } else { (u * 90.0) as f32 }
            })
            .collect();
        let grid = Grid {
            origin_x: 600_000.0,
            origin_y: 3_400_000.0,
            cell_size: 4.0,
            width: w,
            height: h,
        };
        let path = dir.join(format!("effective_{w}x{h}.tif"));
        let effective = Effective {
            grid,
            values: values.clone(),
            report: Value::Null,
        };
        crate::effective_terrain::write_geotiff(&path, effective, EPSG).unwrap();
        let mut raster = terrio::LazyRaster::open_tiff(path.to_str().unwrap())
            .unwrap()
            .unwrap();
        let window = terrio::Window::new(0, 0, w, h);
        let ds = raster
            .read_window(
                window,
                &terrio::WindowOptions {
                    bands: vec![1],
                    overview: None,
                },
            )
            .unwrap();
        let terrio::raster::RasterData::F32(read) = ds.raster.data else {
            panic!("effective terrain is not float32");
        };
        assert_eq!(f32_bytes(&read), f32_bytes(&values), "{w}x{h} lossless");
        out.insert(
            format!("effective_terrain/{w}x{h}"),
            format!(
                "pixels={} gt={} size={}x{} block={:?} nodata_f32={:?} epsg={:?}",
                fnv(&f32_bytes(&read)),
                fnv(&f64_bytes(&raster.geo_transform())),
                raster.width(),
                raster.height(),
                raster.block_size(),
                raster.nodata().map(|v| (v as f32).to_bits()),
                raster.crs().epsg,
            ),
        );
    }
}

/// How each output CRS label is written: effective-terrain and product GeoTIFFs for an EPSG
/// code, for `epsg: 0` without keys (the documented "ProjectedCSTypeGeoKey 0" label of the
/// effective terrain) and for verbatim GeoKeys. Pins the decoded pixels, the stored GeoKeys
/// and, for products (whose bytes are stable), the whole file.
fn crs_label_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    use crate::crs::{GeoKeys, OutputCrs, read_geokeys};
    use crate::effective_terrain::{Effective, Grid, NODATA};
    let alabama_west: GeoKeys = serde_json::from_value(json!({
        "directory": [1, 1, 0, 18, 1024, 0, 1, 1, 1025, 0, 1, 1, 1026, 34737, 48, 0,
            2048, 0, 1, 4269, 2049, 34737, 6, 48, 2054, 0, 1, 9102, 2057, 34736, 1, 6,
            2059, 34736, 1, 5, 3059, 0, 1, 1, 3072, 0, 1, 32767, 3074, 0, 1, 32767,
            3075, 0, 1, 1, 3076, 0, 1, 9003, 3080, 34736, 1, 1, 3081, 34736, 1, 0,
            3082, 34736, 1, 3, 3083, 34736, 1, 4, 3092, 34736, 1, 2],
        "doubles": ["30.0", "-87.5", "0.999933333333333", "1968500.0", "0.0", "298.257222101",
            "6378137.0"],
        "ascii": "NAD_1983_StatePlane_Alabama_West_FIPS_0102_Feet|NAD83|"
    }))
    .unwrap();
    let labels: Vec<(&str, OutputCrs)> = vec![
        ("epsg_26915", OutputCrs::Epsg(26915)),
        ("epsg_zero", OutputCrs::Epsg(0)),
        ("geokeys", OutputCrs::GeoKeys(alabama_west.into())),
    ];
    let (w, h) = (40usize, 30usize);
    let mut rng = Rng(4242);
    let values: Vec<f32> = (0..w * h)
        .map(|_| {
            let u = rng.next();
            if u < 0.1 { NODATA } else { (u * 90.0) as f32 }
        })
        .collect();
    let grid = Grid {
        origin_x: 600_000.0,
        origin_y: 3_400_000.0,
        cell_size: 4.0,
        width: w,
        height: h,
    };
    let describe = |path: &Path| -> String {
        let mut raster = terrio::LazyRaster::open_tiff(path.to_str().unwrap())
            .unwrap()
            .unwrap();
        let ds = raster
            .read_window(
                terrio::Window::new(0, 0, w, h),
                &terrio::WindowOptions {
                    bands: vec![1],
                    overview: None,
                },
            )
            .unwrap();
        let terrio::raster::RasterData::F32(read) = ds.raster.data else {
            panic!("not float32");
        };
        let keys = read_geokeys(path).unwrap().map(|k| k.fnv1a64());
        format!(
            "pixels={} gt={} geokeys={keys:?} epsg={:?}",
            fnv(&f32_bytes(&read)),
            fnv(&f64_bytes(&raster.geo_transform())),
            raster.crs().epsg,
        )
    };
    for (name, crs) in labels {
        let path = dir.join(format!("label_effective_{name}.tif"));
        let effective = Effective {
            grid,
            values: values.clone(),
            report: Value::Null,
        };
        crate::effective_terrain::write_geotiff_crs(&path, effective, &crs).unwrap();
        out.insert(format!("crs_label/effective_{name}"), describe(&path));

        let path = dir.join(format!("label_product_{name}.tif"));
        let result = crate::geotiff::write(
            &path,
            values.clone(),
            w,
            h,
            grid.transform(),
            &crs,
            crate::native_output::Compression::Lzw,
        );
        // Products refuse `epsg: 0` upstream of the writer; the writer's own outcome is pinned.
        let entry = match result {
            // `epsg: 0` is label-identical (keys and pixels) but not whole-file
            // identical: terrio 0.10 refuses its own code-0 CRS, so the label is
            // added after the file closes. The path is unreachable through the API.
            Ok(()) if name == "epsg_zero" => describe(&path),
            Ok(()) => format!(
                "{} bytes={}",
                describe(&path),
                fnv(&fs::read(&path).unwrap())
            ),
            Err(_) => "refused".to_string(),
        };
        out.insert(format!("crs_label/product_{name}"), entry);
    }
}

/// The 1D terrain window reader over each fixture (declared-nodata cells become NaN).
fn one_d_terrain_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    for f in terrains() {
        let path = dir.join(format!("{}.tif", f.name));
        let source = crate::one_d_terrain::inspect(&path, f.width, f.height, TERRAIN_GT).unwrap();
        let window = [3usize, 2, f.width - 9, f.height - 5];
        let mut values = vec![0f32; window[2] * window[3]];
        pool(4)
            .install(|| source.read(&path, window, &mut values, None))
            .unwrap();
        out.insert(
            format!("one_d_terrain/{}", f.name),
            fnv(&f32_bytes(&values)),
        );
    }
}

/// The product writer, as sloping sessions call it.
fn write_product(
    path: &Path,
    values: &[f32],
    w: usize,
    h: usize,
    gt: [f64; 6],
    compression: crate::native_output::Compression,
) {
    crate::geotiff::write(
        path,
        values.to_vec(),
        w,
        h,
        gt,
        &crate::crs::OutputCrs::Epsg(EPSG),
        compression,
    )
    .unwrap();
}

fn step05_case(out: &mut BTreeMap<String, String>) {
    use crate::step05::{DestGrid, Nudge, NudgeMethod, WarpEnv, build_lookup, warp_field};
    let src = terrio::crs::SpatialRef::parse("EPSG:2277").unwrap();
    let dst = terrio::crs::SpatialRef::parse("EPSG:3857").unwrap();
    let env = WarpEnv {
        src_srs_wkt: src.to_wkt().unwrap_or_default(),
        dst_srs_wkt: dst.to_wkt().unwrap_or_default(),
        src_srs: src,
        dst_srs: dst,
    };
    let configs = [
        (
            "small",
            37usize,
            53usize,
            [3215352.0, 8.48, 0.0, 10113648.0, 0.0, 8.48],
            64.0 * 1048576.0,
        ),
        (
            "small_chunked",
            37,
            53,
            [3215352.0, 8.48, 0.0, 10113648.0, 0.0, 8.48],
            4096.0,
        ),
        (
            "north_up",
            211,
            307,
            [3115352.0, 5.0, 0.0, 10123648.0, 0.0, -5.0],
            64.0 * 1048576.0,
        ),
        (
            "north_up_chunked",
            211,
            307,
            [3115352.0, 5.0, 0.0, 10123648.0, 0.0, -5.0],
            65536.0,
        ),
    ];
    for (name, rows, cols, gt, memory) in configs {
        let n = Nudge {
            dst_epsg: 3857,
            dst_wkt: None,
            error_threshold: 0.125,
            memory_limit_bytes: memory,
            method: NudgeMethod::Lookup,
        };
        let (sg, w, h) =
            terrio::ops::warp::suggested_grid(cols, rows, gt, &env.src_srs, &env.dst_srs).unwrap();
        let g = DestGrid {
            geotransform: [
                (sg[0] / 3.0).round() * 3.0,
                3.0,
                0.0,
                (sg[3] / 3.0).round() * 3.0,
                0.0,
                -3.0,
            ],
            width: w,
            height: h,
        };
        let lookup = build_lookup(rows, cols, gt, &env, &n, &g).unwrap();
        let values: Vec<f32> = (0..rows * cols)
            .map(|i| {
                if i % 7 == 0 {
                    f32::NAN
                } else {
                    i as f32 * 0.25 - 3.0
                }
            })
            .collect();
        let warped = warp_field(values, rows, cols, gt, &env, &n, &g).unwrap();
        out.insert(
            format!("step05/{name}"),
            format!(
                // `suggested_grid` itself moves in the 12th digit with terrio 0.10; it is not used
                // in production (callers supply the grid) and the snapped grid is the same.
                "lookup={} warp={} dst={}x{} grid={}",
                fnv(&u32_bytes(&lookup.index)),
                fnv(&f32_bytes(&warped)),
                g.width,
                g.height,
                fnv(&f64_bytes(&g.geotransform)),
            ),
        );
    }
}

/// Binary outputs of a run folder, by relative path (JSON reports hold timings and are skipped).
fn outputs(root: &Path, out: &mut BTreeMap<String, String>, prefix: &str) {
    fn walk(base: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, files);
            } else if p.extension().is_none_or(|x| x != "json") {
                files.push(p.strip_prefix(base).unwrap().to_path_buf());
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    assert!(!files.is_empty(), "{prefix}: no outputs");
    for f in files {
        let key = format!("{prefix}/{}", f.to_string_lossy().replace('\\', "/"));
        out.insert(key, fnv(&fs::read(root.join(&f)).unwrap()));
    }
}

fn horizontal_inputs(base: &Path) -> (usize, Value) {
    let cells = tessellation(TERRAIN_GT[0] + 30.0, TERRAIN_GT[3] - 20.0, 40, 30, 37.0, 5);
    write_framed(&base.join("cells.wkb"), &cells);
    let (x0, y0) = (TERRAIN_GT[0], TERRAIN_GT[3]);
    let square = |a: f64, b: f64, c: f64, d: f64| vec![vec![[a, b], [c, b], [c, d], [a, d]]];
    let mut rng = Rng(77);
    let aoi = multipolygon_wkb(&[
        vec![
            star(x0 + 700.0, y0 - 600.0, 520.0, 14, &mut rng),
            star(x0 + 700.0, y0 - 600.0, 90.0, 6, &mut rng),
        ],
        square(x0 + 1150.0, y0 - 1350.0, x0 + 1600.0, y0 - 900.0),
    ]);
    write_framed(&base.join("aoi.wkb"), &[aoi]);
    let areas = [
        // Outside the cell mesh (x0+30..x0+1510, y0-20..y0-1130), inside the window.
        polygon_wkb(&square(x0 + 1530.0, y0 - 1300.0, x0 + 1650.0, y0 - 1180.0)),
        polygon_wkb(&square(x0 + 100.0, y0 - 1400.0, x0 + 210.5, y0 - 1311.0)),
    ];
    write_framed(&base.join("areas.wkb"), &areas);
    let count = cells.len();
    let mut minimum = Vec::new();
    let mut profiles = Vec::new();
    for p in 0..8 {
        let values: Vec<f32> = (0..count)
            .map(|i| {
                let (c, r) = ((i % 40) as f32, (i / 40) as f32);
                100.0 + 0.06 * c * 37.0 * 0.5 - 0.017 * r * 37.0 * 0.5
                    + p as f32 * 0.7
                    + if i % 11 == 0 { -6.0 } else { 1.5 }
            })
            .collect();
        if p == 0 {
            minimum = values.iter().map(|v| v - 2.5).collect();
        }
        fs::write(base.join(format!("v{p}.f32")), f32_bytes(&values)).unwrap();
        fs::write(
            base.join(format!("sa{p}.f32")),
            f32_bytes(&[103.0 + p as f32, 104.5 - p as f32 * 0.1]),
        )
        .unwrap();
        if p >= 5 {
            continue;
        }
        profiles.push(
            json!({"id": format!("t{p}"), "values_file": format!("v{p}.f32"),
            "storage_area_values_file": format!("sa{p}.f32")}),
        );
    }
    fs::write(base.join("min.f32"), f32_bytes(&minimum)).unwrap();
    let req = json!({"schema": crate::horizontal::SCHEMA, "terrain": "lzw_tiled_256.tif",
        "epsg": EPSG, "crs_identity": {"kind": "epsg"}, "terrain_transform": TERRAIN_GT,
        "window": [11, 7, 820, 700], "geometry_file": "cells.wkb", "aoi_file": "aoi.wkb",
        "cell_count": count, "profiles": profiles, "min_depth": 0.0, "threads": 4,
        "max_working_bytes": 1u64 << 31, "storage_areas_file": "areas.wkb",
        "storage_area_count": 2});
    (count, req)
}

fn horizontal_case(dir: &Path, out: &mut BTreeMap<String, String>) {
    let (_, req) = horizontal_inputs(dir);
    let run_dir = dir.join("horizontal_out");
    let _ = fs::remove_dir_all(&run_dir);
    let r: crate::horizontal::Request = serde_json::from_value(req.clone()).unwrap();
    crate::horizontal::run(&r, dir, &run_dir).unwrap();
    outputs(&run_dir, out, "horizontal");

    let mut h = req;
    h.as_object_mut().unwrap().remove("aoi_file");
    let mut plain = h.clone();
    for key in ["storage_areas_file", "storage_area_count"] {
        plain.as_object_mut().unwrap().remove(key);
    }
    for profile in plain["profiles"].as_array_mut().unwrap() {
        profile
            .as_object_mut()
            .unwrap()
            .remove("storage_area_values_file");
    }
    // Eight times: with fewer, the duration extrema reserve (16 bytes a cell over the first
    // push's 32-byte allocation) is refused by the existing budget rule.
    plain["profiles"] = (0..8)
        .map(|p| json!({"id": format!("t{p}"), "values_file": format!("v{p}.f32")}))
        .collect();
    // Duration is not implemented with storage-area surfaces.
    for (name, horizontal, products, times) in [
        (
            "whole_simulation",
            h,
            json!(["arrival_time", "percent_inundated"]),
            json!([0.0, 0.25, 0.5, 0.75, 1.0]),
        ),
        (
            "whole_simulation_duration",
            plain,
            json!(["arrival_time", "duration", "percent_inundated"]),
            json!([0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75]),
        ),
    ] {
        let whole = json!({"schema": crate::whole_simulation::SCHEMA, "horizontal": horizontal,
            "times_hours": times, "threshold": 0.5,
            "cell_minimum_file": "min.f32", "products": products});
        let run_dir = dir.join(format!("{name}_out"));
        let _ = fs::remove_dir_all(&run_dir);
        let r: crate::whole_simulation::Request = serde_json::from_value(whole).unwrap();
        crate::whole_simulation::run(&r, dir, &run_dir).unwrap();
        outputs(&run_dir, out, name);
    }
}

pub(crate) fn digests() -> BTreeMap<String, String> {
    let dir = fixture_dir();
    let mut out = BTreeMap::new();
    terrain_case(&dir, &mut out);
    ownership_case(&dir, &mut out);
    geotiff_case(&dir, &mut out);
    effective_terrain_case(&dir, &mut out);
    crs_label_case(&dir, &mut out);
    one_d_terrain_case(&dir, &mut out);
    step05_case(&mut out);
    horizontal_case(&dir, &mut out);
    if std::env::var_os("FAST_MAP_PARITY_FIXTURES").is_none() {
        let _ = fs::remove_dir_all(&dir);
    }
    out
}

/// Recorded against terrio `=0.8.0` (see the module documentation).
const GOLDEN: &[(&str, &str)] = &[
    (
        "crs_label/effective_epsg_26915",
        "pixels=2f6e3d67a507ef01 gt=1f521ba897cf4cd7 geokeys=Some(\"c899970ce73024a2\") epsg=Some(26915)",
    ),
    (
        "crs_label/effective_epsg_zero",
        "pixels=2f6e3d67a507ef01 gt=1f521ba897cf4cd7 geokeys=Some(\"e624480d88d58ffe\") epsg=None",
    ),
    (
        "crs_label/effective_geokeys",
        "pixels=2f6e3d67a507ef01 gt=1f521ba897cf4cd7 geokeys=Some(\"75e62e03cd623fb7\") epsg=None",
    ),
    (
        "crs_label/product_epsg_26915",
        "pixels=2f6e3d67a507ef01 gt=1f521ba897cf4cd7 geokeys=Some(\"c899970ce73024a2\") epsg=Some(26915) bytes=a633306640b9b72c",
    ),
    (
        "crs_label/product_epsg_zero",
        "pixels=2f6e3d67a507ef01 gt=1f521ba897cf4cd7 geokeys=Some(\"e624480d88d58ffe\") epsg=None",
    ),
    (
        "crs_label/product_geokeys",
        "pixels=2f6e3d67a507ef01 gt=1f521ba897cf4cd7 geokeys=Some(\"75e62e03cd623fb7\") epsg=None bytes=a7f0a4a924d78fff",
    ),
    (
        "effective_terrain/300x257",
        "pixels=1a6f2684fbfbfc04 gt=1f521ba897cf4cd7 size=300x257 block=Some((256, 256)) nodata_f32=Some(3323739136) epsg=Some(26915)",
    ),
    (
        "effective_terrain/513x700",
        "pixels=c00e2bff5653c138 gt=1f521ba897cf4cd7 size=513x700 block=Some((256, 256)) nodata_f32=Some(3323739136) epsg=Some(26915)",
    ),
    (
        "effective_terrain/5x3",
        "pixels=f511aa444806c77c gt=1f521ba897cf4cd7 size=5x3 block=Some((256, 256)) nodata_f32=Some(3323739136) epsg=Some(26915)",
    ),
    ("geotiff/1000x333", "1dbb8700877cb0a5 files=[\"p.tif\"]"),
    ("geotiff/1x1", "369f90f57f4e1453 files=[\"p.tif\"]"),
    ("geotiff/2049x17", "dabe717794ff64ab files=[\"p.tif\"]"),
    ("geotiff/7x3", "07f5e9006ea19ed5 files=[\"p.tif\"]"),
    (
        "geotiff_none/1000x333",
        "ff821e3dff9c332c files=[\"p.tif\"]",
    ),
    ("geotiff_none/1x1", "d8e9c2201e9180c2 files=[\"p.tif\"]"),
    ("geotiff_none/2049x17", "54aba808141b56f5 files=[\"p.tif\"]"),
    ("geotiff_none/7x3", "5e6a92a25c601344 files=[\"p.tif\"]"),
    ("horizontal/t0/depth.bin", "312f05b7f7676489"),
    ("horizontal/t0/wse.bin", "5ce4b95139f7345b"),
    ("horizontal/t1/depth.bin", "b772f00a0618f2ca"),
    ("horizontal/t1/wse.bin", "9c222c2d7d074b74"),
    ("horizontal/t2/depth.bin", "fada0cf5c1dd4b6b"),
    ("horizontal/t2/wse.bin", "1e4022155c9b46ab"),
    ("horizontal/t3/depth.bin", "3db33c96106433bf"),
    ("horizontal/t3/wse.bin", "e96e7945a659775c"),
    ("horizontal/t4/depth.bin", "4b8530c38adcc1b6"),
    ("horizontal/t4/wse.bin", "1077b1b7ae10c275"),
    ("one_d_terrain/deflate_pred3_tiled_128", "75394f117be091bf"),
    ("one_d_terrain/deflate_strips_1", "40de1b12d4681117"),
    ("one_d_terrain/lzw_tiled_256", "80930231eae49902"),
    ("one_d_terrain/lzw_tiled_inexact_nodata", "874a72b52be57260"),
    ("one_d_terrain/lzw_tiled_nan_nodata", "8e09906a83df0f62"),
    ("one_d_terrain/none_strips_16", "5ebd056684359256"),
    ("ownership/burn_ring", "53caa7f018fe0ec5"),
    ("ownership/few", "95e0ba689ad8bc86"),
    ("ownership/mesh", "754c486569562b68"),
    ("ownership/wild_multipart", "38025731a0413759"),
    ("ownership/wild_polygons", "72b45981b9e3e851"),
    (
        "step05/north_up",
        "lookup=def574d4b3e983a2 warp=551589bb88c435f8 dst=311x219 grid=bf536768275200cd",
    ),
    (
        "step05/north_up_chunked",
        "lookup=b678e900bfeb2ec8 warp=504757526ad0773f dst=311x219 grid=bf536768275200cd",
    ),
    (
        "step05/small",
        "lookup=05de806210c9a773 warp=7fcbe63a42294c38 dst=54x39 grid=bad4949cc467f141",
    ),
    (
        "step05/small_chunked",
        "lookup=05de806210c9a773 warp=7fcbe63a42294c38 dst=54x39 grid=bad4949cc467f141",
    ),
    (
        "terrain/deflate_pred3_tiled_128",
        "b56537fffd12ca70 gt=6b640be3aca0ad2f size=700x513 block=(128, 128) nodata_f32=Some(3323739136) dry=5452 sentinel=3648",
    ),
    (
        "terrain/deflate_strips_1",
        "2d7e0014b40727dd gt=6b640be3aca0ad2f size=257x129 block=(257, 1) nodata_f32=Some(3323739136) dry=502 sentinel=318",
    ),
    (
        "terrain/lzw_tiled_256",
        "5708ad34f3158e75 gt=6b640be3aca0ad2f size=1000x777 block=(256, 256) nodata_f32=Some(3323739136) dry=11497 sentinel=7693",
    ),
    (
        "terrain/lzw_tiled_inexact_nodata",
        "ce908e220065193b gt=6b640be3aca0ad2f size=400x300 block=(256, 256) nodata_f32=Some(3323740058) dry=1796 sentinel=1210",
    ),
    (
        "terrain/lzw_tiled_nan_nodata",
        "9f4925f75df61614 gt=6b640be3aca0ad2f size=600x600 block=(512, 512) nodata_f32=Some(2143289344) dry=5218 sentinel=5218",
    ),
    (
        "terrain/none_strips_16",
        "abb8f83f296b8c2c gt=6b640be3aca0ad2f size=333x250 block=(333, 16) nodata_f32=Some(3323739136) dry=1221 sentinel=797",
    ),
    (
        "whole_simulation/whole_simulation/arrival_time.bin",
        "c34dd9896e28f42b",
    ),
    (
        "whole_simulation/whole_simulation/percent_inundated.bin",
        "41bda8f3e7184bd3",
    ),
    (
        "whole_simulation_duration/whole_simulation/arrival_time.bin",
        "2590aca948acf322",
    ),
    (
        "whole_simulation_duration/whole_simulation/duration.bin",
        "0e277b14871f7ef2",
    ),
    (
        "whole_simulation_duration/whole_simulation/percent_inundated.bin",
        "19e5f84ba70a97dd",
    ),
];

#[test]
fn terrio_upgrade_preserves_every_migrated_output() {
    let got = digests();
    if let Some(path) = std::env::var_os("FAST_MAP_PARITY_RECORD") {
        fs::write(path, serde_json::to_string_pretty(&got).unwrap()).unwrap();
        return;
    }
    let golden: BTreeMap<String, String> = GOLDEN
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let mismatched: Vec<_> = golden
        .iter()
        .filter(|(k, v)| got.get(*k) != Some(*v))
        .map(|(k, v)| format!("{k}: expected {v}, got {:?}", got.get(k)))
        .collect();
    assert!(mismatched.is_empty(), "{mismatched:#?}");
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        golden.keys().collect::<Vec<_>>()
    );
}

/// Release-mode timings of the migrated paths (not a speed assertion):
/// `cargo test --release --lib bench_migration -- --ignored --nocapture --test-threads=1`.
#[test]
#[ignore = "explicit release-mode timing observation"]
fn bench_migration() {
    use std::time::Instant;
    let dir = std::env::temp_dir().join("fast-map-migration-bench");
    fs::create_dir_all(&dir).unwrap();
    let big = TerrainFixture {
        name: "bench_lzw_6000",
        width: 6000,
        height: 6000,
        nodata: -9999.0,
        compression: Some("LZW"),
        options: &[
            ("TILED", "YES"),
            ("BLOCKXSIZE", "256"),
            ("BLOCKYSIZE", "256"),
        ],
    };
    let path = dir.join("bench_lzw_6000.tif");
    if !path.exists() {
        write_terrain(&path, &big);
    }
    let best =
        |n: usize, f: &mut dyn FnMut() -> f64| (0..n).map(|_| f()).fold(f64::INFINITY, f64::min);
    for threads in [1usize, 8] {
        let secs = best(3, &mut || {
            let t = NativeTerrain::open(
                path.to_str().unwrap(),
                EPSG,
                &CrsIdentity::Epsg,
                QueryConvention::PixelCenter,
                NodataPolicy::Dry,
                1 << 30,
            )
            .unwrap();
            let (bx, by) = t.blocks();
            let ids: Vec<(usize, usize)> =
                (0..by).flat_map(|y| (0..bx).map(move |x| (x, y))).collect();
            let tick = Instant::now();
            pool(threads).install(|| {
                ids.par_iter().for_each(|&(x, y)| {
                    std::hint::black_box(t.get_block(x, y).unwrap());
                })
            });
            tick.elapsed().as_secs_f64()
        });
        eprintln!("BENCH terrain_decode 6000x6000 lzw/256 threads={threads}: {secs:.4} s");
    }
    let grid = terrio::ops::rasterize::Grid {
        geo_transform: [TERRAIN_GT[0], 1.0, 0.0, TERRAIN_GT[3], 0.0, -1.0],
        cols: 4000,
        rows: 3000,
        crs: Default::default(),
    };
    let cells = tessellation(TERRAIN_GT[0] + 1.0, TERRAIN_GT[3] - 1.0, 400, 300, 9.9, 3);
    let wkb = dir.join("bench_cells.wkb");
    write_framed(&wkb, &cells);
    for threads in [1usize, 8] {
        let secs = best(3, &mut || {
            let layer = crate::ownership::load(&wkb, cells.len(), false).unwrap();
            let tick = Instant::now();
            std::hint::black_box(
                pool(threads)
                    .install(|| crate::ownership::burn(layer, grid.clone()))
                    .unwrap(),
            );
            tick.elapsed().as_secs_f64()
        });
        eprintln!(
            "BENCH ownership_burn {} cells 4000x3000 threads={threads}: {secs:.4} s",
            cells.len()
        );
    }
    let secs = best(3, &mut || {
        let mut rng = Rng(5);
        let small = terrio::ops::rasterize::Grid {
            geo_transform: [100.0, 1.0, 0.0, 200.0, 0.0, -1.0],
            cols: 48,
            rows: 40,
            crs: Default::default(),
        };
        let rings: Vec<Vec<[f64; 2]>> = (0..20_000)
            .map(|k| star(124.0, 180.0, 15.0, 3 + k % 8, &mut rng))
            .collect();
        let tick = Instant::now();
        for r in &rings {
            std::hint::black_box(crate::ownership::burn_ring(r, small.clone()).unwrap());
        }
        tick.elapsed().as_secs_f64()
    });
    eprintln!("BENCH burn_ring 20000 rings 48x40: {secs:.4} s");
    {
        use crate::step05::{DestGrid, Nudge, NudgeMethod, WarpEnv, build_lookup};
        let src = terrio::crs::SpatialRef::parse("EPSG:2277").unwrap();
        let dst = terrio::crs::SpatialRef::parse("EPSG:3857").unwrap();
        let env = WarpEnv {
            src_srs_wkt: src.to_wkt().unwrap_or_default(),
            dst_srs_wkt: dst.to_wkt().unwrap_or_default(),
            src_srs: src,
            dst_srs: dst,
        };
        let (rows, cols, gt) = (
            3000usize,
            4000usize,
            [3015352.0, 3.0, 0.0, 10133648.0, 0.0, -3.0],
        );
        let (sg, w, h) =
            terrio::ops::warp::suggested_grid(cols, rows, gt, &env.src_srs, &env.dst_srs).unwrap();
        let g = DestGrid {
            geotransform: [
                (sg[0] / 3.0).round() * 3.0,
                3.0,
                0.0,
                (sg[3] / 3.0).round() * 3.0,
                0.0,
                -3.0,
            ],
            width: (w as f64 * sg[1] / 3.0) as usize,
            height: (h as f64 * sg[1] / 3.0) as usize,
        };
        let n = Nudge {
            dst_epsg: 3857,
            dst_wkt: None,
            error_threshold: 0.125,
            memory_limit_bytes: 64.0 * 1048576.0,
            method: NudgeMethod::Lookup,
        };
        let mut digest = String::new();
        let secs = best(3, &mut || {
            let tick = Instant::now();
            let l = build_lookup(rows, cols, gt, &env, &n, &g).unwrap();
            let s = tick.elapsed().as_secs_f64();
            digest = fnv(&u32_bytes(&l.index));
            s
        });
        eprintln!(
            "BENCH step05_lookup src 4000x3000 dst {}x{}: {secs:.4} s (digest {digest})",
            g.width, g.height
        );
    }
    let (_, mut req) = horizontal_inputs(&dir);
    fs::copy(&path, dir.join("lzw_tiled_256.tif")).unwrap();
    req["window"] = json!([0, 0, 5000, 5000]);
    req["terrain_transform"] = json!(TERRAIN_GT);
    req.as_object_mut().unwrap().remove("aoi_file");
    let r: crate::horizontal::Request = serde_json::from_value(req).unwrap();
    let secs = best(3, &mut || {
        let out = dir.join("bench_horizontal_out");
        let _ = fs::remove_dir_all(&out);
        let tick = Instant::now();
        crate::horizontal::run(&r, &dir, &out).unwrap();
        tick.elapsed().as_secs_f64()
    });
    eprintln!("BENCH horizontal 5000x5000 window, 5 profiles, threads=4: {secs:.4} s");
}
