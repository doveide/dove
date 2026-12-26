//! Bounded LRU image cache and async downscaled thumbnail cache for GPUI.
//!
//! Without an explicit [`ImageCache`] element, GPUI stores decoded
//! [`RenderImage`]s and their GPU texture atlas tiles in a per-window cache
//! that never evicts entries until the window closes. Wrapping the window root
//! in [`element`] routes every `img(...)` descendant (chat attachments, web
//! step screenshots, markdown images, diff pictures, composer chips) through a
//! single byte- and entry-bounded LRU cache that calls [`App::drop_image`] on
//! eviction so both RAM and VRAM stay bounded.
//!
//! Tiny UI thumbnails (such as 14–18 px composer chips) also go through
//! [`thumbnail`] so a 4K screenshot decodes and uploads a ~48 px BGRA bitmap
//! (~9 KB) instead of a full 33 MB RGBA frame.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{
    App, AppContext, Entity, Global, ImageCache, ImageCacheElement, ImageCacheError, ImageCacheItem, RenderImage, Resource, Window, hash,
    image_cache,
};

/// Maximum decoded pixel bytes kept resident across all windows (64 MiB).
pub const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum cached image entries (caps failed/pending entries too).
pub const MAX_CACHE_ENTRIES: usize = 128;
/// Maximum downscaled thumbnail entries kept resident.
const MAX_THUMBNAIL_ENTRIES: usize = 64;

struct Entry {
    item: ImageCacheItem,
    last_used: u64,
    bytes: usize,
}

/// Byte- and count-bounded LRU [`ImageCache`] that releases evicted GPU
/// textures across all windows via [`App::drop_image`].
pub struct LruImageCache {
    entries: HashMap<u64, Entry>,
    tick: u64,
    total_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl LruImageCache {
    pub fn new(max_bytes: usize, max_entries: usize, cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self { entries: HashMap::new(), tick: 0, total_bytes: 0, max_bytes, max_entries: max_entries.max(1) });
        cx.observe_release(&entity, |cache, cx| {
            for (_, entry) in std::mem::take(&mut cache.entries) {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, None);
                }
            }
            cache.total_bytes = 0;
        })
        .detach();
        entity
    }

    fn evict(&mut self, keep_key: u64, cx: &mut App) {
        while (self.total_bytes > self.max_bytes || self.entries.len() > self.max_entries) && self.entries.len() > 1 {
            let victim =
                self.entries.iter().filter(|&(&key, _)| key != keep_key).min_by_key(|(_, entry)| entry.last_used).map(|(&key, _)| key);
            let Some(victim) = victim else {
                break;
            };
            if let Some(entry) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, None);
                }
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

impl ImageCache for LruImageCache {
    fn load(&mut self, resource: &Resource, window: &mut Window, cx: &mut App) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(resource);
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;

        let entry = self.entries.entry(key).or_insert_with(|| Entry { item: ImageCacheItem::new(resource, cx), last_used: now, bytes: 0 });
        entry.last_used = now;
        let result = entry.item.use_image(window);
        if entry.bytes == 0
            && let Some(Ok(image)) = &result
        {
            let bytes = decoded_bytes(image);
            entry.bytes = bytes;
            self.total_bytes = self.total_bytes.saturating_add(bytes);
        }
        self.evict(key, cx);
        result
    }
}

fn decoded_bytes(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .map(|ix| {
            let size = image.size(ix);
            (size.width.0.max(0) as usize).saturating_mul(size.height.0.max(0) as usize).saturating_mul(4)
        })
        .sum()
}

struct GlobalImageCache(Entity<LruImageCache>);
impl Global for GlobalImageCache {}

/// The app-wide bounded LRU image cache shared across all windows.
pub fn global(cx: &mut App) -> Entity<LruImageCache> {
    if let Some(cache) = cx.try_global::<GlobalImageCache>() {
        return cache.0.clone();
    }
    let cache = LruImageCache::new(MAX_CACHE_BYTES, MAX_CACHE_ENTRIES, cx);
    cx.set_global(GlobalImageCache(cache.clone()));
    cache
}

/// An [`ImageCacheElement`] backed by the app-wide bounded LRU cache.
pub fn element(cx: &mut App) -> ImageCacheElement {
    image_cache(global(cx))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ThumbKey {
    path: PathBuf,
    max_px: u32,
}

enum ThumbState {
    Pending,
    Ready(Option<Arc<RenderImage>>),
}

struct ThumbEntry {
    state: ThumbState,
    last_used: u64,
}

struct ThumbnailCache {
    entries: HashMap<ThumbKey, ThumbEntry>,
    tick: u64,
}

impl ThumbnailCache {
    fn new(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self { entries: HashMap::new(), tick: 0 });
        cx.observe_release(&entity, |cache, cx| {
            for (_, entry) in std::mem::take(&mut cache.entries) {
                if let ThumbState::Ready(Some(image)) = entry.state {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        entity
    }

    fn evict(&mut self, keep: &ThumbKey, cx: &mut App) {
        while self.entries.len() > MAX_THUMBNAIL_ENTRIES {
            let victim =
                self.entries.iter().filter(|(key, _)| *key != keep).min_by_key(|(_, entry)| entry.last_used).map(|(key, _)| key.clone());
            let Some(victim) = victim else {
                break;
            };
            if let Some(entry) = self.entries.remove(&victim)
                && let ThumbState::Ready(Some(image)) = entry.state
            {
                cx.drop_image(image, None);
            }
        }
    }
}

struct GlobalThumbnailCache(Entity<ThumbnailCache>);
impl Global for GlobalThumbnailCache {}

fn thumb_cache(cx: &mut App) -> Entity<ThumbnailCache> {
    if let Some(cache) = cx.try_global::<GlobalThumbnailCache>() {
        return cache.0.clone();
    }
    let cache = ThumbnailCache::new(cx);
    cx.set_global(GlobalThumbnailCache(cache.clone()));
    cache
}

/// Decode and downscale `path` to at most `max_px` × `max_px` in BGRA8 format
/// ready for [`RenderImage`]. Returns `None` for non-images or unreadable
/// files.
fn decode_thumbnail(path: &Path, max_px: u32) -> Option<Arc<RenderImage>> {
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let decoded = reader.decode().ok()?;
    let max_px = max_px.max(1);
    let resized = if decoded.width() > max_px || decoded.height() > max_px { decoded.thumbnail(max_px, max_px) } else { decoded };
    let mut bgra = resized.to_rgba8();
    // GPUI RenderImage expects native BGRA byte order.
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(bgra)])))
}

/// Return a cached downscaled thumbnail for `path` (at most `max_px` px on its
/// longest edge), kicking off an off-UI-thread decode if not yet cached.
///
/// Returns `None` while decoding or if `path` is not a raster image supported
/// by the thumbnail decoder (callers should render a lightweight placeholder
/// or fall back to SVG rendering).
pub fn thumbnail(path: &Path, max_px: u32, cx: &mut App) -> Option<Arc<RenderImage>> {
    let cache = thumb_cache(cx);
    let key = ThumbKey { path: path.to_path_buf(), max_px };
    enum Action {
        Hit(Option<Arc<RenderImage>>),
        StartDecode,
    }
    let action = cache.update(cx, |cache, _| {
        cache.tick = cache.tick.wrapping_add(1);
        let now = cache.tick;
        if let Some(entry) = cache.entries.get_mut(&key) {
            entry.last_used = now;
            return match &entry.state {
                ThumbState::Pending => Action::Hit(None),
                ThumbState::Ready(image) => Action::Hit(image.clone()),
            };
        }
        cache.entries.insert(key.clone(), ThumbEntry { state: ThumbState::Pending, last_used: now });
        Action::StartDecode
    });
    match action {
        Action::Hit(image) => image,
        Action::StartDecode => {
            let decode_path = path.to_path_buf();
            let weak = cache.downgrade();
            cx.spawn(async move |cx| {
                let image = cx.background_executor().spawn(async move { decode_thumbnail(&decode_path, max_px) }).await;
                cx.update(|cx| {
                    let Some(cache) = weak.upgrade() else {
                        if let Some(image) = image {
                            cx.drop_image(image, None);
                        }
                        return;
                    };
                    let has_image = image.is_some();
                    cache.update(cx, |cache, cx| {
                        cache.tick = cache.tick.wrapping_add(1);
                        let now = cache.tick;
                        if let Some(old) = cache.entries.insert(key.clone(), ThumbEntry { state: ThumbState::Ready(image), last_used: now })
                            && let ThumbState::Ready(Some(old_img)) = old.state
                        {
                            cx.drop_image(old_img, None);
                        }
                        cache.evict(&key, cx);
                    });
                    if has_image {
                        cx.refresh_windows();
                    }
                });
            })
            .detach();
            None
        }
    }
}

/// Pixel sizes of picture files as they are drawn; `None` for one that has
/// no size to read.
#[derive(Default)]
struct Dimensions(HashMap<PathBuf, Option<(u32, u32)>>);
impl Global for Dimensions {}

/// The width and height the picture at `path` is drawn at, turned as its EXIF
/// orientation says, so a box can have its shape before the picture loads.
/// No pixels are decoded, and each file is read once (a JPEG in full).
pub fn dimensions(path: &Path, cx: &mut App) -> Option<(u32, u32)> {
    if let Some(known) = cx.try_global::<Dimensions>().and_then(|known| known.0.get(path)) {
        return *known;
    }
    let size = read_dimensions(path);
    cx.default_global::<Dimensions>().0.insert(path.to_path_buf(), size);
    size
}

fn read_dimensions(path: &Path) -> Option<(u32, u32)> {
    use image::{ImageDecoder as _, metadata::Orientation};
    let mut decoder = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    Some(match decoder.orientation() {
        Ok(Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH) => (height, width),
        _ => (width, height),
    })
}

/// Whether `path` looks like an SVG vector image (rendered directly via GPUI's
/// vector pipeline rather than raster thumbnailing).
pub fn is_svg_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) -> Resource {
        let buf = image::ImageBuffer::from_pixel(width, height, image::Rgba(rgba));
        buf.save(path).unwrap();
        Resource::Path(Arc::from(path))
    }

    struct TestImgView {
        cache: Entity<LruImageCache>,
        path: PathBuf,
    }

    impl gpui_kit::Render for TestImgView {
        fn render(&mut self, _: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl gpui_kit::IntoElement {
            use gpui_kit::{ParentElement, Styled};
            image_cache(self.cache.clone()).size_full().child(gpui_kit::img(self.path.clone()).size(gpui_kit::px(64.)))
        }
    }

    #[test]
    fn lru_image_cache_evicts_oldest_entries_beyond_byte_budget() {
        let dir = std::env::temp_dir().join(format!("dove-img-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p1 = dir.join("1.png");
        let p2 = dir.join("2.png");
        let p3 = dir.join("3.png");
        let img1 = write_solid_png(&p1, 64, 64, [255, 0, 0, 255]);
        let img2 = write_solid_png(&p2, 64, 64, [0, 255, 0, 255]);
        let img3 = write_solid_png(&p3, 64, 64, [0, 0, 255, 255]);

        let cx = gpui_test::TestAppContext::single();
        cx.background_executor.allow_parking();
        // Each 64x64 RGBA/BGRA image decodes to 16,384 bytes; budget 35,000 bytes fits 2 images.
        let (cache, win) = cx.update(|cx| {
            let cache = LruImageCache::new(35_000, 16, cx);
            let win = cx
                .open_window(gpui_kit::WindowOptions::default(), |_, cx| {
                    let cache = cache.clone();
                    let path = p1.clone();
                    cx.new(|_| TestImgView { cache, path })
                })
                .unwrap();
            (cache, win)
        });

        let show_and_wait = |path: &Path| {
            cx.update(|cx| {
                win.update(cx, |view, _, cx| {
                    view.path = path.to_path_buf();
                    cx.notify();
                })
                .unwrap();
            });
            for _ in 0..20 {
                cx.run_until_parked();
                let res = Resource::Path(Arc::from(path));
                let loaded = cx.update(|cx| {
                    cache.read(cx).entries.get(&hash(&res)).is_some_and(|e| matches!(e.item.get(), Some(Ok(_))) && e.bytes > 0)
                });
                if loaded {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("image {path:?} did not finish loading");
        };

        show_and_wait(&p1);
        show_and_wait(&p2);
        // Touch img1 so img2 becomes the least-recently-used entry.
        show_and_wait(&p1);
        cx.update(|cx| {
            assert_eq!(cache.read(cx).len(), 2);
            assert_eq!(cache.read(cx).total_bytes(), 32_768);
        });

        // Loading img3 exceeds 35,000 bytes -> must evict img2 (LRU) and keep img1 + img3.
        show_and_wait(&p3);
        cx.update(|cx| {
            let c = cache.read(cx);
            assert_eq!(c.len(), 2, "cache must evict down to byte budget");
            assert_eq!(c.total_bytes(), 32_768);
            assert!(c.entries.contains_key(&hash(&img1)), "recently touched img1 must remain");
            assert!(c.entries.contains_key(&hash(&img3)), "newly loaded img3 must remain");
            assert!(!c.entries.contains_key(&hash(&img2)), "LRU img2 must be evicted");
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_photo_taken_sideways_has_the_size_it_is_drawn_at() {
        use image::ImageEncoder as _;
        let dir = std::env::temp_dir().join(format!("dove-image-size-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let photo = |name: &str, orientation: u8| {
            // A TIFF header and one entry: Orientation (0x0112), a short.
            let exif = [&b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0"[..], &[orientation, 0, 0, 0], &[0; 4]].concat();
            let path = dir.join(name);
            let mut encoder = image::codecs::jpeg::JpegEncoder::new(std::fs::File::create(&path).unwrap());
            encoder.set_exif_metadata(exif).unwrap();
            encoder.write_image(&[128; 40 * 30 * 3], 40, 30, image::ExtendedColorType::Rgb8).unwrap();
            path
        };
        assert_eq!(read_dimensions(&photo("upright.jpg", 1)), Some((40, 30)));
        assert_eq!(read_dimensions(&photo("upside-down.jpg", 3)), Some((40, 30)));
        assert_eq!(read_dimensions(&photo("sideways.jpg", 6)), Some((30, 40)));
        assert_eq!(read_dimensions(&dir.join("missing.jpg")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_thumbnail_downscales_large_images_to_bound_memory() {
        let dir = std::env::temp_dir().join(format!("dove-thumb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.png");
        let buf = image::ImageBuffer::from_pixel(1024, 512, image::Rgba([10u8, 20, 30, 255]));
        buf.save(&path).unwrap();

        let rendered = decode_thumbnail(&path, 48).expect("thumbnail decoded");
        let size = rendered.size(0);
        assert!(size.width.0 <= 48 && size.height.0 <= 48, "thumbnail dimensions must be <= 48px, got {size:?}");
        assert!(decoded_bytes(&rendered) <= 48 * 48 * 4);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
