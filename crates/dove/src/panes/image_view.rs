//! The image view of a file pane: PNG, JPEG, GIF (animated), WebP, BMP,
//! ICO, TIFF and SVG, fitted to the pane on a checkerboard, with a bar for
//! the size and the zoom, panned by dragging when it is larger than the pane.
//!
//! The file is read and decoded on a background thread (gpui's decoders,
//! the ones the agent chat's screenshots go through), together with smaller
//! copies of a still image (each half the size of the one before), so a big
//! picture fitted to the pane is drawn from a copy near its shown size, not
//! sampled down from its full size. An SVG is rasterized again, in the
//! background, when the zoom outgrows its pixels. The file is re-read when
//! it changes on disk (the project's poll), so an agent rewriting a
//! screenshot shows the new one.
//!
//! Nothing is drawn at rest: an animated GIF asks for its next frame only
//! while it is drawn (a hidden tab or a minimized window draws nothing, so
//! it pauses there), and not at all with reduced motion.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{FitImage, IMAGE_CONTEXT, ImageActualSize, ZoomImageIn, ZoomImageOut},
    kit::Control as _,
    panes::{diff_surface::size_label, mix},
    project::{Project, ProjectEvent},
    theme::{Tokens, tokens},
    viewport_math,
};

/// Image files larger than this are not read.
const MAX_IMAGE_BYTES: u64 = 512 * 1024 * 1024;
/// The largest texture the GPU takes (Direct3D 11's limit); a larger image
/// is shown from a copy halved until it fits.
const MAX_TEXTURE: u32 = 16384;
/// The smaller copies of a still image stop at one no larger than this.
const SMALLEST_LEVEL: u32 = 512;
/// The largest an SVG is rasterized to.
const MAX_SVG_RASTER: f32 = 8192.;
/// The space kept around a fitted image.
const FIT_MARGIN: f32 = 16.;
const MIN_SCALE: f32 = 0.02;
const MAX_SCALE: f32 = 32.;
/// The zooms Ctrl+= and Ctrl+- step through.
const STEPS: [f32; 22] = [
    0.02, 0.03, 0.05, 0.08, 0.1, 0.125, 0.17, 0.25, 0.33, 0.5, 0.67, 1., 1.5, 2., 3., 4., 6., 8., 12., 16., 24., 32.,
];
/// A checkerboard square, and the squares a checkerboard tile holds per side.
const CHECKER_CELL: f32 = 8.;
const CHECKER_CELLS: u32 = 16;
/// GIF frames that ask for less than this wait the usual 100 ms instead
/// (what browsers do).
const MIN_FRAME_DELAY: Duration = Duration::from_millis(20);
const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);
const BAR_HEIGHT: f32 = 30.;

/// What an image file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Ico,
    Tiff,
    Svg,
}

impl Kind {
    /// The kind a file's name says it is.
    pub(crate) fn by_name(path: &Path) -> Option<Kind> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match extension.as_str() {
            "png" | "apng" => Kind::Png,
            "jpg" | "jpeg" | "jpe" | "jfif" => Kind::Jpeg,
            "gif" => Kind::Gif,
            "webp" => Kind::Webp,
            "bmp" | "dib" => Kind::Bmp,
            "ico" | "cur" => Kind::Ico,
            "tif" | "tiff" => Kind::Tiff,
            "svg" => Kind::Svg,
            _ => return None,
        })
    }

    /// The kind the first bytes of a file say it is: a picture format's
    /// signature, or an SVG document's opening.
    pub(crate) fn by_content(head: &[u8]) -> Option<Kind> {
        Kind::raster_by_content(head).or_else(|| is_svg_text(head).then_some(Kind::Svg))
    }

    /// [`Kind::by_content`] for the binary formats only.
    fn raster_by_content(head: &[u8]) -> Option<Kind> {
        Some(match head {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Kind::Png,
            [0xff, 0xd8, 0xff, ..] => Kind::Jpeg,
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Kind::Gif,
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Kind::Webp,
            [b'I', b'I', 0x2a, 0, ..] | [b'M', b'M', 0, 0x2a, ..] => Kind::Tiff,
            // An icon or cursor directory with at least one image.
            [0, 0, 1 | 2, 0, count, _, ..] if *count > 0 => Kind::Ico,
            // "BM", then the file size and two reserved zero words.
            [b'B', b'M', _, _, _, _, 0, 0, 0, 0, ..] => Kind::Bmp,
            _ => return None,
        })
    }

    pub(crate) fn is_svg(self) -> bool {
        self == Kind::Svg
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Png => "PNG",
            Kind::Jpeg => "JPEG",
            Kind::Gif => "GIF",
            Kind::Webp => "WebP",
            Kind::Bmp => "BMP",
            Kind::Ico => "ICO",
            Kind::Tiff => "TIFF",
            Kind::Svg => "SVG",
        }
    }

    pub(crate) fn format(self) -> ImageFormat {
        match self {
            Kind::Png => ImageFormat::Png,
            Kind::Jpeg => ImageFormat::Jpeg,
            Kind::Gif => ImageFormat::Gif,
            Kind::Webp => ImageFormat::Webp,
            Kind::Bmp => ImageFormat::Bmp,
            Kind::Ico => ImageFormat::Ico,
            Kind::Tiff => ImageFormat::Tiff,
            Kind::Svg => ImageFormat::Svg,
        }
    }
}

/// Whether `head` opens an SVG document: `<svg`, after an XML declaration,
/// comments or a doctype if any.
fn is_svg_text(head: &[u8]) -> bool {
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    // A character cut at the end of the head reads as a replacement.
    opens_svg(&String::from_utf8_lossy(&head[..head.len().min(1024)]))
}

fn opens_svg(text: &str) -> bool {
    let mut rest = text.trim_start();
    loop {
        if rest.starts_with("<svg") {
            return true;
        }
        let close = if rest.starts_with("<?") {
            "?>"
        } else if rest.starts_with("<!--") {
            "-->"
        } else if rest.starts_with("<!") {
            ">"
        } else {
            return false;
        };
        match rest.find(close) {
            Some(end) => rest = rest[end + close.len()..].trim_start(),
            None => return false,
        }
    }
}

/// The picture format of a file whose name says nothing, from its first
/// bytes: a binary file that is a picture opens as one.
pub(crate) fn sniff_file(path: &Path) -> Option<Kind> {
    use std::io::Read as _;
    if crate::remote::fs::is_ssh_path(path) {
        return None;
    }
    let mut head = [0u8; 16];
    let mut file = std::fs::File::open(path).ok()?;
    let mut read = 0;
    while read < head.len() {
        match file.read(&mut head[read..]) {
            Ok(0) => break,
            Ok(count) => read += count,
            Err(_) => return None,
        }
    }
    Kind::raster_by_content(&head[..read])
}

/// How large the image is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Zoom {
    /// As large as the pane takes, never past 100%.
    Fit,
    /// A fixed scale, 1 being 100%.
    Scale(f32),
}

impl Zoom {
    fn scale(self, view: Size<f32>, natural: Size<f32>) -> f32 {
        match self {
            Zoom::Fit => viewport_math::fit_scale(view, natural, FIT_MARGIN, MIN_SCALE, 1.),
            Zoom::Scale(scale) => scale,
        }
    }
}

/// `pan` (the image's centre from the pane's, in logical pixels) kept so
/// an image larger than the pane covers it, and one smaller sits centred.
pub(crate) fn clamp_pan(pan: Point<f32>, shown: Size<f32>, view: Size<f32>) -> Point<f32> {
    let axis = |pan: f32, shown: f32, view: f32| {
        let room = ((shown - view) / 2.).max(0.);
        pan.clamp(-room, room)
    };
    point(axis(pan.x, shown.width, view.width), axis(pan.y, shown.height, view.height))
}

/// The top left of an image of `shown` size, panned by `pan`, in a pane of
/// `view` size.
pub(crate) fn image_origin(view: Size<f32>, shown: Size<f32>, pan: Point<f32>) -> Point<f32> {
    point((view.width - shown.width) / 2. + pan.x, (view.height - shown.height) / 2. + pan.y)
}

/// Which copy to draw `shown` device pixels wide: the smallest that is at
/// least that wide (the full image when it is zoomed past its size).
/// `widths` go from the full image down.
pub(crate) fn level_for(widths: &[u32], shown: f32) -> usize {
    widths.iter().rposition(|width| *width as f32 >= shown).unwrap_or(0)
}

/// A BGRA image with straight alpha at half the size (rounded up): each
/// pixel the alpha-weighted mean of the two by two it covers, so colour
/// under transparent pixels doesn't bleed into the edges.
pub(crate) fn halve(pixels: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let (half_width, half_height) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = vec![0u8; half_width as usize * half_height as usize * 4];
    let stride = width as usize * 4;
    for y in 0..half_height as usize {
        let rows = [2 * y, (2 * y + 1).min(height as usize - 1)];
        for x in 0..half_width as usize {
            let columns = [2 * x, (2 * x + 1).min(width as usize - 1)];
            let mut sum = [0u32; 3];
            let mut alpha = 0u32;
            for row in rows {
                for column in columns {
                    let at = row * stride + column * 4;
                    let a = pixels[at + 3] as u32;
                    for channel in 0..3 {
                        sum[channel] += pixels[at + channel] as u32 * a;
                    }
                    alpha += a;
                }
            }
            let at = (y * half_width as usize + x) * 4;
            for channel in 0..3 {
                out[at + channel] = (sum[channel] + alpha / 2).checked_div(alpha).unwrap_or(0) as u8;
            }
            out[at + 3] = ((alpha + 2) / 4) as u8;
        }
    }
    (out, half_width, half_height)
}

/// A decoded image.
struct Picture {
    kind: Kind,
    /// In pixels; an SVG's in CSS pixels.
    size: (u32, u32),
    /// The image, then smaller copies; one, with all its frames, for an
    /// animation; one for an SVG, rasterized for the zoom.
    levels: Vec<Arc<RenderImage>>,
    /// An SVG, parsed, for rasterizing at another size.
    svg: Option<Arc<ParsedSvg>>,
}

impl Picture {
    fn frames(&self) -> usize {
        self.levels.first().map_or(0, |level| level.frame_count())
    }

    /// The size 100% shows it at, in logical pixels: one image pixel per
    /// screen pixel (an SVG: its own size).
    fn natural(&self, scale_factor: f32) -> Size<f32> {
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        if self.svg.is_some() {
            size(width, height)
        } else {
            size(width / scale_factor, height / scale_factor)
        }
    }
}

/// When and how large the file was as last read.
type Stamp = (u64, Option<SystemTime>);

fn stamp(path: &Path) -> Option<Stamp> {
    if crate::remote::fs::is_ssh_path(path) {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()))
}

/// What a read in the background brought.
struct Read {
    stamp: Option<Stamp>,
    bytes: u64,
    picture: Result<Picture, SharedString>,
    /// The file changed while it was read (a writer not done yet).
    torn: bool,
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    if let Some(read) = crate::remote::fs::read(path) {
        return read;
    }
    let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(format!("{} MB is too large to show", metadata.len() / 1024 / 1024));
    }
    std::fs::read(path).map_err(|err| err.to_string())
}

/// Read `path` (or take `bytes`, an SVG's unsaved source) and decode it.
fn read_picture(path: &Path, named: Kind, bytes: Option<Vec<u8>>, renderer: SvgRenderer) -> Read {
    let before = stamp(path);
    let from_disk = bytes.is_none();
    let bytes = match bytes.map_or_else(|| read_bytes(path), Ok) {
        Ok(bytes) => bytes,
        Err(err) => return Read { stamp: before, bytes: 0, picture: Err(err.into()), torn: false },
    };
    let picture = decode(&bytes, named, renderer);
    let torn = from_disk && stamp(path) != before;
    Read { stamp: before, bytes: bytes.len() as u64, picture, torn }
}

/// Decode `bytes` of a file named as a `named` image; what its content says
/// it is wins over its name.
fn decode(bytes: &[u8], named: Kind, renderer: SvgRenderer) -> Result<Picture, SharedString> {
    if bytes.is_empty() {
        return Err("The file is empty.".into());
    }
    let kind = Kind::by_content(&bytes[..bytes.len().min(1024)]).unwrap_or(named);
    if kind.is_svg() {
        let svg = renderer.parse_svg(bytes).map_err(|err| SharedString::from(err.to_string()))?;
        // At its own size, twice over (gpui's smooth factor): sharp until
        // the zoom asks for more.
        let raster = renderer.render_parsed(&svg, 1.0).map_err(|err| SharedString::from(err.to_string()))?;
        let pixels = raster.size(0);
        let size = (
            ((pixels.width.0 as f32) / SMOOTH_SVG_SCALE_FACTOR).round().max(1.) as u32,
            ((pixels.height.0 as f32) / SMOOTH_SVG_SCALE_FACTOR).round().max(1.) as u32,
        );
        return Ok(Picture { kind, size, levels: vec![raster], svg: Some(Arc::new(svg)) });
    }
    let image = Image::from_bytes(kind.format(), bytes.to_vec())
        .to_image_data(renderer)
        .map_err(|err| SharedString::from(err.root_cause().to_string()))?;
    let full = image.size(0);
    let size = (full.width.0.max(0) as u32, full.height.0.max(0) as u32);
    if size.0 == 0 || size.1 == 0 {
        return Err("The image has no pixels.".into());
    }
    if image.frame_count() > 1 {
        if size.0 > MAX_TEXTURE || size.1 > MAX_TEXTURE {
            return Err(format!("{} × {} frames are larger than the {MAX_TEXTURE} pixels a texture holds.", size.0, size.1).into());
        }
        return Ok(Picture { kind, size, levels: vec![image], svg: None });
    }
    Ok(Picture { kind, size, levels: levels(image, size), svg: None })
}

/// A still image and its smaller copies, the first no larger than a
/// texture, the last no larger than [`SMALLEST_LEVEL`].
fn levels(image: Arc<RenderImage>, (mut width, mut height): (u32, u32)) -> Vec<Arc<RenderImage>> {
    let mut first: Option<Vec<u8>> = None;
    while width > MAX_TEXTURE || height > MAX_TEXTURE {
        let source = first.as_deref().unwrap_or_else(|| image.as_bytes(0).unwrap_or_default());
        let (half, half_width, half_height) = halve(source, width, height);
        (first, width, height) = (Some(half), half_width, half_height);
    }
    let mut levels = vec![match first {
        Some(pixels) => render_image(pixels, width, height),
        None => image,
    }];
    while width.max(height) > SMALLEST_LEVEL {
        let source = levels.last().and_then(|level| level.as_bytes(0)).unwrap_or_default();
        let (half, half_width, half_height) = halve(source, width, height);
        levels.push(render_image(half, half_width, half_height));
        (width, height) = (half_width, half_height);
    }
    levels
}

fn render_image(bgra: Vec<u8>, width: u32, height: u32) -> Arc<RenderImage> {
    let buffer = image::RgbaImage::from_raw(width, height, bgra).expect("a buffer of width × height pixels");
    Arc::new(RenderImage::new([image::Frame::new(buffer)]))
}

/// A tile of the checkerboard drawn under transparent pixels, in screen
/// pixels, for the colours and screen scale it was made for.
struct Checker {
    key: (u32, Hsla, Hsla),
    image: Arc<RenderImage>,
}

fn checker_image(cell: u32, light: Hsla, dark: Hsla) -> Arc<RenderImage> {
    let side = cell * CHECKER_CELLS;
    let bgra = |color: Hsla| {
        let rgba = color.to_rgb();
        let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
        [byte(rgba.b), byte(rgba.g), byte(rgba.r), 255]
    };
    let (light, dark) = (bgra(light), bgra(dark));
    let mut pixels = Vec::with_capacity(side as usize * side as usize * 4);
    for y in 0..side {
        for x in 0..side {
            let on = ((x / cell) + (y / cell)).is_multiple_of(2);
            pixels.extend_from_slice(if on { &light } else { &dark });
        }
    }
    render_image(pixels, side, side)
}

enum Load {
    Loading,
    Ready,
    Failed(SharedString),
}

/// What the viewport paints, taken out of the view for the canvas.
#[derive(Clone)]
struct Scene {
    levels: Vec<Arc<RenderImage>>,
    widths: Vec<u32>,
    natural: Size<f32>,
    zoom: Zoom,
    pan: Point<f32>,
    frame: usize,
    checker: Option<Arc<RenderImage>>,
    dragging: bool,
}

pub(crate) struct ImageView {
    path: PathBuf,
    /// What a screen reader calls the view: "Image tall.png".
    name: SharedString,
    /// The kind the file's name (or its first bytes) said.
    named: Kind,
    focus_handle: FocusHandle,
    load: Load,
    picture: Option<Picture>,
    /// The file's size in bytes.
    bytes: u64,
    stamp: Option<Stamp>,
    /// An SVG's unsaved source, shown instead of the file until it is saved.
    source: Option<Vec<u8>>,
    reading: Option<Task<()>>,
    zoom: Zoom,
    /// The image's centre from the pane's, in logical pixels.
    pan: Point<f32>,
    /// The viewport as last painted.
    viewport: Bounds<Pixels>,
    scale_factor: f32,
    /// The pointer and the pan when the drag started.
    drag: Option<(Point<Pixels>, Point<f32>)>,
    frame: usize,
    /// When the current frame went up.
    frame_since: Option<Instant>,
    next_frame: Option<Task<()>>,
    checker: Option<Checker>,
    /// The width an SVG is being rasterized to.
    rastering: Option<(u32, Task<()>)>,
    /// The wheel zooms without Ctrl (the chat's image viewer); Shift and
    /// the wheel pan.
    wheel_zooms: bool,
    _subscriptions: Vec<Subscription>,
}

impl ImageView {
    pub(crate) fn new(path: PathBuf, named: Kind, project: &Entity<Project>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(project, |this, _, event: &ProjectEvent, cx| {
            if matches!(event, ProjectEvent::Tick) {
                this.check_disk(cx);
            }
        })];
        Self::build(path, named, subscriptions, cx)
    }

    /// An image outside the project's files, as the chat's image viewer
    /// shows one: read once, and the wheel zooms.
    pub(crate) fn viewer(path: PathBuf, named: Kind, cx: &mut Context<Self>) -> Self {
        let mut this = Self::build(path, named, Vec::new(), cx);
        this.wheel_zooms = true;
        this
    }

    fn build(path: PathBuf, named: Kind, subscriptions: Vec<Subscription>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this: &mut Self, cx| {
            let images: Vec<_> = this.textures().collect();
            cx.defer(move |cx| {
                for image in images {
                    cx.drop_image(image, None);
                }
            });
        })
        .detach();
        let mut this = Self {
            name: accessible_name(&path),
            path,
            named,
            focus_handle: cx.focus_handle(),
            load: Load::Loading,
            picture: None,
            bytes: 0,
            stamp: None,
            source: None,
            reading: None,
            zoom: Zoom::Fit,
            pan: point(0., 0.),
            viewport: Bounds::default(),
            scale_factor: 1.,
            drag: None,
            frame: 0,
            frame_since: None,
            next_frame: None,
            checker: None,
            rastering: None,
            wheel_zooms: false,
            _subscriptions: subscriptions,
        };
        this.read(cx);
        this
    }

    /// Follow the file to its new name.
    pub(crate) fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.path != path {
            self.name = accessible_name(&path);
            self.path = path;
            self.read(cx);
        }
    }

    /// Show `source` (an SVG's unsaved text) instead of the file, or the
    /// file again with `None`.
    pub(crate) fn show_source(&mut self, source: Option<Vec<u8>>, cx: &mut Context<Self>) {
        if self.source != source {
            self.source = source;
            self.read(cx);
        }
    }

    /// Every texture this view put in the atlas.
    fn textures(&self) -> impl Iterator<Item = Arc<RenderImage>> + '_ {
        self.picture
            .iter()
            .flat_map(|picture| picture.levels.iter().cloned())
            .chain(self.checker.iter().map(|checker| checker.image.clone()))
    }

    /// Read the file again when its size or time changed.
    fn check_disk(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_some() || self.source.is_some() {
            return;
        }
        let now = stamp(&self.path);
        if now.is_some() && now != self.stamp {
            self.read(cx);
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let named = self.named;
        let source = self.source.clone();
        let renderer = cx.svg_renderer();
        self.reading = Some(cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move { read_picture(&path, named, source, renderer) })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_read(read, cx));
        }));
    }

    fn finish_read(&mut self, read: Read, cx: &mut Context<Self>) {
        self.reading = None;
        // A file caught mid-write: the next poll reads it again.
        if read.torn {
            return;
        }
        self.stamp = read.stamp;
        self.bytes = read.bytes;
        self.release_picture(cx);
        self.rastering = None;
        self.frame = 0;
        self.frame_since = None;
        self.next_frame = None;
        match read.picture {
            Ok(picture) => {
                self.picture = Some(picture);
                self.load = Load::Ready;
                self.clamp(cx);
            }
            Err(reason) => self.load = Load::Failed(reason),
        }
        cx.notify();
    }

    fn release_picture(&mut self, cx: &mut App) {
        if let Some(picture) = self.picture.take() {
            for level in picture.levels {
                cx.drop_image(level, None);
            }
        }
    }

    fn view_size(&self) -> Size<f32> {
        size(f32::from(self.viewport.size.width), f32::from(self.viewport.size.height))
    }

    fn natural(&self) -> Option<Size<f32>> {
        Some(self.picture.as_ref()?.natural(self.scale_factor))
    }

    /// The scale the image is drawn at.
    fn scale(&self) -> f32 {
        self.natural().map_or(1., |natural| self.zoom.scale(self.view_size(), natural))
    }

    fn shown(&self) -> Size<f32> {
        let scale = self.scale();
        self.natural().map_or_else(Size::default, |natural| size(natural.width * scale, natural.height * scale))
    }

    /// Whether the image is larger than the pane, so dragging pans it.
    fn pannable(&self) -> bool {
        let (shown, view) = (self.shown(), self.view_size());
        self.picture.is_some() && (shown.width > view.width + 0.5 || shown.height > view.height + 0.5)
    }

    fn clamp(&mut self, cx: &mut Context<Self>) {
        let pan = clamp_pan(self.pan, self.shown(), self.view_size());
        if pan != self.pan {
            self.pan = pan;
            cx.notify();
        }
    }

    /// Zoom to `scale`, keeping the point under `anchor` (from the pane's
    /// centre) where it is.
    fn zoom_to(&mut self, scale: f32, anchor: Point<f32>, cx: &mut Context<Self>) {
        if self.picture.is_none() {
            return;
        }
        let old = self.scale();
        let new = scale.clamp(MIN_SCALE, MAX_SCALE);
        self.pan = viewport_math::pan_for_zoom(self.pan, anchor, old, new);
        self.zoom = Zoom::Scale(new);
        self.clamp(cx);
        cx.notify();
    }

    pub(crate) fn zoom_step(&mut self, up: bool, cx: &mut Context<Self>) {
        let scale = viewport_math::step_scale(self.scale(), up, &STEPS);
        self.zoom_to(scale, point(0., 0.), cx);
    }

    pub(crate) fn fit(&mut self, cx: &mut Context<Self>) {
        self.zoom = Zoom::Fit;
        self.pan = point(0., 0.);
        cx.notify();
    }

    pub(crate) fn actual_size(&mut self, cx: &mut Context<Self>) {
        self.zoom_to(1., point(0., 0.), cx);
    }

    /// The viewport's bounds, from its paint.
    fn set_viewport(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.viewport == bounds {
            return;
        }
        let resized = self.viewport.size != bounds.size;
        self.viewport = bounds;
        if resized {
            self.clamp(cx);
            // The zoom label and the SVG's raster follow a fitted image.
            if self.zoom == Zoom::Fit {
                cx.notify();
            }
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.picture.is_none() {
            return;
        }
        let delta = event.delta.pixel_delta(window.line_height());
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if event.modifiers.secondary(cx) || (self.wheel_zooms && !event.modifiers.shift) {
            let centre = self.viewport.center();
            let anchor = point(f32::from(event.position.x - centre.x), f32::from(event.position.y - centre.y));
            let scale = viewport_math::wheel_scale(self.scale(), dy);
            self.zoom_to(scale, anchor, cx);
            cx.stop_propagation();
        } else if self.pannable() {
            // Shift turns a wheel's vertical turn sideways.
            let (dx, dy) = if event.modifiers.shift && dx == 0. { (dy, 0.) } else { (dx, dy) };
            self.pan = clamp_pan(point(self.pan.x + dx, self.pan.y + dy), self.shown(), self.view_size());
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn start_drag(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        if self.pannable() {
            self.drag = Some((event.position, self.pan));
            cx.notify();
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((start, pan)) = self.drag else { return };
        let moved = point(pan.x + f32::from(position.x - start.x), pan.y + f32::from(position.y - start.y));
        let pan = clamp_pan(moved, self.shown(), self.view_size());
        if pan != self.pan {
            self.pan = pan;
            cx.notify();
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    /// Step an animation to the frame due now, and wake up for the next one.
    fn animate(&mut self, cx: &mut Context<Self>) {
        let Some(image) = self.picture.as_ref().and_then(|picture| picture.levels.first()).cloned() else {
            return;
        };
        let frames = image.frame_count();
        if frames < 2 || cx.reduce_motion() {
            self.frame_since = None;
            return;
        }
        let now = Instant::now();
        let mut elapsed = now - *self.frame_since.get_or_insert(now);
        // Back after a pause (a hidden tab): carry on from this frame.
        if elapsed > Duration::from_secs(1) {
            elapsed = Duration::ZERO;
        }
        loop {
            let delay = frame_delay(&image, self.frame);
            if elapsed < delay {
                break;
            }
            elapsed -= delay;
            self.frame = (self.frame + 1) % frames;
        }
        self.frame_since = Some(now - elapsed);
        if self.next_frame.is_none() {
            let wait = frame_delay(&image, self.frame) - elapsed;
            self.next_frame = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.next_frame = None;
                    cx.notify();
                });
            }));
        }
    }

    /// Rasterize an SVG again when the zoom outgrew its pixels (or shrank
    /// far below them).
    fn raster_svg(&mut self, cx: &mut Context<Self>) {
        let Some(picture) = &self.picture else { return };
        let Some(svg) = picture.svg.clone() else { return };
        if self.viewport.size.width <= px(0.) {
            return;
        }
        let natural = picture.natural(self.scale_factor);
        let wanted = (natural.width * self.scale() * self.scale_factor).ceil().clamp(1., MAX_SVG_RASTER);
        let current = picture.levels.first().map_or(0., |level| level.size(0).width.0 as f32);
        let pending = self.rastering.as_ref().map(|(width, _)| *width as f32);
        let good = |width: f32| width >= wanted.min(MAX_SVG_RASTER) * 0.99 && width <= wanted * 2.5;
        if good(current) || pending.is_some_and(good) {
            return;
        }
        // A quarter more than asked, so the next small zoom step needn't.
        let width = (wanted * 1.25).min(MAX_SVG_RASTER).round();
        let height = (width * natural.height / natural.width).round().max(1.);
        let renderer = cx.svg_renderer();
        let task = cx.spawn(async move |this, cx| {
            let raster = cx
                .background_executor()
                .spawn(async move {
                    renderer.render_parsed(&svg, SvgSize::Size(size(DevicePixels(width as i32), DevicePixels(height as i32))))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rastering = None;
                let (Ok(raster), Some(picture)) = (raster, this.picture.as_mut()) else { return };
                for old in std::mem::replace(&mut picture.levels, vec![raster]) {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        });
        self.rastering = Some((width as u32, task));
    }

    /// The checkerboard tile for the theme and the screen's scale.
    fn checker(&mut self, t: &Tokens, cx: &mut App) -> Arc<RenderImage> {
        let cell = (CHECKER_CELL * self.scale_factor).round().max(1.) as u32;
        let opaque = |color: Hsla| Hsla { a: 1., ..color };
        let light = opaque(mix(t.panel_bg, t.text, 0.06));
        let dark = opaque(mix(t.panel_bg, t.text, 0.13));
        let key = (cell, light, dark);
        if let Some(checker) = &self.checker
            && checker.key == key
        {
            return checker.image.clone();
        }
        if let Some(old) = self.checker.take() {
            cx.drop_image(old.image, None);
        }
        let image = checker_image(cell, light, dark);
        self.checker = Some(Checker { key, image: image.clone() });
        image
    }

    fn render_viewport(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let checker = self.checker(t, cx);
        let Some(picture) = &self.picture else { return div().into_any_element() };
        let scene = Scene {
            widths: picture.levels.iter().map(|level| level.size(0).width.0.max(0) as u32).collect(),
            levels: picture.levels.clone(),
            natural: picture.natural(self.scale_factor),
            zoom: self.zoom,
            pan: self.pan,
            frame: self.frame,
            checker: Some(checker),
            dragging: self.drag.is_some(),
        };
        let cursor = match (self.drag.is_some(), self.pannable()) {
            (true, _) => CursorStyle::ClosedHand,
            (false, true) => CursorStyle::OpenHand,
            _ => CursorStyle::Arrow,
        };
        let weak = cx.weak_entity();
        div()
            .id("image-viewport")
            .size_full()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::start_drag))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                canvas(
                    {
                        let weak = weak.clone();
                        move |bounds, _, cx| {
                            let _ = weak.update(cx, |this, cx| this.set_viewport(bounds, cx));
                        }
                    },
                    move |bounds, _, window, _| {
                        paint_scene(&scene, bounds, window);
                        if scene.dragging {
                            let moves = weak.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let _ = moves.update(cx, |this, cx| match event.pressed_button {
                                    Some(MouseButton::Left) => this.drag_to(event.position, cx),
                                    _ => this.end_drag(cx),
                                });
                            });
                            let ups = weak.clone();
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                                    let _ = ups.update(cx, |this, cx| this.end_drag(cx));
                                }
                            });
                        }
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn render_bar(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let picture = self.picture.as_ref()?;
        let mut details = format!("{} × {}", picture.size.0, picture.size.1);
        if self.bytes > 0 {
            details.push_str(&format!(" · {}", size_label(self.bytes)));
        }
        details.push_str(&format!(" · {}", picture.kind.label()));
        let frames = picture.frames();
        if frames > 1 {
            details.push_str(&format!(" · {frames} frames"));
        }
        let scale = self.scale();
        let percent = scale * 100.;
        let label = if percent < 10. && (percent - percent.round()).abs() > 0.05 {
            format!("{percent:.1}%")
        } else {
            format!("{}%", percent.round())
        };
        let fitted = self.zoom == Zoom::Fit;
        let actual = (scale - 1.).abs() < 0.001;
        let selected = t.text.opacity(0.09);
        let (hover, pressed) = (t.text.opacity(0.07), t.text.opacity(0.11));
        let button = |id: &'static str, tip: &'static str, on: bool| {
            div()
                .id(id)
                .control(accesskit::Role::Button, tip, t)
                .flex_none()
                .h(px(22.))
                .min_w(px(22.))
                .px(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_color(if on { t.text } else { t.text_secondary })
                .when(on, |this| this.bg(selected))
                .hover(move |style| style.bg(hover))
                .active(move |style| style.bg(pressed))
                .managed_tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        };
        let icon = |name: IconName| Icon::new(name).size(px(14.));
        Some(
            h_flex()
                .flex_none()
                .h(px(BAR_HEIGHT))
                .px(px(10.))
                .gap(px(4.))
                .border_t_1()
                .border_color(t.border)
                .text_size(t.status_size)
                .text_color(t.text_muted)
                .child(div().flex_1().min_w_0().truncate().child(details))
                .child(
                    button("image-fit", concat!("Fit to pane (", crate::actions::secondary_name!(), "+0)"), fitted)
                        .child(icon(IconName::Scan))
                        .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
                )
                .child(
                    button("image-actual", "Actual size", actual)
                        .child("100%")
                        .on_click(cx.listener(|this, _, _, cx| this.actual_size(cx))),
                )
                .child(
                    button("image-zoom-out", concat!("Zoom out (", crate::actions::secondary_name!(), "+-)"), false)
                        .child(icon(IconName::ZoomOut))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_step(false, cx))),
                )
                .child(div().w(px(46.)).flex_none().text_center().text_color(t.text_secondary).child(label))
                .child(
                    button("image-zoom-in", concat!("Zoom in (", crate::actions::secondary_name!(), "+=)"), false)
                        .child(icon(IconName::ZoomIn))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_step(true, cx))),
                ),
        )
    }

    fn render_failure(&self, reason: &SharedString, t: &Tokens) -> Div {
        let kind = Kind::by_name(&self.path).unwrap_or(self.named);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .px(px(24.))
            .text_color(t.text_muted)
            .child(Icon::new(IconName::ImageOff).size(px(24.)).text_color(t.text_muted))
            .child(div().text_color(t.text_secondary).child(self.path.to_string_lossy().into_owned()))
            .child(format!("This file can't be shown as a {} image.", kind.label()))
            .child(div().max_w(px(520.)).text_center().child(reason.clone()))
    }
}

/// "Image tall.png": the view's name for screen readers.
fn accessible_name(path: &Path) -> SharedString {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    format!("Image {name}").into()
}

fn frame_delay(image: &RenderImage, frame: usize) -> Duration {
    let delay = Duration::from(image.delay(frame));
    if delay < MIN_FRAME_DELAY { DEFAULT_FRAME_DELAY } else { delay }
}

/// Paint the checkerboard and the image into the viewport `bounds`.
fn paint_scene(scene: &Scene, bounds: Bounds<Pixels>, window: &mut Window) {
    let view = size(f32::from(bounds.size.width), f32::from(bounds.size.height));
    let scale = scene.zoom.scale(view, scene.natural);
    let shown = size(scene.natural.width * scale, scene.natural.height * scale);
    let pan = clamp_pan(scene.pan, shown, view);
    let origin = image_origin(view, shown, pan);
    let scale_factor = window.scale_factor();
    // On whole screen pixels, so 100% maps pixel to pixel.
    let snap = |value: f32| (value * scale_factor).round() / scale_factor;
    let rect = Bounds::new(
        point(px(snap(f32::from(bounds.origin.x) + origin.x)), px(snap(f32::from(bounds.origin.y) + origin.y))),
        size(px(snap(shown.width).max(1. / scale_factor)), px(snap(shown.height).max(1. / scale_factor))),
    );
    let visible = rect.intersect(&bounds);
    if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
        return;
    }
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        if let Some(checker) = &scene.checker {
            // Made in screen pixels, drawn one to one.
            let tile = checker.size(0).width.0.max(1) as f32 / scale_factor;
            let first_column = (f32::from(visible.origin.x - rect.origin.x) / tile).floor() as i32;
            let first_row = (f32::from(visible.origin.y - rect.origin.y) / tile).floor() as i32;
            let mut y = f32::from(rect.origin.y) + first_row as f32 * tile;
            while y < f32::from(visible.bottom()) {
                let mut x = f32::from(rect.origin.x) + first_column as f32 * tile;
                while x < f32::from(visible.right()) {
                    let at = Bounds::new(point(px(x), px(y)), size(px(tile), px(tile)));
                    let _ = window.paint_image(visible, at, Corners::default(), checker.clone(), 0, false);
                    x += tile;
                }
                y += tile;
            }
        }
        let level = &scene.levels[level_for(&scene.widths, shown.width * scale_factor).min(scene.levels.len() - 1)];
        let frame = scene.frame.min(level.frame_count().saturating_sub(1));
        let _ = window.paint_image(bounds, rect, Corners::default(), level.clone(), frame, false);
    });
}

impl Focusable for ImageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let scale_factor = window.scale_factor();
        if self.scale_factor != scale_factor {
            self.scale_factor = scale_factor;
            self.clamp(cx);
        }
        self.animate(cx);
        self.raster_svg(cx);
        let body = match &self.load {
            Load::Failed(reason) => self.render_failure(reason, &t).into_any_element(),
            Load::Loading if self.picture.is_none() => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.text_muted)
                .child("Reading the image…")
                .into_any_element(),
            _ => self.render_viewport(&t, cx),
        };
        let bar = match self.load {
            Load::Failed(_) => None,
            _ => self.render_bar(&t, cx),
        };
        v_flex()
            .id("image-view")
            .role(accesskit::Role::Group)
            .aria_label(self.name.clone())
            .key_context(IMAGE_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &ZoomImageIn, _, cx| this.zoom_step(true, cx)))
            .on_action(cx.listener(|this, _: &ZoomImageOut, _, cx| this.zoom_step(false, cx)))
            .on_action(cx.listener(|this, _: &FitImage, _, cx| this.fit(cx)))
            .on_action(cx.listener(|this, _: &ImageActualSize, _, cx| this.actual_size(cx)))
            .child(div().flex_1().min_h_0().relative().overflow_hidden().child(body))
            .children(bar)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn names_say_the_kind() {
        let kind = |name: &str| Kind::by_name(Path::new(name));
        assert_eq!(kind("shot_app.png"), Some(Kind::Png));
        assert_eq!(kind("PHOTO.JPG"), Some(Kind::Jpeg));
        assert_eq!(kind("a.jpeg"), Some(Kind::Jpeg));
        assert_eq!(kind("spin.gif"), Some(Kind::Gif));
        assert_eq!(kind("x.webp"), Some(Kind::Webp));
        assert_eq!(kind("x.bmp"), Some(Kind::Bmp));
        assert_eq!(kind("favicon.ico"), Some(Kind::Ico));
        assert_eq!(kind("scan.tiff"), Some(Kind::Tiff));
        assert_eq!(kind("logo.svg"), Some(Kind::Svg));
        assert_eq!(kind("main.rs"), None);
        assert_eq!(kind("png"), None);
        assert_eq!(kind("archive.png.zip"), None);
    }

    #[test]
    fn content_says_the_kind() {
        assert_eq!(Kind::by_content(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some(Kind::Png));
        assert_eq!(Kind::by_content(&[0xff, 0xd8, 0xff, 0xe0, 0, 0x10]), Some(Kind::Jpeg));
        assert_eq!(Kind::by_content(b"GIF89a\x01\0"), Some(Kind::Gif));
        assert_eq!(Kind::by_content(b"GIF87a\x01\0"), Some(Kind::Gif));
        assert_eq!(Kind::by_content(b"RIFF\x24\0\0\0WEBPVP8 "), Some(Kind::Webp));
        assert_eq!(Kind::by_content(b"RIFF\x24\0\0\0WAVEfmt "), None);
        assert_eq!(Kind::by_content(b"BM\x36\0\x0c\0\0\0\0\0\x36\0"), Some(Kind::Bmp));
        assert_eq!(Kind::by_content(b"BMW is a car"), None);
        assert_eq!(Kind::by_content(&[0, 0, 1, 0, 1, 0, 16, 16]), Some(Kind::Ico));
        assert_eq!(Kind::by_content(&[0, 0, 1, 0, 0, 0]), None);
        assert_eq!(Kind::by_content(b"II*\0\x08\0\0\0"), Some(Kind::Tiff));
        assert_eq!(Kind::by_content(b"MM\0*\0\0\0\x08"), Some(Kind::Tiff));
        assert_eq!(Kind::by_content(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), Some(Kind::Svg));
        assert_eq!(
            Kind::by_content(b"\xef\xbb\xbf<?xml version=\"1.0\"?>\n<!-- made by hand -->\n<!DOCTYPE svg>\n  <svg>"),
            Some(Kind::Svg)
        );
        assert_eq!(Kind::by_content(b"<html><svg/></html>"), None);
        assert_eq!(Kind::by_content(b"fn main() {}"), None);
        assert_eq!(Kind::by_content(b""), None);
        assert_eq!(Kind::by_content(b"\x89PN"), None);
    }

    #[test]
    fn binary_files_are_sniffed_but_not_svg_text() {
        let dir = std::env::temp_dir().join(format!("dove-image-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("screenshot");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        let svg = dir.join("drawing");
        std::fs::write(&svg, b"<svg/>").unwrap();
        assert_eq!(sniff_file(&png), Some(Kind::Png));
        assert_eq!(sniff_file(&svg), None);
        assert_eq!(sniff_file(&dir.join("missing")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pan_keeps_a_large_image_over_the_pane_and_a_small_one_centred() {
        let view = size(400., 300.);
        assert_eq!(clamp_pan(point(50., -20.), size(200., 100.), view), point(0., 0.));
        assert_eq!(clamp_pan(point(500., -500.), size(800., 500.), view), point(200., -100.));
        assert_eq!(clamp_pan(point(-30., 10.), size(800., 500.), view), point(-30., 10.));
        // Wide only: no vertical pan.
        assert_eq!(clamp_pan(point(-30., 10.), size(800., 200.), view), point(-30., 0.));
    }

    #[test]
    fn an_image_sits_centred_then_panned() {
        assert_eq!(image_origin(size(400., 300.), size(200., 100.), point(0., 0.)), point(100., 100.));
        assert_eq!(image_origin(size(400., 300.), size(800., 600.), point(100., -50.)), point(-100., -200.));
    }

    #[test]
    fn the_smallest_copy_at_least_as_wide_is_drawn() {
        let widths = [8000, 4000, 2000, 1000, 500];
        assert_eq!(level_for(&widths, 1250.), 2);
        assert_eq!(level_for(&widths, 2000.), 2);
        assert_eq!(level_for(&widths, 300.), 4);
        assert_eq!(level_for(&widths, 9000.), 0);
        assert_eq!(level_for(&[640], 100.), 0);
    }

    #[test]
    fn halving_weighs_colour_by_alpha() {
        // Opaque red beside transparent green: red at half alpha.
        let pixels = [
            0, 0, 255, 255, 0, 255, 0, 0, //
            0, 0, 255, 255, 0, 255, 0, 0,
        ];
        let (half, width, height) = halve(&pixels, 2, 2);
        assert_eq!((width, height), (1, 1));
        assert_eq!(half, vec![0, 0, 255, 128]);
        // An odd size rounds up, the edge pixel standing for its missing
        // neighbours.
        let (half, width, height) = halve(&[10, 20, 30, 255].repeat(3 * 3), 3, 3);
        assert_eq!((width, height), (2, 2));
        assert_eq!(half, [10, 20, 30, 255].repeat(4));
        // All transparent stays so.
        assert_eq!(halve(&[9, 9, 9, 0].repeat(4), 2, 2).0, vec![0, 0, 0, 0]);
    }
}
