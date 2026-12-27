use std::borrow::Cow;
use std::num::NonZeroU64;

use slint::Image;
use slint::wgpu_30::wgpu;
use voxa_core::frame::I420Frame;

const I420_TO_RGBA_WGSL: &str = r#"
struct Uniforms {
    mirror: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var tex_y: texture_2d<f32>;
@group(0) @binding(1) var tex_u: texture_2d<f32>;
@group(0) @binding(2) var tex_v: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;
@group(0) @binding(4) var<uniform> params: Uniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = select(-1.0, 3.0, vid == 1u);
    let y = select(-1.0, 3.0, vid == 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let u_coord = select(in.uv.x, 1.0 - in.uv.x, params.mirror != 0u);
    let uv = vec2<f32>(u_coord, in.uv.y);

    let y_raw = textureSample(tex_y, samp, uv).r;
    let u_raw = textureSample(tex_u, samp, uv).r;
    let v_raw = textureSample(tex_v, samp, uv).r;

    let y = (y_raw - 16.0 / 255.0) * (255.0 / 219.0);
    let u = (u_raw - 128.0 / 255.0) * (255.0 / 224.0);
    let v = (v_raw - 128.0 / 255.0) * (255.0 / 224.0);

    let r = clamp(y + 1.402 * v, 0.0, 1.0);
    let g = clamp(y - 0.344136 * u - 0.714136 * v, 0.0, 1.0);
    let b = clamp(y + 1.772 * u, 0.0, 1.0);

    return vec4<f32>(r, g, b, 1.0);
}
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoTarget {
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GpuBackendInfo {
    pub label: String,
    pub detail: String,
    pub accelerated: bool,
}

pub(crate) fn format_wgpu_backend_info(info: &wgpu::AdapterInfo) -> GpuBackendInfo {
    let backend = match info.backend {
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Dx12 => "DX12",
        wgpu::Backend::Gl => "OpenGL",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "Noop",
    };
    let is_hw = matches!(
        info.device_type,
        wgpu::DeviceType::DiscreteGpu
            | wgpu::DeviceType::IntegratedGpu
            | wgpu::DeviceType::VirtualGpu
    );
    let label = if is_hw {
        format!("{backend} · WGSL I420")
    } else {
        format!("{backend} (CPU) · WGSL I420")
    };
    let trimmed_name = info.name.trim();
    let detail = if trimmed_name.is_empty() {
        label.clone()
    } else {
        format!("{backend} ({trimmed_name}) · WGSL I420")
    };
    GpuBackendInfo {
        label,
        detail,
        accelerated: is_hw,
    }
}

pub(crate) fn format_fallback_backend_info(renderer: &str) -> GpuBackendInfo {
    GpuBackendInfo {
        label: format!("{renderer} · CPU I420"),
        detail: format!("{renderer} · CPU I420 (回退路径)"),
        accelerated: false,
    }
}

pub(crate) fn mirror_rgb8_in_place(pixels: &mut [u8], width: u32, height: u32) {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = match w.checked_mul(3) {
        Some(value) => value,
        None => return,
    };
    let Some(expected_len) = row_bytes.checked_mul(h) else {
        return;
    };
    if w < 2 || pixels.len() < expected_len {
        return;
    }

    for row in pixels[..expected_len].chunks_exact_mut(row_bytes) {
        let mut left = 0usize;
        let mut right = w - 1;
        while left < right {
            let l = left * 3;
            let r = right * 3;
            row.swap(l, r);
            row.swap(l + 1, r + 1);
            row.swap(l + 2, r + 2);
            left += 1;
            right -= 1;
        }
    }
}

struct VideoStreamTarget {
    width: u32,
    height: u32,
    y_tex: wgpu::Texture,
    u_tex: wgpu::Texture,
    v_tex: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    // Ping-pong two distinct output textures so Slint's Image PartialEq always detects new frames
    // and FemtoVG never samples a texture while the conversion pass writes into it.
    outputs: [wgpu::Texture; 2],
    output_views: [wgpu::TextureView; 2],
    next_output: usize,
}

pub(crate) struct GpuVideoPipeline {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: GpuBackendInfo,
    bind_group_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    local_uniform: wgpu::Buffer,
    remote_uniform: wgpu::Buffer,
    local_target: Option<VideoStreamTarget>,
    remote_target: Option<VideoStreamTarget>,
}

impl GpuVideoPipeline {
    pub(crate) fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let info = format_wgpu_backend_info(&device.adapter_info());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("voxa-i420-to-rgba"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(I420_TO_RGBA_WGSL)),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("voxa-i420-bgl"),
            entries: &[
                texture_binding_entry(0),
                texture_binding_entry(1),
                texture_binding_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(16),
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("voxa-i420-pipeline-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("voxa-i420-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    // Use non-sRGB Rgba8Unorm so BT.601 gamma-encoded RGB is not double-encoded.
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("voxa-i420-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let local_uniform = create_mirror_uniform(&device, &queue, "voxa-i420-local-uniform", true);
        let remote_uniform =
            create_mirror_uniform(&device, &queue, "voxa-i420-remote-uniform", false);

        Self {
            device,
            queue,
            info,
            bind_group_layout,
            pipeline,
            sampler,
            local_uniform,
            remote_uniform,
            local_target: None,
            remote_target: None,
        }
    }

    pub(crate) fn info(&self) -> &GpuBackendInfo {
        &self.info
    }

    pub(crate) fn render_frame(
        &mut self,
        target: VideoTarget,
        frame: &I420Frame,
    ) -> Result<Image, String> {
        let width = frame.width;
        let height = frame.height;
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(format!(
                "I420 frame dimensions must be non-zero even numbers, got {width}x{height}"
            ));
        }

        let (slot, uniform, label) = match target {
            VideoTarget::Local => (&mut self.local_target, &self.local_uniform, "local"),
            VideoTarget::Remote => (&mut self.remote_target, &self.remote_uniform, "remote"),
        };

        let recreate = slot
            .as_ref()
            .is_none_or(|existing| existing.width != width || existing.height != height);
        if recreate {
            *slot = Some(create_stream_target(
                &self.device,
                &self.bind_group_layout,
                &self.sampler,
                uniform,
                width,
                height,
                label,
            ));
        }

        let stream = slot.as_mut().expect("stream target initialized");
        let cw = width / 2;
        let ch = height / 2;
        write_plane(&self.queue, &stream.y_tex, &frame.y, width, height);
        write_plane(&self.queue, &stream.u_tex, &frame.u, cw, ch);
        write_plane(&self.queue, &stream.v_tex, &frame.v, cw, ch);

        let idx = stream.next_output;
        stream.next_output ^= 1;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("voxa-i420-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("voxa-i420-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &stream.output_views[idx],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &stream.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));

        Image::try_from(stream.outputs[idx].clone()).map_err(|err| err.to_string())
    }

    pub(crate) fn clear(&mut self, target: VideoTarget) {
        match target {
            VideoTarget::Local => self.local_target = None,
            VideoTarget::Remote => self.remote_target = None,
        }
    }
}

fn texture_binding_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn create_mirror_uniform(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    mirror: bool,
) -> wgpu::Buffer {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut bytes = [0u8; 16];
    let flag: u32 = u32::from(mirror);
    bytes[..4].copy_from_slice(&flag.to_le_bytes());
    queue.write_buffer(&buffer, 0, &bytes);
    buffer
}

fn create_plane_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn create_output_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn create_stream_target(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    uniform: &wgpu::Buffer,
    width: u32,
    height: u32,
    label: &str,
) -> VideoStreamTarget {
    let cw = width / 2;
    let ch = height / 2;
    let y_tex = create_plane_texture(device, width, height, &format!("voxa-{label}-y"));
    let u_tex = create_plane_texture(device, cw, ch, &format!("voxa-{label}-u"));
    let v_tex = create_plane_texture(device, cw, ch, &format!("voxa-{label}-v"));
    let y_view = y_tex.create_view(&Default::default());
    let u_view = u_tex.create_view(&Default::default());
    let v_view = v_tex.create_view(&Default::default());

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(&format!("voxa-{label}-bg")),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&y_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&u_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&v_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: uniform.as_entire_binding(),
            },
        ],
    });

    let out0 = create_output_texture(device, width, height, &format!("voxa-{label}-out-0"));
    let out1 = create_output_texture(device, width, height, &format!("voxa-{label}-out-1"));
    let view0 = out0.create_view(&Default::default());
    let view1 = out1.create_view(&Default::default());

    VideoStreamTarget {
        width,
        height,
        y_tex,
        u_tex,
        v_tex,
        bind_group,
        outputs: [out0, out1],
        output_views: [view0, view1],
        next_output: 0,
    }
}

fn write_plane(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u8],
    width: u32,
    height: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter_info(
        backend: wgpu::Backend,
        device_type: wgpu::DeviceType,
        name: &str,
    ) -> wgpu::AdapterInfo {
        let mut info = wgpu::AdapterInfo::new(device_type, backend);
        info.name = name.to_string();
        info
    }

    #[test]
    fn formats_hardware_and_software_wgpu_backends() {
        let hw = format_wgpu_backend_info(&adapter_info(
            wgpu::Backend::Vulkan,
            wgpu::DeviceType::IntegratedGpu,
            "AMD Radeon 780M",
        ));
        assert_eq!(hw.label, "Vulkan · WGSL I420");
        assert_eq!(hw.detail, "Vulkan (AMD Radeon 780M) · WGSL I420");
        assert!(hw.accelerated);

        let metal = format_wgpu_backend_info(&adapter_info(
            wgpu::Backend::Metal,
            wgpu::DeviceType::IntegratedGpu,
            "",
        ));
        assert_eq!(metal.label, "Metal · WGSL I420");
        assert_eq!(metal.detail, "Metal · WGSL I420");
        assert!(metal.accelerated);

        let sw = format_wgpu_backend_info(&adapter_info(
            wgpu::Backend::Vulkan,
            wgpu::DeviceType::Cpu,
            "llvmpipe",
        ));
        assert_eq!(sw.label, "Vulkan (CPU) · WGSL I420");
        assert_eq!(sw.detail, "Vulkan (llvmpipe) · WGSL I420");
        assert!(!sw.accelerated);

        let fallback = format_fallback_backend_info("Software");
        assert_eq!(fallback.label, "Software · CPU I420");
        assert_eq!(fallback.detail, "Software · CPU I420 (回退路径)");
        assert!(!fallback.accelerated);
    }

    #[test]
    fn mirrors_rgb8_rows_horizontally() {
        // 3x2 RGB8 image: row 0 = [R, G, B], row 1 = [1, 2, 3]
        let mut pixels = vec![
            255, 0, 0, 0, 255, 0, 0, 0, 255, // row 0
            10, 20, 30, 40, 50, 60, 70, 80, 90, // row 1
        ];
        mirror_rgb8_in_place(&mut pixels, 3, 2);
        assert_eq!(
            pixels,
            vec![
                0, 0, 255, 0, 255, 0, 255, 0, 0, // row 0 reversed
                70, 80, 90, 40, 50, 60, 10, 20, 30, // row 1 reversed
            ]
        );
    }
}
