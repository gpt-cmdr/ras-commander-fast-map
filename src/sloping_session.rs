//! Explicit sloping batch path with independently selected native rendering controls. Geometry, terrain and ownership are shared
//! across profiles; hydraulic connectivity is reconstructed for every profile.
use crate::retained::Retained;
use crate::{
    MapError,
    model::{self, CrsIdentity, NodataPolicy, QueryConvention},
    sink,
    sloping::{self, Cell, Corner, Face, Mesh},
    terrain::NativeTerrain,
};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

type PinnedHydraulics = Mutex<Option<(String, Arc<Vec<sloping::PreparedProfile>>)>>;

/// Complete geometry, or the compact stencil closure of a staged cell subset.
type CachedGeometry = (
    Vec<Mesh>,
    Vec<Vec<Option<sloping::CellStencil>>>,
    Option<StagedGeometry>,
);
struct StagedGeometry {
    /// Per mesh: staged global cell ids; compact cell i is staged[i].
    cells: Vec<Vec<u32>>,
    /// Per mesh: the sorted unique owner cells it was loaded for. The session
    /// key hashes them, so a reuse verifies them exactly.
    owners: Vec<Vec<u32>>,
    equivalent_bytes: u64,
    record: Value,
}
type WindowKey = (
    String,
    String,
    [usize; 4],
    Vec<[usize; 2]>,
    Vec<u8>,
    Option<Vec<u8>>,
    bool,
);
struct WindowData {
    owner: Vec<u32>,
    ground: Vec<f32>,
    validity: Option<Vec<bool>>,
    weights: Option<sloping::PixelWeights>,
}

/// Allowance of the resident terrain block cache in every session plan.
const TERRAIN_CACHE_BYTES: u64 = 64 << 20;

/// One explicitly owned, serialized native session. One complete geometry and
/// terrain share bounded LRU window and hydraulic caches. Dropping releases all.
#[derive(Default)]
pub struct PreparedSession {
    pinned_hydraulics: PinnedHydraulics,
    grouped_profile: bool,
    /// Terrain path and identity a grouped request read once for all its frames.
    grouped_terrain: Option<(PathBuf, String)>,
    terrain_preparations: u64,
    geometry_preparations: u64,
    terrain: Option<(String, Arc<NativeTerrain>)>,
    geometry: Option<(String, Arc<CachedGeometry>)>,
    /// Admitted resident allowance of `geometry`, kept beside a staged load
    /// until the new geometry is admitted.
    geometry_resident: u64,
    windows: Retained<WindowKey, WindowData>,
    hydraulics: Mutex<Retained<String, Vec<sloping::PreparedProfile>>>,
    pool: Option<(usize, Arc<rayon::ThreadPool>)>,
}

impl PreparedSession {
    /// Cell counts of the retained geometry's meshes, once loaded.
    pub(crate) fn geometry_cell_counts(&self) -> Option<Vec<usize>> {
        self.geometry
            .as_ref()
            .map(|(_, g)| g.0.iter().map(|m| m.cells.len()).collect())
    }

    /// Bytes the session holds between runs: the terrain block cache allowance,
    /// the admitted geometry, and the window and hydraulic caches.
    pub(crate) fn resident_bytes(&self) -> u64 {
        let terrain = if self.terrain.is_some() {
            TERRAIN_CACHE_BYTES
        } else {
            0
        };
        terrain
            .saturating_add(self.geometry_resident)
            .saturating_add(self.windows.bytes())
            .saturating_add(self.hydraulics.lock().unwrap().bytes())
    }

    pub(crate) fn preparation_counts(&self) -> (u64, u64) {
        (self.terrain_preparations, self.geometry_preparations)
    }

    /// Drop geometry a caller prepared for a request it then refused.
    pub(crate) fn release_geometry(&mut self) {
        self.geometry = None;
        self.geometry_resident = 0;
        *self.pinned_hydraulics.lock().unwrap() = None;
        self.hydraulics.lock().unwrap().clear();
        self.windows.clear();
    }

    pub(crate) fn install<R: Send>(
        &self,
        work: impl FnOnce() -> Result<R, MapError> + Send,
    ) -> Result<R, MapError> {
        self.pool()?.install(work)
    }
    /// Read the terrain's file identity once for every frame until
    /// [`Self::end_grouped_terrain`]: on network storage each lookup can take
    /// tens of milliseconds. The caller compares it again before delivery.
    pub(crate) fn begin_grouped_terrain(&mut self, path: &Path) -> Result<String, MapError> {
        let found = identity(path)?;
        self.grouped_terrain = Some((path.to_path_buf(), found.clone()));
        Ok(found)
    }
    pub(crate) fn end_grouped_terrain(&mut self) {
        self.grouped_terrain = None;
    }
    pub(crate) fn pool(&self) -> Result<Arc<rayon::ThreadPool>, MapError> {
        self.pool
            .as_ref()
            .map(|(_, pool)| pool.clone())
            .ok_or_else(|| MapError::Internal("session has no pool".into()))
    }
    pub(crate) fn begin_grouped_profile(&mut self) {
        self.grouped_profile = true;
        *self.pinned_hydraulics.lock().unwrap() = None;
    }
    pub(crate) fn end_grouped_profile(&mut self) {
        self.grouped_profile = false;
        *self.pinned_hydraulics.lock().unwrap() = None;
    }
}

pub(crate) fn identity(path: &Path) -> Result<String, MapError> {
    let path = path.canonicalize()?;
    let metadata = path.metadata()?;
    Ok(format!(
        "{:?}:{}:{:?}",
        path,
        metadata.len(),
        metadata.modified()?
    ))
}
pub(crate) fn geometry_key(req: &Request, base: &Path) -> Result<String, MapError> {
    let owners = match &req.staged_cells_files {
        Some(_) => Some(staged_owner_sets(req)?),
        None => None,
    };
    geometry_key_with(req, base, owners.as_deref())
}

/// Per mesh, the sorted unique owner cells of a staged request, allocated at
/// their exact size (4 bytes per owner cell). A cell id beyond `u32` cannot be
/// in a `<u4` staged list.
fn staged_owner_sets(req: &Request) -> Result<Vec<Vec<u32>>, MapError> {
    let mut counts = vec![0_usize; req.mesh_files.len()];
    for &[mesh, _] in &req.owner_cells {
        *counts.get_mut(mesh).ok_or_else(|| {
            MapError::Invalid("sloping ownership requires physical mesh cells".into())
        })? += 1;
    }
    let mut owners: Vec<Vec<u32>> = counts.iter().map(|&n| Vec::with_capacity(n)).collect();
    for &[mesh, cell] in &req.owner_cells {
        owners[mesh].push(
            u32::try_from(cell).map_err(|_| {
                MapError::Invalid("staged cells must include every owner cell".into())
            })?,
        );
    }
    for set in &mut owners {
        set.sort_unstable();
        set.dedup();
    }
    Ok(owners)
}

/// The session geometry key. For a staged subset it ends with the owner count
/// and the FNV-1a64 of the sorted unique `(mesh, cell)` pairs as little-endian
/// `u64`s, hashed as a stream: the same text as the former encoded buffer,
/// with no per-owner allocation. A reuse checks the owner sets themselves.
fn geometry_key_with(
    req: &Request,
    base: &Path,
    owners: Option<&[Vec<u32>]>,
) -> Result<String, MapError> {
    let mut key = String::new();
    for filename in &req.mesh_files {
        let path = model::resolve(base, filename);
        key.push_str(&identity(&path)?);
        let document: Value = serde_json::from_reader(fs::File::open(&path)?)
            .map_err(|e| MapError::Invalid(e.to_string()))?;
        if let Some(arrays) = document["arrays"].as_object() {
            for descriptor in arrays.values() {
                if let Some(name) = descriptor["path"].as_str() {
                    key.push_str(&identity(&model::resolve(path.parent().unwrap(), name))?);
                }
            }
        }
    }
    // A staged subset is a different compact geometry, even over the same mesh,
    // and its stencils exist only for the owner cells it was loaded for.
    if let (Some(files), Some(owners)) = (&req.staged_cells_files, owners) {
        for filename in files {
            key.push_str("|staged:");
            key.push_str(&identity(&model::resolve(base, filename))?);
        }
        let mut hash: u64 = 0xcbf29ce484222325;
        let mut count = 0_usize;
        for (mesh, set) in owners.iter().enumerate() {
            for &cell in set {
                for b in (mesh as u64)
                    .to_le_bytes()
                    .into_iter()
                    .chain((cell as u64).to_le_bytes())
                {
                    hash ^= b as u64;
                    hash = hash.wrapping_mul(0x100000001b3);
                }
            }
            count += set.len();
        }
        key.push_str(&format!("|owners:{count}:{hash:016x}"));
    }
    Ok(key)
}

pub const SCHEMA: &str = "ras-commander-sloping-request/1";
pub const NATIVE_GRID_SCHEMA: &str = "ras-commander-sloping-request/2";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    #[serde(default)]
    pub grid_contract: Option<crate::stored_grid::Contract>,
    #[serde(default)]
    pub options: sloping::Options,
    pub terrain: String,
    /// EPSG code of the terrain and products; 0 or absent with `crs_geokeys`.
    #[serde(default)]
    pub epsg: u32,
    /// Terrain and product CRS as verbatim GeoKey tags, for a CRS without an
    /// EPSG code (see [`crate::crs`]).
    #[serde(default)]
    pub crs_geokeys: Option<crate::crs::GeoKeys>,
    pub crs_identity: CrsIdentity,
    pub terrain_transform: [f64; 6],
    pub window: [usize; 4],
    pub geometry_file: String,
    #[serde(default)]
    pub aoi_file: Option<String>,
    /// Export unfiltered physical polygon labels, independent of wetness/terrain nodata.
    #[serde(default)]
    pub export_physical_ownership: bool,
    pub mesh_files: Vec<String>,
    pub owner_cells: Vec<[usize; 2]>,
    /// Per mesh: a `<u4` file of strictly ascending global cell ids
    /// (`ras-commander-staged-cells/1`). With it every profile values file
    /// holds exactly those cells' WSE in that order, and geometry is the
    /// compact stencil closure of `owner_cells` (which stay global). Absent,
    /// the complete mesh is loaded and staged as before.
    #[serde(default)]
    pub staged_cells_files: Option<Vec<String>>,
    /// Internal: budget for a staged load when `max_working_bytes` is only a
    /// planning probe (grouped admission). Never deserialized.
    #[serde(skip)]
    pub(crate) load_budget: Option<u64>,
    pub profiles: Vec<Profile>,
    pub threads: usize,
    #[serde(default = "one_profile")]
    pub max_inflight_profiles: usize,
    pub max_working_bytes: u64,
    #[serde(default)]
    pub stream_outputs: bool,
    /// Retained multi-window ownership/terrain/weight ceiling. Zero disables it.
    #[serde(default = "window_budget")]
    pub window_cache_bytes: u64,
    /// Retained reconstructed timestep ceiling. Zero disables it.
    #[serde(default)]
    pub hydraulic_cache_bytes: u64,
    /// Write native LZW GeoTIFF products and stream only their completion records.
    #[serde(default)]
    pub geotiff_outputs: bool,
    /// Per mesh: HDF-ordered float32 (x, y, polyline length) face normals.
    /// With it, every profile supplies `face_velocity_files` and a velocity
    /// magnitude product is rendered (method `rasmapper-sloping-velocity/0`).
    #[serde(default)]
    pub velocity_normals_files: Option<Vec<String>>,
    /// Depth that clips velocity and feeds `derived_products`: the rendered
    /// depth (default) or the horizontal cell-constant depth.
    #[serde(default)]
    pub velocity_depth: crate::velocity::VelocityDepth,
    /// Per-profile products from that depth and velocity, in
    /// `velocity::DERIVED` names (requires velocity).
    #[serde(default)]
    pub derived_products: Vec<String>,
    /// Float32 gravity for `froude` in model units (32.174 or 9.80665).
    #[serde(default)]
    pub gravity: Option<f32>,
    /// Pixelwise maximum of each derived product over every profile, written
    /// to `max/`; per-profile products are then not written or streamed.
    #[serde(default)]
    pub reduce_max: bool,
    /// Max shear stress (`rasmapper-face-shear-max/1`): per-mesh face tables
    /// and stored output-time series; the request's single profile must be
    /// the Max profile (cell `Maximum Water Surface`).
    #[serde(default)]
    pub shear_stress: Option<crate::shear::Request>,

    /// Declares `terrain` as the top-priority source of a registered terrain.
    #[serde(default)]
    pub terrain_scope: Option<crate::terrain_scope::TerrainScope>,
    /// Optional standalone storage-area polygons (framed WKB, one per area).
    #[serde(default)]
    pub storage_areas_file: Option<String>,
    #[serde(default)]
    pub storage_area_count: usize,
    /// Optional execution backend (`"cpu"` default, `"auto"`, `"gpu"`, `"gpu_strict"`).
    #[serde(default)]
    pub accelerator: crate::gpu::Accelerator,
    /// Optional explicit GPU memory ceiling in bytes (also bounded by `max_working_bytes` on UMA).
    #[serde(default)]
    pub gpu_budget_bytes: Option<u64>,
}

fn one_profile() -> usize {
    1
}
fn window_budget() -> u64 {
    64 << 20
}

/// Retained hydraulic state is keyed on the geometry it was prepared on, the
/// options and every values file, so it is never reused across geometries.
fn hydraulic_key(
    geometry_key: &str,
    options: sloping::Options,
    base: &Path,
    values_files: &[String],
) -> Result<String, MapError> {
    let mut key = format!(
        "{}|geometry:{geometry_key}|",
        serde_json::to_string(&options).map_err(|e| MapError::Invalid(e.to_string()))?
    );
    for file in values_files {
        key.push_str(&identity(&model::resolve(base, file))?);
    }
    Ok(key)
}

fn admit_profiles(
    requested: usize,
    threads: usize,
    profiles: usize,
    budget: u64,
    serial: u64,
    additional: u64,
) -> Result<(usize, u64), MapError> {
    if serial > budget || additional == 0 || requested == 0 || threads == 0 || profiles == 0 {
        return Err(MapError::Budget(
            "sloping decoder plan exceeds budget".into(),
        ));
    }
    let limit = requested.min(threads).min(profiles);
    let extra = ((budget - serial) / additional).min((limit - 1) as u64);
    Ok((extra as usize + 1, serial + extra * additional))
}

fn map_batch<T: Sync, R: Send>(
    batch: &[T],
    pool: &rayon::ThreadPool,
    compute: impl Fn(&T) -> Result<R, MapError> + Sync + Send,
) -> Result<Vec<R>, MapError> {
    pool.install(|| batch.par_iter().map(compute).collect())
}

struct RenderedProfile {
    depth: Vec<f32>,
    wse: Vec<f32>,
    velocity: Option<Vec<f32>>,
    /// Horizontal clipping depth retained only when `reduce_max` uses horizontal clipping.
    clip_depth: Option<Vec<f32>>,
    derived: Vec<Vec<f32>>,
    shear: Option<Vec<f32>>,
    shear_seconds: f64,
    hydraulic_seconds: f64,
    render_seconds: f64,
    finalize_seconds: f64,
    velocity_seconds: f64,
    derived_seconds: f64,
    storage_render_seconds: f64,
    hydraulic_reused: bool,
    finite_pixels: usize,
    flooded_pixels: usize,
    /// `corner_fit_bound` record of a bounded request; `None` for native options.
    corner_bound: Option<Value>,
}

/// A profile's `corner_fit_bound` record, summed over its meshes; `None` for
/// native options (whose reports are unchanged).
fn corner_bound_record(
    options: sloping::Options,
    prepared: &[sloping::PreparedProfile],
) -> Option<Value> {
    let bound = options.corner_fit_bound?;
    let mut report = sloping::CornerBoundReport::default();
    for profile in prepared {
        if let Some(record) = profile.corner_bound_report() {
            report.merge(record);
        }
    }
    Some(report.to_json(bound))
}

#[allow(clippy::too_many_arguments)] // Explicit immutable geometry/window/cache borrows.
fn render(
    profile: &Profile,
    base: &Path,
    meshes: &[Mesh],
    stencils: &[Vec<Option<sloping::CellStencil>>],
    window: &sloping::RasterWindow<'_>,
    pool: &rayon::ThreadPool,
    options: sloping::Options,
    weights: Option<&sloping::PixelWeights>,
    owned_wse: Option<&sloping::OwnedCellWeights>,
    normals: Option<&[Vec<crate::velocity::FaceNormal>]>,
    vel_caches: Option<&[crate::velocity::VelocityMeshCache]>,
    owned_vel: Option<&crate::velocity::VelocityWeights>,
    foreign: &[usize],
    hydraulic_cache: Option<&Mutex<Retained<String, Vec<sloping::PreparedProfile>>>>,
    pinned: Option<&PinnedHydraulics>,
    storage: Option<&crate::storage_area::StorageAreaPixels>,
    products: &DerivedPlan<'_>,
    shear: Option<&ShearPlan>,
    source_shape: [usize; 2],
    memory: Option<&[&[f32]]>,
    geometry_key: &str,
) -> Result<RenderedProfile, MapError> {
    let tick = Instant::now();
    let needs_cells = normals.is_some() || shear.is_some();
    if memory.is_some() && needs_cells {
        return Err(MapError::Unsupported(
            "in-memory profile values are qualified for Depth/WSE only: velocity and shear stress read staged files".into(),
        ));
    }
    let cache_key =
        if memory.is_none() && (hydraulic_cache.is_some() || pinned.is_some()) && !needs_cells {
            Some(hydraulic_key(
                geometry_key,
                options,
                base,
                &profile.values_files,
            )?)
        } else {
            None
        };
    let pinned_value = pinned.and_then(|p| {
        let guard = p.lock().unwrap();
        guard
            .as_ref()
            .filter(|(key, _)| Some(key) == cache_key.as_ref())
            .map(|(_, p)| p.clone())
    });
    let cached = pinned_value.or_else(|| match (&cache_key, hydraulic_cache) {
        (Some(key), Some(cache)) => cache.lock().unwrap().get(key),
        _ => None,
    });
    let hydraulic_reused = cached.is_some();
    let mut new_prepared = Vec::new();
    let mut face_waters: Vec<Vec<sloping::FaceWater>> = Vec::new();
    let mut cell_values = Vec::new();
    if !hydraulic_reused {
        for ((mesh, stencil), filename) in meshes.iter().zip(stencils).zip(&profile.values_files) {
            let mut wse: Vec<f32> = Vec::new();
            // In-memory values are borrowed (zero copy); `new_prepared`
            // gains one entry per mesh below, so its length is the index.
            let wse_ref: &[f32] = match memory {
                Some(all) => checked_memory(all[new_prepared.len()], mesh.cells.len())?,
                None => {
                    wse = values(&model::resolve(base, filename), mesh.cells.len())?;
                    &wse
                }
            };
            // Only a staged mesh without owner cells has no faces; nothing reads it.
            if mesh.faces.is_empty() {
                new_prepared.push(sloping::PreparedProfile::unread(options));
                if normals.is_some() && options.corner_fit_bound.is_none() {
                    face_waters.push(Vec::new());
                }
            } else if normals.is_some() && options.corner_fit_bound.is_none() {
                let (prep, fw) = sloping::prepare_profile_with_faces(
                    mesh, stencil, wse_ref, 0.001, pool, options,
                )?;
                new_prepared.push(prep);
                face_waters.push(fw);
            } else {
                new_prepared.push(sloping::prepare_profile_with_options(
                    mesh, stencil, wse_ref, 0.001, pool, options,
                )?);
            }
            if needs_cells {
                cell_values.push(wse);
            }
        }
    }
    let prepared = cached.unwrap_or_else(|| Arc::new(new_prepared));
    if let (Some(key), Some(pin)) = (&cache_key, pinned) {
        *pin.lock().unwrap() = Some((key.clone(), prepared.clone()));
    }
    if !hydraulic_reused && let (Some(key), Some(cache)) = (cache_key, hydraulic_cache) {
        let bytes = prepared.iter().map(|p| p.retained_bytes()).sum::<u64>()
            + (prepared.capacity() * std::mem::size_of::<sloping::PreparedProfile>()) as u64
            + key.capacity() as u64
            + (2 * std::mem::size_of::<(String, Arc<Vec<sloping::PreparedProfile>>, u64)>()
                + std::mem::size_of::<Vec<sloping::PreparedProfile>>()
                + 2 * std::mem::size_of::<usize>()) as u64;
        cache.lock().unwrap().insert(key, prepared.clone(), bytes);
    }
    crate::terrain_scope::deny_wet_foreign(foreign, window.owner, window.owner_cells, |m, c| {
        prepared[m].is_wet(c)
    })?;
    let mut corner_bound = corner_bound_record(options, &prepared);
    let hydraulic_seconds = tick.elapsed().as_secs_f64();
    let tick = Instant::now();
    let (mut depth, mut wse) = if let Some(owned) =
        owned_wse.filter(|_| options.render_mode != sloping::RenderMode::WithFaces)
    {
        let (d_own, w_own) = owned.render_owned_simd(&prepared, 0.001, pool, true, sloping::NODATA);
        (
            owned.scatter_to_window(&d_own, sloping::NODATA),
            owned.scatter_to_window(w_own.as_deref().unwrap(), sloping::NODATA),
        )
    } else {
        sloping::render_profile_cached(stencils, &prepared, window, 0.001, pool, weights)?
    };
    let render_seconds = tick.elapsed().as_secs_f64();
    let tick = Instant::now();
    let (mut finite_pixels, mut flooded_pixels) =
        crate::finalize::apply(&mut depth, &mut wse, pool);
    let finalize_seconds = tick.elapsed().as_secs_f64();
    // The 2D render only, before any storage-area pool is composed.
    if let (Some(record), Some(excess)) = (
        corner_bound.as_mut(),
        sloping::input_excess_in_pool(&prepared, window, &wse, 0, pool),
    ) {
        record["same_profile_out_of_range"] = excess.to_json();
    }
    // Keep render_seconds scoped to the existing 2D render. Pool timing includes
    // profile-value reads, rendering and the storage flooded-pixel count.
    let mut storage_render_seconds = 0.0;
    if let Some(storage) = storage {
        let tick = Instant::now();
        let path = profile
            .storage_area_values_file
            .as_ref()
            .ok_or_else(|| MapError::Invalid("storage-area profile values missing".into()))?;
        let values = crate::storage_area::values(&model::resolve(base, path), storage.count)?;
        let (vis, fl) =
            crate::storage_area::apply_with_flooded(storage, &values, 0.0, &mut depth, &mut wse)?;
        finite_pixels += vis;
        flooded_pixels += fl;
        storage_render_seconds = tick.elapsed().as_secs_f64();
    }
    let mut derived = Vec::new();
    let mut clip_depth = None;
    let mut velocity_seconds = 0.0;
    let mut derived_seconds = 0.0;
    let velocity = match (normals, &profile.face_velocity_files) {
        (Some(normals), Some(files)) => {
            let velocity_tick = Instant::now();
            let mut face_velocity = Vec::new();
            for (mesh, file) in meshes.iter().zip(files) {
                face_velocity.push(crate::velocity::read_face_velocity(
                    &model::resolve(base, file),
                    mesh.faces.len(),
                )?);
            }
            let horizontal = match products.depth {
                crate::velocity::VelocityDepth::Rendered => None,
                crate::velocity::VelocityDepth::Horizontal => Some(
                    crate::velocity::horizontal_depth_in_pool(window, meshes, &cell_values, pool)?,
                ),
            };
            let clip = horizontal.as_deref().unwrap_or(&depth);
            let velocity = if let (Some(caches), true) =
                (vel_caches, face_waters.len() == meshes.len())
            {
                if let (Some(owned), Some(vel_w)) = (owned_wse, owned_vel) {
                    let mut nodes = Vec::with_capacity(meshes.len());
                    for (((mesh, fw), cache), (normal, fv)) in meshes
                        .iter()
                        .zip(&face_waters)
                        .zip(caches)
                        .zip(normals.iter().zip(&face_velocity))
                    {
                        nodes.push(crate::velocity::reconstruct_cached(
                            mesh, cache, fw, normal, fv, pool,
                        )?);
                    }
                    let clip_owned: Vec<f32> = owned
                        .pixel_index
                        .iter()
                        .map(|&idx| clip[idx as usize])
                        .collect();
                    let vel_owned = vel_w.render_owned_simd(
                        meshes,
                        stencils,
                        &nodes,
                        owned,
                        &clip_owned,
                        window,
                        pool,
                    )?;
                    owned.scatter_to_window(&vel_owned, f32::NAN)
                } else {
                    let cached_inputs: Vec<_> = meshes
                        .iter()
                        .zip(stencils)
                        .zip(&face_waters)
                        .zip(caches)
                        .zip(normals)
                        .zip(&face_velocity)
                        .map(|(((((mesh, stencil), fw), cache), normal), velocity)| {
                            (
                                mesh,
                                stencil.as_slice(),
                                fw.as_slice(),
                                cache,
                                normal.as_slice(),
                                velocity.as_slice(),
                            )
                        })
                        .collect();
                    crate::velocity::render_on_source_grid_cached(
                        &cached_inputs,
                        window,
                        clip,
                        pool,
                        source_shape,
                    )?
                }
            } else {
                let inputs: Vec<_> = meshes
                    .iter()
                    .zip(stencils)
                    .zip(&cell_values)
                    .zip(normals)
                    .zip(&face_velocity)
                    .map(|((((mesh, stencil), wse), normal), velocity)| {
                        (
                            mesh,
                            stencil.as_slice(),
                            wse.as_slice(),
                            normal.as_slice(),
                            velocity.as_slice(),
                        )
                    })
                    .collect();
                crate::velocity::render_on_source_grid(&inputs, window, clip, pool, source_shape)?
            };
            velocity_seconds = velocity_tick.elapsed().as_secs_f64();
            if products.reduce_max {
                clip_depth = horizontal;
            } else {
                let derived_tick = Instant::now();
                derived = crate::velocity::derive_all_in_pool(
                    products.names,
                    clip,
                    &velocity,
                    products.gravity,
                    pool,
                )?;
                derived_seconds = derived_tick.elapsed().as_secs_f64();
            }
            Some(velocity)
        }
        _ => None,
    };
    let mut shear_seconds = 0.0;
    let shear = match shear {
        Some(plan) => {
            let shear_tick = Instant::now();
            let clip =
                crate::shear::clip_depth(plan.depth, &depth, window, meshes, &cell_values, pool)?;
            let inputs: Vec<_> = meshes
                .iter()
                .zip(stencils)
                .zip(&cell_values)
                .zip(&plan.facepoints)
                .map(|(((mesh, stencil), wse), fp)| {
                    (mesh, stencil.as_slice(), wse.as_slice(), fp.as_slice())
                })
                .collect();
            let values = crate::shear::render(&inputs, window, &clip, pool, source_shape)?;
            shear_seconds = shear_tick.elapsed().as_secs_f64();
            Some(values)
        }
        None => None,
    };
    Ok(RenderedProfile {
        depth,
        wse,
        velocity,
        clip_depth,
        derived,
        shear,
        shear_seconds,
        hydraulic_seconds,
        render_seconds,
        finalize_seconds,
        velocity_seconds,
        derived_seconds,
        storage_render_seconds,
        hydraulic_reused,
        finite_pixels,
        flooded_pixels,
        corner_bound,
    })
}

/// Max shear stress of one request: facepoint values per mesh and the clip.
struct ShearPlan {
    depth: crate::velocity::VelocityDepth,
    facepoints: Vec<Vec<f32>>,
}

/// Validates the shear-stress block before any read.
fn validate_shear(req: &Request) -> Result<(), MapError> {
    let Some(shear) = &req.shear_stress else {
        return Ok(());
    };
    crate::shear::factor(&shear.units)?;
    if shear.meshes.len() != req.mesh_files.len() {
        return Err(MapError::Invalid(
            "shear_stress needs one mesh entry per mesh file".into(),
        ));
    }
    if shear
        .meshes
        .iter()
        .any(|m| m.times == 0 || m.table_rows == 0)
    {
        return Err(MapError::Invalid(
            "shear_stress needs stored output times and face tables".into(),
        ));
    }
    if req.profiles.len() != 1
        || req.options != sloping::Options::default()
        || req.reduce_max
        || req.geotiff_outputs
        || req.storage_areas_file.is_some()
        || req.storage_area_count != 0
    {
        return Err(MapError::Unsupported(
            "shear stress is the Max profile only, on plain sloping without storage areas, reduction or native GeoTIFF".into(),
        ));
    }
    Ok(())
}

/// Velocity clipping depth and derived products of one request.
struct DerivedPlan<'a> {
    depth: crate::velocity::VelocityDepth,
    names: &'a [String],
    gravity: f32,
    reduce_max: bool,
}

/// Validates the velocity-derived controls before any read.
fn validate_derived(req: &Request) -> Result<(), MapError> {
    let velocity = req.velocity_normals_files.is_some();
    let names = &req.derived_products;
    let mut seen = HashSet::new();
    if names
        .iter()
        .any(|n| !crate::velocity::DERIVED.contains(&n.as_str()) || !seen.insert(n))
    {
        return Err(MapError::Invalid(format!(
            "derived_products must be unique names from {:?}",
            crate::velocity::DERIVED
        )));
    }
    if !velocity
        && (!names.is_empty()
            || req.reduce_max
            || req.velocity_depth != crate::velocity::VelocityDepth::Rendered)
    {
        return Err(MapError::Invalid(
            "velocity_depth, derived_products and reduce_max require velocity".into(),
        ));
    }
    if names.iter().any(|n| n == "froude") && !req.gravity.is_some_and(|g| g.is_finite() && g > 0.0)
    {
        return Err(MapError::Invalid(
            "froude requires a finite positive gravity".into(),
        ));
    }
    if req.reduce_max && (names.is_empty() || req.stream_outputs || req.geotiff_outputs) {
        return Err(MapError::Invalid(
            "reduce_max requires derived_products and file outputs".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub values_files: Vec<String>,
    /// Per mesh: HDF-ordered float32 face-normal velocities of this profile.
    #[serde(default)]
    pub face_velocity_files: Option<Vec<String>>,
    /// Storage-area WSE for this profile (f32 per area), required with storage areas.
    #[serde(default)]
    pub storage_area_values_file: Option<String>,
}

#[derive(Deserialize)]
pub struct Geometry {
    #[serde(default)]
    pub vertex_elevations: Option<Vec<f32>>,
    pub cells: Vec<InputCell>,
    pub faces: Vec<InputFace>,
    pub vertices: Vec<InputVertex>,
}
#[derive(Deserialize)]
pub struct InputCell {
    pub point: [f64; 2],
    pub minimum_elevation: f32,
    #[serde(rename = "virtual")]
    pub virtual_cell: bool,
    pub faces: Vec<usize>,
}
#[derive(Deserialize)]
pub struct InputFace {
    pub cells: [usize; 2],
    pub vertices: [usize; 2],
    pub minimum_elevation: f32,
    pub perimeter: bool,
    pub polyline: Vec<[f64; 2]>,
}
#[derive(Deserialize)]
pub struct InputVertex {
    pub point: [f64; 2],
    pub faces: Vec<usize>,
    pub ccw: Vec<usize>,
    pub cw: Vec<usize>,
}

impl Geometry {
    pub fn prepare(&self) -> Result<(Mesh, Vec<Option<sloping::CellStencil>>), MapError> {
        if self
            .cells
            .iter()
            .any(|c| c.virtual_cell != (c.faces.len() == 1))
        {
            return Err(MapError::Invalid(
                "sloping virtual-cell flag contradicts topology".into(),
            ));
        }
        let faces =
            self.faces
                .iter()
                .map(|f| {
                    let a = self.cells.get(f.cells[0]).ok_or_else(|| {
                        MapError::Invalid("sloping cell address out of range".into())
                    })?;
                    let b = self.cells.get(f.cells[1]).ok_or_else(|| {
                        MapError::Invalid("sloping cell address out of range".into())
                    })?;
                    Ok(Face {
                        cells: f.cells,
                        vertices: f.vertices,
                        minimum: f.minimum_elevation,
                        perimeter: f.perimeter,
                        application: sloping::face_application(&f.polyline, [a.point, b.point])?,
                    })
                })
                .collect::<Result<Vec<_>, MapError>>()?;
        let mesh = Mesh {
            cells: self
                .cells
                .iter()
                .map(|c| Cell {
                    minimum: c.minimum_elevation,
                    virtual_cell: c.virtual_cell,
                })
                .collect(),
            faces,
            corners: self
                .vertices
                .iter()
                .map(|v| Corner {
                    point: v.point,
                    faces: v.faces.clone(),
                    ccw: v.ccw.clone(),
                    cw: v.cw.clone(),
                })
                .collect(),
        };
        let cell_faces = self
            .cells
            .iter()
            .map(|c| c.faces.clone())
            .collect::<Vec<_>>();
        let mut stencils = sloping::prepare_stencils(&mesh, &cell_faces)?;
        for (cell, stencil) in stencils.iter_mut().enumerate() {
            if let Some(stencil) = stencil {
                sloping::set_physical_ring(
                    stencil,
                    cell,
                    self.cells[cell].point,
                    self.cells[cell].faces.iter().map(|&face| {
                        let f = &self.faces[face];
                        (f.cells, f.polyline.as_slice())
                    }),
                );
            }
        }
        if let Some(elevations) = &self.vertex_elevations {
            sloping::set_vertex_elevations(&mut stencils, elevations, mesh.corners.len())?;
        }
        Ok((mesh, stencils))
    }
}

/// Validate and load (or reuse) the compact geometry of a staged cell subset
/// before the array plan, which sizes geometry from the compact rows. Every
/// load allocation is charged before it is made against the load budget less
/// what the session keeps resident meanwhile (`resident`). Nothing is stored
/// in the session here: the caller installs the geometry only once the plan is
/// admitted. Returns the geometry and whether this call prepared it.
fn staged_geometry(
    req: &Request,
    files: &[String],
    base: &Path,
    session: Option<&PreparedSession>,
    key: &str,
    owners: Vec<Vec<u32>>,
    resident: u64,
) -> Result<(Arc<CachedGeometry>, bool), MapError> {
    if files.len() != req.mesh_files.len() {
        return Err(MapError::Invalid(
            "staged_cells_files needs one file per mesh".into(),
        ));
    }
    if req.velocity_normals_files.is_some()
        || req.shear_stress.is_some()
        || req.storage_areas_file.is_some()
        || req.storage_area_count != 0
        || req.terrain_scope.is_some()
        || req.export_physical_ownership
        || req.grid_contract.is_some()
        || req.reduce_max
        || !req.derived_products.is_empty()
    {
        return Err(MapError::Unsupported(
            "staged_cells is qualified for sloping depth/WSE without velocity, shear, storage areas, terrain scope, stored grid or ownership export".into(),
        ));
    }
    // The key hashes the owner sets; a reuse also compares them, so a hash
    // collision loads the requested subset instead of reusing another.
    if let Some(s) = session
        && let Some((old, geometry)) = &s.geometry
        && old == key
        && geometry.2.as_ref().is_some_and(|g| g.owners == owners)
    {
        return Ok((geometry.clone(), false));
    }
    let allowed = req.load_budget.unwrap_or(req.max_working_bytes);
    let limit = allowed.checked_sub(resident).ok_or_else(|| {
        MapError::Budget(format!(
            "staged geometry load: resident caches need {resident} bytes, allowed {allowed} bytes"
        ))
    })?;
    let budget = crate::sloping_binary::LoadBudget::new(limit);
    // The owner sets stay with the geometry for the reuse check.
    budget.charge(
        owners.iter().map(|o| o.capacity() as u64 * 4).sum::<u64>()
            + (owners.capacity() * std::mem::size_of::<Vec<u32>>()) as u64,
        "owner sets",
    )?;
    let mut meshes = Vec::with_capacity(req.mesh_files.len());
    let mut stencils = Vec::with_capacity(req.mesh_files.len());
    let mut cells = Vec::with_capacity(req.mesh_files.len());
    let mut records = Vec::with_capacity(req.mesh_files.len());
    let mut equivalent_bytes = 0_u64;
    for ((mesh, staged), owned) in req.mesh_files.iter().zip(files).zip(&owners) {
        let staged = crate::sloping_binary::read_staged(&model::resolve(base, staged), &budget)?;
        let compact = crate::sloping_binary::load_compact(
            &model::resolve(base, mesh),
            staged,
            owned,
            &budget,
        )?;
        records.push(
            json!({"staged_cells":compact.staged.len(),"owner_cells":owned.len(),
            "faces":compact.mesh.faces.len(),"corners":compact.mesh.corners.len(),
            "parent_cells":compact.parent[0],"parent_faces":compact.parent[1],
            "parent_corners":compact.parent[2],"equivalent_bytes":compact.equivalent_bytes}),
        );
        equivalent_bytes = equivalent_bytes
            .checked_add(compact.equivalent_bytes)
            .ok_or_else(|| MapError::Budget("staged geometry size overflow".into()))?;
        meshes.push(compact.mesh);
        stencils.push(compact.stencils);
        cells.push(compact.staged);
    }
    let record = json!({"method":crate::sloping_binary::STAGED_METHOD,
        "load_budget_bytes":limit,"load_peak_charged_bytes":budget.peak(),
        "resident_charged_bytes":budget.used(),"meshes":records});
    Ok((
        Arc::new((
            meshes,
            stencils,
            Some(StagedGeometry {
                cells,
                owners,
                equivalent_bytes,
                record,
            }),
        )),
        true,
    ))
}

pub fn method_record() -> Value {
    let mut record = json!({"method_id":"rasmapper-plain-sloping/1", "backend":"rust", "experimental":true,
        "native_version_qualified":"7.0.1", "stream_outputs":true, "export_physical_ownership":true, "native_ownership":true,"aoi_mask":crate::aoi::METHOD,
        "enhanced_options":true,"enhanced_method_id":"rasmapper-sloping-with-faces/1",
        "depth_weighted_faces":true,
        "native_donation_history":true,
        "native_row_streaming":{"control":"row_stream_rows","default":0,"max":4096,
            "render_mode":"sloping","products":["depth","wse"],
            "unsupported":["slopingPretty","velocity","storage","reduce_max","consumer"],
            "retained_full_window_buffers":["ownership","terrain"]},
        "bounded_profile_concurrency":true,
        "persistent_session":true,"multi_window_cache":true,"hydraulic_cache":true,"native_geotiff_outputs":true,"native_output_products":["depth","wse"],"native_output_compression":["NONE","LZW"],"bounded_pixel_weights":true,
        "native_final_format":{"control":"final_format","compression":"DEFLATE","layout":"tiled",
            "block_size":{"default":256,"multiple_of":16,"min":16,"max":4096},
            "zlevel":{"default":6,"min":1,"max":9},"nodata":"finite Float32","full_grid":true,
            "overview_resampling":["average"],"overview_factors":"consecutive powers of two from 2",
            "overview_arithmetic":"gdal-average-cascade/1","shared_nodata_tile":true,
            "row_stream_rows":true},
        "velocity":crate::velocity::METHOD_ID,
        "velocity_depth":["rendered","horizontal"],
        "velocity_render_modes":["horizontal","sloping","slopingPretty"],
        "velocity_with_faces":crate::velocity::WITH_FACES_METHOD_ID,
        "velocity_with_faces_options":["reduce_shallow_to_horizontal","use_depth_weighted_faces"],
        "derived_products":crate::velocity::DERIVED,
        "derived_method_id":crate::velocity::DERIVED_METHOD_ID,
        "derived_max":"reduce_max/1",
        "shear_stress":crate::shear::METHOD_ID,
        "shear_stress_depth":["rendered","horizontal"],

        "terrain_scope":crate::terrain_scope::METHOD_ID,
        "storage_area_surfaces":crate::storage_area::METHOD_ID,
        "options":{"CellRenderMode":"Sloping","CellStencilMode":"JustFacepoints",
            "FacepointAdjustmentMode":"None","ShallowBehaviorMode":"None",
            "UseDepthWeightedFaces":false,"FaceWSMode":"Adjusted"},
        "native_plot_tolerance":0.001_f32,"extra_depth_cutoff":null,
        "scope":"2D cells; plain cell-corner sloping; optional storage-area level pools; no 1D, slopingPretty or additional rendering options",
        "reuse":"geometry, terrio ownership and terrain prepared once; bounded Rayon pixel and reconstruction workers"});
    record["staged_cells"] = crate::sloping_binary::STAGED_METHOD.into();
    crate::crs::advertise(&mut record);
    record
}

pub fn native_grid_method_record() -> Value {
    let mut record = json!({"method_id":"rasmapper-plain-sloping/2","backend":"rust","experimental":true,
        "native_parity_qualified":false,"grid_contracts":[crate::stored_grid::ID],
        "stream_outputs":true,"export_physical_ownership":true,"native_ownership":true,
        "aoi_mask":crate::aoi::METHOD,"bounded_profile_concurrency":true,
        "persistent_session":true,"multi_window_cache":true,"hydraulic_cache":true,
        "bounded_pixel_weights":true,"native_geotiff_outputs":true,
        "native_output_products":["depth","wse"],"native_output_compression":["NONE","LZW"],
        "native_row_streaming":{"control":"row_stream_rows","default":0,"max":4096,
            "render_mode":"sloping","products":["depth","wse"],
            "unsupported":["slopingPretty","velocity","storage","reduce_max","consumer"],
            "retained_full_window_buffers":["ownership","terrain"]},
        "native_plot_tolerance":0.001_f32,"scope":"explicit original single-source 256-tile plain corner Depth/WSE; no terrain scope, storage or velocity"});
    crate::crs::advertise(&mut record);
    record
}

/// The opt-in bounded-corner method record (`ras2fim-batch method` key
/// `sloping_bounded_corners`). Not native-parity qualified; its basis states
/// exactly where it equals `rasmapper-plain-sloping/1`.
pub fn bounded_method_record() -> Value {
    let mut record = method_record();
    let map = record.as_object_mut().unwrap();
    for key in [
        "native_version_qualified",
        "enhanced_options",
        "enhanced_method_id",
        "depth_weighted_faces",
        "velocity",
        "velocity_depth",
        "velocity_render_modes",
        "velocity_with_faces",
        "velocity_with_faces_options",
        "derived_products",
        "derived_method_id",
        "derived_max",
        "shear_stress",
        "shear_stress_depth",
    ] {
        map.remove(key);
    }
    record["method_id"] = sloping::BOUNDED_METHOD_ID.into();
    record["native_parity_qualified"] = false.into();
    record["basis"] = sloping::BOUNDED_BASIS.into();
    record["default_method_id"] = "rasmapper-plain-sloping/1".into();
    record["with_faces_method_id"] = sloping::BOUNDED_WITH_FACES_METHOD_ID.into();
    record["with_faces_status"] = "reserved; refused until qualified".into();
    record["corner_fit_bound"] = json!({
        "request_field":"options.corner_fit_bound","modes":["input_range"],
        "tolerance":"required; finite and >= 0, in WSE units; 0 recommended",
        "detection":"a corner group with 3 or more inputs whose plane fit lies outside [min(inputs) - tolerance, max(inputs) + tolerance], or is not finite; from the profile being rendered only",
        "replacement":"clamp to the nearest end of that interval; a non-finite fit becomes the mean of its inputs; unflagged corners keep their native values",
        "report":"profiles[].corner_fit_bound",
        "diagnostics":["bounded_groups_min_wet_input_depth_lt_0p1","bounded_groups_L_ge_3"]});
    record["unsupported"] = json!([
        "slopingPretty",
        "velocity",
        "derived_products",
        "reduce_max",
        "shear_stress",
        "boundary",
        "native_grid"
    ]);
    record["scope"] = "2D cells; plain cell-corner sloping with bounded corner fits; optional storage-area level pools; no 1D, slopingPretty, velocity, derived, shear or boundary products".into();
    record
}

fn selected_method(options: sloping::Options) -> Value {
    if let Some(bound) = options.corner_fit_bound {
        let mut record = bounded_method_record();
        record["options"]["CornerFitBound"] = bound.to_json();
        return record;
    }
    let mut record = method_record();
    if options.render_mode == sloping::RenderMode::WithFaces {
        record["method_id"] = "rasmapper-sloping-with-faces/1".into();
        record["options"]["CellStencilMode"] = "WithFaces".into();
        record["options"]["ShallowBehaviorMode"] = if options.reduce_shallow_to_horizontal {
            "ReduceToHorizontal"
        } else {
            "None"
        }
        .into();
        record["options"]["UseDepthWeightedFaces"] = options.use_depth_weighted_faces.into();
        record["scope"] = "physical 2D cells; cell-corner and face sloping; optional storage-area level pools; no 1D".into();
    }
    record
}

// A fixed buffer is admitted before input reads; no full-window serialization clone.
const OWNERS_IO_BYTES: usize = 64 * 1024;
fn write_physical_ownership(path: &Path, owner: &[u32]) -> Result<(), MapError> {
    let partial = path.with_extension("bin.partial");
    let mut file = fs::File::create(&partial)?;
    let mut bytes = [0u8; OWNERS_IO_BYTES];
    for labels in owner.chunks(OWNERS_IO_BYTES / 4) {
        for (label, destination) in labels.iter().zip(bytes.as_chunks_mut::<4>().0) {
            destination.copy_from_slice(&label.to_le_bytes());
        }
        file.write_all(&bytes[..labels.len() * 4])?;
    }
    file.sync_all()?;
    drop(file);
    fs::rename(partial, path)?;
    Ok(())
}

/// Commit a session report, removing exported ownership if publication fails.
fn commit_report(out: &Path, report: &Value, exported_owners: bool) -> Result<(), MapError> {
    let result = sink::write_json(&out.join("report.json"), report);
    if result.is_err() && exported_owners {
        let _ = fs::remove_file(out.join("owners.bin"));
        let _ = fs::remove_file(out.join("owners.bin.partial"));
    }
    result
}

/// Caller-held profile values (`mesh_mapper`): the same length and finite
/// checks as [`values`], without a copy.
fn checked_memory(values: &[f32], count: usize) -> Result<&[f32], MapError> {
    if values.len() != count {
        return Err(MapError::Invalid("sloping profile length mismatch".into()));
    }
    if values.iter().any(|v| !v.is_finite()) {
        return Err(MapError::Invalid(
            "sloping profiles require finite cell WSE including virtual cells".into(),
        ));
    }
    Ok(values)
}

fn values(path: &Path, count: usize) -> Result<Vec<f32>, MapError> {
    let expected = count
        .checked_mul(4)
        .ok_or_else(|| MapError::Budget("sloping values size overflow".into()))?;
    if fs::metadata(path)?.len() != expected as u64 {
        return Err(MapError::Invalid("sloping profile length mismatch".into()));
    }
    let raw = fs::read(path)?;
    if raw.len() != expected {
        return Err(MapError::Invalid("sloping profile changed size".into()));
    }
    let values: Vec<_> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| f32::from_le_bytes(*v))
        .collect();
    if values.iter().any(|v| !v.is_finite()) {
        return Err(MapError::Invalid(
            "sloping profiles require finite cell WSE including virtual cells".into(),
        ));
    }
    Ok(values)
}

pub fn run(req: &Request, base: &Path, out: &Path) -> Result<Value, MapError> {
    run_with_session(req, base, out, None)
}

pub fn run_with_session(
    req: &Request,
    base: &Path,
    out: &Path,
    session: Option<&mut PreparedSession>,
) -> Result<Value, MapError> {
    run_with_output_options(req, base, out, session, None)
}

/// Run with optional GeoTIFF product/compression controls. Existing callers keep defaults.
pub fn run_with_output_options(
    req: &Request,
    base: &Path,
    out: &Path,
    session: Option<&mut PreparedSession>,
    output: Option<&crate::native_output::OutputOptions>,
) -> Result<Value, MapError> {
    run_internal(req, base, out, session, output, None, None, false)
}

pub(crate) type FrameSink<'a> =
    dyn FnMut(&Profile, Vec<f32>, Vec<f32>, Value) -> Result<(), MapError> + 'a;

pub(crate) fn run_to_sink(
    req: &Request,
    base: &Path,
    out: &Path,
    session: &mut PreparedSession,
    consumer: &mut FrameSink<'_>,
) -> Result<Value, MapError> {
    run_internal(
        req,
        base,
        out,
        Some(session),
        None,
        Some(consumer),
        None,
        false,
    )
}

/// Resident in-memory run (`mesh_mapper`): profile values come from
/// caller-held slices (one per profile, one per mesh, in request order)
/// instead of the profiles' `values_files`, and rendered Depth/WSE frames
/// go to `consumer`. Nothing is written under `out`; it only anchors the
/// aborted-session unit records, as with [`run_to_sink`].
pub(crate) fn run_resident(
    req: &Request,
    base: &Path,
    out: &Path,
    session: &mut PreparedSession,
    memory: &[&[&[f32]]],
    consumer: &mut FrameSink<'_>,
) -> Result<Value, MapError> {
    run_internal(
        req,
        base,
        out,
        Some(session),
        None,
        Some(consumer),
        Some(memory),
        false,
    )
}

pub(crate) fn plan_with_session(
    req: &Request,
    base: &Path,
    session: &mut PreparedSession,
) -> Result<u64, MapError> {
    Ok(run_internal(
        req,
        base,
        Path::new(""),
        Some(session),
        None,
        None,
        None,
        true,
    )?["planned_bytes"]
        .as_u64()
        .unwrap())
}

#[allow(clippy::too_many_arguments)] // File, sink and in-memory deliveries share one render.
fn run_internal(
    req: &Request,
    base: &Path,
    out: &Path,
    mut session: Option<&mut PreparedSession>,
    output: Option<&crate::native_output::OutputOptions>,
    mut consumer: Option<&mut FrameSink<'_>>,
    memory: Option<&[&[&[f32]]]>,
    plan_only: bool,
) -> Result<Value, MapError> {
    let native_grid = match (req.schema.as_str(), req.grid_contract.as_ref()) {
        (SCHEMA, None) => None,
        (NATIVE_GRID_SCHEMA, Some(contract)) => {
            if !crate::stored_grid::same(contract.source_geo_transform, req.terrain_transform)
                || req.options != sloping::Options::default()
                || req.terrain_scope.is_some()
                || req.storage_areas_file.is_some()
                || req.storage_area_count != 0
                || req.velocity_normals_files.is_some()
                || !req.derived_products.is_empty()
                || req.gravity.is_some()
                || req.reduce_max
                || req.shear_stress.is_some()
                || consumer.is_some()
                || req.profiles.iter().any(|p| {
                    p.storage_area_values_file.is_some() || p.face_velocity_files.is_some()
                })
            {
                return Err(MapError::Unsupported("stored tile grid requires original plain corner Depth/WSE without storage, terrain scope, velocity or consumer".into()));
            }
            Some(contract.validate(req.window)?)
        }
        _ => {
            return Err(MapError::Unsupported(
                "sloping schema and stored grid contract must be selected together".into(),
            ));
        }
    };
    if req.export_physical_ownership
        && (req.aoi_file.is_some()
            || req.terrain_scope.is_some()
            || req.storage_areas_file.is_some()
            || req.storage_area_count != 0
            || req
                .profiles
                .iter()
                .any(|p| p.storage_area_values_file.is_some())
            || consumer.is_some())
    {
        return Err(MapError::Unsupported(
            "export_physical_ownership requires unfiltered physical geometry without AOI, terrain_scope, embedded storage or consumer".into(),
        ));
    }
    if let Some(output) = output {
        output.validate()?;
        if !req.geotiff_outputs {
            return Err(MapError::Unsupported(
                "output options require native geotiff_outputs".into(),
            ));
        }
    }
    let defaults = crate::native_output::OutputOptions::default();
    let selected = output.unwrap_or(&defaults);
    let deliver_files = consumer.is_none();
    let row_stream_rows = selected.row_stream_rows;
    if row_stream_rows > 0
        && (!req.geotiff_outputs
            || !req.stream_outputs
            || req.options.render_mode != sloping::RenderMode::Corners
            || req.velocity_normals_files.is_some()
            || req.storage_areas_file.is_some()
            || req.reduce_max
            || req.shear_stress.is_some()
            || consumer.is_some())
    {
        return Err(MapError::Unsupported("row streaming requires plain-corner native GeoTIFF without velocity, storage, reduction or consumer".into()));
    }

    req.options.validate()?;
    if req.options.corner_fit_bound.is_some()
        && (req.velocity_normals_files.is_some()
            || !req.derived_products.is_empty()
            || req.reduce_max
            || req.shear_stress.is_some()
            || req.profiles.iter().any(|p| p.face_velocity_files.is_some()))
    {
        return Err(MapError::Unsupported(format!(
            "{} is qualified for Depth/WSE only: velocity, derived products, reduce_max and shear stress are refused",
            sloping::BOUNDED_METHOD_ID
        )));
    }
    validate_derived(req)?;
    validate_shear(req)?;
    if req.shear_stress.is_some() && consumer.is_some() {
        return Err(MapError::Unsupported(
            "shear stress is delivered as files or streams, not to a consumer".into(),
        ));
    }
    if req.geotiff_outputs && (!req.stream_outputs || req.velocity_normals_files.is_some()) {
        return Err(MapError::Unsupported(
            "native GeoTIFF requires stream_outputs and no velocity".into(),
        ));
    }
    if let Some(scope) = &req.terrain_scope {
        scope.validate()?;
        if req.options.render_mode == sloping::RenderMode::WithFaces {
            return Err(MapError::Unsupported(
                "terrain_scope is qualified for plain sloping only".into(),
            ));
        }
    }
    let started = Instant::now();
    let [col, row, width, height] = req.window;
    let count = width
        .checked_mul(height)
        .filter(|&n| n > 0 && n <= model::MAX_PROFILE_PIXELS as usize)
        .ok_or_else(|| MapError::Budget("sloping window empty or too large".into()))?;
    // Final delivery placement is resolved from the request alone, before any read.
    let final_layout = selected
        .final_format
        .as_ref()
        .map(|format| {
            let gt = req.terrain_transform;
            crate::final_tiff::Layout::new(
                format,
                width,
                height,
                [
                    gt[0] + col as f64 * gt[1],
                    gt[1],
                    0.,
                    gt[3] + row as f64 * gt[5],
                    0.,
                    gt[5],
                ],
            )
        })
        .transpose()?;
    // Final delivery is qualified against terrain-derived framing only.
    if final_layout.is_some() && (native_grid.is_some() || req.shear_stress.is_some()) {
        return Err(MapError::Unsupported(
            "final_format is not qualified with the stored tile grid contract or shear stress"
                .into(),
        ));
    }
    let crs = crate::crs::OutputCrs::resolve(req.epsg, req.crs_geokeys.as_ref())?;
    if final_layout.is_some() {
        // Same refusal as final_tiff::Writer::create, before any read.
        crate::final_tiff::check_crs(&crs)?;
    }
    if !matches!(req.schema.as_str(), SCHEMA | NATIVE_GRID_SCHEMA)
        || !(1..=64).contains(&req.threads)
        || !(1..=64).contains(&req.max_inflight_profiles)
        || crs == crate::crs::OutputCrs::Epsg(0)
        || req.mesh_files.is_empty()
        || req.owner_cells.is_empty()
        || req.owner_cells.len() >= u32::MAX as usize
        || req.profiles.is_empty()
    {
        return Err(MapError::Invalid("invalid sloping request".into()));
    }
    if let Some(files) = &req.velocity_normals_files
        && files.len() != req.mesh_files.len()
    {
        return Err(MapError::Invalid(
            "velocity_normals_files needs one file per mesh".into(),
        ));
    }
    if req.profiles.iter().any(|p| {
        p.face_velocity_files.is_some() != req.velocity_normals_files.is_some()
            || p.face_velocity_files
                .as_ref()
                .is_some_and(|f| f.len() != req.mesh_files.len())
    }) {
        return Err(MapError::Invalid(
            "velocity_normals_files and every profile's face_velocity_files (one per mesh) go together".into(),
        ));
    }
    let storage = crate::horizontal::validate_storage_fields(
        req.storage_areas_file.as_ref(),
        req.storage_area_count,
        req.profiles
            .iter()
            .map(|p| p.storage_area_values_file.as_ref()),
    )?;
    if storage && req.velocity_normals_files.is_some() {
        return Err(MapError::Unsupported(
            "velocity is not qualified with storage-area surfaces".into(),
        ));
    }
    if let Some(all) = memory {
        // Caller-held values (mesh_mapper) ride the plain Depth/WSE consumer
        // path only: every other values consumer reads staged files.
        if consumer.is_none()
            || all.len() != req.profiles.len()
            || all.iter().any(|m| m.len() != req.mesh_files.len())
            || req.velocity_normals_files.is_some()
            || req.shear_stress.is_some()
            || storage
            || req.geotiff_outputs
            || req.stream_outputs
            || !matches!(req.accelerator, crate::gpu::Accelerator::Cpu)
        {
            return Err(MapError::Unsupported(
                "in-memory profile values require plain Depth/WSE delivery to a consumer on the CPU backend".into(),
            ));
        }
    }
    let mut ids = HashSet::new();
    for profile in &req.profiles {
        model::validate_id(&profile.id)?;
        if !ids.insert(model::id_key(&profile.id))
            || profile.values_files.len() != req.mesh_files.len()
        {
            return Err(MapError::Invalid(
                "duplicate sloping profile id or mesh value count mismatch".into(),
            ));
        }
    }
    let geometry_bytes = req
        .mesh_files
        .iter()
        .chain(std::iter::once(&req.geometry_file))
        .chain(req.aoi_file.iter())
        .chain(req.storage_areas_file.iter())
        .try_fold(0_u64, |sum, p| {
            sum.checked_add(fs::metadata(model::resolve(base, p))?.len())
                .ok_or_else(|| MapError::Budget("sloping geometry size overflow".into()))
        })?;
    let cache = TERRAIN_CACHE_BYTES;
    let persistent_bytes = if session.is_some() {
        req.window_cache_bytes
    } else {
        0
    };
    let hydraulic_bytes = if session.is_some() {
        req.hydraulic_cache_bytes
    } else {
        0
    };
    let mut staged_key = None;
    let staged = match &req.staged_cells_files {
        Some(files) => {
            if files.len() != req.mesh_files.len() {
                return Err(MapError::Invalid(
                    "staged_cells_files needs one file per mesh".into(),
                ));
            }
            let owners = staged_owner_sets(req)?;
            let key = geometry_key_with(req, base, Some(&owners))?;
            // Resident while it loads: the terrain block cache, the window and
            // hydraulic caches (this request's budgets, or more while caches
            // from an earlier, larger request are still held: they shrink to
            // these budgets only after the load) and any current geometry it
            // may replace (a different key, or the same key over other owner
            // sets), and a grouped profile's pinned hydraulic state.
            let (retained_windows, retained_hydraulics, pinned) =
                session.as_ref().map_or((0, 0, 0), |s| {
                    (
                        s.windows.bytes(),
                        s.hydraulics.lock().unwrap().bytes(),
                        s.pinned_hydraulics
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map_or(0, |(_, p)| p.iter().map(|p| p.retained_bytes()).sum()),
                    )
                });
            let old = session
                .as_ref()
                .filter(|s| {
                    s.geometry.as_ref().is_some_and(|(k, g)| {
                        k != &key || g.2.as_ref().is_some_and(|g| g.owners != owners)
                    })
                })
                .map_or(0, |s| s.geometry_resident);
            let resident = cache
                .checked_add(persistent_bytes.max(retained_windows))
                .and_then(|v| v.checked_add(hydraulic_bytes.max(retained_hydraulics)))
                .and_then(|v| v.checked_add(pinned))
                .and_then(|v| v.checked_add(old))
                .ok_or_else(|| MapError::Budget("staged geometry plan overflow".into()))?;
            let loaded =
                staged_geometry(req, files, base, session.as_deref(), &key, owners, resident)?;
            staged_key = Some(key);
            Some(loaded)
        }
        None => None,
    };
    let binary_bytes = match &staged {
        // The compact rows' binary size takes the complete mesh's place in the
        // same conservative geometry allowance.
        Some((geometry, _)) => geometry.2.as_ref().unwrap().equivalent_bytes,
        None => req.mesh_files.iter().try_fold(0_u64, |sum, name| {
            sum.checked_add(crate::sloping_binary::input_bytes(&model::resolve(
                base, name,
            ))?)
            .ok_or_else(|| MapError::Budget("sloping binary geometry size overflow".into()))
        })?,
    };
    let geometry_bytes = geometry_bytes
        .checked_add(binary_bytes)
        .ok_or_else(|| MapError::Budget("sloping geometry size overflow".into()))?;
    // JSON parsing, topology, stencils, one hydraulic profile and IO copies are
    // conservatively admitted, rather than claiming an OS-enforced RSS limit.
    if let Some(s) = session.as_mut() {
        s.windows.resize(persistent_bytes);
        s.hydraulics.lock().unwrap().resize(hydraulic_bytes);
    }
    let aoi_scratch = crate::aoi::scratch_bytes(
        req.aoi_file
            .as_ref()
            .map(|p| model::resolve(base, p))
            .as_deref(),
        req.threads,
    )?;
    let planned = (count as u64)
        .checked_mul(
            if req.options.render_mode == sloping::RenderMode::WithFaces {
                56
            } else if row_stream_rows > 0 {
                32
            } else {
                40
            },
        )
        .and_then(|v| {
            geometry_bytes
                .checked_mul(
                    if req.options.render_mode == sloping::RenderMode::WithFaces {
                        20
                    } else if req.options.corner_fit_bound.is_some() {
                        // The bound's transient per-vertex records and per-cell
                        // input maxima, within two more geometry-sized shares.
                        18
                    } else {
                        16
                    },
                )
                .and_then(|g| v.checked_add(g))
        })
        .and_then(|v| {
            v.checked_add(if row_stream_rows > 0 {
                (width as u64)
                    .checked_mul(height.min(row_stream_rows) as u64)?
                    .checked_mul(8)?
                    .checked_add((width as u64).checked_mul(8)?.max(2 * 256 * 1024))?
            } else {
                0
            })
        })
        // Final delivery writer: one per product while row streaming, else one at a time.
        .and_then(|v| match &final_layout {
            None => Some(v),
            Some(layout) => v.checked_add(layout.planned_bytes(req.threads)?.checked_mul(
                if row_stream_rows > 0 {
                    selected.products.len() as u64
                } else {
                    1
                },
            )?),
        })
        .and_then(|v| v.checked_add(cache))
        .and_then(|v| v.checked_add(persistent_bytes))
        .and_then(|v| v.checked_add(hydraulic_bytes))
        .and_then(|v| v.checked_add(aoi_scratch))
        .and_then(|v| {
            v.checked_add(if req.export_physical_ownership {
                OWNERS_IO_BYTES as u64
            } else {
                0
            })
        })
        // Terrain scope: one validity byte per expanded-window pixel.
        .and_then(|v| {
            v.checked_add(if req.terrain_scope.is_some() {
                (width as u64 + 2) * (height as u64 + 2)
            } else {
                0
            })
        })
        // Storage areas: forward/reverse label burns, the AOI mask and sparse pixel lists.
        .and_then(|v| v.checked_add(if storage { count as u64 * 28 } else { 0 }))
        .ok_or_else(|| MapError::Budget("sloping array plan overflow".into()))?;
    if planned > req.max_working_bytes {
        return Err(MapError::Budget("sloping array plan exceeds budget".into()));
    }
    let key = if session.is_some() {
        match staged_key {
            // The identity the staged geometry was loaded or reused under.
            Some(key) => key,
            None => geometry_key(req, base)?,
        }
    } else {
        String::new()
    };
    let terrain_path = model::resolve(base, &req.terrain);
    let terrain_key = if let Some(s) = session.as_ref() {
        format!(
            "{}:{}:{}",
            match &s.grouped_terrain {
                Some((path, found)) if path == &terrain_path => found.clone(),
                _ => identity(&terrain_path)?,
            },
            match &crs {
                crate::crs::OutputCrs::Epsg(code) => code.to_string(),
                crate::crs::OutputCrs::GeoKeys(keys) => format!("geokeys-{}", keys.fnv1a64()),
            },
            serde_json::to_string(&req.crs_identity)
                .map_err(|e| MapError::Invalid(e.to_string()))?
        )
    } else {
        String::new()
    };
    let terrain_reused = session.as_ref().is_some_and(|s| {
        s.terrain
            .as_ref()
            .is_some_and(|(key, _)| key == &terrain_key)
    });
    if !terrain_reused && let Some(s) = session.as_mut() {
        s.terrain = None;
        s.windows.clear();
    }
    if !terrain_reused && let Some(s) = session.as_mut() {
        s.terrain_preparations += 1;
    }
    if let Some(s) = session.as_mut()
        && s.pool
            .as_ref()
            .is_some_and(|(threads, _)| *threads != req.threads)
    {
        s.pool = None;
    }
    let pool = if let Some((threads, pool)) = session
        .as_ref()
        .and_then(|s| s.pool.as_ref())
        .filter(|(threads, _)| *threads == req.threads)
    {
        let _ = threads;
        pool.clone()
    } else {
        Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(req.threads)
                .build()
                .map_err(|e| MapError::Internal(e.to_string()))?,
        )
    };
    if let Some(s) = session.as_mut() {
        s.pool = Some((req.threads, pool.clone()));
    }
    let terrain = if terrain_reused {
        session
            .as_ref()
            .unwrap()
            .terrain
            .as_ref()
            .unwrap()
            .1
            .clone()
    } else {
        Arc::new(pool.install(|| {
            NativeTerrain::open_crs(
                model::resolve(base, &req.terrain)
                    .to_str()
                    .ok_or_else(|| MapError::Invalid("terrain path is not UTF8".into()))?,
                &crs,
                &req.crs_identity,
                QueryConvention::PixelCenter,
                NodataPolicy::Dry,
                cache,
            )
        })?)
    };
    if let Some(s) = session.as_mut() {
        s.terrain = Some((terrain_key.clone(), terrain.clone()));
    }
    if terrain.nodata.is_none()
        || terrain.gt != req.terrain_transform
        || (terrain.gt[1] + terrain.gt[5]).abs() > terrain.gt[1].abs() * 1e-12
        || col.checked_add(width).is_none_or(|v| v > terrain.width)
        || row.checked_add(height).is_none_or(|v| v > terrain.height)
        || terrain.max_block_bytes() > cache
    {
        return Err(MapError::Unsupported(
            "sloping terrain identity, square grid, block or window mismatch".into(),
        ));
    }
    if let Some(layout) = native_grid
        && (layout.width != terrain.width
            || layout.height != terrain.height
            || !crate::stored_grid::same(layout.source, terrain.gt)
            || terrain.block != (256, 256))
    {
        return Err(MapError::Unsupported(
            "stored grid source transform, dimensions or original tile layout mismatch".into(),
        ));
    }
    let admitted = planned
        .checked_add(
            if req.options.render_mode == sloping::RenderMode::WithFaces {
                (terrain.block.0 as u64)
                    .checked_mul(terrain.block.1 as u64)
                    .and_then(|v| v.checked_mul(req.threads as u64))
                    .and_then(|v| v.checked_mul(64))
                    .ok_or_else(|| {
                        MapError::Budget("native donation replay tile plan overflow".into())
                    })?
            } else {
                0
            },
        )
        .ok_or_else(|| MapError::Budget("native donation replay plan overflow".into()))?
        .checked_add(
            terrain
                .decoder_transient_bytes_per_load()
                .checked_mul(req.threads as u64)
                .ok_or_else(|| MapError::Budget("sloping parallel decoder plan overflow".into()))?,
        )
        .ok_or_else(|| MapError::Budget("sloping decoder plan overflow".into()))?;
    // Retain the serial plan. Each additional slot conservatively reserves
    // output/work arrays and the existing full geometry/hydraulic allowance.
    // This is planned admission, not an OS-enforced RSS limit.
    let additional = (count as u64)
        .checked_mul(
            if req.options.render_mode == sloping::RenderMode::WithFaces {
                32
            } else {
                16
            },
        )
        .and_then(|v| {
            geometry_bytes
                .checked_mul(
                    if req.options.render_mode == sloping::RenderMode::WithFaces {
                        20
                    } else if req.options.corner_fit_bound.is_some() {
                        // The bound's transient per-vertex records and per-cell
                        // input maxima, within two more geometry-sized shares.
                        18
                    } else {
                        16
                    },
                )
                .and_then(|g| v.checked_add(g))
        })
        .ok_or_else(|| MapError::Budget("sloping concurrent profile plan overflow".into()))?;
    // Velocity, an optional horizontal clipping depth and each derived array
    // per in-flight profile; the max accumulators once.
    let velocity_arrays = if req.velocity_normals_files.is_some() {
        1 + u64::from(req.velocity_depth == crate::velocity::VelocityDepth::Horizontal)
            + req.derived_products.len() as u64
    } else {
        0
    };
    // Shear: its output and an optional horizontal clipping depth.
    let velocity_arrays = velocity_arrays
        + req.shear_stress.as_ref().map_or(0, |s| {
            1 + u64::from(s.depth == crate::velocity::VelocityDepth::Horizontal)
        });
    let per_profile = (count as u64)
        .checked_mul(4 * velocity_arrays)
        .ok_or_else(|| MapError::Budget("velocity product plan overflow".into()))?;
    let reduce = if req.reduce_max {
        (count as u64)
            .checked_mul(4 * req.derived_products.len() as u64)
            .ok_or_else(|| MapError::Budget("max reduction plan overflow".into()))?
    } else {
        0
    };
    // The shear face pass (tables, normals, one output time's rows and
    // per-face/facepoint arrays) runs once, before any profile.
    let shear_face_pass = match &req.shear_stress {
        Some(shear) => crate::shear::planned_bytes(base, shear)?,
        None => 0,
    };
    let admitted = admitted
        .checked_add(per_profile)
        .and_then(|v| v.checked_add(reduce))
        .and_then(|v| v.checked_add(shear_face_pass))
        .ok_or_else(|| MapError::Budget("velocity product plan overflow".into()))?;
    let additional = additional
        .checked_add(per_profile)
        .ok_or_else(|| MapError::Budget("velocity product plan overflow".into()))?;
    let (effective, admitted) = admit_profiles(
        if row_stream_rows > 0 {
            1
        } else {
            req.max_inflight_profiles
        },
        req.threads,
        req.profiles.len(),
        req.max_working_bytes,
        admitted,
        additional,
    )?;
    let plain_sloping_resident_eligible = req.reduce_max
        && !req.derived_products.is_empty()
        && req.options.render_mode != sloping::RenderMode::WithFaces
        && req.options.corner_fit_bound.is_none()
        && req.storage_areas_file.is_none()
        && req.shear_stress.is_none()
        && row_stream_rows == 0
        && consumer.is_none()
        && req.profiles.len() >= 2;
    // Admit GPU against the finalized CPU plan (including velocity, reduction,
    // shear, and concurrent profile slots) so UMA headroom is never double-spent.
    #[allow(unused_mut)]
    let (gpu_admitted, gpu_budget, mut gpu_fallback) = if !req.accelerator.is_cpu_only() {
        if !req.reduce_max || req.derived_products.is_empty() {
            if req.accelerator == crate::gpu::Accelerator::GpuStrict {
                return Err(MapError::Unsupported(
                    "gpu_strict in sloping requires reduce_max with derived_products".into(),
                ));
            }
            (
                false,
                0,
                Some("sloping GPU path accelerates reduce_max derived_products only".into()),
            )
        } else if plain_sloping_resident_eligible {
            // Resident plain-corner sloping+velocity GPU path streams compact per-cell
            // scalars (KB/step instead of full rasters), so it beats CPU on both discrete
            // and UMA GPUs. Validate adapter availability now; exact VRAM admission runs
            // once `OwnedCellWeights` and `VelocityWeights` are prepared.
            crate::gpu::admit_budget(
                req.accelerator,
                req.gpu_budget_bytes,
                req.max_working_bytes,
                admitted,
                65536,
                req.profiles.len() >= 8,
            )?
        } else {
            let gpu_est = (count as u64)
                .saturating_mul((2 + req.derived_products.len().max(1) as u64) * 4)
                .saturating_add(65536);
            crate::gpu::admit_budget(
                req.accelerator,
                req.gpu_budget_bytes,
                req.max_working_bytes,
                admitted,
                gpu_est,
                // Kill-Test 0B: per-step PCIe pixel upload is slower than fused AVX-512 CPU
                // on discrete GPUs, so `auto` offloads only on UMA shared-memory iGPUs.
                crate::gpu::is_uma() && count >= 131_072 && req.profiles.len() >= 8,
            )?
        }
    } else {
        (false, 0, None)
    };
    let _ = (gpu_admitted, gpu_budget);
    // Release an incompatible previous model only now that this request is
    // admitted, so a terrain or budget refusal above keeps it for the next
    // compatible request. A staged subset loaded under the same key (a hash
    // collision of its owner sets) is incompatible too.
    let staged_loaded = staged.as_ref().is_some_and(|(_, loaded)| *loaded);
    if let Some(s) = session.as_mut()
        && s.geometry
            .as_ref()
            .is_some_and(|(old, _)| old != &key || staged_loaded)
    {
        s.geometry = None;
        *s.pinned_hydraulics.lock().unwrap() = None;
        s.hydraulics.lock().unwrap().clear();
        s.windows.clear();
    }
    // A staged geometry prepared for this request joins the session only now
    // that the request is admitted; a refusal above leaves the session as it was.
    if let Some((geometry, true)) = &staged
        && let Some(s) = session.as_mut()
    {
        s.geometry = Some((key.clone(), geometry.clone()));
        s.geometry_resident = geometry_bytes.saturating_mul(16);
        s.geometry_preparations += 1;
    }
    if plan_only {
        return Ok(json!({"planned_bytes":admitted}));
    }
    if deliver_files {
        fs::create_dir(out)?;
    }
    let mut report = json!({"schema":if native_grid.is_some(){"ras-commander-sloping-report/2"}else{"ras-commander-sloping-report/1"},"status":"in_progress", "method":if native_grid.is_some(){native_grid_method_record()}else{selected_method(req.options)},
        "threads":req.threads,"window":req.window,"planned_bytes":admitted,
        "requested_inflight_profiles":req.max_inflight_profiles,"effective_inflight_profiles":effective,
        "additional_profile_planned_bytes":additional,"profiles":[]});
    if crs.geokeys().is_some() {
        report["output_crs"] = crs.echo();
    }
    if let Some(layout) = native_grid {
        report["grid_contract"] = json!(req.grid_contract);
        report["source_geo_transform"] = json!(terrain.gt);
        report["output_geo_transform"] = json!(layout.output);
        report["geo_transform"] = json!(layout.window_transform(req.window));
    }
    if deliver_files {
        commit_report(out, &report, req.export_physical_ownership)?;
    }
    let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> Result<(), MapError> {
            let tick = Instant::now();
            let staged_loaded = staged.as_ref().is_some_and(|(_, loaded)| *loaded);
            let geometry_reused = !staged_loaded
                && session
                    .as_ref()
                    .is_some_and(|s| s.geometry.as_ref().is_some_and(|(old, _)| old == &key));
            if !geometry_reused
                && !staged_loaded
                && let Some(s) = session.as_mut()
            {
                s.geometry = None;
                s.hydraulics.lock().unwrap().clear();
                s.windows.clear();
            }
            if !geometry_reused
                && !staged_loaded
                && let Some(s) = session.as_mut()
            {
                s.geometry_preparations += 1;
            }
            let geometry = if let Some((geometry, _)) = &staged {
                geometry.clone()
            } else if geometry_reused {
                session
                    .as_ref()
                    .unwrap()
                    .geometry
                    .as_ref()
                    .unwrap()
                    .1
                    .clone()
            } else {
                let mut meshes = Vec::new();
                let mut stencils = Vec::new();
                for filename in &req.mesh_files {
                    let source = crate::sloping_binary::load(&model::resolve(base, filename))?;
                    let (mesh, stencil) = source.prepare()?;
                    meshes.push(mesh);
                    stencils.push(stencil);
                }
                Arc::new((meshes, stencils, None))
            };
            if let Some(s) = session.as_mut() {
                s.geometry = Some((key.clone(), geometry.clone()));
                s.geometry_resident = geometry_bytes.saturating_mul(16);
            }
            let (meshes, stencils, staged_cells) = &*geometry;
            // Pixel ownership labels stay global; stencils/profiles are compact.
            let owner_cells: Vec<[usize; 2]> = match staged_cells {
                Some(subset) => req
                    .owner_cells
                    .iter()
                    .map(|&[mesh, cell]| {
                        subset
                            .cells
                            .get(mesh)
                            .and_then(|cells| {
                                u32::try_from(cell)
                                    .ok()
                                    .and_then(|c| cells.binary_search(&c).ok())
                            })
                            .map(|local| [mesh, local])
                            .ok_or_else(|| {
                                MapError::Invalid(
                                    "staged cells must include every owner cell".into(),
                                )
                            })
                    })
                    .collect::<Result<_, _>>()?,
                None => req.owner_cells.clone(),
            };
            if let Some(subset) = staged_cells {
                report["staged_cells"] = subset.record.clone();
            }
            let velocity_normals = req
                .velocity_normals_files
                .as_ref()
                .map(|files| -> Result<Vec<_>, MapError> {
                    files
                        .iter()
                        .zip(meshes)
                        .map(|(file, mesh)| {
                            crate::velocity::read_normals(
                                &model::resolve(base, file),
                                mesh.faces.len(),
                            )
                        })
                        .collect()
                })
                .transpose()?;
            let velocity_mesh_caches = velocity_normals
                .as_ref()
                .map(|normals_list| -> Result<Vec<_>, MapError> {
                    meshes
                        .iter()
                        .zip(stencils)
                        .zip(normals_list)
                        .map(|((mesh, stencil), normals)| {
                            crate::velocity::VelocityMeshCache::prepare(
                                mesh, stencil, normals, &pool,
                            )
                        })
                        .collect()
                })
                .transpose()?;
            if velocity_normals.is_some() {
                report["velocity"] = json!({"method": crate::velocity::method_record(),
                    "velocity_depth": match req.velocity_depth {
                        crate::velocity::VelocityDepth::Rendered => "rendered",
                        crate::velocity::VelocityDepth::Horizontal => "horizontal",
                    },
                    "derived_products": req.derived_products, "reduce_max": req.reduce_max});
            }
            let plan = DerivedPlan {
                depth: req.velocity_depth,
                names: &req.derived_products,
                gravity: req.gravity.unwrap_or(f32::NAN),
                reduce_max: req.reduce_max,
            };
            let shear_plan = match &req.shear_stress {
                Some(shear) => {
                    let shear_tick = Instant::now();
                    let factor = crate::shear::factor(&shear.units)?;
                    let mut facepoints = Vec::with_capacity(meshes.len());
                    let mut faces = Vec::with_capacity(meshes.len());
                    for (m, (mesh, input)) in meshes.iter().zip(&shear.meshes).enumerate() {
                        let normals = crate::velocity::read_normals(
                            &model::resolve(base, &input.normals_file),
                            mesh.faces.len(),
                        )?;
                        let tables = crate::shear::read_tables(
                            &model::resolve(base, &input.tables_info_file),
                            &model::resolve(base, &input.tables_values_file),
                            mesh.faces.len(),
                            input.table_rows,
                        )?;
                        let geometry = crate::shear::FaceGeometry::new(mesh, &normals, &tables)?;
                        let max = crate::shear::face_max_from_files(
                            &geometry,
                            &model::resolve(base, &input.water_surface_file),
                            &model::resolve(base, &input.face_velocity_file),
                            input.times,
                            factor,
                            &pool,
                        )?;
                        if deliver_files {
                            crate::horizontal::write_values(
                                &out.join(format!("shear_face_max-{m}.bin")),
                                &max,
                            )?;
                        }
                        faces.push(json!({"faces": max.len(), "times": input.times,
                            "nonzero_faces": max.iter().filter(|&&v| v > 0.0).count()}));
                        facepoints.push(crate::shear::facepoint_values(mesh, &max));
                    }
                    report["shear_stress"] = json!({"method": crate::shear::method_record(),
                        "units": shear.units, "factor": factor,
                        "depth": match shear.depth {
                            crate::velocity::VelocityDepth::Rendered => "rendered",
                            crate::velocity::VelocityDepth::Horizontal => "horizontal",
                        },
                        "face_files": deliver_files.then(|| (0..meshes.len()).map(|m| format!("shear_face_max-{m}.bin")).collect::<Vec<_>>()),
                        "meshes": faces,
                        "face_seconds": shear_tick.elapsed().as_secs_f64()});
                    Some(ShearPlan {
                        depth: shear.depth,
                        facepoints,
                    })
                }
                None => None,
            };
            #[cfg(feature = "gpu")]
            let mut gpu_derived: Option<crate::gpu::DerivedMaxSession> = None;
            let mut maxima: Vec<Vec<f32>> = Vec::new();
            report["session"] = json!({"terrain_reused":terrain_reused,"geometry_reused":geometry_reused,"retained_window_budget_bytes":persistent_bytes});
            for &[mesh, cell] in &owner_cells {
                if mesh >= meshes.len()
                    || cell >= meshes[mesh].cells.len()
                    || meshes[mesh].cells[cell].virtual_cell
                {
                    return Err(MapError::Invalid(
                        "sloping ownership requires physical mesh cells".into(),
                    ));
                }
            }
            report["geometry_prepare_seconds"] = tick.elapsed().as_secs_f64().into();
            report["ownership_prepare_seconds"] = 0.0.into();
            report["terrain_prepare_seconds"] = 0.0.into();
            let transform = native_grid
                .map(|layout| layout.window_transform(req.window))
                .unwrap_or([
                    terrain.gt[0] + col as f64 * terrain.gt[1],
                    terrain.gt[1],
                    0.,
                    terrain.gt[3] + row as f64 * terrain.gt[5],
                    0.,
                    terrain.gt[5],
                ]);
            let grid = terrio::ops::rasterize::Grid {
                geo_transform: transform,
                cols: width,
                rows: height,
                crs: Default::default(),
            };
            let tick = Instant::now();
            let window_key = if session.is_some() {
                (
                    format!("{}:{:?}", terrain_key, req.grid_contract),
                    key.clone(),
                    req.window,
                    req.owner_cells.clone(),
                    fs::read(model::resolve(base, &req.geometry_file))?,
                    req.aoi_file
                        .as_ref()
                        .map(|p| fs::read(model::resolve(base, p)))
                        .transpose()?,
                    req.terrain_scope.is_some(),
                )
            } else {
                (
                    String::new(),
                    String::new(),
                    req.window,
                    Vec::new(),
                    Vec::new(),
                    None,
                    req.terrain_scope.is_some(),
                )
            };
            let cached_window = session.as_mut().and_then(|s| s.windows.get(&window_key));
            let window_reused = cached_window.is_some();
            let mut data = if let Some(data) = cached_window {
                data
            } else {
                let cells = crate::ownership::load(
                    &model::resolve(base, &req.geometry_file),
                    req.owner_cells.len(),
                    false,
                )?;
                let mut owner = pool.install(|| {
                    if let Some(layout) = native_grid {
                        let squares: Vec<_> = owner_cells
                            .iter()
                            .map(|&[mesh, cell]| {
                                stencils[mesh][cell].as_ref().and_then(|s| s.square)
                            })
                            .collect();
                        crate::ownership::burn_stored(cells, &layout, req.window, &squares)
                    } else {
                        crate::ownership::burn(cells, grid.clone())
                    }
                })?;
                if let Some(filename) = &req.aoi_file {
                    let mask = pool.install(|| {
                        crate::aoi::mask(
                            &model::resolve(base, filename),
                            native_grid.map_or(terrain.gt, |l| l.output),
                            req.window,
                        )
                    })?;
                    pool.install(|| {
                        owner
                            .par_iter_mut()
                            .zip(mask.par_iter())
                            .for_each(|(label, &m)| {
                                if m == 0 {
                                    *label = 0;
                                }
                            })
                    });
                }
                report["ownership_prepare_seconds"] = tick.elapsed().as_secs_f64().into();
                let tick = Instant::now();
                let mut ground = vec![sloping::NODATA; count];
                let (bw, bh) = terrain.block;
                // Disjoint stripes end on original source block rows, even when
                // the request starts partway through a block.
                let mut validity = req.terrain_scope.as_ref().map(|_| vec![false; count]);
                let mut remaining_ground = ground.as_mut_slice();
                let mut remaining_validity = validity.as_deref_mut();
                let mut stripes = Vec::new();
                for (offset, rows) in source_row_stripes(row, height, bh) {
                    let (destination, rest) = remaining_ground.split_at_mut(rows * width);
                    remaining_ground = rest;
                    let flags = if let Some(values) = remaining_validity.take() {
                        let (flags, rest) = values.split_at_mut(rows * width);
                        remaining_validity = Some(rest);
                        Some(flags)
                    } else {
                        None
                    };
                    stripes.push((row + offset, destination, flags));
                }
                pool.install(|| {
                    stripes.into_par_iter().try_for_each(
                        |(first, destination, mut validity)| -> Result<(), MapError> {
                            let last = first + destination.len() / width;
                            for by in first / bh..=(last - 1) / bh {
                                for bx in col / bw..=(col + width - 1) / bw {
                                    let win = terrain.block_window(bx, by);
                                    let r0 = first.max(win.y);
                                    let r1 = last.min(win.y + win.height);
                                    let c0 = col.max(win.x);
                                    let c1 = (col + width).min(win.x + win.width);
                                    if !(r0..r1).any(|r| {
                                        owner[(r - row) * width + c0 - col
                                            ..(r - row) * width + c1 - col]
                                            .iter()
                                            .any(|&label| label != 0)
                                    }) {
                                        continue;
                                    }
                                    let block = terrain.get_block(bx, by)?;
                                    for r in r0..r1 {
                                        for c in c0..c1 {
                                            if owner[(r - row) * width + c - col] == 0 {
                                                continue;
                                            }
                                            if let Some(value) = terrain.classify(
                                                block[(r - win.y) * win.width + c - win.x],
                                            ) {
                                                if !value.is_finite() {
                                                    return Err(MapError::Terrain(
                                                        "nonfinite sloping terrain".into(),
                                                    ));
                                                }
                                                let index = (r - first) * width + c - col;
                                                destination[index] = value as f32;
                                                if let Some(flags) = validity.as_mut() {
                                                    flags[index] = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(())
                        },
                    )
                })?;
                report["terrain_prepare_seconds"] = tick.elapsed().as_secs_f64().into();
                Arc::new(WindowData {
                    owner,
                    ground,
                    validity,
                    weights: None,
                })
            };
            if req.export_physical_ownership {
                write_physical_ownership(&out.join("owners.bin"), &data.owner)?;
                report["physical_ownership"] = json!({
                    "kind":"physical_2d", "dtype":"<u4", "count":count,
                    "path":"owners.bin", "bytes":count as u64 * 4,
                    "width":width, "height":height, "window":req.window,
                    "geo_transform":transform, "epsg":crs.epsg(),
                    "crs_identity":req.crs_identity,
                    "owner_cell_count":req.owner_cells.len(),
                    "owned_pixels":data.owner.iter().filter(|&&label| label != 0).count(),
                });
                if crs.geokeys().is_some() {
                    report["physical_ownership"]["output_crs"] = crs.echo();
                }
            }
            let window_base_bytes = count as u64 * (8 + u64::from(req.terrain_scope.is_some()))
                + (2 * std::mem::size_of::<(WindowKey, Arc<WindowData>, u64)>()
                    + std::mem::size_of::<WindowData>()
                    + 2 * std::mem::size_of::<usize>()) as u64
                + window_key.0.len() as u64
                + window_key.1.len() as u64
                + (window_key.3.len() * std::mem::size_of::<[usize; 2]>()) as u64
                + window_key.4.len() as u64
                + window_key.5.as_ref().map_or(0, |v| v.len()) as u64;
            let weight_budget = persistent_bytes
                .saturating_sub(window_base_bytes)
                .min(32 << 20);
            let (bw, bh) = terrain.block;
            if session.is_some()
                && !window_reused
                && row_stream_rows == 0
                && weight_budget > 0
                && req.options.render_mode != sloping::RenderMode::WithFaces
            {
                let window = sloping::RasterWindow {
                    native_grid: native_grid.map(|l| (l, [col, row])),
                    source_transform: terrain.gt,
                    source_tile: [bw, bh],
                    width,
                    height,
                    transform,
                    owner: &data.owner,
                    terrain: &data.ground,
                    owner_cells: &owner_cells,
                };
                let weights = sloping::PixelWeights::prepare(
                    stencils,
                    &window,
                    weight_budget as usize,
                    &pool,
                )?;
                Arc::get_mut(&mut data).unwrap().weights = Some(weights);
            }
            let weight_bytes = data.weights.as_ref().map_or(0, |w| w.bytes());
            report["session"]["window_reused"] = window_reused.into();
            report["session"]["pixel_weight_cache_bytes"] = weight_bytes.into();
            let window_bytes = window_base_bytes + weight_bytes as u64;
            if let Some(s) = session.as_mut() {
                s.windows.insert(window_key, data.clone(), window_bytes);
                report["session"]["retained_window_bytes"] = s.windows.bytes().into();
                report["session"]["retained_window_count"] = s.windows.len().into();
            }
            let window = sloping::RasterWindow {
                native_grid: native_grid.map(|l| (l, [col, row])),
                source_transform: terrain.gt,
                source_tile: [bw, bh],
                width,
                height,
                transform,
                owner: &data.owner,
                terrain: &data.ground,
                owner_cells: &owner_cells,
            };
            let storage = req
                .storage_areas_file
                .as_ref()
                .map(|file| -> Result<_, MapError> {
                    let tick = Instant::now();
                    // The window cache retains the AOI-masked ownership only; the
                    // storage-area pixels use the same global-lattice mask.
                    let aoi = req
                        .aoi_file
                        .as_ref()
                        .map(|p| {
                            pool.install(|| {
                                crate::aoi::mask(&model::resolve(base, p), terrain.gt, req.window)
                            })
                        })
                        .transpose()?;
                    let mut pixels = crate::storage_area::prepare(
                        &model::resolve(base, file),
                        req.storage_area_count,
                        &grid,
                        &data.owner,
                        aoi.as_deref(),
                        &pool,
                    )?;
                    let ground_tick = Instant::now();
                    crate::storage_area::read_ground_in_pool(
                        &mut pixels,
                        &terrain,
                        req.window,
                        &pool,
                    )?;
                    report["storage_ground_seconds"] = ground_tick.elapsed().as_secs_f64().into();
                    report["storage_areas"] = json!({
                        "method": crate::storage_area::method_record(),
                        "count": req.storage_area_count,
                        "pixels": pixels.pixels.len(),
                        "prepare_seconds": tick.elapsed().as_secs_f64(),
                    });
                    Ok(pixels)
                })
                .transpose()?;
            let foreign = match &req.terrain_scope {
                Some(scope) => {
                    let tick = Instant::now();
                    let scoped = crate::terrain_scope::check_with_validity(
                        scope,
                        base,
                        &terrain,
                        req.window,
                        &data.owner,
                        storage.as_ref().map_or(&[], |s| &s.pixels),
                        |p| {
                            if data.owner[p] != 0 {
                                data.validity.as_ref().unwrap()[p]
                            } else {
                                storage
                                    .as_ref()
                                    .and_then(|s| {
                                        s.pixels
                                            .binary_search(&p)
                                            .ok()
                                            .map(|i| s.ground[i].is_finite())
                                    })
                                    .unwrap_or(false)
                            }
                        },
                    )?;
                    report["terrain_scope_seconds"] = tick.elapsed().as_secs_f64().into();
                    report["terrain_scope"] = scoped.record;
                    scoped.foreign
                }
                None => Vec::new(),
            };
            let owned_wse = if req.profiles.len() >= 2
                && row_stream_rows == 0
                && req.options.render_mode != sloping::RenderMode::WithFaces
            {
                let est = sloping::OwnedCellWeights::estimate_bytes(stencils, &window)?;
                if admitted.saturating_add(est) <= req.max_working_bytes {
                    Some(sloping::OwnedCellWeights::prepare(
                        stencils, &window, &pool,
                    )?)
                } else {
                    None
                }
            } else {
                None
            };
            let owned_vel = if let (Some(owned), Some(_)) = (&owned_wse, &velocity_normals) {
                let est_wse = owned.bytes() as u64;
                let est_vel = crate::velocity::VelocityWeights::estimate_bytes(owned)?;
                if admitted.saturating_add(est_wse).saturating_add(est_vel) <= req.max_working_bytes
                {
                    Some(crate::velocity::VelocityWeights::prepare(
                        meshes,
                        stencils,
                        &window,
                        owned,
                        [terrain.width, terrain.height],
                        &pool,
                    )?)
                } else {
                    None
                }
            } else {
                None
            };
            report["session"]["owned_weight_cache_bytes"] =
                (owned_wse.as_ref().map_or(0, |w| w.bytes())
                    + owned_vel.as_ref().map_or(0, |v| v.weights.len() * 4))
                .into();

            // Resident GPU plain-corner sloping + velocity + derived reduce_max path.
            #[cfg(feature = "gpu")]
            let mut gpu_sloping_session = if plain_sloping_resident_eligible
                && gpu_admitted
                && let (Some(owned), Some(vel_w)) = (&owned_wse, &owned_vel)
                && vel_w.all_cached()
                && velocity_normals.is_some()
                && velocity_mesh_caches.is_some()
            {
                const GPU_SLOPING_BATCH: usize = 8;
                let cpu_with_cache = admitted
                    .saturating_add(owned.bytes() as u64)
                    .saturating_add((vel_w.weights.len() * 4) as u64);
                let resident_gpu_est = crate::gpu::SlopingDerivedMaxSession::estimate_bytes(
                    owned,
                    req.derived_products.len(),
                    GPU_SLOPING_BATCH,
                );
                let (res_ok, res_budget, res_fb) = crate::gpu::admit_budget(
                    req.accelerator,
                    req.gpu_budget_bytes,
                    req.max_working_bytes,
                    cpu_with_cache,
                    resident_gpu_est,
                    owned.owned_pixels >= 65_536 && req.profiles.len() >= 8,
                )?;
                if res_ok {
                    Some(crate::gpu::SlopingDerivedMaxSession::new(
                        req.accelerator,
                        res_budget,
                        owned,
                        vel_w,
                        &req.derived_products,
                        plan.gravity,
                        0.001_f32,
                        GPU_SLOPING_BATCH,
                    )?)
                } else {
                    gpu_fallback = res_fb;
                    None
                }
            } else {
                None
            };
            #[cfg(feature = "gpu")]
            let using_gpu_sloping = gpu_sloping_session.is_some();
            #[cfg(not(feature = "gpu"))]
            let using_gpu_sloping = false;

            // Legacy pixel-upload GPU derived-max fallback when resident sloping GPU does not apply.
            #[cfg(feature = "gpu")]
            if req.reduce_max
                && gpu_admitted
                && !using_gpu_sloping
                && !plain_sloping_resident_eligible
            {
                gpu_derived = Some(crate::gpu::DerivedMaxSession::new(
                    req.accelerator,
                    gpu_budget,
                    count,
                    &req.derived_products,
                    plan.gravity,
                )?);
            }
            #[cfg(feature = "gpu")]
            let using_gpu_derived = gpu_derived.is_some();
            #[cfg(not(feature = "gpu"))]
            let using_gpu_derived = false;

            // Compact owned-pixel fast path for multi-timestep plain-corner `reduce_max`
            // (eliminates full-window per-step allocations and redundant f64 weight recomputation).
            let use_compact_reduce_max = req.reduce_max
                && !req.derived_products.is_empty()
                && !using_gpu_derived
                && !using_gpu_sloping
                && consumer.is_none()
                && storage.is_none()
                && shear_plan.is_none()
                && row_stream_rows == 0
                && req.options.corner_fit_bound.is_none()
                && req.options.render_mode != sloping::RenderMode::WithFaces
                && owned_wse.is_some()
                && owned_vel.is_some()
                && velocity_normals.is_some()
                && velocity_mesh_caches.is_some();

            if req.reduce_max && !using_gpu_derived && !using_gpu_sloping && !use_compact_reduce_max
            {
                maxima = vec![vec![f32::NAN; count]; req.derived_products.len()];
            }

            #[cfg_attr(not(feature = "gpu"), allow(unused_mut))]
            let mut handled_gpu_sloping = false;
            #[cfg(feature = "gpu")]
            if let Some(mut gpu_sloping) = gpu_sloping_session.take() {
                let owned = owned_wse.as_ref().unwrap();
                let normals = velocity_normals.as_deref().unwrap();
                let caches = velocity_mesh_caches.as_deref().unwrap();

                struct GpuStepInput {
                    prepared: Vec<sloping::PreparedProfile>,
                    nodes: Option<Vec<crate::velocity::Nodes>>,
                    horiz_values: Option<Vec<Vec<f32>>>,
                    hydraulic_seconds: f64,
                    velocity_seconds: f64,
                }

                for batch in req.profiles.chunks(effective) {
                    let steps =
                        map_batch(batch, &pool, |profile| -> Result<GpuStepInput, MapError> {
                            let h_tick = Instant::now();
                            let mut prepared = Vec::with_capacity(meshes.len());
                            let mut face_waters = Vec::with_capacity(meshes.len());
                            let mut cell_values = Vec::with_capacity(meshes.len());
                            for ((mesh, stencil), filename) in
                                meshes.iter().zip(stencils).zip(&profile.values_files)
                            {
                                let wse =
                                    values(&model::resolve(base, filename), mesh.cells.len())?;
                                if mesh.faces.is_empty() {
                                    prepared.push(sloping::PreparedProfile::unread(req.options));
                                    face_waters.push(Vec::new());
                                } else {
                                    let (prep, fw) = sloping::prepare_profile_with_faces(
                                        mesh,
                                        stencil,
                                        &wse,
                                        0.001,
                                        &pool,
                                        req.options,
                                    )?;
                                    prepared.push(prep);
                                    face_waters.push(fw);
                                }
                                if plan.depth == crate::velocity::VelocityDepth::Horizontal {
                                    cell_values.push(wse);
                                }
                            }
                            crate::terrain_scope::deny_wet_foreign(
                                &foreign,
                                window.owner,
                                window.owner_cells,
                                |m, c| prepared[m].is_wet(c),
                            )?;
                            let hydraulic_seconds = h_tick.elapsed().as_secs_f64();

                            let mut velocity_seconds = 0.0;
                            let nodes = if let Some(files) = &profile.face_velocity_files {
                                let v_tick = Instant::now();
                                let mut ns = Vec::with_capacity(meshes.len());
                                for (((mesh, fw), cache), (normal, file)) in meshes
                                    .iter()
                                    .zip(&face_waters)
                                    .zip(caches)
                                    .zip(normals.iter().zip(files))
                                {
                                    let fv = crate::velocity::read_face_velocity(
                                        &model::resolve(base, file),
                                        mesh.faces.len(),
                                    )?;
                                    ns.push(crate::velocity::reconstruct_cached(
                                        mesh, cache, fw, normal, &fv, &pool,
                                    )?);
                                }
                                velocity_seconds = v_tick.elapsed().as_secs_f64();
                                Some(ns)
                            } else {
                                None
                            };
                            Ok(GpuStepInput {
                                prepared,
                                nodes,
                                horiz_values: (plan.depth
                                    == crate::velocity::VelocityDepth::Horizontal)
                                    .then_some(cell_values),
                                hydraulic_seconds,
                                velocity_seconds,
                            })
                        })?;

                    for (profile, step) in batch.iter().zip(steps) {
                        let dir = out.join(&profile.id);
                        fs::create_dir(&dir)?;
                        let mut derived_seconds = 0.0;
                        if let Some(nodes) = step.nodes.as_deref() {
                            let d_tick = Instant::now();
                            gpu_sloping.push_step(
                                owned,
                                meshes,
                                stencils,
                                &step.prepared,
                                nodes,
                                step.horiz_values.as_deref(),
                            )?;
                            derived_seconds = d_tick.elapsed().as_secs_f64();
                        }
                        let unit = json!({
                            "id": profile.id,
                            "status": "complete",
                            "hydraulic_seconds": step.hydraulic_seconds,
                            "render_seconds": 0.0,
                            "finalize_seconds": 0.0,
                            "velocity_seconds": step.velocity_seconds,
                            "derived_seconds": derived_seconds,
                            "storage_render_seconds": 0.0,
                            "hydraulic_reused": false
                        });
                        sink::write_json(&dir.join("unit.json"), &unit)?;
                        report["profiles"].as_array_mut().unwrap().push(unit);
                    }
                    if deliver_files {
                        sink::write_json(&out.join("report.json"), &report)?;
                    }
                }
                let (owned_maxima, telemetry) = gpu_sloping.finish()?;
                maxima = owned_maxima
                    .iter()
                    .map(|m| owned.scatter_to_window(m, f32::NAN))
                    .collect();
                report["gpu_telemetry"] = json!(telemetry);
                handled_gpu_sloping = true;
            }
            if handled_gpu_sloping {
                // Already reduced and scattered via resident GPU sloping pipeline.
            } else if use_compact_reduce_max {
                let owned = owned_wse.as_ref().unwrap();
                let vel_w = owned_vel.as_ref().unwrap();
                let normals = velocity_normals.as_deref().unwrap();
                let caches = velocity_mesh_caches.as_deref().unwrap();
                let mut max_owned =
                    vec![vec![f32::NAN; owned.owned_pixels]; req.derived_products.len()];

                struct CompactStep {
                    clip_owned: Vec<f32>,
                    vel_owned: Option<Vec<f32>>,
                    hydraulic_seconds: f64,
                    render_seconds: f64,
                    velocity_seconds: f64,
                }

                for batch in req.profiles.chunks(effective) {
                    let steps =
                        map_batch(batch, &pool, |profile| -> Result<CompactStep, MapError> {
                            let h_tick = Instant::now();
                            let mut prepared = Vec::with_capacity(meshes.len());
                            let mut face_waters = Vec::with_capacity(meshes.len());
                            let mut cell_values = Vec::with_capacity(meshes.len());
                            for ((mesh, stencil), filename) in
                                meshes.iter().zip(stencils).zip(&profile.values_files)
                            {
                                let wse =
                                    values(&model::resolve(base, filename), mesh.cells.len())?;
                                if mesh.faces.is_empty() {
                                    prepared.push(sloping::PreparedProfile::unread(req.options));
                                    face_waters.push(Vec::new());
                                } else {
                                    let (prep, fw) = sloping::prepare_profile_with_faces(
                                        mesh,
                                        stencil,
                                        &wse,
                                        0.001,
                                        &pool,
                                        req.options,
                                    )?;
                                    prepared.push(prep);
                                    face_waters.push(fw);
                                }
                                if plan.depth == crate::velocity::VelocityDepth::Horizontal {
                                    cell_values.push(wse);
                                }
                            }
                            crate::terrain_scope::deny_wet_foreign(
                                &foreign,
                                window.owner,
                                window.owner_cells,
                                |m, c| prepared[m].is_wet(c),
                            )?;
                            let hydraulic_seconds = h_tick.elapsed().as_secs_f64();

                            let r_tick = Instant::now();
                            let clip_owned = match plan.depth {
                                crate::velocity::VelocityDepth::Rendered => {
                                    let (d_own, _) = owned.render_owned_simd(
                                        &prepared,
                                        0.001,
                                        &pool,
                                        false,
                                        f32::NAN,
                                    );
                                    d_own
                                }
                                crate::velocity::VelocityDepth::Horizontal => owned
                                    .render_owned_horizontal_depth(meshes, &cell_values, &pool)?,
                            };
                            let render_seconds = r_tick.elapsed().as_secs_f64();

                            let mut velocity_seconds = 0.0;
                            let vel_owned = if let Some(files) = &profile.face_velocity_files {
                                let v_tick = Instant::now();
                                let mut nodes = Vec::with_capacity(meshes.len());
                                for (((mesh, fw), cache), (normal, file)) in meshes
                                    .iter()
                                    .zip(&face_waters)
                                    .zip(caches)
                                    .zip(normals.iter().zip(files))
                                {
                                    let fv = crate::velocity::read_face_velocity(
                                        &model::resolve(base, file),
                                        mesh.faces.len(),
                                    )?;
                                    nodes.push(crate::velocity::reconstruct_cached(
                                        mesh, cache, fw, normal, &fv, &pool,
                                    )?);
                                }
                                let v_own = vel_w.render_owned_simd(
                                    meshes,
                                    stencils,
                                    &nodes,
                                    owned,
                                    &clip_owned,
                                    &window,
                                    &pool,
                                )?;
                                velocity_seconds = v_tick.elapsed().as_secs_f64();
                                Some(v_own)
                            } else {
                                None
                            };

                            Ok(CompactStep {
                                clip_owned,
                                vel_owned,
                                hydraulic_seconds,
                                render_seconds,
                                velocity_seconds,
                            })
                        })?;

                    for (profile, step) in batch.iter().zip(steps) {
                        let dir = out.join(&profile.id);
                        fs::create_dir(&dir)?;
                        let mut derived_seconds = 0.0;
                        if let Some(vel_own) = step.vel_owned.as_deref() {
                            let d_tick = Instant::now();
                            crate::velocity::accumulate_derived_max_in_pool(
                                &req.derived_products,
                                &step.clip_owned,
                                vel_own,
                                plan.gravity,
                                &mut max_owned,
                                &pool,
                            )?;
                            derived_seconds = d_tick.elapsed().as_secs_f64();
                        }
                        let unit = json!({
                            "id": profile.id,
                            "status": "complete",
                            "hydraulic_seconds": step.hydraulic_seconds,
                            "render_seconds": step.render_seconds,
                            "finalize_seconds": 0.0,
                            "velocity_seconds": step.velocity_seconds,
                            "derived_seconds": derived_seconds,
                            "storage_render_seconds": 0.0,
                            "hydraulic_reused": false
                        });
                        sink::write_json(&dir.join("unit.json"), &unit)?;
                        report["profiles"].as_array_mut().unwrap().push(unit);
                    }
                    if deliver_files {
                        sink::write_json(&out.join("report.json"), &report)?;
                    }
                }
                maxima = max_owned
                    .iter()
                    .map(|m| owned.scatter_to_window(m, f32::NAN))
                    .collect();
            } else {
                for batch in req.profiles.chunks(effective) {
                    if row_stream_rows > 0 {
                        for profile in batch {
                            let dir = out.join(&profile.id);
                            fs::create_dir(&dir)?;
                            // TIFF encoding uses Rayon internally, so keep delivery in the
                            // same bounded pool as rendering and hydraulic preparation.
                            let unit = pool.install(|| {
                                render_native_rows(
                                    profile,
                                    base,
                                    meshes,
                                    stencils,
                                    &window,
                                    &pool,
                                    req.options,
                                    &foreign,
                                    selected,
                                    final_layout.as_ref(),
                                    &dir,
                                    transform,
                                    &crs,
                                )
                            })?;
                            sink::write_json(&dir.join("unit.json"), &unit)?;
                            report["profiles"].as_array_mut().unwrap().push(unit);
                            sink::write_json(&out.join("report.json"), &report)?;
                        }
                        continue;
                    }
                    let results = map_batch(batch, &pool, |profile| {
                        render(
                            profile,
                            base,
                            meshes,
                            stencils,
                            &window,
                            &pool,
                            req.options,
                            data.weights.as_ref(),
                            owned_wse.as_ref(),
                            velocity_normals.as_deref(),
                            velocity_mesh_caches.as_deref(),
                            owned_vel.as_ref(),
                            &foreign,
                            session
                                .as_ref()
                                .filter(|_| hydraulic_bytes > 0)
                                .map(|s| &s.hydraulics),
                            session
                                .as_ref()
                                .filter(|s| s.grouped_profile)
                                .map(|s| &s.pinned_hydraulics),
                            storage.as_ref(),
                            &plan,
                            shear_plan.as_ref(),
                            [terrain.width, terrain.height],
                            memory.map(|all| {
                                all[req
                                    .profiles
                                    .iter()
                                    .position(|p| std::ptr::eq(p, profile))
                                    .expect("batch profile belongs to the request")]
                            }),
                            &key,
                        )
                    })?;
                    // Indexed collection and ordered emission preserve the pipe/report
                    // contract even when later profiles finish first.
                    for (profile, rendered) in batch.iter().zip(results) {
                        let RenderedProfile {
                            depth,
                            wse,
                            velocity,
                            clip_depth,
                            derived,
                            shear,
                            shear_seconds,
                            hydraulic_seconds,
                            render_seconds,
                            finalize_seconds,
                            velocity_seconds,
                            mut derived_seconds,
                            storage_render_seconds,
                            hydraulic_reused,
                            finite_pixels,
                            flooded_pixels,
                            corner_bound,
                        } = rendered;
                        if let Some(consumer) = consumer.as_mut() {
                            let unit = json!({"id":profile.id,"status":"complete",
                            "hydraulic_seconds":hydraulic_seconds,"render_seconds":render_seconds,"finalize_seconds":finalize_seconds,
                            "velocity_seconds":velocity_seconds,"derived_seconds":derived_seconds,
                            "storage_render_seconds":storage_render_seconds,
                            "hydraulic_reused":hydraulic_reused});
                            let mut unit = unit;
                            if let Some(record) = &corner_bound {
                                unit["corner_fit_bound"] = record.clone();
                            }

                            consumer(profile, depth, wse, unit.clone())?;
                            report["profiles"].as_array_mut().unwrap().push(unit);
                            continue;
                        }
                        let dir = out.join(&profile.id);
                        fs::create_dir(&dir)?;
                        if req.reduce_max {
                            if let Some(vel) = velocity.as_deref() {
                                let derived_tick = Instant::now();
                                let clip = clip_depth.as_deref().unwrap_or(&depth);
                                #[cfg(feature = "gpu")]
                                let pushed_gpu = if let Some(gpu) = gpu_derived.as_mut() {
                                    gpu.push_step(clip, vel)?;
                                    true
                                } else {
                                    false
                                };
                                #[cfg(not(feature = "gpu"))]
                                let pushed_gpu = false;
                                if !pushed_gpu {
                                    crate::velocity::accumulate_derived_max_in_pool(
                                        &req.derived_products,
                                        clip,
                                        vel,
                                        plan.gravity,
                                        &mut maxima,
                                        &pool,
                                    )?;
                                }
                                derived_seconds += derived_tick.elapsed().as_secs_f64();
                            }
                        } else if req.stream_outputs {
                            let stream_tick = Instant::now();
                            let mut stream =
                                std::io::BufWriter::with_capacity(65536, std::io::stdout().lock());
                            let mut header =
                                json!({"id":profile.id,"status":"complete","pixels":count});
                            if let Some(record) = &corner_bound {
                                header["corner_fit_bound"] = record.clone();
                            }
                            header["storage_render_seconds"] = storage_render_seconds.into();
                            if velocity.is_some() {
                                header["velocity"] = true.into();
                            }
                            if !derived.is_empty() {
                                header["derived"] = json!(req.derived_products);
                            }
                            if shear.is_some() {
                                header["shear_stress"] = true.into();
                            }
                            if req.geotiff_outputs {
                                let tick = Instant::now();
                                header["products"] = "native-geotiff/1".into();
                                header["depth_finite_pixels"] = finite_pixels.into();
                                header["flooded_pixels"] = flooded_pixels.into();
                                for (name, values) in [("depth", depth), ("wse", wse)] {
                                    if !selected.products.iter().any(|p| p == name) {
                                        continue;
                                    }
                                    let path = dir.join(format!("{name}.tif"));
                                    match &final_layout {
                                        Some(layout) => {
                                            let summary = crate::final_tiff::write_crs(
                                                &path, &values, layout, &crs, &pool,
                                            )?;
                                            header[format!("{name}_final")] = json!({
                                            "valid_pixels":summary.valid_pixels,"tiles":summary.tiles,
                                            "shared_nodata_tiles":summary.shared_nodata_tiles,
                                            "file_bytes":summary.file_bytes});
                                        }
                                        // On a request worker (its stack, not the main
                                        // thread's); terrio's calls run on helper threads
                                        // while the worker waits (`terrio_pool::call`).
                                        None => pool.install(|| {
                                            crate::geotiff::write(
                                                &path,
                                                values,
                                                width,
                                                height,
                                                transform,
                                                &crs,
                                                selected.compression,
                                            )
                                        })?,
                                    }
                                }
                                if output.is_some() {
                                    header["selected_products"] = json!(selected.products);
                                    header["compression"] = json!(selected.compression);
                                }
                                if let Some(format) = &selected.final_format {
                                    header["final_format"] = json!(format);
                                }
                                header["write_seconds"] = tick.elapsed().as_secs_f64().into();
                                writeln!(stream, "{header}")?;
                                stream.flush()?;
                            } else {
                                writeln!(stream, "{header}")?;
                                crate::horizontal::write_f32(&mut stream, &depth)?;
                                crate::horizontal::write_f32(&mut stream, &wse)?;
                                if let Some(velocity) = &velocity {
                                    crate::horizontal::write_f32(&mut stream, velocity)?;
                                }
                                for values in &derived {
                                    crate::horizontal::write_f32(&mut stream, values)?;
                                }
                                if let Some(values) = &shear {
                                    crate::horizontal::write_f32(&mut stream, values)?;
                                }
                                stream.flush()?;
                            }
                            report["stream_seconds"] =
                                (report["stream_seconds"].as_f64().unwrap_or(0.0)
                                    + stream_tick.elapsed().as_secs_f64())
                                .into();
                        } else {
                            crate::horizontal::write_values(&dir.join("depth.bin"), &depth)?;
                            crate::horizontal::write_values(&dir.join("wse.bin"), &wse)?;
                            if let Some(velocity) = &velocity {
                                crate::horizontal::write_values(
                                    &dir.join("velocity.bin"),
                                    velocity,
                                )?;
                            }
                            for (name, values) in req.derived_products.iter().zip(&derived) {
                                crate::horizontal::write_values(
                                    &dir.join(format!("{name}.bin")),
                                    values,
                                )?;
                            }
                            if let Some(values) = &shear {
                                crate::horizontal::write_values(
                                    &dir.join("shear_stress.bin"),
                                    values,
                                )?;
                            }
                        }
                        let mut unit = json!({"id":profile.id,"status":"complete","hydraulic_seconds":hydraulic_seconds,"render_seconds":render_seconds,"finalize_seconds":finalize_seconds,"velocity_seconds":velocity_seconds,"derived_seconds":derived_seconds,"storage_render_seconds":storage_render_seconds,"hydraulic_reused":hydraulic_reused});
                        if let Some(record) = corner_bound {
                            unit["corner_fit_bound"] = record;
                        }
                        if let Some(values) = &shear {
                            unit["shear_seconds"] = shear_seconds.into();
                            unit["shear_valid_pixels"] =
                                values.iter().filter(|v| !v.is_nan()).count().into();
                        }
                        sink::write_json(&dir.join("unit.json"), &unit)?;
                        report["profiles"].as_array_mut().unwrap().push(unit);
                        if deliver_files {
                            sink::write_json(&out.join("report.json"), &report)?;
                        }
                    }
                }
            }
            if req.reduce_max {
                #[cfg(feature = "gpu")]
                if let Some(gpu) = gpu_derived.take() {
                    let (gpu_maxima, telemetry) = gpu.finish()?;
                    maxima = gpu_maxima;
                    report["gpu_telemetry"] = json!(telemetry);
                }
                if !req.accelerator.is_cpu_only() && report.get("gpu_telemetry").is_none() {
                    report["gpu_telemetry"] = json!(crate::gpu::GpuTelemetry::cpu(
                        req.accelerator,
                        gpu_fallback.clone(),
                    ));
                }
                let dir = out.join("max");
                fs::create_dir(&dir)?;
                for (name, values) in req.derived_products.iter().zip(&maxima) {
                    crate::horizontal::write_values(&dir.join(format!("{name}.bin")), values)?;
                }
                let valid: Vec<usize> = maxima
                    .iter()
                    .map(|m| m.iter().filter(|v| !v.is_nan()).count())
                    .collect();
                let unit = json!({"id":"max","status":"complete","profiles":req.profiles.len(),
                    "products":req.derived_products,"valid_pixels":valid});
                sink::write_json(&dir.join("unit.json"), &unit)?;
                report["max"] = unit;
            }
            if let Some(s) = session.as_ref() {
                let cache = s.hydraulics.lock().unwrap();
                report["session"]["retained_hydraulic_bytes"] = cache.bytes().into();
                report["session"]["retained_hydraulic_count"] = cache.len().into();
            }
            Ok(())
        },
    ));
    match execution {
        Ok(Ok(())) => report["status"] = "complete".into(),
        other => {
            report["status"] = "aborted".into();
            if deliver_files && let Some(shear) = &req.shear_stress {
                for m in 0..shear.meshes.len() {
                    let _ = fs::remove_file(out.join(format!("shear_face_max-{m}.bin")));
                    let _ = fs::remove_file(out.join(format!("shear_face_max-{m}.bin.partial")));
                }
                if let Some(record) = report.get_mut("shear_stress") {
                    record["face_files"] = Value::Null;
                }
            }
            if req.export_physical_ownership {
                let _ = fs::remove_file(out.join("owners.bin"));
                let _ = fs::remove_file(out.join("owners.bin.partial"));
                report.as_object_mut().unwrap().remove("physical_ownership");
            }
            report["error"] = match other {
                Ok(Err(e)) => e.to_string(),
                _ => "sloping internal panic".into(),
            }
            .into();
            for profile in req.profiles.iter().filter(|_| deliver_files) {
                let dir = out.join(&profile.id);
                for filename in [
                    "depth.bin",
                    "wse.bin",
                    "velocity.bin",
                    "shear_stress.bin",
                    "depth.bin.partial",
                    "wse.bin.partial",
                    "depth.tif",
                    "wse.tif",
                ]
                .into_iter()
                .map(String::from)
                .chain(req.derived_products.iter().map(|n| format!("{n}.bin")))
                {
                    let _ = fs::remove_file(dir.join(filename));
                }
                if dir.is_dir() {
                    sink::write_json(
                        &dir.join("unit.json"),
                        &json!({"id":profile.id,"status":"failed","error":"session aborted"}),
                    )?;
                }
            }
            report["profiles"] = req
                .profiles
                .iter()
                .map(|p| json!({"id":p.id,"status":"failed","error":"session aborted"}))
                .collect::<Vec<_>>()
                .into();
        }
    }
    report["total_seconds"] = started.elapsed().as_secs_f64().into();
    report["terrain_cache"] = json!(terrain.stats());
    if deliver_files {
        commit_report(out, &report, req.export_physical_ownership)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    fn staged_fixture(tag: &str) -> (std::path::PathBuf, Request) {
        let dir = std::env::temp_dir().join(format!(
            "fast-map-staged-key-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        for name in ["m0.json", "m1.json"] {
            fs::write(dir.join(name), "{}").unwrap();
        }
        for name in ["s0.bin", "s1.bin"] {
            fs::write(dir.join(name), 7_u32.to_le_bytes()).unwrap();
        }
        let req: Request = serde_json::from_value(json!({"schema":SCHEMA,
            "terrain":"t.tif","epsg":3857,"crs_identity":{"kind":"epsg"},
            "terrain_transform":[0.,1.,0.,0.,0.,-1.],"window":[0,0,1,1],
            "geometry_file":"g.wkb","mesh_files":["m0.json","m1.json"],
            "staged_cells_files":["s0.bin","s1.bin"],
            "owner_cells":[[1,9],[0,7],[1,3],[0,7],[0,2]],
            "profiles":[{"id":"p","values_files":["a","b"]}],
            "threads":1,"max_working_bytes":1u64<<30}))
        .unwrap();
        (dir, req)
    }

    /// The staged key keeps its former text (FNV-1a64 of the sorted unique
    /// pairs encoded as little-endian u64s), built without per-owner buffers;
    /// the owner sets are exact-size.
    #[test]
    fn staged_owner_key_text_is_unchanged_and_sets_are_exact() {
        let (dir, req) = staged_fixture("text");
        let owners = staged_owner_sets(&req).unwrap();
        assert_eq!(owners, vec![vec![2, 7], vec![3, 9]]);
        let mut unique = req.owner_cells.clone();
        unique.sort_unstable();
        unique.dedup();
        let encoded: Vec<u8> = unique
            .iter()
            .flat_map(|&[m, c]| {
                (m as u64)
                    .to_le_bytes()
                    .into_iter()
                    .chain((c as u64).to_le_bytes())
            })
            .collect();
        let key = geometry_key(&req, &dir).unwrap();
        assert!(
            key.ends_with(&format!(
                "|owners:4:{:016x}",
                crate::sink::fnv1a64(&encoded)
            )),
            "{key}"
        );
        assert_eq!(key, geometry_key_with(&req, &dir, Some(&owners)).unwrap());
        let mut bad = req.clone();
        bad.owner_cells.push([2, 0]);
        assert!(staged_owner_sets(&bad).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    /// A session geometry under the same key is reused only for the same owner
    /// sets: another set (a key collision) loads, here failing on the stub mesh.
    #[test]
    fn staged_reuse_verifies_owner_sets_not_only_the_key() {
        let (dir, req) = staged_fixture("collide");
        let owners = staged_owner_sets(&req).unwrap();
        let key = geometry_key_with(&req, &dir, Some(&owners)).unwrap();
        let held = Arc::new((
            Vec::new(),
            Vec::new(),
            Some(StagedGeometry {
                cells: Vec::new(),
                owners: owners.clone(),
                equivalent_bytes: 0,
                record: Value::Null,
            }),
        ));
        let mut session = PreparedSession {
            geometry: Some((key.clone(), held.clone())),
            ..Default::default()
        };
        let files = req.staged_cells_files.clone().unwrap();
        let (got, loaded) =
            staged_geometry(&req, &files, &dir, Some(&session), &key, owners.clone(), 0).unwrap();
        assert!(!loaded && Arc::ptr_eq(&got, &held));
        // Same key text, other owners: never served from the session.
        let mut other = owners.clone();
        other[0][0] = 3;
        session.geometry = Some((key.clone(), held));
        let refused = staged_geometry(&req, &files, &dir, Some(&session), &key, other, 0);
        assert!(refused.is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hydraulic_key_names_the_geometry() {
        let (dir, _) = staged_fixture("hyd");
        let files = vec!["s0.bin".to_string()];
        let a = hydraulic_key("geom-a", sloping::Options::default(), &dir, &files).unwrap();
        let b = hydraulic_key("geom-b", sloping::Options::default(), &dir, &files).unwrap();
        assert_ne!(a, b);
        assert!(a.contains("|geometry:geom-a|"), "{a}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn final_report_failure_removes_exported_ownership() {
        let out = std::env::temp_dir().join(format!(
            "fast-map-owner-report-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&out).unwrap();
        // Force the atomic JSON writer to fail independently of permissions.
        fs::create_dir(out.join("report.json.partial")).unwrap();
        fs::write(out.join("owners.bin"), 1_u32.to_le_bytes()).unwrap();
        fs::write(out.join("owners.bin.partial"), [0]).unwrap();
        assert!(commit_report(&out, &json!({"status":"complete"}), true).is_err());
        assert!(!out.join("owners.bin").exists());
        assert!(!out.join("owners.bin.partial").exists());
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn admission_caps_threads_profiles_memory_and_overflow() {
        assert_eq!(admit_profiles(8, 4, 6, 1000, 100, 50).unwrap(), (4, 250));
        assert_eq!(admit_profiles(8, 4, 2, 1000, 100, 50).unwrap(), (2, 150));
        assert_eq!(admit_profiles(8, 4, 6, 149, 100, 50).unwrap(), (1, 100));
        assert!(admit_profiles(8, 4, 6, 99, 100, 50).is_err());
        assert_eq!(
            admit_profiles(64, 64, 64, u64::MAX, u64::MAX - 1, u64::MAX).unwrap(),
            (1, u64::MAX - 1)
        );
        assert!(admit_profiles(0, 1, 1, 100, 50, 10).is_err());
    }

    #[test]
    fn batches_really_overlap_without_exceeding_bound_and_keep_order() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let barrier = Barrier::new(2);
        let mut output = Vec::new();
        for batch in [0, 1, 2, 3].chunks(2) {
            output.extend(
                map_batch(batch, &pool, |&i| {
                    let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(n, Ordering::SeqCst);
                    barrier.wait();
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(i)
                })
                .unwrap(),
            );
        }
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert_eq!(output, vec![0, 1, 2, 3]);
        assert!(
            map_batch(&[0, 1], &pool, |_| -> Result<(), MapError> {
                Err(MapError::Invalid("failed profile".into()))
            })
            .is_err()
        );
    }
}

/// Source-lattice aligned output stripes, expressed as (window row, row count).
fn source_row_stripes(row: usize, height: usize, block_rows: usize) -> Vec<(usize, usize)> {
    let mut stripes = Vec::new();
    let mut offset = 0;
    while offset < height {
        let rows = (block_rows - (row + offset) % block_rows).min(height - offset);
        stripes.push((offset, rows));
        offset += rows;
    }
    stripes
}

#[cfg(test)]
mod stripe_tests {
    use super::source_row_stripes;
    #[test]
    fn stripes_are_source_aligned_and_cover_partial_edges_once() {
        for row in [0, 1, 255, 256, 7787] {
            for height in [1, 17, 256, 513, 18228] {
                let stripes = source_row_stripes(row, height, 256);
                let mut next = 0;
                for (offset, rows) in stripes {
                    assert_eq!(offset, next);
                    assert!(rows > 0 && rows <= 256);
                    assert_eq!((row + offset) / 256, (row + offset + rows - 1) / 256);
                    next += rows;
                }
                assert_eq!(next, height);
            }
        }
    }

    #[test]
    fn row_stream_refusals_happen_before_input_reads() {
        use super::*;
        let baseline: Request = serde_json::from_value(json!({
            "schema":SCHEMA,"terrain":"not-present.tif","epsg":3433,
            "crs_identity":{"kind":"epsg"},"terrain_transform":[0,1,0,256,0,-1],
            "window":[0,0,256,256],"geometry_file":"not-present.wkb",
            "mesh_files":["not-present.mesh"],"owner_cells":[[0,0]],
            "profiles":[{"id":"max","values_files":["not-present.f32"]}],
            "threads":1,"max_working_bytes":268435456,"stream_outputs":true,
            "geotiff_outputs":true
        }))
        .unwrap();
        let output = crate::native_output::OutputOptions {
            row_stream_rows: 7,
            ..Default::default()
        };
        for case in 0..4 {
            let mut request = baseline.clone();
            match case {
                0 => request.options.render_mode = sloping::RenderMode::WithFaces,
                1 => request.storage_areas_file = Some("not-present-storage.wkb".into()),
                2 => request.velocity_normals_files = Some(vec!["not-present.f32".into()]),
                _ => request.stream_outputs = false,
            }
            let error = run_with_output_options(
                &request,
                Path::new("."),
                Path::new("not-created"),
                None,
                Some(&output),
            )
            .unwrap_err();
            assert_eq!(error.kind(), "unsupported");
            assert!(error.to_string().contains("row streaming"));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_native_rows(
    profile: &Profile,
    base: &Path,
    meshes: &[Mesh],
    stencils: &[Vec<Option<sloping::CellStencil>>],
    window: &sloping::RasterWindow<'_>,
    pool: &rayon::ThreadPool,
    options: sloping::Options,
    foreign: &[usize],
    output: &crate::native_output::OutputOptions,
    final_layout: Option<&crate::final_tiff::Layout>,
    dir: &Path,
    transform: [f64; 6],
    crs: &crate::crs::OutputCrs,
) -> Result<Value, MapError> {
    let tick = Instant::now();
    let mut prepared = Vec::new();
    for ((mesh, stencil), filename) in meshes.iter().zip(stencils).zip(&profile.values_files) {
        let values = values(&model::resolve(base, filename), mesh.cells.len())?;
        // Only a staged mesh without owner cells has no faces; nothing reads it.
        prepared.push(if mesh.faces.is_empty() {
            sloping::PreparedProfile::unread(options)
        } else {
            sloping::prepare_profile_with_options(mesh, stencil, &values, 0.001, pool, options)?
        });
    }
    crate::terrain_scope::deny_wet_foreign(foreign, window.owner, window.owner_cells, |m, c| {
        prepared[m].is_wet(c)
    })?;
    let mut corner_bound = corner_bound_record(options, &prepared);
    let hydraulic_seconds = tick.elapsed().as_secs_f64();
    let create = |name: &str| {
        output
            .products
            .iter()
            .any(|p| p == name)
            .then(|| {
                crate::geotiff::ProductWriter::create(
                    &dir.join(format!("{name}.tif")),
                    window.width,
                    window.height,
                    transform,
                    crs,
                    output.compression,
                    final_layout,
                )
            })
            .transpose()
    };
    let mut depth_writer = create("depth")?;
    let mut wse_writer = create("wse")?;
    let mut render_seconds = 0.0;
    let mut finalize_seconds = 0.0;
    let mut write_seconds = 0.0;
    let mut finite_pixels = 0;
    let mut flooded_pixels = 0;
    let mut excess: Option<sloping::InputExcess> = None;
    for row in (0..window.height).step_by(output.row_stream_rows) {
        let rows = output.row_stream_rows.min(window.height - row);
        let tick = Instant::now();
        let (mut depth, mut wse) =
            sloping::render_profile_rows(stencils, &prepared, window, 0.001, pool, row, rows)?;
        render_seconds += tick.elapsed().as_secs_f64();
        let tick = Instant::now();
        let (finite, flooded) = crate::finalize::apply(&mut depth, &mut wse, pool);
        finite_pixels += finite;
        flooded_pixels += flooded;
        finalize_seconds += tick.elapsed().as_secs_f64();
        if let Some(part) =
            sloping::input_excess_in_pool(&prepared, window, &wse, row * window.width, pool)
        {
            let total = excess.get_or_insert(sloping::InputExcess {
                wet_pixels: 0,
                out_of_range_pixels: 0,
                max_excess: f64::NEG_INFINITY,
            });
            total.wet_pixels += part.wet_pixels;
            total.out_of_range_pixels += part.out_of_range_pixels;
            total.max_excess = total.max_excess.max(part.max_excess);
        }
        let tick = Instant::now();
        if let Some(writer) = depth_writer.as_mut() {
            writer.write_rows(&depth, pool)?;
        }
        if let Some(writer) = wse_writer.as_mut() {
            writer.write_rows(&wse, pool)?;
        }
        write_seconds += tick.elapsed().as_secs_f64();
    }
    let tick = Instant::now();
    if let Some(writer) = depth_writer {
        writer.finish()?;
    }
    if let Some(writer) = wse_writer {
        writer.finish()?;
    }
    write_seconds += tick.elapsed().as_secs_f64();
    let mut header = json!({"id":profile.id,"status":"complete","pixels":window.owner.len(),
        "products":"native-geotiff/1","depth_finite_pixels":finite_pixels,"flooded_pixels":flooded_pixels,
        "selected_products":output.products,"compression":output.compression,
        "row_stream_rows":output.row_stream_rows,"write_seconds":write_seconds,"storage_render_seconds":0.0});
    if let Some(format) = &output.final_format {
        header["final_format"] = json!(format);
    }
    if let (Some(record), Some(excess)) = (corner_bound.as_mut(), excess) {
        record["same_profile_out_of_range"] = excess.to_json();
    }
    if let Some(record) = &corner_bound {
        header["corner_fit_bound"] = record.clone();
    }
    let tick = Instant::now();
    let mut stream = std::io::stdout().lock();
    writeln!(stream, "{header}")?;
    stream.flush()?;
    let mut unit = json!({"id":profile.id,"status":"complete","hydraulic_seconds":hydraulic_seconds,
        "render_seconds":render_seconds,"finalize_seconds":finalize_seconds,"write_seconds":write_seconds,
        "stream_seconds":tick.elapsed().as_secs_f64(),"row_stream_rows":output.row_stream_rows,
        "storage_render_seconds":0.0,"hydraulic_reused":false});
    if let Some(record) = corner_bound {
        unit["corner_fit_bound"] = record;
    }
    Ok(unit)
}
