//! Attachments coming into the composer: pasted clipboard images (saved as
//! files, since an [`Attachment`] is a path), files copied in the file
//! manager and pasted, files dropped on the composer and files picked with
//! the paperclip.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
};

use anyhow::Context as _;
use dove_agents::Attachment;
use gpui_kit::{ClipboardEntry, Image, ImageFormat};

/// What a paste brings in.
#[derive(Debug, PartialEq)]
pub(super) enum Paste {
    /// Text (or nothing the composer takes): the text input pastes it.
    Text,
    /// Images, to save and attach.
    Images(Vec<Image>),
    /// Files copied in the file manager.
    Files(Vec<PathBuf>),
}

/// What a clipboard paste is. Copied files win; then text, because rich
/// text copies (Word, browsers) carry a picture of the text too; images
/// only when there is no text.
pub(super) fn paste_kind(entries: &[ClipboardEntry]) -> Paste {
    let files: Vec<PathBuf> = entries
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    if !files.is_empty() {
        return Paste::Files(files);
    }
    let text = entries.iter().any(|entry| matches!(entry, ClipboardEntry::String(string) if !string.text().trim().is_empty()));
    let images: Vec<Image> = entries
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(image.clone()),
            _ => None,
        })
        .collect();
    if text || images.is_empty() { Paste::Text } else { Paste::Images(images) }
}

/// The extension a pasted image is stored with, and the format it has to
/// be re-encoded from first: models take PNG, JPEG, GIF and WebP, so the
/// bitmaps Windows puts on the clipboard (and TIFF, ICO, PNM) become PNG.
pub(super) fn stored_as(format: ImageFormat) -> (&'static str, Option<image::ImageFormat>) {
    match format {
        ImageFormat::Png => ("png", None),
        ImageFormat::Jpeg => ("jpg", None),
        ImageFormat::Webp => ("webp", None),
        ImageFormat::Gif => ("gif", None),
        ImageFormat::Svg => ("svg", None),
        ImageFormat::Bmp => ("png", Some(image::ImageFormat::Bmp)),
        ImageFormat::Tiff => ("png", Some(image::ImageFormat::Tiff)),
        ImageFormat::Ico => ("png", Some(image::ImageFormat::Ico)),
        ImageFormat::Pnm => ("png", Some(image::ImageFormat::Pnm)),
    }
}

/// Where pasted images are kept: they stay on disk so the transcript can
/// show them after the message is sent.
pub(super) fn paste_dir() -> PathBuf {
    dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("pasted")
}

/// Write `image` into `dir` as `pasted-<stamp>.<ext>` (`-2`, `-3`… when
/// taken), re-encoded to PNG when the format needs it, and attach it.
/// Blocking: run it off the main thread.
pub(super) fn save_image(image: &Image, dir: &Path, stamp: &str) -> anyhow::Result<Attachment> {
    let (extension, decode) = stored_as(image.format);
    let bytes = match decode {
        None => image.bytes.clone(),
        Some(format) => {
            let decoded = image::load_from_memory_with_format(&image.bytes, format).context("can't read the pasted image")?;
            let mut png = Cursor::new(Vec::new());
            decoded.write_to(&mut png, image::ImageFormat::Png).context("can't convert the pasted image to PNG")?;
            png.into_inner()
        }
    };
    std::fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
    let mut path = dir.join(format!("pasted-{stamp}.{extension}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("pasted-{stamp}-{n}.{extension}"));
        n += 1;
    }
    std::fs::write(&path, bytes).with_context(|| format!("can't write {}", path.display()))?;
    Ok(Attachment::from_path(path))
}

/// `path` as an attachment, unless it is a folder or already attached.
pub(super) fn accept(path: &Path, is_dir: bool, attached: &[Attachment]) -> Option<Attachment> {
    if is_dir || attached.iter().any(|attachment| attachment.path == path) {
        return None;
    }
    Some(Attachment::from_path(path))
}

/// Whether `paths` contains at least one file (not a directory) that the
/// composer can attach.
pub(crate) fn has_attachable_file(paths: &[PathBuf]) -> bool {
    paths.iter().any(|path| !path.is_dir())
}

#[cfg(test)]
mod tests {
    use dove_agents::AttachmentKind;
    use gpui_kit::{ClipboardString, ExternalPaths};

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn image(format: ImageFormat) -> Image {
        Image { format, bytes: vec![1, 2, 3], id: 7 }
    }

    #[test]
    fn pasted_images_are_stored_as_formats_models_take() {
        let cases = [
            (ImageFormat::Png, "image/png"),
            (ImageFormat::Jpeg, "image/jpeg"),
            (ImageFormat::Webp, "image/webp"),
            (ImageFormat::Gif, "image/gif"),
            (ImageFormat::Bmp, "image/png"),
            (ImageFormat::Tiff, "image/png"),
            (ImageFormat::Ico, "image/png"),
            (ImageFormat::Pnm, "image/png"),
            (ImageFormat::Svg, "image/svg+xml"),
        ];
        for (format, mime) in cases {
            let (extension, _) = stored_as(format);
            let attachment = Attachment::from_path(format!("pasted-1.{extension}"));
            assert_eq!(&*attachment.mime, mime, "{format:?}");
            assert_eq!(attachment.kind, AttachmentKind::Image, "{format:?}");
        }
        assert!(stored_as(ImageFormat::Bmp).1.is_some());
        assert!(stored_as(ImageFormat::Png).1.is_none());
    }

    #[test]
    fn dropped_files_attach_by_extension_once() {
        let shot = accept(Path::new("C:/shots/Mockup.PNG"), false, &[]).unwrap();
        assert_eq!((shot.kind, &*shot.mime), (AttachmentKind::Image, "image/png"));
        let notes = accept(Path::new("notes.md"), false, &[]).unwrap();
        assert_eq!((notes.kind, &*notes.mime), (AttachmentKind::File, "text/markdown"));
        assert!(accept(Path::new("C:/shots/Mockup.PNG"), false, &[shot]).is_none(), "already attached");
        assert!(accept(Path::new("C:/code/dove"), true, &[]).is_none(), "folders don't attach");
    }

    #[test]
    fn has_attachable_file_ignores_folder_only_drags() {
        let dir = std::env::temp_dir().join(format!("dove-attach-check-{}", std::process::id()));
        let file = dir.join("sample.dll");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, b"mz").unwrap();
        assert!(!has_attachable_file(&[]));
        assert!(!has_attachable_file(std::slice::from_ref(&dir)), "folders alone cannot attach");
        assert!(has_attachable_file(std::slice::from_ref(&file)));
        assert!(has_attachable_file(&[dir.clone(), file.clone()]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn decides_what_a_paste_is() {
        let text = ClipboardEntry::String(ClipboardString::new("fn main() {}".into()));
        let blank = ClipboardEntry::String(ClipboardString::new("  ".into()));
        let png = ClipboardEntry::Image(image(ImageFormat::Png));
        let files = ClipboardEntry::ExternalPaths(ExternalPaths(vec![PathBuf::from("a.rs")].into()));
        assert_eq!(paste_kind(std::slice::from_ref(&text)), Paste::Text);
        assert_eq!(paste_kind(&[]), Paste::Text);
        assert_eq!(paste_kind(std::slice::from_ref(&png)), Paste::Images(vec![image(ImageFormat::Png)]));
        assert_eq!(paste_kind(&[blank, png.clone()]), Paste::Images(vec![image(ImageFormat::Png)]));
        // Rich text carries a picture of itself: paste the text.
        assert_eq!(paste_kind(&[text, png]), Paste::Text);
        assert_eq!(paste_kind(&[files]), Paste::Files(vec![PathBuf::from("a.rs")]));
    }

    #[test]
    fn saves_and_converts_pasted_bitmaps() {
        let dir = std::env::temp_dir().join(format!("dove-composer-test-{}", std::process::id()));
        let mut bmp = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([217, 128, 99, 255])).write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        let pasted = Image { format: ImageFormat::Bmp, bytes: bmp.into_inner(), id: 1 };
        let first = save_image(&pasted, &dir, "t").unwrap();
        let second = save_image(&pasted, &dir, "t").unwrap();
        assert_eq!(first.path.file_name().unwrap(), "pasted-t.png");
        assert_eq!(second.path.file_name().unwrap(), "pasted-t-2.png");
        let written = std::fs::read(&first.path).unwrap();
        assert_eq!(image::guess_format(&written).unwrap(), image::ImageFormat::Png);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
