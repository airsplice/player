// Doing `if let` gives you nice scoping with passes/encoders
#![allow(irrefutable_let_patterns)]

use super::{BladeAtlas, BladeContext};
use crate::{
    Background, Bounds, DevicePixels, GpuSpecs, MonochromeSprite, Path, Point, PolychromeSprite,
    PrimitiveBatch, Quad, ScaledPixels, Scene, Shadow, Size, Underline,
};
use blade_graphics as gpu;
use blade_util::{BufferBelt, BufferBeltDescriptor};
use bytemuck::{Pod, Zeroable};
#[cfg(target_os = "macos")]
use media::core_video::CVMetalTextureCache;
use std::sync::Arc;

const MAX_FRAME_TIME_MS: u32 = 10000;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalParams {
    viewport_size: [f32; 2],
    premultiplied_alpha: u32,
    pad: u32,
}

//Note: we can't use `Bounds` directly here because
// it doesn't implement Pod + Zeroable
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PodBounds {
    origin: [f32; 2],
    size: [f32; 2],
}

impl From<Bounds<ScaledPixels>> for PodBounds {
    fn from(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            origin: [bounds.origin.x.0, bounds.origin.y.0],
            size: [bounds.size.width.0, bounds.size.height.0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SurfaceParams {
    bounds: PodBounds,
    content_mask: PodBounds,
    ycbcr_to_rgb: [[f32; 4]; 4],
}

/// Full-range BT.601, what CoreVideo surfaces carry: columns mapping
/// (Y, Cb, Cr, 1) to (R, G, B, 1).
#[cfg(target_os = "macos")]
const FULL_RANGE_BT601: [[f32; 4]; 4] = [
    [1.0, 1.0, 1.0, 0.0],
    [0.0, -0.3441, 1.7720, 0.0],
    [1.4020, -0.7141, 0.0, 0.0],
    [-0.7010, 0.5291, -0.8860, 1.0],
];

/// Textures holding one `YuvImage`, kept across frames: a new picture of
/// the same size is uploaded into them rather than into new textures.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
struct VideoTextures {
    image_id: u64,
    width: u32,
    height: u32,
    y: gpu::Texture,
    y_view: gpu::TextureView,
    cb_cr: gpu::Texture,
    cb_cr_view: gpu::TextureView,
    /// The frame (`BladeRenderer::frame_number`) that last drew it.
    last_used: u64,
    /// A picture read in place from the decoder's buffers, held until the
    /// GPU has copied it into these textures and they are reused: until
    /// then the decoder must not write those buffers again.
    source: Option<std::sync::Arc<crate::YuvImage>>,
    /// Its picture upscaled, when drawn larger than it is.
    upscaled: Option<Upscaled>,
    /// Whether this frame draws the upscaled picture.
    draw_upscaled: bool,
}

/// A dma-buf plane imported once and kept while pictures keep arriving in
/// it (a decoder cycles through a fixed set of buffers).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
struct ImportedPlane {
    key: u64,
    buffer: gpu::Buffer,
    last_used: u64,
}

/// Frames an imported plane may go undrawn before it is released.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const IMPORT_IDLE_FRAMES: u64 = 300;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct UntileParams {
    /// Bytes from one column to the next.
    column_bytes: u32,
    ten_bit: u32,
    pad: [u32; 2],
}

#[derive(blade_macros::ShaderData)]
struct ShaderUntileData {
    untile: UntileParams,
    b_plane: gpu::BufferPiece,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RgbParams {
    ycbcr_to_rgb: [[f32; 4]; 4],
}

#[derive(blade_macros::ShaderData)]
struct ShaderToRgbData {
    rgb_params: RgbParams,
    t_y: gpu::TextureView,
    t_cb_cr: gpu::TextureView,
    s_video: gpu::Sampler,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FsrParams {
    in_size: [u32; 2],
    out_size: [u32; 2],
    sharpness: f32,
    pad: [f32; 3],
}

#[derive(blade_macros::ShaderData)]
struct ShaderFsrData {
    fsr: FsrParams,
    fsr_src: gpu::TextureView,
    fsr_dst: gpu::TextureView,
}

#[derive(blade_macros::ShaderData)]
struct ShaderSurfacesRgbData {
    globals: GlobalParams,
    surface_locals: SurfaceParams,
    t_rgb: gpu::TextureView,
    s_surface: gpu::Sampler,
}

/// RCAS strength in stops (0 is the sharpest); AMD's suggested default.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const FSR_SHARPNESS_STOPS: f32 = 0.2;
/// Consecutive pictures over budget before upscaling reports itself too
/// slow.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const UPSCALE_SLOW_FRAMES: u32 = 10;
/// GPU passes that count against upscaling's budget start with this.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const UPSCALE_PASS: &str = "video upscale";

/// A picture upscaled: RGB at its own size, then EASU's and RCAS's output
/// at the size it is drawn.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
struct Upscaled {
    to: (u32, u32),
    rgb: (gpu::Texture, gpu::TextureView),
    easu: (gpu::Texture, gpu::TextureView),
    out: (gpu::Texture, gpu::TextureView),
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl Upscaled {
    fn new(gpu: &gpu::Context, from: (u32, u32), to: (u32, u32)) -> Self {
        let make = |name, (width, height): (u32, u32), usage| {
            let format = gpu::TextureFormat::Rgba8Unorm;
            let texture = gpu.create_texture(gpu::TextureDesc {
                name,
                format,
                size: gpu::Extent { width, height, depth: 1 },
                array_layer_count: 1,
                mip_level_count: 1,
                sample_count: 1,
                dimension: gpu::TextureDimension::D2,
                usage,
                external: None,
            });
            let view = gpu.create_texture_view(
                texture,
                gpu::TextureViewDesc { name, format, dimension: gpu::ViewDimension::D2, subresources: &Default::default() },
            );
            (texture, view)
        };
        let storage = gpu::TextureUsage::STORAGE | gpu::TextureUsage::RESOURCE;
        Self {
            to,
            rgb: make("video rgb", from, gpu::TextureUsage::TARGET | gpu::TextureUsage::RESOURCE),
            easu: make("video easu", to, storage),
            out: make("video upscaled", to, storage),
        }
    }

    fn destroy(self, gpu: &gpu::Context) {
        for (texture, view) in [self.rgb, self.easu, self.out] {
            gpu.destroy_texture_view(view);
            gpu.destroy_texture(texture);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl VideoTextures {
    fn new(gpu: &gpu::Context, width: u32, height: u32) -> Self {
        let plane = |name, format, width, height| {
            let texture = gpu.create_texture(gpu::TextureDesc {
                name,
                format,
                size: gpu::Extent { width, height, depth: 1 },
                array_layer_count: 1,
                mip_level_count: 1,
                sample_count: 1,
                dimension: gpu::TextureDimension::D2,
                usage: gpu::TextureUsage::COPY | gpu::TextureUsage::RESOURCE | gpu::TextureUsage::TARGET,
                external: None,
            });
            let view = gpu.create_texture_view(
                texture,
                gpu::TextureViewDesc {
                    name,
                    format,
                    dimension: gpu::ViewDimension::D2,
                    subresources: &Default::default(),
                },
            );
            (texture, view)
        };
        let (y, y_view) = plane("video luma", gpu::TextureFormat::R8Unorm, width, height);
        let (cb_cr, cb_cr_view) = plane(
            "video chroma",
            gpu::TextureFormat::Rg8Unorm,
            width.div_ceil(2),
            height.div_ceil(2),
        );
        Self {
            image_id: 0,
            width,
            height,
            y,
            y_view,
            cb_cr,
            cb_cr_view,
            last_used: 0,
            source: None,
            upscaled: None,
            draw_upscaled: false,
        }
    }

    fn destroy(self, gpu: &gpu::Context) {
        if let Some(upscaled) = self.upscaled {
            upscaled.destroy(gpu);
        }
        gpu.destroy_texture_view(self.y_view);
        gpu.destroy_texture(self.y);
        gpu.destroy_texture_view(self.cb_cr_view);
        gpu.destroy_texture(self.cb_cr);
    }
}

#[derive(blade_macros::ShaderData)]
struct ShaderQuadsData {
    globals: GlobalParams,
    b_quads: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderShadowsData {
    globals: GlobalParams,
    b_shadows: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderPathRasterizationData {
    globals: GlobalParams,
    b_path_vertices: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderPathsData {
    globals: GlobalParams,
    t_sprite: gpu::TextureView,
    s_sprite: gpu::Sampler,
    b_path_sprites: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderUnderlinesData {
    globals: GlobalParams,
    b_underlines: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderMonoSpritesData {
    globals: GlobalParams,
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    t_sprite: gpu::TextureView,
    s_sprite: gpu::Sampler,
    b_mono_sprites: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderPolySpritesData {
    globals: GlobalParams,
    t_sprite: gpu::TextureView,
    s_sprite: gpu::Sampler,
    b_poly_sprites: gpu::BufferPiece,
}

#[derive(blade_macros::ShaderData)]
struct ShaderSurfacesData {
    globals: GlobalParams,
    surface_locals: SurfaceParams,
    t_y: gpu::TextureView,
    t_cb_cr: gpu::TextureView,
    s_surface: gpu::Sampler,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[repr(C)]
struct PathSprite {
    bounds: Bounds<ScaledPixels>,
}

#[derive(Clone, Debug)]
#[repr(C)]
struct PathRasterizationVertex {
    xy_position: Point<ScaledPixels>,
    st_position: Point<f32>,
    color: Background,
    bounds: Bounds<ScaledPixels>,
}

struct BladePipelines {
    quads: gpu::RenderPipeline,
    shadows: gpu::RenderPipeline,
    path_rasterization: gpu::RenderPipeline,
    paths: gpu::RenderPipeline,
    underlines: gpu::RenderPipeline,
    mono_sprites: gpu::RenderPipeline,
    poly_sprites: gpu::RenderPipeline,
    surfaces: gpu::RenderPipeline,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    untile_luma: gpu::RenderPipeline,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    untile_chroma: gpu::RenderPipeline,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    to_rgb: gpu::RenderPipeline,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    easu: gpu::ComputePipeline,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    rcas: gpu::ComputePipeline,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    surfaces_rgb: gpu::RenderPipeline,
}

impl BladePipelines {
    fn new(gpu: &gpu::Context, surface_info: gpu::SurfaceInfo, path_sample_count: u32) -> Self {
        use gpu::ShaderData as _;

        log::info!(
            "Initializing Blade pipelines for surface {:?}",
            surface_info
        );
        let shader = gpu.create_shader(gpu::ShaderDesc {
            source: include_str!("shaders.wgsl"),
        });
        shader.check_struct_size::<GlobalParams>();
        shader.check_struct_size::<SurfaceParams>();
        shader.check_struct_size::<UntileParams>();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let video_shader = {
            let video_shader = gpu.create_shader(gpu::ShaderDesc { source: include_str!("video.wgsl") });
            video_shader.check_struct_size::<RgbParams>();
            video_shader.check_struct_size::<FsrParams>();
            video_shader
        };
        shader.check_struct_size::<Quad>();
        shader.check_struct_size::<Shadow>();
        shader.check_struct_size::<PathRasterizationVertex>();
        shader.check_struct_size::<PathSprite>();
        shader.check_struct_size::<Underline>();
        shader.check_struct_size::<MonochromeSprite>();
        shader.check_struct_size::<PolychromeSprite>();

        // See https://apoorvaj.io/alpha-compositing-opengl-blending-and-premultiplied-alpha/
        let blend_mode = match surface_info.alpha {
            gpu::AlphaMode::Ignored => gpu::BlendState::ALPHA_BLENDING,
            gpu::AlphaMode::PreMultiplied => gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            gpu::AlphaMode::PostMultiplied => gpu::BlendState::ALPHA_BLENDING,
        };
        let color_targets = &[gpu::ColorTargetState {
            format: surface_info.format,
            blend: Some(blend_mode),
            write_mask: gpu::ColorWrites::default(),
        }];

        Self {
            quads: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "quads",
                data_layouts: &[&ShaderQuadsData::layout()],
                vertex: shader.at("vs_quad"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_quad")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            shadows: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "shadows",
                data_layouts: &[&ShaderShadowsData::layout()],
                vertex: shader.at("vs_shadow"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_shadow")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            path_rasterization: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "path_rasterization",
                data_layouts: &[&ShaderPathRasterizationData::layout()],
                vertex: shader.at("vs_path_rasterization"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_path_rasterization")),
                // The original implementation was using ADDITIVE blende mode,
                // I don't know why
                // color_targets: &[gpu::ColorTargetState {
                //     format: PATH_TEXTURE_FORMAT,
                //     blend: Some(gpu::BlendState::ADDITIVE),
                //     write_mask: gpu::ColorWrites::default(),
                // }],
                color_targets: &[gpu::ColorTargetState {
                    format: surface_info.format,
                    blend: Some(gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState {
                    sample_count: path_sample_count,
                    ..Default::default()
                },
            }),
            paths: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "paths",
                data_layouts: &[&ShaderPathsData::layout()],
                vertex: shader.at("vs_path"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_path")),
                color_targets: &[gpu::ColorTargetState {
                    format: surface_info.format,
                    blend: Some(gpu::BlendState {
                        color: gpu::BlendComponent::OVER,
                        alpha: gpu::BlendComponent::ADDITIVE,
                    }),
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState::default(),
            }),
            underlines: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "underlines",
                data_layouts: &[&ShaderUnderlinesData::layout()],
                vertex: shader.at("vs_underline"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_underline")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            mono_sprites: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "mono-sprites",
                data_layouts: &[&ShaderMonoSpritesData::layout()],
                vertex: shader.at("vs_mono_sprite"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_mono_sprite")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            poly_sprites: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "poly-sprites",
                data_layouts: &[&ShaderPolySpritesData::layout()],
                vertex: shader.at("vs_poly_sprite"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_poly_sprite")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            surfaces: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "surfaces",
                data_layouts: &[&ShaderSurfacesData::layout()],
                vertex: shader.at("vs_surface"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_surface")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            untile_luma: untile_pipeline(gpu, &shader, "fs_untile_luma", gpu::TextureFormat::R8Unorm),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            untile_chroma: untile_pipeline(gpu, &shader, "fs_untile_chroma", gpu::TextureFormat::Rg8Unorm),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            to_rgb: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "video rgb",
                data_layouts: &[&<ShaderToRgbData as gpu::ShaderData>::layout()],
                vertex: video_shader.at("vs_full"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(video_shader.at("fs_to_rgb")),
                color_targets: &[gpu::ColorTargetState {
                    format: gpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState::default(),
            }),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            easu: gpu.create_compute_pipeline(gpu::ComputePipelineDesc {
                name: "easu",
                data_layouts: &[&<ShaderFsrData as gpu::ShaderData>::layout()],
                compute: video_shader.at("easu"),
            }),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            rcas: gpu.create_compute_pipeline(gpu::ComputePipelineDesc {
                name: "rcas",
                data_layouts: &[&<ShaderFsrData as gpu::ShaderData>::layout()],
                compute: video_shader.at("rcas"),
            }),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            surfaces_rgb: gpu.create_render_pipeline(gpu::RenderPipelineDesc {
                name: "surfaces rgb",
                data_layouts: &[&<ShaderSurfacesRgbData as gpu::ShaderData>::layout()],
                vertex: shader.at("vs_surface"),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at("fs_surface_rgb")),
                color_targets,
                multisample_state: gpu::MultisampleState::default(),
            }),
        }
    }

    fn destroy(&mut self, gpu: &gpu::Context) {
        gpu.destroy_render_pipeline(&mut self.quads);
        gpu.destroy_render_pipeline(&mut self.shadows);
        gpu.destroy_render_pipeline(&mut self.path_rasterization);
        gpu.destroy_render_pipeline(&mut self.paths);
        gpu.destroy_render_pipeline(&mut self.underlines);
        gpu.destroy_render_pipeline(&mut self.mono_sprites);
        gpu.destroy_render_pipeline(&mut self.poly_sprites);
        gpu.destroy_render_pipeline(&mut self.surfaces);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            gpu.destroy_render_pipeline(&mut self.untile_luma);
            gpu.destroy_render_pipeline(&mut self.untile_chroma);
            gpu.destroy_render_pipeline(&mut self.to_rgb);
            gpu.destroy_compute_pipeline(&mut self.easu);
            gpu.destroy_compute_pipeline(&mut self.rcas);
            gpu.destroy_render_pipeline(&mut self.surfaces_rgb);
        }
    }
}

pub struct BladeSurfaceConfig {
    pub size: gpu::Extent,
    pub transparent: bool,
}

//Note: we could see some of these fields moved into `BladeContext`
// so that they are shared between windows. E.g. `pipelines`.
// But that is complicated by the fact that pipelines depend on
// the format and alpha mode.
pub struct BladeRenderer {
    gpu: Arc<gpu::Context>,
    surface: gpu::Surface,
    surface_config: gpu::SurfaceConfig,
    command_encoder: gpu::CommandEncoder,
    last_sync_point: Option<gpu::SyncPoint>,
    pipelines: BladePipelines,
    instance_belt: BufferBelt,
    atlas: Arc<BladeAtlas>,
    atlas_sampler: gpu::Sampler,
    #[cfg(target_os = "macos")]
    core_video_texture_cache: CVMetalTextureCache,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    video_textures: Vec<VideoTextures>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    video_belt: BufferBelt,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    imported_planes: Vec<ImportedPlane>,
    /// Set after a dma-buf import fails: later pictures are copied.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    import_failed: bool,
    /// Planes whose import fell short of the picture: copied each time.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    copied_planes: std::collections::HashSet<u64>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    frame_number: u64,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    damage: super::damage::DamageTracker,
    /// Upscaling over budget this many pictures in a row, and what it
    /// reports to and its budget, for the frame whose GPU timings come back.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    upscale_slow: u32,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    retired_upscaled: Vec<(u64, Upscaled)>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    upscale_pending: std::collections::VecDeque<Option<(std::sync::Arc<dyn crate::Upscale>, std::time::Duration)>>,
    path_intermediate_texture: gpu::Texture,
    path_intermediate_texture_view: gpu::TextureView,
    path_intermediate_msaa_texture: Option<gpu::Texture>,
    path_intermediate_msaa_texture_view: Option<gpu::TextureView>,
    rendering_parameters: RenderingParameters,
}

impl BladeRenderer {
    pub fn new<I: raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle>(
        context: &BladeContext,
        window: &I,
        config: BladeSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let surface_config = gpu::SurfaceConfig {
            size: config.size,
            usage: gpu::TextureUsage::TARGET,
            display_sync: gpu::DisplaySync::Recent,
            color_space: gpu::ColorSpace::Srgb,
            allow_exclusive_full_screen: false,
            transparent: config.transparent,
        };
        let surface = context
            .gpu
            .create_surface_configured(window, surface_config)
            .map_err(|err| anyhow::anyhow!("Failed to create surface: {err:?}"))?;

        let command_encoder = context.gpu.create_command_encoder(gpu::CommandEncoderDesc {
            name: "main",
            buffer_count: 2,
        });
        let rendering_parameters = RenderingParameters::from_env(context);
        let pipelines = BladePipelines::new(
            &context.gpu,
            surface.info(),
            rendering_parameters.path_sample_count,
        );
        let instance_belt = BufferBelt::new(BufferBeltDescriptor {
            memory: gpu::Memory::Shared,
            min_chunk_size: 0x1000,
            alignment: 0x40, // Vulkan `minStorageBufferOffsetAlignment` on Intel Xe
        });
        let atlas = Arc::new(BladeAtlas::new(&context.gpu));
        let atlas_sampler = context.gpu.create_sampler(gpu::SamplerDesc {
            name: "path rasterization sampler",
            mag_filter: gpu::FilterMode::Linear,
            min_filter: gpu::FilterMode::Linear,
            ..Default::default()
        });

        let (path_intermediate_texture, path_intermediate_texture_view) =
            create_path_intermediate_texture(
                &context.gpu,
                surface.info().format,
                config.size.width,
                config.size.height,
            );
        let (path_intermediate_msaa_texture, path_intermediate_msaa_texture_view) =
            create_msaa_texture_if_needed(
                &context.gpu,
                surface.info().format,
                config.size.width,
                config.size.height,
                rendering_parameters.path_sample_count,
            )
            .unzip();

        #[cfg(target_os = "macos")]
        let core_video_texture_cache = unsafe {
            CVMetalTextureCache::new(
                objc2::rc::Retained::as_ptr(&context.gpu.metal_device()) as *mut _
            )
            .unwrap()
        };

        Ok(Self {
            gpu: Arc::clone(&context.gpu),
            surface,
            surface_config,
            command_encoder,
            last_sync_point: None,
            pipelines,
            instance_belt,
            atlas,
            atlas_sampler,
            #[cfg(target_os = "macos")]
            core_video_texture_cache,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            video_textures: Vec::new(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            video_belt: BufferBelt::new(BufferBeltDescriptor {
                memory: gpu::Memory::Upload,
                min_chunk_size: 0x10000,
                alignment: 64,
            }),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            imported_planes: Vec::new(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            import_failed: false,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            copied_planes: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            frame_number: 0,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            damage: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            upscale_slow: 0,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            retired_upscaled: Vec::new(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            upscale_pending: Default::default(),
            path_intermediate_texture,
            path_intermediate_texture_view,
            path_intermediate_msaa_texture,
            path_intermediate_msaa_texture_view,
            rendering_parameters,
        })
    }

    fn wait_for_gpu(&mut self) {
        if let Some(last_sp) = self.last_sync_point.take()
            && !self.gpu.wait_for(&last_sp, MAX_FRAME_TIME_MS)
        {
            log::error!("GPU hung");
            #[cfg(target_os = "linux")]
            if self.gpu.device_information().driver_name == "radv" {
                log::error!(
                    "there's a known bug with amdgpu/radv, try setting ZED_PATH_SAMPLE_COUNT=0 as a workaround"
                );
                log::error!(
                    "if that helps you're running into https://github.com/zed-industries/zed/issues/26143"
                );
            }
            log::error!(
                "your device information is: {:?}",
                self.gpu.device_information()
            );
            while !self.gpu.wait_for(&last_sp, MAX_FRAME_TIME_MS) {}
        }
    }

    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        self.update_drawable_size_impl(size, false);
    }

    /// Like `update_drawable_size` but skips the check that the size has changed. This is useful in
    /// cases like restoring a window from minimization where the size is the same but the
    /// renderer's swap chain needs to be recreated.
    #[cfg_attr(
        any(target_os = "macos", target_os = "linux", target_os = "freebsd"),
        allow(dead_code)
    )]
    pub fn update_drawable_size_even_if_unchanged(&mut self, size: Size<DevicePixels>) {
        self.update_drawable_size_impl(size, true);
    }

    fn update_drawable_size_impl(&mut self, size: Size<DevicePixels>, always_resize: bool) {
        let gpu_size = gpu::Extent {
            width: size.width.0 as u32,
            height: size.height.0 as u32,
            depth: 1,
        };

        if always_resize || gpu_size != self.surface_config.size {
            self.wait_for_gpu();
            self.surface_config.size = gpu_size;
            self.gpu
                .reconfigure_surface(&mut self.surface, self.surface_config);
            self.gpu.destroy_texture(self.path_intermediate_texture);
            self.gpu
                .destroy_texture_view(self.path_intermediate_texture_view);
            if let Some(msaa_texture) = self.path_intermediate_msaa_texture {
                self.gpu.destroy_texture(msaa_texture);
            }
            if let Some(msaa_view) = self.path_intermediate_msaa_texture_view {
                self.gpu.destroy_texture_view(msaa_view);
            }
            let (path_intermediate_texture, path_intermediate_texture_view) =
                create_path_intermediate_texture(
                    &self.gpu,
                    self.surface.info().format,
                    gpu_size.width,
                    gpu_size.height,
                );
            self.path_intermediate_texture = path_intermediate_texture;
            self.path_intermediate_texture_view = path_intermediate_texture_view;
            let (path_intermediate_msaa_texture, path_intermediate_msaa_texture_view) =
                create_msaa_texture_if_needed(
                    &self.gpu,
                    self.surface.info().format,
                    gpu_size.width,
                    gpu_size.height,
                    self.rendering_parameters.path_sample_count,
                )
                .unzip();
            self.path_intermediate_msaa_texture = path_intermediate_msaa_texture;
            self.path_intermediate_msaa_texture_view = path_intermediate_msaa_texture_view;
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        if transparent != self.surface_config.transparent {
            self.wait_for_gpu();
            self.surface_config.transparent = transparent;
            self.gpu
                .reconfigure_surface(&mut self.surface, self.surface_config);
            self.pipelines.destroy(&self.gpu);
            self.pipelines = BladePipelines::new(
                &self.gpu,
                self.surface.info(),
                self.rendering_parameters.path_sample_count,
            );
        }
    }

    #[cfg_attr(
        any(target_os = "macos", feature = "wayland", target_os = "windows"),
        allow(dead_code)
    )]
    pub fn viewport_size(&self) -> gpu::Extent {
        self.surface_config.size
    }

    pub fn sprite_atlas(&self) -> &Arc<BladeAtlas> {
        &self.atlas
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn gpu_specs(&self) -> GpuSpecs {
        let info = self.gpu.device_information();

        GpuSpecs {
            is_software_emulated: info.is_software_emulated,
            device_name: info.device_name.clone(),
            driver_name: info.driver_name.clone(),
            driver_info: info.driver_info.clone(),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn layer(&self) -> metal::MetalLayer {
        unsafe { foreign_types::ForeignType::from_ptr(self.layer_ptr()) }
    }

    #[cfg(target_os = "macos")]
    pub fn layer_ptr(&self) -> *mut metal::CAMetalLayer {
        objc2::rc::Retained::as_ptr(&self.surface.metal_layer()) as *mut _
    }

    #[profiling::function]
    fn draw_paths_to_intermediate(
        &mut self,
        paths: &[Path<ScaledPixels>],
        width: f32,
        height: f32,
    ) {
        self.command_encoder
            .init_texture(self.path_intermediate_texture);
        if let Some(msaa_texture) = self.path_intermediate_msaa_texture {
            self.command_encoder.init_texture(msaa_texture);
        }

        let target = if let Some(msaa_view) = self.path_intermediate_msaa_texture_view {
            gpu::RenderTarget {
                view: msaa_view,
                init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                finish_op: gpu::FinishOp::ResolveTo(self.path_intermediate_texture_view),
            }
        } else {
            gpu::RenderTarget {
                view: self.path_intermediate_texture_view,
                init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                finish_op: gpu::FinishOp::Store,
            }
        };
        if let mut pass = self.command_encoder.render(
            "rasterize paths",
            gpu::RenderTargetSet {
                colors: &[target],
                depth_stencil: None,
            },
        ) {
            let globals = GlobalParams {
                viewport_size: [width, height],
                premultiplied_alpha: 0,
                pad: 0,
            };
            let mut encoder = pass.with(&self.pipelines.path_rasterization);

            let mut vertices = Vec::new();
            for path in paths {
                vertices.extend(path.vertices.iter().map(|v| PathRasterizationVertex {
                    xy_position: v.xy_position,
                    st_position: v.st_position,
                    color: path.color,
                    bounds: path.clipped_bounds(),
                }));
            }
            let vertex_buf = unsafe { self.instance_belt.alloc_typed(&vertices, &self.gpu) };
            encoder.bind(
                0,
                &ShaderPathRasterizationData {
                    globals,
                    b_path_vertices: vertex_buf,
                },
            );
            encoder.draw(0, vertices.len() as u32, 0, 1);
        }
    }

    pub fn destroy(&mut self) {
        self.wait_for_gpu();
        self.atlas.destroy();
        self.gpu.destroy_sampler(self.atlas_sampler);
        self.instance_belt.destroy(&self.gpu);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            for textures in self.video_textures.drain(..) {
                textures.destroy(&self.gpu);
            }
            for plane in self.imported_planes.drain(..) {
                self.gpu.destroy_buffer(plane.buffer);
            }
            for (_, up) in self.retired_upscaled.drain(..) {
                up.destroy(&self.gpu);
            }
            self.video_belt.destroy(&self.gpu);
        }
        self.gpu.destroy_command_encoder(&mut self.command_encoder);
        self.pipelines.destroy(&self.gpu);
        self.gpu.destroy_surface(&mut self.surface);
        self.gpu.destroy_texture(self.path_intermediate_texture);
        self.gpu
            .destroy_texture_view(self.path_intermediate_texture_view);
        if let Some(msaa_texture) = self.path_intermediate_msaa_texture {
            self.gpu.destroy_texture(msaa_texture);
        }
        if let Some(msaa_view) = self.path_intermediate_msaa_texture_view {
            self.gpu.destroy_texture_view(msaa_view);
        }
    }

    /// Bring this frame's new `YuvImage`s into their textures, reusing
    /// textures of the same size that the last frame's pictures held, and
    /// free textures and imports nothing has used for a while. Runs before
    /// the render pass, which cannot hold transfers or other passes.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn upload_video(&mut self, scene: &Scene) {
        self.frame_number += 1;
        let now = self.frame_number;
        // A texture last drawn three or more frames ago is idle on the GPU:
        // `draw` waits for the frame before the one it submits.
        let (keep, idle): (Vec<_>, Vec<_>) =
            self.video_textures.drain(..).partition(|t| t.last_used + 2 >= now);
        self.video_textures = keep;
        for textures in idle {
            textures.destroy(&self.gpu);
        }
        let (keep, idle): (Vec<_>, Vec<_>) =
            self.imported_planes.drain(..).partition(|p| p.last_used + IMPORT_IDLE_FRAMES >= now);
        self.imported_planes = keep;
        for plane in idle {
            self.gpu.destroy_buffer(plane.buffer);
        }
        // The GPU timings that come back are for the frame two before this
        // one (two command buffers in turn).
        self.check_upscale_time();
        let mut upscaled_now = None;
        let wanted = |id: u64| scene.surfaces.iter().any(|s| s.yuv.id == id);
        for surface in &scene.surfaces {
            let image = &surface.yuv;
            if let Some(index) = self.video_textures.iter().position(|t| t.image_id == image.id) {
                self.video_textures[index].last_used = now;
                upscaled_now = upscaled_now.or(self.upscale(index, surface, false));
                continue;
            }
            let free = self.video_textures.iter().position(|t| {
                t.last_used != now
                    && (t.width, t.height) == (image.width, image.height)
                    && !wanted(t.image_id)
            });
            let index = free.unwrap_or_else(|| {
                let t = VideoTextures::new(&self.gpu, image.width, image.height);
                self.command_encoder.init_texture(t.y);
                self.command_encoder.init_texture(t.cb_cr);
                self.video_textures.push(t);
                self.video_textures.len() - 1
            });
            {
                let t = &mut self.video_textures[index];
                t.image_id = image.id;
                t.last_used = now;
                t.source = None;
            }
            match &image.planes {
                crate::YuvPlanes::Nv12 { y, cb_cr } => {
                    let (cw, ch) = (image.width.div_ceil(2), image.height.div_ceil(2));
                    let y = self.video_belt.alloc_bytes((**y).as_ref(), &self.gpu);
                    let cb_cr = self.video_belt.alloc_bytes((**cb_cr).as_ref(), &self.gpu);
                    let t = &self.video_textures[index];
                    let mut transfers = self.command_encoder.transfer("video");
                    transfers.copy_buffer_to_texture(
                        y,
                        image.width,
                        t.y.into(),
                        gpu::Extent { width: image.width, height: image.height, depth: 1 },
                    );
                    transfers.copy_buffer_to_texture(
                        cb_cr,
                        cw * 2,
                        t.cb_cr.into(),
                        gpu::Extent { width: cw, height: ch, depth: 1 },
                    );
                }
                crate::YuvPlanes::Col128 { luma, chroma, column_height, ten_bit, .. } => {
                    // The bytes the untiling reads: every column, all rows.
                    let col_px = if *ten_bit { 96 } else { 128 };
                    let columns = image.width.div_ceil(col_px) as u64;
                    let luma_bytes = columns * *column_height as u64 * 128;
                    let (Some(luma_piece), Some(chroma_piece)) =
                        (self.plane_piece(luma, luma_bytes, now), self.plane_piece(chroma, luma_bytes / 2, now))
                    else {
                        continue;
                    };
                    let ten_bit = *ten_bit as u32;
                    let t = &self.video_textures[index];
                    for (view, pipeline, piece, column_bytes) in [
                        (t.y_view, &self.pipelines.untile_luma, luma_piece, column_height * 128),
                        (t.cb_cr_view, &self.pipelines.untile_chroma, chroma_piece, column_height / 2 * 128),
                    ] {
                        let mut pass = self.command_encoder.render(
                            "untile",
                            gpu::RenderTargetSet {
                                colors: &[gpu::RenderTarget {
                                    view,
                                    init_op: gpu::InitOp::DontCare,
                                    finish_op: gpu::FinishOp::Store,
                                }],
                                depth_stencil: None,
                            },
                        );
                        let mut encoder = pass.with(pipeline);
                        encoder.bind(
                            0,
                            &ShaderUntileData {
                                untile: UntileParams { column_bytes, ten_bit, pad: [0; 2] },
                                b_plane: piece,
                            },
                        );
                        encoder.draw(0, 4, 0, 1);
                    }
                    self.video_textures[index].source = Some(image.clone());
                }
            }
            upscaled_now = upscaled_now.or(self.upscale(index, surface, true));
        }
        self.upscale_pending.push_back(upscaled_now);
    }

    /// Upscale the picture in `video_textures[index]` for `surface` when it
    /// is drawn larger than it is and its `Upscale` allows, reusing the last
    /// result while neither the picture (`fresh`) nor the size changed.
    /// Returns what to time against, when it ran the passes.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn upscale(
        &mut self,
        index: usize,
        surface: &crate::PaintSurface,
        fresh: bool,
    ) -> Option<(std::sync::Arc<dyn crate::Upscale>, std::time::Duration)> {
        let image = &surface.yuv;
        let from = (image.width, image.height);
        self.video_textures[index].draw_upscaled = false;
        let sink = image.upscale.clone()?;
        let budget = sink.budget()?;
        let drawn = (surface.bounds.size.width.0.round() as u32, surface.bounds.size.height.0.round() as u32);
        let Some(to) = crate::upscale_target(from, drawn) else {
            sink.report(crate::UpscaleReport::NotNeeded);
            return None;
        };
        let t = &mut self.video_textures[index];
        t.draw_upscaled = true;
        let same_size = t.upscaled.as_ref().is_some_and(|u| u.to == to);
        if same_size && !fresh {
            return None;
        }
        if !same_size {
            if let Some(old) = t.upscaled.take() {
                // The frame before may still be drawing it.
                self.retired_upscaled.push((self.frame_number, old));
            }
            let up = Upscaled::new(&self.gpu, from, to);
            for texture in [up.rgb.0, up.easu.0, up.out.0] {
                self.command_encoder.init_texture(texture);
            }
            self.video_textures[index].upscaled = Some(up);
        }
        let t = &self.video_textures[index];
        let up = t.upscaled.as_ref().expect("made above");
        {
            let mut pass = self.command_encoder.render(
                "video upscale rgb",
                gpu::RenderTargetSet {
                    colors: &[gpu::RenderTarget {
                        view: up.rgb.1,
                        init_op: gpu::InitOp::DontCare,
                        finish_op: gpu::FinishOp::Store,
                    }],
                    depth_stencil: None,
                },
            );
            let mut encoder = pass.with(&self.pipelines.to_rgb);
            encoder.bind(
                0,
                &ShaderToRgbData {
                    rgb_params: RgbParams { ycbcr_to_rgb: image.matrix },
                    t_y: t.y_view,
                    t_cb_cr: t.cb_cr_view,
                    s_video: self.atlas_sampler,
                },
            );
            encoder.draw(0, 4, 0, 1);
        }
        let groups = [to.0.div_ceil(8), to.1.div_ceil(8), 1];
        for (label, pipeline, src, dst, sharpness) in [
            ("video upscale easu", &self.pipelines.easu, up.rgb.1, up.easu.1, 1.0),
            ("video upscale rcas", &self.pipelines.rcas, up.easu.1, up.out.1, (-FSR_SHARPNESS_STOPS).exp2()),
        ] {
            let mut pass = self.command_encoder.compute(label);
            let mut encoder = pass.with(pipeline);
            encoder.bind(
                0,
                &ShaderFsrData {
                    fsr: FsrParams { in_size: [from.0, from.1], out_size: [to.0, to.1], sharpness, pad: [0.0; 3] },
                    fsr_src: src,
                    fsr_dst: dst,
                },
            );
            encoder.dispatch(groups);
        }
        sink.report(crate::UpscaleReport::Active { from, to });
        Some((sink, budget))
    }

    /// Compare the upscaling time of the frame whose GPU timings just came
    /// back with its budget; too many in a row over it and upscaling says
    /// it is too slow.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn check_upscale_time(&mut self) {
        let (keep, idle): (Vec<_>, Vec<_>) =
            self.retired_upscaled.drain(..).partition(|(at, _)| at + 2 >= self.frame_number);
        self.retired_upscaled = keep;
        for (_, up) in idle {
            up.destroy(&self.gpu);
        }
        if self.upscale_pending.len() < 2 {
            return;
        }
        let Some((sink, budget)) = self.upscale_pending.pop_front().flatten() else {
            return;
        };
        let took: std::time::Duration = self
            .command_encoder
            .timings()
            .iter()
            .filter(|(name, _)| name.starts_with(UPSCALE_PASS))
            .map(|(_, d)| *d)
            .sum();
        log::debug!(
            "upscale passes: {:?}",
            self.command_encoder.timings().iter().map(|(n, d)| format!("{n} {:.2} ms", d.as_secs_f64() * 1e3)).collect::<Vec<_>>()
        );
        self.upscale_slow = if took > budget { self.upscale_slow + 1 } else { 0 };
        if self.upscale_slow >= UPSCALE_SLOW_FRAMES {
            log::warn!("upscaling too slow: {:.1} ms a picture, budget {:.1} ms", took.as_secs_f64() * 1e3, budget.as_secs_f64() * 1e3);
            self.upscale_slow = 0;
            sink.report(crate::UpscaleReport::TooSlow);
        }
    }

    /// A dma-buf plane for the GPU to read: imported in place (once per
    /// buffer), or, if importing fails, copied into upload memory.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn plane_piece(&mut self, plane: &crate::DmaPlane, needed: u64, now: u64) -> Option<gpu::BufferPiece> {
        use std::os::fd::AsFd as _;
        if let Some(p) = self.imported_planes.iter_mut().find(|p| p.key == plane.key) {
            p.last_used = now;
            return Some(p.buffer.into());
        }
        if !self.import_failed && !self.copied_planes.contains(&plane.key) {
            match self.gpu.import_dma_buf("video plane", plane.fd.as_fd(), plane.size) {
                Ok((buffer, covered)) if covered >= needed => {
                    self.imported_planes.push(ImportedPlane { key: plane.key, buffer, last_used: now });
                    return Some(buffer.into());
                }
                Ok((buffer, covered)) => {
                    // Too short to reach the picture's end: copy this one.
                    log::debug!("video: an imported decoder buffer covers {covered} of {needed} bytes, copying it");
                    self.gpu.destroy_buffer(buffer);
                    self.copied_planes.insert(plane.key);
                }
                Err(e) => {
                    log::warn!("video: importing a decoder buffer failed, copying instead: {e}");
                    self.import_failed = true;
                }
            }
        }
        match read_dma_buf(plane) {
            Ok(bytes) => Some(self.video_belt.alloc_bytes(&bytes, &self.gpu)),
            Err(e) => {
                log::error!("video: reading a decoder buffer failed: {e}");
                None
            }
        }
    }

    pub fn draw(&mut self, scene: &Scene) {
        self.command_encoder.start();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            let size = (self.surface_config.size.width as i32, self.surface_config.size.height as i32);
            let damage = self.damage.update(scene, size, self.atlas.has_pending_uploads());
            self.command_encoder.set_present_damage(&damage);
        }
        self.atlas.before_frame(&mut self.command_encoder);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        self.upload_video(scene);

        let frame = {
            profiling::scope!("acquire frame");
            self.surface.acquire_frame()
        };
        self.command_encoder.init_texture(frame.texture());

        let globals = GlobalParams {
            viewport_size: [
                self.surface_config.size.width as f32,
                self.surface_config.size.height as f32,
            ],
            premultiplied_alpha: match self.surface.info().alpha {
                gpu::AlphaMode::Ignored | gpu::AlphaMode::PostMultiplied => 0,
                gpu::AlphaMode::PreMultiplied => 1,
            },
            pad: 0,
        };

        let mut pass = self.command_encoder.render(
            "main",
            gpu::RenderTargetSet {
                colors: &[gpu::RenderTarget {
                    view: frame.texture_view(),
                    init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                    finish_op: gpu::FinishOp::Store,
                }],
                depth_stencil: None,
            },
        );

        profiling::scope!("render pass");
        for batch in scene.batches() {
            match batch {
                PrimitiveBatch::Quads(quads) => {
                    let instance_buf = unsafe { self.instance_belt.alloc_typed(quads, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.quads);
                    encoder.bind(
                        0,
                        &ShaderQuadsData {
                            globals,
                            b_quads: instance_buf,
                        },
                    );
                    encoder.draw(0, 4, 0, quads.len() as u32);
                }
                PrimitiveBatch::Shadows(shadows) => {
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(shadows, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.shadows);
                    encoder.bind(
                        0,
                        &ShaderShadowsData {
                            globals,
                            b_shadows: instance_buf,
                        },
                    );
                    encoder.draw(0, 4, 0, shadows.len() as u32);
                }
                PrimitiveBatch::Paths(paths) => {
                    let Some(first_path) = paths.first() else {
                        continue;
                    };
                    drop(pass);
                    self.draw_paths_to_intermediate(
                        paths,
                        self.surface_config.size.width as f32,
                        self.surface_config.size.height as f32,
                    );
                    pass = self.command_encoder.render(
                        "main",
                        gpu::RenderTargetSet {
                            colors: &[gpu::RenderTarget {
                                view: frame.texture_view(),
                                init_op: gpu::InitOp::Load,
                                finish_op: gpu::FinishOp::Store,
                            }],
                            depth_stencil: None,
                        },
                    );
                    let mut encoder = pass.with(&self.pipelines.paths);
                    // When copying paths from the intermediate texture to the drawable,
                    // each pixel must only be copied once, in case of transparent paths.
                    //
                    // If all paths have the same draw order, then their bounds are all
                    // disjoint, so we can copy each path's bounds individually. If this
                    // batch combines different draw orders, we perform a single copy
                    // for a minimal spanning rect.
                    let sprites = if paths.last().unwrap().order == first_path.order {
                        paths
                            .iter()
                            .map(|path| PathSprite {
                                bounds: path.clipped_bounds(),
                            })
                            .collect()
                    } else {
                        let mut bounds = first_path.clipped_bounds();
                        for path in paths.iter().skip(1) {
                            bounds = bounds.union(&path.clipped_bounds());
                        }
                        vec![PathSprite { bounds }]
                    };
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(&sprites, &self.gpu) };
                    encoder.bind(
                        0,
                        &ShaderPathsData {
                            globals,
                            t_sprite: self.path_intermediate_texture_view,
                            s_sprite: self.atlas_sampler,
                            b_path_sprites: instance_buf,
                        },
                    );
                    encoder.draw(0, 4, 0, sprites.len() as u32);
                }
                PrimitiveBatch::Underlines(underlines) => {
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(underlines, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.underlines);
                    encoder.bind(
                        0,
                        &ShaderUnderlinesData {
                            globals,
                            b_underlines: instance_buf,
                        },
                    );
                    encoder.draw(0, 4, 0, underlines.len() as u32);
                }
                PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    sprites,
                } => {
                    let tex_info = self.atlas.get_texture_info(texture_id);
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(sprites, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.mono_sprites);
                    encoder.bind(
                        0,
                        &ShaderMonoSpritesData {
                            globals,
                            gamma_ratios: self.rendering_parameters.gamma_ratios,
                            grayscale_enhanced_contrast: self
                                .rendering_parameters
                                .grayscale_enhanced_contrast,
                            t_sprite: tex_info.raw_view,
                            s_sprite: self.atlas_sampler,
                            b_mono_sprites: instance_buf,
                        },
                    );
                    encoder.draw(0, 4, 0, sprites.len() as u32);
                }
                PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    sprites,
                } => {
                    let tex_info = self.atlas.get_texture_info(texture_id);
                    let instance_buf =
                        unsafe { self.instance_belt.alloc_typed(sprites, &self.gpu) };
                    let mut encoder = pass.with(&self.pipelines.poly_sprites);
                    encoder.bind(
                        0,
                        &ShaderPolySpritesData {
                            globals,
                            t_sprite: tex_info.raw_view,
                            s_sprite: self.atlas_sampler,
                            b_poly_sprites: instance_buf,
                        },
                    );
                    encoder.draw(0, 4, 0, sprites.len() as u32);
                }
                PrimitiveBatch::Surfaces(surfaces) => {
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    for surface in surfaces {
                        let Some(t) = self
                            .video_textures
                            .iter()
                            .find(|t| t.image_id == surface.yuv.id)
                        else {
                            continue;
                        };
                        let surface_locals = SurfaceParams {
                            bounds: surface.bounds.into(),
                            content_mask: surface.content_mask.bounds.into(),
                            ycbcr_to_rgb: surface.matrix,
                        };
                        match t.upscaled.as_ref().filter(|_| t.draw_upscaled) {
                            Some(up) => {
                                let mut encoder = pass.with(&self.pipelines.surfaces_rgb);
                                encoder.bind(
                                    0,
                                    &ShaderSurfacesRgbData {
                                        globals,
                                        surface_locals,
                                        t_rgb: up.out.1,
                                        s_surface: self.atlas_sampler,
                                    },
                                );
                                encoder.draw(0, 4, 0, 1);
                            }
                            None => {
                                let mut encoder = pass.with(&self.pipelines.surfaces);
                                encoder.bind(
                                    0,
                                    &ShaderSurfacesData {
                                        globals,
                                        surface_locals,
                                        t_y: t.y_view,
                                        t_cb_cr: t.cb_cr_view,
                                        s_surface: self.atlas_sampler,
                                    },
                                );
                                encoder.draw(0, 4, 0, 1);
                            }
                        }
                    }

                    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                    let mut _encoder = pass.with(&self.pipelines.surfaces);

                    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                    for surface in surfaces {
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = surface;
                            continue;
                        };

                        #[cfg(target_os = "macos")]
                        {
                            let (t_y, t_cb_cr) = unsafe {
                                use core_foundation::base::TCFType as _;
                                use std::ptr;

                                assert_eq!(
                                        surface.image_buffer.get_pixel_format(),
                                        core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                                    );

                                let y_texture = self
                                    .core_video_texture_cache
                                    .create_texture_from_image(
                                        surface.image_buffer.as_concrete_TypeRef(),
                                        ptr::null(),
                                        metal::MTLPixelFormat::R8Unorm,
                                        surface.image_buffer.get_width_of_plane(0),
                                        surface.image_buffer.get_height_of_plane(0),
                                        0,
                                    )
                                    .unwrap();
                                let cb_cr_texture = self
                                    .core_video_texture_cache
                                    .create_texture_from_image(
                                        surface.image_buffer.as_concrete_TypeRef(),
                                        ptr::null(),
                                        metal::MTLPixelFormat::RG8Unorm,
                                        surface.image_buffer.get_width_of_plane(1),
                                        surface.image_buffer.get_height_of_plane(1),
                                        1,
                                    )
                                    .unwrap();
                                (
                                    gpu::TextureView::from_metal_texture(
                                        &objc2::rc::Retained::retain(
                                            foreign_types::ForeignTypeRef::as_ptr(
                                                y_texture.as_texture_ref(),
                                            )
                                                as *mut objc2::runtime::ProtocolObject<
                                                    dyn objc2_metal::MTLTexture,
                                                >,
                                        )
                                        .unwrap(),
                                        gpu::TexelAspects::COLOR,
                                    ),
                                    gpu::TextureView::from_metal_texture(
                                        &objc2::rc::Retained::retain(
                                            foreign_types::ForeignTypeRef::as_ptr(
                                                cb_cr_texture.as_texture_ref(),
                                            )
                                                as *mut objc2::runtime::ProtocolObject<
                                                    dyn objc2_metal::MTLTexture,
                                                >,
                                        )
                                        .unwrap(),
                                        gpu::TexelAspects::COLOR,
                                    ),
                                )
                            };

                            _encoder.bind(
                                0,
                                &ShaderSurfacesData {
                                    globals,
                                    surface_locals: SurfaceParams {
                                        bounds: surface.bounds.into(),
                                        content_mask: surface.content_mask.bounds.into(),
                                        ycbcr_to_rgb: FULL_RANGE_BT601,
                                    },
                                    t_y,
                                    t_cb_cr,
                                    s_surface: self.atlas_sampler,
                                },
                            );

                            _encoder.draw(0, 4, 0, 1);
                        }
                    }
                }
            }
        }
        drop(pass);

        self.command_encoder.present(frame);
        let sync_point = self.gpu.submit(&mut self.command_encoder);

        profiling::scope!("finish");
        self.instance_belt.flush(&sync_point);
        self.atlas.after_frame(&sync_point);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        self.video_belt.flush(&sync_point);

        self.wait_for_gpu();
        self.last_sync_point = Some(sync_point);
    }
}

fn create_path_intermediate_texture(
    gpu: &gpu::Context,
    format: gpu::TextureFormat,
    width: u32,
    height: u32,
) -> (gpu::Texture, gpu::TextureView) {
    let texture = gpu.create_texture(gpu::TextureDesc {
        name: "path intermediate",
        format,
        size: gpu::Extent {
            width,
            height,
            depth: 1,
        },
        array_layer_count: 1,
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        usage: gpu::TextureUsage::COPY | gpu::TextureUsage::RESOURCE | gpu::TextureUsage::TARGET,
        external: None,
    });
    let texture_view = gpu.create_texture_view(
        texture,
        gpu::TextureViewDesc {
            name: "path intermediate view",
            format,
            dimension: gpu::ViewDimension::D2,
            subresources: &Default::default(),
        },
    );
    (texture, texture_view)
}

fn create_msaa_texture_if_needed(
    gpu: &gpu::Context,
    format: gpu::TextureFormat,
    width: u32,
    height: u32,
    sample_count: u32,
) -> Option<(gpu::Texture, gpu::TextureView)> {
    if sample_count <= 1 {
        return None;
    }
    let texture_msaa = gpu.create_texture(gpu::TextureDesc {
        name: "path intermediate msaa",
        format,
        size: gpu::Extent {
            width,
            height,
            depth: 1,
        },
        array_layer_count: 1,
        mip_level_count: 1,
        sample_count,
        dimension: gpu::TextureDimension::D2,
        usage: gpu::TextureUsage::TARGET,
        external: None,
    });
    let texture_view_msaa = gpu.create_texture_view(
        texture_msaa,
        gpu::TextureViewDesc {
            name: "path intermediate msaa view",
            format,
            dimension: gpu::ViewDimension::D2,
            subresources: &Default::default(),
        },
    );

    Some((texture_msaa, texture_view_msaa))
}

/// A set of parameters that can be set using a corresponding environment variable.
struct RenderingParameters {
    // Env var: ZED_PATH_SAMPLE_COUNT
    // workaround for https://github.com/zed-industries/zed/issues/26143
    path_sample_count: u32,

    // Env var: ZED_FONTS_GAMMA
    // Allowed range [1.0, 2.2], other values are clipped
    // Default: 1.8
    gamma_ratios: [f32; 4],
    // Env var: ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST
    // Allowed range: [0.0, ..), other values are clipped
    // Default: 1.0
    grayscale_enhanced_contrast: f32,
}

impl RenderingParameters {
    fn from_env(context: &BladeContext) -> Self {
        use std::env;

        let path_sample_count = env::var("ZED_PATH_SAMPLE_COUNT")
            .ok()
            .and_then(|v| v.parse().ok())
            .or_else(|| {
                [4, 2, 1]
                    .into_iter()
                    .find(|&n| (context.gpu.capabilities().sample_count_mask & n) != 0)
            })
            .unwrap_or(1);
        let gamma = env::var("ZED_FONTS_GAMMA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.8_f32)
            .clamp(1.0, 2.2);
        let gamma_ratios = Self::get_gamma_ratios(gamma);
        let grayscale_enhanced_contrast = env::var("ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0_f32)
            .max(0.0);

        Self {
            path_sample_count,
            gamma_ratios,
            grayscale_enhanced_contrast,
        }
    }

    // Gamma ratios for brightening/darkening edges for better contrast
    // https://github.com/microsoft/terminal/blob/1283c0f5b99a2961673249fa77c6b986efb5086c/src/renderer/atlas/dwrite.cpp#L50
    fn get_gamma_ratios(gamma: f32) -> [f32; 4] {
        const GAMMA_INCORRECT_TARGET_RATIOS: [[f32; 4]; 13] = [
            [0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0], // gamma = 1.0
            [0.0166 / 4.0, -0.0807 / 4.0, 0.2227 / 4.0, -0.0751 / 4.0], // gamma = 1.1
            [0.0350 / 4.0, -0.1760 / 4.0, 0.4325 / 4.0, -0.1370 / 4.0], // gamma = 1.2
            [0.0543 / 4.0, -0.2821 / 4.0, 0.6302 / 4.0, -0.1876 / 4.0], // gamma = 1.3
            [0.0739 / 4.0, -0.3963 / 4.0, 0.8167 / 4.0, -0.2287 / 4.0], // gamma = 1.4
            [0.0933 / 4.0, -0.5161 / 4.0, 0.9926 / 4.0, -0.2616 / 4.0], // gamma = 1.5
            [0.1121 / 4.0, -0.6395 / 4.0, 1.1588 / 4.0, -0.2877 / 4.0], // gamma = 1.6
            [0.1300 / 4.0, -0.7649 / 4.0, 1.3159 / 4.0, -0.3080 / 4.0], // gamma = 1.7
            [0.1469 / 4.0, -0.8911 / 4.0, 1.4644 / 4.0, -0.3234 / 4.0], // gamma = 1.8
            [0.1627 / 4.0, -1.0170 / 4.0, 1.6051 / 4.0, -0.3347 / 4.0], // gamma = 1.9
            [0.1773 / 4.0, -1.1420 / 4.0, 1.7385 / 4.0, -0.3426 / 4.0], // gamma = 2.0
            [0.1908 / 4.0, -1.2652 / 4.0, 1.8650 / 4.0, -0.3476 / 4.0], // gamma = 2.1
            [0.2031 / 4.0, -1.3864 / 4.0, 1.9851 / 4.0, -0.3501 / 4.0], // gamma = 2.2
        ];

        const NORM13: f32 = ((0x10000 as f64) / (255.0 * 255.0) * 4.0) as f32;
        const NORM24: f32 = ((0x100 as f64) / (255.0) * 4.0) as f32;

        let index = ((gamma * 10.0).round() as usize).clamp(10, 22) - 10;
        let ratios = GAMMA_INCORRECT_TARGET_RATIOS[index];

        [
            ratios[0] * NORM13,
            ratios[1] * NORM24,
            ratios[2] * NORM13,
            ratios[3] * NORM24,
        ]
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn untile_pipeline(
    gpu: &gpu::Context,
    shader: &gpu::Shader,
    fragment: &str,
    format: gpu::TextureFormat,
) -> gpu::RenderPipeline {
    gpu.create_render_pipeline(gpu::RenderPipelineDesc {
        name: fragment,
        data_layouts: &[&<ShaderUntileData as gpu::ShaderData>::layout()],
        vertex: shader.at("vs_untile"),
        vertex_fetches: &[],
        primitive: gpu::PrimitiveState {
            topology: gpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        fragment: Some(shader.at(fragment)),
        color_targets: &[gpu::ColorTargetState {
            format,
            blend: None,
            write_mask: gpu::ColorWrites::default(),
        }],
        multisample_state: gpu::MultisampleState::default(),
    })
}

/// A dma-buf's bytes, read through a mapping between the syncs that make
/// another device's writes visible to the CPU.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn read_dma_buf(plane: &crate::DmaPlane) -> std::io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd as _;
    // DMA_BUF_IOCTL_SYNC: _IOW('b', 0, struct dma_buf_sync { u64 flags }).
    const SYNC: libc::c_ulong = 0x4008_6200;
    const READ: u64 = 1;
    const START: u64 = 0;
    const END: u64 = 4;
    let fd = plane.fd.as_raw_fd();
    let len = plane.size as usize;
    // SAFETY: a read-only shared mapping of a dma-buf we hold, unmapped below.
    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
    if ptr == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    let sync = |flags: u64| {
        // SAFETY: valid dma-buf fd and in-param.
        unsafe { libc::ioctl(fd, SYNC as _, &(flags | READ)) };
    };
    sync(START);
    // SAFETY: the mapping is `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }.to_vec();
    sync(END);
    // SAFETY: the mapping made above.
    unsafe { libc::munmap(ptr, len) };
    Ok(bytes)
}
