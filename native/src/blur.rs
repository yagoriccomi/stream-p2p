//! Ticket 17 / 07-blur option (c): blurred 1/4 copy of each preview frame, on the same wgpu
//! device and queue as Slint (no extra frame, no CPU copy). `backdrop-filter: blur(16px)` at full
//! size is sigma ~16 px; at 1/4 that is sigma 4, done as 2 separable passes (horizontal while
//! downsampling, then vertical). One output texture per pool slot, so it flips with `video`.
use slint::wgpu_30::wgpu;

pub const DIV: u32 = 4;

const WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// Gaussian sigma 4 in output texels, 9 taps of 2 texels (bilinear does the in-between).
fn blur(pos: vec4<f32>, dir: vec2<f32>, out_size: vec2<f32>) -> vec4<f32> {
    let uv = pos.xy / out_size;
    let step = dir / out_size;
    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var k = -4; k <= 4; k++) {
        let x = f32(k) * 2.0;
        let w = exp(-x * x / 32.0);
        acc += textureSampleLevel(src, smp, uv + step * x, 0.0) * w;
        wsum += w;
    }
    return vec4<f32>((acc / wsum).rgb, 1.0);
}

@group(0) @binding(2) var<uniform> out_size: vec2<f32>;
@fragment fn fs_h(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> { return blur(p, vec2<f32>(1.0, 0.0), out_size); }
@fragment fn fs_v(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> { return blur(p, vec2<f32>(0.0, 1.0), out_size); }
"#;

pub struct Blur {
    device: wgpu::Device,
    queue: wgpu::Queue,
    h: wgpu::RenderPipeline,
    v: wgpu::RenderPipeline,
    tmp: wgpu::TextureView,
    first: Vec<wgpu::BindGroup>, // per slot: pool texture -> tmp
    second: wgpu::BindGroup,     // tmp -> out
    outs: Vec<wgpu::TextureView>,
    pub images: Vec<slint::Image>,
}

impl Blur {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, pool: &[wgpu::Texture], w: u32, h: u32) -> Self {
        let size = wgpu::Extent3d { width: w / DIV, height: h / DIV, depth_or_array_layers: 1 };
        let fmt = wgpu::TextureFormat::Rgba8Unorm;
        let mk = |label| {
            device.create_texture(&wgpu::TextureDescriptor { label: Some(label), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: fmt, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[] })
        };
        let tmp = mk("blur-tmp").create_view(&Default::default());
        let outs_t: Vec<wgpu::Texture> = pool.iter().map(|_| mk("blur-out")).collect();
        let outs = outs_t.iter().map(|t| t.create_view(&Default::default())).collect();
        let images = outs_t.into_iter().map(|t| slint::Image::try_from(t).expect("textura do blur no Slint")).collect();
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("blur"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let ub = device.create_buffer(&wgpu::BufferDescriptor { label: Some("blur-size"), size: 8, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let s = [size.width as f32, size.height as f32];
        queue.write_buffer(&ub, 0, &[s[0].to_le_bytes(), s[1].to_le_bytes()].concat());
        let pipe = |entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("blur"),
                layout: None,
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some(entry), compilation_options: Default::default(), targets: &[Some(fmt.into())] }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let (hp, vp) = (pipe("fs_h"), pipe("fs_v"));
        let bind = |p: &wgpu::RenderPipeline, view: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &p.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: ub.as_entire_binding() },
                ],
            })
        };
        let first = pool.iter().map(|t| bind(&hp, &t.create_view(&Default::default()))).collect();
        let second = bind(&vp, &tmp);
        Blur { device: device.clone(), queue: queue.clone(), h: hp, v: vp, tmp, first, second, outs, images }
    }

    /// Blur pool slot `k` into `images[k]`. Call on the UI thread after the queue waited for the writer.
    pub fn run(&self, k: usize) {
        let mut enc = self.device.create_command_encoder(&Default::default());
        for (pipe, bg, dst) in [(&self.h, &self.first[k], &self.tmp), (&self.v, &self.second, &self.outs[k])] {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: dst, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                ..Default::default()
            });
            rp.set_pipeline(pipe);
            rp.set_bind_group(0, bg, &[]);
            rp.draw(0..3, 0..1);
        }
        self.queue.submit([enc.finish()]);
    }
}
