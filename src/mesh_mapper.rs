//! Resident in-memory sloping mapper: the in-process bridge for callers
//! that already hold cell water-surface values in memory (for example a
//! solver linking this crate, or campaign matrices read as arrays).
//!
//! A [`MeshMapper`] owns one [`PreparedSession`](crate::sloping_session::PreparedSession)
//! plus the sloping request that stages its terrain, mesh geometry,
//! ownership and window. The first mapping call prepares that state once;
//! every later call reuses it (see
//! [`preparation_counts`](MeshMapper::preparation_counts)). Profile values
//! are borrowed `&[f32]` slices — one per mesh, in mesh order, exactly the
//! staged `<f4` files' contents and order — and rendered frames are
//! returned in memory. No per-storm files are written or read, and the
//! rendered bits are the file-staged sloping run's bits: both go through
//! the same session render, admission and budgets.
//!
//! Scope is the plain Depth/WSE products, like the bounded-corners
//! qualification: velocity, derived products, shear stress, storage areas,
//! the stored tile grid, GPU backends and file/stream delivery are refused
//! at [`prepare`](MeshMapper::prepare). GeoTIFF delivery is the
//! final-format writer ([`crate::final_tiff`]), to a file or to bytes.
use crate::sloping_session::{self, PreparedSession, Profile, Request};
use crate::{MapError, final_tiff};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One storm's rendered Depth and WSE rasters over the request window,
/// row-major, NaN nodata — the in-memory form of `depth.bin`/`wse.bin`.
#[derive(Debug, Clone)]
pub struct MappedRasters {
    pub depth: Vec<f32>,
    pub wse: Vec<f32>,
    pub width: usize,
    pub height: usize,
    /// Window geo-transform (the request terrain transform offset to the
    /// window), as final delivery frames it.
    pub geo_transform: [f64; 6],
}

/// Per-pixel exceedance over a storm batch, accumulated without retaining
/// the batch: how many storms put finite depth strictly over a threshold,
/// that count as a fraction, and the pixelwise finite maxima.
#[derive(Debug, Clone)]
pub struct Exceedance {
    pub count: Vec<u32>,
    pub probability: Vec<f32>,
    pub max_depth: Vec<f32>,
    pub max_wse: Vec<f32>,
    pub width: usize,
    pub height: usize,
    pub geo_transform: [f64; 6],
    pub storms: usize,
}

/// Which raster of a mapped pair to encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    Depth,
    Wse,
}

/// Resident sloping mapper over one staged terrain/geometry/window.
///
/// The staged geometry, terrain tiles, ownership, ground, pixel weights
/// and thread pool live in the owned session and are prepared on the first
/// mapping call, then reused. Dropping the mapper releases all of it.
pub struct MeshMapper {
    session: PreparedSession,
    template: Request,
    base: PathBuf,
    scratch: PathBuf,
    crs: crate::crs::OutputCrs,
    pool: rayon::ThreadPool,
    cell_counts: Option<Vec<usize>>,
    last_report: Option<Value>,
}

impl std::fmt::Debug for MeshMapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeshMapper")
            .field("window", &self.template.window)
            .field("cell_counts", &self.cell_counts)
            .field("preparation_counts", &self.session.preparation_counts())
            .finish_non_exhaustive()
    }
}

impl Drop for MeshMapper {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}

fn unsupported(reason: &str) -> MapError {
    MapError::Unsupported(format!("resident mesh mapper: {reason}"))
}

impl MeshMapper {
    /// Prepare a mapper from a sloping request and its staging directory.
    /// The request's `profiles` are replaced on every call and their
    /// `values_files` are never read. Terrain and geometry load lazily on
    /// the first mapping call, through the same admission as a file run.
    pub fn prepare(request: Request, base: &Path) -> Result<Self, MapError> {
        if request.schema != sloping_session::SCHEMA {
            return Err(unsupported(
                "the stored tile grid request is delivered as files",
            ));
        }
        if request.velocity_normals_files.is_some() {
            return Err(unsupported("velocity reads staged files"));
        }
        if !request.derived_products.is_empty() {
            return Err(unsupported("derived products read staged files"));
        }
        if request.shear_stress.is_some() {
            return Err(unsupported("shear stress reads staged files"));
        }
        if request.storage_areas_file.is_some() || request.storage_area_count != 0 {
            return Err(unsupported("storage areas read staged files"));
        }
        if request.reduce_max {
            return Err(unsupported("reduce_max is a file delivery"));
        }
        if request.geotiff_outputs || request.stream_outputs {
            return Err(unsupported(
                "stream/native GeoTIFF outputs are file deliveries; use geotiff_bytes/write_geotiff",
            ));
        }
        if request.export_physical_ownership {
            return Err(unsupported("physical ownership export is a file delivery"));
        }
        if !matches!(request.accelerator, crate::gpu::Accelerator::Cpu) {
            return Err(unsupported("GPU backends read staged files"));
        }
        if request
            .profiles
            .iter()
            .any(|p| p.face_velocity_files.is_some() || p.storage_area_values_file.is_some())
        {
            return Err(unsupported("profile side files are not read in memory"));
        }
        // The range every mapping call accepts, checked before threads start.
        if !(1..=64).contains(&request.threads) {
            return Err(MapError::Invalid(format!(
                "resident mesh mapper: threads must be 1 to 64, not {}",
                request.threads
            )));
        }
        let crs = crate::crs::OutputCrs::resolve(request.epsg, request.crs_geokeys.as_ref())?;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(request.threads)
            .build()
            .map_err(|e| MapError::Internal(format!("resident mapper pool: {e}")))?;
        let scratch = std::env::temp_dir().join(format!(
            "fast-map-mesh-mapper-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| MapError::Internal(format!("system clock: {e}")))?
                .as_nanos()
        ));
        std::fs::create_dir_all(&scratch)?;
        Ok(Self {
            session: PreparedSession::default(),
            template: request,
            base: base.to_path_buf(),
            scratch,
            crs,
            pool,
            cell_counts: None,
            last_report: None,
        })
    }

    /// The request window `[col, row, width, height]`.
    pub fn window(&self) -> [usize; 4] {
        self.template.window
    }

    /// Window geo-transform: the request terrain transform offset to the
    /// window origin.
    pub fn geo_transform(&self) -> [f64; 6] {
        let gt = self.template.terrain_transform;
        let [col, row, _, _] = self.template.window;
        [
            gt[0] + col as f64 * gt[1],
            gt[1],
            0.0,
            gt[3] + row as f64 * gt[5],
            0.0,
            gt[5],
        ]
    }

    /// Per-mesh cell counts the value slices must match, once geometry has
    /// loaded (after the first mapping call). For staged requests these
    /// are the staged (compact) counts, in staged order.
    pub fn cell_counts(&self) -> Option<&[usize]> {
        self.cell_counts.as_deref()
    }

    /// `(terrain, geometry)` preparation counts of the resident session:
    /// resident reuse keeps both at 1 across calls.
    pub fn preparation_counts(&self) -> (u64, u64) {
        self.session.preparation_counts()
    }

    /// The full session report of the last mapping call, complete or
    /// aborted. `None` if that call was refused before it had a report.
    pub fn last_report(&self) -> Option<&Value> {
        self.last_report.as_ref()
    }

    fn request_for(&self, storms: usize) -> Request {
        let mut req = self.template.clone();
        req.profiles = (0..storms)
            .map(|i| Profile {
                id: format!("storm-{i}"),
                values_files: vec!["in-memory".to_string(); self.template.mesh_files.len()],
                face_velocity_files: None,
                storage_area_values_file: None,
            })
            .collect();
        req
    }

    fn check_shape(&self, storms: &[&[&[f32]]]) -> Result<(), MapError> {
        if storms.is_empty() {
            return Err(MapError::Invalid(
                "resident mesh mapper: no storms supplied".into(),
            ));
        }
        if storms
            .iter()
            .any(|s| s.len() != self.template.mesh_files.len())
        {
            return Err(MapError::Invalid(format!(
                "resident mesh mapper: every storm needs one values slice per mesh ({})",
                self.template.mesh_files.len()
            )));
        }
        if let Some(counts) = &self.cell_counts {
            for storm in storms {
                for (values, &count) in storm.iter().zip(counts) {
                    if values.len() != count {
                        return Err(MapError::Invalid("sloping profile length mismatch".into()));
                    }
                }
            }
        }
        Ok(())
    }

    /// Bytes of `layers` 4-byte rasters over the window.
    fn raster_bytes(&self, layers: usize) -> Result<u64, MapError> {
        let [_, _, width, height] = self.template.window;
        [width, height, layers]
            .iter()
            .try_fold(4_u64, |n, &v| n.checked_mul(v as u64))
            .ok_or_else(|| MapError::Budget("resident output size overflow".into()))
    }

    /// `max_working_bytes` less `held` bytes that stay allocated beside the work.
    fn budget_beside(&self, held: u64, what: &str) -> Result<u64, MapError> {
        let budget = self.template.max_working_bytes;
        budget.checked_sub(held).ok_or_else(|| {
            MapError::Budget(format!(
                "resident mesh mapper: {what} need {held} bytes of the {budget}-byte budget"
            ))
        })
    }

    /// Map `storms` while `retained` bytes of output stay allocated.
    fn run(
        &mut self,
        storms: &[&[&[f32]]],
        retained: u64,
        consumer: &mut sloping_session::FrameSink<'_>,
    ) -> Result<(), MapError> {
        self.last_report = None;
        self.check_shape(storms)?;
        let mut req = self.request_for(storms.len());
        req.max_working_bytes = self.budget_beside(retained, "the outputs")?;
        let report = sloping_session::run_resident(
            &req,
            &self.base,
            &self.scratch.join("run"),
            &mut self.session,
            storms,
            consumer,
        )?;
        let outcome = if report["status"] == "complete" {
            self.cell_counts = self.session.geometry_cell_counts();
            Ok(())
        } else {
            Err(MapError::Invalid(format!(
                "resident mesh mapper: incomplete mapped batch: {}",
                report["error"]
            )))
        };
        self.last_report = Some(report);
        outcome
    }

    /// Map one storm's per-mesh cell WSE slices to Depth/WSE rasters.
    /// Slices are borrowed: no copy is made before the render kernel.
    pub fn map_wse(&mut self, values: &[&[f32]]) -> Result<MappedRasters, MapError> {
        Ok(self
            .map_wse_batch(&[values])?
            .into_iter()
            .next()
            .expect("one storm in, one raster pair out"))
    }

    /// Map a storm batch (`[storm][mesh][cell]`) in one resident run, in
    /// input order. This is the campaign shape: geometry, terrain and
    /// window weights are prepared once for the whole batch (and reused
    /// across batches), instead of once per storm file. Every raster of the
    /// batch is held until it returns, so all of them count towards
    /// `max_working_bytes`; split a batch that is refused.
    pub fn map_wse_batch(&mut self, storms: &[&[&[f32]]]) -> Result<Vec<MappedRasters>, MapError> {
        let [_, _, width, height] = self.template.window;
        let geo_transform = self.geo_transform();
        let retained = self.raster_bytes(storms.len().saturating_mul(2))?;
        let mut out: Vec<MappedRasters> = Vec::with_capacity(storms.len());
        self.run(storms, retained, &mut |_, depth, wse, _| {
            out.push(MappedRasters {
                depth,
                wse,
                width,
                height,
                geo_transform,
            });
            Ok(())
        })?;
        if out.len() != storms.len() {
            return Err(MapError::Internal(
                "resident mesh mapper: frame count mismatch".into(),
            ));
        }
        Ok(out)
    }

    /// Exceedance over a storm batch without retaining its rasters:
    /// per pixel, the number of storms with finite depth strictly greater
    /// than `depth_threshold`, that count over `storms.len()`, and the
    /// finite maxima of depth and WSE (NaN where never finite).
    pub fn exceedance(
        &mut self,
        storms: &[&[&[f32]]],
        depth_threshold: f32,
    ) -> Result<Exceedance, MapError> {
        if !depth_threshold.is_finite() {
            return Err(MapError::Invalid(
                "resident mesh mapper: depth threshold must be finite".into(),
            ));
        }
        let [_, _, width, height] = self.template.window;
        let geo_transform = self.geo_transform();
        let mut count: Vec<u32> = Vec::new();
        let mut max_depth: Vec<f32> = Vec::new();
        let mut max_wse: Vec<f32> = Vec::new();
        // Count, probability and the two maxima.
        let retained = self.raster_bytes(4)?;
        self.run(storms, retained, &mut |_, depth, wse, _| {
            if count.is_empty() {
                count = vec![0; depth.len()];
                max_depth = vec![f32::NAN; depth.len()];
                max_wse = vec![f32::NAN; wse.len()];
            }
            for i in 0..depth.len() {
                let d = depth[i];
                if d.is_finite() {
                    if d > depth_threshold {
                        count[i] += 1;
                    }
                    if max_depth[i].is_nan() || d > max_depth[i] {
                        max_depth[i] = d;
                    }
                }
                let w = wse[i];
                if w.is_finite() && (max_wse[i].is_nan() || w > max_wse[i]) {
                    max_wse[i] = w;
                }
            }
            Ok(())
        })?;
        let n = storms.len() as f32;
        let probability = count.iter().map(|&c| c as f32 / n).collect();
        Ok(Exceedance {
            count,
            probability,
            max_depth,
            max_wse,
            width,
            height,
            geo_transform,
            storms: storms.len(),
        })
    }

    /// What is left of `max_working_bytes` for encoded bytes while one raster
    /// pair, the writer's scratch and the resident session are held.
    fn encoding_budget(&self, layout: &final_tiff::Layout) -> Result<u64, MapError> {
        let held = layout
            .planned_bytes(self.template.threads)
            .and_then(|n| n.checked_add(self.raster_bytes(2).ok()?))
            .and_then(|n| n.checked_add(self.session.resident_bytes()))
            .ok_or_else(|| MapError::Budget("GeoTIFF plan overflow".into()))?;
        self.budget_beside(held, "the rasters, GeoTIFF writer and session")
    }

    /// Map one storm and encode one product as final-format GeoTIFF
    /// bytes in memory (the file writer's exact bytes). The writer is
    /// admitted against `max_working_bytes` before mapping, and the encoded
    /// file may not outgrow what is left of it.
    pub fn geotiff_bytes(
        &mut self,
        values: &[&[f32]],
        product: Product,
        format: &crate::native_output::FinalFormat,
    ) -> Result<(final_tiff::Summary, Vec<u8>), MapError> {
        let [_, _, width, height] = self.template.window;
        let layout = final_tiff::Layout::new(format, width, height, self.geo_transform())?;
        self.encoding_budget(&layout)?;
        let mapped = self.map_wse(values)?;
        // The first call loads the session, which now also counts.
        let max_encoded_bytes = self.encoding_budget(&layout)?;
        let raster = match product {
            Product::Depth => &mapped.depth,
            Product::Wse => &mapped.wse,
        };
        final_tiff::write_crs_to_bytes(raster, &layout, &self.crs, &self.pool, max_encoded_bytes)
    }

    /// Write one already-mapped product as a final-format GeoTIFF file. The
    /// writer is admitted against `max_working_bytes` before the file is
    /// created.
    pub fn write_geotiff(
        &self,
        rasters: &MappedRasters,
        product: Product,
        format: &crate::native_output::FinalFormat,
        path: &Path,
    ) -> Result<final_tiff::Summary, MapError> {
        let layout =
            final_tiff::Layout::new(format, rasters.width, rasters.height, rasters.geo_transform)?;
        self.encoding_budget(&layout)?;
        let raster = match product {
            Product::Depth => &rasters.depth,
            Product::Wse => &rasters.wse,
        };
        final_tiff::write_crs(path, raster, &layout, &self.crs, &self.pool)
    }
}
