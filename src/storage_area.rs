//! Storage-area level-pool surfaces alongside required 2D inputs (`storage-area-level-pool/1`).
//!
//! RAS Mapper draws a storage area as a horizontal pool: the storage area's
//! water surface (Max or one output time) applied to every terrain pixel whose
//! centre lies inside the storage-area polygon. Qualified against native
//! HEC-RAS 7.0.1 stored maps on BaldEagleCrkMulti2D p07 and p04 in every render
//! mode and whole-simulation arrival time and percent inundated: every storage-area
//! pixel, valid mask and float32 bits. Whole-simulation duration with storage areas
//! is rejected; models containing only storage areas are not supported.
//!
//! The pixel rule is the native float32 plot test shared with the 2D cell
//! renderers: visible when `wse >= terrain + 0.001_f32`, depth `wse - terrain`.
//! Pixel ownership uses the same terrio pixel-centre rasterization and output
//! window as the 2D cells. Layouts whose native ordering is not qualified are
//! refused rather than guessed: a storage-area pixel that is also owned by a
//! 2D cell, or a pixel inside two storage areas.
//!
//! The parallel scanline polygon rasterizer below adapts the ring normalization
//! and edge-crossing scanline walk from `terrio::ops::rasterize` (CLB fork
//! 0.10.0, derived from GDAL v3.13.3 `alg/llrasterize.cpp`):
//! - SPDX-FileCopyrightText: Copyright (c) 2000, 2005, Frank Warmerdam <warmerdam@pobox.com>
//! - SPDX-FileCopyrightText: Copyright (c) 2008-2015, Even Rouault <even dot rouault at spatialys dot com>
//! - SPDX-FileCopyrightText: Copyright (c) 2026 Qiusheng Wu and Terrio contributors
//! - SPDX-License-Identifier: MIT
use crate::{MapError, terrain::NativeTerrain};
use rayon::prelude::*;
use std::path::Path;
use terrio::ops::rasterize::Grid;
use terrio::vector::{Coord, Geometry};

/// Method identifier of the storage-area surface. Change it when semantics change.
pub const METHOD_ID: &str = "storage-area-level-pool/1";

/// Window pixels owned by storage areas, in ascending window order.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct StorageAreaPixels {
    /// Row-major window pixel index.
    pub pixels: Vec<usize>,
    /// Zero-based storage-area position in the request's polygon file.
    pub labels: Vec<u32>,
    /// Terrain at the pixel; NaN where the terrain is nodata (always dry).
    pub ground: Vec<f32>,
    /// Number of storage areas in the request.
    pub count: usize,
}

pub fn method_record() -> serde_json::Value {
    serde_json::json!({
        "method_id": METHOD_ID,
        "surface": "level pool: one storage-area WSE (Max or output time) per polygon; no interpolation",
        "ownership": "terrio pixel-centre polygons on the 2D output window",
        "arithmetic": "native float32 WSE >= terrain + 0.001 plot tolerance; float32 subtraction",
        "refused": "storage-area pixels also owned by a 2D cell; pixels inside two storage areas; nonfinite storage-area WSE",
        "qualified": "native HEC-RAS 7.0.1 stored maps, BaldEagleCrkMulti2D p07 and p04: Max and one output time in horizontal, sloping and slopingPretty; whole-simulation arrival time and percent inundated",
        "not_qualified": "inundation boundaries; velocity; overlap ordering against 2D cells or other storage areas; multiple storage areas and storage-area-to-storage-area connections are untested"
    })
}

/// Polygon part transformed into pixel coordinates matching `terrio::ops::rasterize`
/// (`GDALdllImageFilledPolygon`, MIT-licensed GDAL/terrio scanline rule).
struct ScanShape {
    label: u32,
    x: Vec<f64>,
    y: Vec<f64>,
    sizes: Vec<usize>,
    miny: i32,
    maxy: i32,
}

fn is_clockwise(r: &[Coord]) -> bool {
    let n = r.len();
    if n < 3 {
        return false;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (a, b) = (&r[i], &r[(i + 1) % n]);
        sum += (b.x - a.x) * (b.y + a.y);
    }
    sum > 0.0
}

fn push_ring(
    r: &[Coord],
    inv: &[f64; 4],
    x: &mut Vec<f64>,
    y: &mut Vec<f64>,
    sizes: &mut Vec<usize>,
) {
    if r.is_empty() {
        return;
    }
    let open = r
        .first()
        .zip(r.last())
        .is_some_and(|(a, b)| a.x != b.x || a.y != b.y);
    let closing = open.then(|| (r[0].x, r[0].y));
    let mut coords: Vec<(f64, f64)> = r.iter().map(|c| (c.x, c.y)).chain(closing).collect();
    if !is_clockwise(r) {
        coords.reverse();
    }
    let before = x.len();
    for (cx, cy) in coords {
        x.push(inv[0] + cx * inv[1]);
        y.push(inv[2] + cy * inv[3]);
    }
    sizes.push(x.len() - before);
}

fn collect_shapes(
    geometry: &Geometry,
    label: u32,
    inv: &[f64; 4],
    ny: i32,
    out: &mut Vec<ScanShape>,
) {
    let mut build_part = |exterior: &terrio::vector::Ring, interiors: &[terrio::vector::Ring]| {
        let mut x = Vec::new();
        let mut y = Vec::new();
        let mut sizes = Vec::new();
        push_ring(&exterior.0, inv, &mut x, &mut y, &mut sizes);
        for hole in interiors {
            push_ring(&hole.0, inv, &mut x, &mut y, &mut sizes);
        }
        if y.is_empty() {
            return;
        }
        let (mut dminy, mut dmaxy) = (y[0], y[0]);
        for &yv in &y[1..] {
            if yv < dminy {
                dminy = yv;
            } else if yv > dmaxy {
                dmaxy = yv;
            }
        }
        let miny = dminy.max(0.0) as i32;
        let maxy = dmaxy.min((ny - 1) as f64) as i32;
        if miny <= maxy {
            out.push(ScanShape {
                label,
                x,
                y,
                sizes,
                miny,
                maxy,
            });
        }
    };
    match geometry {
        Geometry::Polygon {
            exterior,
            interiors,
        } => build_part(exterior, interiors),
        Geometry::MultiPolygon(parts) => {
            for (exterior, interiors) in parts {
                build_part(exterior, interiors);
            }
        }
        _ => {}
    }
}

/// Scans one row `y` of `shape` into `row_labels` (`0` = empty, else `label`).
/// Returns `Err(Unsupported)` if any burned pixel already has a DIFFERENT nonzero label.
fn fill_row_shape(
    shape: &ScanShape,
    y: i32,
    nx: i32,
    row_labels: &mut [u32],
    ints: &mut Vec<i32>,
) -> Result<(), MapError> {
    let minx = 0_i32;
    let maxx = nx - 1;
    let dy = y as f64 + 0.5;
    let n = shape.x.len();
    ints.clear();

    let mut burn_span = |x_start: i32, x_end: i32| -> Result<(), MapError> {
        if x_start > x_end {
            return Ok(());
        }
        let xs = x_start.max(0) as usize;
        let xe = x_end.min(maxx) as usize;
        if xs <= xe {
            let label = shape.label;
            for slot in &mut row_labels[xs..=xe] {
                if *slot != 0 && *slot != label {
                    return Err(MapError::Unsupported(
                        "storage-area polygons overlap; native ordering is not qualified".into(),
                    ));
                }
                *slot = label;
            }
        }
        Ok(())
    };

    let (mut part, mut part_offset) = (0, 0);
    for i in 0..n {
        if i == part_offset + shape.sizes[part] {
            part_offset += shape.sizes[part];
            part += 1;
        }
        let (ind1, ind2) = if i == part_offset {
            (part_offset + shape.sizes[part] - 1, part_offset)
        } else {
            (i - 1, i)
        };
        let (mut dy1, mut dy2) = (shape.y[ind1], shape.y[ind2]);
        if (dy1 < dy && dy2 < dy) || (dy1 > dy && dy2 > dy) {
            continue;
        }
        let (dx1, dx2);
        if dy1 < dy2 {
            dx1 = shape.x[ind1];
            dx2 = shape.x[ind2];
        } else if dy1 > dy2 {
            std::mem::swap(&mut dy1, &mut dy2);
            dx2 = shape.x[ind1];
            dx1 = shape.x[ind2];
        } else {
            if shape.x[ind1] > shape.x[ind2] {
                let h1 = (shape.x[ind2] + 0.5).floor();
                let h2 = (shape.x[ind1] + 0.5).floor();
                if h1 > maxx as f64 || h2 <= 0.0 {
                    continue;
                }
                burn_span(h1.max(0.0) as i32, h2.min(nx as f64) as i32 - 1)?;
            }
            continue;
        }
        if dy < dy2 && dy >= dy1 {
            let intersect = ((dy - dy1) * (dx2 - dx1) / (dy2 - dy1) + dx1)
                .clamp(i32::MIN as f64, i32::MAX as f64);
            ints.push((intersect + 0.5).floor() as i32);
        }
    }
    ints.sort_unstable();
    for pair in ints.as_chunks::<2>().0 {
        if pair[0] <= maxx && pair[1] > minx {
            burn_span(pair[0], pair[1] - 1)?;
        }
    }
    Ok(())
}

/// Burns the storage-area polygons on the output window and validates the layout.
/// `owner` is the 2D cell ownership of the same window, before or after AOI masking;
/// any overlap is refused. `aoi` (the window's `global-terrain-lattice/1` mask, when
/// present) removes storage-area pixels outside it, exactly as it masks 2D pixels.
///
/// Uses single-pass parallel GDAL/terrio-exact scanline rasterization on `pool`
/// (eliminating the double WKB load, double single-threaded `terrio` burn, and
/// full-window label array allocations).
pub fn prepare(
    polygons: &Path,
    count: usize,
    grid: &Grid,
    owner: &[u32],
    aoi: Option<&[u32]>,
    pool: &rayon::ThreadPool,
) -> Result<StorageAreaPixels, MapError> {
    if count == 0 || count >= u32::MAX as usize {
        return Err(MapError::Invalid(
            "storage_area_count must be between 1 and u32::MAX - 1".into(),
        ));
    }
    let window = grid.cols * grid.rows;
    if owner.len() != window || aoi.is_some_and(|m| m.len() != window) {
        return Err(MapError::Internal("ownership/window size mismatch".into()));
    }
    let [g0, g1, g2, g3, g4, g5] = grid.geo_transform;
    if g2 != 0.0 || g4 != 0.0 {
        return Err(MapError::Unsupported(
            "rotated grids are not supported".into(),
        ));
    }
    let layer = crate::ownership::load(polygons, count, true)?;
    let inv = [-g0 / g1, 1.0 / g1, -g3 / g5, 1.0 / g5];
    let ny = grid.rows as i32;
    let nx = grid.cols as i32;
    let mut shapes = Vec::with_capacity(layer.features.len());
    for (idx, feature) in layer.features.iter().enumerate() {
        if let Some(geom) = &feature.geometry {
            collect_shapes(geom, (idx + 1) as u32, &inv, ny, &mut shapes);
        }
    }
    if shapes.is_empty() || grid.cols == 0 || grid.rows == 0 {
        return Ok(StorageAreaPixels {
            count,
            ..Default::default()
        });
    }

    // Determine active row range covered by any storage-area shape.
    let min_row = shapes.iter().map(|s| s.miny).min().unwrap_or(0).max(0) as usize;
    let max_row = shapes
        .iter()
        .map(|s| s.maxy)
        .max()
        .unwrap_or(-1)
        .min(ny - 1);
    if max_row < min_row as i32 {
        return Ok(StorageAreaPixels {
            count,
            ..Default::default()
        });
    }
    let active_rows = max_row as usize - min_row + 1;
    let stripe_rows = (active_rows / (pool.current_num_threads() * 4).max(1)).clamp(16, 256);
    let num_stripes = active_rows.div_ceil(stripe_rows);
    let cols = grid.cols;

    let stripe_results: Vec<(Vec<usize>, Vec<u32>)> = pool.install(|| {
        (0..num_stripes)
            .into_par_iter()
            .map_init(
                || (vec![0_u32; cols], Vec::<i32>::with_capacity(64)),
                |(row_labels, ints), stripe| -> Result<(Vec<usize>, Vec<u32>), MapError> {
                    let r0 = min_row + stripe * stripe_rows;
                    let r1 = (r0 + stripe_rows).min(max_row as usize + 1);
                    let mut pixels = Vec::new();
                    let mut labels = Vec::new();
                    for r in r0..r1 {
                        let yi = r as i32;
                        let mut any_shape = false;
                        for shape in &shapes {
                            if yi >= shape.miny && yi <= shape.maxy {
                                if !any_shape {
                                    row_labels.fill(0);
                                    any_shape = true;
                                }
                                fill_row_shape(shape, yi, nx, row_labels, ints)?;
                            }
                        }
                        if !any_shape {
                            continue;
                        }
                        let row_base = r * cols;
                        let row_owner = &owner[row_base..row_base + cols];
                        let row_aoi = aoi.map(|m| &m[row_base..row_base + cols]);
                        for (c, &label) in row_labels.iter().enumerate() {
                            if label == 0 {
                                continue;
                            }
                            if label as usize > count {
                                return Err(MapError::Internal(
                                    "storage-area label out of range".into(),
                                ));
                            }
                            if row_owner[c] != 0 {
                                return Err(MapError::Unsupported(
                                    "storage-area polygon overlaps 2D cell ownership; native ordering is not qualified"
                                        .into(),
                                ));
                            }
                            if row_aoi.is_some_and(|m| m[c] == 0) {
                                continue;
                            }
                            pixels.push(row_base + c);
                            labels.push(label - 1);
                        }
                    }
                    Ok((pixels, labels))
                },
            )
            .collect::<Result<Vec<_>, MapError>>()
    })?;

    let total: usize = stripe_results.iter().map(|(p, _)| p.len()).sum();
    let mut out = StorageAreaPixels {
        pixels: Vec::with_capacity(total),
        labels: Vec::with_capacity(total),
        ground: vec![f32::NAN; total],
        count,
    };
    for (p, l) in stripe_results {
        out.pixels.extend_from_slice(&p);
        out.labels.extend_from_slice(&l);
    }
    Ok(out)
}

/// Partition ascending row-major `pixels` into contiguous index ranges per terrain
/// block row (`(row + p / width) / bh`), in O(num_block_rows * log N) with zero sort.
fn block_row_ranges(
    pixels: &[usize],
    row: usize,
    width: usize,
    bh: usize,
) -> Vec<(usize, usize, usize)> {
    let mut ranges = Vec::new();
    let n = pixels.len();
    let mut start = 0;
    while start < n {
        let by = (row + pixels[start] / width) / bh;
        let next_row_in_window = ((by + 1) * bh).saturating_sub(row);
        let limit_p = next_row_in_window.saturating_mul(width);
        let end = start + pixels[start..].partition_point(|&p| p < limit_p);
        ranges.push((by, start, end));
        start = end;
    }
    ranges
}

/// Bounded concurrency gate so parallel terrain tile readers never pin more
/// decoded tiles simultaneously than the fixed tile cache can hold.
pub(crate) struct ReadSlots {
    state: std::sync::Mutex<usize>,
    ready: std::sync::Condvar,
}

pub(crate) struct ReadSlotGuard<'a>(&'a ReadSlots);

impl Drop for ReadSlotGuard<'_> {
    fn drop(&mut self) {
        let mut avail = self.0.state.lock().unwrap();
        *avail += 1;
        self.0.ready.notify_one();
    }
}

impl ReadSlots {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            state: std::sync::Mutex::new(limit.max(1)),
            ready: std::sync::Condvar::new(),
        }
    }

    pub(crate) fn acquire(&self) -> ReadSlotGuard<'_> {
        let mut avail = self.state.lock().unwrap();
        while *avail == 0 {
            avail = self.ready.wait(avail).unwrap();
        }
        *avail -= 1;
        ReadSlotGuard(self)
    }
}

fn fill_block_row_ground(
    pixels: &[usize],
    ground: &mut [f32],
    terrain: &NativeTerrain,
    window: [usize; 4],
    by: usize,
) -> Result<(), MapError> {
    let [col, row, width, _] = window;
    let (bw, _) = terrain.block;
    let mut min_bx = usize::MAX;
    let mut max_bx = 0_usize;
    for &p in pixels {
        let bx = (col + p % width) / bw;
        min_bx = min_bx.min(bx);
        max_bx = max_bx.max(bx);
    }
    if min_bx > max_bx {
        return Ok(());
    }
    let span = max_bx - min_bx + 1;
    // Group block-row pixel indices by block column so each decoded tile is
    // filled and immediately released before loading the next tile (at most one
    // tile pinned per active worker).
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); span];
    for (idx, &p) in pixels.iter().enumerate() {
        let bx = (col + p % width) / bw;
        buckets[bx - min_bx].push(idx);
    }
    for (rel_bx, indices) in buckets.into_iter().enumerate() {
        if indices.is_empty() {
            continue;
        }
        let bx = min_bx + rel_bx;
        let block = terrain.get_block(bx, by)?;
        let win = terrain.block_window(bx, by);
        for idx in indices {
            let p = pixels[idx];
            let r = row + p / width;
            let c = col + p % width;
            if let Some(value) = terrain.classify(block[(r - win.y) * win.width + c - win.x]) {
                if !value.is_finite() {
                    return Err(MapError::Terrain("nonfinite storage-area terrain".into()));
                }
                ground[idx] = value as f32;
            }
        }
        drop(block);
    }
    Ok(())
}

/// Reads terrain for every storage-area pixel; nodata stays NaN (dry).
pub fn read_ground(
    pixels: &mut StorageAreaPixels,
    terrain: &NativeTerrain,
    window: [usize; 4],
) -> Result<(), MapError> {
    let [_, row, width, _] = window;
    let (_, bh) = terrain.block;
    let ranges = block_row_ranges(&pixels.pixels, row, width, bh);
    for (by, start, end) in ranges {
        fill_block_row_ground(
            &pixels.pixels[start..end],
            &mut pixels.ground[start..end],
            terrain,
            window,
            by,
        )?;
    }
    Ok(())
}

/// Parallel version of [`read_ground`] decoding terrain block rows on `pool`,
/// bounding concurrent tile loads to the terrain cache's capacity.
pub fn read_ground_in_pool(
    pixels: &mut StorageAreaPixels,
    terrain: &NativeTerrain,
    window: [usize; 4],
    pool: &rayon::ThreadPool,
) -> Result<(), MapError> {
    let concurrency = terrain.read_concurrency(pool.current_num_threads());
    if concurrency <= 1 {
        return read_ground(pixels, terrain, window);
    }
    let [_, row, width, _] = window;
    let (_, bh) = terrain.block;
    let ranges = block_row_ranges(&pixels.pixels, row, width, bh);
    let mut tasks = Vec::with_capacity(ranges.len());
    let mut rest = pixels.ground.as_mut_slice();
    let mut cursor = 0;
    for (by, start, end) in ranges {
        let (_, after_gap) = rest.split_at_mut(start - cursor);
        let (slice, tail) = after_gap.split_at_mut(end - start);
        rest = tail;
        cursor = end;
        tasks.push((by, &pixels.pixels[start..end], slice));
    }
    let slots = ReadSlots::new(concurrency);
    pool.install(|| {
        tasks.into_par_iter().try_for_each(|(by, pix, gnd)| {
            let _guard = slots.acquire();
            fill_block_row_ground(pix, gnd, terrain, window, by)
        })
    })
}

/// Reads one profile's storage-area WSE values (little-endian f32, one per area).
pub fn values(path: &Path, count: usize) -> Result<Vec<f32>, MapError> {
    let expected = count
        .checked_mul(4)
        .ok_or_else(|| MapError::Budget("storage-area values size overflow".into()))?;
    if std::fs::metadata(path)?.len() != expected as u64 {
        return Err(MapError::Invalid(
            "storage-area values length mismatch".into(),
        ));
    }
    let raw = std::fs::read(path)?;
    if raw.len() != expected {
        return Err(MapError::Invalid("storage-area values changed size".into()));
    }
    let values: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| f32::from_le_bytes(*v))
        .collect();
    if values.iter().any(|v| !v.is_finite()) {
        return Err(MapError::Invalid(
            "storage-area WSE values must be finite".into(),
        ));
    }
    Ok(values)
}

/// Writes the level-pool surface into rendered 2D outputs (NaN = nodata).
/// Storage-area pixels are never owned by 2D cells, so nothing is overwritten.
/// `threshold` is a horizontal request's optional strict positive depth cutoff
/// (zero: none), applied exactly as for 2D pixels.
/// Returns the number of visible storage-area pixels.
pub fn apply(
    pixels: &StorageAreaPixels,
    values: &[f32],
    threshold: f32,
    depth: &mut [f32],
    wse: &mut [f32],
) -> Result<usize, MapError> {
    apply_with_flooded(pixels, values, threshold, depth, wse).map(|(visible, _)| visible)
}

/// Same as [`apply`], also returning the flooded-pixel count (`0 < d <= 10000`)
/// in the same SIMD pass.
pub(crate) fn apply_with_flooded(
    pixels: &StorageAreaPixels,
    values: &[f32],
    threshold: f32,
    depth: &mut [f32],
    wse: &mut [f32],
) -> Result<(usize, usize), MapError> {
    if values.len() != pixels.count {
        return Err(MapError::Invalid(
            "storage-area values count mismatch".into(),
        ));
    }
    crate::simd::storage_area_apply_slice(
        &pixels.pixels,
        &pixels.labels,
        &pixels.ground,
        values,
        threshold,
        depth,
        wse,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn polygon_wkb(rings: &[[[f64; 2]; 5]]) -> Vec<u8> {
        let mut out = Vec::new();
        for ring in rings {
            let mut wkb = vec![1];
            wkb.extend(3_u32.to_le_bytes());
            wkb.extend(1_u32.to_le_bytes());
            wkb.extend(5_u32.to_le_bytes());
            for p in ring {
                wkb.extend(p[0].to_le_bytes());
                wkb.extend(p[1].to_le_bytes());
            }
            out.extend((wkb.len() as u32).to_le_bytes());
            out.extend(wkb);
        }
        out
    }

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> [[f64; 2]; 5] {
        [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]
    }

    fn grid() -> Grid {
        // 6 x 4 window, 1-unit pixels, origin (0, 4).
        Grid {
            geo_transform: [0., 1., 0., 4., 0., -1.],
            cols: 6,
            rows: 4,
            crs: Default::default(),
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("fast-map-sa-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn pool() -> rayon::ThreadPool {
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap()
    }

    #[test]
    fn pixel_centre_ownership_and_aoi() {
        let d = scratch("own");
        let file = d.join("sa.wkb");
        // Two disjoint areas: columns 0-1 and 4-5 (pixel centres x = 0.5, 1.5 / 4.5, 5.5).
        fs::write(
            &file,
            polygon_wkb(&[square(0., 0., 2., 4.), square(4.2, 0., 6., 4.)]),
        )
        .unwrap();
        let owner = vec![0; 24];
        let sa = prepare(&file, 2, &grid(), &owner, None, &pool()).unwrap();
        assert_eq!(sa.pixels.len(), 16);
        assert!(sa.pixels.iter().all(|&p| matches!(p % 6, 0 | 1 | 4 | 5)));
        assert_eq!(sa.labels[0], 0);
        assert_eq!(*sa.labels.last().unwrap(), 1);
        // The AOI keeps only the top two rows.
        let aoi = d.join("aoi.wkb");
        fs::write(&aoi, polygon_wkb(&[square(0., 2., 6., 4.)])).unwrap();
        let mask = crate::aoi::mask(&aoi, grid().geo_transform, [0, 0, 6, 4]).unwrap();
        let clipped = prepare(&file, 2, &grid(), &owner, Some(&mask), &pool()).unwrap();
        assert_eq!(clipped.pixels.len(), 8);
        assert!(clipped.pixels.iter().all(|&p| p < 12));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn overlaps_are_refused_not_ordered() {
        let d = scratch("overlap");
        let file = d.join("sa.wkb");
        fs::write(
            &file,
            polygon_wkb(&[square(0., 0., 3., 4.), square(2., 0., 6., 4.)]),
        )
        .unwrap();
        let err = prepare(&file, 2, &grid(), &[0; 24], None, &pool()).unwrap_err();
        assert_eq!(err.kind(), "unsupported");
        // Touching edges share no pixel centre and are accepted.
        fs::write(
            &file,
            polygon_wkb(&[square(0., 0., 3., 4.), square(3., 0., 6., 4.)]),
        )
        .unwrap();
        assert_eq!(
            prepare(&file, 2, &grid(), &[0; 24], None, &pool())
                .unwrap()
                .pixels
                .len(),
            24
        );
        // A storage-area pixel owned by a 2D cell is refused.
        let mut owner = vec![0; 24];
        owner[7] = 1;
        let err = prepare(&file, 2, &grid(), &owner, None, &pool()).unwrap_err();
        assert_eq!(err.kind(), "unsupported");
        // Count must match the file exactly.
        assert!(prepare(&file, 1, &grid(), &[0; 24], None, &pool()).is_err());
        assert!(prepare(&file, 0, &grid(), &[0; 24], None, &pool()).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn level_pool_uses_native_binary32_plot_order() {
        let sa = StorageAreaPixels {
            pixels: vec![0, 1, 2, 3, 4],
            labels: vec![0, 0, 0, 1, 1],
            ground: vec![1000.0, 1000.0, f32::NAN, 10.0, 100000.0],
            count: 2,
        };
        let pool_a = f32::from_bits(0x447a0010); // 1000.0 + 2 ulp: >= 1000 + 0.001 in f32
        let mut depth = vec![f32::NAN; 6];
        let mut wse = depth.clone();
        let visible = apply(&sa, &[pool_a, 100000.0], 0.0, &mut depth, &mut wse).unwrap();
        assert_eq!(visible, 4);
        assert_eq!(depth[0].to_bits(), (pool_a - 1000.0).to_bits());
        assert!(depth[0] < 0.001); // no post-subtraction cutoff
        assert_eq!(wse[1], pool_a);
        assert!(depth[2].is_nan()); // nodata terrain stays dry
        assert_eq!(depth[3], 99990.0);
        assert_eq!(depth[4], 0.0); // terrain + tolerance rounds back to terrain
        assert!(depth[5].is_nan()); // not a storage-area pixel
        // Below the tolerance stays dry.
        let mut depth = vec![f32::NAN; 6];
        let mut wse = depth.clone();
        let below = f32::from_bits(0x447a000f);
        apply(&sa, &[below, 0.0], 0.0, &mut depth, &mut wse).unwrap();
        assert!(depth[0].is_nan() && depth[3].is_nan());
        // A horizontal strict depth cutoff applies to pools as to 2D pixels.
        let mut depth = vec![f32::NAN; 6];
        let mut wse = depth.clone();
        let visible = apply(&sa, &[pool_a, 100000.0], 1.0, &mut depth, &mut wse).unwrap();
        assert_eq!(visible, 1);
        assert!(depth[0].is_nan() && depth[4].is_nan());
        assert_eq!(depth[3], 99990.0);
        // Already-rendered pixels and wrong value counts are internal/invalid errors.
        let mut depth = vec![1.0; 6];
        assert!(apply(&sa, &[pool_a, 0.0], 0.0, &mut depth, &mut wse.clone()).is_err());
        assert!(apply(&sa, &[pool_a], 0.0, &mut [f32::NAN; 6], &mut [f32::NAN; 6]).is_err());
    }

    #[test]
    fn values_are_length_checked_and_finite() {
        let d = scratch("values");
        let file = d.join("v.bin");
        fs::write(
            &file,
            [1.0_f32.to_le_bytes(), 2.0_f32.to_le_bytes()].concat(),
        )
        .unwrap();
        assert_eq!(values(&file, 2).unwrap(), vec![1.0, 2.0]);
        assert!(values(&file, 3).is_err());
        fs::write(&file, f32::NAN.to_le_bytes()).unwrap();
        assert!(values(&file, 1).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn parallel_scanline_matches_terrio_ownership_bit_for_bit() {
        let d = scratch("terrio-parity");
        let file = d.join("sa.wkb");
        // Concave L-shape + tilted triangle on a fractional geotransform
        let gt = [1000.37, 2.5, 0.0, 5000.71, 0.0, -2.5];
        let mut wkb = Vec::new();
        let make_poly = |pts: &[[f64; 2]]| {
            let mut b = vec![1_u8];
            b.extend(3_u32.to_le_bytes());
            b.extend(1_u32.to_le_bytes());
            b.extend((pts.len() as u32).to_le_bytes());
            for p in pts {
                b.extend(p[0].to_le_bytes());
                b.extend(p[1].to_le_bytes());
            }
            b
        };
        let to_world = |px: f64, py: f64| [gt[0] + px * gt[1], gt[3] + py * gt[5]];
        let poly1 = make_poly(&[
            to_world(3.2, 4.1),
            to_world(45.8, 4.1),
            to_world(45.8, 19.5),
            to_world(21.3, 19.5),
            to_world(21.3, 52.7),
            to_world(3.2, 52.7),
            to_world(3.2, 4.1),
        ]);
        let poly2 = make_poly(&[
            to_world(55.0, 10.5),
            to_world(110.2, 23.8),
            to_world(72.4, 91.1),
            to_world(55.0, 10.5),
        ]);
        for p in [&poly1, &poly2] {
            wkb.extend((p.len() as u32).to_le_bytes());
            wkb.extend(p);
        }
        fs::write(&file, &wkb).unwrap();
        let g = Grid {
            geo_transform: gt,
            cols: 128,
            rows: 100,
            crs: Default::default(),
        };
        let pool = pool();
        let layer = crate::ownership::load(&file, 2, true).unwrap();
        let expected = pool
            .install(|| crate::ownership::burn(layer, g.clone()))
            .unwrap();
        let actual = prepare(&file, 2, &g, &vec![0; 128 * 100], None, &pool).unwrap();
        let mut rebuilt = vec![0_u32; 128 * 100];
        for (&p, &lbl) in actual.pixels.iter().zip(&actual.labels) {
            rebuilt[p] = lbl + 1;
        }
        assert_eq!(rebuilt, expected);
        fs::remove_dir_all(d).unwrap();
    }
}
