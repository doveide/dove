//! dove patch (backdrop blur): encode GPUI's Gaussian and dual Kawase passes in Metal.

use super::*;
use gpui::{BackdropBlur, BlurPasses, GAUSSIAN_REACH, KAWASE_LEVELS};
use std::{
    array,
    sync::LazyLock,
    time::{Duration, Instant},
};

pub(super) fn enabled() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var("GPUI_FILTERS").as_deref() != Ok("0"));
    *ENABLED
}

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
type Encoder = Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>;
type Extent = [usize; 2];

#[derive(Clone, Copy)]
struct Region {
    min: Extent,
    max: Extent,
}

impl Region {
    fn union(self, other: Self) -> Self {
        Self {
            min: array::from_fn(|i| self.min[i].min(other.min[i])),
            max: array::from_fn(|i| self.max[i].max(other.max[i])),
        }
    }

    fn extent(self, level: usize) -> Extent {
        array::from_fn(|i| (self.max[i] - self.min[i]).div_ceil(1 << level))
    }
}

struct Plan {
    index: usize,
    clip: [f32; 4],
    region: Region,
    passes: BlurPasses,
}

impl Plan {
    fn new(index: usize, blur: &BackdropBlur, viewport: Extent) -> Option<Self> {
        let bounds = blur.bounds.intersect(&blur.content_mask.bounds);
        let clip = [
            bounds.origin.x.0.max(0.),
            bounds.origin.y.0.max(0.),
            bounds.right().0.min(viewport[0] as f32),
            bounds.bottom().0.min(viewport[1] as f32),
        ];
        if clip[2] <= clip[0] || clip[3] <= clip[1] || blur.opacity <= 0. || blur.radius.0 <= 0. {
            return None;
        }
        let passes = BlurPasses::for_sigma(blur.radius.0);
        let (margin, align) = match passes {
            BlurPasses::Gaussian(sigma) => ((sigma * GAUSSIAN_REACH).ceil() + 1., 1),
            BlurPasses::Kawase(kawase) => (
                kawase.reach().min((blur.radius.0 * 3.).ceil()),
                1 << kawase.levels,
            ),
        };
        let region = Region {
            min: array::from_fn(|i| (clip[i] - margin).max(0.) as usize / align * align),
            max: array::from_fn(|i| {
                ((clip[i + 2] + margin).ceil() as usize)
                    .min(viewport[i])
                    .next_multiple_of(align)
                    .min(viewport[i])
            }),
        };
        Some(Self {
            index,
            clip,
            region,
            passes,
        })
    }
}

// Matched by the float4 fields of the same names in shaders.metal.
#[repr(C)]
struct FilterParams {
    source_clamp: [f32; 4],
    transform: [f32; 4],
    direction: [f32; 4],
}

#[repr(C)]
struct CompositeParams {
    bounds: [f32; 4],
    clip: [f32; 4],
    radii: [f32; 4],
    transform: [f32; 4],
    source_clamp: [f32; 4],
    viewport: [f32; 4],
}

fn texel_centers(origin: Extent, extent: Extent) -> [f32; 4] {
    [
        origin[0] as f32 + 0.5,
        origin[1] as f32 + 0.5,
        (origin[0] + extent[0]) as f32 - 0.5,
        (origin[1] + extent[1]) as f32 - 0.5,
    ]
}

#[derive(Default)]
struct Scratch {
    frame: Option<Texture>,
    snapshot: Option<Texture>,
    levels: [Option<Texture>; KAWASE_LEVELS],
    gaussian: [Option<Texture>; 2],
}

pub(super) struct BackdropRenderer {
    gaussian: Pipeline,
    down: Pipeline,
    up: Pipeline,
    punch: Pipeline,
    add: Pipeline,
    present: Pipeline,
    scratch: Scratch,
    plans: Vec<Plan>,
    last_use: Option<Instant>,
}

impl BackdropRenderer {
    pub(super) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        let filter = |name| pipeline(device, library, "backdrop_fullscreen_vertex", name, None);
        let composite = |name, source, destination| {
            pipeline(
                device,
                library,
                "backdrop_composite_vertex",
                name,
                Some((source, destination)),
            )
        };
        Ok(Self {
            gaussian: filter("backdrop_gaussian")?,
            down: filter("backdrop_kawase_down")?,
            up: filter("backdrop_kawase_up")?,
            punch: composite(
                "backdrop_punch",
                MTLBlendFactor::Zero,
                MTLBlendFactor::OneMinusSourceAlpha,
            )?,
            add: composite("backdrop_add", MTLBlendFactor::One, MTLBlendFactor::One)?,
            present: filter("backdrop_copy")?,
            scratch: Scratch::default(),
            plans: Vec::new(),
            last_use: None,
        })
    }

    pub(super) fn begin_frame(&mut self, uses_blur: bool) {
        if uses_blur {
            self.last_use = Some(Instant::now());
        } else if self
            .last_use
            .take_if(|last| last.elapsed() >= Duration::from_secs(2))
            .is_some()
        {
            self.scratch = Scratch::default();
        }
    }

    pub(super) fn frame_target(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        viewport: Size<DevicePixels>,
    ) -> Result<Texture> {
        // Match the drawable exactly: the clear at the start of the frame covers this texture.
        let extent = extent(viewport);
        if let Some(texture) = &self.scratch.frame
            && (texture.width() != extent[0] || texture.height() != extent[1])
        {
            self.scratch = Scratch::default();
        }
        Ok(scratch_texture(device, &mut self.scratch.frame, extent, true)?.retain())
    }

    pub(super) fn draw(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        target: &ProtocolObject<dyn MTLTexture>,
        viewport: Size<DevicePixels>,
        blurs: &[BackdropBlur],
    ) -> Result<()> {
        let viewport = extent(viewport);
        self.plans.clear();
        self.plans.extend(
            blurs
                .iter()
                .enumerate()
                .filter_map(|(i, blur)| Plan::new(i, blur, viewport)),
        );
        let Some(region) = self
            .plans
            .iter()
            .map(|plan| plan.region)
            .reduce(Region::union)
        else {
            return Ok(());
        };
        let snapshot =
            scratch_texture(device, &mut self.scratch.snapshot, region.extent(0), false)?;
        // One snapshot per run, including overlapping blurs: none can sample another blur in
        // the same run. Only the union of the sampling regions is copied, not the entire frame.
        let copy = command_buffer
            .blitCommandEncoder()
            .context("copying backdrop region")?;
        let [width, height] = region.extent(0);
        // SAFETY: The source rect is clipped to the viewport, the snapshot fits it, and both are
        // single-sample 2D BGRA8 textures with disjoint storage.
        unsafe {
            copy.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                target, 0, 0, MTLOrigin { x: region.min[0], y: region.min[1], z: 0 },
                MTLSize { width, height, depth: 1 }, snapshot, 0, 0, MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        copy.endEncoding();

        for plan in &self.plans {
            let local_origin = array::from_fn(|i| plan.region.min[i] - region.min[i]);
            let source_extent = plan.region.extent(0);
            let origin = local_origin.map(|x| x as f32);
            let (blurred, level) = match plan.passes {
                BlurPasses::Gaussian(sigma) => {
                    let [horizontal, vertical] = &mut self.scratch.gaussian;
                    let horizontal = scratch_texture(device, horizontal, source_extent, true)?;
                    let vertical = scratch_texture(device, vertical, source_extent, true)?;
                    filter_pass(
                        command_buffer,
                        &self.gaussian,
                        snapshot,
                        horizontal,
                        source_extent,
                        FilterParams {
                            source_clamp: texel_centers(local_origin, source_extent),
                            transform: [origin[0], origin[1], 1., sigma],
                            direction: [1., 0., 0., 0.],
                        },
                    )?;
                    filter_pass(
                        command_buffer,
                        &self.gaussian,
                        horizontal,
                        vertical,
                        source_extent,
                        FilterParams {
                            source_clamp: texel_centers([0; 2], source_extent),
                            transform: [0., 0., 1., sigma],
                            direction: [0., 1., 0., 0.],
                        },
                    )?;
                    (vertical, 0)
                }
                BlurPasses::Kawase(kawase) => {
                    let levels = &mut self.scratch.levels[..kawase.levels];
                    for (index, slot) in levels.iter_mut().enumerate() {
                        scratch_texture(device, slot, plan.region.extent(index + 1), true)?;
                    }
                    let texture = |level: usize| levels[level - 1].as_deref().unwrap();
                    for level in 1..=kawase.levels {
                        let (source, offset, xy) = if level == 1 {
                            (snapshot, local_origin, origin)
                        } else {
                            (texture(level - 1), [0; 2], [0.; 2])
                        };
                        filter_pass(
                            command_buffer,
                            &self.down,
                            source,
                            texture(level),
                            plan.region.extent(level),
                            FilterParams {
                                source_clamp: texel_centers(offset, plan.region.extent(level - 1)),
                                transform: [xy[0], xy[1], 2., kawase.offset],
                                direction: [0.; 4],
                            },
                        )?;
                    }
                    let settled = texture(kawase.settled);
                    filter_pass(
                        command_buffer,
                        &self.up,
                        texture(kawase.levels),
                        settled,
                        plan.region.extent(kawase.settled),
                        FilterParams {
                            source_clamp: texel_centers([0; 2], plan.region.extent(kawase.levels)),
                            transform: [0., 0., 0.5, kawase.offset],
                            direction: [0.; 4],
                        },
                    )?;
                    (settled, kawase.settled)
                }
            };
            let blur = &blurs[plan.index];
            let params = CompositeParams {
                bounds: [
                    blur.bounds.origin.x.0,
                    blur.bounds.origin.y.0,
                    blur.bounds.size.width.0,
                    blur.bounds.size.height.0,
                ],
                clip: plan.clip,
                radii: [
                    blur.corner_radii.top_left.0,
                    blur.corner_radii.top_right.0,
                    blur.corner_radii.bottom_right.0,
                    blur.corner_radii.bottom_left.0,
                ],
                transform: [
                    plan.region.min[0] as f32,
                    plan.region.min[1] as f32,
                    1. / (1 << level) as f32,
                    blur.opacity,
                ],
                source_clamp: texel_centers([0; 2], plan.region.extent(level)),
                viewport: [viewport[0] as f32, viewport[1] as f32, 0., 0.],
            };
            let encoder = encoder(command_buffer, target, viewport, MTLLoadAction::Load)?;
            encoder.setRenderPipelineState(&self.punch);
            // SAFETY: Metal copies these live repr(C) bytes into the matching shader slots.
            unsafe {
                encoder.setVertexBytes_length_atIndex(
                    ptr::NonNull::from(&params).cast(),
                    mem::size_of_val(&params),
                    0,
                );
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(&params).cast(),
                    mem::size_of_val(&params),
                    0,
                );
            }
            // Lerp premultiplied RGBA, not source-over: punch removes coverage * dst, add
            // contributes coverage * blurred. In particular, a clear backdrop stays clear.
            draw_triangles(&encoder, 6);
            encoder.setRenderPipelineState(&self.add);
            unsafe { encoder.setFragmentTexture_atIndex(Some(blurred), 0) };
            draw_triangles(&encoder, 6);
            encoder.endEncoding();
        }
        Ok(())
    }

    pub(super) fn present(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        source: &ProtocolObject<dyn MTLTexture>,
        drawable: &ProtocolObject<dyn MTLTexture>,
        viewport: Size<DevicePixels>,
    ) -> Result<()> {
        let encoder = encoder(
            command_buffer,
            drawable,
            extent(viewport),
            MTLLoadAction::DontCare,
        )?;
        encoder.setRenderPipelineState(&self.present);
        unsafe { encoder.setFragmentTexture_atIndex(Some(source), 0) };
        draw_triangles(&encoder, 3);
        encoder.endEncoding();
        Ok(())
    }
}

fn extent(viewport: Size<DevicePixels>) -> Extent {
    [viewport.width.0 as usize, viewport.height.0 as usize]
}

fn pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    vertex: &str,
    fragment: &str,
    blend: Option<(MTLBlendFactor, MTLBlendFactor)>,
) -> Result<Pipeline> {
    let descriptor = MTLRenderPipelineDescriptor::new();
    let vertex = library
        .newFunctionWithName(&NSString::from_str(vertex))
        .context("loading backdrop vertex shader")?;
    let fragment_fn = library
        .newFunctionWithName(&NSString::from_str(fragment))
        .with_context(|| format!("loading {fragment}"))?;
    descriptor.setVertexFunction(Some(&vertex));
    descriptor.setFragmentFunction(Some(&fragment_fn));
    let attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    attachment.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    if let Some((src, dst)) = blend {
        attachment.setBlendingEnabled(true);
        attachment.setRgbBlendOperation(MTLBlendOperation::Add);
        attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
        attachment.setSourceRGBBlendFactor(src);
        attachment.setSourceAlphaBlendFactor(src);
        attachment.setDestinationRGBBlendFactor(dst);
        attachment.setDestinationAlphaBlendFactor(dst);
    }
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .with_context(|| format!("creating {fragment} pipeline"))
}

fn scratch_texture<'a>(
    device: &ProtocolObject<dyn MTLDevice>,
    slot: &'a mut Option<Texture>,
    extent: Extent,
    render: bool,
) -> Result<&'a ProtocolObject<dyn MTLTexture>> {
    if slot
        .as_ref()
        .is_none_or(|texture| texture.width() < extent[0] || texture.height() < extent[1])
    {
        let descriptor = MTLTextureDescriptor::new();
        // SAFETY: Planned regions have positive dimensions and create 2D textures.
        unsafe {
            descriptor.setWidth(extent[0]);
            descriptor.setHeight(extent[1]);
        }
        descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        descriptor.setStorageMode(MTLStorageMode::Private);
        let mut usage = MTLTextureUsage::ShaderRead;
        if render {
            usage |= MTLTextureUsage::RenderTarget;
        }
        descriptor.setUsage(usage);
        *slot = Some(
            device
                .newTextureWithDescriptor(&descriptor)
                .context("allocating Metal backdrop texture")?,
        );
    }
    Ok(slot.as_deref().unwrap())
}

fn encoder(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    target: &ProtocolObject<dyn MTLTexture>,
    [width, height]: Extent,
    load: MTLLoadAction,
) -> Result<Encoder> {
    let pass = MTLRenderPassDescriptor::new();
    let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
    attachment.setTexture(Some(target));
    attachment.setLoadAction(load);
    attachment.setStoreAction(MTLStoreAction::Store);
    let encoder = command_buffer
        .renderCommandEncoderWithDescriptor(&pass)
        .context("creating backdrop render encoder")?;
    encoder.setViewport(MTLViewport {
        originX: 0.,
        originY: 0.,
        width: width as f64,
        height: height as f64,
        znear: 0.,
        zfar: 1.,
    });
    Ok(encoder)
}

fn filter_pass(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
    source: &ProtocolObject<dyn MTLTexture>,
    target: &ProtocolObject<dyn MTLTexture>,
    extent: Extent,
    params: FilterParams,
) -> Result<()> {
    let encoder = encoder(command_buffer, target, extent, MTLLoadAction::DontCare)?;
    encoder.setRenderPipelineState(pipeline);
    // SAFETY: The snapshot or previous pass source is a live, separate texture. The filter
    // clamps to the written portion, which may be smaller than the reused scratch texture.
    unsafe {
        encoder.setFragmentTexture_atIndex(Some(source), 0);
        encoder.setFragmentBytes_length_atIndex(
            ptr::NonNull::from(&params).cast(),
            mem::size_of_val(&params),
            0,
        );
    }
    draw_triangles(&encoder, 3);
    encoder.endEncoding();
    Ok(())
}

fn draw_triangles(encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>, count: usize) {
    // SAFETY: The vertex shaders generate three or six vertices by index; no vertex buffer.
    unsafe { encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, count) }
}
