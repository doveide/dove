//! Image files as tool results: sniffing, size, the image block the model
//! sees and the [`ShownImage`] the chat shows (`Item::Image`).
//!
//! An image goes to the model at most [`FIT_EDGE`] pixels on its long side
//! (what providers scale it to anyway); the file and the chat keep the
//! original. A request with many images allows smaller ones than one with
//! few, so a provider that still refuses one has the history's images made
//! smaller ([`fit_images`]) or replaced by a note ([`remove_images`]).

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use dove_agent_model::ImageSource;
use dove_llm::Content;

use super::{ToolDetails, ToolOutput};

/// The largest image sent to a model or shown.
pub const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// The long side, in pixels, of an image sent to a model: what providers
/// scale an image to anyway (the computer tool's `fit_scale`).
pub const FIT_EDGE: u32 = 1568;
/// The pixels of an image sent to a model, at most (about 1.15 megapixels).
const FIT_PIXELS: f64 = 1_150_000.0;

/// What an image removed from the history to fit a provider's limit leaves.
pub const IMAGE_REMOVED: &str = "[image removed to fit the provider's limit]";

/// An image a tool shows in the chat: becomes an `Item::Image`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownImage {
    pub path: PathBuf,
    pub caption: Option<String>,
    pub width: u32,
    pub height: u32,
    pub source: ImageSource,
}

/// An image file, read.
pub struct ImageFile {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl ImageFile {
    /// The base64 image block for the model, made smaller first when it is
    /// over [`FIT_EDGE`] ([`Self::seen_at`]).
    pub fn content(&self) -> Content {
        let block = |bytes: &[u8], mime: &str| Content::Image { data: BASE64.encode(bytes), mime_type: mime.to_owned() };
        match fit_bytes(&self.bytes, FIT_EDGE) {
            Some((bytes, mime)) => block(&bytes, mime),
            None => block(&self.bytes, self.mime),
        }
    }

    /// "; you see it at W×H" when [`Self::content`] makes it smaller, for
    /// the line that gives its size; else nothing.
    pub fn seen_at(&self) -> String {
        fitted_size(self.width, self.height, FIT_EDGE)
            .map(|(width, height)| format!("; you see it at {width}×{height}"))
            .unwrap_or_default()
    }
}

/// The size `width`×`height` goes to a model at: at most `edge` on the long
/// side and [`FIT_PIXELS`]. `None` when it fits as it is (a capture the
/// computer tool fitted already is left alone, give or take rounding).
pub fn fitted_size(width: u32, height: u32, edge: u32) -> Option<(u32, u32)> {
    let (w, h) = (f64::from(width), f64::from(height));
    if width == 0 || height == 0 || (width.max(height) <= edge && w * h <= FIT_PIXELS * 1.01) {
        return None;
    }
    let scale = (f64::from(edge) / w.max(h)).min((FIT_PIXELS / (w * h)).sqrt()).min(1.0);
    let side = |length: f64| ((length * scale).round() as u32).clamp(1, edge);
    Some((side(w), side(h)))
}

/// `bytes`, a PNG, JPEG, GIF or WebP image, made to fit `edge`
/// ([`fitted_size`]): a JPEG stays a JPEG, the rest become PNG. `None`
/// when it fits already or can't be decoded.
pub fn fit_bytes(bytes: &[u8], edge: u32) -> Option<(Vec<u8>, &'static str)> {
    let size = imagesize::blob_size(bytes).ok()?;
    let (width, height) = fitted_size(to_u32(size.width), to_u32(size.height), edge)?;
    let fitted = ::image::load_from_memory(bytes).ok()?.resize_exact(width, height, ::image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    if sniff_bytes(bytes) == Some("image/jpeg") {
        ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&fitted.to_rgb8()).ok()?;
        return Some((out.into_inner(), "image/jpeg"));
    }
    fitted.write_to(&mut out, ::image::ImageFormat::Png).ok()?;
    Some((out.into_inner(), "image/png"))
}

/// The image blocks of `content` made to fit `edge` ([`fit_bytes`]): how
/// many changed.
pub fn fit_images(content: &mut [Content], edge: u32) -> usize {
    let mut changed = 0;
    for block in content {
        let Content::Image { data, mime_type } = block else { continue };
        let Ok(bytes) = BASE64.decode(data.as_bytes()) else { continue };
        if let Some((fitted, mime)) = fit_bytes(&bytes, edge) {
            *data = BASE64.encode(fitted);
            *mime_type = mime.to_owned();
            changed += 1;
        }
    }
    changed
}

/// The image blocks of `content`, last first, replaced by [`IMAGE_REMOVED`]
/// once `keep` of them (counted down across calls) are kept: how many were.
pub fn remove_images(content: &mut [Content], keep: &mut usize) -> usize {
    let mut removed = 0;
    for block in content.iter_mut().rev() {
        if !matches!(block, Content::Image { .. }) {
            continue;
        }
        if *keep > 0 {
            *keep -= 1;
            continue;
        }
        *block = Content::Text { text: IMAGE_REMOVED.to_owned(), text_signature: None };
        removed += 1;
    }
    removed
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The mime type of a PNG, JPEG, GIF or WebP file by its magic bytes.
pub fn sniff_image(path: &Path) -> Option<&'static str> {
    let mut head = [0u8; 12];
    let read = fs::File::open(path).ok()?.read(&mut head).ok()?;
    sniff_bytes(&head[..read])
}

fn sniff_bytes(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Read a PNG, JPEG, GIF or WebP file with its pixel size.
pub fn load_image(path: &Path) -> Result<ImageFile, String> {
    let display = path.display();
    let size = fs::metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("Image '{display}' not found"),
        _ => format!("Cannot read '{display}': {error}"),
    })?;
    if size.is_dir() {
        return Err(format!("'{display}' is a directory, not an image"));
    }
    if size.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "Image file too large: {} exceeds {} limit.",
            super::util::format_bytes(size.len() as usize),
            super::util::format_bytes(MAX_IMAGE_BYTES as usize)
        ));
    }
    let bytes = fs::read(path).map_err(|error| format!("Cannot read '{display}': {error}"))?;
    let mime = sniff_bytes(&bytes[..bytes.len().min(12)]).ok_or_else(|| format!("'{display}' is not a PNG, JPEG, GIF or WebP image"))?;
    let dimensions = imagesize::blob_size(&bytes).map_err(|error| format!("Cannot decode '{display}': {error}"))?;
    Ok(ImageFile { mime, width: to_u32(dimensions.width), height: to_u32(dimensions.height), bytes })
}

/// A tool result carrying the image at `path`: a line of text and the image
/// block for the model, and the image shown in the chat as `source`.
pub fn image_output(path: &Path, caption: Option<String>, source: ImageSource) -> ToolOutput {
    let image = match load_image(path) {
        Ok(image) => image,
        Err(error) => return super::util::err(error),
    };
    let text = format!("Image {} ({}×{}, {}{})", path.display(), image.width, image.height, image.mime, image.seen_at());
    ToolOutput {
        content: vec![Content::Text { text, text_signature: None }, image.content()],
        is_error: false,
        details: ToolDetails {
            locations: vec![path.to_path_buf()],
            images: vec![ShownImage { path: path.to_path_buf(), caption, width: image.width, height: image.height, source }],
            ..ToolDetails::default()
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A valid RGBA PNG of `width`×`height` (zlib-stored, CRCs computed).
    pub(crate) fn tiny_png(width: u32, height: u32) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &byte in bytes {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        fn adler32(bytes: &[u8]) -> u32 {
            let (mut a, mut b) = (1u32, 0u32);
            for &byte in bytes {
                a = (a + u32::from(byte)) % 65_521;
                b = (b + a) % 65_521;
            }
            (b << 16) | a
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend(kind);
            out.extend(data);
            let crc = crc32(&out[start..]);
            out.extend(crc.to_be_bytes());
        }
        let mut raw = Vec::new();
        for _ in 0..height {
            raw.push(0);
            raw.extend(std::iter::repeat_n(0x80u8, width as usize * 4));
        }
        let mut zlib = vec![0x78, 0x01, 0x01];
        zlib.extend((raw.len() as u16).to_le_bytes());
        zlib.extend((!(raw.len() as u16)).to_le_bytes());
        zlib.extend(&raw);
        zlib.extend(adler32(&raw).to_be_bytes());
        let mut ihdr = Vec::new();
        ihdr.extend(width.to_be_bytes());
        ihdr.extend(height.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &zlib);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn image_output_sends_the_image_and_shows_it() {
        let dir = std::env::temp_dir().join(format!("dove-image-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        fs::write(&path, tiny_png(2, 3)).unwrap();
        let output = image_output(&path, Some("the pane".into()), ImageSource::Screenshot);
        assert!(!output.is_error);
        assert!(matches!(&output.content[1], Content::Image { mime_type, .. } if mime_type == "image/png"));
        let shown = &output.details.images[0];
        assert_eq!((shown.width, shown.height, shown.source), (2, 3, ImageSource::Screenshot));
        assert_eq!(shown.caption.as_deref(), Some("the pane"));

        fs::write(dir.join("not.png"), "text").unwrap();
        assert!(image_output(&dir.join("not.png"), None, ImageSource::File).is_error);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A `width`×`height` image encoded as `format`.
    pub(crate) fn encoded(width: u32, height: u32, format: ::image::ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgb8(width, height).write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// The pixel size of an image block's picture.
    pub(crate) fn block_size(block: &Content) -> (u32, u32) {
        let Content::Image { data, .. } = block else { panic!("not an image: {block:?}") };
        let size = imagesize::blob_size(&BASE64.decode(data).unwrap()).unwrap();
        (to_u32(size.width), to_u32(size.height))
    }

    #[test]
    fn a_large_image_goes_to_the_model_smaller_and_shows_whole() {
        let dir = std::env::temp_dir().join(format!("dove-image-fit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.png");
        let original = encoded(4000, 3000, ::image::ImageFormat::Png);
        fs::write(&path, &original).unwrap();
        let output = image_output(&path, None, ImageSource::File);
        assert!(!output.is_error);
        // 1.15 MP at most, 1568 px on the long side at most, the shape kept.
        assert_eq!(block_size(&output.content[1]), (1238, 929));
        let Content::Text { text, .. } = &output.content[0] else { unreachable!() };
        assert!(text.contains("(4000×3000, image/png; you see it at 1238×929)"), "{text}");
        // The chat shows the file as it is, and the file is untouched.
        let shown = &output.details.images[0];
        assert_eq!((shown.width, shown.height, &shown.path), (4000, 3000, &path));
        assert_eq!(fs::read(&path).unwrap(), original);
        // A JPEG stays a JPEG; a small image goes as it is.
        let jpeg = encoded(3000, 600, ::image::ImageFormat::Jpeg);
        let (fitted, mime) = fit_bytes(&jpeg, FIT_EDGE).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(imagesize::blob_size(&fitted).map(|size| (size.width, size.height)).unwrap(), (1568, 314));
        assert!(fit_bytes(&tiny_png(2, 3), FIT_EDGE).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_images_fit_a_stated_limit_or_give_way_oldest_first() {
        let image = |width, height| Content::Image {
            data: BASE64.encode(encoded(width, height, ::image::ImageFormat::Png)),
            mime_type: "image/png".into(),
        };
        let mut content = vec![image(2400, 200), image(40, 30), image(900, 100)];
        assert_eq!(fit_images(&mut content, 1000), 1);
        assert_eq!(content.iter().map(block_size).collect::<Vec<_>>(), [(1000, 83), (40, 30), (900, 100)]);
        // The newest two are kept; the first goes.
        let mut keep = 2;
        assert_eq!(remove_images(&mut content, &mut keep), 1);
        assert_eq!(keep, 0);
        assert!(matches!(&content[0], Content::Text { text, .. } if text == IMAGE_REMOVED));
        assert!(matches!(&content[2], Content::Image { .. }));
    }
}
