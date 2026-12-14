//! Single-pass resident-terrain stored-map plan bundle (`ras-commander-plan-bundle/1`).
//!
//! Emits any requested subset of all 10 HEC-RAS 2D raster stored maps
//! (`depth`, `wse`, `velocity`, `shear_stress`, `depth_x_velocity`,
//! `depth_x_velocity_squared`, `froude`, `arrival_time`, `duration`,
//! `percent_inundated`) from **one** terrain open/decode, **one** 2D + storage-area
//! ownership rasterization, and **one** mesh/stencil load.
//!
//! Outputs are delivered either as raw little-endian Float32 `.bin` arrays or
//! directly as single-pass tiled DEFLATE GeoTIFFs (`final_format`, supporting both
//! GDAL `average` and `ras2cng` `area_matched` overviews) with exact `0 ULP`
//! bitwise parity against separate `sloping` / `whole-simulation` / `velocity` /
//! `shear` invocations.
use crate::{
    MapError, final_tiff,
    gpu::{Accelerator, GpuTelemetry},
    horizontal,
    model::{self, CrsIdentity, NodataPolicy, QueryConvention},
    native_output::FinalFormat,
    sink,
    sloping::{self, Mesh},
    sloping_session::Profile,
    terrain::NativeTerrain,
    velocity::VelocityDepth,
    whole_simulation,
};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    time::Instant,
};

pub const SCHEMA: &str = "ras-commander-plan-bundle-request/1";
pub const METHOD_ID: &str = "ras-commander-plan-bundle/1";

pub const ALL_PRODUCTS: [&str; 10] = [
    "depth",
    "wse",
    "velocity",
    "shear_stress",
    "depth_x_velocity",
    "depth_x_velocity_squared",
    "froude",
    "arrival_time",
    "duration",
    "percent_inundated",
];

fn default_true() -> bool {
    true
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    pub terrain: String,
    #[serde(default)]
    pub epsg: u32,
    #[serde(default)]
    pub crs_geokeys: Option<crate::crs::GeoKeys>,
    pub crs_identity: CrsIdentity,
    pub terrain_transform: [f64; 6],
    pub window: [usize; 4],
    pub geometry_file: String,
    #[serde(default)]
    pub aoi_file: Option<String>,
    pub mesh_files: Vec<String>,
    pub owner_cells: Vec<[usize; 2]>,
    #[serde(default)]
    pub options: sloping::Options,
    /// Non-empty unique subset of [`ALL_PRODUCTS`].
    pub products: Vec<String>,
    /// Summary Max profile (required when any of depth, wse, velocity, shear_stress,
    /// or non-reduce_max derived products are requested).
    #[serde(default)]
    pub max_profile: Option<Profile>,
    /// Per-mesh face normals (required when velocity or derived products are requested).
    #[serde(default)]
    pub velocity_normals_files: Option<Vec<String>>,
    #[serde(default)]
    pub velocity_depth: VelocityDepth,
    /// Float32 gravity (32.174 US or 9.80665 SI); required when `froude` is requested.
    #[serde(default)]
    pub gravity: Option<f32>,
    /// Max shear stress inputs (required when `shear_stress` is requested).
    #[serde(default)]
    pub shear_stress: Option<crate::shear::Request>,
    /// Ordered simulation output profiles for whole-simulation and/or derived `reduce_max`.
    #[serde(default)]
    pub timesteps: Vec<Profile>,
    /// Output times in hours corresponding to `timesteps` (strictly increasing).
    #[serde(default)]
    pub times_hours: Vec<f64>,
    /// Wet depth threshold for whole-simulation products (`arrival_time`, `duration`, `percent_inundated`).
    #[serde(default)]
    pub threshold: f32,
    /// Optional explicit `<f4` cell-minimum file (in `owner_cells` order) for whole-simulation.
    /// When omitted, cell minimums are taken directly from the loaded meshes.
    #[serde(default)]
    pub cell_minimum_file: Option<String>,
    /// Deliver whole-simulation products even if intervals are irregular.
    #[serde(default)]
    pub allow_unqualified: bool,
    /// When true (default), derived products (`depth_x_velocity`, `depth_x_velocity_squared`,
    /// `froude`) are computed as pixelwise maxima over `timesteps` (RAS Mapper Max rule).
    #[serde(default = "default_true")]
    pub reduce_max: bool,
    /// Optional standalone storage-area polygons (framed WKB, one per area).
    #[serde(default)]
    pub storage_areas_file: Option<String>,
    #[serde(default)]
    pub storage_area_count: usize,
    /// Optional single-pass tiled DEFLATE GeoTIFF delivery (supports `average` and `area_matched`).
    /// When omitted, writes raw little-endian Float32 `<product>.bin` files.
    #[serde(default)]
    pub final_format: Option<FinalFormat>,
    pub threads: usize,
    pub max_working_bytes: u64,
    #[serde(default)]
    pub accelerator: Accelerator,
    #[serde(default)]
    pub gpu_budget_bytes: Option<u64>,
}

pub fn method_record() -> Value {
    let mut record = json!({
        "method_id": METHOD_ID,
        "backend": "rust",
        "products": ALL_PRODUCTS,
        "reuse": "single terrain open/decode, single 2D + storage-area ownership rasterization, single mesh/stencil preparation across all requested stored maps",
        "delivery": ["raw_f32_bin", "final_format_deflate_geotiff"],
        "overview_resampling": ["average", "area_matched"],
        "accelerators": ["cpu", "auto", "gpu", "gpu_strict"],
        "parity": "0 ULP bitwise identical to separate sloping, whole-simulation, velocity, derived reduce_max, and shear invocations",
        "scope": "2D stored-map plan bundles (plain sloping / slopingPretty + optional storage-area level pools)"
    });
    crate::crs::advertise(&mut record);
    record
}

fn read_mesh_values(path: &Path, cells: usize) -> Result<Vec<f32>, MapError> {
    let expected = (cells as u64)
        .checked_mul(4)
        .ok_or_else(|| MapError::Budget("mesh values size overflow".into()))?;
    if fs::metadata(path)?.len() != expected {
        return Err(MapError::Invalid(format!(
            "{}: expected {expected} bytes",
            path.display()
        )));
    }
    let raw = fs::read(path)?;
    if raw.len() as u64 != expected {
        return Err(MapError::Invalid("mesh values size changed".into()));
    }
    let vals: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    if vals.iter().any(|v| v.is_infinite()) {
        return Err(MapError::Invalid("cell WSE must be finite or NaN".into()));
    }
    Ok(vals)
}

fn source_row_stripes(row: usize, height: usize, bh: usize) -> Vec<(usize, usize)> {
    let mut stripes = Vec::new();
    let mut offset = 0;
    while offset < height {
        let rows = (bh - (row + offset) % bh).min(height - offset);
        stripes.push((offset, rows));
        offset += rows;
    }
    stripes
}

fn deliver_product(
    name: &str,
    values: &[f32],
    out: &Path,
    final_layout: Option<&final_tiff::Layout>,
    crs: &crate::crs::OutputCrs,
    pool: &rayon::ThreadPool,
) -> Result<Value, MapError> {
    let tick = Instant::now();
    if let Some(layout) = final_layout {
        let filename = format!("{name}.tif");
        let summary = final_tiff::write_crs(&out.join(&filename), values, layout, crs, pool)?;
        Ok(json!({
            "product": name,
            "file": filename,
            "format": "geotiff",
            "valid_pixels": summary.valid_pixels,
            "tiles": summary.tiles,
            "shared_nodata_tiles": summary.shared_nodata_tiles,
            "file_bytes": summary.file_bytes,
            "write_seconds": tick.elapsed().as_secs_f64(),
        }))
    } else {
        let filename = format!("{name}.bin");
        horizontal::write_values(&out.join(&filename), values)?;
        let valid = values.iter().filter(|v| !v.is_nan()).count() as u64;
        Ok(json!({
            "product": name,
            "file": filename,
            "format": "f32_bin",
            "valid_pixels": valid,
            "file_bytes": (values.len() as u64) * 4,
            "write_seconds": tick.elapsed().as_secs_f64(),
        }))
    }
}

pub fn run(req: &Request, base: &Path, out: &Path) -> Result<Value, MapError> {
    let started = Instant::now();
    let crs = crate::crs::OutputCrs::resolve(req.epsg, req.crs_geokeys.as_ref())?;
    if req.schema != SCHEMA
        || !(1..=64).contains(&req.threads)
        || crs == crate::crs::OutputCrs::Epsg(0)
        || req.mesh_files.is_empty()
        || req.owner_cells.is_empty()
        || req.products.is_empty()
    {
        return Err(MapError::Invalid(
            "invalid plan-bundle schema, threads, crs, meshes, owner_cells or products".into(),
        ));
    }
    if out.exists() {
        return Err(MapError::Invalid(
            "output directory exists; choose a new path".into(),
        ));
    }

    // Validate requested products (unique, all known).
    let mut product_set = HashSet::new();
    for p in &req.products {
        if !ALL_PRODUCTS.contains(&p.as_str()) || !product_set.insert(p.as_str()) {
            return Err(MapError::Invalid(format!(
                "products must be unique names from {ALL_PRODUCTS:?}; got {p}"
            )));
        }
    }

    let want_depth = product_set.contains("depth");
    let want_wse = product_set.contains("wse");
    let want_vel = product_set.contains("velocity");
    let want_shear = product_set.contains("shear_stress");
    let derived_names: Vec<String> = crate::velocity::DERIVED
        .iter()
        .filter(|d| product_set.contains(**d))
        .map(|s| (*s).to_string())
        .collect();
    let ws_products: Vec<String> = whole_simulation::PRODUCTS
        .iter()
        .filter(|p| product_set.contains(**p))
        .map(|s| (*s).to_string())
        .collect();

    let need_max_profile = want_depth
        || want_wse
        || want_vel
        || want_shear
        || (!derived_names.is_empty() && !req.reduce_max);
    let need_derived_max = !derived_names.is_empty() && req.reduce_max;
    let need_ws = !ws_products.is_empty();
    let need_normals = want_vel || !derived_names.is_empty();

    if need_max_profile && req.max_profile.is_none() {
        return Err(MapError::Invalid(
            "max_profile is required for depth, wse, velocity, shear_stress or single-profile derived products".into(),
        ));
    }
    if need_normals {
        let Some(nf) = &req.velocity_normals_files else {
            return Err(MapError::Invalid(
                "velocity_normals_files required for velocity or derived products".into(),
            ));
        };
        if nf.len() != req.mesh_files.len() {
            return Err(MapError::Invalid(
                "velocity_normals_files must match mesh_files length".into(),
            ));
        }
    }
    if derived_names.iter().any(|d| d == "froude")
        && !req.gravity.is_some_and(|g| g.is_finite() && g > 0.0)
    {
        return Err(MapError::Invalid(
            "froude requires a finite positive gravity".into(),
        ));
    }
    if want_shear {
        let Some(shear) = &req.shear_stress else {
            return Err(MapError::Invalid(
                "shear_stress config required when shear_stress product is selected".into(),
            ));
        };
        crate::shear::factor(&shear.units)?;
        if shear.meshes.len() != req.mesh_files.len()
            || shear
                .meshes
                .iter()
                .any(|m| m.times == 0 || m.table_rows == 0)
        {
            return Err(MapError::Invalid(
                "shear_stress meshes must match mesh_files with nonzero times and table_rows"
                    .into(),
            ));
        }
    }
    if (need_ws || need_derived_max) && req.timesteps.is_empty() {
        return Err(MapError::Invalid(
            "timesteps required for whole-simulation or reduce_max derived products".into(),
        ));
    }
    if need_ws && req.times_hours.len() != req.timesteps.len() {
        return Err(MapError::Invalid(
            "times_hours must match timesteps length".into(),
        ));
    }
    if let Some(p) = &req.max_profile {
        if p.values_files.len() != req.mesh_files.len() {
            return Err(MapError::Invalid(
                "max_profile.values_files must match mesh_files length".into(),
            ));
        }
        if (want_vel || (!derived_names.is_empty() && !req.reduce_max))
            && p.face_velocity_files
                .as_ref()
                .is_none_or(|f| f.len() != req.mesh_files.len())
        {
            return Err(MapError::Invalid(
                "max_profile.face_velocity_files required for velocity or single-profile derived products".into(),
            ));
        }
    }
    for ts in &req.timesteps {
        if ts.values_files.len() != req.mesh_files.len() {
            return Err(MapError::Invalid(
                "every timestep values_files must match mesh_files length".into(),
            ));
        }
        if need_derived_max
            && ts
                .face_velocity_files
                .as_ref()
                .is_none_or(|f| f.len() != req.mesh_files.len())
        {
            return Err(MapError::Invalid(
                "every timestep face_velocity_files required for reduce_max derived products"
                    .into(),
            ));
        }
    }
    let has_storage = req.storage_areas_file.is_some();
    if has_storage != (req.storage_area_count > 0) || req.storage_area_count >= u32::MAX as usize {
        return Err(MapError::Invalid(
            "storage_areas_file and storage_area_count must be supplied together".into(),
        ));
    }
    if has_storage {
        if let Some(p) = &req.max_profile
            && p.storage_area_values_file.is_none()
        {
            return Err(MapError::Invalid(
                "max_profile.storage_area_values_file required with storage areas".into(),
            ));
        }
        if need_ws
            && req
                .timesteps
                .iter()
                .any(|t| t.storage_area_values_file.is_none())
        {
            return Err(MapError::Invalid(
                "timestep storage_area_values_file required with storage areas".into(),
            ));
        }
    }

    let [col, row, width, height] = req.window;
    let count = width
        .checked_mul(height)
        .filter(|&n| n > 0 && n <= model::MAX_PROFILE_PIXELS as usize)
        .ok_or_else(|| MapError::Budget("plan-bundle window empty or too large".into()))?;

    // Validate final_format and CRS GeoKeys before any payload read.
    let window_transform = [
        req.terrain_transform[0] + col as f64 * req.terrain_transform[1],
        req.terrain_transform[1],
        0.0,
        req.terrain_transform[3] + row as f64 * req.terrain_transform[5],
        0.0,
        req.terrain_transform[5],
    ];
    let final_layout = match &req.final_format {
        Some(fmt) => {
            final_tiff::check_crs(&crs)?;
            Some(final_tiff::Layout::new(
                fmt,
                width,
                height,
                window_transform,
            )?)
        }
        None => None,
    };

    // Conservative memory admission before any payload read.
    let cache = 64_u64 << 20;
    let base_per_pixel: u64 = 16 // owner(4) + ground(4) + depth(4) + wse(4)
        + if want_vel || !derived_names.is_empty() { 4 } else { 0 }
        + if (want_vel || !derived_names.is_empty())
            && req.velocity_depth == VelocityDepth::Horizontal
        {
            4
        } else {
            0
        }
        + if !derived_names.is_empty() {
            (derived_names.len() as u64) * 4
        } else {
            0
        }
        + if need_ws { 1 } else { 0 }
        + if has_storage { 28 } else { 0 };
    let mut planned = (count as u64)
        .checked_mul(base_per_pixel)
        .and_then(|v| v.checked_add(cache))
        .ok_or_else(|| MapError::Budget("plan-bundle memory plan overflow".into()))?;
    if let Some(layout) = &final_layout {
        let tiff_bytes = layout
            .planned_bytes(req.threads)
            .ok_or_else(|| MapError::Budget("plan-bundle final_format memory overflow".into()))?;
        planned = planned
            .checked_add(tiff_bytes)
            .ok_or_else(|| MapError::Budget("plan-bundle memory plan overflow".into()))?;
    }
    for mf in &req.mesh_files {
        let b = crate::sloping_binary::input_bytes(&model::resolve(base, mf))?;
        planned = planned
            .checked_add(b.saturating_mul(3))
            .ok_or_else(|| MapError::Budget("plan-bundle mesh memory overflow".into()))?;
    }
    if planned > req.max_working_bytes {
        return Err(MapError::Budget(format!(
            "plan-bundle planned working bytes ({planned}) exceed max_working_bytes ({})",
            req.max_working_bytes
        )));
    }

    // Validate GPU admission early if strict GPU requested and no GPU-eligible stage exists.
    if req.accelerator == Accelerator::GpuStrict && !need_ws && !need_derived_max {
        return Err(MapError::Unsupported(
            "gpu_strict in plan-bundle requires whole-simulation or reduce_max derived products"
                .into(),
        ));
    }

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(req.threads)
        .build()
        .map_err(|e| MapError::Internal(format!("thread pool: {e}")))?;

    // --- Stage 1: Single terrain open, geometry load, ownership burn, terrain decode ---
    let terrain = pool.install(|| {
        NativeTerrain::open_crs(
            model::resolve(base, &req.terrain)
                .to_str()
                .ok_or_else(|| MapError::Invalid("terrain path not UTF-8".into()))?,
            &crs,
            &req.crs_identity,
            QueryConvention::PixelCenter,
            NodataPolicy::Dry,
            cache,
        )
    })?;
    if terrain.nodata.is_none()
        || terrain.gt != req.terrain_transform
        || (terrain.gt[1] + terrain.gt[5]).abs() > terrain.gt[1].abs() * 1e-12
        || col.checked_add(width).is_none_or(|v| v > terrain.width)
        || row.checked_add(height).is_none_or(|v| v > terrain.height)
    {
        return Err(MapError::Unsupported(
            "plan-bundle terrain identity, nodata, square grid or window mismatch".into(),
        ));
    }
    let source_shape = [terrain.width, terrain.height];

    let geo_tick = Instant::now();
    let mut meshes: Vec<Mesh> = Vec::with_capacity(req.mesh_files.len());
    let mut stencils: Vec<Vec<Option<sloping::CellStencil>>> =
        Vec::with_capacity(req.mesh_files.len());
    for mf in &req.mesh_files {
        let geom = crate::sloping_binary::load(&model::resolve(base, mf))?;
        let (m, s) = geom.prepare()?;
        meshes.push(m);
        stencils.push(s);
    }
    for &[m, c] in &req.owner_cells {
        if m >= meshes.len() || c >= meshes[m].cells.len() || meshes[m].cells[c].virtual_cell {
            return Err(MapError::Invalid(
                "plan-bundle ownership requires physical mesh cells".into(),
            ));
        }
    }
    let normals = match &req.velocity_normals_files {
        Some(files) => {
            let mut out_n = Vec::with_capacity(files.len());
            for (mesh, file) in meshes.iter().zip(files) {
                out_n.push(crate::velocity::read_normals(
                    &model::resolve(base, file),
                    mesh.faces.len(),
                )?);
            }
            Some(out_n)
        }
        None => None,
    };
    let geometry_prepare_seconds = geo_tick.elapsed().as_secs_f64();

    let own_tick = Instant::now();
    let grid = terrio::ops::rasterize::Grid {
        geo_transform: window_transform,
        cols: width,
        rows: height,
        crs: Default::default(),
    };
    let cells_wkb = crate::ownership::load(
        &model::resolve(base, &req.geometry_file),
        req.owner_cells.len(),
        false,
    )?;
    let mut owner = pool.install(|| crate::ownership::burn(cells_wkb, grid.clone()))?;
    let aoi_mask = if let Some(filename) = &req.aoi_file {
        let mask = pool.install(|| {
            crate::aoi::mask(&model::resolve(base, filename), terrain.gt, req.window)
        })?;
        pool.install(|| {
            owner
                .par_iter_mut()
                .zip(mask.par_iter())
                .for_each(|(label, &m)| {
                    if m == 0 {
                        *label = 0;
                    }
                });
        });
        Some(mask)
    } else {
        None
    };
    let ownership_prepare_seconds = own_tick.elapsed().as_secs_f64();

    let ter_tick = Instant::now();
    let mut ground = vec![sloping::NODATA; count];
    // Preserve exact terrain validity independently of `sloping::NODATA` so
    // valid elevations equal to -9999.0 remain valid in whole-simulation.
    let mut ground_valid = if need_ws {
        vec![0_u8; count]
    } else {
        Vec::new()
    };
    let (bw, bh) = terrain.block;
    let read_concurrency = terrain.read_concurrency(req.threads);
    let mut remaining = ground.as_mut_slice();
    let mut valid_remaining = ground_valid.as_mut_slice();
    let mut stripes = Vec::new();
    for (offset, rows) in source_row_stripes(row, height, bh) {
        let len = rows * width;
        let (dest, rest) = remaining.split_at_mut(len);
        remaining = rest;
        let vdest = if need_ws {
            let (vd, vr) = valid_remaining.split_at_mut(len);
            valid_remaining = vr;
            vd
        } else {
            &mut []
        };
        stripes.push((row + offset, dest, vdest));
    }
    let read_stripe =
        |(first, dest, vdest): (usize, &mut [f32], &mut [u8])| -> Result<(), MapError> {
            let last = first + dest.len() / width;
            for by in first / bh..=(last - 1) / bh {
                for bx in col / bw..=(col + width - 1) / bw {
                    let win = terrain.block_window(bx, by);
                    let r0 = first.max(win.y);
                    let r1 = last.min(win.y + win.height);
                    let c0 = col.max(win.x);
                    let c1 = (col + width).min(win.x + win.width);
                    if !(r0..r1).any(|r| {
                        owner[(r - row) * width + c0 - col..(r - row) * width + c1 - col]
                            .iter()
                            .any(|&lbl| lbl != 0)
                    }) {
                        continue;
                    }
                    let block = terrain.get_block(bx, by)?;
                    for r in r0..r1 {
                        for c in c0..c1 {
                            if owner[(r - row) * width + c - col] == 0 {
                                continue;
                            }
                            if let Some(val) =
                                terrain.classify(block[(r - win.y) * win.width + c - win.x])
                            {
                                if !val.is_finite() {
                                    return Err(MapError::Terrain(
                                        "nonfinite plan-bundle terrain".into(),
                                    ));
                                }
                                let idx = (r - first) * width + c - col;
                                dest[idx] = val as f32;
                                if !vdest.is_empty() {
                                    vdest[idx] = 1;
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        };
    if read_concurrency <= 1 {
        for stripe in stripes {
            read_stripe(stripe)?;
        }
    } else {
        let slots = crate::storage_area::ReadSlots::new(read_concurrency);
        pool.install(|| {
            stripes.into_par_iter().try_for_each(|stripe| {
                let _guard = slots.acquire();
                read_stripe(stripe)
            })
        })?;
    }
    let terrain_prepare_seconds = ter_tick.elapsed().as_secs_f64();

    let storage_tick = Instant::now();
    let storage = req
        .storage_areas_file
        .as_ref()
        .map(|file| -> Result<_, MapError> {
            let mut pixels = crate::storage_area::prepare(
                &model::resolve(base, file),
                req.storage_area_count,
                &grid,
                &owner,
                aoi_mask.as_deref(),
                &pool,
            )?;
            crate::storage_area::read_ground_in_pool(&mut pixels, &terrain, req.window, &pool)?;
            Ok(pixels)
        })
        .transpose()?;
    let storage_prepare_seconds = storage_tick.elapsed().as_secs_f64();
    drop(aoi_mask);

    let window = sloping::RasterWindow {
        native_grid: None,
        source_transform: terrain.gt,
        source_tile: [bw, bh],
        width,
        height,
        transform: window_transform,
        owner: &owner,
        terrain: &ground,
        owner_cells: &req.owner_cells,
    };
    let weight_budget = (32_u64 << 20).min(req.max_working_bytes.saturating_sub(planned));
    let mut weights =
        if weight_budget > 0 && req.options.render_mode != sloping::RenderMode::WithFaces {
            Some(sloping::PixelWeights::prepare(
                &stencils,
                &window,
                weight_budget as usize,
                &pool,
            )?)
        } else {
            None
        };

    // Create output directory now that all inputs, terrain, ownership, and budgets are validated.
    fs::create_dir(out)?;

    let mut delivered: HashMap<String, Value> = HashMap::new();
    let mut gpu_telemetries: serde_json::Map<String, Value> = serde_json::Map::new();

    // --- Stage 2: Max-profile products (depth, wse, velocity, shear_stress, single-profile derived) ---
    let max_tick = Instant::now();
    if let Some(profile) = req.max_profile.as_ref().filter(|_| need_max_profile) {
        let mut prepared = Vec::with_capacity(meshes.len());
        let mut cell_values = Vec::with_capacity(meshes.len());
        for ((mesh, stencil), fname) in meshes.iter().zip(&stencils).zip(&profile.values_files) {
            let wse = read_mesh_values(&model::resolve(base, fname), mesh.cells.len())?;
            prepared.push(if mesh.faces.is_empty() {
                sloping::PreparedProfile::unread(req.options)
            } else {
                sloping::prepare_profile_with_options(
                    mesh,
                    stencil,
                    &wse,
                    0.001,
                    &pool,
                    req.options,
                )?
            });
            cell_values.push(wse);
        }
        let (mut depth, mut wse) = sloping::render_profile_cached(
            &stencils,
            &prepared,
            &window,
            0.001,
            &pool,
            weights.as_ref(),
        )?;
        crate::finalize::apply(&mut depth, &mut wse, &pool);
        if let Some(sa) = storage.as_ref() {
            let path = profile
                .storage_area_values_file
                .as_ref()
                .ok_or_else(|| MapError::Invalid("max storage_area_values_file missing".into()))?;
            let sa_vals = crate::storage_area::values(&model::resolve(base, path), sa.count)?;
            crate::storage_area::apply_with_flooded(sa, &sa_vals, 0.0, &mut depth, &mut wse)?;
        }

        if want_wse {
            let rec = deliver_product("wse", &wse, out, final_layout.as_ref(), &crs, &pool)?;
            delivered.insert("wse".into(), rec);
        }
        drop(wse);

        if want_vel || (!derived_names.is_empty() && !req.reduce_max) {
            let normals = normals.as_ref().unwrap();
            let files = profile.face_velocity_files.as_ref().unwrap();
            let mut face_vel = Vec::with_capacity(meshes.len());
            for (mesh, file) in meshes.iter().zip(files) {
                face_vel.push(crate::velocity::read_face_velocity(
                    &model::resolve(base, file),
                    mesh.faces.len(),
                )?);
            }
            let inputs: Vec<_> = meshes
                .iter()
                .zip(&stencils)
                .zip(&cell_values)
                .zip(normals)
                .zip(&face_vel)
                .map(|((((m, s), w), n), v)| {
                    (m, s.as_slice(), w.as_slice(), n.as_slice(), v.as_slice())
                })
                .collect();
            let horiz = match req.velocity_depth {
                VelocityDepth::Rendered => None,
                VelocityDepth::Horizontal => Some(crate::velocity::horizontal_depth_in_pool(
                    &window,
                    &meshes,
                    &cell_values,
                    &pool,
                )?),
            };
            let clip = horiz.as_deref().unwrap_or(&depth);
            let vel = crate::velocity::render_on_source_grid(
                &inputs,
                &window,
                clip,
                &pool,
                source_shape,
            )?;
            if want_vel {
                let rec =
                    deliver_product("velocity", &vel, out, final_layout.as_ref(), &crs, &pool)?;
                delivered.insert("velocity".into(), rec);
            }
            if !derived_names.is_empty() && !req.reduce_max {
                let derived = crate::velocity::derive_all_in_pool(
                    &derived_names,
                    clip,
                    &vel,
                    req.gravity.unwrap_or(f32::NAN),
                    &pool,
                )?;
                for (name, vals) in derived_names.iter().zip(&derived) {
                    let rec = deliver_product(name, vals, out, final_layout.as_ref(), &crs, &pool)?;
                    delivered.insert(name.clone(), rec);
                }
            }
        }

        if want_shear {
            let shear_cfg = req.shear_stress.as_ref().unwrap();
            let factor = crate::shear::factor(&shear_cfg.units)?;
            let mut facepoints = Vec::with_capacity(meshes.len());
            for (mesh, input) in meshes.iter().zip(&shear_cfg.meshes) {
                let nrm = crate::velocity::read_normals(
                    &model::resolve(base, &input.normals_file),
                    mesh.faces.len(),
                )?;
                let tables = crate::shear::read_tables(
                    &model::resolve(base, &input.tables_info_file),
                    &model::resolve(base, &input.tables_values_file),
                    mesh.faces.len(),
                    input.table_rows,
                )?;
                let geom = crate::shear::FaceGeometry::new(mesh, &nrm, &tables)?;
                let max = crate::shear::face_max_from_files(
                    &geom,
                    &model::resolve(base, &input.water_surface_file),
                    &model::resolve(base, &input.face_velocity_file),
                    input.times,
                    factor,
                    &pool,
                )?;
                facepoints.push(crate::shear::facepoint_values(mesh, &max));
            }
            let clip = crate::shear::clip_depth(
                shear_cfg.depth,
                &depth,
                &window,
                &meshes,
                &cell_values,
                &pool,
            )?;
            let inputs: Vec<_> = meshes
                .iter()
                .zip(&stencils)
                .zip(&cell_values)
                .zip(&facepoints)
                .map(|(((m, s), w), fp)| (m, s.as_slice(), w.as_slice(), fp.as_slice()))
                .collect();
            let shear_vals = crate::shear::render(&inputs, &window, &clip, &pool, source_shape)?;
            let rec = deliver_product(
                "shear_stress",
                &shear_vals,
                out,
                final_layout.as_ref(),
                &crs,
                &pool,
            )?;
            delivered.insert("shear_stress".into(), rec);
        }

        if want_depth {
            let rec = deliver_product("depth", &depth, out, final_layout.as_ref(), &crs, &pool)?;
            delivered.insert("depth".into(), rec);
        }
    }
    let max_profile_seconds = max_tick.elapsed().as_secs_f64();
    // Release the pixel-weight cache early when no later stage reuses it, and
    // charge its actual bytes to subsequent GPU admission when kept resident.
    if !need_derived_max {
        weights = None;
    }
    let resident_cpu = planned.saturating_add(weights.as_ref().map_or(0, |w| w.bytes() as u64));

    // --- Stage 3: Whole-simulation products on resident owner/ground/storage ---
    let ws_tick = Instant::now();
    let mut ws_meta = Value::Null;
    if need_ws {
        let mut ws_ground = vec![f32::NAN; count];
        pool.install(|| {
            ws_ground
                .par_iter_mut()
                .zip(ground.par_iter().zip(ground_valid.par_iter()))
                .for_each(|(dst, (&g, &valid))| {
                    if valid != 0 {
                        *dst = g;
                    }
                });
        });
        let cell_minimum: Vec<f32> = match &req.cell_minimum_file {
            Some(file) => {
                horizontal::read_cell_values(&model::resolve(base, file), req.owner_cells.len())?
            }
            None => req
                .owner_cells
                .iter()
                .map(|&[m, c]| meshes[m].cells[c].minimum)
                .collect(),
        };
        let res = whole_simulation::run_resident(
            &owner,
            &ws_ground,
            storage.as_ref(),
            &cell_minimum,
            &req.times_hours,
            req.threshold,
            &ws_products,
            req.max_working_bytes,
            resident_cpu,
            req.accelerator,
            req.gpu_budget_bytes,
            &pool,
            |pos| {
                let ts = &req.timesteps[pos];
                let mut per_mesh = Vec::with_capacity(meshes.len());
                for (mesh, fname) in meshes.iter().zip(&ts.values_files) {
                    per_mesh.push(read_mesh_values(
                        &model::resolve(base, fname),
                        mesh.cells.len(),
                    )?);
                }
                let cell_vals: Vec<f32> = req
                    .owner_cells
                    .iter()
                    .map(|&[m, c]| per_mesh[m][c])
                    .collect();
                let pools = match (&storage, &ts.storage_area_values_file) {
                    (Some(sa), Some(f)) => Some(crate::storage_area::values(
                        &model::resolve(base, f),
                        sa.count,
                    )?),
                    _ => None,
                };
                Ok((cell_vals, pools))
            },
        )?;
        if res.irregular_intervals && !req.allow_unqualified {
            return Err(MapError::Unsupported(
                "whole-simulation irregular intervals present; set allow_unqualified to deliver"
                    .into(),
            ));
        }
        if let Some(tel) = &res.gpu_telemetry {
            gpu_telemetries.insert("whole_simulation".into(), json!(tel));
        }
        for name in &ws_products {
            let vals = match name.as_str() {
                "arrival_time" => &res.arrival,
                "duration" => &res.duration,
                _ => &res.percent,
            };
            let rec = deliver_product(name, vals, out, final_layout.as_ref(), &crs, &pool)?;
            delivered.insert(name.clone(), rec);
        }
        ws_meta = json!({
            "times": req.timesteps.len(),
            "threshold": req.threshold,
            "wet_pixels": res.wet_pixels,
            "initially_wet_pixels": res.initially_wet,
            "multiple_period_pixels": res.multiple_periods,
            "threshold_equal_samples": res.equal_samples,
            "irregular_intervals": res.irregular_intervals,
            "product_seconds": res.product_seconds,
        });
    }
    let whole_simulation_seconds = ws_tick.elapsed().as_secs_f64();

    // --- Stage 4: Derived products `reduce_max` over timesteps on resident meshes/terrain ---
    let derived_tick = Instant::now();
    if need_derived_max {
        let normals = normals.as_ref().unwrap();
        let gravity = req.gravity.unwrap_or(f32::NAN);
        let gpu_est = (count as u64)
            .saturating_mul((2 + derived_names.len().max(1) as u64) * 4)
            .saturating_add(65536);
        let (gpu_admitted, gpu_budget, gpu_fallback) = if !req.accelerator.is_cpu_only() {
            crate::gpu::admit_budget(
                req.accelerator,
                req.gpu_budget_bytes,
                req.max_working_bytes,
                resident_cpu,
                gpu_est,
                crate::gpu::is_uma() && count >= 131_072 && req.timesteps.len() >= 8,
            )?
        } else {
            (false, 0, None)
        };
        let _ = (gpu_admitted, gpu_budget);
        #[cfg(feature = "gpu")]
        let mut gpu_derived = if gpu_admitted {
            Some(crate::gpu::DerivedMaxSession::new(
                req.accelerator,
                gpu_budget,
                count,
                &derived_names,
                gravity,
            )?)
        } else {
            None
        };
        #[cfg(feature = "gpu")]
        let use_gpu = gpu_derived.is_some();
        #[cfg(not(feature = "gpu"))]
        let use_gpu = false;

        let mut maxima = if !use_gpu {
            vec![vec![f32::NAN; count]; derived_names.len()]
        } else {
            Vec::new()
        };

        for ts in &req.timesteps {
            let mut prepared = Vec::with_capacity(meshes.len());
            let mut cell_values = Vec::with_capacity(meshes.len());
            for ((mesh, stencil), fname) in meshes.iter().zip(&stencils).zip(&ts.values_files) {
                let wse = read_mesh_values(&model::resolve(base, fname), mesh.cells.len())?;
                prepared.push(if mesh.faces.is_empty() {
                    sloping::PreparedProfile::unread(req.options)
                } else {
                    sloping::prepare_profile_with_options(
                        mesh,
                        stencil,
                        &wse,
                        0.001,
                        &pool,
                        req.options,
                    )?
                });
                cell_values.push(wse);
            }
            let clip = match req.velocity_depth {
                VelocityDepth::Horizontal => crate::velocity::horizontal_depth_in_pool(
                    &window,
                    &meshes,
                    &cell_values,
                    &pool,
                )?,
                VelocityDepth::Rendered => {
                    let (mut d, mut w) = sloping::render_profile_cached(
                        &stencils,
                        &prepared,
                        &window,
                        0.001,
                        &pool,
                        weights.as_ref(),
                    )?;
                    crate::finalize::apply(&mut d, &mut w, &pool);
                    d
                }
            };
            let fv_files = ts.face_velocity_files.as_ref().unwrap();
            let mut face_vel = Vec::with_capacity(meshes.len());
            for (mesh, file) in meshes.iter().zip(fv_files) {
                face_vel.push(crate::velocity::read_face_velocity(
                    &model::resolve(base, file),
                    mesh.faces.len(),
                )?);
            }
            let inputs: Vec<_> = meshes
                .iter()
                .zip(&stencils)
                .zip(&cell_values)
                .zip(normals)
                .zip(&face_vel)
                .map(|((((m, s), w), n), v)| {
                    (m, s.as_slice(), w.as_slice(), n.as_slice(), v.as_slice())
                })
                .collect();
            let vel = crate::velocity::render_on_source_grid(
                &inputs,
                &window,
                &clip,
                &pool,
                source_shape,
            )?;

            #[cfg(feature = "gpu")]
            let pushed_gpu = if let Some(gpu) = gpu_derived.as_mut() {
                gpu.push_step(&clip, &vel)?;
                true
            } else {
                false
            };
            #[cfg(not(feature = "gpu"))]
            let pushed_gpu = false;
            if !pushed_gpu {
                crate::velocity::accumulate_derived_max_in_pool(
                    &derived_names,
                    &clip,
                    &vel,
                    gravity,
                    &mut maxima,
                    &pool,
                )?;
            }
        }

        #[cfg(feature = "gpu")]
        if let Some(gpu) = gpu_derived.take() {
            let (gpu_max, tel) = gpu.finish()?;
            maxima = gpu_max;
            gpu_telemetries.insert("derived_reduce_max".into(), json!(tel));
        }
        if !req.accelerator.is_cpu_only() && !gpu_telemetries.contains_key("derived_reduce_max") {
            gpu_telemetries.insert(
                "derived_reduce_max".into(),
                json!(GpuTelemetry::cpu(req.accelerator, gpu_fallback)),
            );
        }
        for (name, vals) in derived_names.iter().zip(&maxima) {
            let rec = deliver_product(name, vals, out, final_layout.as_ref(), &crs, &pool)?;
            delivered.insert(name.clone(), rec);
        }
    }
    let derived_max_seconds = derived_tick.elapsed().as_secs_f64();

    let ordered_products: Vec<Value> = req
        .products
        .iter()
        .filter_map(|p| delivered.remove(p))
        .collect();
    let mut report = json!({
        "schema": "ras-commander-plan-bundle-report/1",
        "status": "complete",
        "method": method_record(),
        "window": req.window,
        "pixels": count,
        "threads": req.threads,
        "products": ordered_products,
        "timings": {
            "geometry_prepare_seconds": geometry_prepare_seconds,
            "ownership_prepare_seconds": ownership_prepare_seconds,
            "terrain_prepare_seconds": terrain_prepare_seconds,
            "storage_prepare_seconds": storage_prepare_seconds,
            "max_profile_seconds": max_profile_seconds,
            "whole_simulation_seconds": whole_simulation_seconds,
            "derived_max_seconds": derived_max_seconds,
            "total_seconds": started.elapsed().as_secs_f64(),
        },
        "terrain_cache": json!(terrain.stats()),
    });
    if !ws_meta.is_null() {
        report["whole_simulation"] = ws_meta;
    }
    if !gpu_telemetries.is_empty() {
        report["gpu_telemetry"] = Value::Object(gpu_telemetries);
    }
    sink::write_json(&out.join("report.json"), &report)?;
    Ok(report)
}
