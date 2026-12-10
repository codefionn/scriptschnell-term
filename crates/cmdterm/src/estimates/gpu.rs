//! The forward pass of [`super::bert`] in wgpu compute shaders. The CPU
//! sums the input embeddings and pools the output; the GPU runs the six
//! layers in one submission: per layer the query, key and value matrix, the
//! attention of all heads, the output matrix with its residual and norm,
//! and the feed-forward block with its own.

use super::bert::{FFN, HEADS, HIDDEN, LAYERS, MAX_TOKENS, Weights};
use wgpu::util::DeviceExt;

const COMMON: &str = r#"
struct Dims { rows: u32, a: u32, b: u32, c: u32 }
@group(0) @binding(0) var<uniform> dims: Dims;
"#;

/// `y = x . w^T + b`, with GELU when `shape.gelu` is set.
const MATMUL: &str = r#"
struct Shape { n: u32, k: u32, gelu: u32, pad: u32 }
@group(0) @binding(1) var<uniform> shape: Shape;
@group(0) @binding(2) var<storage, read> x: array<f32>;
@group(0) @binding(3) var<storage, read> w: array<f32>;
@group(0) @binding(4) var<storage, read> b: array<f32>;
@group(0) @binding(5) var<storage, read_write> y: array<f32>;

// Abramowitz and Stegun 7.1.26, as the CPU pass computes it.
fn erf(v: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.3275911 * abs(v));
    let poly = ((((1.0614054 * t - 1.453152) * t + 1.4214138) * t - 0.28449674) * t + 0.2548296) * t;
    let r = 1.0 - poly * exp(-v * v);
    return select(r, -r, v < 0.0);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let col = id.x;
    let row = id.y;
    if (col >= shape.n || row >= dims.rows) {
        return;
    }
    let xo = row * shape.k;
    let wo = col * shape.k;
    var acc = 0.0;
    for (var i = 0u; i < shape.k; i = i + 1u) {
        acc = acc + x[xo + i] * w[wo + i];
    }
    acc = acc + b[col];
    if (shape.gelu != 0u) {
        acc = 0.5 * acc * (1.0 + erf(acc * 0.70710678));
    }
    y[row * shape.n + col] = acc;
}
"#;

/// One thread per token and head: softmax of its scores, times the values.
const ATTENTION: &str = r#"
@group(0) @binding(1) var<storage, read> qkv: array<f32>;
@group(0) @binding(2) var<storage, read_write> ctx: array<f32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    let h = id.y;
    if (i >= dims.rows || h >= 12u) {
        return;
    }
    let q = i * 1152u + h * 32u;
    var top = -3.0e38;
    for (var j = 0u; j < dims.rows; j = j + 1u) {
        let k = j * 1152u + 384u + h * 32u;
        var s = 0.0;
        for (var d = 0u; d < 32u; d = d + 1u) {
            s = s + qkv[q + d] * qkv[k + d];
        }
        top = max(top, s * 0.17677669);
    }
    var acc: array<f32, 32>;
    var sum = 0.0;
    for (var j = 0u; j < dims.rows; j = j + 1u) {
        let k = j * 1152u + 384u + h * 32u;
        var s = 0.0;
        for (var d = 0u; d < 32u; d = d + 1u) {
            s = s + qkv[q + d] * qkv[k + d];
        }
        let e = exp(s * 0.17677669 - top);
        sum = sum + e;
        let v = j * 1152u + 768u + h * 32u;
        for (var d = 0u; d < 32u; d = d + 1u) {
            acc[d] = acc[d] + e * qkv[v + d];
        }
    }
    let o = i * 384u + h * 32u;
    for (var d = 0u; d < 32u; d = d + 1u) {
        ctx[o + d] = acc[d] / sum;
    }
}
"#;

/// One thread per token: `y = norm(a + r) * g + beta`.
const ADD_NORM: &str = r#"
@group(0) @binding(1) var<storage, read> a: array<f32>;
@group(0) @binding(2) var<storage, read> r: array<f32>;
@group(0) @binding(3) var<storage, read> g: array<f32>;
@group(0) @binding(4) var<storage, read> beta: array<f32>;
@group(0) @binding(5) var<storage, read_write> y: array<f32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let row = id.x;
    if (row >= dims.rows) {
        return;
    }
    let o = row * 384u;
    var mean = 0.0;
    for (var d = 0u; d < 384u; d = d + 1u) {
        mean = mean + a[o + d] + r[o + d];
    }
    mean = mean / 384.0;
    var var_ = 0.0;
    for (var d = 0u; d < 384u; d = d + 1u) {
        let v = a[o + d] + r[o + d] - mean;
        var_ = var_ + v * v;
    }
    let inv = 1.0 / sqrt(var_ / 384.0 + 1e-12);
    for (var d = 0u; d < 384u; d = d + 1u) {
        y[o + d] = (a[o + d] + r[o + d] - mean) * inv * g[d] + beta[d];
    }
}
"#;

enum Step {
    Matmul(wgpu::BindGroup, u32),
    Attention(wgpu::BindGroup),
    AddNorm(wgpu::BindGroup),
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The adapter's name, for the settings page.
    pub name: String,
    matmul: wgpu::ComputePipeline,
    attention: wgpu::ComputePipeline,
    add_norm: wgpu::ComputePipeline,
    dims: wgpu::Buffer,
    /// The hidden state: the input of the first layer, the output of each.
    hidden: wgpu::Buffer,
    staging: wgpu::Buffer,
    steps: Vec<Step>,
}

impl Gpu {
    /// Uploads `weights` to a hardware GPU. Software adapters such as
    /// llvmpipe are refused: the CPU pass is faster than they are.
    pub fn new(weights: &Weights) -> Result<Self, String> {
        Self::open(weights, false)
    }

    /// [`Self::new`], which tests also let run on a software adapter.
    pub fn open(weights: &Weights, software: bool) -> Result<Self, String> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU: {e}"))?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu && !software {
            return Err(format!("{} is a software renderer", info.name));
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("cmdterm.estimates"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        }))
        .map_err(|e| format!("{}: {e}", info.name))?;
        // A validation error would panic by default; it fails the pass instead.
        device.on_uncaptured_error(std::sync::Arc::new(|error| {
            eprintln!("scriptschnell-term: estimates GPU error: {error}");
        }));
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let gpu = Self::build(device, queue, info.name, weights);
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(format!("GPU setup failed: {error}"));
        }
        Ok(gpu)
    }

    fn build(device: wgpu::Device, queue: wgpu::Queue, name: String, w: &Weights) -> Self {
        let pipeline = |label: &str, source: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{COMMON}{source}").into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let matmul = pipeline("estimates.matmul", MATMUL);
        let attention = pipeline("estimates.attention", ATTENTION);
        let add_norm = pipeline("estimates.add_norm", ADD_NORM);
        let storage = |len: usize, extra: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: (len * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE | extra,
                mapped_at_creation: false,
            })
        };
        let upload = |values: &[f32]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: &f32_bytes(values),
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let uniform = |values: [u32; 4], extra: wgpu::BufferUsages| {
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: &bytes,
                usage: wgpu::BufferUsages::UNIFORM | extra,
            })
        };
        let dims = uniform([0; 4], wgpu::BufferUsages::COPY_DST);
        let none = wgpu::BufferUsages::empty();
        let hidden = storage(
            MAX_TOKENS * HIDDEN,
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        );
        let qkv = storage(MAX_TOKENS * 3 * HIDDEN, none);
        let ctx = storage(MAX_TOKENS * HIDDEN, none);
        let attn_out = storage(MAX_TOKENS * HIDDEN, none);
        let h1 = storage(MAX_TOKENS * HIDDEN, none);
        let ffn = storage(MAX_TOKENS * FFN, none);
        let ffn_out = storage(MAX_TOKENS * HIDDEN, none);
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (MAX_TOKENS * HIDDEN * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let h = HIDDEN as u32;
        let qkv_shape = uniform([3 * h, h, 0, 0], none);
        let out_shape = uniform([h, h, 0, 0], none);
        let ffn1_shape = uniform([FFN as u32, h, 1, 0], none);
        let ffn2_shape = uniform([h, FFN as u32, 0, 0], none);
        let group = |pipeline: &wgpu::ComputePipeline, buffers: &[&wgpu::Buffer]| {
            let entries: Vec<wgpu::BindGroupEntry> = buffers
                .iter()
                .enumerate()
                .map(|(i, buffer)| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: buffer.as_entire_binding(),
                })
                .collect();
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        let mut steps = Vec::with_capacity(LAYERS * 7);
        for layer in &w.layers {
            let (qkv_w, qkv_b) = (upload(&layer.qkv_w), upload(&layer.qkv_b));
            let (out_w, out_b) = (upload(&layer.out_w), upload(&layer.out_b));
            let (ln1_g, ln1_b) = (upload(&layer.ln1_g), upload(&layer.ln1_b));
            let (ffn1_w, ffn1_b) = (upload(&layer.ffn1_w), upload(&layer.ffn1_b));
            let (ffn2_w, ffn2_b) = (upload(&layer.ffn2_w), upload(&layer.ffn2_b));
            let (ln2_g, ln2_b) = (upload(&layer.ln2_g), upload(&layer.ln2_b));
            steps.push(Step::Matmul(
                group(&matmul, &[&dims, &qkv_shape, &hidden, &qkv_w, &qkv_b, &qkv]),
                3 * h,
            ));
            steps.push(Step::Attention(group(&attention, &[&dims, &qkv, &ctx])));
            steps.push(Step::Matmul(
                group(
                    &matmul,
                    &[&dims, &out_shape, &ctx, &out_w, &out_b, &attn_out],
                ),
                h,
            ));
            steps.push(Step::AddNorm(group(
                &add_norm,
                &[&dims, &attn_out, &hidden, &ln1_g, &ln1_b, &h1],
            )));
            steps.push(Step::Matmul(
                group(&matmul, &[&dims, &ffn1_shape, &h1, &ffn1_w, &ffn1_b, &ffn]),
                FFN as u32,
            ));
            steps.push(Step::Matmul(
                group(
                    &matmul,
                    &[&dims, &ffn2_shape, &ffn, &ffn2_w, &ffn2_b, &ffn_out],
                ),
                h,
            ));
            steps.push(Step::AddNorm(group(
                &add_norm,
                &[&dims, &ffn_out, &h1, &ln2_g, &ln2_b, &hidden],
            )));
        }
        Self {
            device,
            queue,
            name,
            matmul,
            attention,
            add_norm,
            dims,
            hidden,
            staging,
            steps,
        }
    }

    /// The sentence embedding of `ids`.
    pub fn forward(&self, weights: &Weights, ids: &[u32]) -> Result<Vec<f32>, String> {
        let rows = ids.len().clamp(1, MAX_TOKENS);
        let input = weights.embed(&ids[..rows.min(ids.len())]);
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue
            .write_buffer(&self.dims, 0, &dims_bytes(rows as u32));
        self.queue.write_buffer(&self.hidden, 0, &f32_bytes(&input));
        let mut encoder = (self.device).create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            let groups = |n: u32| n.div_ceil(64);
            for step in &self.steps {
                match step {
                    Step::Matmul(bind, n) => {
                        pass.set_pipeline(&self.matmul);
                        pass.set_bind_group(0, bind, &[]);
                        pass.dispatch_workgroups(groups(*n), rows as u32, 1);
                    }
                    Step::Attention(bind) => {
                        pass.set_pipeline(&self.attention);
                        pass.set_bind_group(0, bind, &[]);
                        pass.dispatch_workgroups(groups(rows as u32), HEADS as u32, 1);
                    }
                    Step::AddNorm(bind) => {
                        pass.set_pipeline(&self.add_norm);
                        pass.set_bind_group(0, bind, &[]);
                        pass.dispatch_workgroups(groups(rows as u32), 1, 1);
                    }
                }
            }
        }
        let size = (rows * HIDDEN * 4) as u64;
        encoder.copy_buffer_to_buffer(&self.hidden, 0, &self.staging, 0, size);
        self.queue.submit([encoder.finish()]);
        let slice = self.staging.slice(..size);
        let (send, receive) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .map_err(|e| format!("GPU: {e}"))?;
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(format!("GPU: {error}"));
        }
        receive
            .try_recv()
            .map_err(|_| "GPU: the result never arrived".to_owned())?
            .map_err(|e| format!("GPU: {e}"))?;
        let hidden: Vec<f32> = {
            let bytes = slice.get_mapped_range().map_err(|e| format!("GPU: {e}"))?;
            bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        };
        self.staging.unmap();
        Ok(super::bert::pool(&hidden, rows))
    }
}

fn dims_bytes(rows: u32) -> Vec<u8> {
    [rows, 0, 0, 0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
