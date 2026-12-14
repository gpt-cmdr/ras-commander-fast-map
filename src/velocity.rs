//! RAS Mapper velocity reconstruction (`rasmapper-sloping-velocity/0`).
//!
//! Used by sloping mapping requests that select velocity or derived products.
//! It reproduces the native structure of RAS Mapper's stored-map velocity:
//!
//! 1. face classification: the sloping face water surfaces already used by the
//!    WSE renderer (`Mesh::reconstruct`); "connected" excludes `None`/`Levee`;
//! 2. face vectors, per cell side: the face's normal velocity plus a tangential
//!    component from an unweighted least-squares fit of the face and its two
//!    ring neighbours in that cell (only when a neighbour is connected); a
//!    connected face takes the mean of its two sides;
//! 3. corner vectors, per vertex and hydraulically connected arc: the
//!    inverse-length weighted mean of the arc's face vectors (zero when every
//!    incident face is dry on both sides);
//! 4. pixel: the cell-face sloping donated weights applied to the corner and
//!    face vectors in binary32, magnitude `sqrt(x*x + y*y)`.
//!
//! Max velocity uses `Maximum Face Velocity` and maximum WSE as one profile.
//! Velocity values do not depend on the WSE render mode; the selected depth
//! controls their valid mask. Qualification limits are recorded by [`method_record`].
use crate::{
    MapError,
    sloping::{CellStencil, Corner, FaceWater, Mesh, WeightScratch},
};
use rayon::prelude::*;

pub const METHOD_ID: &str = "rasmapper-sloping-velocity/0";

pub fn method_record() -> serde_json::Value {
    serde_json::json!({
        "method_id": METHOD_ID,
        "product": "velocity magnitude (ft/s or m/s), RAS Mapper stored-map rule, independent of the WSE render mode",
        "inputs": "per mesh: HDF face normals with polyline face lengths; per profile: face-normal velocities (Max: summary Maximum Face Velocity) and the cell WSE already supplied",
        "faces": "normal velocity plus a tangential component from an unweighted least-squares fit of the face and its two ring neighbours in each cell (when a neighbour is hydraulically connected); connected faces take the mean of both sides",
        "corners": "inverse polyline-length weighted mean of the face vectors over each hydraulically connected arc; zero where every incident face is dry",
        "pixels": "cell-face sloping donated weights in binary32, native donation history replayed in source-tile order; drawn where the clipping depth > 0",
        "source_grid_arithmetic": "full-source extent and per-tile coordinate rounding, with normalized row stepping for square cells, on square terrain pixels and square source tiles; other supported layouts retain the legacy Rust point-coordinate path",
        "clipping_depth": "velocity_depth: rendered (this request's render mode, default) or horizontal (cell-constant WSE, RAS Mapper's horizontal render); RAS Mapper clips velocity with the depth of the active render mode and its values do not depend on it",
        "qualified": "native HEC-RAS 7.0.1: Davis p02 sloping Max, complete masks and Float32 bits exact (22,041 valid pixels) on the original 256-square source tile lattice; historical BaldEagleCrkMulti2D bridges p05, dam-break p07 2D cells and Spring Creek AOI gates predate the source-grid arithmetic fix and await fixture recheck",
        "derived": {
            "method_id": DERIVED_METHOD_ID,
            "products": DERIVED,
            "depth_x_velocity": "d * v (binary32)",
            "depth_x_velocity_squared": "(d * v) * v (binary32)",
            "froude": "float32(v / sqrt(float32(g * d))), g the float32 gravity constant (32.174 US, 9.80665 SI)",
            "pixels": "where the clipping depth and velocity are both drawn",
            "max": "reduce_max: pixelwise maximum over every profile of the request (RAS Mapper's Max for these products: per output time, then max; the valid area is the union)"
        },
        "not_rendered": "storage areas, 1D, shear stress"
    })
}

pub const DERIVED_METHOD_ID: &str = "rasmapper-depth-velocity-products/1";
/// slopingPretty (cell-face stencil) velocity, per-time D x V, D x V^2 and
/// Froude, and their `reduce_max/1` Max, with any `ShallowBehaviorMode` and
/// `UseDepthWeightedFaces`: RAS Mapper clips velocity with the rendered depth of
/// the same options (`depth > 0`), so the mask is the slopingPretty depth mask.
/// Qualified against native HEC-RAS 7.0.1 stored maps (0 mask, 0 bit differences).
pub const WITH_FACES_METHOD_ID: &str = "rasmapper-with-faces-velocity-derived/1";
/// Derived products, in stream/output order.
pub const DERIVED: [&str; 3] = ["depth_x_velocity", "depth_x_velocity_squared", "froude"];

/// Depth that clips velocity and feeds the derived products.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub enum VelocityDepth {
    /// The request's rendered depth (its render mode).
    #[default]
    #[serde(rename = "rendered")]
    Rendered,
    /// RAS Mapper's horizontal render: the owning cell's WSE over terrain.
    #[serde(rename = "horizontal")]
    Horizontal,
}

/// Horizontal (cell-constant) depth of each window pixel from the cell WSE
/// the request supplies: RAS Mapper's horizontal render skips cells with
/// `wse <= minimum + 0.001` (float32), then applies the native plot test.
pub fn horizontal_depth(
    window: &crate::sloping::RasterWindow<'_>,
    meshes: &[Mesh],
    cell_values: &[Vec<f32>],
) -> Result<Vec<f32>, MapError> {
    let mut depth = vec![f32::NAN; window.owner.len()];
    for (i, d) in depth.iter_mut().enumerate() {
        let label = window.owner[i] as usize;
        if label == 0 {
            continue;
        }
        let [m, cell] = window.owner_cells[label - 1];
        let value = *cell_values
            .get(m)
            .and_then(|v| v.get(cell))
            .ok_or_else(|| MapError::Internal("horizontal depth cell".into()))?;
        let wet = value > meshes[m].cells[cell].minimum + 0.001_f32;
        if !wet {
            continue;
        }
        if let Some(delta) = crate::horizontal::plot(value, window.terrain[i])? {
            *d = delta;
        }
    }
    Ok(depth)
}

/// Pixel-independent horizontal clipping inside the caller's bounded pool.
/// Cell and pixel arithmetic is identical to [`horizontal_depth`].
pub fn horizontal_depth_in_pool(
    window: &crate::sloping::RasterWindow<'_>,
    meshes: &[Mesh],
    cell_values: &[Vec<f32>],
    pool: &rayon::ThreadPool,
) -> Result<Vec<f32>, MapError> {
    let mut depth = vec![f32::NAN; window.owner.len()];
    pool.install(|| {
        depth
            .par_iter_mut()
            .enumerate()
            .try_for_each(|(i, d)| -> Result<(), MapError> {
                let label = window.owner[i] as usize;
                if label == 0 {
                    return Ok(());
                }
                let [m, cell] = window.owner_cells[label - 1];
                let value = *cell_values
                    .get(m)
                    .and_then(|v| v.get(cell))
                    .ok_or_else(|| MapError::Internal("horizontal depth cell".into()))?;
                if value > meshes[m].cells[cell].minimum + 0.001_f32
                    && let Some(delta) = crate::horizontal::plot(value, window.terrain[i])?
                {
                    *d = delta;
                }
                Ok(())
            })
    })?;
    Ok(depth)
}

/// One derived product from a pixel's depth and velocity (`None` if unknown).
pub fn derived(name: &str, depth: f32, velocity: f32, gravity: f32) -> Option<f32> {
    match name {
        "depth_x_velocity" => Some(depth_x_velocity(depth, velocity)),
        "depth_x_velocity_squared" => Some(depth_x_velocity_squared(depth, velocity)),
        "froude" => Some(froude(depth, velocity, gravity)),
        _ => None,
    }
}

fn derive_kind(name: &str) -> Option<crate::simd::DerivedKind> {
    match name {
        "depth_x_velocity" => Some(crate::simd::DerivedKind::DepthXVelocity),
        "depth_x_velocity_squared" => Some(crate::simd::DerivedKind::DepthXVelocitySquared),
        "froude" => Some(crate::simd::DerivedKind::Froude),
        _ => None,
    }
}

fn derive_pixels_simd(
    kind: crate::simd::DerivedKind,
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
) -> Vec<f32> {
    let n = depth.len().min(velocity.len());
    let mut out = vec![f32::NAN; n];
    crate::simd::derive_product_chunk(kind, &depth[..n], &velocity[..n], gravity, &mut out);
    out
}

fn derive_pixels_parallel_simd(
    kind: crate::simd::DerivedKind,
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
) -> Vec<f32> {
    let n = depth.len().min(velocity.len());
    let mut out = vec![f32::NAN; n];
    const CHUNK: usize = 32768;
    out.par_chunks_mut(CHUNK)
        .zip(depth[..n].par_chunks(CHUNK))
        .zip(velocity[..n].par_chunks(CHUNK))
        .for_each(|((o, d), v)| {
            crate::simd::derive_product_chunk(kind, d, v, gravity, o);
        });
    out
}

/// Derived products inside the existing request pool. Runtime-dispatched SIMD
/// preserves exact scalar IEEE-754 operation order (`0 ULP` bitwise parity).
pub fn derive_all_in_pool(
    names: &[String],
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
    pool: &rayon::ThreadPool,
) -> Result<Vec<Vec<f32>>, MapError> {
    pool.install(|| {
        names
            .iter()
            .map(|name| {
                if let Some(kind) = derive_kind(name) {
                    Ok(derive_pixels_parallel_simd(kind, depth, velocity, gravity))
                } else {
                    // Keep the public helper's historical all-nodata/unknown-name behavior.
                    derive_all(std::slice::from_ref(name), depth, velocity, gravity)
                        .map(|mut products| products.remove(0))
                }
            })
            .collect()
    })
}

/// Fused single-pass derived-product max reduction inside `pool` with zero
/// intermediate full-grid allocations (`0 ULP` bit-identical to `derive_all_in_pool`
/// followed by `accumulate_max_in_pool`).
pub fn accumulate_derived_max_in_pool(
    names: &[String],
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
    maxima: &mut [Vec<f32>],
    pool: &rayon::ThreadPool,
) -> Result<(), MapError> {
    if names.len() != maxima.len() {
        return Err(MapError::Internal("derived maxima count mismatch".into()));
    }
    let mut dv_idx = None;
    let mut dv2_idx = None;
    let mut fr_idx = None;
    for (idx, name) in names.iter().enumerate() {
        match name.as_str() {
            "depth_x_velocity" if dv_idx.is_none() => dv_idx = Some(idx),
            "depth_x_velocity_squared" if dv2_idx.is_none() => dv2_idx = Some(idx),
            "froude" if fr_idx.is_none() => fr_idx = Some(idx),
            _ => {
                // Fallback for unknown or duplicate names (preserves exact error semantics).
                let derived = derive_all_in_pool(names, depth, velocity, gravity, pool)?;
                for (acc, vals) in maxima.iter_mut().zip(&derived) {
                    accumulate_max_in_pool(acc, vals, pool);
                }
                return Ok(());
            }
        }
    }
    let n = depth.len().min(velocity.len());
    const CHUNK: usize = 32768;
    // Borrow distinct output slices cleanly without unsafe by splitting `maxima`
    // into per-product parallel chunk iterators when present.
    let mut dv_buf = dv_idx.map(|i| std::mem::take(&mut maxima[i]));
    let mut dv2_buf = dv2_idx.map(|i| std::mem::take(&mut maxima[i]));
    let mut fr_buf = fr_idx.map(|i| std::mem::take(&mut maxima[i]));
    pool.install(|| {
        let num_chunks = n.div_ceil(CHUNK);
        let mut dv_chunks: Vec<&mut [f32]> = dv_buf
            .as_deref_mut()
            .map(|s| s[..n].chunks_mut(CHUNK).collect())
            .unwrap_or_default();
        let mut dv2_chunks: Vec<&mut [f32]> = dv2_buf
            .as_deref_mut()
            .map(|s| s[..n].chunks_mut(CHUNK).collect())
            .unwrap_or_default();
        let mut fr_chunks: Vec<&mut [f32]> = fr_buf
            .as_deref_mut()
            .map(|s| s[..n].chunks_mut(CHUNK).collect())
            .unwrap_or_default();
        // Pack mutable chunk refs into a single vec of tuples for clean parallel dispatch.
        type ChunkTask<'a> = (
            usize,
            Option<&'a mut [f32]>,
            Option<&'a mut [f32]>,
            Option<&'a mut [f32]>,
        );
        let mut tasks: Vec<ChunkTask<'_>> = Vec::with_capacity(num_chunks);
        let mut dv_it = dv_chunks.drain(..);
        let mut dv2_it = dv2_chunks.drain(..);
        let mut fr_it = fr_chunks.drain(..);
        for c in 0..num_chunks {
            tasks.push((c, dv_it.next(), dv2_it.next(), fr_it.next()));
        }
        tasks.into_par_iter().for_each(|(c, dv_c, dv2_c, fr_c)| {
            let start = c * CHUNK;
            let end = (start + CHUNK).min(n);
            crate::simd::accumulate_derived_max_fused_chunk(
                &depth[start..end],
                &velocity[start..end],
                gravity,
                dv_c,
                dv2_c,
                fr_c,
            );
        });
    });
    if let (Some(i), Some(buf)) = (dv_idx, dv_buf) {
        maxima[i] = buf;
    }
    if let (Some(i), Some(buf)) = (dv2_idx, dv2_buf) {
        maxima[i] = buf;
    }
    if let (Some(i), Some(buf)) = (fr_idx, fr_buf) {
        maxima[i] = buf;
    }
    Ok(())
}

/// Derived product arrays, NaN where depth or velocity is not drawn.
pub fn derive_all(
    names: &[String],
    depth: &[f32],
    velocity: &[f32],
    gravity: f32,
) -> Result<Vec<Vec<f32>>, MapError> {
    names
        .iter()
        .map(|name| {
            // Choose the operation once per frame, before the pixel loop.
            if let Some(kind) = derive_kind(name) {
                return Ok(derive_pixels_simd(kind, depth, velocity, gravity));
            }
            // Preserve the public helper's existing unknown-name error behavior.
            depth
                .iter()
                .zip(velocity)
                .map(|(&d, &v)| {
                    if d.is_nan() || v.is_nan() {
                        Ok(f32::NAN)
                    } else {
                        derived(name, d, v, gravity)
                            .ok_or_else(|| MapError::Invalid(format!("unknown product {name}")))
                    }
                })
                .collect()
        })
        .collect()
}

/// Pixelwise maximum into `acc` (NaN = not drawn; the valid area is the union).
pub fn accumulate_max(acc: &mut [f32], values: &[f32]) {
    crate::simd::accumulate_max_chunk(acc, values);
}

/// Independent pixels only; profile ordering and NaN/signed-zero ties remain
/// those of [`accumulate_max`]. Uses no pool beyond the supplied request pool.
pub fn accumulate_max_in_pool(acc: &mut [f32], values: &[f32], pool: &rayon::ThreadPool) {
    let n = acc.len().min(values.len());
    const CHUNK: usize = 32768;
    pool.install(|| {
        acc[..n]
            .par_chunks_mut(CHUNK)
            .zip(values[..n].par_chunks(CHUNK))
            .for_each(|(a, v)| crate::simd::accumulate_max_chunk(a, v));
    });
}

/// Face geometry the native velocity stencils need: HDF `Faces NormalUnitVector
/// and Length` (unit normal from cell A to cell B, and face length).
#[derive(Clone, Copy, Debug)]
pub struct FaceNormal {
    pub normal: [f32; 2],
    pub length: f32,
}

/// 2 x 2 normal-equation accumulator, solved by its scaled inverse (binary32).
#[derive(Clone, Copy, Default)]
struct Coef {
    a11: f32,
    a12: f32,
    a22: f32,
    count: usize,
}

impl Coef {
    fn add(&mut self, n: [f32; 2], w: f32) {
        self.a11 += n[0] * n[0] * w;
        self.a12 += n[0] * n[1] * w;
        self.a22 += n[1] * n[1] * w;
        self.count += 1;
    }
    /// Scaled inverse through one binary32 reciprocal of the determinant.
    fn complete(&mut self) {
        let determinant = self.a11 * self.a22 - self.a12 * self.a12;
        // Collinear face normals have no two-dimensional inverse. Native
        // reconstruction uses the number of contributing faces in this case,
        // including for weighted coefficients.
        if determinant == 0.0 {
            assert!(self.count > 0, "velocity coefficient matrix has no inputs");
            self.a11 = 1.0 / self.count as f32;
            self.a12 = 0.0;
            self.a22 = self.a11;
            return;
        }
        let inverse = 1.0 / determinant;
        self.a11 *= inverse;
        self.a12 *= inverse;
        self.a22 *= inverse;
    }
    fn solve(&self, bx: f32, by: f32) -> [f32; 2] {
        [
            self.a22 * bx - self.a12 * by,
            (0.0 - self.a12) * bx + self.a11 * by,
        ]
    }
}

/// Reconstructed node vectors of one profile.
pub struct Nodes {
    /// Per face: vector on the cell-A side and on the cell-B side.
    pub faces: Vec<[[f32; 2]; 2]>,
    /// Per vertex and incident-face slot: the hydraulically connected arc vector.
    pub corners: Vec<Vec<[f32; 2]>>,
}

/// Hydraulically connected arc of `slot` around a corner: (start, end) slots.
fn arc(corner: &Corner, slot: usize, connected: impl Fn(usize) -> bool) -> (usize, usize) {
    let mut end = slot;
    loop {
        end = corner.ccw[end];
        if !(connected(corner.faces[end]) && end != slot) {
            break;
        }
    }
    let mut start = slot;
    if start != end {
        while connected(corner.faces[start]) {
            start = corner.cw[start];
        }
    }
    (start, end)
}

/// Face vectors (C stencil) and corner vectors (inverse-length weighted least
/// squares over each hydraulically connected arc), from face-normal velocities.
/// `cell_faces` lists each cell's faces in ring order (as the stencils do).
pub fn reconstruct(
    mesh: &Mesh,
    cell_faces: &[Vec<usize>],
    water: &[FaceWater],
    normals: &[FaceNormal],
    velocity: &[f32],
) -> Result<Nodes, MapError> {
    let nf = mesh.faces.len();
    if water.len() != nf
        || normals.len() != nf
        || velocity.len() != nf
        || cell_faces.len() != mesh.cells.len()
    {
        return Err(MapError::Invalid("velocity input dimensions".into()));
    }
    let connected = |f: usize| water[f].connection.connected();
    // Neighbouring faces of `face` within `cell`: (clockwise, counter-clockwise).
    let neighbours = |cell: usize, face: usize| -> Option<(usize, usize)> {
        let ring = &cell_faces[cell];
        let i = ring.iter().position(|&f| f == face)?;
        let n = ring.len();
        // Rings are counter-clockwise: the next face is the counter-clockwise one.
        Some((ring[(i + n - 1) % n], ring[(i + 1) % n]))
    };
    let side = |cell: usize, f: usize| -> [f32; 2] {
        let n = normals[f].normal;
        let u = velocity[f];
        let Some((cw, ccw)) = neighbours(cell, f) else {
            return [u * n[0], u * n[1]];
        };
        let mut coef = Coef::default();
        coef.add(normals[cw].normal, 1.0);
        coef.add(normals[ccw].normal, 1.0);
        coef.add(n, 1.0);
        coef.complete();
        let t = [n[1], -n[0]];
        let mut along = 0.0_f32;
        if connected(cw) || connected(ccw) {
            let mut bx = normals[cw].normal[0] * velocity[cw];
            let mut by = normals[cw].normal[1] * velocity[cw];
            bx += normals[ccw].normal[0] * velocity[ccw];
            by += normals[ccw].normal[1] * velocity[ccw];
            bx += n[0] * u;
            by += n[1] * u;
            let v = coef.solve(bx, by);
            along = v[0] * t[0] + v[1] * t[1];
        }
        [u * n[0] + along * t[0], u * n[1] + along * t[1]]
    };
    let faces: Vec<[[f32; 2]; 2]> = mesh
        .faces
        .iter()
        .enumerate()
        .map(|(f, face)| {
            let a = side(face.cells[0], f);
            let b = side(face.cells[1], f);
            if connected(f) {
                let m = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
                [m, m]
            } else {
                [a, b]
            }
        })
        .collect();
    let inverse_length = |f: usize| 1.0_f32 / normals[f].length;
    let corners = mesh
        .corners
        .iter()
        .enumerate()
        .map(|(vertex, corner)| {
            let k = corner.faces.len();
            if corner
                .faces
                .iter()
                .all(|&f| water[f].values == [crate::sloping::NODATA; 2])
            {
                return vec![[0.0, 0.0]; k];
            }
            // Side of face f that starts (true) or ends at this vertex.
            let at_a = |f: usize| mesh.faces[f].vertices[0] == vertex;
            (0..k)
                .map(|slot| {
                    let (start, end) = arc(corner, slot, connected);
                    let (mut x, mut y, mut total) = (0.0_f32, 0.0_f32, 0.0_f32);
                    let mut i = start;
                    loop {
                        let f = corner.faces[i];
                        let w = inverse_length(f);
                        let v = if i == start && !at_a(f) {
                            faces[f][1]
                        } else {
                            faces[f][0]
                        };
                        x += v[0] * w;
                        y += v[1] * w;
                        total += w;
                        i = corner.ccw[i];
                        if i == end {
                            break;
                        }
                    }
                    let f = corner.faces[end];
                    if !connected(f) {
                        let w = inverse_length(f);
                        let v = if at_a(f) { faces[f][1] } else { faces[f][0] };
                        x += v[0] * w;
                        y += v[1] * w;
                        total += w;
                    }
                    [x / total, y / total]
                })
                .collect()
        })
        .collect();
    Ok(Nodes { faces, corners })
}

#[derive(Clone, Copy)]
struct FaceSideGeom {
    neighbours: Option<(usize, usize)>,
    coef: Coef,
}

/// Static mesh-level geometry cache for velocity reconstruction: precomputes
/// each face's ring neighbours, 2x2 least-squares inverse (`Coef`), and
/// inverse face polyline lengths once per mesh instead of once per timestep.
pub(crate) struct VelocityMeshCache {
    sides: Vec<[FaceSideGeom; 2]>,
    inv_length: Vec<f32>,
}

impl VelocityMeshCache {
    pub(crate) fn prepare(
        mesh: &Mesh,
        stencils: &[Option<CellStencil>],
        normals: &[FaceNormal],
        pool: &rayon::ThreadPool,
    ) -> Result<Self, MapError> {
        let nf = mesh.faces.len();
        if normals.len() != nf || stencils.len() != mesh.cells.len() {
            return Err(MapError::Invalid("velocity input dimensions".into()));
        }
        let cell_faces: Vec<Vec<usize>> = stencils
            .iter()
            .map(|s| s.as_ref().map_or_else(Vec::new, |s| s.face_ids().collect()))
            .collect();
        let make_side = |cell: usize, f: usize| -> FaceSideGeom {
            let ring = &cell_faces[cell];
            let Some(pos) = ring.iter().position(|&id| id == f) else {
                return FaceSideGeom {
                    neighbours: None,
                    coef: Coef::default(),
                };
            };
            let n = ring.len();
            let cw = ring[(pos + n - 1) % n];
            let ccw = ring[(pos + 1) % n];
            let mut coef = Coef::default();
            coef.add(normals[cw].normal, 1.0);
            coef.add(normals[ccw].normal, 1.0);
            coef.add(normals[f].normal, 1.0);
            coef.complete();
            FaceSideGeom {
                neighbours: Some((cw, ccw)),
                coef,
            }
        };
        let sides: Vec<[FaceSideGeom; 2]> = pool.install(|| {
            mesh.faces
                .par_iter()
                .enumerate()
                .map(|(f, face)| [make_side(face.cells[0], f), make_side(face.cells[1], f)])
                .collect()
        });
        let inv_length: Vec<f32> = normals.iter().map(|n| 1.0_f32 / n.length).collect();
        Ok(Self { sides, inv_length })
    }
}

/// Parallel cached velocity node reconstruction (`0 ULP` bit-identical to [`reconstruct`]).
pub(crate) fn reconstruct_cached(
    mesh: &Mesh,
    cache: &VelocityMeshCache,
    water: &[FaceWater],
    normals: &[FaceNormal],
    velocity: &[f32],
    pool: &rayon::ThreadPool,
) -> Result<Nodes, MapError> {
    let nf = mesh.faces.len();
    if water.len() != nf || normals.len() != nf || velocity.len() != nf || cache.sides.len() != nf {
        return Err(MapError::Invalid("velocity input dimensions".into()));
    }
    let connected = |f: usize| water[f].connection.connected();
    let eval_side = |geom: FaceSideGeom, f: usize| -> [f32; 2] {
        let n = normals[f].normal;
        let u = velocity[f];
        let Some((cw, ccw)) = geom.neighbours else {
            return [u * n[0], u * n[1]];
        };
        let t = [n[1], -n[0]];
        let mut along = 0.0_f32;
        if connected(cw) || connected(ccw) {
            let mut bx = normals[cw].normal[0] * velocity[cw];
            let mut by = normals[cw].normal[1] * velocity[cw];
            bx += normals[ccw].normal[0] * velocity[ccw];
            by += normals[ccw].normal[1] * velocity[ccw];
            bx += n[0] * u;
            by += n[1] * u;
            let v = geom.coef.solve(bx, by);
            along = v[0] * t[0] + v[1] * t[1];
        }
        [u * n[0] + along * t[0], u * n[1] + along * t[1]]
    };
    let (faces, corners) = pool.install(|| {
        let faces: Vec<[[f32; 2]; 2]> = (0..nf)
            .into_par_iter()
            .map(|f| {
                let s = cache.sides[f];
                let a = eval_side(s[0], f);
                let b = eval_side(s[1], f);
                if connected(f) {
                    let m = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
                    [m, m]
                } else {
                    [a, b]
                }
            })
            .collect();
        let corners: Vec<Vec<[f32; 2]>> = mesh
            .corners
            .par_iter()
            .enumerate()
            .map(|(vertex, corner)| {
                let k = corner.faces.len();
                if corner
                    .faces
                    .iter()
                    .all(|&f| water[f].values == [crate::sloping::NODATA; 2])
                {
                    return vec![[0.0, 0.0]; k];
                }
                let at_a = |f: usize| mesh.faces[f].vertices[0] == vertex;
                (0..k)
                    .map(|slot| {
                        let (start, end) = arc(corner, slot, connected);
                        let (mut x, mut y, mut total) = (0.0_f32, 0.0_f32, 0.0_f32);
                        let mut i = start;
                        loop {
                            let f = corner.faces[i];
                            let w = cache.inv_length[f];
                            let v = if i == start && !at_a(f) {
                                faces[f][1]
                            } else {
                                faces[f][0]
                            };
                            x += v[0] * w;
                            y += v[1] * w;
                            total += w;
                            i = corner.ccw[i];
                            if i == end {
                                break;
                            }
                        }
                        let f = corner.faces[end];
                        if !connected(f) {
                            let w = cache.inv_length[f];
                            let v = if at_a(f) { faces[f][1] } else { faces[f][0] };
                            x += v[0] * w;
                            y += v[1] * w;
                            total += w;
                        }
                        [x / total, y / total]
                    })
                    .collect()
            })
            .collect();
        (faces, corners)
    });
    Ok(Nodes { faces, corners })
}

/// Velocity magnitude at `point` inside `stencil`'s cell `cell`.
pub fn pixel(
    stencil: &CellStencil,
    cell: usize,
    mesh: &Mesh,
    nodes: &Nodes,
    point: [f64; 2],
    scratch: &mut WeightScratch,
) -> Result<f32, MapError> {
    let weights = stencil.donated_weights(point, scratch)?;
    Ok(paint(stencil, cell, mesh, nodes, weights))
}

fn paint(stencil: &CellStencil, cell: usize, mesh: &Mesh, nodes: &Nodes, weights: &[f32]) -> f32 {
    let n = weights.len() / 2;
    let (mut x, mut y) = (0.0_f32, 0.0_f32);
    for (w, [vertex, slot]) in weights[..n].iter().zip(stencil.corner_slots()) {
        let v = nodes.corners[vertex][slot];
        x += v[0] * w;
        y += v[1] * w;
    }
    for (w, f) in weights[n..].iter().zip(stencil.face_ids()) {
        let v = nodes.faces[f][usize::from(mesh.faces[f].cells[0] != cell)];
        x += v[0] * w;
        y += v[1] * w;
    }
    (f64::from(x * x + y * y)).sqrt() as f32
}

/// Native donation history: RAS Mapper computes a cell's donated weights in
/// source-tile raster order, keeping the clockwise/counter-clockwise donation
/// scratch between points and clearing it every 256 points. Replays one cell
/// whose clipped weights expose that state; returns (window index, velocity).
#[allow(clippy::too_many_arguments)]
pub(crate) fn replay_cell(
    stencil: &CellStencil,
    cell: usize,
    mesh: &Mesh,
    nodes: &Nodes,
    source_transform: [f64; 6],
    tile: [usize; 2],
    window: [usize; 4],
) -> Result<Vec<(usize, f32)>, MapError> {
    replay_cell_on_lattice(
        stencil,
        cell,
        mesh,
        nodes,
        source_transform,
        tile,
        window,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn replay_cell_on_lattice(
    stencil: &CellStencil,
    cell: usize,
    mesh: &Mesh,
    nodes: &Nodes,
    source_transform: [f64; 6],
    tile: [usize; 2],
    window: [usize; 4],
    lattice: Option<SourceLattice>,
) -> Result<Vec<(usize, f32)>, MapError> {
    let ring = &stencil.physical_ring;
    if ring.is_empty() {
        return Err(MapError::Unsupported(
            "velocity donation replay needs the cell perimeter".into(),
        ));
    }
    let gt = source_transform;
    let [tw, th] = tile;
    let [col, row, width, height] = window;
    let fold = |axis: usize, f: fn(f64, f64) -> f64, start: f64| {
        ring.iter().map(|p| p[axis]).fold(start, f)
    };
    let (minx, maxx) = (
        fold(0, f64::min, f64::INFINITY),
        fold(0, f64::max, f64::NEG_INFINITY),
    );
    let (miny, maxy) = (
        fold(1, f64::min, f64::INFINITY),
        fold(1, f64::max, f64::NEG_INFINITY),
    );
    let c0 = (((minx - gt[0]) / gt[1]).floor() as i64)
        .max(col as i64)
        .max(0) as usize;
    let c1 = (((maxx - gt[0]) / gt[1]).ceil() as i64)
        .min((col + width) as i64)
        .max(0) as usize;
    let r0 = (((maxy - gt[3]) / gt[5]).floor() as i64)
        .max(row as i64)
        .max(0) as usize;
    let r1 = (((miny - gt[3]) / gt[5]).ceil() as i64)
        .min((row + height) as i64)
        .max(0) as usize;
    let mut output = Vec::new();
    if c0 >= c1 || r0 >= r1 {
        return Ok(output);
    }
    for ty in r0 / th..=(r1 - 1) / th {
        for tx in c0 / tw..=(c1 - 1) / tw {
            let mut tile_gt = [
                gt[0] + (tx * tw) as f64 * gt[1],
                gt[1],
                0.,
                gt[3] + (ty * th) as f64 * gt[5],
                0.,
                gt[5],
            ];
            if let Some(lattice) = lattice {
                tile_gt = lattice.tile_transform(tx, ty);
            }
            let owned = crate::ownership::burn_ring(
                ring,
                terrio::ops::rasterize::Grid {
                    geo_transform: tile_gt,
                    cols: tw,
                    rows: th,
                    crs: Default::default(),
                },
            )?;
            let mut scratch = WeightScratch::new(stencil.corner_slots().count());
            let mut native_index = 0;
            for (i, &inside) in owned.iter().enumerate() {
                if inside == 0 {
                    continue;
                }
                if native_index % 256 == 0 {
                    scratch.clear_donation_history();
                }
                native_index += 1;
                let point = [
                    tile_gt[0] + (i % tw) as f64 * gt[1] + 0.5 * gt[1],
                    tile_gt[3] + (i / tw) as f64 * gt[5] + 0.5 * gt[5],
                ];
                let point = lattice.map_or(point, |_| {
                    [
                        tile_gt[0] + ((i % tw) as f64 + 0.5) * tile_gt[1],
                        tile_gt[3] + ((i / tw) as f64 + 0.5) * tile_gt[5],
                    ]
                });
                let weights = stencil.donated_weights_with_history(point, &mut scratch, true)?;
                let (c, r) = (tx * tw + i % tw, ty * th + i / tw);
                if (col..col + width).contains(&c) && (row..row + height).contains(&r) {
                    output.push((
                        (r - row) * width + c - col,
                        paint(stencil, cell, mesh, nodes, weights),
                    ));
                }
            }
        }
    }
    Ok(output)
}

/// Every face incident to the cell's corners, and to those faces' far
/// vertices, is hydraulically connected (so no perimeter or dry face).
pub(crate) fn interior(
    mesh: &Mesh,
    water: &[FaceWater],
    stencil: &CellStencil,
    structure_vertices: &[bool],
) -> bool {
    let mut vertices: Vec<usize> = stencil.corner_slots().map(|[v, _]| v).collect();
    let first: Vec<usize> = vertices
        .iter()
        .flat_map(|&v| mesh.corners[v].faces.iter().copied())
        .collect();
    for &f in &first {
        vertices.extend(mesh.faces[f].vertices);
    }
    if vertices
        .iter()
        .any(|&v| structure_vertices.get(v).copied().unwrap_or(false))
    {
        return false;
    }
    vertices
        .iter()
        .flat_map(|&v| mesh.corners[v].faces.iter())
        .all(|&f| water[f].connection.connected())
}

/// Reads HDF-ordered float32 (x, y, length) face normals; `length` must be the
/// face polyline length (RAS Mapper's inverse-length weights use it).
pub fn read_normals(path: &std::path::Path, faces: usize) -> Result<Vec<FaceNormal>, MapError> {
    let raw = read_f32(path, faces * 3)?;
    let normals: Vec<FaceNormal> = raw
        .chunks(3)
        .map(|p| FaceNormal {
            normal: [p[0], p[1]],
            length: p[2],
        })
        .collect();
    if normals.iter().any(|n| {
        !n.normal.iter().all(|v| v.is_finite())
            || n.length.is_nan()
            || n.length <= 0.0
            || !n.length.is_finite()
    }) {
        return Err(MapError::Invalid(
            "face normals must be finite with positive lengths".into(),
        ));
    }
    Ok(normals)
}

/// Reads one profile's face-normal velocities (float32, one per face, finite).
pub fn read_face_velocity(path: &std::path::Path, faces: usize) -> Result<Vec<f32>, MapError> {
    let values = read_f32(path, faces)?;
    if values.iter().any(|v| !v.is_finite()) {
        return Err(MapError::Invalid("face velocities must be finite".into()));
    }
    Ok(values)
}

#[derive(Clone, Copy)]
pub(crate) struct SourceLattice {
    origin: [f64; 2],
    tile: usize,
    pitch: f64,
}

impl SourceLattice {
    pub(crate) fn new(gt: [f64; 6], tile: [usize; 2], shape: [usize; 2]) -> Result<Self, MapError> {
        let [width, height] = shape;
        if width == 0
            || height == 0
            || tile[0] == 0
            || tile[0] != tile[1]
            || gt[1] <= 0.0
            || (gt[1] + gt[5]).abs() > gt[1].abs() * 1e-12
            || gt[2] != 0.0
            || gt[4] != 0.0
            || !gt.iter().all(|v| v.is_finite())
        {
            return Err(MapError::Unsupported(
                "native velocity lattice requires a square north-up source grid and square tiles"
                    .into(),
            ));
        }
        let max_x = gt[0] + width as f64 * gt[1];
        let min_y = gt[3] + height as f64 * gt[5];
        let cell = ((max_x - gt[0]) / width as f64).max((gt[3] - min_y) / height as f64);
        let pitch0 = tile[0] as f64 * cell;
        let columns = width.div_ceil(tile[0]);
        let rows = height.div_ceil(tile[0]);
        let right = gt[0] + columns as f64 * pitch0;
        let bottom = gt[3] - rows as f64 * pitch0;
        let pitch = ((right - gt[0]) / columns as f64).max((gt[3] - bottom) / rows as f64);
        if !pitch.is_finite() || pitch <= 0.0 {
            return Err(MapError::Invalid("native velocity lattice overflow".into()));
        }
        Ok(Self {
            origin: [gt[0], gt[3]],
            tile: tile[0],
            pitch,
        })
    }

    fn tile_transform(self, col: usize, row: usize) -> [f64; 6] {
        let min_x = self.origin[0] + self.pitch * col as f64;
        let max_x = self.origin[0] + self.pitch * (col + 1) as f64;
        let max_y = self.origin[1] - self.pitch * row as f64;
        let min_y = self.origin[1] - self.pitch * (row + 1) as f64;
        let cell = ((max_x - min_x) / self.tile as f64).max((max_y - min_y) / self.tile as f64);
        [min_x, cell, 0.0, max_y, 0.0, -cell]
    }

    pub(crate) fn point(self, col: usize, row: usize) -> [f64; 2] {
        let gt = self.tile_transform(col / self.tile, row / self.tile);
        [
            gt[0] + ((col % self.tile) as f64 + 0.5) * gt[1],
            gt[3] + ((row % self.tile) as f64 + 0.5) * gt[5],
        ]
    }
}

impl SourceLattice {
    /// Normalized position of a square cell's pixel (col, row) as
    /// [`square_pixel`] steps it: the first covered centre normalized once,
    /// then whole-pixel steps, clamped to (0.00001, 0.99999).
    pub(crate) fn square_unit(
        self,
        left: f64,
        bottom: f64,
        right: f64,
        top: f64,
        col: usize,
        row: usize,
    ) -> [f64; 2] {
        let gt = self.tile_transform(col / self.tile, row / self.tile);
        let mut first_col = ((left - gt[0]) / gt[1]).floor() as i64;
        if left > gt[0] + gt[1] * (first_col as f64 + 0.5) {
            first_col += 1;
        }
        let mut first_row = ((gt[3] - top) / gt[1]).floor() as i64;
        if top < gt[3] - gt[1] * (first_row as f64 + 0.5) {
            first_row += 1;
        }
        first_col = first_col.max(0);
        first_row = first_row.max(0);
        let x0 = (gt[0] + gt[1] * (first_col as f64 + 0.5) - left) / (right - left);
        let y0 = (gt[3] - gt[1] * (first_row as f64 + 0.5) - bottom) / (top - bottom);
        let mut x = x0 + (gt[1] / (right - left)) * ((col % self.tile) as i64 - first_col) as f64;
        let mut y = y0 + (-gt[1] / (top - bottom)) * ((row % self.tile) as i64 - first_row) as f64;
        if x <= 0.0 {
            x = 0.00001;
        }
        if x >= 1.0 {
            x = 0.99999;
        }
        if y <= 0.0 {
            y = 0.00001;
        }
        if y >= 1.0 {
            y = 0.99999;
        }
        [x, y]
    }
}

fn square_pixel_weights(
    stencil: &CellStencil,
    mesh: &Mesh,
    lattice: SourceLattice,
    col: usize,
    row: usize,
) -> Option<[f32; 8]> {
    let [left, bottom, right, top] = stencil.square_bounds()?;
    let gt = lattice.tile_transform(col / lattice.tile, row / lattice.tile);
    let mut first_col = ((left - gt[0]) / gt[1]).floor() as i64;
    if left > gt[0] + gt[1] * (first_col as f64 + 0.5) {
        first_col += 1;
    }
    let mut first_row = ((gt[3] - top) / gt[1]).floor() as i64;
    if top < gt[3] - gt[1] * (first_row as f64 + 0.5) {
        first_row += 1;
    }
    first_col = first_col.max(0);
    first_row = first_row.max(0);
    let x0 = (gt[0] + gt[1] * (first_col as f64 + 0.5) - left) / (right - left);
    let y0 = (gt[3] - gt[1] * (first_row as f64 + 0.5) - bottom) / (top - bottom);
    let mut x = x0 + (gt[1] / (right - left)) * ((col % lattice.tile) as i64 - first_col) as f64;
    let mut y = y0 + (-gt[1] / (top - bottom)) * ((row % lattice.tile) as i64 - first_row) as f64;
    if x <= 0.0 {
        x = 0.00001;
    }
    if x >= 1.0 {
        x = 0.99999;
    }
    if y <= 0.0 {
        y = 0.00001;
    }
    if y >= 1.0 {
        y = 0.99999;
    }
    let mut weights = [0.0_f32; 8];
    for (i, [vertex, _]) in stencil.corner_slots().enumerate() {
        let point = mesh.corners[vertex].point;
        let wx = if point[0] <= (left + right) * 0.5 {
            1.0 - x
        } else {
            x
        };
        let wy = if point[1] <= (bottom + top) * 0.5 {
            1.0 - y
        } else {
            y
        };
        weights[i] = (wx * wy) as f32;
    }
    let mut clockwise = [0.0_f32; 4];
    let mut counterclockwise = [0.0_f32; 4];
    for i in 0..4 {
        let previous = (i + 3) % 4;
        let next = (i + 1) % 4;
        let fraction = weights[i] / (weights[previous] + weights[next]);
        clockwise[i] = fraction * weights[previous];
        counterclockwise[i] = fraction * weights[next];
    }
    for i in 0..4 {
        let next = (i + 1) % 4;
        let donation = counterclockwise[i].min(clockwise[next]);
        weights[i] -= donation;
        weights[next] -= donation;
        weights[4 + i] = donation * 2.0;
    }
    Some(weights)
}

/// Square cells use a raster-row fast path: normalize the first covered
/// centre, then step in normalized coordinates. Subtracting the cell origin
/// independently at each centre changes Float32 ties at large coordinates.
fn square_pixel(
    stencil: &CellStencil,
    cell: usize,
    mesh: &Mesh,
    nodes: &Nodes,
    lattice: SourceLattice,
    col: usize,
    row: usize,
) -> Option<f32> {
    let weights = square_pixel_weights(stencil, mesh, lattice, col, row)?;
    Some(paint(stencil, cell, mesh, nodes, &weights))
}

/// Compact CSR cell-grouped SoA donated velocity weights aligned 1-to-1 with
/// `sloping::OwnedCellWeights` (`2 * n` weights per owned pixel: `n` corners
/// then `n` faces). Includes exact square-cell and source-tile history-replayed
/// weights so multi-timestep velocity rendering is a pure `binary32` SIMD/GPU pass.
pub(crate) struct VelocityWeights {
    /// Flat SoA donated weights (`len == 2 * owned.weights.len()`).
    /// For owner cell `c` with `len = cell_offsets[c+1] - cell_offsets[c]` and `n = cell_corners[c]`:
    /// node `k in 0..2*n` weights live at `weights[2 * weight_offsets[c] + k * len .. + (k + 1) * len]`.
    pub(crate) weights: Vec<f32>,
    /// Cells whose history-sensitive fallback could not be eagerly replayed (e.g. missing physical ring
    /// or non-square lattice); rendered via the original scalar path if ever wet.
    pub(crate) uncached: Vec<bool>,
    lattice: Option<SourceLattice>,
}

impl VelocityWeights {
    pub(crate) fn estimate_bytes(
        owned: &crate::sloping::OwnedCellWeights,
    ) -> Result<u64, MapError> {
        let w_bytes = (owned.weights.len() as u64)
            .checked_mul(8)
            .ok_or_else(|| MapError::Budget("velocity weight estimate overflow".into()))?;
        Ok(w_bytes.saturating_add(owned.owner_cells.len() as u64))
    }

    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub(crate) fn all_cached(&self) -> bool {
        !self.uncached.iter().any(|&u| u)
    }

    pub(crate) fn prepare(
        meshes: &[Mesh],
        stencils: &[Vec<Option<CellStencil>>],
        window: &crate::sloping::RasterWindow<'_>,
        owned: &crate::sloping::OwnedCellWeights,
        source_shape: [usize; 2],
        pool: &rayon::ThreadPool,
    ) -> Result<Self, MapError> {
        let lattice =
            match SourceLattice::new(window.source_transform, window.source_tile, source_shape) {
                Ok(l) => Some(l),
                Err(MapError::Unsupported(_)) => None,
                Err(e) => return Err(e),
            };
        let n_cells = owned.owner_cells.len();
        let w_len = owned
            .weights
            .len()
            .checked_mul(2)
            .ok_or_else(|| MapError::Budget("velocity weight buffer overflow".into()))?;
        let mut weights = vec![0.0_f32; w_len];
        let mut uncached = vec![false; n_cells];
        let width = window.width;
        let gt = window.source_transform;
        let col = ((window.transform[0] - gt[0]) / gt[1]).round() as usize;
        let row = ((window.transform[3] - gt[3]) / gt[5]).round() as usize;

        let mut tasks: Vec<(usize, &mut [f32], &mut bool)> = Vec::with_capacity(n_cells);
        let mut w_rest = weights.as_mut_slice();
        for (c, flag_slot) in uncached.iter_mut().enumerate() {
            let seg = (owned.weight_offsets[c + 1] - owned.weight_offsets[c]) * 2;
            let (head, tail) = w_rest.split_at_mut(seg);
            w_rest = tail;
            if seg > 0 {
                tasks.push((c, head, flag_slot));
            }
        }

        pool.install(|| {
            tasks.into_par_iter().try_for_each_init(
                || WeightScratch::new(0),
                |scratch, (c, out_w, uncached_flag)| -> Result<(), MapError> {
                    let [m, cell] = owned.owner_cells[c];
                    let Some(stencil) = &stencils[m][cell] else {
                        return Ok(());
                    };
                    let n = owned.cell_corners[c] as usize;
                    let off = owned.cell_offsets[c] as usize;
                    let len = owned.cell_offsets[c + 1] as usize - off;
                    let pix_slice = &owned.pixel_index[off..off + len];
                    let mut flagged = false;
                    for p in 0..len {
                        let win_i = pix_slice[p] as usize;
                        if let Some(w8) = lattice.and_then(|lat| {
                            square_pixel_weights(
                                stencil,
                                &meshes[m],
                                lat,
                                col + win_i % width,
                                row + win_i / width,
                            )
                        }) {
                            for k in 0..8 {
                                out_w[k * len + p] = w8[k];
                            }
                            continue;
                        }
                        let pt = [
                            window.transform[0]
                                + ((win_i % width) as f64 + 0.5) * window.transform[1],
                            window.transform[3]
                                + ((win_i / width) as f64 + 0.5) * window.transform[5],
                        ];
                        let pt = lattice.map_or(pt, |lat| {
                            lat.point(col + win_i % width, row + win_i / width)
                        });
                        let w = stencil.donated_weights(pt, scratch)?;
                        for k in 0..(2 * n) {
                            out_w[k * len + p] = w[k];
                        }
                        if stencil.history_sensitive(scratch) {
                            flagged = true;
                        }
                    }
                    if flagged {
                        if let Some(lat) = lattice
                            && !stencil.physical_ring.is_empty()
                        {
                            let ring = &stencil.physical_ring;
                            let [tw, th] = window.source_tile;
                            let fold = |axis: usize, f: fn(f64, f64) -> f64, start: f64| {
                                ring.iter().map(|p| p[axis]).fold(start, f)
                            };
                            let (minx, maxx) = (
                                fold(0, f64::min, f64::INFINITY),
                                fold(0, f64::max, f64::NEG_INFINITY),
                            );
                            let (miny, maxy) = (
                                fold(1, f64::min, f64::INFINITY),
                                fold(1, f64::max, f64::NEG_INFINITY),
                            );
                            let c0 = (((minx - gt[0]) / gt[1]).floor() as i64)
                                .max(col as i64)
                                .max(0) as usize;
                            let c1 = (((maxx - gt[0]) / gt[1]).ceil() as i64)
                                .min((col + width) as i64)
                                .max(0) as usize;
                            let r0 = (((maxy - gt[3]) / gt[5]).floor() as i64)
                                .max(row as i64)
                                .max(0) as usize;
                            let r1 = (((miny - gt[3]) / gt[5]).ceil() as i64)
                                .min((row + window.height) as i64)
                                .max(0) as usize;
                            if c0 < c1 && r0 < r1 {
                                for ty in r0 / th..=(r1 - 1) / th {
                                    for tx in c0 / tw..=(c1 - 1) / tw {
                                        let tile_gt = lat.tile_transform(tx, ty);
                                        let burned = crate::ownership::burn_ring(
                                            ring,
                                            terrio::ops::rasterize::Grid {
                                                geo_transform: tile_gt,
                                                cols: tw,
                                                rows: th,
                                                crs: Default::default(),
                                            },
                                        )?;
                                        let mut r_scratch = WeightScratch::new(n);
                                        let mut native_index = 0;
                                        for (bi, &inside) in burned.iter().enumerate() {
                                            if inside == 0 {
                                                continue;
                                            }
                                            if native_index % 256 == 0 {
                                                r_scratch.clear_donation_history();
                                            }
                                            native_index += 1;
                                            let pt = [
                                                tile_gt[0] + ((bi % tw) as f64 + 0.5) * tile_gt[1],
                                                tile_gt[3] + ((bi / tw) as f64 + 0.5) * tile_gt[5],
                                            ];
                                            let w = stencil.donated_weights_with_history(
                                                pt,
                                                &mut r_scratch,
                                                true,
                                            )?;
                                            let (gc, gr) = (tx * tw + bi % tw, ty * th + bi / tw);
                                            if (col..col + width).contains(&gc)
                                                && (row..row + window.height).contains(&gr)
                                            {
                                                let win_i = ((gr - row) * width + gc - col) as u32;
                                                if let Ok(p) = pix_slice.binary_search(&win_i) {
                                                    for k in 0..(2 * n) {
                                                        out_w[k * len + p] = w[k];
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            *uncached_flag = true;
                        }
                    }
                    Ok(())
                },
            )
        })?;

        Ok(Self {
            weights,
            uncached,
            lattice,
        })
    }

    /// Gather-free AVX-512 / AVX2 / NEON SIMD velocity render in compact owned-pixel order.
    /// Bit-identical (`0 ULP`) to `render_on_source_grid` at every owned pixel.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_owned_simd(
        &self,
        meshes: &[Mesh],
        stencils: &[Vec<Option<CellStencil>>],
        nodes: &[Nodes],
        owned: &crate::sloping::OwnedCellWeights,
        clip_depth_owned: &[f32],
        window: &crate::sloping::RasterWindow<'_>,
        pool: &rayon::ThreadPool,
    ) -> Result<Vec<f32>, MapError> {
        assert_eq!(clip_depth_owned.len(), owned.owned_pixels);
        let mut vel = vec![f32::NAN; owned.owned_pixels];
        let n_cells = owned.owner_cells.len();
        let width = window.width;
        let gt = window.source_transform;
        let col = ((window.transform[0] - gt[0]) / gt[1]).round() as usize;
        let row = ((window.transform[3] - gt[3]) / gt[5]).round() as usize;

        let mut tasks: Vec<(usize, &mut [f32])> = Vec::with_capacity(n_cells);
        let mut v_rest = vel.as_mut_slice();
        for c in 0..n_cells {
            let len = (owned.cell_offsets[c + 1] - owned.cell_offsets[c]) as usize;
            let (head, tail) = v_rest.split_at_mut(len);
            v_rest = tail;
            if len > 0 {
                tasks.push((c, head));
            }
        }

        pool.install(|| {
            tasks.into_par_iter().try_for_each_init(
                || (WeightScratch::new(0), Vec::<[f32; 2]>::new()),
                |(scratch, node_xy), (c, v_out)| -> Result<(), MapError> {
                    let off = owned.cell_offsets[c] as usize;
                    let len = v_out.len();
                    let clip = &clip_depth_owned[off..off + len];
                    if !clip.iter().any(|&d| d > 0.0) {
                        return Ok(());
                    }
                    let [m, cell] = owned.owner_cells[c];
                    let Some(stencil) = &stencils[m][cell] else {
                        return Ok(());
                    };
                    if !self.uncached[c] {
                        let n = owned.cell_corners[c] as usize;
                        if n == 0 {
                            return Ok(());
                        }
                        node_xy.clear();
                        node_xy.reserve(2 * n);
                        for [vertex, slot] in stencil.corner_slots() {
                            node_xy.push(nodes[m].corners[vertex][slot]);
                        }
                        for f in stencil.face_ids() {
                            node_xy.push(
                                nodes[m].faces[f][usize::from(meshes[m].faces[f].cells[0] != cell)],
                            );
                        }
                        let w_start = owned.weight_offsets[c] * 2;
                        let w_end = owned.weight_offsets[c + 1] * 2;
                        crate::simd::velocity_paint_cell_soa(
                            node_xy,
                            &self.weights[w_start..w_end],
                            clip,
                            v_out,
                        );
                        return Ok(());
                    }
                    // Exact scalar fallback for uncached history-sensitive cells.
                    let pix_slice = &owned.pixel_index[off..off + len];
                    let mut needs_replay = false;
                    for p in 0..len {
                        let d = clip[p];
                        if d.is_nan() || d <= 0.0 {
                            continue;
                        }
                        let win_i = pix_slice[p] as usize;
                        let pt = [
                            window.transform[0]
                                + ((win_i % width) as f64 + 0.5) * window.transform[1],
                            window.transform[3]
                                + ((win_i / width) as f64 + 0.5) * window.transform[5],
                        ];
                        let pt = self.lattice.map_or(pt, |lat| {
                            lat.point(col + win_i % width, row + win_i / width)
                        });
                        v_out[p] = pixel(stencil, cell, &meshes[m], &nodes[m], pt, scratch)?;
                        if stencil.history_sensitive(scratch) {
                            needs_replay = true;
                        }
                    }
                    if needs_replay {
                        for (win_i, value) in replay_cell_on_lattice(
                            stencil,
                            cell,
                            &meshes[m],
                            &nodes[m],
                            gt,
                            window.source_tile,
                            [col, row, window.width, window.height],
                            self.lattice,
                        )? {
                            if let Ok(p) = pix_slice.binary_search(&(win_i as u32))
                                && clip[p] > 0.0
                            {
                                v_out[p] = value;
                            }
                        }
                    }
                    Ok(())
                },
            )
        })?;
        Ok(vel)
    }
}

/// Experimental qualification entry point using the full original source grid.
#[allow(clippy::type_complexity)]
pub fn render_on_source_grid(
    meshes: &[(&Mesh, &[Option<CellStencil>], &[f32], &[FaceNormal], &[f32])],
    window: &crate::sloping::RasterWindow<'_>,
    depth: &[f32],
    pool: &rayon::ThreadPool,
    source_shape: [usize; 2],
) -> Result<Vec<f32>, MapError> {
    match SourceLattice::new(window.source_transform, window.source_tile, source_shape) {
        Ok(lattice) => render_impl(meshes, window, depth, pool, Some(lattice)),
        Err(MapError::Unsupported(_)) => render(meshes, window, depth, pool),
        Err(error) => Err(error),
    }
}

/// Like [`render_on_source_grid`], reusing precomputed `FaceWater` and
/// [`VelocityMeshCache`] to avoid recomputing `mesh.reconstruct` and `Coef`.
#[allow(clippy::type_complexity)]
pub(crate) fn render_on_source_grid_cached(
    meshes: &[(
        &Mesh,
        &[Option<CellStencil>],
        &[FaceWater],
        &VelocityMeshCache,
        &[FaceNormal],
        &[f32],
    )],
    window: &crate::sloping::RasterWindow<'_>,
    depth: &[f32],
    pool: &rayon::ThreadPool,
    source_shape: [usize; 2],
) -> Result<Vec<f32>, MapError> {
    let lattice =
        match SourceLattice::new(window.source_transform, window.source_tile, source_shape) {
            Ok(l) => Some(l),
            Err(MapError::Unsupported(_)) => None,
            Err(error) => return Err(error),
        };
    let mut nodes = Vec::with_capacity(meshes.len());
    for &(mesh, _stencils, water, cache, normals, velocity) in meshes {
        nodes.push(reconstruct_cached(
            mesh, cache, water, normals, velocity, pool,
        )?);
    }
    let refs: Vec<(&Mesh, &[Option<CellStencil>])> = meshes.iter().map(|m| (m.0, m.1)).collect();
    render_nodes_impl(&refs, &nodes, window, depth, pool, lattice)
}

/// Velocity magnitude for a rendered window: drawn where `depth > 0` (NaN
/// elsewhere), from each mesh's cell WSE and face-normal velocities. Cells whose
/// clipped weights expose native donation history are replayed in source-tile
/// order. `meshes[m]` = (mesh, stencils, cell WSE, face normals, face velocity).
#[allow(clippy::type_complexity)]
pub fn render(
    meshes: &[(&Mesh, &[Option<CellStencil>], &[f32], &[FaceNormal], &[f32])],
    window: &crate::sloping::RasterWindow<'_>,
    depth: &[f32],
    pool: &rayon::ThreadPool,
) -> Result<Vec<f32>, MapError> {
    render_impl(meshes, window, depth, pool, None)
}

#[allow(clippy::type_complexity)]
fn render_impl(
    meshes: &[(&Mesh, &[Option<CellStencil>], &[f32], &[FaceNormal], &[f32])],
    window: &crate::sloping::RasterWindow<'_>,
    depth: &[f32],
    pool: &rayon::ThreadPool,
    lattice: Option<SourceLattice>,
) -> Result<Vec<f32>, MapError> {
    let mut nodes = Vec::with_capacity(meshes.len());
    for &(mesh, stencils, wse, normals, velocity) in meshes {
        let water = mesh.reconstruct(wse, 0.001, pool)?.faces;
        let rings: Vec<Vec<usize>> = stencils
            .iter()
            .map(|s| s.as_ref().map_or_else(Vec::new, |s| s.face_ids().collect()))
            .collect();
        nodes.push(reconstruct(mesh, &rings, &water, normals, velocity)?);
    }
    let refs: Vec<(&Mesh, &[Option<CellStencil>])> = meshes.iter().map(|m| (m.0, m.1)).collect();
    render_nodes_impl(&refs, &nodes, window, depth, pool, lattice)
}

#[allow(clippy::type_complexity)]
fn render_nodes_impl(
    meshes: &[(&Mesh, &[Option<CellStencil>])],
    nodes: &[Nodes],
    window: &crate::sloping::RasterWindow<'_>,
    depth: &[f32],
    pool: &rayon::ThreadPool,
    lattice: Option<SourceLattice>,
) -> Result<Vec<f32>, MapError> {
    if depth.len() != window.width * window.height {
        return Err(MapError::Internal("velocity window size mismatch".into()));
    }
    let width = window.width;
    let gt = window.source_transform;
    let col = ((window.transform[0] - gt[0]) / gt[1]).round() as usize;
    let row = ((window.transform[3] - gt[3]) / gt[5]).round() as usize;
    let flagged: Vec<std::sync::atomic::AtomicBool> = (0..window.owner_cells.len())
        .map(|_| std::sync::atomic::AtomicBool::new(false))
        .collect();
    let mut output = vec![f32::NAN; depth.len()];
    pool.install(|| {
        output.par_chunks_mut(4096).enumerate().try_for_each_init(
            || WeightScratch::new(0),
            |scratch, (chunk, out)| -> Result<(), MapError> {
                for (j, v) in out.iter_mut().enumerate() {
                    let i = chunk * 4096 + j;
                    let label = window.owner[i] as usize;
                    if label == 0 || depth[i].is_nan() || depth[i] <= 0.0 {
                        continue;
                    }
                    let [m, cell] = window.owner_cells[label - 1];
                    let Some(stencil) = &meshes[m].1[cell] else {
                        continue;
                    };
                    if let Some(value) = lattice.and_then(|lattice| {
                        square_pixel(
                            stencil,
                            cell,
                            meshes[m].0,
                            &nodes[m],
                            lattice,
                            col + i % width,
                            row + i / width,
                        )
                    }) {
                        *v = value;
                        continue;
                    }
                    let point = [
                        window.transform[0] + ((i % width) as f64 + 0.5) * window.transform[1],
                        window.transform[3] + ((i / width) as f64 + 0.5) * window.transform[5],
                    ];
                    let point = lattice.map_or(point, |lattice| {
                        lattice.point(col + i % width, row + i / width)
                    });
                    *v = pixel(stencil, cell, meshes[m].0, &nodes[m], point, scratch)?;
                    if stencil.history_sensitive(scratch) {
                        flagged[label - 1].store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Ok(())
            },
        )
    })?;
    let gt = window.source_transform;
    let col = ((window.transform[0] - gt[0]) / gt[1]).round() as usize;
    let row = ((window.transform[3] - gt[3]) / gt[5]).round() as usize;
    for (label, flag) in flagged.iter().enumerate() {
        if !flag.load(std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        let [m, cell] = window.owner_cells[label];
        let stencil = meshes[m].1[cell].as_ref().unwrap();
        for (i, value) in replay_cell_on_lattice(
            stencil,
            cell,
            meshes[m].0,
            &nodes[m],
            gt,
            window.source_tile,
            [col, row, window.width, window.height],
            lattice,
        )? {
            if window.owner[i] as usize == label + 1 && depth[i] > 0.0 {
                output[i] = value;
            }
        }
    }
    Ok(output)
}

/// Derived products from a pixel's binary32 depth and velocity at one output
/// time, in the operation order qualified against RAS Mapper output: D x V
/// and D x V^2 in binary32; Froude divides in binary64 by the square root of
/// the binary32 product of the float32 gravity constant and depth.
pub fn depth_x_velocity(depth: f32, velocity: f32) -> f32 {
    depth * velocity
}
pub fn depth_x_velocity_squared(depth: f32, velocity: f32) -> f32 {
    depth * velocity * velocity
}
pub fn froude(depth: f32, velocity: f32, gravity: f32) -> f32 {
    (f64::from(velocity) / f64::from(gravity * depth).sqrt()) as f32
}

fn read_f32(path: &std::path::Path, count: usize) -> Result<Vec<f32>, MapError> {
    let raw = std::fs::read(path)?;
    if raw.len() != count * 4 {
        return Err(MapError::Invalid(format!("{}: length", path.display())));
    }
    Ok(raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

/// Research probe: renders velocity magnitude for every owned pixel of wet
/// cells of a staged single-mesh sloping request (NaN elsewhere) and writes it
/// as little-endian float32 in window order. `inputs` holds HDF-ordered float32
/// per mesh `m`: `normals-m.f32` (x, y, length), `fv-m.f32` and `ws-m.f32`.
#[doc(hidden)]
pub fn probe(
    request: &std::path::Path,
    inputs: &std::path::Path,
    out: &std::path::Path,
) -> Result<(), MapError> {
    use crate::model;
    let req: crate::sloping_session::Request = model::read_json(request)?;
    let base = request
        .parent()
        .ok_or_else(|| MapError::Invalid("request parent".into()))?;
    let pool = rayon::ThreadPoolBuilder::new()
        .build()
        .map_err(|e| MapError::Internal(e.to_string()))?;
    let mut meshes = Vec::new();
    for (m, file) in req.mesh_files.iter().enumerate() {
        let geometry = crate::sloping_binary::load(&model::resolve(base, file))?;
        let cell_faces: Vec<Vec<usize>> = geometry.cells.iter().map(|c| c.faces.clone()).collect();
        let (mesh, stencils) = geometry.prepare()?;
        let (nc, nf) = (mesh.cells.len(), mesh.faces.len());
        let raw = read_f32(&inputs.join(format!("normals-{m}.f32")), nf * 3)?;
        let normals: Vec<FaceNormal> = raw
            .chunks(3)
            .map(|p| FaceNormal {
                normal: [p[0], p[1]],
                length: p[2],
            })
            .collect();
        let velocity = read_f32(&inputs.join(format!("fv-{m}.f32")), nf)?;
        let wse = read_f32(&inputs.join(format!("ws-{m}.f32")), nc)?;
        let wet: Vec<bool> = mesh
            .cells
            .iter()
            .zip(&wse)
            .map(|(c, &w)| !c.virtual_cell && w > c.minimum + 0.001_f32)
            .collect();
        let water = mesh.reconstruct(&wse, 0.001, &pool)?.faces;
        let nodes = reconstruct(&mesh, &cell_faces, &water, &normals, &velocity)?;
        let mut structure = vec![false; mesh.corners.len()];
        let path = inputs.join(format!("structure-vertices-{m}.u32"));
        if path.exists() {
            for v in std::fs::read(&path)?.chunks(4) {
                let v = u32::from_le_bytes(v.try_into().unwrap()) as usize;
                if let Some(x) = structure.get_mut(v) {
                    *x = true;
                }
            }
        }
        meshes.push((mesh, stencils, nodes, wet, water, structure));
    }
    let [col, row, width, height] = req.window;
    let gt = req.terrain_transform;
    let transform = [
        gt[0] + col as f64 * gt[1],
        gt[1],
        0.0,
        gt[3] + row as f64 * gt[5],
        0.0,
        gt[5],
    ];
    let grid = terrio::ops::rasterize::Grid {
        geo_transform: transform,
        cols: width,
        rows: height,
        crs: Default::default(),
    };
    let layer = crate::ownership::load(
        &model::resolve(base, &req.geometry_file),
        req.owner_cells.len(),
        false,
    )?;
    let owner = crate::ownership::burn(layer, grid)?;
    let mut output = vec![f32::NAN; width * height];
    let mut sensitive = vec![0.0_f32; width * height];
    let mut replay = std::collections::BTreeSet::new();
    let mut scratch = WeightScratch::new(0);
    for (i, &label) in owner.iter().enumerate() {
        if label == 0 {
            continue;
        }
        let [m, cell] = req.owner_cells[label as usize - 1];
        let (mesh, stencils, nodes, wet, water, structure) = &meshes[m];
        if !wet[cell] {
            continue;
        }
        let Some(stencil) = &stencils[cell] else {
            continue;
        };
        let point = [
            transform[0] + ((i % width) as f64 + 0.5) * transform[1],
            transform[3] + ((i / width) as f64 + 0.5) * transform[5],
        ];
        output[i] = pixel(stencil, cell, mesh, nodes, point, &mut scratch)?;
        if stencil.history_sensitive(&scratch) {
            replay.insert((m, cell));
        }
        sensitive[i] = f32::from(u8::from(stencil.history_sensitive(&scratch)))
            + 2.0 * f32::from(u8::from(interior(mesh, water, stencil, structure)));
    }
    for &(m, cell) in &replay {
        let (mesh, stencils, nodes, _, _, _) = &meshes[m];
        let stencil = stencils[cell].as_ref().unwrap();
        for (i, value) in replay_cell(stencil, cell, mesh, nodes, gt, [256, 256], req.window)? {
            if owner[i] != 0 && req.owner_cells[owner[i] as usize - 1] == [m, cell] {
                output[i] = value;
            }
        }
    }
    crate::horizontal::write_values(&out.with_extension("flag"), &sensitive)?;
    let labels: Vec<f32> = owner.iter().map(|&l| l as f32).collect();
    crate::horizontal::write_values(&out.with_extension("owner"), &labels)?;
    crate::horizontal::write_values(out, &output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_pool_matches_serial_visibility_bits() {
        let meshes = [Mesh {
            cells: vec![crate::sloping::Cell {
                minimum: 1.,
                virtual_cell: false,
            }],
            faces: vec![],
            corners: vec![],
        }];
        let owner = [0, 1, 1, 1, 1, 1];
        let terrain = [0., 1., 2., 2.001, crate::sloping::NODATA, 0.];
        let window = crate::sloping::RasterWindow {
            native_grid: None,
            source_transform: [0., 1., 0., 1., 0., -1.],
            source_tile: [256, 256],
            width: 6,
            height: 1,
            transform: [0., 1., 0., 1., 0., -1.],
            owner: &owner,
            terrain: &terrain,
            owner_cells: &[[0, 0]],
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        for level in [1.0005, 2., 2.1] {
            let values = [vec![level]];
            let scalar = horizontal_depth(&window, &meshes, &values).unwrap();
            let parallel = horizontal_depth_in_pool(&window, &meshes, &values, &pool).unwrap();
            assert_eq!(
                scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                parallel.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn pool_products_and_max_preserve_scalar_bits_and_short_zip() {
        let depth = [f32::NAN, -0.0, 0.0, 1.0, 1.00001, f32::INFINITY, -1.0, 3.7];
        let speed = [1.0, -0.0, 0.0, 2.3, 4.56789, 1.0, 1.0];
        let names: Vec<String> = DERIVED.iter().map(|s| (*s).into()).collect();
        let expected = derive_all(&names, &depth, &speed, 32.174).unwrap();
        for threads in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let result = derive_all_in_pool(&names, &depth, &speed, 32.174, &pool).unwrap();
            for (a, b) in expected.iter().zip(&result) {
                assert_eq!(
                    a.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    b.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
                );
            }
            let mut scalar = depth;
            let mut parallel = scalar;
            accumulate_max(&mut scalar, &speed);
            accumulate_max_in_pool(&mut parallel, &speed, &pool);
            assert_eq!(scalar.map(f32::to_bits), parallel.map(f32::to_bits));
            assert!(derive_all_in_pool(&["unknown".into()], &depth, &speed, 1., &pool).is_err());
            assert!(derive_all_in_pool(&["unknown".into()], &[f32::NAN], &[1.], 1., &pool).is_ok());
        }
    }

    #[test]
    #[ignore = "manual release-mode scalar/parallel microbenchmark; not a native qualification"]
    fn benchmark_independent_product_passes() {
        let n = 2_000_000;
        let depth: Vec<_> = (0..n).map(|i| (i % 1000) as f32 * 0.01).collect();
        let speed: Vec<_> = (0..n).map(|i| (i % 53) as f32 * 0.07).collect();
        let names = DERIVED.map(String::from);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        for round in 0..6 {
            let timed = |parallel| {
                let t = std::time::Instant::now();
                let values = if parallel {
                    derive_all_in_pool(&names, &depth, &speed, 32.174, &pool).unwrap()
                } else {
                    derive_all(&names, &depth, &speed, 32.174).unwrap()
                };
                (values, t.elapsed().as_secs_f64())
            };
            let ((scalar, scalar_seconds), (parallel, parallel_seconds)) = if round % 2 == 0 {
                (timed(false), timed(true))
            } else {
                let p = timed(true);
                (timed(false), p)
            };
            for (a, b) in scalar.iter().zip(&parallel) {
                assert!(a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()));
            }
            println!(
                "round={round} pixels={n} scalar_seconds={scalar_seconds} parallel_seconds={parallel_seconds}"
            );
            std::hint::black_box((scalar, parallel));
        }
    }

    #[test]
    fn coefficient_inverse_solves_two_normals() {
        let mut c = Coef::default();
        c.add([1.0, 0.0], 1.0);
        c.add([0.0, 1.0], 1.0);
        c.complete();
        assert_eq!(c.solve(3.0, 4.0), [3.0, 4.0]);
        let mut c = Coef::default();
        c.add([1.0, 0.0], 0.5);
        c.add([0.0, 1.0], 2.0);
        c.complete();
        assert_eq!(c.solve(1.5, 8.0), [3.0, 4.0]);
    }

    #[test]
    fn collinear_coefficients_use_contributor_count() {
        let mut c = Coef::default();
        c.add([1.0, 0.0], 0.5);
        c.add([-1.0, 0.0], 2.0);
        c.add([1.0, 0.0], 4.0);
        c.complete();
        assert_eq!(c.solve(6.0, 3.0), [2.0, 1.0]);
    }

    #[test]
    fn source_lattice_retains_global_and_tile_rounding() {
        // Davis source grid; the extent and padded-tile recomputations each
        // round in binary64 before the pixel centre is formed.
        let lattice = SourceLattice::new(
            [
                6624608.910591285,
                28.84524488389443,
                0.0,
                1973648.6808886456,
                0.0,
                -28.84524488389443,
            ],
            [256, 256],
            [681, 569],
        )
        .unwrap();
        let point = lattice.point(173, 339);
        assert_eq!(point[0].to_bits(), 0x41594a3b63e0853c);
        assert_eq!(point[1].to_bits(), 0x413df74fb8625747);
        assert!(
            SourceLattice::new([0.0, 1.0, 0.0, 10.0, 0.0, -1.0], [256, 128], [681, 569]).is_err()
        );
    }

    #[test]
    fn source_lattice_accepts_admitted_near_square_pixels() {
        assert!(
            SourceLattice::new(
                [0.0, 1.0, 0.0, 10.0, 0.0, -1.0 - 5e-13],
                [256, 256],
                [681, 569],
            )
            .is_ok()
        );
        assert!(
            SourceLattice::new(
                [0.0, 30.0, 0.0, 10.0, 0.0, -30.0 - 1e-11],
                [256, 256],
                [681, 569],
            )
            .is_ok()
        );
    }

    #[test]
    fn rectangular_tiles_retain_legacy_velocity_support() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let window = crate::sloping::RasterWindow {
            native_grid: None,
            source_transform: [0.0, 1.0, 0.0, 10.0, 0.0, -1.0],
            source_tile: [256, 128],
            width: 1,
            height: 1,
            transform: [0.0, 1.0, 0.0, 10.0, 0.0, -1.0],
            owner: &[0],
            terrain: &[0.0],
            owner_cells: &[],
        };
        let result = render_on_source_grid(&[], &window, &[f32::NAN], &pool, [681, 569]).unwrap();
        assert!(result[0].is_nan());
    }

    #[test]
    fn arc_walks_connected_faces() {
        // Four faces around a corner; only face 1 is connected.
        let corner = Corner {
            point: [0.0, 0.0],
            faces: vec![10, 11, 12, 13],
            ccw: vec![1, 2, 3, 0],
            cw: vec![3, 0, 1, 2],
        };
        let connected = |f: usize| f == 11;
        assert_eq!(arc(&corner, 0, connected), (0, 2));
        assert_eq!(arc(&corner, 1, connected), (0, 2));
        assert_eq!(arc(&corner, 2, connected), (2, 3));
        let all = |_f: usize| true;
        assert_eq!(arc(&corner, 0, all), (0, 0));
    }

    #[test]
    fn derived_arithmetic_order() {
        let (d, v) = (2.5_f32, 1.3_f32);
        assert_eq!(depth_x_velocity(d, v).to_bits(), (d * v).to_bits());
        assert_eq!(
            depth_x_velocity_squared(d, v).to_bits(),
            ((d * v) * v).to_bits()
        );
        assert_eq!(froude(1.0, 0.0, 32.174), 0.0);
        // The product is rounded to binary32 before the binary64 square root.
        let (d, v) = (0.731_f32, 2.2_f32);
        assert_eq!(
            froude(d, v, 32.174).to_bits(),
            ((f64::from(v) / f64::from(32.174_f32 * d).sqrt()) as f32).to_bits()
        );
        assert_eq!(
            derived("froude", d, v, 9.80665),
            Some(froude(d, v, 9.80665))
        );
        assert_eq!(derived("shear", d, v, 9.80665), None);
    }

    #[test]
    fn derived_arrays_and_max_union() {
        let names = vec!["depth_x_velocity".to_string(), "froude".to_string()];
        let depth = [1.0, f32::NAN, 2.0];
        let velocity = [2.0, 1.0, f32::NAN];
        let out = derive_all(&names, &depth, &velocity, 32.174).unwrap();
        assert_eq!(out[0][0], 2.0);
        assert!(out[0][1].is_nan() && out[0][2].is_nan());
        assert!(derive_all(&["shear".to_string()], &depth, &velocity, 1.0).is_err());
        let mut acc = vec![f32::NAN, 1.0, 5.0];
        accumulate_max(&mut acc, &[3.0, f32::NAN, 6.0]);
        assert_eq!(acc[0], 3.0);
        assert_eq!(acc[1], 1.0);
        assert_eq!(acc[2], 6.0);
        accumulate_max(&mut acc, &[1.0, 0.5, f32::NAN]);
        assert_eq!(acc, vec![3.0, 1.0, 6.0]);
    }
}
