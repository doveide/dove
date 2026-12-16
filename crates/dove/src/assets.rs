//! Embedded assets: the complete Lucide icon catalog from gpui-kit, dove's
//! brand images, and the bundled UI/monospace fonts.

use std::borrow::Cow;

use anyhow::Result;
use gpui_kit::assets::AllAssets;
use gpui_kit::*;

/// dove's own assets: brand images (`brand/…`: dove's mark, three one-colour
/// layers `kit::dove_mark` tints and stacks, made by `tools/brand`; Flock's
/// three-dove mark is an SVG drawn with `svg()` on its clay tile, with an
/// optical-size cut for 18px and less), the Simple Icons file-type glyphs
/// (`icons/filetypes/…`, drawn as `Icon`s) and the provider marks of the
/// sign-in and models sheets, the model picker and the composer's context
/// ring (`icons/providers/…`, from the FigCraft frames, drawn with `svg()` on
/// their brand tiles or in the text colour; Gemini's star from Simple Icons).
const BRAND: &[(&str, &[u8])] = &[
    ("brand/dove-mark-one-colour.svg", include_bytes!("../../../assets/brand/dove-mark-one-colour.svg")),
    ("brand/dove-mark-folds.svg", include_bytes!("../../../assets/brand/dove-mark-folds.svg")),
    ("brand/dove-mark-shade.svg", include_bytes!("../../../assets/brand/dove-mark-shade.svg")),
    ("brand/flock-mark.svg", include_bytes!("../../../assets/brand/flock-mark.svg")),
    ("brand/flock-mark-small.svg", include_bytes!("../../../assets/brand/flock-mark-small.svg")),
    ("icons/filetypes/rust.svg", include_bytes!("../../../assets/icons/filetypes/rust.svg")),
    ("icons/filetypes/toml.svg", include_bytes!("../../../assets/icons/filetypes/toml.svg")),
    ("icons/filetypes/markdown.svg", include_bytes!("../../../assets/icons/filetypes/markdown.svg")),
    ("icons/filetypes/git.svg", include_bytes!("../../../assets/icons/filetypes/git.svg")),
    ("icons/filetypes/c.svg", include_bytes!("../../../assets/icons/filetypes/c.svg")),
    ("icons/filetypes/cplusplus.svg", include_bytes!("../../../assets/icons/filetypes/cplusplus.svg")),
    ("icons/filetypes/go.svg", include_bytes!("../../../assets/icons/filetypes/go.svg")),
    ("icons/filetypes/cmake.svg", include_bytes!("../../../assets/icons/filetypes/cmake.svg")),
    ("icons/filetypes/python.svg", include_bytes!("../../../assets/icons/filetypes/python.svg")),
    ("icons/filetypes/typescript.svg", include_bytes!("../../../assets/icons/filetypes/typescript.svg")),
    ("icons/filetypes/zig.svg", include_bytes!("../../../assets/icons/filetypes/zig.svg")),
    // Binaries and what they come in (the Binary design's file-type icons).
    ("icons/filetypes/exe.svg", include_bytes!("../../../assets/icons/filetypes/exe.svg")),
    ("icons/filetypes/dll.svg", include_bytes!("../../../assets/icons/filetypes/dll.svg")),
    ("icons/filetypes/android.svg", include_bytes!("../../../assets/icons/filetypes/android.svg")),
    ("icons/filetypes/hex.svg", include_bytes!("../../../assets/icons/filetypes/hex.svg")),
    ("icons/filetypes/zip.svg", include_bytes!("../../../assets/icons/filetypes/zip.svg")),
    ("icons/filetypes/settings.svg", include_bytes!("../../../assets/icons/filetypes/settings.svg")),
    ("icons/filetypes/javaclass.svg", include_bytes!("../../../assets/icons/filetypes/javaclass.svg")),
    ("icons/filetypes/console.svg", include_bytes!("../../../assets/icons/filetypes/console.svg")),
    ("icons/filetypes/disc.svg", include_bytes!("../../../assets/icons/filetypes/disc.svg")),
    ("icons/filetypes/webassembly.svg", include_bytes!("../../../assets/icons/filetypes/webassembly.svg")),
    ("icons/providers/openai.svg", include_bytes!("../../../assets/icons/providers/openai.svg")),
    ("icons/providers/anthropic.svg", include_bytes!("../../../assets/icons/providers/anthropic.svg")),
    ("icons/providers/openrouter.svg", include_bytes!("../../../assets/icons/providers/openrouter.svg")),
    ("icons/providers/google.svg", include_bytes!("../../../assets/icons/providers/google.svg")),
    ("icons/providers/ollama.svg", include_bytes!("../../../assets/icons/providers/ollama.svg")),
    // The browser live view's pointer: Lucide's mouse-pointer-2 filled, and
    // its edge (drawn under it in a second colour).
    ("icons/cursor/pointer-fill.svg", include_bytes!("../../../assets/icons/cursor/pointer-fill.svg")),
    ("icons/cursor/pointer-edge.svg", include_bytes!("../../../assets/icons/cursor/pointer-edge.svg")),
    // The gear popover's GitHub and Discord marks and the model picker's
    // filled star (from the FigCraft frames; drawn as `Icon`s).
    ("icons/brand/github.svg", include_bytes!("../../../assets/icons/brand/github.svg")),
    ("icons/brand/discord.svg", include_bytes!("../../../assets/icons/brand/discord.svg")),
    ("icons/brand/star.svg", include_bytes!("../../../assets/icons/brand/star.svg")),
    // Lucide's history (the Search tab's recent searches), missing from the
    // kit's icon set.
    ("icons/lucide/history.svg", include_bytes!("../../../assets/icons/lucide/history.svg")),
];

/// Fonts registered with the text system at startup.
const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/JetBrainsMono-Bold.ttf"),
    include_bytes!("../../../assets/fonts/JetBrainsMono-Italic.ttf"),
];

pub struct DoveAssets;

impl AssetSource for DoveAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = BRAND.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut names: Vec<SharedString> =
            BRAND.iter().filter(|(name, _)| name.starts_with(path)).map(|(name, _)| SharedString::from(*name)).collect();
        names.extend(AllAssets.list(path)?);
        Ok(names)
    }
}

/// Register the bundled fonts.
pub fn load_fonts(cx: &App) {
    let fonts = FONTS.iter().map(|bytes| Cow::Borrowed(*bytes)).collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        log::error!("failed to load bundled fonts: {err:#}");
    }
}
