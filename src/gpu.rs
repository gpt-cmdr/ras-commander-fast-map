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
                "horizontal_eval"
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
}
