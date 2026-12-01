//! Image files as tool results: sniffing, size, the image block the model
//! sees and the [`ShownImage`] the chat shows (`Item::Image`).

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use base64::Engine;
use dove_agent_model::ImageSource;
use dove_llm::Content;

use super::{ToolDetails, ToolOutput};

/// The largest image sent to a model or shown.
pub const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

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
    /// The base64 image block for the model.
    pub fn content(&self) -> Content {
        Content::Image {
            data: base64::engine::general_purpose::STANDARD.encode(&self.bytes),
            mime_type: self.mime.to_owned(),
        }
    }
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
    let mime = sniff_bytes(&bytes[..bytes.len().min(12)])
        .ok_or_else(|| format!("'{display}' is not a PNG, JPEG, GIF or WebP image"))?;
    let dimensions = imagesize::blob_size(&bytes).map_err(|error| format!("Cannot decode '{display}': {error}"))?;
    let clamp = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    Ok(ImageFile { mime, width: clamp(dimensions.width), height: clamp(dimensions.height), bytes })
}

/// A tool result carrying the image at `path`: a line of text and the image
/// block for the model, and the image shown in the chat as `source`.
pub fn image_output(path: &Path, caption: Option<String>, source: ImageSource) -> ToolOutput {
    let image = match load_image(path) {
        Ok(image) => image,
        Err(error) => return super::util::err(error),
    };
    let text = format!("Image {} ({}×{}, {})", path.display(), image.width, image.height, image.mime);
    ToolOutput {
        content: vec![Content::Text { text, text_signature: None }, image.content()],
        is_error: false,
        details: ToolDetails {
            locations: vec![path.to_path_buf()],
            images: vec![ShownImage {
                path: path.to_path_buf(),
                caption,
                width: image.width,
                height: image.height,
                source,
            }],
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
}
