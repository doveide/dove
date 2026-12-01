use std::{
    slice,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            DirectComposition::*,
            DirectWrite::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{HSTRING, Interface},
};

use crate::directx_renderer::shader_resources::{RawShaderBytes, ShaderModule, ShaderTarget};
use crate::*;
use gpui::*;

// dove patch (backdrop blur): see vendor/README.md.
mod backdrop_blur;
// dove patch (partial repaint): see vendor/README.md.
mod damage;

pub(crate) const DISABLE_DIRECT_COMPOSITION: &str = "GPUI_DISABLE_DIRECT_COMPOSITION";
const RENDER_TARGET_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
// This configuration is used for MSAA rendering on paths only, and it's guaranteed to be supported by DirectX 11.
const PATH_MULTISAMPLE_COUNT: u32 = 4;
const MAX_INSTANCE_BUFFER_SIZE: usize = 256 * 1024 * 1024;

pub(crate) struct FontInfo {
    pub gamma_ratios: [f32; 4],
    pub grayscale_enhanced_contrast: f32,
    pub subpixel_enhanced_contrast: f32,
    pub is_bgr: bool,
}

/// dove patch (frame tap): what receives every frame a window presents,
/// while one is set: the window's `HWND` (as an integer), when the frame
/// was presented, its width and height, and its pixels (top-down BGRA,
/// premultiplied alpha). Each frame is copied from the back buffer just
/// before it is presented and read back one present later, so the GPU is
/// never waited for: a frame reaches the tap when the next one is
/// presented. Runs on the UI thread. dove's automation `record` sets it;
/// nothing else does, and with none set a present only reads one atomic.
pub type FrameTap = Box<dyn FnMut(isize, std::time::Instant, u32, u32, Vec<u8>) + Send>;

static FRAME_TAP_ON: AtomicBool = AtomicBool::new(false);
/// Bumped by each [`set_frame_tap`]: a window draws its next frame whole.
static FRAME_TAP_GENERATION: AtomicU64 = AtomicU64::new(0);
static FRAME_TAP: Mutex<Option<FrameTap>> = Mutex::new(None);

/// dove patch (frame tap): set (or, with `None`, remove) the [`FrameTap`].
pub fn set_frame_tap(tap: Option<FrameTap>) {
    let mut slot = FRAME_TAP.lock().unwrap_or_else(PoisonError::into_inner);
    FRAME_TAP_ON.store(tap.is_some(), Ordering::Release);
    FRAME_TAP_GENERATION.fetch_add(1, Ordering::AcqRel);
    *slot = tap;
}

pub(crate) struct DirectXRenderer {
    hwnd: HWND,
    atlas: Arc<DirectXAtlas>,
    devices: Option<DirectXRendererDevices>,
    resources: Option<DirectXResources>,
    globals: DirectXGlobalElements,
    pipelines: DirectXRenderPipelines,
    direct_composition: Option<DirectComposition>,
    font_info: &'static FontInfo,

    width: u32,
    height: u32,

    /// Whether we want to skip drwaing due to device lost events.
    ///
    /// In that case we want to discard the first frame that we draw as we got reset in the middle of a frame
    /// meaning we lost all the allocated gpu textures and scene resources.
    skip_draws: bool,

    /// dove patch (backdrop blur): created by the first blur drawn.
    backdrop_blur: Option<backdrop_blur::BackdropBlurRenderer>,

    /// dove patch (partial repaint)
    repaint: Repaint,

    /// dove patch (frame tap): the tap generation this window last drew
    /// for.
    tap_generation: u64,
    /// dove patch (frame tap): two staging textures the frames are copied
    /// into in turn, which of them the next frame takes, and when each
    /// copied frame waiting to be read was presented.
    tap_ring: [Option<ID3D11Texture2D>; 2],
    tap_next: usize,
    tap_pending: [Option<std::time::Instant>; 2],
}

/// dove patch (partial repaint): how frames reach the window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RepaintMode {
    /// Every frame handed over is drawn whole and presented, as GPUI does
    /// (the default on a graphics card, `DOVE_REPAINT=full`).
    Full,
    /// Only what a frame changed is drawn and presented, and a frame that
    /// changed nothing is neither (the default on a software adapter,
    /// `DOVE_REPAINT=partial`).
    Partial,
    /// As `Partial`, and every frame drawn in part is then drawn whole and
    /// the two compared pixel by pixel; differences go to stderr
    /// (`DOVE_REPAINT=check`).
    Check,
}

impl RepaintMode {
    /// `DOVE_REPAINT` when it names a mode; else partial where a software
    /// adapter draws, every pixel on the processor, and full on a graphics
    /// card, where drawing the whole frame costs less than comparing frames
    /// and painting in part (vendor/README.md, "partial repaint").
    fn of(devices: &DirectXRendererDevices) -> Self {
        match std::env::var("DOVE_REPAINT").as_deref() {
            Ok("full") => Self::Full,
            Ok("partial") => Self::Partial,
            Ok("check") => Self::Check,
            _ => {
                let software = unsafe { devices.adapter.GetDesc1() }
                    .is_ok_and(|desc| desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
                if software { Self::Partial } else { Self::Full }
            }
        }
    }
}

/// dove patch (partial repaint): what the renderer knows of the frames in
/// the swap chain's buffers.
struct Repaint {
    mode: RepaintMode,
    /// Whether `shown` and `history` describe what the buffers hold. False
    /// until a frame is presented, and after anything that may have changed
    /// the buffers or the meaning of the marks.
    known: bool,
    /// The marks of the frame presented last.
    shown: damage::Marks,
    /// Those of the frame being drawn.
    next: damage::Marks,
    differ: damage::Differ,
    /// [`Scene::generation`] of the frame presented last.
    generation: u64,
    background: WindowBackgroundAppearance,
    /// [`DirectXAtlas::rewrites`] when the frame presented last was drawn.
    atlas_rewrites: u64,
    /// What each of the frames presented before the last one changed,
    /// newest first: with what the last one changed, the damage since the
    /// frame the back buffer holds.
    history: [damage::Damage; BUFFER_COUNT - 1],
    /// Whether the last `draw` put a frame on screen.
    presented: bool,
    /// False once a present with dirty rects was refused: frames are then
    /// still painted in part, but presented whole.
    dirty_presents: bool,
    /// False once the buffer of the frame presented last could not be
    /// copied from: every frame is then painted whole.
    copies: bool,
    /// `DOVE_REPAINT_LOG=1`: what frames cost, to stderr.
    log: Option<RepaintLog>,
    /// `Check`: what was compared.
    check: RepaintCheck,
}

impl Repaint {
    fn new(mode: RepaintMode) -> Self {
        Self {
            mode,
            known: false,
            shown: Default::default(),
            next: Default::default(),
            differ: Default::default(),
            generation: 0,
            background: WindowBackgroundAppearance::Opaque,
            atlas_rewrites: 0,
            history: std::array::from_fn(|_| damage::Damage::Full),
            presented: false,
            dirty_presents: true,
            copies: true,
            log: std::env::var("DOVE_REPAINT_LOG").ok().map(|what| RepaintLog {
                each: what == "frames",
                ..Default::default()
            }),
            check: Default::default(),
        }
    }
}

/// dove patch (partial repaint), `DOVE_REPAINT=check`: how many frames
/// painted in part and how many taken as unchanged were compared with the
/// whole frame, how many differed, and the pixels of the frame presented
/// last.
#[derive(Default)]
struct RepaintCheck {
    in_part: u64,
    unchanged: u64,
    differed: u64,
    shown: Vec<u8>,
}

/// dove patch (partial repaint): `DOVE_REPAINT_LOG=1` prints, every 120
/// frames handed over, how many were not drawn, drawn whole (and why) and
/// drawn in part, how much of the window the latter painted, and how long
/// comparing the frames took. `DOVE_REPAINT_LOG=frames` also prints, for
/// every frame presented, its number, how much of the window was painted
/// for it and the rects it changed.
#[derive(Default)]
struct RepaintLog {
    each: bool,
    /// Frames presented since the renderer was made.
    presented: u64,
    frames: u32,
    same: u32,
    /// Frames drawn whole, by reason.
    whole: Vec<(&'static str, u32)>,
    partial: u32,
    rects: u32,
    painted_permille: u64,
    compare_micros: u64,
}

impl RepaintLog {
    fn whole(&mut self, reason: &'static str) {
        match self.whole.iter_mut().find(|(known, _)| *known == reason) {
            Some((_, count)) => *count += 1,
            None => self.whole.push((reason, 1)),
        }
    }

    fn frame(&mut self) {
        self.frames += 1;
        if self.frames < 120 {
            return;
        }
        let partial = self.partial.max(1) as u64;
        let whole: u32 = self.whole.iter().map(|(_, count)| count).sum();
        let reasons: Vec<String> = self
            .whole
            .iter()
            .map(|(reason, count)| format!("{count} {reason}"))
            .collect();
        eprintln!(
            "dove repaint: {} frames: {} unchanged, {} whole ({}), {} in part ({:.1}% of the window in {:.1} rects), comparing took {} us a frame",
            self.frames,
            self.same,
            whole,
            reasons.join(", "),
            self.partial,
            self.painted_permille as f64 / partial as f64 / 10.,
            self.rects as f64 / partial as f64,
            self.compare_micros / (whole + self.partial).max(1) as u64,
        );
        *self = Self {
            each: self.each,
            presented: self.presented,
            ..Default::default()
        };
    }
}

/// Direct3D objects
#[derive(Clone)]
pub(crate) struct DirectXRendererDevices {
    pub(crate) adapter: IDXGIAdapter1,
    pub(crate) dxgi_factory: IDXGIFactory6,
    pub(crate) device: ID3D11Device,
    pub(crate) device_context: ID3D11DeviceContext,
    /// dove patch (partial repaint): for `ClearView`, which clears a rect.
    /// Without it every frame is drawn whole.
    device_context1: Option<ID3D11DeviceContext1>,
    dxgi_device: Option<IDXGIDevice>,
    annotation: Option<ID3DUserDefinedAnnotation>,
}

struct DirectXResources {
    // Direct3D rendering objects
    swap_chain: IDXGISwapChain1,
    render_target: Option<ID3D11Texture2D>,
    render_target_view: Option<ID3D11RenderTargetView>,

    // Path intermediate textures (with MSAA)
    path_intermediate_texture: ID3D11Texture2D,
    path_intermediate_srv: Option<ID3D11ShaderResourceView>,
    path_intermediate_msaa_texture: ID3D11Texture2D,
    path_intermediate_msaa_view: Option<ID3D11RenderTargetView>,

    // Cached viewport
    viewport: D3D11_VIEWPORT,

    /// dove patch (partial repaint): the state frames are drawn with, and
    /// the same with the scissor test on, for a frame painted in part.
    rasterizer_state: ID3D11RasterizerState,
    scissor_rasterizer_state: ID3D11RasterizerState,
}

struct DirectXRenderPipelines {
    shadow_pipeline: PipelineState<Shadow>,
    quad_pipeline: PipelineState<Quad>,
    path_rasterization_pipeline: PipelineState<PathRasterizationSprite>,
    path_sprite_pipeline: PipelineState<PathSprite>,
    underline_pipeline: PipelineState<Underline>,
    mono_sprites: PipelineState<MonochromeSprite>,
    subpixel_sprites: PipelineState<SubpixelSprite>,
    poly_sprites: PipelineState<PolychromeSprite>,
}

struct DirectXGlobalElements {
    global_params_buffer: Option<ID3D11Buffer>,
    batch_params_buffer: Option<ID3D11Buffer>,
    sampler: Option<ID3D11SamplerState>,
}

struct Annotation<'a>(&'a ID3DUserDefinedAnnotation);

impl<'a> Annotation<'a> {
    fn new(annotation: &'a ID3DUserDefinedAnnotation, label: HSTRING) -> Self {
        unsafe { annotation.BeginEvent(&label) };
        Self(annotation)
    }
}

impl Drop for Annotation<'_> {
    fn drop(&mut self) {
        unsafe { self.0.EndEvent() };
    }
}

struct DirectComposition {
    comp_device: IDCompositionDevice,
    comp_target: IDCompositionTarget,
    comp_visual: IDCompositionVisual,
}

impl DirectXRendererDevices {
    pub(crate) fn new(
        directx_devices: &DirectXDevices,
        disable_direct_composition: bool,
    ) -> Result<Self> {
        let DirectXDevices {
            adapter,
            dxgi_factory,
            device,
            device_context,
        } = directx_devices;
        let dxgi_device = if disable_direct_composition {
            None
        } else {
            Some(device.cast().context("Creating DXGI device")?)
        };
        let annotation = device_context.cast().ok();

        Ok(Self {
            adapter: adapter.clone(),
            dxgi_factory: dxgi_factory.clone(),
            device: device.clone(),
            device_context: device_context.clone(),
            device_context1: device_context.cast().ok(), // dove patch (partial repaint)
            dxgi_device,
            annotation,
        })
    }
}

impl DirectXRenderer {
    pub(crate) fn new(
        hwnd: HWND,
        directx_devices: &DirectXDevices,
        disable_direct_composition: bool,
    ) -> Result<Self> {
        if disable_direct_composition {
            log::info!("Direct Composition is disabled.");
        }

        let devices = DirectXRendererDevices::new(directx_devices, disable_direct_composition)
            .context("Creating DirectX devices")?;
        let atlas = Arc::new(DirectXAtlas::new(&devices.device, &devices.device_context));
        let repaint = Repaint::new(RepaintMode::of(&devices)); // dove patch (partial repaint)

        let resources = DirectXResources::new(&devices, 1, 1, hwnd, disable_direct_composition)
            .context("Creating DirectX resources")?;
        let globals = DirectXGlobalElements::new(&devices.device)
            .context("Creating DirectX global elements")?;
        let pipelines = DirectXRenderPipelines::new(&devices.device)
            .context("Creating DirectX render pipelines")?;

        let direct_composition = if disable_direct_composition {
            None
        } else {
            let composition = DirectComposition::new(devices.dxgi_device.as_ref().unwrap(), hwnd)
                .context("Creating DirectComposition")?;
            composition
                .set_swap_chain(&resources.swap_chain)
                .context("Setting swap chain for DirectComposition")?;
            Some(composition)
        };

        Ok(DirectXRenderer {
            hwnd,
            atlas,
            devices: Some(devices),
            resources: Some(resources),
            globals,
            pipelines,
            direct_composition,
            font_info: Self::get_font_info(),
            width: 1,
            height: 1,
            skip_draws: false,
            backdrop_blur: None, // dove patch (backdrop blur)
            repaint, // dove patch (partial repaint)
            tap_generation: 0, // dove patch (frame tap)
            tap_ring: [None, None],
            tap_next: 0,
            tap_pending: [None, None],
        })
    }

    pub(crate) fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.atlas.clone()
    }

    /// dove patch (partial repaint): `clear_color` is `None` for a frame
    /// painted in part, which clears its rects itself.
    fn pre_draw(&self, clear_color: Option<&[f32; 4]>) -> Result<()> {
        let resources = self.resources.as_ref().expect("resources missing");
        let device_context = &self
            .devices
            .as_ref()
            .expect("devices missing")
            .device_context;
        update_buffer(
            device_context,
            self.globals.global_params_buffer.as_ref().unwrap(),
            &[GlobalParams {
                gamma_ratios: self.font_info.gamma_ratios,
                viewport_size: [resources.viewport.Width, resources.viewport.Height],
                grayscale_enhanced_contrast: self.font_info.grayscale_enhanced_contrast,
                subpixel_enhanced_contrast: self.font_info.subpixel_enhanced_contrast,
                is_bgr: self.font_info.is_bgr as u32,
                _pad: [0; 3],
            }],
        )?;
        unsafe {
            if let Some(clear_color) = clear_color {
                device_context.ClearRenderTargetView(
                    resources
                        .render_target_view
                        .as_ref()
                        .context("missing render target view")?,
                    clear_color,
                );
            }
            device_context
                .OMSetRenderTargets(Some(slice::from_ref(&resources.render_target_view)), None);
            device_context.RSSetViewports(Some(slice::from_ref(&resources.viewport)));
            device_context
                .VSSetConstantBuffers(0, Some(slice::from_ref(&self.globals.global_params_buffer)));
            device_context
                .VSSetConstantBuffers(1, Some(slice::from_ref(&self.globals.batch_params_buffer)));
            device_context
                .PSSetConstantBuffers(0, Some(slice::from_ref(&self.globals.global_params_buffer)));
        }
        Ok(())
    }

    #[inline]
    fn present(&mut self) -> Result<()> {
        self.tap_frame(); // dove patch (frame tap)
        let result = unsafe {
            self.resources
                .as_ref()
                .expect("resources missing")
                .swap_chain
                .Present(0, DXGI_PRESENT(0))
        };
        result.ok().context("Presenting swap chain failed")
    }

    /// dove patch (partial repaint): presents a frame of which only `dirty`
    /// differs from the one presented before, so the compositor (and a
    /// remote-desktop encoder behind it) takes only those rects. The buffer
    /// holds the whole frame all the same, so where such a present is
    /// refused the frame is presented whole, from then on.
    fn present_dirty(&mut self, dirty: &[damage::Rect]) -> Result<()> {
        if !self.repaint.dirty_presents {
            return self.present();
        }
        self.tap_frame(); // dove patch (frame tap)
        let mut rects = [RECT::default(); damage::MAX_RECTS];
        for (rect, dirty) in rects.iter_mut().zip(dirty) {
            *rect = scissor_rect(dirty);
        }
        let parameters = DXGI_PRESENT_PARAMETERS {
            DirtyRectsCount: dirty.len().min(rects.len()) as u32,
            pDirtyRects: rects.as_mut_ptr(),
            pScrollRect: std::ptr::null_mut(),
            pScrollOffset: std::ptr::null_mut(),
        };
        let result = unsafe {
            self.resources
                .as_ref()
                .expect("resources missing")
                .swap_chain
                .Present1(0, DXGI_PRESENT(0), &parameters)
        };
        if let Err(error) = result.ok() {
            log::warn!("presenting dirty rects failed ({error}); presenting whole frames");
            self.repaint.dirty_presents = false;
            return self.present();
        }
        Ok(())
    }

    pub(crate) fn handle_device_lost(&mut self, directx_devices: &DirectXDevices) -> Result<()> {
        try_to_recover_from_device_lost(|| {
            self.handle_device_lost_impl(directx_devices)
                .context("DirectXRenderer handling device lost")
        })
    }

    fn handle_device_lost_impl(&mut self, directx_devices: &DirectXDevices) -> Result<()> {
        let disable_direct_composition = self.direct_composition.is_none();

        unsafe {
            #[cfg(debug_assertions)]
            if let Some(devices) = &self.devices {
                report_live_objects(&devices.device)
                    .context("Failed to report live objects after device lost")
                    .log_err();
            }

            self.resources.take();
            self.backdrop_blur.take(); // dove patch (backdrop blur)
            self.repaint.known = false; // dove patch (partial repaint)
            // dove patch (frame tap): the staging textures are the old device's.
            self.tap_ring = [None, None];
            self.tap_pending = [None, None];
            if let Some(devices) = &self.devices {
                devices.device_context.OMSetRenderTargets(None, None);
                devices.device_context.ClearState();
                devices.device_context.Flush();
                #[cfg(debug_assertions)]
                report_live_objects(&devices.device)
                    .context("Failed to report live objects after device lost")
                    .log_err();
            }

            self.direct_composition.take();
            self.devices.take();
        }

        let devices = DirectXRendererDevices::new(directx_devices, disable_direct_composition)
            .context("Recreating DirectX devices")?;
        let resources = DirectXResources::new(
            &devices,
            self.width,
            self.height,
            self.hwnd,
            disable_direct_composition,
        )
        .context("Creating DirectX resources")?;
        let globals = DirectXGlobalElements::new(&devices.device)
            .context("Creating DirectXGlobalElements")?;
        let pipelines = DirectXRenderPipelines::new(&devices.device)
            .context("Creating DirectXRenderPipelines")?;

        let direct_composition = if disable_direct_composition {
            None
        } else {
            let composition =
                DirectComposition::new(devices.dxgi_device.as_ref().unwrap(), self.hwnd)?;
            composition.set_swap_chain(&resources.swap_chain)?;
            Some(composition)
        };

        self.atlas
            .handle_device_lost(&devices.device, &devices.device_context);

        unsafe {
            devices
                .device_context
                .OMSetRenderTargets(Some(slice::from_ref(&resources.render_target_view)), None);
        }
        // dove patch (partial repaint): another device may be another adapter.
        self.repaint.mode = RepaintMode::of(&devices);
        self.devices = Some(devices);
        self.resources = Some(resources);
        self.globals = globals;
        self.pipelines = pipelines;
        self.direct_composition = direct_composition;
        self.skip_draws = true;
        Ok(())
    }

    pub(crate) fn draw(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<()> {
        self.repaint.presented = false; // dove patch (partial repaint)
        // dove patch (frame tap): a new tap gets a whole first frame, even
        // where only changes are drawn.
        if FRAME_TAP_ON.load(Ordering::Acquire) {
            let generation = FRAME_TAP_GENERATION.load(Ordering::Acquire);
            if generation != self.tap_generation {
                self.tap_generation = generation;
                self.repaint.known = false;
                // Frames copied for an earlier tap aren't this one's.
                self.tap_pending = [None, None];
            }
        }
        if self.skip_draws {
            // skip drawing this frame, we just recovered from a device lost event
            // and so likely do not have the textures anymore that are required for drawing
            return Ok(());
        }
        // dove patch (partial repaint)
        if self.repaint.mode != RepaintMode::Full {
            let result = self.draw_changed(scene, background_appearance);
            if result.is_err() {
                self.repaint.known = false;
            }
            return result;
        }
        self.render(scene, background_appearance)?;
        self.present()?;
        self.repaint.presented = true;
        Ok(())
    }

    /// dove patch (partial repaint): whether the last [`Self::draw`] put a
    /// frame on screen.
    pub(crate) fn presented_last_draw(&self) -> bool {
        self.repaint.presented
    }

    /// dove patch (frame tap): while a [`FrameTap`] is set, copies the
    /// back buffer, about to be presented, and hands over the one before.
    fn tap_frame(&mut self) {
        if !FRAME_TAP_ON.load(Ordering::Acquire) {
            if self.tap_ring.iter().any(Option::is_some) {
                self.tap_ring = [None, None];
                self.tap_pending = [None, None];
            }
            return;
        }
        if let Err(error) = self.tap_copy() {
            log::warn!("frame tap: {error:#}");
        }
    }

    /// dove patch (frame tap): hands the frame copied at the previous
    /// present to the tap, and copies this one.
    fn tap_copy(&mut self) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = &devices.device_context;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target = resources.render_target.as_ref().context("render target missing")?;
        let slot = self.tap_next;
        let older = slot ^ 1;
        if let (Some(at), Some(staging)) = (self.tap_pending[older].take(), &self.tap_ring[older]) {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { staging.GetDesc(&mut desc) };
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
            let row_bytes = desc.Width as usize * 4;
            let mut pixels = Vec::with_capacity(row_bytes * desc.Height as usize);
            // SAFETY: the mapping holds `RowPitch * Height` readable bytes
            // with `RowPitch >= row_bytes`.
            unsafe {
                let source = mapped.pData as *const u8;
                for row in 0..desc.Height as usize {
                    pixels.extend_from_slice(slice::from_raw_parts(source.add(row * mapped.RowPitch as usize), row_bytes));
                }
                context.Unmap(staging, 0);
            }
            let mut tap = FRAME_TAP.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(tap) = tap.as_mut() {
                tap(self.hwnd.0 as isize, at, desc.Width, desc.Height, pixels);
            }
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { render_target.GetDesc(&mut desc) };
        let fits = self.tap_ring[slot].as_ref().is_some_and(|staging| {
            let mut have = D3D11_TEXTURE2D_DESC::default();
            unsafe { staging.GetDesc(&mut have) };
            (have.Width, have.Height, have.Format) == (desc.Width, desc.Height, desc.Format)
        });
        if !fits {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut staging = None;
            unsafe { devices.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
            self.tap_ring[slot] = Some(staging.context("creating a staging texture")?);
        }
        if let Some(staging) = &self.tap_ring[slot] {
            unsafe { context.CopyResource(staging, render_target) };
            self.tap_pending[slot] = Some(std::time::Instant::now());
            self.tap_next = older;
        }
        Ok(())
    }

    /// dove patch (partial repaint): draws and presents what `scene`
    /// changed since the frame presented last; nothing when that is nothing.
    ///
    /// The frames are compared by their marks ([`damage`]). The back buffer
    /// of the flip-sequential swap chain holds the frame of `BUFFER_COUNT`
    /// presents ago: what it lacks of the frame presented last (what the
    /// frames between changed) is copied from the buffer that holds that
    /// one, and what this frame changed is painted over it, clipped by the
    /// scissor rect, one rect at a time, and presented as dirty. The whole
    /// frame is painted, as before the patch, whenever the marks can't tell
    /// the pixels or there is no last frame to start from: no frame
    /// presented yet, a resize, a lost device, a frame rendered for an
    /// image, another clear colour, an atlas texture rewritten in place,
    /// bounds that are not finite, no `ClearView`, no access to the last
    /// frame's buffer, or a failed draw or present.
    fn draw_changed(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<()> {
        let started = std::time::Instant::now();
        let frame = damage::Rect::new(0, 0, self.width as i32, self.height as i32);
        let (width, height) = (self.width, self.height);
        let atlas_rewrites = self.atlas.rewrites();
        let can_clear_rects = self
            .devices
            .as_ref()
            .is_some_and(|devices| devices.device_context1.is_some());
        let repaint = &mut self.repaint;
        if let Some(log) = &mut repaint.log {
            log.frame();
        }
        let same_surroundings = repaint.known
            && repaint.background == background_appearance
            && repaint.atlas_rewrites == atlas_rewrites;
        if same_surroundings && scene.generation() != 0 && scene.generation() == repaint.generation {
            // The very scene on screen, handed over again.
            if let Some(log) = &mut repaint.log {
                log.same += 1;
            }
            return Ok(());
        }

        repaint
            .next
            .of_scene(scene, frame, |blurs| backdrop_blur::reads(blurs, width, height));
        let blur_reads = repaint.next.kinds[damage::BLURS].iter().map(|mark| mark.reach);
        let mut whole = if !repaint.known {
            Some("no known frame in the buffers")
        } else if repaint.background != background_appearance {
            Some("another background")
        } else if repaint.atlas_rewrites != atlas_rewrites {
            Some("an atlas texture rewritten")
        } else if repaint.next.unbounded {
            Some("bounds that are not finite")
        } else if !can_clear_rects {
            Some("no ClearView")
        } else if !repaint.copies {
            Some("no access to the last frame's buffer")
        } else {
            None
        };
        let current = if whole.is_some() {
            damage::Damage::Full
        } else {
            let mut changed = damage::Rects::default();
            repaint.differ.diff(&repaint.shown, &repaint.next, &mut changed);
            if changed.is_empty() {
                // Another scene that draws the same pixels.
                std::mem::swap(&mut repaint.shown, &mut repaint.next);
                repaint.generation = scene.generation();
                if let Some(log) = &mut repaint.log {
                    log.same += 1;
                }
                if repaint.mode == RepaintMode::Check {
                    return self.check_against_whole(scene, background_appearance, None);
                }
                return Ok(());
            }
            // A blur over changed pixels changes too, and it reads its
            // backdrop as it was before the blur drew, which only a rect
            // that paints all of that backdrop can give it.
            changed.cover_touched(blur_reads);
            if damage::covers(&changed, frame) {
                whole = Some("most of the window changed");
            }
            damage::Damage::Rects(changed)
        };
        // What the back buffer lacks of the frame presented last.
        let stale = damage::stale(&repaint.history);
        let compare_micros = started.elapsed().as_micros() as u64;

        if whole.is_none()
            && let Err(error) = self.copy_last_frame(&stale)
        {
            log::warn!("copying the last frame failed ({error:#}); painting whole frames");
            self.repaint.copies = false;
            whole = Some("no access to the last frame's buffer");
        }
        let painted = match (whole, &current) {
            (None, damage::Damage::Rects(rects)) => Some(rects),
            _ => None,
        };

        match painted {
            Some(rects) => {
                // The marks tell each pass which primitives reach its rect.
                let marks = std::mem::take(&mut self.repaint.next);
                let drawn = self.render_rects(scene, background_appearance, rects.as_slice(), &marks);
                self.repaint.next = marks;
                drawn?;
                if self.repaint.mode == RepaintMode::Check {
                    self.check_against_whole(scene, background_appearance, Some(rects.as_slice()))?;
                }
                self.present_dirty(rects.as_slice())?;
            }
            None => {
                self.render(scene, background_appearance)?;
                if self.repaint.mode == RepaintMode::Check {
                    self.repaint.check.shown = self.read_render_target()?.2;
                }
                self.present()?;
            }
        }

        let repaint = &mut self.repaint;
        if let Some(log) = &mut repaint.log {
            log.compare_micros += compare_micros;
            log.presented += 1;
            if log.each {
                let share = painted.map_or(100., |rects| rects.area() as f64 * 100. / frame.area().max(1) as f64);
                eprintln!(
                    "dove repaint: frame {}: painted {share:.2}% of the window{}; changed {current:?}",
                    log.presented,
                    whole.map_or(String::new(), |reason| format!(" ({reason})")),
                );
            }
            match painted {
                None => log.whole(whole.unwrap_or("unknown")),
                Some(rects) => {
                    log.partial += 1;
                    log.rects += rects.as_slice().len() as u32;
                    log.painted_permille += (rects.area() * 1000 / frame.area().max(1)) as u64;
                }
            }
        }
        std::mem::swap(&mut repaint.shown, &mut repaint.next);
        repaint.known = true;
        repaint.generation = scene.generation();
        repaint.background = background_appearance;
        repaint.atlas_rewrites = atlas_rewrites;
        repaint.history.rotate_right(1);
        repaint.history[0] = current;
        repaint.presented = true;
        Ok(())
    }

    /// dove patch (partial repaint): makes the back buffer the frame
    /// presented last, by copying what it lacks of it (`stale`) from the
    /// buffer that holds that frame: of the swap chain's buffers, the last.
    fn copy_last_frame(&self, stale: &damage::Damage) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;
        let rects = match stale {
            damage::Damage::Rects(rects) if rects.is_empty() => return Ok(()),
            damage::Damage::Rects(rects) => rects.as_slice(),
            damage::Damage::Full => &[damage::Rect::new(0, 0, self.width as i32, self.height as i32)],
        };
        // Released before returning: the swap chain can only resize with no
        // reference to its buffers.
        let last: ID3D11Texture2D =
            unsafe { resources.swap_chain.GetBuffer(BUFFER_COUNT as u32 - 1) }.context("the last frame's buffer")?;
        for rect in rects {
            let from = D3D11_BOX {
                left: rect.x0 as u32,
                top: rect.y0 as u32,
                front: 0,
                right: rect.x1 as u32,
                bottom: rect.y1 as u32,
                back: 1,
            };
            unsafe {
                devices.device_context.CopySubresourceRegion(
                    render_target,
                    0,
                    rect.x0 as u32,
                    rect.y0 as u32,
                    0,
                    &last,
                    0,
                    Some(&from as *const _),
                );
            }
        }
        Ok(())
    }

    /// dove patch (partial repaint): draws `rects` of `scene` over the back
    /// buffer. Each rect is one pass: the scissor rect is set to it, it is
    /// cleared, and the frame's batches are drawn in order, but of each only
    /// the primitives whose mark reaches into the rect (`marks` are those of
    /// `scene`). A batch of paths and a run of blurs are drawn whole or not
    /// at all.
    fn render_rects(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
        rects: &[damage::Rect],
        marks: &damage::Marks,
    ) -> Result<()> {
        self.pre_draw(None)?;
        self.upload_scene_buffers(scene)?;
        if let Some(backdrop_blur) = &mut self.backdrop_blur {
            backdrop_blur.release_idle();
        }
        let clear_color = clear_color(background_appearance);
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = devices.device_context.clone();
        let context1 = devices
            .device_context1
            .clone()
            .context("ClearView unavailable")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target_view = resources
            .render_target_view
            .clone()
            .context("missing render target view")?;
        let rasterizer_state = resources.rasterizer_state.clone();
        unsafe { context.RSSetState(&resources.scissor_rasterizer_state) };

        let mut pass = |rect: &damage::Rect| -> Result<()> {
            let scissor = scissor_rect(rect);
            // Under an opaque quad that holds the whole rect nothing shows:
            // drawing starts with that quad, on whatever the rect holds.
            let covered_from = marks.covered_from(rect);
            let from = covered_from.unwrap_or(0);
            unsafe {
                context.RSSetScissorRects(Some(&[scissor]));
                if covered_from.is_none() {
                    context1.ClearView(&render_target_view, &clear_color, Some(&[scissor]));
                }
            }
            let (mut path_batch, mut blur_run) = (0, 0);
            for step in scene.batches_with_backdrop_blurs() {
                let batch = match step {
                    RenderStep::Batch(batch) => batch,
                    RenderStep::BackdropBlurs(range) => {
                        let mark = marks.kinds[damage::BLURS][blur_run];
                        blur_run += 1;
                        if mark.rank >= from && mark.reach.intersects(rect) {
                            self.draw_backdrop_blurs(&scene.backdrop_blurs[range], Some(scissor))?;
                        }
                        continue;
                    }
                };
                match batch {
                    PrimitiveBatch::Shadows(range) => {
                        damage::stretches(&marks.kinds[damage::SHADOWS][range.clone()], rect, from, |first, count| {
                            self.draw_shadows(range.start + first, count)
                        })?
                    }
                    PrimitiveBatch::Quads(range) => {
                        damage::stretches(&marks.kinds[damage::QUADS][range.clone()], rect, from, |first, count| {
                            self.draw_quads(range.start + first, count)
                        })?
                    }
                    PrimitiveBatch::Paths(range) => {
                        let mark = marks.kinds[damage::PATHS][path_batch];
                        path_batch += 1;
                        if mark.rank >= from && mark.reach.intersects(rect) {
                            let paths = &scene.paths[range];
                            self.draw_paths_to_intermediate(paths, Some(rect))?;
                            self.draw_paths_from_intermediate(paths)?;
                        }
                    }
                    PrimitiveBatch::Underlines(range) => damage::stretches(
                        &marks.kinds[damage::UNDERLINES][range.clone()],
                        rect,
                        from,
                        |first, count| self.draw_underlines(range.start + first, count),
                    )?,
                    PrimitiveBatch::MonochromeSprites { texture_id, range } => damage::stretches(
                        &marks.kinds[damage::MONOCHROME_SPRITES][range.clone()],
                        rect,
                        from,
                        |first, count| self.draw_monochrome_sprites(texture_id, range.start + first, count),
                    )?,
                    PrimitiveBatch::SubpixelSprites { texture_id, range } => damage::stretches(
                        &marks.kinds[damage::SUBPIXEL_SPRITES][range.clone()],
                        rect,
                        from,
                        |first, count| self.draw_subpixel_sprites(texture_id, range.start + first, count),
                    )?,
                    PrimitiveBatch::PolychromeSprites { texture_id, range } => damage::stretches(
                        &marks.kinds[damage::POLYCHROME_SPRITES][range.clone()],
                        rect,
                        from,
                        |first, count| self.draw_polychrome_sprites(texture_id, range.start + first, count),
                    )?,
                    PrimitiveBatch::Surfaces(_) => {}
                }
            }
            Ok(())
        };
        let drawn = rects.iter().try_for_each(&mut pass);
        unsafe { context.RSSetState(&rasterizer_state) };
        drawn
    }

    /// dove patch (partial repaint), `DOVE_REPAINT=check`: draws the frame
    /// whole over the back buffer and compares. With `rects`, the buffer was
    /// just painted in them, and the two must be the same. Without, the
    /// frame was taken as unchanged and not drawn, and the whole frame must
    /// be the one presented last. Differences go to stderr. The buffer is
    /// then put back as it was, so that the buffers hold what they would
    /// without the check.
    fn check_against_whole(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
        rects: Option<&[damage::Rect]>,
    ) -> Result<()> {
        let (width, height, held) = self.read_render_target()?;
        self.render(scene, background_appearance)?;
        let (_, _, whole) = self.read_render_target()?;
        let check = &mut self.repaint.check;
        let expected = if rects.is_some() { &held } else { &check.shown };
        let (mut differing, mut around) = (0u64, damage::Rect::default());
        if expected.len() == whole.len() {
            for (index, (a, b)) in expected.chunks_exact(4).zip(whole.chunks_exact(4)).enumerate() {
                if a != b {
                    let (x, y) = ((index as u32 % width) as i32, (index as u32 / width) as i32);
                    differing += 1;
                    around = around.union(&damage::Rect::new(x, y, x + 1, y + 1));
                }
            }
        }
        match rects {
            Some(_) => check.in_part += 1,
            None => check.unchanged += 1,
        }
        if differing > 0 {
            check.differed += 1;
            match rects {
                Some(rects) => eprintln!(
                    "dove repaint check: a frame of {width}x{height} painted in {rects:?} differs from the whole frame in {differing} pixels within {around:?}",
                ),
                None => eprintln!(
                    "dove repaint check: a frame of {width}x{height} taken as unchanged differs from the one on screen in {differing} pixels within {around:?}",
                ),
            }
        }
        if (check.in_part + check.unchanged) % 50 == 0 {
            eprintln!(
                "dove repaint check: {} frames painted in part and {} taken as unchanged compared with the whole frame, {} differed",
                check.in_part, check.unchanged, check.differed,
            );
        }
        if rects.is_some() {
            check.shown.clone_from(&held);
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;
        unsafe {
            devices.device_context.UpdateSubresource(
                render_target,
                0,
                None,
                held.as_ptr() as _,
                width * 4,
                0,
            );
        }
        Ok(())
    }

    /// dove patch (partial repaint): the render target's pixels, BGRA, row
    /// by row, with its size.
    fn read_render_target(&self) -> Result<(u32, u32, Vec<u8>)> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = &devices.device_context;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { render_target.GetDesc(&mut desc) };
        let (width, height) = (desc.Width, desc.Height);
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { devices.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
        let staging = staging.context("creating staging texture")?;
        unsafe { context.CopyResource(&staging, render_target) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let row_bytes = width as usize * 4;
        let mut pixels = vec![0u8; row_bytes * height as usize];
        // SAFETY: the mapping holds `RowPitch * height` readable bytes with
        // `RowPitch >= row_bytes`, and `pixels` is `row_bytes * height`.
        unsafe {
            let source = mapped.pData as *const u8;
            for row in 0..height as usize {
                std::ptr::copy_nonoverlapping(
                    source.add(row * mapped.RowPitch as usize),
                    pixels.as_mut_ptr().add(row * row_bytes),
                    row_bytes,
                );
            }
            context.Unmap(&staging, 0);
        }
        Ok((width, height, pixels))
    }

    /// Clear the render target for `background_appearance` and encode every
    /// primitive batch of `scene` into it, without presenting. Shared by
    /// [`draw`](Self::draw) (which then presents) and
    /// [`render_to_image`](Self::render_to_image) (which reads the target back
    /// instead), so the two cannot drift.
    fn render(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<()> {
        self.pre_draw(Some(&clear_color(background_appearance)))?;
        self.upload_scene_buffers(scene)?;
        // dove patch (backdrop blur): frees blur targets no frame has used for a while.
        if let Some(backdrop_blur) = &mut self.backdrop_blur {
            backdrop_blur.release_idle();
        }

        let annotation = self
            .devices
            .as_ref()
            .and_then(|devices| devices.annotation.clone())
            .filter(|annotation| unsafe { annotation.GetStatus().as_bool() });
        // dove patch (backdrop blur): was `scene.batches()`, which skips blurs.
        for step in scene.batches_with_backdrop_blurs() {
            let batch = match step {
                RenderStep::Batch(batch) => batch,
                RenderStep::BackdropBlurs(range) => {
                    let _annotation = annotation.as_ref().map(|annotation| {
                        Annotation::new(annotation, HSTRING::from("backdrop blurs"))
                    });
                    self.draw_backdrop_blurs(&scene.backdrop_blurs[range], None)?;
                    continue;
                }
            };
            let _annotation = annotation
                .as_ref()
                .map(|annotation| Annotation::new(annotation, HSTRING::from(batch.label())));
            match batch {
                PrimitiveBatch::Shadows(range) => self.draw_shadows(range.start, range.len()),
                PrimitiveBatch::Quads(range) => self.draw_quads(range.start, range.len()),
                PrimitiveBatch::Paths(range) => {
                    let paths = &scene.paths[range];
                    self.draw_paths_to_intermediate(paths, None)?;
                    self.draw_paths_from_intermediate(paths)
                }
                PrimitiveBatch::Underlines(range) => self.draw_underlines(range.start, range.len()),
                PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                    self.draw_monochrome_sprites(texture_id, range.start, range.len())
                }
                PrimitiveBatch::SubpixelSprites { texture_id, range } => {
                    self.draw_subpixel_sprites(texture_id, range.start, range.len())
                }
                PrimitiveBatch::PolychromeSprites { texture_id, range } => {
                    self.draw_polychrome_sprites(texture_id, range.start, range.len())
                }
                PrimitiveBatch::Surfaces(range) => self.draw_surfaces(&scene.surfaces[range]),
            }
            .with_context(|| {
                format!(
                    "scene too large:\
                    {} paths, {} shadows, {} quads, {} underlines, {} mono, {} subpixel, {} poly, {} surfaces",
                    scene.paths.len(),
                    scene.shadows.len(),
                    scene.quads.len(),
                    scene.underlines.len(),
                    scene.monochrome_sprites.len(),
                    scene.subpixel_sprites.len(),
                    scene.polychrome_sprites.len(),
                    scene.surfaces.len(),
                )
            })?;
        }
        Ok(())
    }

    /// Render `scene` to an offscreen CPU image **without presenting** so
    /// the window need never be shown or visible (the macOS headless path
    /// goes through MetalRenderer; this is the Windows analogue). Draws into
    /// the existing render target, copies it into a `D3D11_USAGE_STAGING`
    /// texture, maps it, and converts BGRA to RGBA.
    #[cfg(feature = "test-support")]
    pub(crate) fn render_to_image(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<image::RgbaImage> {
        // A pending device-lost recovery (`skip_draws`) leaves the atlas holding
        // tile references from the previous device; drawing before the forced
        // re-render rebuilds them panics in `DirectXAtlasTextures::texture`.
        anyhow::ensure!(
            !self.skip_draws,
            "render_to_image unavailable while recovering from a lost device"
        );
        // dove patch (partial repaint): the back buffer now holds a frame
        // that was not presented.
        self.repaint.known = false;
        self.render(scene, background_appearance)?;

        let devices = self.devices.as_ref().context("devices missing")?;
        let device = &devices.device;
        let context = &devices.device_context;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;

        // A CPU-readable copy of the render target.
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { render_target.GetDesc(&mut desc) };
        let width = desc.Width;
        let height = desc.Height;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            MipLevels: 1,
            ArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
        let staging = staging.context("creating staging texture")?;
        unsafe { context.CopyResource(&staging, render_target) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let row_bytes = (width as usize) * 4;
        let mut pixels = vec![0u8; row_bytes * height as usize];
        // SAFETY: `Map` succeeded, so `pData` points at `RowPitch * height`
        // readable bytes for as long as the mapping is held, and `RowPitch >=
        // row_bytes` (it only ever adds trailing padding). `pixels` is sized
        // `row_bytes * height`, so every copy stays in bounds on both sides,
        // and the regions cannot overlap (`pixels` is a fresh allocation).
        unsafe {
            let src = mapped.pData as *const u8;
            for row in 0..height as usize {
                let s = src.add(row * mapped.RowPitch as usize);
                let d = pixels.as_mut_ptr().add(row * row_bytes);
                std::ptr::copy_nonoverlapping(s, d, row_bytes);
            }
            context.Unmap(&staging, 0);
        }
        // The render target is BGRA; image::RgbaImage expects RGBA.
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        image::RgbaImage::from_raw(width, height, pixels)
            .context("Failed to build RgbaImage from staging readback")
    }

    pub(crate) fn resize(&mut self, new_size: Size<DevicePixels>) -> Result<()> {
        let width = new_size.width.0.max(1) as u32;
        let height = new_size.height.0.max(1) as u32;
        if self.width == width && self.height == height {
            return Ok(());
        }
        self.width = width;
        self.height = height;
        self.repaint.known = false; // dove patch (partial repaint)
        // dove patch (backdrop blur): its textures follow the window size.
        if let Some(backdrop_blur) = &mut self.backdrop_blur {
            backdrop_blur.resize();
        }

        // Clear the render target before resizing
        let devices = self.devices.as_ref().context("devices missing")?;
        unsafe { devices.device_context.OMSetRenderTargets(None, None) };
        let resources = self.resources.as_mut().context("resources missing")?;
        resources.render_target.take();
        resources.render_target_view.take();

        // Resizing the swap chain requires a call to the underlying DXGI adapter, which can return the device removed error.
        // The app might have moved to a monitor that's attached to a different graphics device.
        // When a graphics device is removed or reset, the desktop resolution often changes, resulting in a window size change.
        // But here we just return the error, because we are handling device lost scenarios elsewhere.
        unsafe {
            resources
                .swap_chain
                .ResizeBuffers(
                    BUFFER_COUNT as u32,
                    width,
                    height,
                    RENDER_TARGET_FORMAT,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
                .context("Failed to resize swap chain")?;
        }

        resources.recreate_resources(devices, width, height)?;

        unsafe {
            devices
                .device_context
                .OMSetRenderTargets(Some(slice::from_ref(&resources.render_target_view)), None);
        }

        Ok(())
    }

    fn upload_scene_buffers(&mut self, scene: &Scene) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;

        if !scene.shadows.is_empty() {
            self.pipelines.shadow_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.shadows,
            )?;
        }

        if !scene.quads.is_empty() {
            self.pipelines.quad_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.quads,
            )?;
        }

        if !scene.underlines.is_empty() {
            self.pipelines.underline_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.underlines,
            )?;
        }

        if !scene.monochrome_sprites.is_empty() {
            self.pipelines.mono_sprites.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.monochrome_sprites,
            )?;
        }

        if !scene.subpixel_sprites.is_empty() {
            self.pipelines.subpixel_sprites.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.subpixel_sprites,
            )?;
        }

        if !scene.polychrome_sprites.is_empty() {
            self.pipelines.poly_sprites.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.polychrome_sprites,
            )?;
        }

        Ok(())
    }

    fn draw_shadows(&mut self, start: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.shadow_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            start as u32,
            len as u32,
        )
    }

    fn draw_quads(&mut self, start: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.quad_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            start as u32,
            len as u32,
        )
    }

    /// dove patch (partial repaint): `scissor` is the rect a frame painted
    /// in part is clipped to. Then only that rect of the intermediate
    /// texture is cleared and drawn, a pixel wider than the rect, so that
    /// the copy to the frame filters over what a whole frame holds there.
    fn draw_paths_to_intermediate(
        &mut self,
        paths: &[Path<ScaledPixels>],
        scissor: Option<&damage::Rect>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }

        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        // Clear intermediate MSAA texture
        unsafe {
            match (scissor, &devices.device_context1) {
                (Some(rect), Some(context1)) => {
                    let frame = damage::Rect::new(0, 0, self.width as i32, self.height as i32);
                    let around = scissor_rect(&rect.dilate(1).intersect(&frame));
                    context1.ClearView(
                        resources.path_intermediate_msaa_view.as_ref().unwrap(),
                        &[0.0; 4],
                        Some(&[around]),
                    );
                    devices.device_context.RSSetScissorRects(Some(&[around]));
                }
                _ => devices.device_context.ClearRenderTargetView(
                    resources.path_intermediate_msaa_view.as_ref().unwrap(),
                    &[0.0; 4],
                ),
            }
            // Set intermediate MSAA texture as render target
            devices.device_context.OMSetRenderTargets(
                Some(slice::from_ref(&resources.path_intermediate_msaa_view)),
                None,
            );
        }

        // Collect all vertices and sprites for a single draw call
        let mut vertices = Vec::new();

        for path in paths {
            vertices.extend(path.vertices.iter().map(|v| PathRasterizationSprite {
                xy_position: v.xy_position,
                st_position: v.st_position,
                color: path.color,
                bounds: path.clipped_bounds(),
            }));
        }

        self.pipelines.path_rasterization_pipeline.update_buffer(
            &devices.device,
            &devices.device_context,
            &vertices,
        )?;

        self.pipelines.path_rasterization_pipeline.draw(
            &devices.device_context,
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            vertices.len() as u32,
            1,
        )?;

        // Resolve MSAA to non-MSAA intermediate texture
        unsafe {
            devices.device_context.ResolveSubresource(
                &resources.path_intermediate_texture,
                0,
                &resources.path_intermediate_msaa_texture,
                0,
                RENDER_TARGET_FORMAT,
            );
            // Restore main render target
            devices
                .device_context
                .OMSetRenderTargets(Some(slice::from_ref(&resources.render_target_view)), None);
            // dove patch (partial repaint)
            if let Some(rect) = scissor {
                devices
                    .device_context
                    .RSSetScissorRects(Some(&[scissor_rect(rect)]));
            }
        }

        Ok(())
    }

    fn draw_paths_from_intermediate(&mut self, paths: &[Path<ScaledPixels>]) -> Result<()> {
        let Some(first_path) = paths.first() else {
            return Ok(());
        };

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
                .collect::<Vec<_>>()
        } else {
            let mut bounds = first_path.clipped_bounds();
            for path in paths.iter().skip(1) {
                bounds = bounds.union(&path.clipped_bounds());
            }
            vec![PathSprite { bounds }]
        };

        let devices = self.devices.as_ref().context("devices missing")?;
        let resources = self.resources.as_ref().context("resources missing")?;
        self.pipelines.path_sprite_pipeline.update_buffer(
            &devices.device,
            &devices.device_context,
            &sprites,
        )?;

        // Draw the sprites with the path texture
        self.pipelines.path_sprite_pipeline.draw_with_texture(
            &devices.device_context,
            slice::from_ref(&resources.path_intermediate_srv),
            slice::from_ref(&self.globals.sampler),
            sprites.len() as u32,
        )
    }

    fn draw_underlines(&mut self, start: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.underline_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            start as u32,
            len as u32,
        )
    }

    fn draw_monochrome_sprites(
        &mut self,
        texture_id: AtlasTextureId,
        start: usize,
        len: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let Some(texture_view) = self.atlas.get_texture_view(texture_id) else {
            return Ok(());
        };
        self.pipelines.mono_sprites.draw_range_with_texture(
            &devices.device_context,
            &texture_view,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            start as u32,
            len as u32,
        )
    }

    fn draw_subpixel_sprites(
        &mut self,
        texture_id: AtlasTextureId,
        start: usize,
        len: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let Some(texture_view) = self.atlas.get_texture_view(texture_id) else {
            return Ok(());
        };
        self.pipelines.subpixel_sprites.draw_range_with_texture(
            &devices.device_context,
            &texture_view,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            start as u32,
            len as u32,
        )
    }

    fn draw_polychrome_sprites(
        &mut self,
        texture_id: AtlasTextureId,
        start: usize,
        len: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let Some(texture_view) = self.atlas.get_texture_view(texture_id) else {
            return Ok(());
        };
        self.pipelines.poly_sprites.draw_range_with_texture(
            &devices.device_context,
            &texture_view,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            start as u32,
            len as u32,
        )
    }

    fn draw_surfaces(&mut self, surfaces: &[PaintSurface]) -> Result<()> {
        if surfaces.is_empty() {
            return Ok(());
        }
        Ok(())
    }

    pub(crate) fn gpu_specs(&self) -> Result<GpuSpecs> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let desc = unsafe { devices.adapter.GetDesc1() }?;
        let is_software_emulated = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        let device_name = String::from_utf16_lossy(&desc.Description)
            .trim_matches(char::from(0))
            .to_string();
        let driver_name = match desc.VendorId {
            0x10DE => "NVIDIA Corporation".to_string(),
            0x1002 => "AMD Corporation".to_string(),
            0x8086 => "Intel Corporation".to_string(),
            id => format!("Unknown Vendor (ID: {:#X})", id),
        };
        let driver_version = match desc.VendorId {
            0x10DE => nvidia::get_driver_version(),
            0x1002 => amd::get_driver_version(),
            // For Intel and other vendors, we use the DXGI API to get the driver version.
            _ => dxgi::get_driver_version(&devices.adapter),
        }
        .context("Failed to get gpu driver info")
        .log_err()
        .unwrap_or("Unknown Driver".to_string());
        Ok(GpuSpecs {
            is_software_emulated,
            device_name,
            driver_name,
            driver_info: driver_version,
        })
    }

    pub(crate) fn get_font_info() -> &'static FontInfo {
        static CACHED_FONT_INFO: OnceLock<FontInfo> = OnceLock::new();
        CACHED_FONT_INFO.get_or_init(|| unsafe {
            let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let render_params: IDWriteRenderingParams1 =
                factory.CreateRenderingParams().unwrap().cast().unwrap();
            FontInfo {
                gamma_ratios: gpui::get_gamma_correction_ratios(render_params.GetGamma()),
                grayscale_enhanced_contrast: render_params.GetGrayscaleEnhancedContrast(),
                subpixel_enhanced_contrast: render_params.GetEnhancedContrast(),
                is_bgr: render_params.GetPixelGeometry() == DWRITE_PIXEL_GEOMETRY_BGR,
            }
        })
    }

    pub(crate) fn mark_drawable(&mut self) {
        self.skip_draws = false;
    }
}

impl DirectXResources {
    pub fn new(
        devices: &DirectXRendererDevices,
        width: u32,
        height: u32,
        hwnd: HWND,
        disable_direct_composition: bool,
    ) -> Result<Self> {
        let swap_chain = if disable_direct_composition {
            create_swap_chain(&devices.dxgi_factory, &devices.device, hwnd, width, height)?
        } else {
            create_swap_chain_for_composition(
                &devices.dxgi_factory,
                &devices.device,
                width,
                height,
            )?
        };

        let (
            render_target,
            render_target_view,
            path_intermediate_texture,
            path_intermediate_srv,
            path_intermediate_msaa_texture,
            path_intermediate_msaa_view,
            viewport,
        ) = create_resources(devices, &swap_chain, width, height)?;
        // dove patch (partial repaint): was `set_rasterizer_state`.
        let rasterizer_state = create_rasterizer_state(&devices.device, false)?;
        let scissor_rasterizer_state = create_rasterizer_state(&devices.device, true)?;
        unsafe { devices.device_context.RSSetState(&rasterizer_state) };

        Ok(Self {
            swap_chain,
            render_target: Some(render_target),
            render_target_view,
            path_intermediate_texture,
            path_intermediate_msaa_texture,
            path_intermediate_msaa_view,
            path_intermediate_srv,
            viewport,
            rasterizer_state,
            scissor_rasterizer_state,
        })
    }

    #[inline]
    fn recreate_resources(
        &mut self,
        devices: &DirectXRendererDevices,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let (
            render_target,
            render_target_view,
            path_intermediate_texture,
            path_intermediate_srv,
            path_intermediate_msaa_texture,
            path_intermediate_msaa_view,
            viewport,
        ) = create_resources(devices, &self.swap_chain, width, height)?;
        self.render_target = Some(render_target);
        self.render_target_view = render_target_view;
        self.path_intermediate_texture = path_intermediate_texture;
        self.path_intermediate_msaa_texture = path_intermediate_msaa_texture;
        self.path_intermediate_msaa_view = path_intermediate_msaa_view;
        self.path_intermediate_srv = path_intermediate_srv;
        self.viewport = viewport;
        Ok(())
    }
}

impl DirectXRenderPipelines {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let shadow_pipeline = PipelineState::new(
            device,
            "shadow_pipeline",
            ShaderModule::Shadow,
            4,
            create_blend_state(device)?,
        )?;
        let quad_pipeline = PipelineState::new(
            device,
            "quad_pipeline",
            ShaderModule::Quad,
            64,
            create_blend_state(device)?,
        )?;
        let path_rasterization_pipeline = PipelineState::new(
            device,
            "path_rasterization_pipeline",
            ShaderModule::PathRasterization,
            32,
            create_blend_state_for_path_rasterization(device)?,
        )?;
        let path_sprite_pipeline = PipelineState::new(
            device,
            "path_sprite_pipeline",
            ShaderModule::PathSprite,
            4,
            create_blend_state_for_path_sprite(device)?,
        )?;
        let underline_pipeline = PipelineState::new(
            device,
            "underline_pipeline",
            ShaderModule::Underline,
            4,
            create_blend_state(device)?,
        )?;
        let mono_sprites = PipelineState::new(
            device,
            "monochrome_sprite_pipeline",
            ShaderModule::MonochromeSprite,
            512,
            create_blend_state(device)?,
        )?;
        let subpixel_sprites = PipelineState::new(
            device,
            "subpixel_sprite_pipeline",
            ShaderModule::SubpixelSprite,
            512,
            create_blend_state_for_subpixel_rendering(device)?,
        )?;
        let poly_sprites = PipelineState::new(
            device,
            "polychrome_sprite_pipeline",
            ShaderModule::PolychromeSprite,
            16,
            create_blend_state(device)?,
        )?;

        Ok(Self {
            shadow_pipeline,
            quad_pipeline,
            path_rasterization_pipeline,
            path_sprite_pipeline,
            underline_pipeline,
            mono_sprites,
            subpixel_sprites,
            poly_sprites,
        })
    }
}

impl DirectComposition {
    pub fn new(dxgi_device: &IDXGIDevice, hwnd: HWND) -> Result<Self> {
        let comp_device = get_comp_device(dxgi_device)?;
        let comp_target = unsafe { comp_device.CreateTargetForHwnd(hwnd, false) }?;
        let comp_visual = unsafe { comp_device.CreateVisual() }?;

        Ok(Self {
            comp_device,
            comp_target,
            comp_visual,
        })
    }

    pub fn set_swap_chain(&self, swap_chain: &IDXGISwapChain1) -> Result<()> {
        unsafe {
            self.comp_visual.SetContent(swap_chain)?;
            self.comp_target.SetRoot(&self.comp_visual)?;
            self.comp_device.Commit()?;
        }
        Ok(())
    }
}

impl DirectXGlobalElements {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let global_params_buffer = create_constant_buffer::<GlobalParams>(device)?;
        let batch_params_buffer = create_constant_buffer::<BatchParams>(device)?;

        let sampler = unsafe {
            let desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_WRAP,
                AddressV: D3D11_TEXTURE_ADDRESS_WRAP,
                AddressW: D3D11_TEXTURE_ADDRESS_WRAP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_ALWAYS,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: D3D11_FLOAT32_MAX,
            };
            let mut output = None;
            device.CreateSamplerState(&desc, Some(&mut output))?;
            output
        };

        Ok(Self {
            global_params_buffer,
            batch_params_buffer,
            sampler,
        })
    }
}

#[derive(Debug, Default)]
#[repr(C)]
struct GlobalParams {
    gamma_ratios: [f32; 4],
    viewport_size: [f32; 2],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    _pad: [u32; 3],
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C, align(16))]
struct BatchParams {
    start_index: u32,
    _padding: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<BatchParams>() == 16);

struct PipelineState<T> {
    label: &'static str,
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    buffer: ID3D11Buffer,
    buffer_size: usize,
    view: Option<ID3D11ShaderResourceView>,
    blend_state: ID3D11BlendState,
    _marker: std::marker::PhantomData<T>,
}

impl<T> PipelineState<T> {
    fn new(
        device: &ID3D11Device,
        label: &'static str,
        shader_module: ShaderModule,
        buffer_size: usize,
        blend_state: ID3D11BlendState,
    ) -> Result<Self> {
        let vertex = {
            let raw_shader = RawShaderBytes::new(shader_module, ShaderTarget::Vertex)?;
            create_vertex_shader(device, raw_shader.as_bytes())?
        };
        let fragment = {
            let raw_shader = RawShaderBytes::new(shader_module, ShaderTarget::Fragment)?;
            create_fragment_shader(device, raw_shader.as_bytes())?
        };
        let buffer = create_buffer(device, std::mem::size_of::<T>(), buffer_size)?;
        let view = create_buffer_view(device, &buffer)?;

        Ok(PipelineState {
            label,
            vertex,
            fragment,
            buffer,
            buffer_size,
            view,
            blend_state,
            _marker: std::marker::PhantomData,
        })
    }

    fn update_buffer(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        data: &[T],
    ) -> Result<()> {
        if self.buffer_size < data.len() {
            let element_size = std::mem::size_of::<T>();
            let required_size = std::mem::size_of_val(data);
            anyhow::ensure!(
                required_size <= MAX_INSTANCE_BUFFER_SIZE,
                "{} buffer needs {required_size} bytes, above the maximum of {MAX_INSTANCE_BUFFER_SIZE}",
                self.label
            );
            let new_buffer_size = data
                .len()
                .next_power_of_two()
                .min(MAX_INSTANCE_BUFFER_SIZE / element_size);
            log::debug!(
                "Updating {} buffer size from {} to {}",
                self.label,
                self.buffer_size,
                new_buffer_size
            );
            let buffer = create_buffer(device, std::mem::size_of::<T>(), new_buffer_size)?;
            let view = create_buffer_view(device, &buffer)?;
            self.buffer = buffer;
            self.view = view;
            self.buffer_size = new_buffer_size;
        }
        update_buffer(device_context, &self.buffer, data)
    }

    fn draw(
        &self,
        device_context: &ID3D11DeviceContext,
        topology: D3D_PRIMITIVE_TOPOLOGY,
        vertex_count: u32,
        instance_count: u32,
    ) -> Result<()> {
        set_pipeline_state(
            device_context,
            slice::from_ref(&self.view),
            topology,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
        );
        unsafe {
            device_context.DrawInstanced(vertex_count, instance_count, 0, 0);
        }
        Ok(())
    }

    fn draw_with_texture(
        &self,
        device_context: &ID3D11DeviceContext,
        texture: &[Option<ID3D11ShaderResourceView>],
        sampler: &[Option<ID3D11SamplerState>],
        instance_count: u32,
    ) -> Result<()> {
        set_pipeline_state(
            device_context,
            slice::from_ref(&self.view),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
        );
        unsafe {
            device_context.PSSetSamplers(0, Some(sampler));
            device_context.VSSetShaderResources(0, Some(texture));
            device_context.PSSetShaderResources(0, Some(texture));

            device_context.DrawInstanced(4, instance_count, 0, 0);
        }
        Ok(())
    }

    fn draw_range(
        &self,
        device_context: &ID3D11DeviceContext,
        batch_params_buffer: &ID3D11Buffer,
        first_instance: u32,
        instance_count: u32,
    ) -> Result<()> {
        anyhow::ensure!(
            first_instance as usize + instance_count as usize <= self.buffer_size,
            "DirectX instance range exceeds the {} buffer",
            self.label
        );
        update_batch_start(device_context, batch_params_buffer, first_instance)?;
        set_pipeline_state(
            device_context,
            slice::from_ref(&self.view),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
        );
        unsafe {
            device_context.DrawInstanced(4, instance_count, 0, 0);
        }
        Ok(())
    }

    fn draw_range_with_texture(
        &self,
        device_context: &ID3D11DeviceContext,
        texture: &[Option<ID3D11ShaderResourceView>],
        batch_params_buffer: &ID3D11Buffer,
        sampler: &[Option<ID3D11SamplerState>],
        first_instance: u32,
        instance_count: u32,
    ) -> Result<()> {
        anyhow::ensure!(
            first_instance as usize + instance_count as usize <= self.buffer_size,
            "DirectX instance range exceeds the {} buffer",
            self.label
        );
        update_batch_start(device_context, batch_params_buffer, first_instance)?;
        set_pipeline_state(
            device_context,
            slice::from_ref(&self.view),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
        );
        unsafe {
            device_context.PSSetSamplers(0, Some(sampler));
            device_context.VSSetShaderResources(0, Some(texture));
            device_context.PSSetShaderResources(0, Some(texture));
            device_context.DrawInstanced(4, instance_count, 0, 0);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct PathRasterizationSprite {
    xy_position: Point<ScaledPixels>,
    st_position: Point<f32>,
    color: Background,
    bounds: Bounds<ScaledPixels>,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct PathSprite {
    bounds: Bounds<ScaledPixels>,
}

impl Drop for DirectXRenderer {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        if let Some(devices) = &self.devices {
            report_live_objects(&devices.device).ok();
        }
    }
}

#[inline]
fn get_comp_device(dxgi_device: &IDXGIDevice) -> Result<IDCompositionDevice> {
    Ok(unsafe { DCompositionCreateDevice(dxgi_device)? })
}

fn create_swap_chain_for_composition(
    dxgi_factory: &IDXGIFactory6,
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: RENDER_TARGET_FORMAT,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        // dove patch (backdrop blur): SHADER_INPUT lets the blur read the back
        // buffer without copying it. The compositor samples these buffers
        // anyway, so this costs nothing when no blur is drawn.
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | DXGI_USAGE_SHADER_INPUT,
        BufferCount: BUFFER_COUNT as u32,
        // Composition SwapChains only support the DXGI_SCALING_STRETCH Scaling.
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    Ok(unsafe { dxgi_factory.CreateSwapChainForComposition(device, &desc, None)? })
}

fn create_swap_chain(
    dxgi_factory: &IDXGIFactory6,
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1> {
    use windows::Win32::Graphics::Dxgi::DXGI_MWA_NO_ALT_ENTER;

    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: RENDER_TARGET_FORMAT,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        // dove patch (backdrop blur): see `create_swap_chain_for_composition`.
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | DXGI_USAGE_SHADER_INPUT,
        BufferCount: BUFFER_COUNT as u32,
        Scaling: DXGI_SCALING_NONE,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    };
    let swap_chain =
        unsafe { dxgi_factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }?;
    unsafe { dxgi_factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) }?;
    Ok(swap_chain)
}

#[inline]
fn create_resources(
    devices: &DirectXRendererDevices,
    swap_chain: &IDXGISwapChain1,
    width: u32,
    height: u32,
) -> Result<(
    ID3D11Texture2D,
    Option<ID3D11RenderTargetView>,
    ID3D11Texture2D,
    Option<ID3D11ShaderResourceView>,
    ID3D11Texture2D,
    Option<ID3D11RenderTargetView>,
    D3D11_VIEWPORT,
)> {
    let (render_target, render_target_view) =
        create_render_target_and_its_view(swap_chain, &devices.device)?;
    let (path_intermediate_texture, path_intermediate_srv) =
        create_path_intermediate_texture(&devices.device, width, height)?;
    let (path_intermediate_msaa_texture, path_intermediate_msaa_view) =
        create_path_intermediate_msaa_texture_and_view(&devices.device, width, height)?;
    let viewport = D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: width as f32,
        Height: height as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    };
    Ok((
        render_target,
        render_target_view,
        path_intermediate_texture,
        path_intermediate_srv,
        path_intermediate_msaa_texture,
        path_intermediate_msaa_view,
        viewport,
    ))
}

#[inline]
fn create_render_target_and_its_view(
    swap_chain: &IDXGISwapChain1,
    device: &ID3D11Device,
) -> Result<(ID3D11Texture2D, Option<ID3D11RenderTargetView>)> {
    let render_target: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0) }?;
    let mut render_target_view = None;
    unsafe { device.CreateRenderTargetView(&render_target, None, Some(&mut render_target_view))? };
    Ok((render_target, render_target_view))
}

#[inline]
fn create_path_intermediate_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, Option<ID3D11ShaderResourceView>)> {
    let texture = unsafe {
        let mut output = None;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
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
        device.CreateTexture2D(&desc, None, Some(&mut output))?;
        output.unwrap()
    };

    let mut shader_resource_view = None;
    unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut shader_resource_view))? };

    Ok((texture, Some(shader_resource_view.unwrap())))
}

#[inline]
fn create_path_intermediate_msaa_texture_and_view(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, Option<ID3D11RenderTargetView>)> {
    let msaa_texture = unsafe {
        let mut output = None;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: RENDER_TARGET_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: PATH_MULTISAMPLE_COUNT,
                Quality: D3D11_STANDARD_MULTISAMPLE_PATTERN.0 as u32,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        device.CreateTexture2D(&desc, None, Some(&mut output))?;
        output.unwrap()
    };
    let mut msaa_view = None;
    unsafe { device.CreateRenderTargetView(&msaa_texture, None, Some(&mut msaa_view))? };
    Ok((msaa_texture, Some(msaa_view.unwrap())))
}

/// dove patch (partial repaint): was `set_rasterizer_state`, which made the
/// state with the scissor test off and set it; a frame painted in part
/// draws with the scissor test on.
#[inline]
fn create_rasterizer_state(device: &ID3D11Device, scissor: bool) -> Result<ID3D11RasterizerState> {
    let desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        FrontCounterClockwise: false.into(),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: true.into(),
        ScissorEnable: scissor.into(),
        MultisampleEnable: true.into(),
        AntialiasedLineEnable: false.into(),
    };
    unsafe {
        let mut state = None;
        device.CreateRasterizerState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

/// dove patch (partial repaint): the colour a frame starts from.
fn clear_color(background_appearance: WindowBackgroundAppearance) -> [f32; 4] {
    match background_appearance {
        WindowBackgroundAppearance::Opaque => [1.0f32; 4],
        _ => [0.0f32; 4],
    }
}

/// dove patch (partial repaint)
fn scissor_rect(rect: &damage::Rect) -> RECT {
    RECT {
        left: rect.x0,
        top: rect.y0,
        right: rect.x1,
        bottom: rect.y1,
    }
}

// https://learn.microsoft.com/en-us/windows/win32/api/d3d11/ns-d3d11-d3d11_blend_desc
#[inline]
fn create_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC_ALPHA;
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_blend_state_for_subpixel_rendering(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC1_COLOR;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC1_COLOR;
    // It does not make sense to draw transparent subpixel-rendered text, since it cannot be meaningfully alpha-blended onto anything else.
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_ZERO;
    desc.RenderTarget[0].RenderTargetWriteMask =
        D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8 & !D3D11_COLOR_WRITE_ENABLE_ALPHA.0 as u8;

    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_blend_state_for_path_rasterization(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    // If the feature level is set to greater than D3D_FEATURE_LEVEL_9_3, the display
    // device performs the blend in linear space, which is ideal.
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_blend_state_for_path_sprite(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    // If the feature level is set to greater than D3D_FEATURE_LEVEL_9_3, the display
    // device performs the blend in linear space, which is ideal.
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_vertex_shader(device: &ID3D11Device, bytes: &[u8]) -> Result<ID3D11VertexShader> {
    unsafe {
        let mut shader = None;
        device.CreateVertexShader(bytes, None, Some(&mut shader))?;
        Ok(shader.unwrap())
    }
}

#[inline]
fn create_fragment_shader(device: &ID3D11Device, bytes: &[u8]) -> Result<ID3D11PixelShader> {
    unsafe {
        let mut shader = None;
        device.CreatePixelShader(bytes, None, Some(&mut shader))?;
        Ok(shader.unwrap())
    }
}

#[inline]
fn create_constant_buffer<T>(device: &ID3D11Device) -> Result<Option<ID3D11Buffer>> {
    const { assert!(std::mem::size_of::<T>() != 0 && std::mem::size_of::<T>().is_multiple_of(16)) };
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: std::mem::size_of::<T>() as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer)) }?;
    Ok(buffer)
}

#[inline]
fn create_buffer(
    device: &ID3D11Device,
    element_size: usize,
    buffer_size: usize,
) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: (element_size * buffer_size) as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
        StructureByteStride: element_size as u32,
    };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer)) }?;
    Ok(buffer.unwrap())
}

#[inline]
fn create_buffer_view(
    device: &ID3D11Device,
    buffer: &ID3D11Buffer,
) -> Result<Option<ID3D11ShaderResourceView>> {
    let mut view = None;
    unsafe { device.CreateShaderResourceView(buffer, None, Some(&mut view)) }?;
    Ok(view)
}

#[inline]
fn update_buffer<T>(
    device_context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    data: &[T],
) -> Result<()> {
    unsafe {
        let mut dest = std::mem::zeroed();
        device_context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut dest))?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), dest.pData as _, data.len());
        device_context.Unmap(buffer, 0);
    }
    Ok(())
}

#[inline]
fn update_batch_start(
    device_context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    first_instance: u32,
) -> Result<()> {
    update_buffer(
        device_context,
        buffer,
        &[BatchParams {
            start_index: first_instance,
            _padding: [0; 3],
        }],
    )
}

#[inline]
fn set_pipeline_state(
    device_context: &ID3D11DeviceContext,
    buffer_view: &[Option<ID3D11ShaderResourceView>],
    topology: D3D_PRIMITIVE_TOPOLOGY,
    vertex_shader: &ID3D11VertexShader,
    fragment_shader: &ID3D11PixelShader,
    blend_state: &ID3D11BlendState,
) {
    unsafe {
        device_context.VSSetShaderResources(1, Some(buffer_view));
        device_context.PSSetShaderResources(1, Some(buffer_view));
        device_context.IASetPrimitiveTopology(topology);
        device_context.VSSetShader(vertex_shader, None);
        device_context.PSSetShader(fragment_shader, None);
        device_context.OMSetBlendState(blend_state, None, 0xFFFFFFFF);
    }
}

#[cfg(debug_assertions)]
fn report_live_objects(device: &ID3D11Device) -> Result<()> {
    let debug_device: ID3D11Debug = device.cast()?;
    unsafe {
        debug_device.ReportLiveDeviceObjects(D3D11_RLDO_DETAIL)?;
    }
    Ok(())
}

const BUFFER_COUNT: usize = 3;

pub(crate) mod shader_resources {
    use anyhow::Result;

    #[cfg(debug_assertions)]
    use windows::{
        Win32::Graphics::Direct3D::{
            Fxc::{D3DCOMPILE_DEBUG, D3DCOMPILE_SKIP_OPTIMIZATION, D3DCompileFromFile},
            ID3DBlob,
        },
        core::{HSTRING, PCSTR},
    };

    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    pub(crate) enum ShaderModule {
        Quad,
        Shadow,
        Underline,
        PathRasterization,
        PathSprite,
        MonochromeSprite,
        SubpixelSprite,
        PolychromeSprite,
        // dove patch (backdrop blur)
        KawaseDown,
        KawaseUp,
        Gaussian,
        Backdrop,
    }

    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    pub(crate) enum ShaderTarget {
        Vertex,
        Fragment,
    }

    pub(crate) struct RawShaderBytes<'t> {
        inner: &'t [u8],

        #[cfg(debug_assertions)]
        _blob: ID3DBlob,
    }

    impl<'t> RawShaderBytes<'t> {
        pub(crate) fn new(module: ShaderModule, target: ShaderTarget) -> Result<Self> {
            #[cfg(not(debug_assertions))]
            {
                Ok(Self::from_bytes(module, target))
            }
            #[cfg(debug_assertions)]
            {
                let blob = build_shader_blob(module, target)?;
                let inner = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer() as *const u8,
                        blob.GetBufferSize(),
                    )
                };
                Ok(Self { inner, _blob: blob })
            }
        }

        pub(crate) fn as_bytes(&'t self) -> &'t [u8] {
            self.inner
        }

        #[cfg(not(debug_assertions))]
        fn from_bytes(module: ShaderModule, target: ShaderTarget) -> Self {
            let bytes = match module {
                ShaderModule::Quad => match target {
                    ShaderTarget::Vertex => QUAD_VERTEX_BYTES,
                    ShaderTarget::Fragment => QUAD_FRAGMENT_BYTES,
                },
                ShaderModule::Shadow => match target {
                    ShaderTarget::Vertex => SHADOW_VERTEX_BYTES,
                    ShaderTarget::Fragment => SHADOW_FRAGMENT_BYTES,
                },
                ShaderModule::Underline => match target {
                    ShaderTarget::Vertex => UNDERLINE_VERTEX_BYTES,
                    ShaderTarget::Fragment => UNDERLINE_FRAGMENT_BYTES,
                },
                ShaderModule::PathRasterization => match target {
                    ShaderTarget::Vertex => PATH_RASTERIZATION_VERTEX_BYTES,
                    ShaderTarget::Fragment => PATH_RASTERIZATION_FRAGMENT_BYTES,
                },
                ShaderModule::PathSprite => match target {
                    ShaderTarget::Vertex => PATH_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => PATH_SPRITE_FRAGMENT_BYTES,
                },
                ShaderModule::MonochromeSprite => match target {
                    ShaderTarget::Vertex => MONOCHROME_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => MONOCHROME_SPRITE_FRAGMENT_BYTES,
                },
                ShaderModule::SubpixelSprite => match target {
                    ShaderTarget::Vertex => SUBPIXEL_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => SUBPIXEL_SPRITE_FRAGMENT_BYTES,
                },
                ShaderModule::PolychromeSprite => match target {
                    ShaderTarget::Vertex => POLYCHROME_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => POLYCHROME_SPRITE_FRAGMENT_BYTES,
                },
                // dove patch (backdrop blur)
                ShaderModule::KawaseDown => match target {
                    ShaderTarget::Vertex => KAWASE_DOWN_VERTEX_BYTES,
                    ShaderTarget::Fragment => KAWASE_DOWN_FRAGMENT_BYTES,
                },
                ShaderModule::KawaseUp => match target {
                    ShaderTarget::Vertex => KAWASE_UP_VERTEX_BYTES,
                    ShaderTarget::Fragment => KAWASE_UP_FRAGMENT_BYTES,
                },
                ShaderModule::Gaussian => match target {
                    ShaderTarget::Vertex => GAUSSIAN_VERTEX_BYTES,
                    ShaderTarget::Fragment => GAUSSIAN_FRAGMENT_BYTES,
                },
                ShaderModule::Backdrop => match target {
                    ShaderTarget::Vertex => BACKDROP_VERTEX_BYTES,
                    ShaderTarget::Fragment => BACKDROP_FRAGMENT_BYTES,
                },
            };
            Self { inner: bytes }
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn build_shader_blob(entry: ShaderModule, target: ShaderTarget) -> Result<ID3DBlob> {
        unsafe {
            use windows::Win32::Graphics::{
                Direct3D::ID3DInclude, Hlsl::D3D_COMPILE_STANDARD_FILE_INCLUDE,
            };

            let entry = format!(
                "{}_{}\0",
                entry.as_str(),
                match target {
                    ShaderTarget::Vertex => "vertex",
                    ShaderTarget::Fragment => "fragment",
                }
            );
            let target = match target {
                ShaderTarget::Vertex => "vs_4_1\0",
                ShaderTarget::Fragment => "ps_4_1\0",
            };

            let mut compile_blob = None;
            let mut error_blob = None;
            let shader_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/shaders.hlsl")
                .canonicalize()?;

            let entry_point = PCSTR::from_raw(entry.as_ptr());
            let target_cstr = PCSTR::from_raw(target.as_ptr());

            // really dirty trick because winapi bindings are unhappy otherwise
            let include_handler = &std::mem::transmute::<usize, ID3DInclude>(
                D3D_COMPILE_STANDARD_FILE_INCLUDE as usize,
            );

            let ret = D3DCompileFromFile(
                &HSTRING::from(shader_path.to_str().unwrap()),
                None,
                include_handler,
                entry_point,
                target_cstr,
                D3DCOMPILE_DEBUG | D3DCOMPILE_SKIP_OPTIMIZATION,
                0,
                &mut compile_blob,
                Some(&mut error_blob),
            );
            if ret.is_err() {
                let Some(error_blob) = error_blob else {
                    return Err(anyhow::anyhow!("{ret:?}"));
                };

                let error_string =
                    std::ffi::CStr::from_ptr(error_blob.GetBufferPointer() as *const i8)
                        .to_string_lossy();
                log::error!("Shader compile error: {}", error_string);
                return Err(anyhow::anyhow!("Compile error: {}", error_string));
            }
            Ok(compile_blob.unwrap())
        }
    }

    #[cfg(not(debug_assertions))]
    include!(concat!(env!("OUT_DIR"), "/shaders_bytes.rs"));

    #[cfg(debug_assertions)]
    impl ShaderModule {
        pub fn as_str(self) -> &'static str {
            match self {
                ShaderModule::Quad => "quad",
                ShaderModule::Shadow => "shadow",
                ShaderModule::Underline => "underline",
                ShaderModule::PathRasterization => "path_rasterization",
                ShaderModule::PathSprite => "path_sprite",
                ShaderModule::MonochromeSprite => "monochrome_sprite",
                ShaderModule::SubpixelSprite => "subpixel_sprite",
                ShaderModule::PolychromeSprite => "polychrome_sprite",
                // dove patch (backdrop blur)
                ShaderModule::KawaseDown => "kawase_down",
                ShaderModule::KawaseUp => "kawase_up",
                ShaderModule::Gaussian => "gaussian",
                ShaderModule::Backdrop => "backdrop",
            }
        }
    }
}

mod nvidia {
    use std::{
        ffi::CStr,
        os::raw::{c_char, c_int, c_uint},
    };

    use anyhow::Result;
    use windows::{Win32::System::LibraryLoader::GetProcAddress, core::s};

    use crate::with_dll_library;

    // https://github.com/NVIDIA/nvapi/blob/7cb76fce2f52de818b3da497af646af1ec16ce27/nvapi_lite_common.h#L180
    const NVAPI_SHORT_STRING_MAX: usize = 64;

    // https://github.com/NVIDIA/nvapi/blob/7cb76fce2f52de818b3da497af646af1ec16ce27/nvapi_lite_common.h#L235
    #[allow(non_camel_case_types)]
    type NvAPI_ShortString = [c_char; NVAPI_SHORT_STRING_MAX];

    // https://github.com/NVIDIA/nvapi/blob/7cb76fce2f52de818b3da497af646af1ec16ce27/nvapi_lite_common.h#L447
    #[allow(non_camel_case_types)]
    type NvAPI_SYS_GetDriverAndBranchVersion_t = unsafe extern "C" fn(
        driver_version: *mut c_uint,
        build_branch_string: *mut NvAPI_ShortString,
    ) -> c_int;

    pub(super) fn get_driver_version() -> Result<String> {
        #[cfg(target_pointer_width = "64")]
        let nvidia_dll_name = s!("nvapi64.dll");
        #[cfg(target_pointer_width = "32")]
        let nvidia_dll_name = s!("nvapi.dll");

        with_dll_library(nvidia_dll_name, |nvidia_dll| unsafe {
            let nvapi_query_addr = GetProcAddress(nvidia_dll, s!("nvapi_QueryInterface"))
                .ok_or_else(|| anyhow::anyhow!("Failed to get nvapi_QueryInterface address"))?;
            let nvapi_query: extern "C" fn(u32) -> *mut () = std::mem::transmute(nvapi_query_addr);

            // https://github.com/NVIDIA/nvapi/blob/7cb76fce2f52de818b3da497af646af1ec16ce27/nvapi_interface.h#L41
            let nvapi_get_driver_version_ptr = nvapi_query(0x2926aaad);
            if nvapi_get_driver_version_ptr.is_null() {
                anyhow::bail!("Failed to get NVIDIA driver version function pointer");
            }
            let nvapi_get_driver_version: NvAPI_SYS_GetDriverAndBranchVersion_t =
                std::mem::transmute(nvapi_get_driver_version_ptr);

            let mut driver_version: c_uint = 0;
            let mut build_branch_string: NvAPI_ShortString = [0; NVAPI_SHORT_STRING_MAX];
            let result = nvapi_get_driver_version(
                &mut driver_version as *mut c_uint,
                &mut build_branch_string as *mut NvAPI_ShortString,
            );

            if result != 0 {
                anyhow::bail!(
                    "Failed to get NVIDIA driver version, error code: {}",
                    result
                );
            }
            let major = driver_version / 100;
            let minor = driver_version % 100;
            let branch_string = CStr::from_ptr(build_branch_string.as_ptr());
            Ok(format!(
                "{}.{} {}",
                major,
                minor,
                branch_string.to_string_lossy()
            ))
        })
    }
}

mod amd {
    use std::os::raw::{c_char, c_int, c_void};

    use anyhow::Result;
    use windows::{Win32::System::LibraryLoader::GetProcAddress, core::s};

    use crate::with_dll_library;

    // https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/blob/5d8812d703d0335741b6f7ffc37838eeb8b967f7/ags_lib/inc/amd_ags.h#L145
    const AGS_CURRENT_VERSION: i32 = (6 << 22) | (3 << 12);

    // https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/blob/5d8812d703d0335741b6f7ffc37838eeb8b967f7/ags_lib/inc/amd_ags.h#L204
    // This is an opaque type, using struct to represent it properly for FFI
    #[repr(C)]
    struct AGSContext {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct AGSGPUInfo {
        pub driver_version: *const c_char,
        pub radeon_software_version: *const c_char,
        pub num_devices: c_int,
        pub devices: *mut c_void,
    }

    // https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/blob/5d8812d703d0335741b6f7ffc37838eeb8b967f7/ags_lib/inc/amd_ags.h#L429
    #[allow(non_camel_case_types)]
    type agsInitialize_t = unsafe extern "C" fn(
        version: c_int,
        config: *const c_void,
        context: *mut *mut AGSContext,
        gpu_info: *mut AGSGPUInfo,
    ) -> c_int;

    // https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/blob/5d8812d703d0335741b6f7ffc37838eeb8b967f7/ags_lib/inc/amd_ags.h#L436
    #[allow(non_camel_case_types)]
    type agsDeInitialize_t = unsafe extern "C" fn(context: *mut AGSContext) -> c_int;

    pub(super) fn get_driver_version() -> Result<String> {
        #[cfg(target_pointer_width = "64")]
        let amd_dll_name = s!("amd_ags_x64.dll");
        #[cfg(target_pointer_width = "32")]
        let amd_dll_name = s!("amd_ags_x86.dll");

        with_dll_library(amd_dll_name, |amd_dll| unsafe {
            let ags_initialize_addr = GetProcAddress(amd_dll, s!("agsInitialize"))
                .ok_or_else(|| anyhow::anyhow!("Failed to get agsInitialize address"))?;
            let ags_deinitialize_addr = GetProcAddress(amd_dll, s!("agsDeInitialize"))
                .ok_or_else(|| anyhow::anyhow!("Failed to get agsDeInitialize address"))?;

            let ags_initialize: agsInitialize_t = std::mem::transmute(ags_initialize_addr);
            let ags_deinitialize: agsDeInitialize_t = std::mem::transmute(ags_deinitialize_addr);

            let mut context: *mut AGSContext = std::ptr::null_mut();
            let mut gpu_info: AGSGPUInfo = AGSGPUInfo {
                driver_version: std::ptr::null(),
                radeon_software_version: std::ptr::null(),
                num_devices: 0,
                devices: std::ptr::null_mut(),
            };

            let result = ags_initialize(
                AGS_CURRENT_VERSION,
                std::ptr::null(),
                &mut context,
                &mut gpu_info,
            );
            if result != 0 {
                anyhow::bail!("Failed to initialize AMD AGS, error code: {}", result);
            }

            // Vulkan actually returns this as the driver version
            let software_version = if !gpu_info.radeon_software_version.is_null() {
                std::ffi::CStr::from_ptr(gpu_info.radeon_software_version)
                    .to_string_lossy()
                    .into_owned()
            } else {
                "Unknown Radeon Software Version".to_string()
            };

            let driver_version = if !gpu_info.driver_version.is_null() {
                std::ffi::CStr::from_ptr(gpu_info.driver_version)
                    .to_string_lossy()
                    .into_owned()
            } else {
                "Unknown Radeon Driver Version".to_string()
            };

            ags_deinitialize(context);
            Ok(format!("{} ({})", software_version, driver_version))
        })
    }
}

mod dxgi {
    use windows::{
        Win32::Graphics::Dxgi::{IDXGIAdapter1, IDXGIDevice},
        core::Interface,
    };

    pub(super) fn get_driver_version(adapter: &IDXGIAdapter1) -> anyhow::Result<String> {
        let number = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID as _) }?;
        Ok(format!(
            "{}.{}.{}.{}",
            number >> 48,
            (number >> 32) & 0xFFFF,
            (number >> 16) & 0xFFFF,
            number & 0xFFFF
        ))
    }
}
