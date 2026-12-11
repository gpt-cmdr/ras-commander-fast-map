//! Optional pure-Rust GPU acceleration (`--features gpu`, backed by `wgpu` on
//! DX12 / Vulkan / Metal with zero C dependencies and `#![forbid(unsafe_code)]`).
//!
//! Default builds have `gpu` disabled and incur zero GPU runtime cost. When the
//! `gpu` feature is enabled, callers may opt in via `"accelerator": "auto" | "gpu" | "gpu_strict"`
//! (default `"cpu"`). Integrated UMA GPUs (e.g. Intel Iris Xe / UHD 750) share
//! host system RAM, so their buffers are accounted inside `max_working_bytes`.
use crate::MapError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;

/// Execution backend selection for accelerated stored-map sweeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Accelerator {
    /// Always run on CPU (default; SIMD-accelerated, exact 0 ULP).
    #[default]
    #[serde(rename = "cpu")]
    Cpu,
    /// Use GPU when compiled, hardware adapter is available, budget admits it,
    /// and workload crosses the resident-sweep break-even threshold; else CPU.
    #[serde(rename = "auto")]
    Auto,
    /// Prefer GPU whenever compiled, available, and within budget; fall back to
    /// CPU if unavailable or over budget (recording the fallback reason).
    #[serde(rename = "gpu")]
    Gpu,
    /// Require GPU execution; refuse with an explicit error if GPU is not
    /// compiled, no hardware adapter is available, or budget is exceeded.
    #[serde(rename = "gpu_strict")]
    GpuStrict,
}

impl Accelerator {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::GpuStrict => "gpu_strict",
        }
    }

    pub fn is_cpu_only(self) -> bool {
        matches!(self, Self::Cpu)
    }
}

/// Per-request telemetry written into JSON reports when GPU acceleration is
/// requested or executed.
#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuTelemetry {
    pub requested: String,
    pub executed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_type: Option<String>,
    pub uma_shared_memory: bool,
    pub allocated_bytes: u64,
    pub budget_bytes: u64,
    pub dispatches: u64,
    pub upload_ms: f64,
    pub compute_ms: f64,
    pub readback_ms: f64,
}

impl GpuTelemetry {
    pub fn cpu(requested: Accelerator, fallback_reason: Option<String>) -> Self {
        Self {
            requested: requested.as_str().into(),
            executed: "cpu".into(),
            fallback_reason,
            ..Default::default()
        }
    }
}

/// Capabilities advertised under `engine.gpu_acceleration` by `ras2fim-batch method`.
pub fn capabilities() -> Value {
    static CAPS: OnceLock<Value> = OnceLock::new();
    CAPS.get_or_init(probe_capabilities).clone()
}

/// Whether the active GPU adapter uses unified host memory (iGPU UMA).
pub fn is_uma() -> bool {
    capabilities()["uma_shared_memory"]
        .as_bool()
        .unwrap_or(false)
}

/// Plan GPU buffer admission against `max_working_bytes` (for UMA shared-memory
/// iGPUs) and optional `gpu_budget_bytes`. Returns `Ok(Some(budget))` when GPU
/// should run, `Ok(None)` when falling back to CPU, or `Err` under `gpu_strict`.
pub fn admit_budget(
    requested: Accelerator,
    gpu_budget_bytes: Option<u64>,
    max_working_bytes: u64,
    cpu_planned_bytes: u64,
    needed_gpu_bytes: u64,
    min_auto_work: bool,
) -> Result<(bool, u64, Option<String>), MapError> {
    admit_budget_with_binding(
        requested,
        gpu_budget_bytes,
        max_working_bytes,
        cpu_planned_bytes,
        needed_gpu_bytes,
        0,
        min_auto_work,
    )
}

/// Like [`admit_budget`], also validating that the largest unsplit storage
/// buffer binding (`max_single_binding_bytes`) fits the device's
/// `max_storage_buffer_binding_size` limit before admitting the GPU path.
pub fn admit_budget_with_binding(
    requested: Accelerator,
    gpu_budget_bytes: Option<u64>,
    max_working_bytes: u64,
    cpu_planned_bytes: u64,
    needed_gpu_bytes: u64,
    max_single_binding_bytes: u64,
    min_auto_work: bool,
) -> Result<(bool, u64, Option<String>), MapError> {
    if requested.is_cpu_only() {
        return Ok((false, 0, None));
    }
    let reject =
        |reason: String, budget_err: bool| -> Result<(bool, u64, Option<String>), MapError> {
            if requested == Accelerator::GpuStrict {
                Err(if budget_err {
                    MapError::Budget(reason)
                } else {
                    MapError::Unsupported(reason)
                })
            } else {
                Ok((false, 0, Some(reason)))
            }
        };
    #[cfg(not(feature = "gpu"))]
    {
        let _ = (
            gpu_budget_bytes,
            max_working_bytes,
            cpu_planned_bytes,
            needed_gpu_bytes,
            max_single_binding_bytes,
            min_auto_work,
        );
        reject(
            "GPU acceleration requires building ras-commander-fast-map with --features gpu".into(),
            false,
        )
    }
    #[cfg(feature = "gpu")]
    {
        let ctx = match gpu_impl::context() {
            Ok(c) => c,
            Err(e) => return reject(format!("GPU adapter unavailable: {e}"), false),
        };
        if requested == Accelerator::Auto && !min_auto_work {
            return Ok((
                false,
                0,
                Some("workload below auto GPU break-even threshold".into()),
            ));
        }
        let max_binding = ctx.limits.max_storage_buffer_binding_size;
        if max_single_binding_bytes > max_binding {
            return reject(
                format!(
                    "GPU storage buffer binding ({max_single_binding_bytes} B) exceeds device limit ({max_binding} B)"
                ),
                false,
            );
        }
        let is_uma = ctx.is_uma();
        let effective_budget = if is_uma {
            // UMA iGPUs allocate buffers from host system RAM: enforce combined budget.
            let remaining = max_working_bytes.saturating_sub(cpu_planned_bytes);
            match gpu_budget_bytes {
                Some(explicit) => explicit.min(remaining),
                None => remaining,
            }
        } else {
            // Discrete GPUs have dedicated VRAM, still bounded by explicit budget or safe default.
            gpu_budget_bytes.unwrap_or(512_u64 << 20)
        };
        if needed_gpu_bytes > effective_budget {
            let kind = if is_uma {
                "UMA GPU + CPU working bytes exceed max_working_bytes / gpu_budget_bytes"
            } else {
                "GPU buffer plan exceeds gpu_budget_bytes"
            };
            return reject(
                format!("{kind} (needed {needed_gpu_bytes} B > budget {effective_budget} B)"),
                true,
            );
        }
        Ok((true, effective_budget, None))
    }
}

#[cfg(not(feature = "gpu"))]
fn probe_capabilities() -> Value {
    json!({
        "compiled": false,
        "available": false,
        "adapter": null,
        "backend": null,
        "device_type": null,
        "uma_shared_memory": false,
        "max_storage_buffer_binding_size": 0,
        "qualified_kernels": [],
        "froude_precision": "cpu_f64_exact"
    })
}

#[cfg(feature = "gpu")]
fn probe_capabilities() -> Value {
    match gpu_impl::context() {
        Ok(ctx) => json!({
            "compiled": true,
            "available": true,
            "adapter": ctx.info.name,
            "backend": format!("{:?}", ctx.info.backend),
            "device_type": format!("{:?}", ctx.info.device_type),
            "uma_shared_memory": ctx.is_uma(),
            "max_storage_buffer_binding_size": ctx.limits.max_storage_buffer_binding_size,
            "qualified_kernels": [
                "whole_simulation",
                "derived_reduce_max",
                "horizontal_eval",
                "sloping_derived_max"
            ],
            "froude_precision": "exact_96bit_int_0ulp"
        }),
        Err(reason) => json!({
            "compiled": true,
            "available": false,
            "adapter": null,
            "backend": null,
            "device_type": null,
            "uma_shared_memory": false,
            "max_storage_buffer_binding_size": 0,
            "qualified_kernels": [],
            "froude_precision": "exact_96bit_int_0ulp",
            "unavailable_reason": reason
        }),
    }
}

// ---------------------------------------------------------------------------
// Real wgpu implementation (only compiled with --features gpu)
// ---------------------------------------------------------------------------

#[cfg(feature = "gpu")]
pub(crate) use gpu_impl::SlopingDerivedMaxSession;
#[cfg(feature = "gpu")]
pub use gpu_impl::{DerivedMaxSession, HorizontalSession, WholeSimOutput, WholeSimSession};

#[cfg(feature = "gpu")]
mod gpu_impl {
    use super::*;
    use bytemuck::{Pod, Zeroable};
    use std::time::Instant;
    use wgpu::util::DeviceExt;

    const WORKGROUP_SIZE: u32 = 256;
    const MAX_DISPATCH_X: u32 = 65535;
    /// Maximum pixels per slab (keeps 16 B/px accumulator buffer <= 64 MiB and
    /// dispatch groups <= 65535 * 256 = 16.7M).
    const DEFAULT_MAX_SLAB_PIXELS: usize = 4_000_000;

    pub(super) struct GpuContext {
        pub device: wgpu::Device,
        pub queue: wgpu::Queue,
        pub info: wgpu::AdapterInfo,
        pub limits: wgpu::Limits,
        pub whole_sim_pipeline: wgpu::ComputePipeline,
        pub derived_max_ds_pipeline: wgpu::ComputePipeline,
        pub derived_max_f32_pipeline: wgpu::ComputePipeline,
        pub horizontal_pipeline: wgpu::ComputePipeline,
        pub sloping_derived_max_pipeline: Option<wgpu::ComputePipeline>,
    }

    impl GpuContext {
        pub fn is_uma(&self) -> bool {
            self.info.device_type == wgpu::DeviceType::IntegratedGpu
        }

        pub fn telemetry_base(
            &self,
            requested: Accelerator,
            allocated: u64,
            budget: u64,
        ) -> GpuTelemetry {
            GpuTelemetry {
                requested: requested.as_str().into(),
                executed: "gpu".into(),
                fallback_reason: None,
                adapter: Some(self.info.name.clone()),
                backend: Some(format!("{:?}", self.info.backend)),
                device_type: Some(format!("{:?}", self.info.device_type)),
                uma_shared_memory: self.is_uma(),
                allocated_bytes: allocated,
                budget_bytes: budget,
                dispatches: 0,
                upload_ms: 0.0,
                compute_ms: 0.0,
                readback_ms: 0.0,
            }
        }
    }

    static CONTEXT: OnceLock<Result<GpuContext, String>> = OnceLock::new();

    pub(super) fn context() -> Result<&'static GpuContext, String> {
        CONTEXT
            .get_or_init(init_context)
            .as_ref()
            .map_err(Clone::clone)
    }

    fn init_context() -> Result<GpuContext, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .or_else(|_| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
                ..Default::default()
            }))
        })
        .map_err(|e| format!("{e}"))?;

        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!(
                "only software adapter '{}' detected; skipping GPU path",
                info.name
            ));
        }

        let adapter_limits = adapter.limits();
        if adapter_limits.max_storage_buffers_per_shader_stage < 6 {
            return Err(format!(
                "adapter '{}' exposes only {} storage buffers per shader stage (need at least 6)",
                info.name, adapter_limits.max_storage_buffers_per_shader_stage
            ));
        }
        let required_limits = wgpu::Limits {
            max_storage_buffer_binding_size: adapter_limits.max_storage_buffer_binding_size,
            max_buffer_size: adapter_limits.max_buffer_size,
            max_storage_buffers_per_shader_stage: adapter_limits
                .max_storage_buffers_per_shader_stage
                .min(8),
            ..wgpu::Limits::downlevel_defaults()
        };

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ras-commander-fast-map"),
            required_features: wgpu::Features::empty(),
            required_limits,
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let limits = device.limits();
        let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);

        let whole_sim_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("whole_sim_wgsl"),
            source: wgpu::ShaderSource::Wgsl(WHOLE_SIM_WGSL.into()),
        });
        let whole_sim_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("whole_sim_pipeline"),
            layout: None,
            module: &whole_sim_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let derived_ds_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("derived_max_ds_wgsl"),
            source: wgpu::ShaderSource::Wgsl(DERIVED_MAX_DS_WGSL.into()),
        });
        let derived_max_ds_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("derived_max_ds_pipeline"),
                layout: None,
                module: &derived_ds_shader,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });

        let derived_f32_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("derived_max_f32_wgsl"),
            source: wgpu::ShaderSource::Wgsl(DERIVED_MAX_F32_WGSL.into()),
        });
        let derived_max_f32_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("derived_max_f32_pipeline"),
                layout: None,
                module: &derived_f32_shader,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });

        let horizontal_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("horizontal_wgsl"),
            source: wgpu::ShaderSource::Wgsl(HORIZONTAL_WGSL.into()),
        });
        let horizontal_pipeline =
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("horizontal_pipeline"),
                layout: None,
                module: &horizontal_shader,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });

        let sloping_derived_max_pipeline = if limits.max_storage_buffers_per_shader_stage >= 8 {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("sloping_derived_max_wgsl"),
                source: wgpu::ShaderSource::Wgsl(SLOPING_DERIVED_MAX_WGSL.into()),
            });
            Some(
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("sloping_derived_max_pipeline"),
                    layout: None,
                    module: &shader,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    cache: None,
                }),
            )
        } else {
            None
        };

        if let Some(err) = pollster::block_on(validation_scope.pop()) {
            return Err(format!("GPU pipeline validation failed: {err}"));
        }

        Ok(GpuContext {
            device,
            queue,
            info,
            limits,
            whole_sim_pipeline,
            derived_max_ds_pipeline,
            derived_max_f32_pipeline,
            horizontal_pipeline,
            sloping_derived_max_pipeline,
        })
    }

    fn dispatch_dims(n_items: usize) -> (u32, u32) {
        let groups = n_items.div_ceil(WORKGROUP_SIZE as usize) as u32;
        if groups <= MAX_DISPATCH_X {
            (groups.max(1), 1)
        } else {
            let x = MAX_DISPATCH_X;
            let y = groups.div_ceil(x);
            (x, y)
        }
    }

    fn readback_buffer<T: Pod>(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src: &wgpu::Buffer,
        byte_len: u64,
        label: &str,
    ) -> Result<Vec<T>, MapError> {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: byte_len,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("readback_encoder"),
        });
        encoder.copy_buffer_to_buffer(src, 0, &staging, 0, byte_len);
        queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|e| MapError::Internal(format!("GPU poll failed: {e}")))?;
        rx.recv()
            .map_err(|e| MapError::Internal(format!("GPU map channel failed: {e}")))?
            .map_err(|e| MapError::Internal(format!("GPU buffer map failed: {e}")))?;

        let data = slice
            .get_mapped_range()
            .map_err(|e| MapError::Internal(format!("GPU mapped range failed: {e}")))?;
        let out: Vec<T> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging.unmap();
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Kernel 1: Whole-Simulation Resident-Terrain Sweep (Batched Timesteps)
    // -----------------------------------------------------------------------

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct WholeSimParams {
        n_pixels: u32,
        n_cells: u32,
        stride: u32,
        batch_len: u32,
        base_pos: u32,
        threshold: f32,
        dispatch_x_threads: u32,
        _pad: u32,
    }

    const WHOLE_SIM_WGSL: &str = r#"
struct Params {
    n_pixels: u32,
    n_cells: u32,
    stride: u32,
    batch_len: u32,
    base_pos: u32,
    threshold: f32,
    dispatch_x_threads: u32,
    _pad: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> source_packed: array<u32>;
@group(0) @binding(2) var<storage, read> ground: array<f32>;
@group(0) @binding(3) var<storage, read> gate: array<f32>;
@group(0) @binding(4) var<storage, read> batch_values: array<f32>;
@group(0) @binding(5) var<storage, read_write> acc: array<vec4<u32>>;
@group(0) @binding(6) var<storage, read_write> overflow_flag: atomic<u32>;

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.y * params.dispatch_x_threads + gid.x;
    if (idx >= params.n_pixels) {
        return;
    }
    let sp = source_packed[idx];
    let is_storage = (sp & 0x80000000u) != 0u;
    let src = sp & 0x7fffffffu;
    let g = ground[idx];
    let plot_min = g + 0.001;
    let cell_gate = select(gate[src], -3.40282347e+38, is_storage);
    let val_offset = select(src, params.n_cells + src, is_storage);

    var a = acc[idx];
    var first_t = a.x;
    var last_t = a.y;
    var count = a.z;
    var state_eq = a.w;
    var was_wet = (state_eq & 1u) != 0u;
    var periods = (state_eq >> 1u) & 0xffu;
    var eq_cnt = state_eq >> 9u;

    for (var b: u32 = 0u; b < params.batch_len; b = b + 1u) {
        let value = batch_values[b * params.stride + val_offset];
        let v_bits = bitcast<u32>(value);
        let is_nan = (v_bits & 0x7fffffffu) > 0x7f800000u;
        let gated = is_storage || (value > cell_gate);
        var wet = false;
        if (!is_nan && gated) {
            let delta = value - g;
            let d_bits = bitcast<u32>(delta);
            if ((d_bits & 0x7fffffffu) == 0x7f800000u) {
                atomicStore(&overflow_flag, 1u);
            }
            if (value >= plot_min) {
                if (delta == params.threshold) {
                    eq_cnt = eq_cnt + 1u;
                }
                wet = delta > params.threshold;
            }
        }
        if (wet) {
            let pos = params.base_pos + b;
            if (first_t == 0xffffffffu) {
                first_t = pos;
            }
            last_t = pos;
            count = count + 1u;
            if (!was_wet && periods < 255u) {
                periods = periods + 1u;
            }
        }
        was_wet = wet;
    }

    let wet_bit = select(0u, 1u, was_wet);
    acc[idx] = vec4<u32>(first_t, last_t, count, wet_bit | (periods << 1u) | (eq_cnt << 9u));
}
"#;

    struct WholeSimSlab {
        len: usize,
        source_buf: wgpu::Buffer,
        ground_buf: wgpu::Buffer,
        acc_buf: wgpu::Buffer,
    }

    pub struct WholeSimOutput {
        pub first: Vec<u32>,
        pub last: Vec<u32>,
        pub count: Vec<u32>,
        pub state: Vec<u32>,
        pub equal: u64,
        pub telemetry: GpuTelemetry,
    }

    /// Resident-terrain batched GPU session for `whole_simulation`.
    pub struct WholeSimSession {
        ctx: &'static GpuContext,
        slabs: Vec<WholeSimSlab>,
        gate_buf: wgpu::Buffer,
        overflow_buf: wgpu::Buffer,
        batch_buf: wgpu::Buffer,
        params_buf: wgpu::Buffer,
        n_mapped: usize,
        n_cells: usize,
        n_storage: usize,
        stride: usize,
        threshold: f32,
        batch_cap: usize,
        batch_host: Vec<f32>,
        batch_len: usize,
        batch_base_pos: u32,
        telemetry: GpuTelemetry,
    }

    impl WholeSimSession {
        /// Estimated GPU buffer bytes for budget admission.
        pub fn estimate_bytes(
            n_mapped: usize,
            n_cells: usize,
            n_storage: usize,
            batch_cap: usize,
        ) -> u64 {
            let stride = (n_cells + n_storage).max(1) as u64;
            let pixel_bytes = (n_mapped as u64).saturating_mul(24); // source(4) + ground(4) + acc(16)
            let gate_bytes = (n_cells.max(1) as u64).saturating_mul(4);
            let batch_bytes = stride
                .saturating_mul(batch_cap.max(1) as u64)
                .saturating_mul(4);
            pixel_bytes
                .saturating_add(gate_bytes)
                .saturating_add(batch_bytes)
                .saturating_add(65536)
        }

        #[allow(clippy::too_many_arguments)]
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            requested: Accelerator,
            budget_bytes: u64,
            source: &[u32],
            ground: &[f32],
            gate: &[f32],
            storage_start: usize,
            n_cells: usize,
            n_storage: usize,
            threshold: f32,
            n_times: usize,
        ) -> Result<Self, MapError> {
            let ctx = context().map_err(MapError::Unsupported)?;
            let n_mapped = source.len();
            assert_eq!(n_mapped, ground.len());
            let stride = (n_cells + n_storage).max(1);
            let max_binding = ctx.limits.max_storage_buffer_binding_size;
            let gate_bytes = (gate.len().max(1) as u64).saturating_mul(4);
            let one_step_bytes = (stride as u64).saturating_mul(4);
            if gate_bytes > max_binding || one_step_bytes > max_binding {
                return Err(MapError::Unsupported(format!(
                    "whole-simulation GPU binding ({} B) exceeds device limit ({max_binding} B)",
                    gate_bytes.max(one_step_bytes)
                )));
            }
            let max_batch_by_binding = (max_binding / one_step_bytes) as usize;
            let batch_cap = n_times.clamp(1, 32).min(max_batch_by_binding);
            let slab_cap = ((max_binding / 16) as usize).clamp(1, DEFAULT_MAX_SLAB_PIXELS);

            let upload_start = Instant::now();
            let mut source_packed = Vec::with_capacity(n_mapped);
            for (i, &s) in source.iter().enumerate() {
                if i >= storage_start {
                    source_packed.push(s | 0x8000_0000);
                } else {
                    source_packed.push(s);
                }
            }

            let mut slabs = Vec::new();
            let mut offset = 0;
            let mut allocated = 0_u64;
            while offset < n_mapped {
                let len = (n_mapped - offset).min(slab_cap);
                let src_slice = &source_packed[offset..offset + len];
                let g_slice = &ground[offset..offset + len];
                let init_acc = vec![[u32::MAX, u32::MAX, 0_u32, 0_u32]; len];
                let source_buf = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("whole_sim_source"),
                        contents: bytemuck::cast_slice(src_slice),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                let ground_buf = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("whole_sim_ground"),
                        contents: bytemuck::cast_slice(g_slice),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                let acc_buf = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("whole_sim_acc"),
                        contents: bytemuck::cast_slice(&init_acc),
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    });
                allocated += (len as u64) * 24;
                slabs.push(WholeSimSlab {
                    len,
                    source_buf,
                    ground_buf,
                    acc_buf,
                });
                offset += len;
            }

            let gate_data: &[f32] = if gate.is_empty() { &[0.0_f32] } else { gate };
            let gate_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("whole_sim_gate"),
                    contents: bytemuck::cast_slice(gate_data),
                    usage: wgpu::BufferUsages::STORAGE,
                });
            let overflow_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("whole_sim_overflow"),
                    contents: bytemuck::cast_slice(&[0_u32]),
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                });
            let batch_bytes = (stride * batch_cap * 4) as u64;
            let batch_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("whole_sim_batch"),
                size: batch_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let params_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("whole_sim_params"),
                size: std::mem::size_of::<WholeSimParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            allocated += (gate_data.len() as u64) * 4 + batch_bytes + 64;

            let mut telemetry = ctx.telemetry_base(requested, allocated, budget_bytes);
            telemetry.upload_ms += upload_start.elapsed().as_secs_f64() * 1e3;

            Ok(Self {
                ctx,
                slabs,
                gate_buf,
                overflow_buf,
                batch_buf,
                params_buf,
                n_mapped,
                n_cells,
                n_storage,
                stride,
                threshold,
                batch_cap,
                batch_host: Vec::with_capacity(stride * batch_cap),
                batch_len: 0,
                batch_base_pos: 0,
                telemetry,
            })
        }

        pub fn push_profile(
            &mut self,
            position: usize,
            values: &[f32],
            storage: Option<&[f32]>,
        ) -> Result<(), MapError> {
            if self.n_mapped == 0 {
                return Ok(());
            }
            if values.len() != self.n_cells {
                return Err(MapError::Invalid(
                    "whole-simulation GPU cell count mismatch".into(),
                ));
            }
            match storage {
                Some(levels) if levels.len() != self.n_storage => {
                    return Err(MapError::Invalid(
                        "storage-area profile values length mismatch".into(),
                    ));
                }
                None if self.n_storage > 0 => {
                    return Err(MapError::Internal(
                        "storage-area profile values missing".into(),
                    ));
                }
                _ => {}
            }
            if self.batch_len == 0 {
                self.batch_base_pos = position as u32;
            }
            self.batch_host.extend_from_slice(values);
            if let Some(levels) = storage {
                self.batch_host.extend_from_slice(levels);
            }
            if self.n_cells + self.n_storage == 0 {
                self.batch_host.push(0.0);
            }
            self.batch_len += 1;
            if self.batch_len == self.batch_cap {
                self.flush_batch()?;
            }
            Ok(())
        }

        fn flush_batch(&mut self) -> Result<(), MapError> {
            if self.batch_len == 0 || self.slabs.is_empty() {
                return Ok(());
            }
            let t_up = Instant::now();
            self.ctx
                .queue
                .write_buffer(&self.batch_buf, 0, bytemuck::cast_slice(&self.batch_host));
            self.telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

            let t_cmp = Instant::now();
            let bgl = self.ctx.whole_sim_pipeline.get_bind_group_layout(0);
            for slab in &self.slabs {
                let (dx, dy) = dispatch_dims(slab.len);
                let params = WholeSimParams {
                    n_pixels: slab.len as u32,
                    n_cells: self.n_cells as u32,
                    stride: self.stride as u32,
                    batch_len: self.batch_len as u32,
                    base_pos: self.batch_base_pos,
                    threshold: self.threshold,
                    dispatch_x_threads: dx * WORKGROUP_SIZE,
                    _pad: 0,
                };
                self.ctx
                    .queue
                    .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));
                let bg = self
                    .ctx
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("whole_sim_bg"),
                        layout: &bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.params_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: slab.source_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: slab.ground_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: self.gate_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: self.batch_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: slab.acc_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 6,
                                resource: self.overflow_buf.as_entire_binding(),
                            },
                        ],
                    });
                let mut encoder =
                    self.ctx
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("whole_sim_enc"),
                        });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("whole_sim_pass"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.ctx.whole_sim_pipeline);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(dx, dy, 1);
                }
                self.ctx.queue.submit(Some(encoder.finish()));
                self.telemetry.dispatches += 1;
            }
            self.telemetry.compute_ms += t_cmp.elapsed().as_secs_f64() * 1e3;

            self.batch_host.clear();
            self.batch_len = 0;
            Ok(())
        }

        pub fn finish(mut self) -> Result<WholeSimOutput, MapError> {
            self.flush_batch()?;
            let mut first = Vec::with_capacity(self.n_mapped);
            let mut last = Vec::with_capacity(self.n_mapped);
            let mut count = Vec::with_capacity(self.n_mapped);
            let mut state = Vec::with_capacity(self.n_mapped);
            let mut equal = 0_u64;

            if !self.slabs.is_empty() {
                let t_rb = Instant::now();
                let ov: Vec<u32> = readback_buffer(
                    &self.ctx.device,
                    &self.ctx.queue,
                    &self.overflow_buf,
                    4,
                    "whole_sim_overflow_rb",
                )?;
                if ov.first().copied().unwrap_or(0) != 0 {
                    return Err(MapError::Invalid("float32 depth overflow".into()));
                }
                for slab in &self.slabs {
                    let raw: Vec<[u32; 4]> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.acc_buf,
                        (slab.len * 16) as u64,
                        "whole_sim_acc_rb",
                    )?;
                    for [f, l, c, se] in raw {
                        first.push(f);
                        last.push(l);
                        count.push(c);
                        state.push(se & 0x1ff);
                        equal += u64::from(se >> 9);
                    }
                }
                self.telemetry.readback_ms += t_rb.elapsed().as_secs_f64() * 1e3;
            }

            Ok(WholeSimOutput {
                first,
                last,
                count,
                state,
                equal,
                telemetry: self.telemetry,
            })
        }
    }

    // -----------------------------------------------------------------------
    // Kernel 2: Derived Products `reduce_max` (Resident Running Maxima on GPU)
    // -----------------------------------------------------------------------

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct DerivedMaxParams {
        n_pixels: u32,
        mask: u32, // bit 0: dv, bit 1: dv2, bit 2: froude
        gravity: f32,
        dispatch_x_threads: u32,
    }

    const DERIVED_MAX_DS_WGSL: &str = r#"
struct Params {
    n_pixels: u32,
    mask: u32,
    gravity: f32,
    dispatch_x_threads: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> depth: array<f32>;
@group(0) @binding(2) var<storage, read> velocity: array<f32>;
@group(0) @binding(3) var<storage, read_write> max_dv: array<f32>;
@group(0) @binding(4) var<storage, read_write> max_dv2: array<f32>;
@group(0) @binding(5) var<storage, read_write> max_froude: array<f32>;

fn is_nan_f32(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) > 0x7f800000u;
}

fn mul32x32(a: u32, b: u32) -> vec2<u32> {
    let a0 = a & 0xffffu;
    let a1 = a >> 16u;
    let b0 = b & 0xffffu;
    let b1 = b >> 16u;
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    let mid = (p00 >> 16u) + (p01 & 0xffffu) + (p10 & 0xffffu);
    let lo = (p00 & 0xffffu) | (mid << 16u);
    let hi = p11 + (p01 >> 16u) + (p10 >> 16u) + (mid >> 16u);
    return vec2<u32>(lo, hi);
}

fn mul64x32(a: vec2<u32>, b: u32) -> vec3<u32> {
    let p0 = mul32x32(a.x, b);
    let p1 = mul32x32(a.y, b);
    let w1 = p0.y + p1.x;
    let c1 = select(0u, 1u, w1 < p0.y);
    let w2 = p1.y + c1;
    return vec3<u32>(p0.x, w1, w2);
}

fn cmp96(a: vec3<u32>, b: vec3<u32>) -> i32 {
    if (a.z != b.z) { return select(-1, 1, a.z > b.z); }
    if (a.y != b.y) { return select(-1, 1, a.y > b.y); }
    if (a.x != b.x) { return select(-1, 1, a.x > b.x); }
    return 0;
}

fn shl96(v2: vec2<u32>, s: u32) -> vec3<u32> {
    if (s == 0u) {
        return vec3<u32>(v2.x, v2.y, 0u);
    }
    if (s < 32u) {
        let rs = 32u - s;
        return vec3<u32>(v2.x << s, (v2.y << s) | (v2.x >> rs), v2.y >> rs);
    }
    if (s == 32u) {
        return vec3<u32>(0u, v2.x, v2.y);
    }
    let k = s - 32u;
    let rk = 32u - k;
    return vec3<u32>(0u, v2.x << k, (v2.y << k) | (v2.x >> rk));
}

// Compare exact midpoint^2 * gd against exact v^2:
// returns -1 if mid < v/sqrt(gd), 0 if equal, +1 if mid > v/sqrt(gd).
fn cmp_mid_vs_exact(m25: u32, em: i32, mgd: u32, egd: i32, v2: vec2<u32>, ev2: i32) -> i32 {
    let e_lhs = 2 * em + egd;
    let shift = ev2 - e_lhs;
    if (shift < 0) {
        return 1;
    }
    if (shift >= 48) {
        return -1;
    }
    let m2 = mul32x32(m25, m25);
    let lhs = mul64x32(m2, mgd);
    let rhs = shl96(v2, u32(shift));
    return cmp96(lhs, rhs);
}

// Exact 0-ULP IEEE-754 f32 rounding of v / sqrt(g * d), immune to GPU fast-math.
// Provably bit-identical to (f64::from(v) / f64::from(g * d).sqrt()) as f32.
fn froude_ds(d: f32, v: f32, g: f32) -> f32 {
    let gd = g * d;
    let gd_bits = bitcast<u32>(gd);
    let gd_abs = gd_bits & 0x7fffffffu;
    if (gd_abs > 0x7f800000u || ((gd_bits & 0x80000000u) != 0u && gd_abs != 0u)) {
        return bitcast<f32>(0x7fc00000u);
    }
    let v_bits = bitcast<u32>(v);
    let v_sign = v_bits & 0x80000000u;
    let v_abs = v_bits & 0x7fffffffu;
    if (gd_abs == 0u) {
        if (v_abs == 0u) {
            return bitcast<f32>(0x7fc00000u);
        }
        return bitcast<f32>(v_sign | 0x7f800000u);
    }
    if (gd_abs == 0x7f800000u) {
        if (v_abs == 0x7f800000u) {
            return bitcast<f32>(0x7fc00000u);
        }
        return bitcast<f32>(v_sign);
    }
    if (v_abs == 0u || v_abs == 0x7f800000u) {
        return v;
    }

    // Decompose |v| = mv * 2^ev and gd = mgd * 2^egd (24-bit normalized mantissas).
    var mv: u32;
    var ev: i32;
    let v_exp = v_abs >> 23u;
    if (v_exp == 0u) {
        let lz = countLeadingZeros(v_abs) - 8u;
        mv = v_abs << lz;
        ev = -149 - i32(lz);
    } else {
        mv = (v_abs & 0x7fffffu) | 0x800000u;
        ev = i32(v_exp) - 150;
    }

    var mgd: u32;
    var egd: i32;
    let gd_exp = gd_abs >> 23u;
    if (gd_exp == 0u) {
        let lz = countLeadingZeros(gd_abs) - 8u;
        mgd = gd_abs << lz;
        egd = -149 - i32(lz);
    } else {
        mgd = (gd_abs & 0x7fffffu) | 0x800000u;
        egd = i32(gd_exp) - 150;
    }

    let av = bitcast<f32>(v_abs);
    var q_bits = bitcast<u32>(av / sqrt(gd)) & 0x7fffffffu;
    // Only refine normal finite estimates (subnormal/Inf extremes fall through cleanly).
    if (q_bits < 0x00800000u || q_bits >= 0x7f800000u) {
        return bitcast<f32>(q_bits | v_sign);
    }

    let v2 = mul32x32(mv, mv);
    let ev2 = 2 * ev;
    for (var iter: u32 = 0u; iter < 4u; iter = iter + 1u) {
        let q_exp = q_bits >> 23u;
        let mq = (q_bits & 0x7fffffu) | 0x800000u;
        let eq = i32(q_exp) - 150;

        // Upper midpoint: (2*mq + 1) * 2^(eq - 1)
        let c_hi = cmp_mid_vs_exact(mq * 2u + 1u, eq - 1, mgd, egd, v2, ev2);
        if (c_hi < 0 || (c_hi == 0 && (q_bits & 1u) != 0u)) {
            q_bits = q_bits + 1u;
            if (q_bits >= 0x7f800000u) { break; }
            continue;
        }
        // Lower midpoint: if mq == 2^23, half-step below is 1/4 ulp -> (4*mq - 1) * 2^(eq - 2)
        var m_lo: u32;
        var e_lo: i32;
        if (mq == 0x800000u) {
            m_lo = 0x1ffffffu;
            e_lo = eq - 2;
        } else {
            m_lo = mq * 2u - 1u;
            e_lo = eq - 1;
        }
        let c_lo = cmp_mid_vs_exact(m_lo, e_lo, mgd, egd, v2, ev2);
        if (c_lo > 0 || (c_lo == 0 && (q_bits & 1u) != 0u)) {
            q_bits = q_bits - 1u;
            if (q_bits < 0x00800000u) { break; }
            continue;
        }
        break;
    }
    return bitcast<f32>(q_bits | v_sign);
}

fn update_max(cur: f32, cand: f32) -> f32 {
    if (is_nan_f32(cand)) {
        return cur;
    }
    if (is_nan_f32(cur) || cand > cur) {
        return cand;
    }
    return cur;
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.y * params.dispatch_x_threads + gid.x;
    if (idx >= params.n_pixels) {
        return;
    }
    let d = depth[idx];
    let v = velocity[idx];
    if (is_nan_f32(d) || is_nan_f32(v)) {
        return;
    }
    let dv = d * v;
    if ((params.mask & 1u) != 0u) {
        max_dv[idx] = update_max(max_dv[idx], dv);
    }
    if ((params.mask & 2u) != 0u) {
        let dv2 = dv * v;
        max_dv2[idx] = update_max(max_dv2[idx], dv2);
    }
    if ((params.mask & 4u) != 0u) {
        let fr = froude_ds(d, v, params.gravity);
        max_froude[idx] = update_max(max_froude[idx], fr);
    }
}
"#;

    // Plain f32 Froude variant used ONLY for empirical Kill-Test 0C ULP auditing.
    const DERIVED_MAX_F32_WGSL: &str = r#"
struct Params {
    n_pixels: u32,
    mask: u32,
    gravity: f32,
    dispatch_x_threads: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> depth: array<f32>;
@group(0) @binding(2) var<storage, read> velocity: array<f32>;
@group(0) @binding(3) var<storage, read_write> max_dv: array<f32>;
@group(0) @binding(4) var<storage, read_write> max_dv2: array<f32>;
@group(0) @binding(5) var<storage, read_write> max_froude: array<f32>;

fn is_nan_f32(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) > 0x7f800000u;
}

fn update_max(cur: f32, cand: f32) -> f32 {
    if (is_nan_f32(cand)) {
        return cur;
    }
    if (is_nan_f32(cur) || cand > cur) {
        return cand;
    }
    return cur;
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.y * params.dispatch_x_threads + gid.x;
    if (idx >= params.n_pixels) {
        return;
    }
    let d = depth[idx];
    let v = velocity[idx];
    if (is_nan_f32(d) || is_nan_f32(v)) {
        return;
    }
    let dv = d * v;
    if ((params.mask & 1u) != 0u) {
        max_dv[idx] = update_max(max_dv[idx], dv);
    }
    if ((params.mask & 2u) != 0u) {
        max_dv2[idx] = update_max(max_dv2[idx], dv * v);
    }
    if ((params.mask & 4u) != 0u) {
        let fr = v / sqrt(params.gravity * d);
        max_froude[idx] = update_max(max_froude[idx], fr);
    }
}
"#;

    struct DerivedSlab {
        offset: usize,
        len: usize,
        depth_buf: wgpu::Buffer,
        vel_buf: wgpu::Buffer,
        max_dv_buf: wgpu::Buffer,
        max_dv2_buf: wgpu::Buffer,
        max_fr_buf: wgpu::Buffer,
    }

    /// Resident-output GPU session for `derived_products` `reduce_max`.
    pub struct DerivedMaxSession {
        ctx: &'static GpuContext,
        slabs: Vec<DerivedSlab>,
        params_buf: wgpu::Buffer,
        n_pixels: usize,
        mask: u32,
        dv_slot: Option<usize>,
        dv2_slot: Option<usize>,
        fr_slot: Option<usize>,
        n_products: usize,
        gravity: f32,
        use_f32_froude_audit: bool,
        telemetry: GpuTelemetry,
    }

    impl DerivedMaxSession {
        pub fn estimate_bytes(n_pixels: usize, names: &[String]) -> u64 {
            let n_out = names.len().max(1) as u64;
            // 2 input buffers (depth, vel) + n_out resident max buffers (4 B each)
            (n_pixels as u64)
                .saturating_mul((2 + n_out) * 4)
                .saturating_add(65536)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn new(
            requested: Accelerator,
            budget_bytes: u64,
            n_pixels: usize,
            names: &[String],
            gravity: f32,
        ) -> Result<Self, MapError> {
            Self::new_with_mode(requested, budget_bytes, n_pixels, names, gravity, false)
        }

        /// Internal constructor supporting the plain-f32 Froude audit pipeline for Kill-Test 0C.
        pub fn new_with_mode(
            requested: Accelerator,
            budget_bytes: u64,
            n_pixels: usize,
            names: &[String],
            gravity: f32,
            use_f32_froude_audit: bool,
        ) -> Result<Self, MapError> {
            let ctx = context().map_err(MapError::Unsupported)?;
            let mut dv_slot = None;
            let mut dv2_slot = None;
            let mut fr_slot = None;
            let mut mask = 0_u32;
            for (i, name) in names.iter().enumerate() {
                match name.as_str() {
                    "depth_x_velocity" if dv_slot.is_none() => {
                        dv_slot = Some(i);
                        mask |= 1;
                    }
                    "depth_x_velocity_squared" if dv2_slot.is_none() => {
                        dv2_slot = Some(i);
                        mask |= 2;
                    }
                    "froude" if fr_slot.is_none() => {
                        fr_slot = Some(i);
                        mask |= 4;
                    }
                    _ => {
                        return Err(MapError::Unsupported(format!(
                            "GPU derived_reduce_max unsupported or duplicate product: {name}"
                        )));
                    }
                }
            }

            let max_binding = ctx.limits.max_storage_buffer_binding_size;
            let slab_cap = ((max_binding / 4) as usize).clamp(1, DEFAULT_MAX_SLAB_PIXELS * 2);
            let t_up = Instant::now();
            let mut slabs = Vec::new();
            let mut offset = 0;
            let mut allocated = 0_u64;
            let dummy_nan = [f32::NAN];

            while offset < n_pixels {
                let len = (n_pixels - offset).min(slab_cap);
                let byte_len = (len * 4) as u64;
                let depth_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("derived_depth"),
                    size: byte_len,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let vel_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("derived_vel"),
                    size: byte_len,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                allocated += byte_len * 2;
                let make_out = |enabled: bool, label: &str, alloc: &mut u64| -> wgpu::Buffer {
                    if enabled {
                        let init = vec![f32::NAN; len];
                        *alloc += byte_len;
                        ctx.device
                            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                                label: Some(label),
                                contents: bytemuck::cast_slice(&init),
                                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                            })
                    } else {
                        ctx.device
                            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                                label: Some(label),
                                contents: bytemuck::cast_slice(&dummy_nan),
                                usage: wgpu::BufferUsages::STORAGE,
                            })
                    }
                };
                let max_dv_buf = make_out((mask & 1) != 0, "derived_max_dv", &mut allocated);
                let max_dv2_buf = make_out((mask & 2) != 0, "derived_max_dv2", &mut allocated);
                let max_fr_buf = make_out((mask & 4) != 0, "derived_max_fr", &mut allocated);
                slabs.push(DerivedSlab {
                    offset,
                    len,
                    depth_buf,
                    vel_buf,
                    max_dv_buf,
                    max_dv2_buf,
                    max_fr_buf,
                });
                offset += len;
            }
            let params_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("derived_params"),
                size: std::mem::size_of::<DerivedMaxParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut telemetry = ctx.telemetry_base(requested, allocated, budget_bytes);
            telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

            Ok(Self {
                ctx,
                slabs,
                params_buf,
                n_pixels,
                mask,
                dv_slot,
                dv2_slot,
                fr_slot,
                n_products: names.len(),
                gravity,
                use_f32_froude_audit,
                telemetry,
            })
        }

        pub fn push_step(&mut self, depth: &[f32], velocity: &[f32]) -> Result<(), MapError> {
            if depth.len() < self.n_pixels || velocity.len() < self.n_pixels {
                return Err(MapError::Internal(
                    "derived GPU input length mismatch".into(),
                ));
            }
            let pipeline = if self.use_f32_froude_audit {
                &self.ctx.derived_max_f32_pipeline
            } else {
                &self.ctx.derived_max_ds_pipeline
            };
            let bgl = pipeline.get_bind_group_layout(0);
            for slab in &self.slabs {
                let t_up = Instant::now();
                self.ctx.queue.write_buffer(
                    &slab.depth_buf,
                    0,
                    bytemuck::cast_slice(&depth[slab.offset..slab.offset + slab.len]),
                );
                self.ctx.queue.write_buffer(
                    &slab.vel_buf,
                    0,
                    bytemuck::cast_slice(&velocity[slab.offset..slab.offset + slab.len]),
                );
                let (dx, dy) = dispatch_dims(slab.len);
                let params = DerivedMaxParams {
                    n_pixels: slab.len as u32,
                    mask: self.mask,
                    gravity: self.gravity,
                    dispatch_x_threads: dx * WORKGROUP_SIZE,
                };
                self.ctx
                    .queue
                    .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));
                self.telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

                let t_cmp = Instant::now();
                let bg = self
                    .ctx
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("derived_bg"),
                        layout: &bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.params_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: slab.depth_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: slab.vel_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: slab.max_dv_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: slab.max_dv2_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: slab.max_fr_buf.as_entire_binding(),
                            },
                        ],
                    });
                let mut encoder =
                    self.ctx
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("derived_enc"),
                        });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("derived_pass"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(dx, dy, 1);
                }
                self.ctx.queue.submit(Some(encoder.finish()));
                self.telemetry.dispatches += 1;
                self.telemetry.compute_ms += t_cmp.elapsed().as_secs_f64() * 1e3;
            }
            Ok(())
        }

        pub fn finish(mut self) -> Result<(Vec<Vec<f32>>, GpuTelemetry), MapError> {
            let mut out = vec![vec![f32::NAN; self.n_pixels]; self.n_products];
            let t_rb = Instant::now();
            for slab in &self.slabs {
                let byte_len = (slab.len * 4) as u64;
                if let Some(slot) = self.dv_slot {
                    let vals: Vec<f32> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.max_dv_buf,
                        byte_len,
                        "derived_dv_rb",
                    )?;
                    out[slot][slab.offset..slab.offset + slab.len].copy_from_slice(&vals);
                }
                if let Some(slot) = self.dv2_slot {
                    let vals: Vec<f32> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.max_dv2_buf,
                        byte_len,
                        "derived_dv2_rb",
                    )?;
                    out[slot][slab.offset..slab.offset + slab.len].copy_from_slice(&vals);
                }
                if let Some(slot) = self.fr_slot {
                    let vals: Vec<f32> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.max_fr_buf,
                        byte_len,
                        "derived_fr_rb",
                    )?;
                    out[slot][slab.offset..slab.offset + slab.len].copy_from_slice(&vals);
                }
            }
            self.telemetry.readback_ms += t_rb.elapsed().as_secs_f64() * 1e3;
            Ok((out, self.telemetry))
        }
    }

    // -----------------------------------------------------------------------
    // Kernel 3: Resident-Terrain Horizontal Evaluation (0 ULP exact)
    // -----------------------------------------------------------------------

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct HorizontalParams {
        n_pixels: u32,
        use_threshold: u32,
        threshold: f32,
        dispatch_x_threads: u32,
    }

    const HORIZONTAL_WGSL: &str = r#"
struct Params {
    n_pixels: u32,
    use_threshold: u32,
    threshold: f32,
    dispatch_x_threads: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> owner: array<u32>;
@group(0) @binding(2) var<storage, read> ground: array<f32>;
@group(0) @binding(3) var<storage, read> cell_values: array<f32>;
@group(0) @binding(4) var<storage, read_write> depth_out: array<f32>;
@group(0) @binding(5) var<storage, read_write> wse_out: array<f32>;
@group(0) @binding(6) var<storage, read_write> overflow_flag: atomic<u32>;

fn is_finite_f32(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7f800000u) != 0x7f800000u;
}

fn is_nan_f32(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) > 0x7f800000u;
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.y * params.dispatch_x_threads + gid.x;
    if (idx >= params.n_pixels) {
        return;
    }
    let nan = bitcast<f32>(0x7fc00000u);
    let label = owner[idx];
    let g = ground[idx];
    if (label == 0u || !is_finite_f32(g)) {
        depth_out[idx] = nan;
        wse_out[idx] = nan;
        return;
    }
    let value = cell_values[label - 1u];
    if (is_nan_f32(value)) {
        depth_out[idx] = nan;
        wse_out[idx] = nan;
        return;
    }
    let delta = value - g;
    if ((bitcast<u32>(delta) & 0x7fffffffu) == 0x7f800000u) {
        atomicStore(&overflow_flag, 1u);
    }
    let visible = (value >= g + 0.001) && (params.use_threshold == 0u || delta > params.threshold);
    if (visible) {
        depth_out[idx] = delta;
        wse_out[idx] = value;
    } else {
        depth_out[idx] = nan;
        wse_out[idx] = nan;
    }
}
"#;

    struct HorizontalSlab {
        offset: usize,
        len: usize,
        owner_buf: wgpu::Buffer,
        ground_buf: wgpu::Buffer,
        depth_buf: wgpu::Buffer,
        wse_buf: wgpu::Buffer,
    }

    pub struct HorizontalSession {
        ctx: &'static GpuContext,
        slabs: Vec<HorizontalSlab>,
        values_buf: wgpu::Buffer,
        overflow_buf: wgpu::Buffer,
        params_buf: wgpu::Buffer,
        n_cells: usize,
        threshold: f32,
        telemetry: GpuTelemetry,
    }

    impl HorizontalSession {
        pub fn estimate_bytes(n_pixels: usize, n_cells: usize) -> u64 {
            // owner(4) + ground(4) + depth(4) + wse(4) + cell_values(4)
            (n_pixels as u64)
                .saturating_mul(16)
                .saturating_add((n_cells.max(1) as u64) * 4)
                .saturating_add(65536)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn new(
            requested: Accelerator,
            budget_bytes: u64,
            owner: &[u32],
            ground: &[f32],
            n_cells: usize,
            threshold: f32,
        ) -> Result<Self, MapError> {
            let ctx = context().map_err(MapError::Unsupported)?;
            let n_pixels = owner.len();
            assert_eq!(n_pixels, ground.len());
            let max_binding = ctx.limits.max_storage_buffer_binding_size;
            let values_bytes = (n_cells.max(1) as u64).saturating_mul(4);
            if values_bytes > max_binding {
                return Err(MapError::Unsupported(format!(
                    "horizontal GPU cell table ({values_bytes} B) exceeds device binding limit ({max_binding} B)"
                )));
            }
            let slab_cap = ((max_binding / 4) as usize).clamp(1, DEFAULT_MAX_SLAB_PIXELS * 2);

            let t_up = Instant::now();
            let mut slabs = Vec::new();
            let mut offset = 0;
            let mut allocated = 0_u64;
            while offset < n_pixels {
                let len = (n_pixels - offset).min(slab_cap);
                let byte_len = (len * 4) as u64;
                let owner_buf = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("horiz_owner"),
                        contents: bytemuck::cast_slice(&owner[offset..offset + len]),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                let ground_buf = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("horiz_ground"),
                        contents: bytemuck::cast_slice(&ground[offset..offset + len]),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                let depth_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("horiz_depth"),
                    size: byte_len,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                let wse_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("horiz_wse"),
                    size: byte_len,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                allocated += byte_len * 4;
                slabs.push(HorizontalSlab {
                    offset,
                    len,
                    owner_buf,
                    ground_buf,
                    depth_buf,
                    wse_buf,
                });
                offset += len;
            }
            let values_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("horiz_values"),
                size: (n_cells.max(1) * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let overflow_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("horiz_overflow"),
                    contents: bytemuck::cast_slice(&[0_u32]),
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST,
                });
            let params_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("horiz_params"),
                size: std::mem::size_of::<HorizontalParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            allocated += (n_cells.max(1) * 4) as u64 + 64;
            let mut telemetry = ctx.telemetry_base(requested, allocated, budget_bytes);
            telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

            Ok(Self {
                ctx,
                slabs,
                values_buf,
                overflow_buf,
                params_buf,
                n_cells,
                threshold,
                telemetry,
            })
        }

        pub fn evaluate(
            &mut self,
            values: &[f32],
            depth: &mut [f32],
            wse: &mut [f32],
        ) -> Result<(), MapError> {
            if values.len() != self.n_cells {
                return Err(MapError::Internal(
                    "horizontal GPU cell count mismatch".into(),
                ));
            }
            let t_up = Instant::now();
            self.ctx
                .queue
                .write_buffer(&self.values_buf, 0, bytemuck::cast_slice(values));
            self.ctx
                .queue
                .write_buffer(&self.overflow_buf, 0, bytemuck::cast_slice(&[0_u32]));
            self.telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

            let bgl = self.ctx.horizontal_pipeline.get_bind_group_layout(0);
            for slab in &self.slabs {
                let t_cmp = Instant::now();
                let (dx, dy) = dispatch_dims(slab.len);
                let params = HorizontalParams {
                    n_pixels: slab.len as u32,
                    use_threshold: u32::from(self.threshold > 0.0),
                    threshold: self.threshold,
                    dispatch_x_threads: dx * WORKGROUP_SIZE,
                };
                self.ctx
                    .queue
                    .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));
                let bg = self
                    .ctx
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("horiz_bg"),
                        layout: &bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.params_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: slab.owner_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: slab.ground_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: self.values_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: slab.depth_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: slab.wse_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 6,
                                resource: self.overflow_buf.as_entire_binding(),
                            },
                        ],
                    });
                let mut encoder =
                    self.ctx
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("horiz_enc"),
                        });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("horiz_pass"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.ctx.horizontal_pipeline);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(dx, dy, 1);
                }
                self.ctx.queue.submit(Some(encoder.finish()));
                self.telemetry.dispatches += 1;
                self.telemetry.compute_ms += t_cmp.elapsed().as_secs_f64() * 1e3;

                let t_rb = Instant::now();
                let byte_len = (slab.len * 4) as u64;
                let d_out: Vec<f32> = readback_buffer(
                    &self.ctx.device,
                    &self.ctx.queue,
                    &slab.depth_buf,
                    byte_len,
                    "horiz_depth_rb",
                )?;
                let w_out: Vec<f32> = readback_buffer(
                    &self.ctx.device,
                    &self.ctx.queue,
                    &slab.wse_buf,
                    byte_len,
                    "horiz_wse_rb",
                )?;
                depth[slab.offset..slab.offset + slab.len].copy_from_slice(&d_out);
                wse[slab.offset..slab.offset + slab.len].copy_from_slice(&w_out);
                self.telemetry.readback_ms += t_rb.elapsed().as_secs_f64() * 1e3;
            }
            let ov: Vec<u32> = readback_buffer(
                &self.ctx.device,
                &self.ctx.queue,
                &self.overflow_buf,
                4,
                "horiz_ov_rb",
            )?;
            if ov.first().copied().unwrap_or(0) != 0 {
                return Err(MapError::Invalid("float32 depth overflow".into()));
            }
            Ok(())
        }

        pub fn telemetry(&self) -> GpuTelemetry {
            self.telemetry.clone()
        }
    }

    // -----------------------------------------------------------------------
    // Kernel 4: Resident Plain-Corner Sloping + Velocity + Derived Reduce Max
    // -----------------------------------------------------------------------

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct SlopingDerivedParams {
        n_pixels: u32,
        n_cells: u32,
        batch_len: u32,
        mask: u32, // bit 0: dv, bit 1: dv2, bit 2: froude
        vel_weights_base: u32,
        wse_step_stride: u32,
        vel_base: u32,
        vel_step_stride: u32,
        tolerance: f32,
        gravity: f32,
        dispatch_x_threads: u32,
        zero_u32: u32,
    }

    const SLOPING_DERIVED_MAX_WGSL: &str = r#"
struct Params {
    n_pixels: u32,
    n_cells: u32,
    batch_len: u32,
    mask: u32,
    vel_weights_base: u32,
    wse_step_stride: u32,
    vel_base: u32,
    vel_step_stride: u32,
    tolerance: f32,
    gravity: f32,
    dispatch_x_threads: u32,
    zero_u32: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> pixel_meta: array<vec2<u32>>;
@group(0) @binding(2) var<storage, read> cell_meta: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> weights: array<f32>;
@group(0) @binding(4) var<storage, read> batch_cell_hdr: array<vec2<u32>>;
@group(0) @binding(5) var<storage, read> batch_scalars: array<f32>;
@group(0) @binding(6) var<storage, read_write> max_dv: array<f32>;
@group(0) @binding(7) var<storage, read_write> max_dv2: array<f32>;
@group(0) @binding(8) var<storage, read_write> max_froude: array<f32>;

fn is_nan_f32(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) > 0x7f800000u;
}

fn is_finite_f32(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) < 0x7f800000u;
}

// Runtime uniform XOR with zero prevents shader compilers (SPIR-V/DXIL/Metal)
// from contracting `a * b + c` into FMA, preserving exact IEEE-754 binary32
// separate-rounding (`0 ULP` parity with CPU scalar/SIMD).
fn no_fma_mul(a: f32, b: f32) -> f32 {
    return bitcast<f32>(bitcast<u32>(a * b) ^ params.zero_u32);
}

fn mul32x32(a: u32, b: u32) -> vec2<u32> {
    let a0 = a & 0xffffu;
    let a1 = a >> 16u;
    let b0 = b & 0xffffu;
    let b1 = b >> 16u;
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    let mid = (p00 >> 16u) + (p01 & 0xffffu) + (p10 & 0xffffu);
    let lo = (p00 & 0xffffu) | (mid << 16u);
    let hi = p11 + (p01 >> 16u) + (p10 >> 16u) + (mid >> 16u);
    return vec2<u32>(lo, hi);
}

fn mul64x32(a: vec2<u32>, b: u32) -> vec3<u32> {
    let p0 = mul32x32(a.x, b);
    let p1 = mul32x32(a.y, b);
    let w1 = p0.y + p1.x;
    let c1 = select(0u, 1u, w1 < p0.y);
    let w2 = p1.y + c1;
    return vec3<u32>(p0.x, w1, w2);
}

fn cmp64(a: vec2<u32>, b: vec2<u32>) -> i32 {
    if (a.y != b.y) { return select(-1, 1, a.y > b.y); }
    if (a.x != b.x) { return select(-1, 1, a.x > b.x); }
    return 0;
}

fn shl64_u32(v: u32, s: u32) -> vec2<u32> {
    if (s == 0u) {
        return vec2<u32>(v, 0u);
    }
    if (s < 32u) {
        return vec2<u32>(v << s, v >> (32u - s));
    }
    return vec2<u32>(0u, v << (s - 32u));
}

fn cmp_sqrt_mid(m25: u32, em: i32, ms: u32, es: i32) -> i32 {
    let shift = es - 2 * em;
    if (shift < 0) {
        return 1;
    }
    if (shift >= 40) {
        return -1;
    }
    let lhs = mul32x32(m25, m25);
    let rhs = shl64_u32(ms, u32(shift));
    return cmp64(lhs, rhs);
}

// Exact 0-ULP IEEE-754 f32 sqrt(s), provably bit-identical to f64::from(s).sqrt() as f32.
fn sqrt_f32_exact(s: f32) -> f32 {
    let s_bits = bitcast<u32>(s);
    let s_abs = s_bits & 0x7fffffffu;
    if (s_abs > 0x7f800000u || ((s_bits & 0x80000000u) != 0u && s_abs != 0u)) {
        return bitcast<f32>(0x7fc00000u);
    }
    if (s_abs == 0u || s_abs == 0x7f800000u) {
        return s;
    }
    var ms: u32;
    var es: i32;
    let s_exp = s_abs >> 23u;
    if (s_exp == 0u) {
        let lz = countLeadingZeros(s_abs) - 8u;
        ms = s_abs << lz;
        es = -149 - i32(lz);
    } else {
        ms = (s_abs & 0x7fffffu) | 0x800000u;
        es = i32(s_exp) - 150;
    }
    var q_bits = bitcast<u32>(sqrt(s)) & 0x7fffffffu;
    if (q_bits < 0x00800000u || q_bits >= 0x7f800000u) {
        return bitcast<f32>(q_bits);
    }
    for (var iter: u32 = 0u; iter < 4u; iter = iter + 1u) {
        let q_exp = q_bits >> 23u;
        let mq = (q_bits & 0x7fffffu) | 0x800000u;
        let eq = i32(q_exp) - 150;
        let c_hi = cmp_sqrt_mid(mq * 2u + 1u, eq - 1, ms, es);
        if (c_hi < 0 || (c_hi == 0 && (q_bits & 1u) != 0u)) {
            q_bits = q_bits + 1u;
            if (q_bits >= 0x7f800000u) { break; }
            continue;
        }
        var m_lo: u32;
        var e_lo: i32;
        if (mq == 0x800000u) {
            m_lo = 0x1ffffffu;
            e_lo = eq - 2;
        } else {
            m_lo = mq * 2u - 1u;
            e_lo = eq - 1;
        }
        let c_lo = cmp_sqrt_mid(m_lo, e_lo, ms, es);
        if (c_lo > 0 || (c_lo == 0 && (q_bits & 1u) != 0u)) {
            q_bits = q_bits - 1u;
            if (q_bits < 0x00800000u) { break; }
            continue;
        }
        break;
    }
    return bitcast<f32>(q_bits);
}

fn cmp96(a: vec3<u32>, b: vec3<u32>) -> i32 {
    if (a.z != b.z) { return select(-1, 1, a.z > b.z); }
    if (a.y != b.y) { return select(-1, 1, a.y > b.y); }
    if (a.x != b.x) { return select(-1, 1, a.x > b.x); }
    return 0;
}

fn shl96(v2: vec2<u32>, s: u32) -> vec3<u32> {
    if (s == 0u) {
        return vec3<u32>(v2.x, v2.y, 0u);
    }
    if (s < 32u) {
        let rs = 32u - s;
        return vec3<u32>(v2.x << s, (v2.y << s) | (v2.x >> rs), v2.y >> rs);
    }
    if (s == 32u) {
        return vec3<u32>(0u, v2.x, v2.y);
    }
    let k = s - 32u;
    let rk = 32u - k;
    return vec3<u32>(0u, v2.x << k, (v2.y << k) | (v2.x >> rk));
}

fn cmp_mid_vs_exact(m25: u32, em: i32, mgd: u32, egd: i32, v2: vec2<u32>, ev2: i32) -> i32 {
    let e_lhs = 2 * em + egd;
    let shift = ev2 - e_lhs;
    if (shift < 0) {
        return 1;
    }
    if (shift >= 48) {
        return -1;
    }
    let m2 = mul32x32(m25, m25);
    let lhs = mul64x32(m2, mgd);
    let rhs = shl96(v2, u32(shift));
    return cmp96(lhs, rhs);
}

fn froude_ds(d: f32, v: f32, g: f32) -> f32 {
    let gd = g * d;
    let gd_bits = bitcast<u32>(gd);
    let gd_abs = gd_bits & 0x7fffffffu;
    if (gd_abs > 0x7f800000u || ((gd_bits & 0x80000000u) != 0u && gd_abs != 0u)) {
        return bitcast<f32>(0x7fc00000u);
    }
    let v_bits = bitcast<u32>(v);
    let v_sign = v_bits & 0x80000000u;
    let v_abs = v_bits & 0x7fffffffu;
    if (gd_abs == 0u) {
        if (v_abs == 0u) {
            return bitcast<f32>(0x7fc00000u);
        }
        return bitcast<f32>(v_sign | 0x7f800000u);
    }
    if (gd_abs == 0x7f800000u) {
        if (v_abs == 0x7f800000u) {
            return bitcast<f32>(0x7fc00000u);
        }
        return bitcast<f32>(v_sign);
    }
    if (v_abs == 0u || v_abs == 0x7f800000u) {
        return v;
    }
    var mv: u32;
    var ev: i32;
    let v_exp = v_abs >> 23u;
    if (v_exp == 0u) {
        let lz = countLeadingZeros(v_abs) - 8u;
        mv = v_abs << lz;
        ev = -149 - i32(lz);
    } else {
        mv = (v_abs & 0x7fffffu) | 0x800000u;
        ev = i32(v_exp) - 150;
    }
    var mgd: u32;
    var egd: i32;
    let gd_exp = gd_abs >> 23u;
    if (gd_exp == 0u) {
        let lz = countLeadingZeros(gd_abs) - 8u;
        mgd = gd_abs << lz;
        egd = -149 - i32(lz);
    } else {
        mgd = (gd_abs & 0x7fffffu) | 0x800000u;
        egd = i32(gd_exp) - 150;
    }
    let av = bitcast<f32>(v_abs);
    var q_bits = bitcast<u32>(av / sqrt(gd)) & 0x7fffffffu;
    if (q_bits < 0x00800000u || q_bits >= 0x7f800000u) {
        return bitcast<f32>(q_bits | v_sign);
    }
    let v2 = mul32x32(mv, mv);
    let ev2 = 2 * ev;
    for (var iter: u32 = 0u; iter < 4u; iter = iter + 1u) {
        let q_exp = q_bits >> 23u;
        let mq = (q_bits & 0x7fffffu) | 0x800000u;
        let eq = i32(q_exp) - 150;
        let c_hi = cmp_mid_vs_exact(mq * 2u + 1u, eq - 1, mgd, egd, v2, ev2);
        if (c_hi < 0 || (c_hi == 0 && (q_bits & 1u) != 0u)) {
            q_bits = q_bits + 1u;
            if (q_bits >= 0x7f800000u) { break; }
            continue;
        }
        var m_lo: u32;
        var e_lo: i32;
        if (mq == 0x800000u) {
            m_lo = 0x1ffffffu;
            e_lo = eq - 2;
        } else {
            m_lo = mq * 2u - 1u;
            e_lo = eq - 1;
        }
        let c_lo = cmp_mid_vs_exact(m_lo, e_lo, mgd, egd, v2, ev2);
        if (c_lo > 0 || (c_lo == 0 && (q_bits & 1u) != 0u)) {
            q_bits = q_bits - 1u;
            if (q_bits < 0x00800000u) { break; }
            continue;
        }
        break;
    }
    return bitcast<f32>(q_bits | v_sign);
}

fn update_max(cur: f32, cand: f32) -> f32 {
    if (is_nan_f32(cand)) {
        return cur;
    }
    if (is_nan_f32(cur) || cand > cur) {
        return cand;
    }
    return cur;
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.y * params.dispatch_x_threads + gid.x;
    if (idx >= params.n_pixels) {
        return;
    }
    let pm = pixel_meta[idx];
    let local_c = pm.x;
    let ter = bitcast<f32>(pm.y);
    let cm = cell_meta[local_c];
    let cell_pix_off = cm.x;
    let cell_len = cm.y;
    let wse_w_off = cm.z;
    let corner_off = cm.w;
    let local_p = idx - cell_pix_off;
    let vel_w_off = params.vel_weights_base + 2u * wse_w_off;

    let ter_fin = is_finite_f32(ter);
    let ter_ok = ter_fin && (ter != -9999.0);
    let ter_plus_tol = ter + params.tolerance;

    var cur_dv = select(bitcast<f32>(0x7fc00000u), max_dv[idx], (params.mask & 1u) != 0u);
    var cur_dv2 = select(bitcast<f32>(0x7fc00000u), max_dv2[idx], (params.mask & 2u) != 0u);
    var cur_fr = select(bitcast<f32>(0x7fc00000u), max_froude[idx], (params.mask & 4u) != 0u);

    for (var b: u32 = 0u; b < params.batch_len; b = b + 1u) {
        let hdr = batch_cell_hdr[b * params.n_cells + local_c];
        let flags = hdr.x;
        if ((flags & 1u) == 0u || !ter_ok) {
            continue;
        }
        let n = (flags >> 8u) & 0xffffu;
        let is_horiz = (flags & 2u) != 0u;
        var depth: f32 = bitcast<f32>(0x7fc00000u);
        if (is_horiz) {
            let val = bitcast<f32>(hdr.y);
            if (is_finite_f32(val) && val != -9999.0 && val >= ter_plus_tol) {
                let d_cand = val - ter;
                if (is_finite_f32(d_cand)) {
                    depth = d_cand;
                }
            }
        } else if (n > 0u) {
            let c_base = b * params.wse_step_stride + corner_off;
            let anchor = batch_scalars[c_base];
            var delta: f32 = 0.0;
            var cnt: u32 = 0u;
            for (var k: u32 = 0u; k < n; k = k + 1u) {
                let diff = batch_scalars[c_base + k] - anchor;
                if (diff != -9999.0) {
                    cnt = cnt + 1u;
                    let w = weights[wse_w_off + k * cell_len + local_p];
                    let prod = no_fma_mul(w, diff);
                    delta = delta + prod;
                }
            }
            if (cnt > 0u) {
                let wse = delta + anchor;
                if (is_finite_f32(wse) && wse != -9999.0 && wse >= ter_plus_tol) {
                    depth = wse - ter;
                }
            }
        }
        if (is_nan_f32(depth) || depth <= 0.0 || n == 0u) {
            continue;
        }
        let m = n * 2u;
        let v_base = params.vel_base + b * params.vel_step_stride + corner_off * 4u;
        var vx: f32 = 0.0;
        var vy: f32 = 0.0;
        for (var k: u32 = 0u; k < m; k = k + 1u) {
            let w = weights[vel_w_off + k * cell_len + local_p];
            let nx = batch_scalars[v_base + k * 2u];
            let ny = batch_scalars[v_base + k * 2u + 1u];
            let px = no_fma_mul(nx, w);
            let py = no_fma_mul(ny, w);
            vx = vx + px;
            vy = vy + py;
        }
        let sq = no_fma_mul(vx, vx) + no_fma_mul(vy, vy);
        let vel = sqrt_f32_exact(sq);
        if (is_nan_f32(vel)) {
            continue;
        }
        let dv = depth * vel;
        if ((params.mask & 1u) != 0u) {
            cur_dv = update_max(cur_dv, dv);
        }
        if ((params.mask & 2u) != 0u) {
            cur_dv2 = update_max(cur_dv2, dv * vel);
        }
        if ((params.mask & 4u) != 0u) {
            cur_fr = update_max(cur_fr, froude_ds(depth, vel, params.gravity));
        }
    }

    if ((params.mask & 1u) != 0u) {
        max_dv[idx] = cur_dv;
    }
    if ((params.mask & 2u) != 0u) {
        max_dv2[idx] = cur_dv2;
    }
    if ((params.mask & 4u) != 0u) {
        max_froude[idx] = cur_fr;
    }
}
"#;

    struct SlopingDerivedSlab {
        cell_start: usize,
        cell_end: usize,
        pix_start: usize,
        pix_len: usize,
        wse_w_len: usize,
        corner_total: usize,
        pixel_meta_buf: wgpu::Buffer,
        cell_meta_buf: wgpu::Buffer,
        weights_buf: wgpu::Buffer,
        batch_hdr_buf: wgpu::Buffer,
        batch_scalars_buf: wgpu::Buffer,
        max_dv_buf: wgpu::Buffer,
        max_dv2_buf: wgpu::Buffer,
        max_froude_buf: wgpu::Buffer,
        pending_hdr: Vec<[u32; 2]>,
        pending_wse: Vec<f32>,
        pending_vel: Vec<f32>,
    }

    /// Resident GPU session for plain-corner sloping + velocity + derived `reduce_max`.
    /// Uploads owned pixels, terrain, and WSE/velocity SoA weights once at session start;
    /// streams only compact per-cell corner WSE and node velocity scalars per timestep.
    pub(crate) struct SlopingDerivedMaxSession {
        ctx: &'static GpuContext,
        slabs: Vec<SlopingDerivedSlab>,
        params_buf: wgpu::Buffer,
        owned_pixels: usize,
        product_order: Vec<String>,
        mask: u32,
        gravity: f32,
        tolerance: f32,
        batch_cap: usize,
        pending_steps: usize,
        telemetry: GpuTelemetry,
    }

    impl SlopingDerivedMaxSession {
        /// Estimate GPU VRAM footprint (resident geometry + accumulators + batch buffers).
        pub fn estimate_bytes(
            owned: &crate::sloping::OwnedCellWeights,
            n_products: usize,
            batch_cap: usize,
        ) -> u64 {
            let n_pix = owned.owned_pixels as u64;
            let n_cells = owned.owner_cells.len() as u64;
            let total_corners: u64 = owned.cell_corners.iter().map(|&n| u64::from(n)).sum();
            let weights_bytes = (owned.weights.len() as u64).saturating_mul(12); // wse (4) + vel (8)
            let pixel_meta = n_pix.saturating_mul(8);
            let cell_meta = n_cells.saturating_mul(16);
            let accum = n_pix.saturating_mul(4 * n_products.max(1) as u64);
            let batch_hdr = (batch_cap as u64).saturating_mul(n_cells.saturating_mul(8));
            let batch_scalars = (batch_cap as u64).saturating_mul(total_corners.saturating_mul(20)); // wse (4) + vel (16)
            weights_bytes
                .saturating_add(pixel_meta)
                .saturating_add(cell_meta)
                .saturating_add(accum)
                .saturating_add(batch_hdr)
                .saturating_add(batch_scalars)
                .saturating_add(65536)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn new(
            requested: Accelerator,
            budget_bytes: u64,
            owned: &crate::sloping::OwnedCellWeights,
            vel_weights: &crate::velocity::VelocityWeights,
            products: &[String],
            gravity: f32,
            tolerance: f32,
            batch_cap: usize,
        ) -> Result<Self, MapError> {
            let ctx = context().map_err(MapError::Unsupported)?;
            if ctx.sloping_derived_max_pipeline.is_none() {
                return Err(MapError::Unsupported(
                    "GPU adapter exposes fewer than 8 storage buffers per stage".into(),
                ));
            }
            if !vel_weights.all_cached() {
                return Err(MapError::Unsupported(
                    "resident GPU sloping requires fully cached velocity weights".into(),
                ));
            }
            let mut mask = 0_u32;
            for name in products {
                match name.as_str() {
                    "depth_x_velocity" => mask |= 1,
                    "depth_x_velocity_squared" => mask |= 2,
                    "froude" => mask |= 4,
                    other => {
                        return Err(MapError::Unsupported(format!(
                            "unknown derived product '{other}' for GPU sloping"
                        )));
                    }
                }
            }
            let batch_cap = batch_cap.clamp(1, 16);
            let max_binding = ctx.limits.max_storage_buffer_binding_size as usize;
            let max_wse_floats_per_slab = (max_binding / 12).max(1);
            let max_pix_per_slab = (max_binding / 8).clamp(1, DEFAULT_MAX_SLAB_PIXELS);

            let t_up = Instant::now();
            let n_cells = owned.owner_cells.len();
            let mut slabs = Vec::new();
            let mut allocated = 0_u64;
            let mut c_start = 0_usize;
            while c_start < n_cells {
                let pix_start = owned.cell_offsets[c_start] as usize;
                let w_start = owned.weight_offsets[c_start];
                let mut c_end = c_start;
                let mut corner_total = 0_usize;
                while c_end < n_cells {
                    let next_pix = owned.cell_offsets[c_end + 1] as usize - pix_start;
                    let next_w = owned.weight_offsets[c_end + 1] - w_start;
                    let next_corners = corner_total + owned.cell_corners[c_end] as usize;
                    let hdr_bytes = batch_cap * (c_end + 1 - c_start) * 8;
                    let scalar_bytes = batch_cap * next_corners * 20;
                    if c_end > c_start
                        && (next_pix > max_pix_per_slab
                            || next_w > max_wse_floats_per_slab
                            || hdr_bytes > max_binding
                            || scalar_bytes > max_binding)
                    {
                        break;
                    }
                    corner_total = next_corners;
                    c_end += 1;
                }
                let pix_end = owned.cell_offsets[c_end] as usize;
                let pix_len = pix_end - pix_start;
                let w_end = owned.weight_offsets[c_end];
                let wse_w_len = w_end - w_start;
                if pix_len == 0 {
                    c_start = c_end;
                    continue;
                }
                let slab_cells = c_end - c_start;
                let mut pixel_meta: Vec<[u32; 2]> = Vec::with_capacity(pix_len);
                let mut cell_meta: Vec<[u32; 4]> = Vec::with_capacity(slab_cells);
                let mut c_corner_off = 0_u32;
                for c in c_start..c_end {
                    let local_c = (c - c_start) as u32;
                    let p0 = owned.cell_offsets[c] as usize - pix_start;
                    let p1 = owned.cell_offsets[c + 1] as usize - pix_start;
                    let clen = (p1 - p0) as u32;
                    let w_off = (owned.weight_offsets[c] - w_start) as u32;
                    cell_meta.push([p0 as u32, clen, w_off, c_corner_off]);
                    c_corner_off += u32::from(owned.cell_corners[c]);
                    for p in owned.cell_offsets[c] as usize..owned.cell_offsets[c + 1] as usize {
                        pixel_meta.push([local_c, owned.terrain[p].to_bits()]);
                    }
                }
                let mut combined_weights = Vec::with_capacity(wse_w_len * 3);
                combined_weights.extend_from_slice(&owned.weights[w_start..w_end]);
                combined_weights.extend_from_slice(&vel_weights.weights[w_start * 2..w_end * 2]);
                if combined_weights.is_empty() {
                    combined_weights.push(0.0);
                }

                let pixel_meta_buf =
                    ctx.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("sloping_pixel_meta"),
                            contents: bytemuck::cast_slice(&pixel_meta),
                            usage: wgpu::BufferUsages::STORAGE,
                        });
                let cell_meta_buf =
                    ctx.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("sloping_cell_meta"),
                            contents: bytemuck::cast_slice(&cell_meta),
                            usage: wgpu::BufferUsages::STORAGE,
                        });
                let weights_buf =
                    ctx.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("sloping_weights"),
                            contents: bytemuck::cast_slice(&combined_weights),
                            usage: wgpu::BufferUsages::STORAGE,
                        });
                let hdr_bytes = (batch_cap * slab_cells.max(1) * 8) as u64;
                let batch_hdr_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("sloping_batch_hdr"),
                    size: hdr_bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let scalar_bytes = (batch_cap * corner_total.max(1) * 20) as u64;
                let batch_scalars_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("sloping_batch_scalars"),
                    size: scalar_bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });

                let nan_init = vec![f32::NAN; pix_len];
                let make_acc = |bit: u32, label: &str| -> (wgpu::Buffer, u64) {
                    if (mask & bit) != 0 {
                        let b = ctx
                            .device
                            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                                label: Some(label),
                                contents: bytemuck::cast_slice(&nan_init),
                                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                            });
                        (b, (pix_len * 4) as u64)
                    } else {
                        let b = ctx
                            .device
                            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                                label: Some(label),
                                contents: bytemuck::cast_slice(&[f32::NAN]),
                                usage: wgpu::BufferUsages::STORAGE,
                            });
                        (b, 4)
                    }
                };
                let (max_dv_buf, b_dv) = make_acc(1, "sloping_max_dv");
                let (max_dv2_buf, b_dv2) = make_acc(2, "sloping_max_dv2");
                let (max_froude_buf, b_fr) = make_acc(4, "sloping_max_froude");

                allocated += (pixel_meta.len() * 8) as u64
                    + (cell_meta.len() * 16) as u64
                    + (combined_weights.len() * 4) as u64
                    + hdr_bytes
                    + scalar_bytes
                    + b_dv
                    + b_dv2
                    + b_fr;

                slabs.push(SlopingDerivedSlab {
                    cell_start: c_start,
                    cell_end: c_end,
                    pix_start,
                    pix_len,
                    wse_w_len,
                    corner_total,
                    pixel_meta_buf,
                    cell_meta_buf,
                    weights_buf,
                    batch_hdr_buf,
                    batch_scalars_buf,
                    max_dv_buf,
                    max_dv2_buf,
                    max_froude_buf,
                    pending_hdr: Vec::with_capacity(batch_cap * slab_cells),
                    pending_wse: Vec::with_capacity(batch_cap * corner_total),
                    pending_vel: Vec::with_capacity(batch_cap * corner_total * 4),
                });
                c_start = c_end;
            }
            let params_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sloping_derived_params"),
                size: std::mem::size_of::<SlopingDerivedParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            allocated += std::mem::size_of::<SlopingDerivedParams>() as u64;
            let mut telemetry = ctx.telemetry_base(requested, allocated, budget_bytes);
            telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

            Ok(Self {
                ctx,
                slabs,
                params_buf,
                owned_pixels: owned.owned_pixels,
                product_order: products.to_vec(),
                mask,
                gravity,
                tolerance,
                batch_cap,
                pending_steps: 0,
                telemetry,
            })
        }

        #[allow(clippy::too_many_arguments)]
        pub fn push_step(
            &mut self,
            owned: &crate::sloping::OwnedCellWeights,
            meshes: &[crate::sloping::Mesh],
            stencils: &[Vec<Option<crate::sloping::CellStencil>>],
            prepared: &[crate::sloping::PreparedProfile],
            nodes: &[crate::velocity::Nodes],
            horiz_cell_values: Option<&[Vec<f32>]>,
        ) -> Result<(), MapError> {
            let t_pack = Instant::now();
            for slab in &mut self.slabs {
                for c in slab.cell_start..slab.cell_end {
                    let [m, cell] = owned.owner_cells[c];
                    let n = owned.cell_corners[c] as usize;
                    let (wet, is_horiz, horiz_val) = if let Some(cv) = horiz_cell_values {
                        let v = cv[m][cell];
                        let w = !v.is_nan() && v > meshes[m].cells[cell].minimum + 0.001_f32;
                        (w, true, v)
                    } else {
                        let w = prepared[m].is_wet(cell);
                        match prepared[m].horizontal(cell) {
                            Some(hv) => (w, true, hv),
                            None => (w, false, 0.0_f32),
                        }
                    };
                    let flags = u32::from(wet) | (u32::from(is_horiz) << 1) | ((n as u32) << 8);
                    slab.pending_hdr.push([flags, horiz_val.to_bits()]);
                    if n > 0 {
                        if wet && !is_horiz {
                            let lv = prepared[m].local_values(cell);
                            if lv.len() == n {
                                slab.pending_wse.extend_from_slice(lv);
                            } else {
                                slab.pending_wse.resize(slab.pending_wse.len() + n, 0.0);
                            }
                        } else {
                            slab.pending_wse.resize(slab.pending_wse.len() + n, 0.0);
                        }
                        if wet {
                            if let Some(stencil) = &stencils[m][cell] {
                                for [vertex, slot] in stencil.corner_slots() {
                                    let v = nodes[m].corners[vertex][slot];
                                    slab.pending_vel.push(v[0]);
                                    slab.pending_vel.push(v[1]);
                                }
                                for f in stencil.face_ids() {
                                    let v = nodes[m].faces[f]
                                        [usize::from(meshes[m].faces[f].cells[0] != cell)];
                                    slab.pending_vel.push(v[0]);
                                    slab.pending_vel.push(v[1]);
                                }
                            } else {
                                slab.pending_vel.resize(slab.pending_vel.len() + n * 4, 0.0);
                            }
                        } else {
                            slab.pending_vel.resize(slab.pending_vel.len() + n * 4, 0.0);
                        }
                    }
                }
            }
            self.pending_steps += 1;
            self.telemetry.upload_ms += t_pack.elapsed().as_secs_f64() * 1e3;
            if self.pending_steps >= self.batch_cap {
                self.flush_batch()?;
            }
            Ok(())
        }

        fn flush_batch(&mut self) -> Result<(), MapError> {
            if self.pending_steps == 0 {
                return Ok(());
            }
            let pipeline = self.ctx.sloping_derived_max_pipeline.as_ref().unwrap();
            let bgl = pipeline.get_bind_group_layout(0);
            let batch_len = self.pending_steps as u32;
            let mut scalars_scratch = Vec::new();
            for slab in &mut self.slabs {
                let t_up = Instant::now();
                self.ctx.queue.write_buffer(
                    &slab.batch_hdr_buf,
                    0,
                    bytemuck::cast_slice(&slab.pending_hdr),
                );
                scalars_scratch.clear();
                scalars_scratch.extend_from_slice(&slab.pending_wse);
                let vel_base = scalars_scratch.len() as u32;
                scalars_scratch.extend_from_slice(&slab.pending_vel);
                if !scalars_scratch.is_empty() {
                    self.ctx.queue.write_buffer(
                        &slab.batch_scalars_buf,
                        0,
                        bytemuck::cast_slice(&scalars_scratch),
                    );
                }
                self.telemetry.upload_ms += t_up.elapsed().as_secs_f64() * 1e3;

                let t_cmp = Instant::now();
                let (dx, dy) = dispatch_dims(slab.pix_len);
                let params = SlopingDerivedParams {
                    n_pixels: slab.pix_len as u32,
                    n_cells: (slab.cell_end - slab.cell_start) as u32,
                    batch_len,
                    mask: self.mask,
                    vel_weights_base: slab.wse_w_len as u32,
                    wse_step_stride: slab.corner_total as u32,
                    vel_base,
                    vel_step_stride: (slab.corner_total * 4) as u32,
                    tolerance: self.tolerance,
                    gravity: self.gravity,
                    dispatch_x_threads: dx * WORKGROUP_SIZE,
                    zero_u32: 0,
                };
                self.ctx
                    .queue
                    .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));
                let bg = self
                    .ctx
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("sloping_derived_bg"),
                        layout: &bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.params_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: slab.pixel_meta_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: slab.cell_meta_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: slab.weights_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: slab.batch_hdr_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: slab.batch_scalars_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 6,
                                resource: slab.max_dv_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 7,
                                resource: slab.max_dv2_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 8,
                                resource: slab.max_froude_buf.as_entire_binding(),
                            },
                        ],
                    });
                let mut encoder =
                    self.ctx
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("sloping_derived_enc"),
                        });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("sloping_derived_pass"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(dx, dy, 1);
                }
                self.ctx.queue.submit(Some(encoder.finish()));
                self.telemetry.dispatches += 1;
                self.telemetry.compute_ms += t_cmp.elapsed().as_secs_f64() * 1e3;

                slab.pending_hdr.clear();
                slab.pending_wse.clear();
                slab.pending_vel.clear();
            }
            self.pending_steps = 0;
            Ok(())
        }

        pub fn finish(mut self) -> Result<(Vec<Vec<f32>>, GpuTelemetry), MapError> {
            self.flush_batch()?;
            let t_rb = Instant::now();
            let mut dv = if (self.mask & 1) != 0 {
                vec![f32::NAN; self.owned_pixels]
            } else {
                Vec::new()
            };
            let mut dv2 = if (self.mask & 2) != 0 {
                vec![f32::NAN; self.owned_pixels]
            } else {
                Vec::new()
            };
            let mut fr = if (self.mask & 4) != 0 {
                vec![f32::NAN; self.owned_pixels]
            } else {
                Vec::new()
            };
            for slab in &self.slabs {
                let bytes = (slab.pix_len * 4) as u64;
                if (self.mask & 1) != 0 {
                    let part: Vec<f32> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.max_dv_buf,
                        bytes,
                        "sloping_dv_rb",
                    )?;
                    dv[slab.pix_start..slab.pix_start + slab.pix_len].copy_from_slice(&part);
                }
                if (self.mask & 2) != 0 {
                    let part: Vec<f32> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.max_dv2_buf,
                        bytes,
                        "sloping_dv2_rb",
                    )?;
                    dv2[slab.pix_start..slab.pix_start + slab.pix_len].copy_from_slice(&part);
                }
                if (self.mask & 4) != 0 {
                    let part: Vec<f32> = readback_buffer(
                        &self.ctx.device,
                        &self.ctx.queue,
                        &slab.max_froude_buf,
                        bytes,
                        "sloping_fr_rb",
                    )?;
                    fr[slab.pix_start..slab.pix_start + slab.pix_len].copy_from_slice(&part);
                }
            }
            self.telemetry.readback_ms += t_rb.elapsed().as_secs_f64() * 1e3;

            let mut out = Vec::with_capacity(self.product_order.len());
            for name in &self.product_order {
                match name.as_str() {
                    "depth_x_velocity" => out.push(dv.clone()),
                    "depth_x_velocity_squared" => out.push(dv2.clone()),
                    "froude" => out.push(fr.clone()),
                    _ => unreachable!(),
                }
            }
            Ok((out, self.telemetry))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_default_accelerator_never_fails() {
        assert_eq!(Accelerator::default(), Accelerator::Cpu);
        let (use_gpu, budget, reason) =
            admit_budget(Accelerator::Cpu, None, 64 << 20, 10 << 20, 10 << 20, true).unwrap();
        assert!(!use_gpu);
        assert_eq!(budget, 0);
        assert!(reason.is_none());
    }

    #[cfg(not(feature = "gpu"))]
    #[test]
    fn gpu_strict_refused_without_feature() {
        let err = admit_budget(
            Accelerator::GpuStrict,
            None,
            256 << 20,
            10 << 20,
            10 << 20,
            true,
        )
        .unwrap_err();
        assert!(matches!(err, MapError::Unsupported(_)));
        let (use_gpu, _, reason) =
            admit_budget(Accelerator::Auto, None, 256 << 20, 10 << 20, 10 << 20, true).unwrap();
        assert!(!use_gpu);
        assert!(reason.is_some());
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_whole_sim_matches_cpu_bit_for_bit() {
        let caps = capabilities();
        if caps["available"] != true {
            return;
        }
        let n_cells = 64;
        let n_storage = 4;
        let n_2d = 4096;
        let n_sa = 512;
        let n_mapped = n_2d + n_sa;
        let n_times = 40;
        let threshold = 0.5_f32;
        let gate: Vec<f32> = (0..n_cells)
            .map(|c| 10.0 + (c % 5) as f32 * 0.25 + threshold)
            .collect();
        let mut source = Vec::with_capacity(n_mapped);
        let mut ground = Vec::with_capacity(n_mapped);
        for i in 0..n_2d {
            source.push((i % n_cells) as u32);
            ground.push(10.0 + ((i * 17) % 100) as f32 * 0.05);
        }
        for i in 0..n_sa {
            source.push((i % n_storage) as u32);
            ground.push(10.5 + ((i * 13) % 80) as f32 * 0.04);
        }
        let mut cpu_first = vec![u32::MAX; n_mapped];
        let mut cpu_last = vec![u32::MAX; n_mapped];
        let mut cpu_count = vec![0_u32; n_mapped];
        let mut cpu_state = vec![0_u32; n_mapped];
        let mut cpu_eq = 0_u64;

        let mut session = WholeSimSession::new(
            Accelerator::GpuStrict,
            128 << 20,
            &source,
            &ground,
            &gate,
            n_2d,
            n_cells,
            n_storage,
            threshold,
            n_times,
        )
        .unwrap();

        for t in 0..n_times {
            let wave = ((t as f32) * 0.25).sin() * 2.5;
            let vals: Vec<f32> = (0..n_cells)
                .map(|c| {
                    if (t + c) % 19 == 0 {
                        f32::NAN
                    } else if (t + c) % 11 == 0 {
                        // Exact threshold-equal hit
                        ground[c] + threshold
                    } else {
                        12.0 + wave + (c % 7) as f32 * 0.1
                    }
                })
                .collect();
            let sa_vals: Vec<f32> = (0..n_storage)
                .map(|s| 11.8 + wave + s as f32 * 0.2)
                .collect();
            cpu_eq += crate::simd::whole_sim_step_2d_chunk(
                &source[..n_2d],
                &ground[..n_2d],
                &vals,
                &gate,
                t as u32,
                threshold,
                &mut cpu_first[..n_2d],
                &mut cpu_last[..n_2d],
                &mut cpu_count[..n_2d],
                &mut cpu_state[..n_2d],
            )
            .unwrap();
            cpu_eq += crate::simd::whole_sim_step_storage_chunk(
                &source[n_2d..],
                &ground[n_2d..],
                &sa_vals,
                t as u32,
                threshold,
                &mut cpu_first[n_2d..],
                &mut cpu_last[n_2d..],
                &mut cpu_count[n_2d..],
                &mut cpu_state[n_2d..],
            )
            .unwrap();
            session.push_profile(t, &vals, Some(&sa_vals)).unwrap();
        }
        let gpu = session.finish().unwrap();
        assert_eq!(gpu.first, cpu_first);
        assert_eq!(gpu.last, cpu_last);
        assert_eq!(gpu.count, cpu_count);
        assert_eq!(gpu.state, cpu_state);
        assert_eq!(gpu.equal, cpu_eq);
        assert_eq!(gpu.telemetry.executed, "gpu");
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_derived_reduce_max_matches_cpu_and_audits_froude_ulps() {
        let caps = capabilities();
        if caps["available"] != true {
            return;
        }
        let n = 65_536;
        let steps = 12;
        let gravity = 32.174_f32;
        let names = vec![
            "depth_x_velocity".to_string(),
            "depth_x_velocity_squared".to_string(),
            "froude".to_string(),
        ];
        let mut cpu_dv = vec![f32::NAN; n];
        let mut cpu_dv2 = vec![f32::NAN; n];
        let mut cpu_fr = vec![f32::NAN; n];
        let mut session =
            DerivedMaxSession::new(Accelerator::GpuStrict, 128 << 20, n, &names, gravity).unwrap();

        for s in 0..steps {
            let mut d = vec![f32::NAN; n];
            let mut v = vec![f32::NAN; n];
            for i in 0..n {
                if (i + s) % 9 != 0 {
                    d[i] = 0.002
                        + ((i.wrapping_mul(1103515245).wrapping_add(s * 97)) % 10000) as f32
                            * 0.0037;
                    v[i] =
                        ((i.wrapping_mul(2654435761).wrapping_add(s * 31)) % 10000) as f32 * 0.0021;
                }
            }
            crate::simd::accumulate_derived_max_fused_chunk(
                &d,
                &v,
                gravity,
                Some(&mut cpu_dv),
                Some(&mut cpu_dv2),
                Some(&mut cpu_fr),
            );
            session.push_step(&d, &v).unwrap();
        }
        let (gpu, _tel) = session.finish().unwrap();
        // depth_x_velocity and depth_x_velocity_squared must be 0 ULP exact bit-for-bit!
        for i in 0..n {
            assert_eq!(
                gpu[0][i].is_nan(),
                cpu_dv[i].is_nan(),
                "dv nan mismatch at {i}"
            );
            if !cpu_dv[i].is_nan() {
                assert_eq!(
                    gpu[0][i].to_bits(),
                    cpu_dv[i].to_bits(),
                    "dv bit mismatch at {i}"
                );
            }
            assert_eq!(
                gpu[1][i].is_nan(),
                cpu_dv2[i].is_nan(),
                "dv2 nan mismatch at {i}"
            );
            if !cpu_dv2[i].is_nan() {
                assert_eq!(
                    gpu[1][i].to_bits(),
                    cpu_dv2[i].to_bits(),
                    "dv2 bit mismatch at {i}"
                );
            }
            assert_eq!(
                gpu[2][i].is_nan(),
                cpu_fr[i].is_nan(),
                "froude nan mismatch at {i}"
            );
            if !cpu_fr[i].is_nan() {
                let ulp = gpu[2][i].to_bits().abs_diff(cpu_fr[i].to_bits());
                assert_eq!(
                    ulp, 0,
                    "double-single froude mismatch at {i}: gpu={} cpu={} ulp={ulp}",
                    gpu[2][i], cpu_fr[i]
                );
            }
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_horizontal_eval_matches_cpu_bit_for_bit() {
        let caps = capabilities();
        if caps["available"] != true {
            return;
        }
        let n = 8192;
        let n_cells = 64;
        let owner: Vec<u32> = (0..n)
            .map(|i| {
                if i % 7 == 0 {
                    0
                } else {
                    (i % n_cells) as u32 + 1
                }
            })
            .collect();
        let ground: Vec<f32> = (0..n)
            .map(|i| {
                if i % 13 == 0 {
                    f32::NAN
                } else {
                    10.0 + (i % 50) as f32 * 0.1
                }
            })
            .collect();
        let values: Vec<f32> = (0..n_cells)
            .map(|c| {
                if c % 9 == 0 {
                    f32::NAN
                } else {
                    12.5 + (c % 5) as f32 * 0.2
                }
            })
            .collect();
        let mut cpu_d = vec![f32::NAN; n];
        let mut cpu_w = vec![f32::NAN; n];
        crate::simd::horizontal_eval_chunk(&owner, &ground, &values, 0.25, &mut cpu_d, &mut cpu_w)
            .unwrap();

        let mut session = HorizontalSession::new(
            Accelerator::GpuStrict,
            64 << 20,
            &owner,
            &ground,
            n_cells,
            0.25,
        )
        .unwrap();
        let mut gpu_d = vec![f32::NAN; n];
        let mut gpu_w = vec![f32::NAN; n];
        session.evaluate(&values, &mut gpu_d, &mut gpu_w).unwrap();
        for i in 0..n {
            assert_eq!(gpu_d[i].is_nan(), cpu_d[i].is_nan());
            if !cpu_d[i].is_nan() {
                assert_eq!(gpu_d[i].to_bits(), cpu_d[i].to_bits());
                assert_eq!(gpu_w[i].to_bits(), cpu_w[i].to_bits());
            }
        }
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn gpu_sloping_derived_max_matches_cpu_bit_for_bit() {
        let caps = capabilities();
        if caps["available"] != true {
            return;
        }
        use crate::{sloping, velocity};
        // 2x2 unit square mesh (4 physical cells, 12 faces, 9 vertices).
        let mut cells = Vec::new();
        for _ in 0..4 {
            cells.push(sloping::Cell {
                minimum: 0.0,
                virtual_cell: false,
            });
        }
        // Build vertices (3x3 grid) and faces.
        let vid = |c: usize, r: usize| r * 3 + c;
        let mut face_defs: Vec<([usize; 2], [usize; 2], f32, [f32; 2], bool)> = Vec::new();
        // Vertical faces (normal +x)
        for r in 0..2 {
            for c in 0..3 {
                let left = if c == 0 { None } else { Some(r * 2 + (c - 1)) };
                let right = if c == 2 { None } else { Some(r * 2 + c) };
                let (ca, cb, perim) = match (left, right) {
                    (Some(a), Some(b)) => (a, b, false),
                    (Some(a), None) => {
                        let v_idx = cells.len();
                        cells.push(sloping::Cell {
                            minimum: 0.0,
                            virtual_cell: true,
                        });
                        (a, v_idx, true)
                    }
                    (None, Some(b)) => {
                        let v_idx = cells.len();
                        cells.push(sloping::Cell {
                            minimum: 0.0,
                            virtual_cell: true,
                        });
                        (b, v_idx, true)
                    }
                    (None, None) => unreachable!(),
                };
                face_defs.push(([ca, cb], [vid(c, r), vid(c, r + 1)], 1.0, [1.0, 0.0], perim));
            }
        }
        // Horizontal faces (normal +y)
        for r in 0..3 {
            for c in 0..2 {
                let bot = if r == 0 { None } else { Some((r - 1) * 2 + c) };
                let top = if r == 2 { None } else { Some(r * 2 + c) };
                let (ca, cb, perim) = match (bot, top) {
                    (Some(a), Some(b)) => (a, b, false),
                    (Some(a), None) => {
                        let v_idx = cells.len();
                        cells.push(sloping::Cell {
                            minimum: 0.0,
                            virtual_cell: true,
                        });
                        (a, v_idx, true)
                    }
                    (None, Some(b)) => {
                        let v_idx = cells.len();
                        cells.push(sloping::Cell {
                            minimum: 0.0,
                            virtual_cell: true,
                        });
                        (b, v_idx, true)
                    }
                    (None, None) => unreachable!(),
                };
                face_defs.push(([ca, cb], [vid(c, r), vid(c + 1, r)], 1.0, [0.0, 1.0], perim));
            }
        }
        let mut faces = Vec::new();
        let mut normals = Vec::new();
        let mut vert_faces: Vec<Vec<usize>> = vec![Vec::new(); 9];
        let mut cell_faces: Vec<Vec<usize>> = vec![Vec::new(); cells.len()];
        for (fi, &(fc, fv, len, n, perim)) in face_defs.iter().enumerate() {
            let p0 = [(fv[0] % 3) as f64, (fv[0] / 3) as f64];
            let p1 = [(fv[1] % 3) as f64, (fv[1] / 3) as f64];
            faces.push(sloping::Face {
                cells: fc,
                vertices: fv,
                application: [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5],
                minimum: 0.0,
                perimeter: perim,
            });
            normals.push(velocity::FaceNormal {
                normal: n,
                length: len,
            });
            vert_faces[fv[0]].push(fi);
            vert_faces[fv[1]].push(fi);
            cell_faces[fc[0]].push(fi);
            if !cells[fc[1]].virtual_cell {
                cell_faces[fc[1]].push(fi);
            }
        }
        // Order each physical cell's faces CCW around the cell center.
        for c_idx in 0..4 {
            let cx = (c_idx % 2) as f64 + 0.5;
            let cy = (c_idx / 2) as f64 + 0.5;
            cell_faces[c_idx].sort_by(|&a, &b| {
                let ang = |fi: usize| {
                    let ap = faces[fi].application;
                    (ap[1] - cy).atan2(ap[0] - cx)
                };
                ang(a).total_cmp(&ang(b))
            });
        }
        let mut corners = Vec::new();
        for (vi, vf) in vert_faces.into_iter().enumerate() {
            let pt = [(vi % 3) as f64, (vi / 3) as f64];
            // Sort incident faces CCW by angle of far endpoint.
            let mut ordered = vf;
            ordered.sort_by(|&a, &b| {
                let ang = |fi: usize| {
                    let fv = faces[fi].vertices;
                    let other = if fv[0] == vi { fv[1] } else { fv[0] };
                    let op = [(other % 3) as f64, (other / 3) as f64];
                    (op[1] - pt[1]).atan2(op[0] - pt[0])
                };
                ang(a).total_cmp(&ang(b))
            });
            let k = ordered.len();
            let ccw: Vec<usize> = (0..k).map(|i| (i + 1) % k).collect();
            let cw: Vec<usize> = (0..k).map(|i| (i + k - 1) % k).collect();
            corners.push(sloping::Corner {
                point: pt,
                faces: ordered,
                ccw,
                cw,
            });
        }
        let mesh = sloping::Mesh {
            cells,
            faces,
            corners,
        };
        let mut stencils = sloping::prepare_stencils(&mesh, &cell_faces).unwrap();
        for c_idx in 0..4 {
            let cx = (c_idx % 2) as f64 + 0.5;
            let cy = (c_idx / 2) as f64 + 0.5;
            if let Some(st) = stencils[c_idx].as_mut() {
                let x0 = (c_idx % 2) as f64;
                let y0 = (c_idx / 2) as f64;
                st.physical_ring = vec![
                    [x0, y0],
                    [x0 + 1.0, y0],
                    [x0 + 1.0, y0 + 1.0],
                    [x0, y0 + 1.0],
                    [x0, y0],
                ];
                let _ = (cx, cy);
            }
        }
        let width = 32;
        let height = 32;
        let transform = [0.0, 2.0 / width as f64, 0.0, 2.0, 0.0, -2.0 / height as f64];
        let mut owner = vec![0_u32; width * height];
        let mut terrain = vec![0.0_f32; width * height];
        for r in 0..height {
            for c in 0..width {
                let x = transform[0] + (c as f64 + 0.5) * transform[1];
                let y = transform[3] + (r as f64 + 0.5) * transform[5];
                let cx = if x < 1.0 { 0 } else { 1 };
                let cy = if y < 1.0 { 0 } else { 1 };
                owner[r * width + c] = (cy * 2 + cx + 1) as u32;
                terrain[r * width + c] = 0.25 + ((r * 7 + c * 11) % 23) as f32 * 0.08;
            }
        }
        let owner_cells = vec![[0, 0], [0, 1], [0, 2], [0, 3]];
        let window = sloping::RasterWindow::new(
            transform,
            [32, 32],
            [width, height],
            transform,
            &owner,
            &terrain,
            &owner_cells,
        );
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let owned =
            sloping::OwnedCellWeights::prepare(std::slice::from_ref(&stencils), &window, &pool)
                .unwrap();
        let vel_cache =
            velocity::VelocityMeshCache::prepare(&mesh, &stencils, &normals, &pool).unwrap();
        let vel_weights = velocity::VelocityWeights::prepare(
            std::slice::from_ref(&mesh),
            std::slice::from_ref(&stencils),
            &window,
            &owned,
            [width, height],
            &pool,
        )
        .unwrap();

        let products: Vec<String> = velocity::DERIVED.iter().map(|s| (*s).to_string()).collect();
        let gravity = 32.174_f32;
        let mut gpu_session = SlopingDerivedMaxSession::new(
            Accelerator::GpuStrict,
            64 << 20,
            &owned,
            &vel_weights,
            &products,
            gravity,
            0.001,
            3,
        )
        .unwrap();
        let mut cpu_max = vec![vec![f32::NAN; width * height]; 3];

        for step in 0..7 {
            let mut wse = vec![0.0_f32; mesh.cells.len()];
            for c in 0..4 {
                wse[c] = 0.8 + step as f32 * 0.35 + c as f32 * 0.21;
            }
            let fv: Vec<f32> = (0..mesh.faces.len())
                .map(|f| ((step + f) % 5) as f32 * 0.7 - 1.1)
                .collect();
            let (prep, fw) = sloping::prepare_profile_with_faces(
                &mesh,
                &stencils,
                &wse,
                0.001,
                &pool,
                sloping::Options::default(),
            )
            .unwrap();
            let (mut d_cpu, mut w_cpu) = sloping::render_profile(
                std::slice::from_ref(&stencils),
                std::slice::from_ref(&prep),
                &window,
                0.001,
                &pool,
            )
            .unwrap();
            crate::finalize::apply(&mut d_cpu, &mut w_cpu, &pool);
            let v_cpu = velocity::render_on_source_grid(
                &[(&mesh, &stencils, &wse, &normals, &fv)],
                &window,
                &d_cpu,
                &pool,
                [width, height],
            )
            .unwrap();
            velocity::accumulate_derived_max_in_pool(
                &products,
                &d_cpu,
                &v_cpu,
                gravity,
                &mut cpu_max,
                &pool,
            )
            .unwrap();

            let nodes =
                velocity::reconstruct_cached(&mesh, &vel_cache, &fw, &normals, &fv, &pool).unwrap();
            gpu_session
                .push_step(
                    &owned,
                    std::slice::from_ref(&mesh),
                    std::slice::from_ref(&stencils),
                    std::slice::from_ref(&prep),
                    std::slice::from_ref(&nodes),
                    None,
                )
                .unwrap();
        }
        let (gpu_owned_max, telem) = gpu_session.finish().unwrap();
        assert_eq!(telem.executed, "gpu");
        assert!(telem.dispatches >= 3);
        for p_idx in 0..3 {
            let gpu_full = owned.scatter_to_window(&gpu_owned_max[p_idx], f32::NAN);
            for i in 0..width * height {
                assert_eq!(
                    gpu_full[i].is_nan(),
                    cpu_max[p_idx][i].is_nan(),
                    "mask diff prod={p_idx} px={i}"
                );
                if !cpu_max[p_idx][i].is_nan() {
                    assert_eq!(
                        gpu_full[i].to_bits(),
                        cpu_max[p_idx][i].to_bits(),
                        "bit diff prod={p_idx} px={i}: gpu={} cpu={}",
                        gpu_full[i],
                        cpu_max[p_idx][i]
                    );
                }
            }
        }
    }
}
