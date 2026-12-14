//! Whole-simulation stored-map products: arrival time, duration and percent time
//! inundated (`native-whole-simulation-horizontal/1`; duration end rule
//! `rasmapper-backward-window-recession/1`, advertised as `duration_rule`).
//!
//! Every stored output time is rendered by the unchanged horizontal method
//! (cell-constant WSE, native float32 visibility) and accumulated per pixel in bounded memory: first wet time, last wet
//! time, wet count and the number of separate wet periods.
//!
//! A pixel is wet at an output time when its rendered depth is strictly greater
//! than `threshold` **and** its 2D cell passes RAS Mapper's thresholded cell gate
//! `wse > cell_minimum + threshold` (float32). Physical 2D cells, plus optional
//! storage-area level pools (`storage-area-level-pool/1`) when the horizontal
//! request supplies them: a pool pixel is wet when its rendered depth is
//! strictly greater than `threshold`; a level pool has no cell gate. With times `t` as float32 hours and `n` output times:
//!
//! - percent = float32(100 * wet_count / n);
//! - arrival = t[first wet];
//! - duration = t[recession] - t[first wet] in float32, where `recession` is
//!   RAS Mapper's backward window search (see [`recession`]): the cell's
//!   water-surface series is split into monotone windows at its local extrema
//!   (the PostProcessing `Increasing Regions` rule), and the window holding the
//!   last wet time `L` decides: `L` itself when it is a window end, the step
//!   before a falling window's end, or that window's start; otherwise `L + 1`
//!   (the first dry time), as the native bisection finds it;
//! - NoData (NaN) where the pixel is never wet (duration also where the native
//!   search writes no recession).
//!
//! Qualified against native HEC-RAS 7.0.1 (threshold 0.5 ft) on Davis p02 and
//! BaldEagleCrkMulti2D bridges p05: every valid pixel, arrival, percent and
//! duration value bit for bit, including initially wet, multi-period and
//! threshold-equal samples; RAS Mapper's horizontal and sloping products are
//! identical. Irregular intervals are delivered only with `allow_unqualified`.
use crate::{MapError, horizontal, sink};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, path::Path, time::Instant};

pub const SCHEMA: &str = "ras-commander-whole-simulation-request/1";
pub const METHOD_ID: &str = "native-whole-simulation-horizontal/1";
/// Duration end rule advertised for capability detection.
pub const DURATION_RULE: &str = "rasmapper-backward-window-recession/1";
pub const PRODUCTS: [&str; 3] = ["arrival_time", "duration", "percent_inundated"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    /// Horizontal request whose profiles are the stored output times, in order.
    pub horizontal: horizontal::Request,
    /// Output time of each profile in hours, strictly increasing.
    pub times_hours: Vec<f64>,
    /// Wet when the rendered depth is strictly greater than this (model units).
    pub threshold: f32,
    /// Little-endian float32 cell minimum elevations, in the horizontal
    /// request's cell order (the native thresholded cell gate).
    pub cell_minimum_file: String,
    #[serde(default = "all_products")]
    pub products: Vec<String>,
    /// Deliver products even when unqualified cases are present (still reported).
    #[serde(default)]
    pub allow_unqualified: bool,
    /// Optional execution backend (`"cpu"` default, `"auto"`, `"gpu"`, `"gpu_strict"`).
    #[serde(default)]
    pub accelerator: crate::gpu::Accelerator,
    /// Optional explicit GPU memory ceiling in bytes (also bounded by `max_working_bytes` on UMA).
    #[serde(default)]
    pub gpu_budget_bytes: Option<u64>,
}

/// Default: arrival time and percent inundated. Duration is requested
/// explicitly because it keeps a per-cell extrema table.
fn all_products() -> Vec<String> {
    vec!["arrival_time".into(), "percent_inundated".into()]
}

pub fn method_record() -> Value {
    json!({
        "method_id": METHOD_ID,
        "render": "horizontal-cell-constant/2 per stored output time; physical 2D cells and optional storage-area level pools",
        "storage_area_surfaces": crate::storage_area::METHOD_ID,
        "storage_area_products": ["arrival_time", "duration", "percent_inundated"],
        "storage_area_duration": "the cells' recession rule over the storage area's level-pool series (the area's water surface per output time), without the cell gate",
        "storage_area_requires_2d": true,
        "storage_area_wet": "rendered pool depth > threshold (float32, strict); no cell gate",
        "wet": "rendered depth valid and depth > threshold (float32, strict)",
        "percent_inundated": "float32(100 * wet_count / n_times)",
        "arrival_time": "first wet stored output time (hours)",
        "duration": "recession - arrival (hours), float32",
        "duration_rule": DURATION_RULE,
        "nodata": "never wet, including unmapped pixels",
        "memory": "32 bytes per mapped pixel plus 12 bytes per window pixel for products; output times are evaluated sequentially, pixels in parallel",
        "cell_gate": "wse > cell_minimum + threshold (float32)",
        "recession": "RAS Mapper backward window search over the cell's local-extrema windows (Increasing Regions rule: v[k] >= v[k-1] rises): the last wet time L when it is a window end, the step before a falling window's end or that window's start, otherwise L + 1 as the native round-half-even bisection finds it; duration NoData when the search writes nothing",
        "time_arithmetic": "float32 hours",
        "qualified": "native HEC-RAS 7.0.1 horizontal and sloping stored maps, Davis p02 (217 times) and BaldEagleCrkMulti2D bridges p05 (433 times), threshold 0.5 ft; arrival_time, duration and percent_inundated",
        "unqualified_refused": ["irregular_intervals"],
        "reported": ["initially_wet_pixels", "multiple_period_pixels", "threshold_equal_samples"],
        "duration_memory": "per cell and per storage area: its local extrema (8 bytes each), admitted against max_working_bytes as they are found",
        "not_implemented": "sloping rendering; recession product; subinterval interpolation; storage-only models"
    })
}

/// Structure-of-arrays per-mapped-pixel accumulators (16 bytes/pixel, SIMD-aligned).
/// `state` packs `wet: bool` in bit 0 and `periods: u8` (saturating at 255) in bits 1..9.
#[derive(Default)]
struct SoaAcc {
    first: Vec<u32>,
    last: Vec<u32>,
    count: Vec<u32>,
    state: Vec<u32>,
}

impl SoaAcc {
    fn new(len: usize) -> Self {
        Self {
            first: vec![NEVER; len],
            last: vec![NEVER; len],
            count: vec![0; len],
            state: vec![0; len],
        }
    }
}

const NEVER: u32 = u32::MAX;

/// Products and unqualified-case statistics from the accumulated pixels.
struct Accumulated {
    arrival: Vec<f32>,
    duration: Vec<f32>,
    percent: Vec<f32>,
    wet_pixels: u64,
    initially_wet: u64,
    multiple_periods: u64,
}

/// Local extrema of one cell's water-surface series, as RAS Mapper's
/// PostProcessor stores them (`Increasing Regions`): time 0, every turning
/// point (`v[k] >= v[k-1]` counts as rising) and the final time, with values.
#[derive(Clone, Default)]
struct Extrema {
    points: Vec<(u32, f32)>,
    previous: f32,
    rising: bool,
}

impl Extrema {
    /// Adds output time `k` (sequential from 0); returns the bytes added.
    fn push(&mut self, k: u32, value: f32) -> usize {
        let before = self.points.capacity();
        match k {
            0 => self.points.push((0, value)),
            1 => self.rising = value >= self.previous,
            _ => {
                let rising = value >= self.previous;
                if rising != self.rising {
                    self.points.push((k - 1, self.previous));
                    self.rising = rising;
                }
            }
        }
        self.previous = value;
        (self.points.capacity() - before) * std::mem::size_of::<(u32, f32)>()
    }
    /// Appends the closing end; returns the bytes its growth used beyond the
    /// per-series floor (two ends, 16 bytes), which the plan reserves outside
    /// `extrema_budget`. `profile` charges every earlier growth.
    fn close(&mut self, last: u32) -> u64 {
        let before = self.points.capacity();
        self.points.reserve_exact(1);
        self.points.push((last, self.previous));
        let grown = (self.points.capacity() - before) * std::mem::size_of::<(u32, f32)>();
        (grown as u64).saturating_sub(16)
    }
}

/// RAS Mapper's recession index for one pixel (`ParseWindowBackward`, start
/// index 0): windows between consecutive extrema are visited from the last.
/// `wet_at` is the exact pixel predicate for a stored extremum value. Inside
/// the window that holds the last wet time `last` the cell water surface
/// falls strictly, so the pixel is wet exactly up to `last` there; no other
/// window's interior is ever queried (checked).
fn recession(
    points: &[(u32, f32)],
    last: u32,
    ground: f32,
    threshold: f32,
    wet_at: impl Fn(f32) -> bool,
) -> Result<Option<u32>, MapError> {
    for pair in points.windows(2).rev() {
        let [(s, vs), (e, ve)] = [pair[0], pair[1]];
        let wet = |t: u32| -> Result<bool, MapError> {
            if t == e {
                Ok(wet_at(ve))
            } else if t == s {
                Ok(wet_at(vs))
            } else if s <= last && last < e {
                Ok(t <= last)
            } else {
                Err(MapError::Internal(
                    "recession search left the last wet window".into(),
                ))
            }
        };
        if wet(e)? {
            return Ok(Some(e));
        }
        // Rising window (`ve >= vs`): only its end is examined.
        if ve >= vs {
            continue;
        }
        // Falling window: its maximum is the start value.
        // Native `!(MaxValue < elevation + threshold)`: NaN does not skip.
        let below = vs < ground + threshold;
        if !below && wet(s)? {
            if e > s && wet(e - 1)? {
                return Ok(Some(e - 1));
            }
            let (mut lo, mut hi) = (s, e);
            loop {
                let middle = ((f64::from(lo) + f64::from(hi)) / 2.0).round_ties_even() as u32;
                if middle == lo || middle == hi {
                    break;
                }
                let (here, next) = (wet(middle)?, wet(middle + 1)?);
                if here && !next {
                    return Ok(Some(middle + 1));
                }
                if here {
                    lo = middle;
                } else {
                    hi = middle;
                }
            }
        }
    }
    Ok(None)
}

/// Per mapped pixel: cell (or storage area) and ground, for the duration
/// recession search.
struct Recession<'a> {
    extrema: &'a [Extrema],
    source: &'a [u32],
    ground: &'a [f32],
    gate: &'a [f32],
    threshold: f32,
    /// Per storage area: its water-surface extrema; pixels at or after
    /// `storage_start` are level-pool pixels whose source is the area.
    storage_extrema: &'a [Extrema],
    storage_start: usize,
}

/// Scatters compact accumulators (window pixel `index[k]`) to window products.
fn finish(
    acc: &SoaAcc,
    index: &[usize],
    window: usize,
    times: &[f64],
    duration: Option<&Recession<'_>>,
) -> Result<Accumulated, MapError> {
    let n = times.len() as f64;
    let mut out = Accumulated {
        arrival: vec![f32::NAN; window],
        duration: vec![f32::NAN; window],
        percent: vec![f32::NAN; window],
        wet_pixels: 0,
        initially_wet: 0,
        multiple_periods: 0,
    };
    for (k, &i) in index.iter().enumerate() {
        let count = acc.count[k];
        if count == 0 {
            continue;
        }
        let first_idx = acc.first[k];
        let periods = acc.state[k] >> crate::simd::STATE_PERIOD_SHIFT;
        out.wet_pixels += 1;
        out.initially_wet += u64::from(first_idx == 0);
        out.multiple_periods += u64::from(periods > 1);
        let first = times[first_idx as usize] as f32;
        out.arrival[i] = first;
        if let Some(r) = duration {
            let source = r.source[k] as usize;
            let (ground, threshold) = (r.ground[k], r.threshold);
            // A level pool has no cell gate: the pixel is wet exactly when its
            // rendered pool depth exceeds the threshold, as in `profile`.
            let (points, gate) = if k >= r.storage_start {
                (&r.storage_extrema[source].points, f32::NEG_INFINITY)
            } else {
                (&r.extrema[source].points, r.gate[source])
            };
            let wet_at = |value: f32| {
                value > gate
                    && matches!(horizontal::plot(value, ground), Ok(Some(d)) if d > threshold)
            };
            if let Some(end) = recession(points, acc.last[k], ground, threshold, wet_at)? {
                out.duration[i] = times[end as usize] as f32 - first;
            }
        }
        out.percent[i] = (100.0 * f64::from(count) / n) as f32;
    }
    Ok(out)
}

/// Mapped pixels only (2D-owned or storage-area pixels with terrain); every
/// other window pixel is never wet and stays NoData.
#[derive(Default)]
struct Accumulator {
    threshold: f32,
    /// Per 2D cell: minimum + threshold (float32), the native cell gate.
    gate: Vec<f32>,
    index: Vec<usize>,
    /// 2D cell position, or storage-area position for entries at or after `storage_start`.
    source: Vec<u32>,
    ground: Vec<f32>,
    acc: SoaAcc,
    /// First accumulator of a storage-area (level-pool) pixel.
    storage_start: usize,
    equal: u64,
    /// Per 2D cell water-surface extrema, kept only for duration.
    extrema: Option<Vec<Extrema>>,
    /// Per storage area water-surface extrema, kept only for duration.
    storage_extrema: Vec<Extrema>,
    /// Bytes the extrema may still use (duration only).
    extrema_budget: u64,
    accelerator: crate::gpu::Accelerator,
    gpu_budget_requested: Option<u64>,
    max_working_bytes: u64,
    base_cpu_bytes: u64,
    horizontal_cpu_bytes: u64,
    window_pixels: usize,
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    gpu_admitted: bool,
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    gpu_budget: u64,
    gpu_fallback: Option<String>,
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    n_cells: usize,
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    n_storage: usize,
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    n_times: usize,
    gpu_telemetry: Option<crate::gpu::GpuTelemetry>,
    #[cfg(feature = "gpu")]
    gpu_session: Option<crate::gpu::WholeSimSession>,
}

impl horizontal::Consumer for Accumulator {
    fn admit_horizontal_plan(&mut self, horizontal_cpu_bytes: u64) -> Result<(), MapError> {
        self.horizontal_cpu_bytes = horizontal_cpu_bytes;
        if self.accelerator.is_cpu_only() {
            return Ok(());
        }
        // Validate adapter availability, binding limit for per-step tables, and
        // minimum budget before reading terrain; exact mapped-pixel buffer
        // admission runs in `prepare` once `owner` is burned.
        let stride = (self.n_cells + self.n_storage).max(1) as u64;
        let gate_bytes = (self.n_cells.max(1) as u64).saturating_mul(4);
        let one_step_bytes = stride.saturating_mul(4);
        let min_gpu_bytes = gate_bytes
            .saturating_add(
                stride
                    .saturating_mul(self.n_times.min(32) as u64)
                    .saturating_mul(4),
            )
            .saturating_add(65536);
        let (admitted, budget, fallback) = crate::gpu::admit_budget_with_binding(
            self.accelerator,
            self.gpu_budget_requested,
            self.max_working_bytes,
            self.base_cpu_bytes.saturating_add(horizontal_cpu_bytes),
            min_gpu_bytes,
            gate_bytes.max(one_step_bytes),
            self.window_pixels >= 16_384 && self.n_times >= 16,
        )?;
        self.gpu_admitted = admitted;
        self.gpu_budget = budget;
        self.gpu_fallback = fallback;
        Ok(())
    }

    fn prepare(
        &mut self,
        owner: &[u32],
        ground: &[f32],
        storage: Option<&crate::storage_area::StorageAreaPixels>,
    ) -> Result<(), MapError> {
        for (i, (&label, &g)) in owner.iter().zip(ground).enumerate() {
            if label != 0 && g.is_finite() {
                self.index.push(i);
                self.source.push(label - 1);
                self.ground.push(g);
            }
        }
        self.storage_start = self.index.len();
        if let Some(storage) = storage {
            for ((&p, &label), &g) in storage
                .pixels
                .iter()
                .zip(&storage.labels)
                .zip(&storage.ground)
            {
                if g.is_finite() {
                    self.index.push(p);
                    self.source.push(label);
                    self.ground.push(g);
                }
            }
        }
        #[cfg(feature = "gpu")]
        if self.gpu_admitted && !self.index.is_empty() {
            let stride = (self.n_cells + self.n_storage).max(1) as u64;
            let gate_bytes = (self.n_cells.max(1) as u64).saturating_mul(4);
            let one_step_bytes = stride.saturating_mul(4);
            let exact_gpu_bytes = (self.index.len() as u64)
                .saturating_mul(24)
                .saturating_add(gate_bytes)
                .saturating_add(
                    stride
                        .saturating_mul(self.n_times.min(32) as u64)
                        .saturating_mul(4),
                )
                .saturating_add(65536);
            let (admitted, budget, fallback) = crate::gpu::admit_budget_with_binding(
                self.accelerator,
                self.gpu_budget_requested,
                self.max_working_bytes,
                self.base_cpu_bytes
                    .saturating_add(self.horizontal_cpu_bytes),
                exact_gpu_bytes,
                gate_bytes.max(one_step_bytes),
                self.index.len() >= 16_384 && self.n_times >= 16,
            )?;
            self.gpu_admitted = admitted;
            self.gpu_budget = budget;
            self.gpu_fallback = fallback;
            if admitted {
                self.gpu_session = Some(crate::gpu::WholeSimSession::new(
                    self.accelerator,
                    self.gpu_budget,
                    &self.source,
                    &self.ground,
                    &self.gate,
                    self.storage_start,
                    self.n_cells,
                    self.n_storage,
                    self.threshold,
                    self.n_times,
                )?);
                return Ok(());
            }
        }
        self.acc = SoaAcc::new(self.index.len());
        Ok(())
    }

    fn profile(
        &mut self,
        position: usize,
        values: &[f32],
        storage: Option<&[f32]>,
    ) -> Result<(), MapError> {
        let (threshold, gate, start) = (self.threshold, &self.gate, self.storage_start);
        if storage.is_none() && self.index.len() != start {
            return Err(MapError::Internal(
                "storage-area profile values missing".into(),
            ));
        }
        let position_u32 = position as u32;
        if let Some(extrema) = &mut self.extrema {
            if extrema.len() != values.len() {
                return Err(MapError::Internal("extrema cell count".into()));
            }
            let added: usize = extrema
                .par_iter_mut()
                .zip(values.par_iter())
                .map(|(e, &v)| e.push(position_u32, v))
                .sum();
            // Storage areas' level-pool series, by the same rule.
            let added_storage: usize = match storage {
                Some(levels) if !self.storage_extrema.is_empty() => {
                    if levels.len() != self.storage_extrema.len() {
                        return Err(MapError::Internal("extrema storage-area count".into()));
                    }
                    self.storage_extrema
                        .iter_mut()
                        .zip(levels)
                        .map(|(e, &v)| e.push(position_u32, v))
                        .sum()
                }
                _ => 0,
            };
            self.extrema_budget = self
                .extrema_budget
                .checked_sub((added + added_storage) as u64)
                .ok_or_else(|| {
                    MapError::Budget("duration extrema exceed max_working_bytes".into())
                })?;
        }
        #[cfg(feature = "gpu")]
        if let Some(gpu) = self.gpu_session.as_mut() {
            return gpu.push_profile(position, values, storage);
        }
        let position = position_u32;
        const CHUNK: usize = 32768;
        if start > 0 {
            let eq_2d = self.acc.first[..start]
                .par_chunks_mut(CHUNK)
                .zip(self.acc.last[..start].par_chunks_mut(CHUNK))
                .zip(self.acc.count[..start].par_chunks_mut(CHUNK))
                .zip(self.acc.state[..start].par_chunks_mut(CHUNK))
                .zip(self.source[..start].par_chunks(CHUNK))
                .zip(self.ground[..start].par_chunks(CHUNK))
                .map(|(((((f, l), c), s), src), g)| {
                    crate::simd::whole_sim_step_2d_chunk(
                        src, g, values, gate, position, threshold, f, l, c, s,
                    )
                })
                .try_reduce(|| 0_u64, |x, y| Ok(x + y))?;
            self.equal += eq_2d;
        }
        if start < self.index.len() {
            let levels = storage
                .ok_or_else(|| MapError::Internal("storage-area profile values missing".into()))?;
            let eq_sa = self.acc.first[start..]
                .par_chunks_mut(CHUNK)
                .zip(self.acc.last[start..].par_chunks_mut(CHUNK))
                .zip(self.acc.count[start..].par_chunks_mut(CHUNK))
                .zip(self.acc.state[start..].par_chunks_mut(CHUNK))
                .zip(self.source[start..].par_chunks(CHUNK))
                .zip(self.ground[start..].par_chunks(CHUNK))
                .map(|(((((f, l), c), s), src), g)| {
                    crate::simd::whole_sim_step_storage_chunk(
                        src, g, levels, position, threshold, f, l, c, s,
                    )
                })
                .try_reduce(|| 0_u64, |x, y| Ok(x + y))?;
            self.equal += eq_sa;
        }
        Ok(())
    }

    fn finish_profiles(&mut self) -> Result<(), MapError> {
        #[cfg(feature = "gpu")]
        if let Some(gpu) = self.gpu_session.take() {
            let out = gpu.finish()?;
            self.acc = SoaAcc {
                first: out.first,
                last: out.last,
                count: out.count,
                state: out.state,
            };
            self.equal = out.equal;
            self.gpu_telemetry = Some(out.telemetry);
        }
        if !self.accelerator.is_cpu_only() && self.gpu_telemetry.is_none() {
            self.gpu_telemetry = Some(crate::gpu::GpuTelemetry::cpu(
                self.accelerator,
                self.gpu_fallback.clone(),
            ));
        }
        Ok(())
    }
}

fn regular(times: &[f64]) -> bool {
    times.len() < 3 || {
        let step = times[1] - times[0];
        times
            .windows(2)
            .all(|w| ((w[1] - w[0]) - step).abs() <= 1e-6)
    }
}

/// Resident-window whole-simulation output returned to [`crate::plan_bundle`].
pub(crate) struct ResidentResult {
    pub arrival: Vec<f32>,
    pub duration: Vec<f32>,
    pub percent: Vec<f32>,
    pub wet_pixels: u64,
    pub initially_wet: u64,
    pub multiple_periods: u64,
    pub equal_samples: u64,
    pub irregular_intervals: bool,
    pub gpu_telemetry: Option<crate::gpu::GpuTelemetry>,
    pub product_seconds: f64,
}

/// Evaluate whole-simulation products (`arrival_time`, `duration`, `percent_inundated`)
/// directly on already-resident `owner`, `ground`, and optional `storage` without
/// re-opening terrain or re-rasterizing ownership. Preserves `0 ULP` parity with [`run`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_resident<F>(
    owner: &[u32],
    ground: &[f32],
    storage: Option<&crate::storage_area::StorageAreaPixels>,
    cell_minimum: &[f32],
    times_hours: &[f64],
    threshold: f32,
    products: &[String],
    max_working_bytes: u64,
    cpu_planned_bytes: u64,
    accelerator: crate::gpu::Accelerator,
    gpu_budget_bytes: Option<u64>,
    pool: &rayon::ThreadPool,
    mut read_profile: F,
) -> Result<ResidentResult, MapError>
where
    F: FnMut(usize) -> Result<(Vec<f32>, Option<Vec<f32>>), MapError>,
{
    use crate::horizontal::Consumer;

    let n = times_hours.len();
    let count = owner.len();
    if n == 0
        || n >= u32::MAX as usize
        || times_hours.iter().any(|t| !t.is_finite())
        || times_hours.windows(2).any(|w| w[1] <= w[0])
        || !threshold.is_finite()
        || threshold < 0.0
    {
        return Err(MapError::Invalid(
            "whole-simulation times (finite, strictly increasing) or threshold invalid".into(),
        ));
    }
    if cell_minimum.iter().any(|m| !m.is_finite()) {
        return Err(MapError::Invalid(
            "cell minimum elevations must be finite".into(),
        ));
    }
    let duration = products.iter().any(|p| p == "duration");
    let n_cells = cell_minimum.len();
    let n_storage = storage.map_or(0, |s| s.count);
    let own = (count as u64)
        .checked_mul(44)
        .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
    let remaining = max_working_bytes
        .checked_sub(cpu_planned_bytes.saturating_add(own))
        .ok_or_else(|| MapError::Budget("whole-simulation accumulators exceed budget".into()))?;
    let series = (n_cells as u64)
        .checked_add(n_storage as u64)
        .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
    let (reserve, extrema_budget) = if duration {
        let per_cell = std::mem::size_of::<Extrema>() as u64;
        let floor = series
            .checked_mul(per_cell + 16)
            .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
        let worst = series
            .checked_mul(per_cell + 8 * n as u64)
            .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
        let reserve = worst.min(remaining / 2);
        if reserve < floor {
            return Err(MapError::Budget("duration extrema exceed budget".into()));
        }
        (reserve, reserve - floor)
    } else {
        (0, 0)
    };
    let stride = (n_cells + n_storage).max(1) as u64;
    let gate_bytes = (n_cells.max(1) as u64).saturating_mul(4);
    let one_step_bytes = stride.saturating_mul(4);
    let gpu_est_bytes = (count as u64)
        .saturating_mul(24)
        .saturating_add(gate_bytes)
        .saturating_add(stride.saturating_mul(n.min(32) as u64).saturating_mul(4))
        .saturating_add(65536);
    let total_cpu_plan = cpu_planned_bytes
        .saturating_add(own)
        .saturating_add(reserve);
    let (gpu_admitted, gpu_budget, gpu_fallback) = if !accelerator.is_cpu_only() {
        crate::gpu::admit_budget_with_binding(
            accelerator,
            gpu_budget_bytes,
            max_working_bytes,
            total_cpu_plan,
            gpu_est_bytes,
            gate_bytes.max(one_step_bytes),
            count >= 16_384 && n >= 16,
        )?
    } else {
        (false, 0, None)
    };
    let mut accumulator = Accumulator {
        threshold,
        gate: cell_minimum.iter().map(|m| m + threshold).collect(),
        extrema: duration.then(|| vec![Extrema::default(); n_cells]),
        storage_extrema: if duration {
            vec![Extrema::default(); n_storage]
        } else {
            Vec::new()
        },
        extrema_budget,
        accelerator,
        gpu_admitted,
        gpu_budget,
        gpu_fallback,
        n_cells,
        n_storage,
        n_times: n,
        ..Default::default()
    };
    pool.install(|| accumulator.prepare(owner, ground, storage))?;
    for position in 0..n {
        let (values, pools) = read_profile(position)?;
        if values.len() != n_cells {
            return Err(MapError::Invalid(
                "whole-simulation cell value count mismatch".into(),
            ));
        }
        pool.install(|| accumulator.profile(position, &values, pools.as_deref()))?;
    }
    pool.install(|| accumulator.finish_profiles())?;

    let tick = Instant::now();
    if let Some(extrema) = &mut accumulator.extrema {
        let last = (n - 1) as u32;
        let excess: u64 = pool
            .install(|| extrema.par_iter_mut().map(|e| e.close(last)).sum::<u64>())
            + accumulator
                .storage_extrema
                .iter_mut()
                .map(|e| e.close(last))
                .sum::<u64>();
        accumulator.extrema_budget = accumulator
            .extrema_budget
            .checked_sub(excess)
            .ok_or_else(|| MapError::Budget("duration extrema exceed max_working_bytes".into()))?;
    }
    let recession_inputs = accumulator.extrema.as_deref().map(|extrema| Recession {
        extrema,
        source: &accumulator.source,
        ground: &accumulator.ground,
        gate: &accumulator.gate,
        threshold: accumulator.threshold,
        storage_extrema: &accumulator.storage_extrema,
        storage_start: accumulator.storage_start,
    });
    let result = finish(
        &accumulator.acc,
        &accumulator.index,
        count,
        times_hours,
        recession_inputs.as_ref(),
    )?;
    Ok(ResidentResult {
        arrival: result.arrival,
        duration: result.duration,
        percent: result.percent,
        wet_pixels: result.wet_pixels,
        initially_wet: result.initially_wet,
        multiple_periods: result.multiple_periods,
        equal_samples: accumulator.equal,
        irregular_intervals: !regular(times_hours),
        gpu_telemetry: accumulator.gpu_telemetry,
        product_seconds: tick.elapsed().as_secs_f64(),
    })
}

pub fn run(req: &Request, base: &Path, out: &Path) -> Result<Value, MapError> {
    let started = Instant::now();
    let h = &req.horizontal;
    let n = req.times_hours.len();
    if req.schema != SCHEMA
        || n == 0
        || n != h.profiles.len()
        || n >= u32::MAX as usize
        || req.times_hours.iter().any(|t| !t.is_finite())
        || req.times_hours.windows(2).any(|w| w[1] <= w[0])
        || !req.threshold.is_finite()
        || req.threshold < 0.0
    {
        return Err(MapError::Invalid(
            "whole-simulation schema, times (finite, strictly increasing, one per profile) or threshold".into(),
        ));
    }
    if h.stream_outputs || h.min_depth != 0.0 {
        return Err(MapError::Invalid(
            "whole-simulation horizontal requests must not stream and must not add a depth cutoff"
                .into(),
        ));
    }
    let mut products = req.products.clone();
    products.sort();
    products.dedup();
    if products.is_empty()
        || products.len() != req.products.len()
        || products.iter().any(|p| !PRODUCTS.contains(&p.as_str()))
    {
        return Err(MapError::Invalid(
            "products must be unique arrival_time, duration or percent_inundated".into(),
        ));
    }
    let duration = products.iter().any(|p| p == "duration");
    let [_, _, width, height] = h.window;
    let count = width
        .checked_mul(height)
        .filter(|&c| c > 0 && c <= crate::model::MAX_PROFILE_PIXELS as usize)
        .ok_or_else(|| MapError::Budget("whole-simulation window empty or too large".into()))?;
    // Compact accumulators (at most 32 B per window pixel) and the three
    // float32 products (12 B) are admitted out of the caller's budget before
    // the horizontal plan is checked.
    let own = (count as u64)
        .checked_mul(44)
        .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
    let budget = h
        .max_working_bytes
        .checked_sub(own)
        .ok_or_else(|| MapError::Budget("whole-simulation accumulators exceed budget".into()))?;
    let horizontal_req = horizontal::Request {
        max_working_bytes: budget,
        ..h.clone()
    };
    let minimum = horizontal::read_cell_values(
        &crate::model::resolve(base, &req.cell_minimum_file),
        h.cell_count,
    )?;
    if minimum.iter().any(|m| !m.is_finite()) {
        return Err(MapError::Invalid(
            "cell minimum elevations must be finite".into(),
        ));
    }
    // Duration keeps each cell's water-surface extrema (8 bytes each, at least
    // the two ends); they are admitted out of the same budget as they grow.
    // Reserve: the worst case (every time an extremum), capped at half the
    // remaining budget; the per-cell floor (two ends) must fit.
    // Storage areas (duration with level pools) keep one series each, too.
    let series = (h.cell_count as u64)
        .checked_add(h.storage_area_count as u64)
        .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
    let (reserve, extrema_budget) = if duration {
        let per_cell = std::mem::size_of::<Extrema>() as u64;
        let floor = series
            .checked_mul(per_cell + 16)
            .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
        let worst = series
            .checked_mul(per_cell + 8 * n as u64)
            .ok_or_else(|| MapError::Budget("whole-simulation plan overflow".into()))?;
        let reserve = worst.min(budget / 2);
        if reserve < floor {
            return Err(MapError::Budget("duration extrema exceed budget".into()));
        }
        (reserve, reserve - floor)
    } else {
        (0, 0)
    };
    let effective_accel = if !req.accelerator.is_cpu_only() {
        req.accelerator
    } else {
        h.accelerator
    };
    let effective_gpu_budget = req.gpu_budget_bytes.or(h.gpu_budget_bytes);
    let horizontal_req = horizontal::Request {
        max_working_bytes: budget - reserve,
        accelerator: crate::gpu::Accelerator::Cpu,
        ..horizontal_req
    };
    let mut accumulator = Accumulator {
        threshold: req.threshold,
        gate: minimum.iter().map(|m| m + req.threshold).collect(),
        extrema: duration.then(|| vec![Extrema::default(); h.cell_count]),
        storage_extrema: if duration {
            vec![Extrema::default(); h.storage_area_count]
        } else {
            Vec::new()
        },
        extrema_budget,
        accelerator: effective_accel,
        gpu_budget_requested: effective_gpu_budget,
        max_working_bytes: h.max_working_bytes,
        base_cpu_bytes: own.saturating_add(reserve),
        window_pixels: count,
        n_cells: h.cell_count,
        n_storage: h.storage_area_count,
        n_times: n,
        ..Default::default()
    };
    let mut report = horizontal::run_with(&horizontal_req, base, out, Some(&mut accumulator))?;
    report["schema"] = "ras-commander-whole-simulation-report/1".into();
    report["whole_simulation"] = json!({"method": method_record(), "times": n,
        "threshold": req.threshold, "products": products, "status": "not_run"});
    if let Some(telemetry) = &accumulator.gpu_telemetry {
        report["gpu_telemetry"] = json!(telemetry);
    }
    if report["status"] != "complete" {
        report["whole_simulation"]["status"] = "aborted".into();
        sink::write_json(&out.join("report.json"), &report)?;
        return Ok(report);
    }
    let tick = Instant::now();
    if let Some(extrema) = &mut accumulator.extrema {
        let last = (n - 1) as u32;
        let excess: u64 = extrema.par_iter_mut().map(|e| e.close(last)).sum::<u64>()
            + accumulator
                .storage_extrema
                .iter_mut()
                .map(|e| e.close(last))
                .sum::<u64>();
        accumulator.extrema_budget = accumulator
            .extrema_budget
            .checked_sub(excess)
            .ok_or_else(|| MapError::Budget("duration extrema exceed max_working_bytes".into()))?;
    }
    let recession_inputs = accumulator.extrema.as_deref().map(|extrema| Recession {
        extrema,
        source: &accumulator.source,
        ground: &accumulator.ground,
        gate: &accumulator.gate,
        threshold: accumulator.threshold,
        storage_extrema: &accumulator.storage_extrema,
        storage_start: accumulator.storage_start,
    });
    let result = finish(
        &accumulator.acc,
        &accumulator.index,
        count,
        &req.times_hours,
        recession_inputs.as_ref(),
    )?;
    let equal_samples = accumulator.equal;
    drop(accumulator);
    let irregular = !regular(&req.times_hours);
    let unqualified = json!({
        "irregular_intervals": irregular,
        "initially_wet_pixels": result.initially_wet,
        "multiple_period_pixels": result.multiple_periods,
        "threshold_equal_samples": equal_samples,
    });
    let any = irregular;
    report["whole_simulation"]["wet_pixels"] = result.wet_pixels.into();
    report["whole_simulation"]["unqualified"] = unqualified;
    if any && !req.allow_unqualified {
        report["status"] = "aborted".into();
        report["error"] =
            "unsupported: unqualified whole-simulation cases present (see whole_simulation.unqualified); set allow_unqualified to deliver them".into();
        report["whole_simulation"]["status"] = "refused".into();
        sink::write_json(&out.join("report.json"), &report)?;
        return Err(MapError::Unsupported(
            "unqualified whole-simulation cases present".into(),
        ));
    }
    let dir = out.join("whole_simulation");
    fs::create_dir(&dir)?;
    for product in &products {
        let values = match product.as_str() {
            "arrival_time" => &result.arrival,
            "duration" => &result.duration,
            _ => &result.percent,
        };
        horizontal::write_values(&dir.join(format!("{product}.bin")), values)?;
    }
    sink::write_json(
        &dir.join("unit.json"),
        &json!({"id":"whole_simulation","status":"complete","products":products}),
    )?;
    report["whole_simulation"]["status"] = "complete".into();
    report["whole_simulation"]["qualified"] = (!any).into();
    report["whole_simulation"]["product_seconds"] = tick.elapsed().as_secs_f64().into();
    report["total_seconds"] = started.elapsed().as_secs_f64().into();
    sink::write_json(&out.join("report.json"), &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::horizontal::Consumer;

    fn run_series(series: &[Vec<f32>], threshold: f32, times: &[f64]) -> (Accumulated, u64) {
        // One cell per pixel on ground 0 (exact float32 depths); NaN = dry cell.
        let n = series[0].len();
        let owner: Vec<u32> = (1..=n as u32).collect();
        let mut a = Accumulator {
            threshold,
            gate: vec![f32::NEG_INFINITY; n],
            extrema: Some(vec![Extrema::default(); n]),
            extrema_budget: u64::MAX,
            ..Default::default()
        };
        a.prepare(&owner, &vec![0.0; n], None).unwrap();
        for (k, values) in series.iter().enumerate() {
            a.profile(k, values, None).unwrap();
        }
        (finish_all(&mut a, n, times), a.equal)
    }

    fn finish_all(a: &mut Accumulator, window: usize, times: &[f64]) -> Accumulated {
        let last = (times.len() - 1) as u32;
        let extrema = a.extrema.as_mut().unwrap();
        let excess: u64 = extrema.iter_mut().map(|e| e.close(last)).sum::<u64>()
            + a.storage_extrema
                .iter_mut()
                .map(|e| e.close(last))
                .sum::<u64>();
        a.extrema_budget = a.extrema_budget.checked_sub(excess).unwrap();
        let r = Recession {
            extrema: a.extrema.as_deref().unwrap(),
            source: &a.source,
            ground: &a.ground,
            gate: &a.gate,
            threshold: a.threshold,
            storage_extrema: &a.storage_extrema,
            storage_start: a.storage_start,
        };
        finish(&a.acc, &a.index, window, times, Some(&r)).unwrap()
    }

    fn extrema_of(series: &[f32]) -> Vec<(u32, f32)> {
        let mut e = Extrema::default();
        for (k, &v) in series.iter().enumerate() {
            e.push(k as u32, v);
        }
        e.close((series.len() - 1) as u32);
        e.points
    }

    /// Level-pool pixels: duration from the storage area's own series by the
    /// cells' recession rule, without the cell gate; arrival unchanged. Two 2D
    /// cells carrying the same series on the same grounds (ungated) get the
    /// qualified cell results, which the pool pixels must equal bit for bit.
    #[test]
    fn storage_area_pixels_take_duration_from_the_pool_series() {
        // Window pixels 0, 1: cells 0, 1; pixels 2, 3: pool pixels of area 0.
        // Grounds 1.0 and 3.0. The pool rises to 5.0 and drains to 0.5.
        let pool = [0.5_f32, 2.0, 4.0, 5.0, 4.5, 3.5, 2.5, 1.5, 0.5];
        let times: Vec<f64> = (0..pool.len()).map(|k| k as f64 * 0.5).collect();
        let storage = crate::storage_area::StorageAreaPixels {
            pixels: vec![2, 3],
            labels: vec![0, 0],
            ground: vec![1.0, 3.0],
            count: 1,
        };
        let mut a = Accumulator {
            threshold: 0.0,
            gate: vec![f32::NEG_INFINITY; 2],
            extrema: Some(vec![Extrema::default(); 2]),
            storage_extrema: vec![Extrema::default(); 1],
            extrema_budget: u64::MAX,
            ..Default::default()
        };
        a.prepare(&[1, 2, 0, 0], &[1.0, 3.0, 0.0, 0.0], Some(&storage))
            .unwrap();
        for (k, &v) in pool.iter().enumerate() {
            a.profile(k, &[v, v], Some(&[v])).unwrap();
        }
        let r = finish_all(&mut a, 4, &times);
        for (cell, pixel) in [(0, 2), (1, 3)] {
            assert_eq!(r.arrival[pixel].to_bits(), r.arrival[cell].to_bits());
            assert_eq!(r.duration[pixel].to_bits(), r.duration[cell].to_bits());
            assert_eq!(r.percent[pixel].to_bits(), r.percent[cell].to_bits());
        }
        // Ground 1.0: wet 0.5 h to 3.5 h, which is the step before the falling
        // window's end, so the recession is that last wet time (3.0 h).
        assert_eq!((r.arrival[2], r.duration[2]), (0.5, 3.0));
        // Ground 3.0: wet 1.0 h to 2.5 h inside the falling window: the
        // bisection finds the first dry time, 3.0 h.
        assert_eq!((r.arrival[3], r.duration[3]), (1.0, 2.0));
        // The pool series has its own extrema: start, the peak and the end.
        assert_eq!(
            a.storage_extrema[0].points,
            vec![(0, 0.5), (3, 5.0), (8, 0.5)]
        );
    }

    #[test]
    fn extrema_follow_the_increasing_regions_rule() {
        // Equal steps count as rising; turning points are stored at k - 1.
        assert_eq!(
            extrema_of(&[0.6, 0.6, 0.4, 0.4, 0.4]),
            vec![(0, 0.6), (1, 0.6), (2, 0.4), (4, 0.4)]
        );
        assert_eq!(extrema_of(&[1.0, 0.5]), vec![(0, 1.0), (1, 0.5)]);
        assert_eq!(extrema_of(&[1.0]), vec![(0, 1.0), (0, 1.0)]);
    }

    #[test]
    fn native_recession_cases() {
        let wet = |v: f32| v > 0.5;
        let r = |points: &[(u32, f32)], last| recession(points, last, 0.0, 0.5, wet).unwrap();
        // Last wet at a window end, or the step before a falling window's end.
        assert_eq!(r(&[(0, 0.0), (5, 1.0), (9, 0.0)], 8), Some(8));
        // Inside a falling window: bisection finds the first dry time L + 1.
        assert_eq!(r(&[(0, 1.0), (10, 0.0)], 4), Some(5));
        // Last wet at the falling window's start: the bisection gives up and the
        // previous window's end (L) is written.
        assert_eq!(r(&[(0, 0.0), (3, 1.0), (9, 0.0)], 3), Some(3));
        // ... and with no previous window nothing is written.
        assert_eq!(r(&[(0, 1.0), (9, 0.0)], 0), None);
        // Window maximum below ground + threshold skips the window.
        let low = |points: &[(u32, f32)], last| {
            recession(points, last, 0.0, 0.5, |v: f32| v > 0.4).unwrap()
        };
        assert_eq!(low(&[(0, 0.0), (3, 0.45), (9, 0.0)], 4), Some(3));
        // Wet at the final time.
        assert_eq!(r(&[(0, 0.0), (9, 1.0)], 9), Some(9));
    }

    #[test]
    fn strict_threshold_first_last_count_and_periods() {
        let times = [0.0, 0.25, 0.5, 0.75, 1.0];
        let series = vec![
            vec![0.1, 0.6, 0.6, 0.6, 0.4, 0.6, 0.5, f32::NAN],
            vec![0.2, 0.7, 0.4, 0.1, 0.4, 0.6, 0.5, f32::NAN],
            vec![0.3, 0.8, 0.4, 0.7, 0.6, 0.4, 0.5, f32::NAN],
            vec![0.4, 0.4, 0.9, 0.1, 0.7, 0.4, 0.5, f32::NAN],
            vec![0.1, 0.1, 0.1, 0.1, 0.4, 0.4, 0.5, f32::NAN],
        ];
        let (r, equal) = run_series(&series, 0.5, &times);
        assert_eq!(equal, 5); // pixel 6 equals the threshold: reported, dry
        assert!(r.arrival[0].is_nan() && r.percent[0].is_nan() && r.duration[0].is_nan());
        // Pixel 1 wet 0..2 at the peak (a falling window's start): native
        // recession is the last wet time t[2].
        assert_eq!(
            (r.arrival[1], r.duration[1], r.percent[1]),
            (0.0, 0.5, 60.0)
        );
        // Pixel 3 wet 0 and 2, falls dry at 3 (the step before the window end).
        assert_eq!((r.arrival[3], r.duration[3]), (0.0, 0.5));
        // Pixel 5 wet 0..1, last wet one step before a falling window's end.
        assert_eq!((r.arrival[5], r.duration[5]), (0.0, 0.25));
        // Pixels 2 and 4: last wet at 3, dry only at the final time: end at t[3].
        assert_eq!(
            (r.arrival[2], r.duration[2], r.percent[2]),
            (0.0, 0.75, 40.0)
        );
        assert_eq!(
            (r.arrival[4], r.duration[4], r.percent[4]),
            (0.5, 0.25, 40.0)
        );
        assert!(r.arrival[6].is_nan() && r.arrival[7].is_nan());
        assert_eq!(r.wet_pixels, 5);
        assert_eq!(r.initially_wet, 4); // pixels 1, 2, 3 and 5
        assert_eq!(r.multiple_periods, 2); // pixels 2 and 3
    }

    #[test]
    fn single_wet_sample_and_plot_tolerance() {
        let series: Vec<Vec<f32>> = [0.0_f32, 0.0, 0.0, 1.0, 0.0]
            .iter()
            .map(|d| vec![*d])
            .collect();
        let (r, _) = run_series(&series, 0.5, &[0.0, 5.0, 10.0, 15.0, 20.0]);
        assert_eq!(
            (r.arrival[0], r.duration[0], r.percent[0]),
            (15.0, 0.0, 20.0)
        );
        assert_eq!((r.initially_wet, r.multiple_periods), (0, 0));
        // Threshold 0: a depth under the native plot tolerance is not visible, so not wet.
        let (r, _) = run_series(&[vec![0.0005], vec![0.002]], 0.0, &[0.0, 1.0]);
        assert_eq!((r.arrival[0], r.percent[0]), (1.0, 50.0));
    }

    #[test]
    fn plot_matches_the_horizontal_kernel() {
        let ground = [1000.0_f32, 1000.0, 100000.0, 10.0, f32::NAN, 5.0];
        let values = [
            f32::from_bits(0x447a000f),
            f32::from_bits(0x447a0010),
            100000.0,
            10.0005,
            12.0,
            f32::NAN,
        ];
        for (&v, &g) in values.iter().zip(&ground) {
            let mut depth = [f32::NAN];
            let mut wse = [f32::NAN];
            horizontal::evaluate_for_test(&[1], &[g], &[v], &mut depth, &mut wse);
            let plotted = horizontal::plot(v, g).unwrap();
            assert_eq!(
                plotted.map(f32::to_bits),
                (!depth[0].is_nan()).then(|| depth[0].to_bits())
            );
        }
    }

    #[test]
    fn thresholded_cell_gate_and_wet_to_the_end() {
        // Two cells, pixel depth always 0.6 above ground 0; cell 0 minimum 0.2
        // (gate 0.7 fails), cell 1 minimum -1 (gate -0.5 passes).
        let mut a = Accumulator {
            threshold: 0.5,
            gate: vec![0.2 + 0.5, -1.0 + 0.5],
            extrema: Some(vec![Extrema::default(); 2]),
            extrema_budget: u64::MAX,
            ..Default::default()
        };
        a.prepare(&[1, 2], &[0.0, 0.0], None).unwrap();
        for k in 0..3 {
            a.profile(k, &[0.6, 0.6], None).unwrap();
        }
        let r = finish_all(&mut a, 2, &[0.0, 1.0, 2.0]);
        assert!(r.arrival[0].is_nan());
        // Wet at the final time: duration ends at the last wet time.
        assert_eq!(
            (r.arrival[1], r.duration[1], r.percent[1]),
            (0.0, 2.0, 100.0)
        );
    }

    #[test]
    fn storage_area_pools_have_no_cell_gate() {
        // Window of 4: pixel 0 is a 2D cell, pixels 2 and 3 are one storage
        // area on grounds 1.0 and 0.0, pixel 1 is unmapped.
        let storage = crate::storage_area::StorageAreaPixels {
            pixels: vec![2, 3],
            labels: vec![0, 0],
            ground: vec![1.0, 0.0],
            count: 1,
        };
        let mut a = Accumulator {
            threshold: 0.5,
            gate: vec![f32::INFINITY], // the 2D cell always fails its gate
            ..Default::default()
        };
        a.prepare(&[1, 0, 0, 0], &[0.0; 4], Some(&storage)).unwrap();
        // Pool WSE 0.6, 1.6, 1.4 (strictly > threshold above ground only where marked).
        for (k, pool) in [0.6_f32, 1.6, 1.4].into_iter().enumerate() {
            a.profile(k, &[9.0], Some(&[pool])).unwrap();
        }
        // Missing pool values with pool pixels present is an internal error.
        assert!(a.profile(3, &[9.0], None).is_err());
        let r = finish(&a.acc, &a.index, 4, &[0.0, 1.0, 2.0], None).unwrap();
        assert!(r.arrival[0].is_nan() && r.arrival[1].is_nan());
        // Ground 1.0: depth 0.6 only at t=1.
        assert_eq!(
            (r.arrival[2], r.percent[2]),
            (1.0, (100.0_f64 / 3.0) as f32)
        );
        // Ground 0.0: depth 0.6, 1.6, 1.4: wet throughout.
        assert_eq!((r.arrival[3], r.percent[3]), (0.0, 100.0));
    }

    #[test]
    fn times_are_float32_hours() {
        let times: Vec<f64> = (0..865).map(|k| k as f64 / 12.0).collect();
        let mut acc = SoaAcc {
            first: vec![244],
            last: vec![488],
            count: vec![245],
            state: vec![1_u32 << crate::simd::STATE_PERIOD_SHIFT],
        };
        // One cell rising to t[400] and falling to the end: recession at 489.
        let falling = [Extrema {
            points: vec![(0, 0.0), (400, 1.0), (864, 0.0)],
            ..Default::default()
        }];
        let input = |extrema| Recession {
            extrema,
            source: &[0],
            ground: &[0.0],
            gate: &[f32::NEG_INFINITY],
            threshold: 0.5,
            storage_extrema: &[],
            storage_start: 1,
        };
        let r = finish(&acc, &[0], 1, &times, Some(&input(&falling))).unwrap();
        assert_eq!(
            r.duration[0].to_bits(),
            ((489.0_f64 / 12.0) as f32 - (244.0_f64 / 12.0) as f32).to_bits()
        );
        acc.last[0] = 864;
        let rising = [Extrema {
            points: vec![(0, 0.0), (400, 1.0), (864, 1.0)],
            ..Default::default()
        }];
        let r = finish(&acc, &[0], 1, &times, Some(&input(&rising))).unwrap();
        assert_eq!(r.duration[0], (72.0_f32) - (244.0_f64 / 12.0) as f32);
    }

    #[test]
    fn interval_regularity() {
        assert!(regular(&[0.0, 1.0 / 12.0, 2.0 / 12.0, 3.0 / 12.0]));
        assert!(regular(&[0.0, 7.0]));
        assert!(!regular(&[0.0, 1.0, 2.5]));
    }
}
