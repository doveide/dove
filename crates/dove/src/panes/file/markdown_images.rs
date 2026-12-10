//! Resolve Markdown image references against the open file's folder so local
//! relative images, `file://` URLs, `data:` URLs, and remote `http(s)://`
//! images all render in the Markdown preview.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::{Image, ImageFormat, ImageSource, Resource, SharedUri};

/// Resolve an image reference found in a Markdown file whose parent folder is
/// `base_dir`.
pub(super) fn resolve_image_source(base_dir: &Path, uri: &SharedUri) -> ImageSource {
    let raw = uri.as_ref().trim();
    if is_http_url(raw) {
        return ImageSource::Resource(Resource::Uri(uri.clone()));
    }
    if let Some(image) = decode_data_url(raw) {
        return ImageSource::Image(image);
    }
    if let Some(path) = file_url_to_path(raw) {
        return ImageSource::Resource(Resource::Path(Arc::from(path)));
    }
    if let Some(path) = local_image_path(base_dir, raw) {
        return ImageSource::Resource(Resource::Path(Arc::from(path)));
    }
    ImageSource::Resource(Resource::Uri(uri.clone()))
}

fn is_http_url(url: &str) -> bool {
    url.len() >= 7 && (url[..7].eq_ignore_ascii_case("http://") || (url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://")))
}

fn strip_query_and_fragment(raw: &str) -> &str {
    let end = raw.find(['?', '#']).unwrap_or(raw.len());
    &raw[..end]
}

fn local_image_path(base_dir: &Path, raw: &str) -> Option<PathBuf> {
    let clean = strip_query_and_fragment(raw).trim();
    if clean.is_empty() {
        return None;
    }
    // Reject unknown URI schemes (e.g. `ftp://`, `mailto:`), while still
    // allowing Windows drive letters like `C:\foo.png` or `C:/foo.png`.
    if let Some((scheme, _)) = clean.split_once(':')
        && scheme.len() > 1
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let decoded = percent_decode_str(clean);
    let path = Path::new(&decoded);
    Some(if path.is_absolute() { path.to_path_buf() } else { base_dir.join(path) })
}

fn file_url_to_path(raw: &str) -> Option<PathBuf> {
    if raw.len() < 7 || !raw[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = strip_query_and_fragment(&raw[7..]);
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode_str(rest);
    // Windows `file:///C:/Users/...` starts with `/C:/...`: drop the leading `/`.
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(PathBuf::from(&decoded[1..]))
    } else {
        Some(PathBuf::from(decoded))
    }
}

fn percent_decode_str(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input)).into_owned()
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_data_url(raw: &str) -> Option<Arc<Image>> {
    if raw.len() < 5 || !raw[..5].eq_ignore_ascii_case("data:") {
        return None;
    }
    let (header, payload) = raw[5..].split_once(',')?;
    let mut parts = header.split(';');
    let mime = parts.next()?.trim().to_ascii_lowercase();
    let format = match mime.as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        "image/svg+xml" => ImageFormat::Svg,
        "image/bmp" => ImageFormat::Bmp,
        "image/tiff" => ImageFormat::Tiff,
        "image/x-icon" | "image/vnd.microsoft.icon" => ImageFormat::Ico,
        _ => return None,
    };
    let is_base64 = parts.any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let bytes = if is_base64 { decode_base64(payload)? } else { percent_decode_bytes(payload) };
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui_kit::{ImageFormat, ImageSource, Resource, SharedUri};

    use super::resolve_image_source;

    #[test]
    fn resolves_relative_local_paths_with_fragments_and_spaces() {
        let base = Path::new("/repo");
        let uri = SharedUri::from("docs/images/hero%20shot.webp#gh-dark-mode-only");
        match resolve_image_source(base, &uri) {
            ImageSource::Resource(Resource::Path(path)) => {
                assert_eq!(path.as_ref(), Path::new("/repo/docs/images/hero shot.webp"));
            }
            _ => panic!("expected local path resource"),
        }
    }

    #[test]
    fn resolves_file_urls_including_windows_drive_paths() {
        let base = Path::new("/repo");
        let win = SharedUri::from("file:///C:/Users/tyler/my%20pic.png");
        match resolve_image_source(base, &win) {
            ImageSource::Resource(Resource::Path(path)) => {
                assert_eq!(path.as_ref(), Path::new("C:/Users/tyler/my pic.png"));
            }
            _ => panic!("expected local path resource"),
        }
        let unix = SharedUri::from("file:///tmp/diagram.svg?v=1");
        match resolve_image_source(base, &unix) {
            ImageSource::Resource(Resource::Path(path)) => {
                assert_eq!(path.as_ref(), Path::new("/tmp/diagram.svg"));
            }
            _ => panic!("expected local path resource"),
        }
    }

    #[test]
    fn keeps_http_and_https_as_uri_resources() {
        let base = Path::new("/repo");
        let uri = SharedUri::from("https://img.shields.io/badge/rust-stable-orange.svg");
        match resolve_image_source(base, &uri) {
            ImageSource::Resource(Resource::Uri(resolved)) => assert_eq!(resolved, uri),
            _ => panic!("expected URI resource"),
        }
    }

    #[test]
    fn decodes_inline_data_urls() {
        let base = Path::new("/repo");
        let uri = SharedUri::from("data:image/png;base64,iVBORw0KGgo=");
        match resolve_image_source(base, &uri) {
            ImageSource::Image(image) => {
                assert_eq!(image.format(), ImageFormat::Png);
                assert_eq!(image.bytes(), b"\x89PNG\r\n\x1a\n");
            }
            _ => panic!("expected inline image"),
        }
    }
}
