//! dove patch (backdrop blur): renders [`BackdropBlur`] primitives. See
//! vendor/README.md.
//!
//! The blur itself is the one of the sonorahq/gpui fork of GPUI
//! (https://github.com/sonorahq/gpui at 6f271bf, Apache-2.0; Copyright Zed
//! Industries, Inc., modified by Sonora contributors): [`BlurPasses`] picks
//! a full-resolution separable gaussian for radii up to [`GAUSSIAN_SIGMA`]
//! and otherwise a dual Kawase blur ([`Kawase`]) of `levels` five-tap down
//! passes, one eight-tap up pass and a bilinear stretch, calibrated so the
//! result spreads like a gaussian of the radius. Their offscreen targets are
//! likewise created on first use and released after [`IDLE_RELEASE`]
//! unused, and `GPUI_FILTERS=0` switches blurs off.
//!
//! What differs is how it reaches the frame. sonorahq/gpui draws any frame
//! that has a backdrop offscreen and blits it to the swap chain at the end;
//! here the swap chain buffers are created shader-readable, so a frame
//! without blurs is drawn exactly as before and a run of blurs
//! ([`gpui::RenderStep::BackdropBlurs`]) only reads the regions it needs:
//!
//! 1. The first pass reads each blur's region (its bounds plus the kernel's
//!    reach, aligned to the coarsest level) straight from the back buffer.
//!    Only if the regions of two blurs of the run overlap, so drawing one
//!    would change what the other samples, are the regions first copied into
//!    the path intermediate texture (free between path batches) and read
//!    there.
//! 2. The blur passes write only the region's texels of each level, and taps
//!    are clamped to what the level before holds.
//! 3. The result is drawn straight into the render target, clipped to the
//!    element's rounded rect (the quad SDF) and content mask.
//!
//! Blurs with the same passes whose regions overlap enough are blurred once
//! over their union.
//!
//! `GPUI_BACKDROP_BLUR_TIMING=1` measures the GPU time of each run with
//! timestamp queries and prints statistics every 120 runs to stderr.

use std::{
    ffi::c_void,
    slice,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::{BackdropBlur, BlurPasses, GAUSSIAN_REACH, KAWASE_LEVELS, Kawase, ScaledPixels};
use windows::Win32::{
    Foundation::RECT,
    Graphics::{Direct3D::*, Direct3D11::*, Dxgi::Common::*},
};

use super::{
    DirectXRenderer, DirectXRendererDevices, DirectXResources, PipelineState,
    RENDER_TARGET_FORMAT, create_constant_buffer, create_fragment_shader, create_vertex_shader,
    shader_resources::{RawShaderBytes, ShaderModule, ShaderTarget},
    update_buffer,
};

/// How long a blur target may go unused before its memory is given back (as in sonorahq/gpui).
const IDLE_RELEASE: Duration = Duration::from_secs(2);

/// Blurs can be switched off from the environment, `GPUI_FILTERS=0`, to tell a rendering
/// problem from a compositing one (as in sonorahq/gpui).
static FILTERS_ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var("GPUI_FILTERS").as_deref() != Ok("0"));

/// A pixel rect, `min` inclusive and `max` exclusive.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Region {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl Region {
    /// The texels of blur level `level` (`2^level` times smaller) this region
    /// covers. A Kawase region is aligned to its deepest level, so `x0`/`y0`
    /// divide.
    fn level(self, level: usize) -> Region {
        let scale = 1u32 << level;
        Region {
            x0: self.x0 >> level,
            y0: self.y0 >> level,
            x1: self.x1.div_ceil(scale),
            y1: self.y1.div_ceil(scale),
        }
    }

    fn union(self, other: Region) -> Region {
        Region {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn intersects(self, other: Region) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }

    fn area(self) -> u64 {
        (self.x1 - self.x0) as u64 * (self.y1 - self.y0) as u64
    }

    fn as_rect(self) -> [f32; 4] {
        [self.x0 as f32, self.y0 as f32, self.x1 as f32, self.y1 as f32]
    }

    /// Texel centers inside the region, for clamping taps.
    fn as_clamp(self) -> [f32; 4] {
        [
            self.x0 as f32 + 0.5,
            self.y0 as f32 + 0.5,
            self.x1 as f32 - 0.5,
            self.y1 as f32 - 0.5,
        ]
    }
}

/// Blurs sharing one pass chain.
#[derive(Clone, Copy)]
struct BlurGroup {
    passes: BlurPasses,
    /// What the first pass writes: the blurs' clipped bounds grown by the
    /// kernel's reach, clamped to the frame.
    region: Region,
    /// The blurs' clipped bounds grown by a texel, what the result covers.
    inner: Region,
    /// False once merged into another group.
    alive: bool,
}

/// Plans the blur of one [`BackdropBlur`], `None` if nothing of it is visible.
fn plan(blur: &BackdropBlur, width: u32, height: u32) -> Option<BlurGroup> {
    let clip = blur.bounds.intersect(&blur.content_mask.bounds);
    if clip.is_empty() {
        return None;
    }
    let passes = BlurPasses::for_sigma(blur.radius.0);
    let (margin, align) = match passes {
        BlurPasses::Gaussian(sigma) => ((sigma * GAUSSIAN_REACH).ceil() + 1., 1),
        // The kernel's full support is `Kawase::reach`, but three standard deviations
        // hold all but a fraction of a percent of it; taps past the region repeat its
        // edge, which the back buffer would have provided anyway.
        BlurPasses::Kawase(kawase) => (
            kawase.reach().min((blur.radius.0 * 3.).ceil()),
            1u32 << kawase.levels,
        ),
    };
    let grow = |margin: f32, align: u32| {
        let min = |start: ScaledPixels| ((start.0 - margin).max(0.) as u32) & !(align - 1);
        let max = |end: ScaledPixels, limit: u32| {
            ((end.0 + margin).ceil().max(0.) as u32)
                .next_multiple_of(align)
                .min(limit)
        };
        Region {
            x0: min(clip.origin.x),
            y0: min(clip.origin.y),
            x1: max(clip.right(), width),
            y1: max(clip.bottom(), height),
        }
    };
    let region = grow(margin, align);
    let inner = grow(1., 1);
    if inner.x1 <= inner.x0 || inner.y1 <= inner.y0 {
        return None;
    }
    Some(BlurGroup {
        passes,
        region,
        inner,
        alive: true,
    })
}

/// dove patch (partial repaint): the pixels a run of blurs reads, and so
/// the ones that must all be repainted when any of them is: the rect around
/// every blur's region (a group reads the rect around its blurs' regions).
/// Empty when nothing of the run is visible.
pub(super) fn reads(blurs: &[BackdropBlur], width: u32, height: u32) -> super::damage::Rect {
    let mut around = super::damage::Rect::default();
    for group in blurs.iter().filter_map(|blur| plan(blur, width, height)) {
        let region = group.region;
        around = around.union(&super::damage::Rect::new(
            region.x0 as i32,
            region.y0 as i32,
            region.x1 as i32,
            region.y1 as i32,
        ));
    }
    around
}

/// The `b2` constant buffer of the blur shaders.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
struct BlurParams {
    dest_rect: [f32; 4],
    dest_size: [f32; 2],
    src_size: [f32; 2],
    src_clamp: [f32; 4],
    amount: f32,
    direction: [f32; 2],
    _pad: f32,
}

const _: () = assert!(std::mem::size_of::<BlurParams>() == 64);

/// A blur target, created the first time a frame draws through it and
/// released once it has gone [`IDLE_RELEASE`] without use.
struct Scratch {
    width: u32,
    height: u32,
    _texture: ID3D11Texture2D,
    render_target_view: Option<ID3D11RenderTargetView>,
    shader_resource_view: Option<ID3D11ShaderResourceView>,
    used: Instant,
}

impl Scratch {
    fn new(device: &ID3D11Device, width: u32, height: u32, now: Instant) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width.max(1),
            Height: height.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: RENDER_TARGET_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        unsafe {
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.context("creating blur target")?;
            let mut render_target_view = None;
            device.CreateRenderTargetView(&texture, None, Some(&mut render_target_view))?;
            let mut shader_resource_view = None;
            device.CreateShaderResourceView(&texture, None, Some(&mut shader_resource_view))?;
            Ok(Self {
                width: desc.Width,
                height: desc.Height,
                _texture: texture,
                render_target_view,
                shader_resource_view,
                used: now,
            })
        }
    }
}

/// Which blur target a pass writes.
#[derive(Clone, Copy)]
enum Target {
    /// The frame halved this many times; level zero is full size and holds a
    /// finished gaussian.
    Level(usize),
    /// Full size, where a gaussian keeps its pass across before the pass down.
    Scratch,
}

pub(super) struct BackdropBlurRenderer {
    kawase_down: (ID3D11VertexShader, ID3D11PixelShader),
    kawase_up: (ID3D11VertexShader, ID3D11PixelShader),
    gaussian: (ID3D11VertexShader, ID3D11PixelShader),
    /// Draws the result into the render target, one instance per blur.
    composite: PipelineState<BackdropBlur>,
    pass_blend_state: ID3D11BlendState,
    params_buffer: Option<ID3D11Buffer>,
    sampler: Option<ID3D11SamplerState>,
    levels: [Option<Scratch>; KAWASE_LEVELS + 1],
    scratch: Option<Scratch>,
    /// A view of the back buffer for the first pass. Dropped on resize, since
    /// the swap chain can only resize with no views of its buffers.
    back_buffer_view: Option<ID3D11ShaderResourceView>,
    // Per-run scratch, kept for its capacity.
    groups: Vec<BlurGroup>,
    /// The group of each blur of the run, `usize::MAX` for none.
    group_of: Vec<usize>,
    instances: Vec<BackdropBlur>,
    timing: Option<BlurTiming>,
}

impl BackdropBlurRenderer {
    pub(super) fn new(devices: &DirectXRendererDevices) -> Result<Self> {
        let device = &devices.device;
        let shaders = |module| -> Result<(ID3D11VertexShader, ID3D11PixelShader)> {
            let vertex = RawShaderBytes::new(module, ShaderTarget::Vertex)?;
            let fragment = RawShaderBytes::new(module, ShaderTarget::Fragment)?;
            Ok((
                create_vertex_shader(device, vertex.as_bytes())?,
                create_fragment_shader(device, fragment.as_bytes())?,
            ))
        };

        // The passes overwrite their target.
        let mut pass_blend = D3D11_BLEND_DESC::default();
        pass_blend.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
        // The composite lerps the target toward the blur by the coverage in
        // the second source's alpha, for color and alpha alike.
        let mut composite_blend = D3D11_BLEND_DESC::default();
        let target = &mut composite_blend.RenderTarget[0];
        target.BlendEnable = true.into();
        target.BlendOp = D3D11_BLEND_OP_ADD;
        target.BlendOpAlpha = D3D11_BLEND_OP_ADD;
        target.SrcBlend = D3D11_BLEND_SRC1_ALPHA;
        target.DestBlend = D3D11_BLEND_INV_SRC1_ALPHA;
        target.SrcBlendAlpha = D3D11_BLEND_SRC1_ALPHA;
        target.DestBlendAlpha = D3D11_BLEND_INV_SRC1_ALPHA;
        target.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;

        let (pass_blend_state, composite_blend_state, sampler) = unsafe {
            let mut pass_state = None;
            device.CreateBlendState(&pass_blend, Some(&mut pass_state))?;
            let mut composite_state = None;
            device.CreateBlendState(&composite_blend, Some(&mut composite_state))?;
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_ALWAYS,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: D3D11_FLOAT32_MAX,
            };
            let mut sampler = None;
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            (
                pass_state.context("creating blur pass blend state")?,
                composite_state.context("creating backdrop blur blend state")?,
                sampler,
            )
        };

        Ok(Self {
            kawase_down: shaders(ShaderModule::KawaseDown)?,
            kawase_up: shaders(ShaderModule::KawaseUp)?,
            gaussian: shaders(ShaderModule::Gaussian)?,
            composite: PipelineState::new(
                device,
                "backdrop_pipeline",
                ShaderModule::Backdrop,
                4,
                composite_blend_state,
            )?,
            pass_blend_state,
            params_buffer: create_constant_buffer::<BlurParams>(device)?,
            sampler,
            levels: std::array::from_fn(|_| None),
            scratch: None,
            back_buffer_view: None,
            groups: Vec::new(),
            group_of: Vec::new(),
            instances: Vec::new(),
            timing: std::env::var_os("GPUI_BACKDROP_BLUR_TIMING")
                .is_some()
                .then(|| BlurTiming::new(device))
                .transpose()?,
        })
    }

    /// The window was resized: the blur targets are recreated at the new
    /// size when next needed.
    pub(super) fn resize(&mut self) {
        self.levels = std::array::from_fn(|_| None);
        self.scratch = None;
        self.back_buffer_view = None;
    }

    /// Called once a frame: drops every target no frame has drawn through
    /// within [`IDLE_RELEASE`].
    pub(super) fn release_idle(&mut self) {
        let now = Instant::now();
        for slot in self.levels.iter_mut().chain(std::iter::once(&mut self.scratch)) {
            if slot
                .as_ref()
                .is_some_and(|target| now.duration_since(target.used) >= IDLE_RELEASE)
            {
                *slot = None;
            }
        }
    }

    fn slot(&mut self, target: Target) -> &mut Option<Scratch> {
        match target {
            Target::Level(level) => &mut self.levels[level],
            Target::Scratch => &mut self.scratch,
        }
    }

    fn get(&self, target: Target) -> &Scratch {
        match target {
            Target::Level(level) => self.levels[level].as_ref(),
            Target::Scratch => self.scratch.as_ref(),
        }
        .expect("blur target touched before use")
    }

    /// Creates the target if no recent frame has drawn through it, and marks it used.
    fn touch(&mut self, device: &ID3D11Device, target: Target, size: (u32, u32), now: Instant) -> Result<()> {
        let shrink = match target {
            Target::Level(level) => 1u32 << level,
            Target::Scratch => 1,
        };
        let slot = self.slot(target);
        match slot {
            Some(scratch) => scratch.used = now,
            None => {
                *slot = Some(Scratch::new(
                    device,
                    size.0.div_ceil(shrink),
                    size.1.div_ceil(shrink),
                    now,
                )?)
            }
        }
        Ok(())
    }

    /// Groups `blurs`, merging blurs with the same passes whose regions
    /// overlap enough that one blur over their union is cheaper than two.
    fn plan_groups(&mut self, blurs: &[BackdropBlur], width: u32, height: u32) {
        self.groups.clear();
        self.group_of.clear();
        for blur in blurs {
            match plan(blur, width, height) {
                Some(group) => {
                    self.group_of.push(self.groups.len());
                    self.groups.push(group);
                }
                None => self.group_of.push(usize::MAX),
            }
        }
        let mut merged = true;
        while merged {
            merged = false;
            for i in 0..self.groups.len() {
                for j in i + 1..self.groups.len() {
                    let (a, b) = (self.groups[i], self.groups[j]);
                    if !a.alive || !b.alive || a.passes != b.passes {
                        continue;
                    }
                    let union = a.region.union(b.region);
                    if union.area() > a.region.area() + b.region.area() {
                        continue;
                    }
                    self.groups[i].region = union;
                    self.groups[i].inner = a.inner.union(b.inner);
                    self.groups[j].alive = false;
                    for group in &mut self.group_of {
                        if *group == j {
                            *group = i;
                        }
                    }
                    merged = true;
                }
            }
        }
    }

    /// One blur pass: `src` (`src_size`, valid in `src_rect`) into the
    /// `dest_rect` texels of `dest`.
    fn pass(
        &self,
        context: &ID3D11DeviceContext,
        shaders: &(ID3D11VertexShader, ID3D11PixelShader),
        dest: Target,
        dest_rect: Region,
        src: &Option<ID3D11ShaderResourceView>,
        src_size: (u32, u32),
        src_rect: Region,
        amount: f32,
        direction: [f32; 2],
    ) -> Result<()> {
        let dest = self.get(dest);
        unsafe {
            // `dest` may still be bound as the previous pass's source.
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(slice::from_ref(&dest.render_target_view)), None);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.,
                TopLeftY: 0.,
                Width: dest.width as f32,
                Height: dest.height as f32,
                MinDepth: 0.,
                MaxDepth: 1.,
            }]));
            // dove patch (partial repaint): a frame painted in part clips
            // to its rect, which is not one of this target (ignored while
            // the scissor test is off).
            context.RSSetScissorRects(Some(&[RECT {
                left: 0,
                top: 0,
                right: dest.width as i32,
                bottom: dest.height as i32,
            }]));
            context.VSSetShader(&shaders.0, None);
            context.PSSetShader(&shaders.1, None);
        }
        update_buffer(
            context,
            self.params_buffer.as_ref().context("blur params buffer missing")?,
            &[BlurParams {
                dest_rect: dest_rect.as_rect(),
                dest_size: [dest.width as f32, dest.height as f32],
                src_size: [src_size.0 as f32, src_size.1 as f32],
                src_clamp: src_rect.as_clamp(),
                amount,
                direction,
                _pad: 0.,
            }],
        )?;
        unsafe {
            context.PSSetShaderResources(0, Some(slice::from_ref(src)));
            context.Draw(4, 0);
        }
        Ok(())
    }

    /// Draws a run of blurs that all sample the current render target.
    /// dove patch (partial repaint): `scissor` is the rect a frame painted
    /// in part is clipped to.
    fn draw(
        &mut self,
        devices: &DirectXRendererDevices,
        resources: &DirectXResources,
        blurs: &[BackdropBlur],
        width: u32,
        height: u32,
        scissor: Option<RECT>,
    ) -> Result<()> {
        self.plan_groups(blurs, width, height);
        let device = &devices.device;
        let context = &devices.device_context;

        // Every target the run draws through, before any is borrowed.
        let now = Instant::now();
        let mut any = false;
        for index in 0..self.groups.len() {
            let group = self.groups[index];
            if !group.alive {
                continue;
            }
            any = true;
            match group.passes {
                BlurPasses::Gaussian(_) => {
                    self.touch(device, Target::Scratch, (width, height), now)?;
                    self.touch(device, Target::Level(0), (width, height), now)?;
                }
                BlurPasses::Kawase(kawase) => {
                    for level in 1..=kawase.levels {
                        self.touch(device, Target::Level(level), (width, height), now)?;
                    }
                }
            }
        }
        if !any {
            return Ok(());
        }

        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;
        if self.back_buffer_view.is_none() {
            unsafe {
                device.CreateShaderResourceView(
                    render_target,
                    None,
                    Some(&mut self.back_buffer_view),
                )?
            };
        }
        let params_buffer = self.params_buffer.as_ref().context("blur params buffer missing")?;

        let timing = self.timing.as_mut().and_then(|timing| timing.begin(context));

        // 1. Where the first pass reads the backdrop from.
        let alive = || self.groups.iter().filter(|group| group.alive);
        let overlap = alive().enumerate().any(|(i, a)| {
            alive().skip(i + 1).any(|b| a.region.intersects(b.region))
        });
        let backdrop = if overlap {
            // Capture every region before any blur is drawn over it.
            for group in alive() {
                let region = group.region;
                let source_box = D3D11_BOX {
                    left: region.x0,
                    top: region.y0,
                    front: 0,
                    right: region.x1,
                    bottom: region.y1,
                    back: 1,
                };
                unsafe {
                    context.CopySubresourceRegion(
                        &resources.path_intermediate_texture,
                        0,
                        region.x0,
                        region.y0,
                        0,
                        render_target,
                        0,
                        Some(&source_box as *const _),
                    );
                }
            }
            &resources.path_intermediate_srv
        } else {
            &self.back_buffer_view
        };

        let mut sampled_pixels = 0;
        for index in 0..self.groups.len() {
            let group = self.groups[index];
            if !group.alive {
                continue;
            }
            sampled_pixels += group.region.area();
            unsafe {
                context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                context.OMSetBlendState(&self.pass_blend_state, None, 0xFFFFFFFF);
                context.VSSetConstantBuffers(2, Some(slice::from_ref(&self.params_buffer)));
                context.PSSetConstantBuffers(2, Some(slice::from_ref(&self.params_buffer)));
                context.PSSetSamplers(0, Some(slice::from_ref(&self.sampler)));
            }

            // 2. The blur, ending in `result`, `1 / scale` of the frame's size.
            let full = (width, height);
            let (result, result_rect, scale) = match group.passes {
                BlurPasses::Gaussian(sigma) => {
                    // Across, for the rows the pass down reads.
                    let across = Region {
                        x0: group.inner.x0,
                        x1: group.inner.x1,
                        ..group.region
                    };
                    self.pass(
                        context,
                        &self.gaussian,
                        Target::Scratch,
                        across,
                        backdrop,
                        full,
                        group.region,
                        sigma,
                        [1., 0.],
                    )?;
                    let scratch = self.get(Target::Scratch);
                    self.pass(
                        context,
                        &self.gaussian,
                        Target::Level(0),
                        group.inner,
                        &scratch.shader_resource_view,
                        full,
                        across,
                        sigma,
                        [0., 1.],
                    )?;
                    (Target::Level(0), group.inner, 1.)
                }
                BlurPasses::Kawase(Kawase {
                    levels,
                    offset,
                    settled,
                }) => {
                    for level in 1..=levels {
                        let (src, src_size) = if level == 1 {
                            (backdrop, full)
                        } else {
                            let src = self.get(Target::Level(level - 1));
                            (&src.shader_resource_view, (src.width, src.height))
                        };
                        self.pass(
                            context,
                            &self.kawase_down,
                            Target::Level(level),
                            group.region.level(level),
                            src,
                            src_size,
                            group.region.level(level - 1),
                            offset,
                            [0., 0.],
                        )?;
                    }
                    let deepest = self.get(Target::Level(levels));
                    self.pass(
                        context,
                        &self.kawase_up,
                        Target::Level(settled),
                        group.region.level(settled),
                        &deepest.shader_resource_view,
                        (deepest.width, deepest.height),
                        group.region.level(levels),
                        offset,
                        [0., 0.],
                    )?;
                    let scale = (1u32 << settled) as f32;
                    (Target::Level(settled), group.region.level(settled), scale)
                }
            };

            // 3. Into the render target, stretched back up by one bilinear sample.
            // (A COM reference, so `self` can be borrowed mutably below.)
            let (result_view, result_size) = {
                let result = self.get(result);
                (result.shader_resource_view.clone(), (result.width, result.height))
            };
            update_buffer(
                context,
                params_buffer,
                &[BlurParams {
                    src_size: [result_size.0 as f32, result_size.1 as f32],
                    src_clamp: result_rect.as_clamp(),
                    amount: 1. / scale,
                    ..Default::default()
                }],
            )?;
            unsafe {
                context.PSSetShaderResources(0, Some(&[None]));
                context.OMSetRenderTargets(
                    Some(slice::from_ref(&resources.render_target_view)),
                    None,
                );
                context.RSSetViewports(Some(slice::from_ref(&resources.viewport)));
                // dove patch (partial repaint)
                if let Some(scissor) = scissor {
                    context.RSSetScissorRects(Some(&[scissor]));
                }
            }
            self.instances.clear();
            self.instances.extend(
                blurs
                    .iter()
                    .zip(&self.group_of)
                    .filter(|(_, group)| **group == index)
                    .map(|(blur, _)| *blur),
            );
            self.composite
                .update_buffer(device, context, &self.instances)?;
            self.composite.draw_with_texture(
                context,
                slice::from_ref(&result_view),
                slice::from_ref(&self.sampler),
                self.instances.len() as u32,
            )?;
        }

        unsafe {
            // Leave no blur texture bound: the path intermediate texture is
            // rendered to again by the next path batch.
            context.VSSetShaderResources(0, Some(&[None]));
            context.PSSetShaderResources(0, Some(&[None]));
        }
        if let (Some(timing), Some(slot)) = (self.timing.as_mut(), timing) {
            timing.end(context, slot, blurs.len(), sampled_pixels);
        }
        Ok(())
    }
}

impl DirectXRenderer {
    /// dove patch (backdrop blur): draws a [`gpui::RenderStep::BackdropBlurs`] run.
    /// dove patch (partial repaint): `scissor`, see [`BackdropBlurRenderer::draw`].
    pub(super) fn draw_backdrop_blurs(&mut self, blurs: &[BackdropBlur], scissor: Option<RECT>) -> Result<()> {
        if !*FILTERS_ENABLED {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        if self.backdrop_blur.is_none() {
            self.backdrop_blur = Some(
                BackdropBlurRenderer::new(devices).context("creating backdrop blur renderer")?,
            );
        }
        let renderer = self.backdrop_blur.as_mut().unwrap();
        renderer.draw(devices, resources, blurs, self.width, self.height, scissor)
    }
}

/// `GPUI_BACKDROP_BLUR_TIMING`: GPU timestamps around each blur run.
struct BlurTiming {
    slots: Vec<TimingSlot>,
    next: usize,
    /// GPU milliseconds of the runs since the last report.
    samples: Vec<f64>,
    blurs: usize,
    pixels: u64,
}

struct TimingSlot {
    disjoint: ID3D11Query,
    start: ID3D11Query,
    end: ID3D11Query,
    pending: Option<(usize, u64)>,
}

impl BlurTiming {
    const SLOTS: usize = 8;
    const REPORT_EVERY: usize = 120;

    fn new(device: &ID3D11Device) -> Result<Self> {
        let query = |kind| -> Result<ID3D11Query> {
            let mut query = None;
            unsafe {
                device.CreateQuery(
                    &D3D11_QUERY_DESC {
                        Query: kind,
                        MiscFlags: 0,
                    },
                    Some(&mut query),
                )?
            };
            query.context("creating timestamp query")
        };
        let slots = (0..Self::SLOTS)
            .map(|_| {
                Ok(TimingSlot {
                    disjoint: query(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
                    start: query(D3D11_QUERY_TIMESTAMP)?,
                    end: query(D3D11_QUERY_TIMESTAMP)?,
                    pending: None,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            slots,
            next: 0,
            samples: Vec::with_capacity(Self::REPORT_EVERY),
            blurs: 0,
            pixels: 0,
        })
    }

    /// Starts timing a run in the next free slot, if any.
    fn begin(&mut self, context: &ID3D11DeviceContext) -> Option<usize> {
        let index = self.next;
        if self.slots[index].pending.is_some() && !self.collect(context, index) {
            return None;
        }
        let slot = &self.slots[index];
        unsafe {
            context.Begin(&slot.disjoint);
            context.End(&slot.start);
        }
        Some(index)
    }

    fn end(&mut self, context: &ID3D11DeviceContext, index: usize, blurs: usize, pixels: u64) {
        let slot = &mut self.slots[index];
        unsafe {
            context.End(&slot.end);
            context.End(&slot.disjoint);
        }
        slot.pending = Some((blurs, pixels));
        self.next = (index + 1) % Self::SLOTS;
    }

    /// Reads a finished slot without stalling; false if it isn't done yet.
    fn collect(&mut self, context: &ID3D11DeviceContext, index: usize) -> bool {
        let slot = &mut self.slots[index];
        let mut disjoint = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
        let (mut start, mut end) = (0u64, 0u64);
        let flags = D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32;
        // `GetData` maps "not ready" (S_FALSE) to Ok, so readiness is checked
        // on the data, which starts out zeroed.
        unsafe {
            let ready = context
                .GetData(
                    &slot.disjoint,
                    Some(&mut disjoint as *mut _ as *mut c_void),
                    size_of_val(&disjoint) as u32,
                    flags,
                )
                .is_ok()
                && disjoint.Frequency != 0
                && context
                    .GetData(&slot.start, Some(&mut start as *mut _ as *mut c_void), 8, flags)
                    .is_ok()
                && context
                    .GetData(&slot.end, Some(&mut end as *mut _ as *mut c_void), 8, flags)
                    .is_ok()
                && start != 0
                && end != 0;
            if !ready {
                return false;
            }
        }
        let (blurs, pixels) = slot.pending.take().unwrap_or_default();
        if disjoint.Disjoint.as_bool() {
            return true;
        }
        let ms = end.saturating_sub(start) as f64 * 1000. / disjoint.Frequency as f64;
        self.samples.push(ms);
        self.blurs += blurs;
        self.pixels += pixels;
        if self.samples.len() == Self::REPORT_EVERY {
            let runs = self.samples.len() as f64;
            let mean = self.samples.iter().sum::<f64>() / runs;
            self.samples.sort_by(f64::total_cmp);
            let percentile = |p: f64| self.samples[((runs - 1.) * p).round() as usize];
            eprintln!(
                "backdrop blur GPU time per run: median {:.3} ms, p90 {:.3} ms, max {:.3} ms, \
                 mean {:.3} ms over {} runs ({:.1} blurs, {:.2} Mpx sampled per run)",
                percentile(0.5),
                percentile(0.9),
                percentile(1.),
                mean,
                self.samples.len(),
                self.blurs as f64 / runs,
                self.pixels as f64 / runs / 1e6,
            );
            self.samples.clear();
            self.blurs = 0;
            self.pixels = 0;
        }
        true
    }
}
