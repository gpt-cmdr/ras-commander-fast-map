//! Horizontal cell-constant mapping. Caller supplies deterministic pixel ownership;
//! native terrain is decoded once for the constrained window and reused across profiles.
//! No triangulation, resampling, per-pixel cache lock, or GDAL dependency.
use crate::{
    MapError,
    model::{self, CrsIdentity, NodataPolicy, QueryConvention},
    sink,
    terrain::NativeTerrain,
};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    time::Instant,
};

pub const SCHEMA: &str = "ras2fim-horizontal-request/1";
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    pub terrain: String,
    /// EPSG code of the terrain; 0 or absent with `crs_geokeys`.
    #[serde(default)]
    pub epsg: u32,
    /// Terrain CRS as verbatim GeoKey tags (see [`crate::crs`]). Outputs are raw
    /// Float32 on the terrain grid, labelled by the caller.
    #[serde(default)]
    pub crs_geokeys: Option<crate::crs::GeoKeys>,
    pub crs_identity: CrsIdentity,
    pub terrain_transform: [f64; 6],
    pub window: [usize; 4], // col, row, width, height
    #[serde(default)]
    pub owner_file: String, // u32 little endian, 0=dry, i+1=cell table position
    #[serde(default)]
    pub geometry_file: Option<String>,
    #[serde(default)]
    pub aoi_file: Option<String>,
    pub cell_count: usize,
    pub profiles: Vec<Profile>,
    pub min_depth: f64,
    pub threads: usize,
    pub max_working_bytes: u64,
    #[serde(default)]
    pub stream_outputs: bool,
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
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub values_file: String,
    /// Storage-area WSE for this profile (f32 per area), required with storage areas.
    #[serde(default)]
    pub storage_area_values_file: Option<String>,
}

/// Checks that storage-area polygons, count and per-profile values come together.
pub(crate) fn validate_storage_fields<'a>(
    file: Option<&String>,
    count: usize,
    mut profile_values: impl Iterator<Item = Option<&'a String>>,
) -> Result<bool, MapError> {
    let storage = file.is_some();
    if storage != (count > 0)
        || count >= u32::MAX as usize
        || profile_values.any(|v| v.is_some() != storage)
    {
        return Err(MapError::Invalid(
            "storage_areas_file, storage_area_count and every profile's storage_area_values_file go together".into(),
        ));
    }
    Ok(storage)
}

pub fn method_record() -> Value {
    let mut record = json!({"method_id":"horizontal-cell-constant/2", "backend":"rust", "stream_outputs":true,
        "arithmetic":"native float32 WSE >= terrain + plot tolerance; float32 subtraction; optional strict positive depth cutoff",
        "native_plot_tolerance":0.001_f32,
        "ownership":"terrio pixel-centre polygons or supplied u32 labels; 0 dry; cell position + 1",
        "native_ownership":true,"aoi_mask":crate::aoi::METHOD,
        "terrain":"same-CRS north-up square float32 GeoTIFF; native terrio block reads once per window",
        "reuse":"terrain and ownership shared across all profiles; pixel parallelism inside bounded Rayon pool",
        "terrain_scope":crate::terrain_scope::METHOD_ID,
        "storage_area_surfaces":crate::storage_area::METHOD_ID,
        "scope":"2D horizontal cells; optional storage-area level pools; no native sloping, 1D or structure renderer"});
    crate::crs::advertise(&mut record);
    record
}
fn bytes(count: usize, width: usize) -> Result<u64, MapError> {
    count
        .checked_mul(width)
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(|| MapError::Budget("horizontal size overflow".into()))
}
fn read_bytes(path: &Path, expected: u64) -> Result<Vec<u8>, MapError> {
    if fs::metadata(path)?.len() != expected {
        return Err(MapError::Invalid(format!(
            "{}: expected {expected} bytes",
            path.display()
        )));
    }
    let data = fs::read(path)?;
    if data.len() as u64 != expected {
        return Err(MapError::Invalid("input size changed".into()));
    }
    Ok(data)
}
/// One little-endian float32 per cell; NaN allowed, infinities rejected.
pub(crate) fn read_cell_values(path: &Path, count: usize) -> Result<Vec<f32>, MapError> {
    read_values(path, count)
}
fn read_values(path: &Path, count: usize) -> Result<Vec<f32>, MapError> {
    let raw = read_bytes(path, bytes(count, 4)?)?;
    let values: Vec<_> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| f32::from_le_bytes(*v))
        .collect();
    if values.iter().any(|v| v.is_infinite()) {
        return Err(MapError::Invalid(
            "horizontal WSE must be finite or NaN".into(),
        ));
    }
    Ok(values)
}
pub(crate) fn write_f32(writer: &mut impl Write, values: &[f32]) -> Result<(), MapError> {
    let mut buffer = vec![0_u8; 65536];
    for chunk in values.chunks(16384) {
        for (value, bytes) in chunk.iter().zip(buffer.as_chunks_mut::<4>().0.iter_mut()) {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        writer.write_all(&buffer[..chunk.len() * 4])?;
    }
    Ok(())
}
pub(crate) fn write_values(path: &Path, values: &[f32]) -> Result<(), MapError> {
    let partial = path.with_extension("bin.partial");
    let mut writer = BufWriter::new(File::create(&partial)?);
    write_f32(&mut writer, values)?;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    fs::rename(partial, path)?;
    Ok(())
}
/// Pure float32 kernel; each pixel is independent and never uses fused operations.
fn evaluate(
    owner: &[u32],
    ground: &[f32],
    values: &[f32],
    threshold: f32,
    depth: &mut [f32],
    wse: &mut [f32],
) -> Result<(), MapError> {
    const CHUNK: usize = 32768;
    depth
        .par_chunks_mut(CHUNK)
        .zip(wse.par_chunks_mut(CHUNK))
        .zip(owner.par_chunks(CHUNK))
        .zip(ground.par_chunks(CHUNK))
        .try_for_each(|(((d, w), o), g)| {
            crate::simd::horizontal_eval_chunk(o, g, values, threshold, d, w)
        })
}
/// One pixel of [`evaluate`] without an added cutoff: the native float32 plot
/// test, then subtraction. Returns the depth of a visible pixel.
#[inline]
pub(crate) fn plot(value: f32, ground: f32) -> Result<Option<f32>, MapError> {
    if !ground.is_finite() || value.is_nan() {
        return Ok(None);
    }
    let delta = value - ground;
    if delta.is_infinite() {
        return Err(MapError::Invalid("float32 depth overflow".into()));
    }
    Ok((value >= ground + 0.001_f32).then_some(delta))
}

pub fn run(req: &Request, base: &Path, out: &Path) -> Result<Value, MapError> {
    run_with(req, base, out, None)
}

#[cfg(test)]
pub(crate) fn evaluate_for_test(
    owner: &[u32],
    ground: &[f32],
    values: &[f32],
    depth: &mut [f32],
    wse: &mut [f32],
) {
    evaluate(owner, ground, values, 0.0, depth, wse).unwrap();
}

/// Receives the prepared window once, then each profile's raw values in
/// request order, instead of rendered products being delivered.
pub(crate) trait Consumer: Send {
    /// Called after horizontal CPU admission (`horizontal_cpu_bytes`) and
    /// before any pixel reads or directory creation, so the consumer can
    /// finalize combined UMA GPU admission against the full CPU plan.
    fn admit_horizontal_plan(&mut self, _horizontal_cpu_bytes: u64) -> Result<(), MapError> {
        Ok(())
    }
    /// Window ownership (0 = none, else cell position + 1) and terrain
    /// (NaN = nodata), after AOI masking, and the storage-area pixels when the
    /// request has storage areas.
    fn prepare(
        &mut self,
        owner: &[u32],
        ground: &[f32],
        storage: Option<&crate::storage_area::StorageAreaPixels>,
    ) -> Result<(), MapError>;
    /// Cell WSE (NaN = dry) of one profile, and its storage-area WSE (one
    /// finite value per area) when the request has storage areas.
    fn profile(
        &mut self,
        position: usize,
        values: &[f32],
        storage: Option<&[f32]>,
    ) -> Result<(), MapError>;
    /// Called once after the final profile has been delivered (e.g. to flush
    /// any batched GPU dispatches).
    fn finish_profiles(&mut self) -> Result<(), MapError> {
        Ok(())
    }
}

/// Runs the horizontal pipeline. With a consumer, profiles are handed to it in
/// request order instead of being delivered as products; any profile failure
/// then aborts the whole run.
pub(crate) fn run_with(
    req: &Request,
    base: &Path,
    out: &Path,
    mut consumer: Option<&mut dyn Consumer>,
) -> Result<Value, MapError> {
    let started = Instant::now();
    let crs = crate::crs::OutputCrs::resolve(req.epsg, req.crs_geokeys.as_ref())?;
    if req.schema != SCHEMA
        || !(1..=64).contains(&req.threads)
        || req.profiles.is_empty()
        || crs == crate::crs::OutputCrs::Epsg(0)
        || req.cell_count == 0
        || req.cell_count >= u32::MAX as usize
        || !req.min_depth.is_finite()
        || req.min_depth < 0.0
    {
        return Err(MapError::Invalid(
            "invalid horizontal schema, profiles, cells, threshold or thread count".into(),
        ));
    }
    let [col, row, width, height] = req.window;
    let count = width
        .checked_mul(height)
        .filter(|n| *n > 0 && *n <= model::MAX_PROFILE_PIXELS as usize)
        .ok_or_else(|| MapError::Budget("horizontal window empty or too large".into()))?;
    if let Some(scope) = &req.terrain_scope {
        scope.validate()?;
    }
    let storage = validate_storage_fields(
        req.storage_areas_file.as_ref(),
        req.storage_area_count,
        req.profiles
            .iter()
            .map(|p| p.storage_area_values_file.as_ref()),
    )?;
    let mut ids = HashSet::new();
    for p in &req.profiles {
        model::validate_id(&p.id)?;
        if !ids.insert(model::id_key(&p.id)) {
            return Err(MapError::Invalid("duplicate profile id".into()));
        }
    }
    // Fixed resident cache plus conservative array/IO-copy admission. Decoder transients are
    // included separately after inspecting the terrain layout; this is not an OS RSS cap.
    let cache = 64_u64 << 20;
    let scope_bytes = if req.terrain_scope.is_some() {
        bytes(width + 2, height + 2)?
    } else {
        0
    };
    // Storage areas: forward/reverse label burns, the retained AOI mask and
    // sparse pixel lists (28 bytes per window pixel, conservatively).
    let planned = bytes(count, if storage { 68 } else { 40 })?
        .checked_add(scope_bytes)
        .ok_or_else(|| MapError::Budget("size overflow".into()))?
        .checked_add(bytes(req.cell_count, 64)?)
        .and_then(|v| v.checked_add(cache))
        .ok_or_else(|| MapError::Budget("size overflow".into()))?;
    if planned > req.max_working_bytes {
        return Err(MapError::Budget(
            "horizontal array plan exceeds budget".into(),
        ));
    }
    let terrain_path = model::resolve(base, &req.terrain);
    let terrain = NativeTerrain::open_crs(
        terrain_path
            .to_str()
            .ok_or_else(|| MapError::Invalid("terrain path not UTF-8".into()))?,
        &crs,
        &req.crs_identity,
        QueryConvention::PixelCenter,
        NodataPolicy::Dry,
        cache,
    )?;
    if terrain.nodata.is_none()
        || terrain.gt != req.terrain_transform
        || (terrain.gt[1] + terrain.gt[5]).abs() > terrain.gt[1].abs() * 1e-12
        || col.checked_add(width).is_none_or(|v| v > terrain.width)
        || row.checked_add(height).is_none_or(|v| v > terrain.height)
    {
        return Err(MapError::Unsupported(
            "horizontal terrain identity, nodata, square grid or window mismatch".into(),
        ));
    }
    if terrain.max_block_bytes() > cache {
        return Err(MapError::Unsupported(
            "terrain block exceeds 64 MiB; export tiled terrain".into(),
        ));
    }
    let geometry_bytes = [
        req.geometry_file.as_ref(),
        req.aoi_file.as_ref(),
        req.storage_areas_file.as_ref(),
    ]
    .into_iter()
    .flatten()
    .try_fold(0_u64, |sum, name| -> Result<u64, MapError> {
        sum.checked_add(fs::metadata(model::resolve(base, name))?.len())
            .ok_or_else(|| MapError::Budget("geometry size overflow".into()))
    })?;
    let geometry_plan = geometry_bytes
        .checked_mul(12)
        .ok_or_else(|| MapError::Budget("geometry size overflow".into()))?;
    let read_concurrency = terrain.read_concurrency(req.threads);
    let decoder_transient = terrain
        .decoder_transient_bytes_per_load()
        .checked_mul(read_concurrency as u64)
        .ok_or_else(|| MapError::Budget("terrain transient size overflow".into()))?;
    let admitted = planned
        .checked_add(geometry_plan)
        .ok_or_else(|| MapError::Budget("geometry plan overflow".into()))?
        .checked_add(crate::aoi::scratch_bytes(
            req.aoi_file
                .as_ref()
                .map(|p| model::resolve(base, p))
                .as_deref(),
            req.threads,
        )?)
        .ok_or_else(|| MapError::Budget("AOI plan overflow".into()))?
        .checked_add(decoder_transient)
        .ok_or_else(|| MapError::Budget("terrain transient size overflow".into()))?;
    if admitted > req.max_working_bytes {
        return Err(MapError::Budget(
            "terrain decode plan exceeds budget".into(),
        ));
    }
    let cell_table_bytes = (req.cell_count.max(1) as u64).saturating_mul(4);
    let gpu_est_bytes = (count as u64)
        .saturating_mul(16)
        .saturating_add(cell_table_bytes)
        .saturating_add(65536);
    let (gpu_admitted, gpu_budget, gpu_fallback) = if let Some(c) = consumer.as_deref_mut() {
        c.admit_horizontal_plan(admitted)?;
        (false, 0, None)
    } else if !req.accelerator.is_cpu_only() {
        crate::gpu::admit_budget_with_binding(
            req.accelerator,
            req.gpu_budget_bytes,
            req.max_working_bytes,
            admitted,
            gpu_est_bytes,
            cell_table_bytes,
            count >= 262_144 && req.profiles.len() >= 4,
        )?
    } else {
        (false, 0, None)
    };
    let _ = (gpu_admitted, gpu_budget);
    // Check all lengths before reading pixel arrays.
    let owner_path = model::resolve(base, &req.owner_file);
    if req.geometry_file.is_some() == !req.owner_file.is_empty()
        || (req.aoi_file.is_some() && req.geometry_file.is_none())
    {
        return Err(MapError::Invalid(
            "supply geometry_file or owner_file, exclusively".into(),
        ));
    }
    if req.geometry_file.is_none() && fs::metadata(&owner_path)?.len() != bytes(count, 4)? {
        return Err(MapError::Invalid("owner length mismatch".into()));
    }
    for p in &req.profiles {
        if fs::metadata(model::resolve(base, &p.values_file))?.len() != bytes(req.cell_count, 4)? {
            return Err(MapError::Invalid(format!(
                "{}: values length mismatch",
                p.id
            )));
        }
        if let Some(file) = &p.storage_area_values_file
            && fs::metadata(model::resolve(base, file))?.len() != bytes(req.storage_area_count, 4)?
        {
            return Err(MapError::Invalid(format!(
                "{}: storage-area values length mismatch",
                p.id
            )));
        }
    }
    fs::create_dir(out)?;
    let mut report = json!({"schema":"ras2fim-horizontal-report/1", "status":"in_progress",
        "method":method_record(), "window":req.window, "planned_bytes":admitted,
        "threads":req.threads, "profiles":[]});
    if crs.geokeys().is_some() {
        // Raw Float32 outputs carry no CRS; the report names it.
        report["output_crs"] = crs.echo();
    }
    sink::write_json(&out.join("report.json"), &report)?;
    let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> Result<(), MapError> {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(req.threads)
                .build()
                .map_err(|e| MapError::Internal(e.to_string()))?;
            let owner_started = Instant::now();
            let grid = terrio::ops::rasterize::Grid {
                geo_transform: [
                    terrain.gt[0] + col as f64 * terrain.gt[1],
                    terrain.gt[1],
                    0.,
                    terrain.gt[3] + row as f64 * terrain.gt[5],
                    0.,
                    terrain.gt[5],
                ],
                cols: width,
                rows: height,
                crs: Default::default(),
            };
            // The AOI mask is kept for storage-area pixels, which it clips the same way.
            let mut aoi_mask = None;
            let owner = if let Some(name) = &req.geometry_file {
                let cells =
                    crate::ownership::load(&model::resolve(base, name), req.cell_count, false)?;
                let mut labels = pool.install(|| crate::ownership::burn(cells, grid.clone()))?;
                if let Some(mask) = &req.aoi_file {
                    let mask = pool.install(|| {
                        crate::aoi::mask(&model::resolve(base, mask), terrain.gt, req.window)
                    })?;
                    pool.install(|| {
                        labels
                            .par_iter_mut()
                            .zip(mask.par_iter())
                            .for_each(|(v, m)| {
                                if *m == 0 {
                                    *v = 0
                                }
                            })
                    });
                    if storage {
                        aoi_mask = Some(mask);
                    }
                }
                labels
            } else {
                let raw = read_bytes(&owner_path, bytes(count, 4)?)?;
                raw.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|v| u32::from_le_bytes(*v))
                    .collect::<Vec<_>>()
            };
            if owner.iter().any(|v| *v as usize > req.cell_count) {
                return Err(MapError::Invalid("owner index exceeds cell table".into()));
            }
            report["ownership_prepare_seconds"] = owner_started.elapsed().as_secs_f64().into();
            report["ownership_backend"] = if req.geometry_file.is_some() {
                "terrio"
            } else {
                "supplied"
            }
            .into();
            let terrain_started = Instant::now();
            let mut ground = vec![f32::NAN; count];
            let (bw, bh) = terrain.block;
            let mut stripes = Vec::new();
            let mut remaining = ground.as_mut_slice();
            let mut offset = 0;
            while offset < height {
                let rows = (bh - (row + offset) % bh).min(height - offset);
                let (dest, rest) = remaining.split_at_mut(rows * width);
                remaining = rest;
                stripes.push((row + offset, dest));
                offset += rows;
            }
            let read_stripe = |(first, dest): (usize, &mut [f32])| -> Result<(), MapError> {
                let last = first + dest.len() / width;
                for by in first / bh..=(last - 1) / bh {
                    for bx in col / bw..=(col + width - 1) / bw {
                        let block = terrain.get_block(bx, by)?;
                        let win = terrain.block_window(bx, by);
                        for r in first.max(win.y)..last.min(win.y + win.height) {
                            for c in col.max(win.x)..(col + width).min(win.x + win.width) {
                                let v = block[(r - win.y) * win.width + c - win.x];
                                if let Some(value) = terrain.classify(v) {
                                    if !value.is_finite() {
                                        return Err(MapError::Terrain(
                                            "unmasked infinite terrain".into(),
                                        ));
                                    }
                                    dest[(r - first) * width + c - col] = value as f32;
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
            report["terrain_prepare_seconds"] = terrain_started.elapsed().as_secs_f64().into();
            let storage_pixels = req
                .storage_areas_file
                .as_ref()
                .map(|file| -> Result<_, MapError> {
                    let tick = Instant::now();
                    let mut pixels = crate::storage_area::prepare(
                        &model::resolve(base, file),
                        req.storage_area_count,
                        &grid,
                        &owner,
                        aoi_mask.as_deref(),
                        &pool,
                    )?;
                    for (g, &p) in pixels.ground.iter_mut().zip(&pixels.pixels) {
                        *g = ground[p];
                    }
                    report["storage_areas"] = json!({
                        "method": crate::storage_area::method_record(),
                        "count": req.storage_area_count,
                        "pixels": pixels.pixels.len(),
                        "prepare_seconds": tick.elapsed().as_secs_f64(),
                    });
                    Ok(pixels)
                })
                .transpose()?;
            drop(aoi_mask);
            if let Some(scope) = &req.terrain_scope {
                let scope_tick = Instant::now();
                let scoped = crate::terrain_scope::check_with_validity(
                    scope,
                    base,
                    &terrain,
                    req.window,
                    &owner,
                    storage_pixels.as_ref().map_or(&[], |s| &s.pixels),
                    |p| ground[p].is_finite(),
                )?;
                report["terrain_scope_seconds"] = scope_tick.elapsed().as_secs_f64().into();
                report["terrain_scope"] = scoped.record;
                // Horizontal requests carry no cell minimum, so a foreign pixel's
                // visibility cannot be bounded without its terrain: refuse.
                if !scoped.foreign.is_empty() {
                    return Err(MapError::Unsupported(format!(
                        "{} mapped pixels need terrain outside the top-priority source's interior; lower-priority sources and stitches are not qualified",
                        scoped.foreign.len()
                    )));
                }
            }
            #[cfg(feature = "gpu")]
            let mut gpu_session = if gpu_admitted && consumer.is_none() {
                Some(crate::gpu::HorizontalSession::new(
                    req.accelerator,
                    gpu_budget,
                    &owner,
                    &ground,
                    req.cell_count,
                    req.min_depth as f32,
                )?)
            } else {
                None
            };
            for (position, p) in req.profiles.iter().enumerate() {
                let tick = Instant::now();
                let dir = out.join(&p.id);
                let storage_values = |p: &Profile| -> Result<Option<Vec<f32>>, MapError> {
                    match (&storage_pixels, &p.storage_area_values_file) {
                        (Some(s), Some(file)) => Ok(Some(crate::storage_area::values(
                            &model::resolve(base, file),
                            s.count,
                        )?)),
                        (None, None) => Ok(None),
                        _ => Err(MapError::Invalid(
                            "storage-area profile values missing".into(),
                        )),
                    }
                };
                if let Some(consume) = consumer.as_mut() {
                    if position == 0 {
                        pool.install(|| consume.prepare(&owner, &ground, storage_pixels.as_ref()))?;
                    }
                    let values =
                        read_values(&model::resolve(base, &p.values_file), req.cell_count)?;
                    let pools = storage_values(p)?;
                    pool.install(|| consume.profile(position, &values, pools.as_deref()))?;
                    report["profiles"].as_array_mut().unwrap().push(
                        json!({"id":p.id,"status":"complete","seconds":tick.elapsed().as_secs_f64()}),
                    );
                    continue;
                }
                fs::create_dir(&dir)?;
                let result = (|| -> Result<(), MapError> {
                    let values =
                        read_values(&model::resolve(base, &p.values_file), req.cell_count)?;
                    let mut depth = vec![f32::NAN; count];
                    let mut wse = vec![f32::NAN; count];
                    #[cfg(feature = "gpu")]
                    let ran_gpu = if let Some(gpu) = gpu_session.as_mut() {
                        gpu.evaluate(&values, &mut depth, &mut wse)?;
                        true
                    } else {
                        false
                    };
                    #[cfg(not(feature = "gpu"))]
                    let ran_gpu = false;
                    if !ran_gpu {
                        pool.install(|| {
                            evaluate(
                                &owner,
                                &ground,
                                &values,
                                req.min_depth as f32,
                                &mut depth,
                                &mut wse,
                            )
                        })?;
                    }
                    if let (Some(storage), Some(pools)) = (&storage_pixels, storage_values(p)?) {
                        crate::storage_area::apply(
                            storage,
                            &pools,
                            req.min_depth as f32,
                            &mut depth,
                            &mut wse,
                        )?;
                    }
                    if req.stream_outputs {
                        let stdout = std::io::stdout();
                        let mut stream = BufWriter::with_capacity(65536, stdout.lock());
                        writeln!(
                            stream,
                            "{}",
                            json!({"id":p.id,"status":"complete","pixels":count})
                        )?;
                        write_f32(&mut stream, &depth)?;
                        write_f32(&mut stream, &wse)?;
                        stream.flush()?;
                    } else {
                        write_values(&dir.join("depth.bin"), &depth)?;
                        write_values(&dir.join("wse.bin"), &wse)?;
                    }
                    Ok(())
                })();
                let unit = match result {
                    Ok(()) => {
                        json!({"id":p.id,"status":"complete","seconds":tick.elapsed().as_secs_f64()})
                    }
                    Err(e) => {
                        for name in [
                            "depth.bin",
                            "wse.bin",
                            "depth.bin.partial",
                            "wse.bin.partial",
                        ] {
                            let _ = fs::remove_file(dir.join(name));
                        }
                        json!({"id":p.id,"status":"failed","error":e.to_string()})
                    }
                };
                if req.stream_outputs && unit["status"] == "failed" {
                    let stdout = std::io::stdout();
                    let mut stream = stdout.lock();
                    writeln!(stream, "{}", unit)?;
                    stream.flush()?;
                }
                sink::write_json(&dir.join("unit.json"), &unit)?;
                report["profiles"].as_array_mut().unwrap().push(unit);
                sink::write_json(&out.join("report.json"), &report)?;
            }
            if let Some(consume) = consumer.as_mut() {
                pool.install(|| consume.finish_profiles())?;
            } else if !req.accelerator.is_cpu_only() {
                #[cfg(feature = "gpu")]
                let telemetry = gpu_session.map(|g| g.telemetry()).unwrap_or_else(|| {
                    crate::gpu::GpuTelemetry::cpu(req.accelerator, gpu_fallback.clone())
                });
                #[cfg(not(feature = "gpu"))]
                let telemetry =
                    crate::gpu::GpuTelemetry::cpu(req.accelerator, gpu_fallback.clone());
                report["gpu_telemetry"] = json!(telemetry);
            }
            Ok(())
        },
    ));
    match execution {
        Ok(Ok(())) => {
            report["status"] = if report["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["status"] == "complete")
            {
                "complete".into()
            } else {
                "failed".into()
            };
        }
        other => {
            let message = match other {
                Ok(Err(e)) => e.to_string(),
                _ => "horizontal internal panic".into(),
            };
            report["status"] = "aborted".into();
            report["error"] = message.into();
            // Mark all earlier outputs invalid after a session failure.
            for p in &req.profiles {
                let dir = out.join(&p.id);
                if dir.is_dir() {
                    for name in [
                        "depth.bin",
                        "wse.bin",
                        "depth.bin.partial",
                        "wse.bin.partial",
                    ] {
                        let _ = fs::remove_file(dir.join(name));
                    }
                    sink::write_json(
                        &dir.join("unit.json"),
                        &json!({"id":p.id,"status":"failed","error":"session aborted"}),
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
    sink::write_json(&out.join("report.json"), &report)?;
    Ok(report)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_float32_threshold_and_dry() {
        let mut d = vec![f32::NAN; 5];
        let mut w = d.clone();
        evaluate(
            &[1, 2, 0, 1, 3],
            &[100., 100., 100., f32::NAN, 100.],
            &[100.5, 101., f32::NAN],
            0.5,
            &mut d,
            &mut w,
        )
        .unwrap();
        assert!(d[0].is_nan() && d[2].is_nan() && d[3].is_nan() && d[4].is_nan());
        assert_eq!(d[1], 1.);
        assert_eq!(w[1], 101.);
    }

    #[test]
    fn native_plot_order_masks_and_retains_binary32_boundary_pixels() {
        let ground = [1000.0, 1000.0, 100000.0, 10.0];
        let values = [
            f32::from_bits(0x447a000f),
            f32::from_bits(0x447a0010),
            100000.0,
            10.0005,
        ];
        let mut depth = [f32::NAN; 4];
        let mut wse = depth;
        evaluate(&[1, 2, 3, 4], &ground, &values, 0.0, &mut depth, &mut wse).unwrap();
        assert!(depth[0].is_nan() && wse[0].is_nan());
        assert_eq!(depth[1].to_bits(), (values[1] - ground[1]).to_bits());
        assert!(depth[1] < 0.001); // A post-subtraction cutoff would be wrong.
        assert_eq!(wse[1].to_bits(), values[1].to_bits());
        assert_eq!(depth[2], 0.0); // Native addition rounds to the terrain.
        assert!(depth[3].is_nan());
    }
}
