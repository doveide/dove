use anyhow::Result;
use gpui_apple::metal_renderer::MetalRenderer;
use gpui_test::{
    BackdropBlur, Bounds, ContentMask, DevicePixels, Hsla, Pixels, Quad, ScaledPixels, Scene, point, rgb, size,
};
use image::RgbaImage;

use super::{Material, ThemeId, tokens_for};

const WIDTH: i32 = 256;
const HEIGHT: i32 = 96;

fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: point(ScaledPixels(x), ScaledPixels(y)),
        size: size(ScaledPixels(width), ScaledPixels(height)),
    }
}

fn render_glass(renderer: &mut MetalRenderer, layers: &[(Pixels, Hsla)], with_word: bool) -> Result<RgbaImage> {
    let mut scene = Scene::default();
    let bounds = rect(0., 0., WIDTH as f32, HEIGHT as f32);
    let content_mask = ContentMask { bounds };
    let mut fill = |bounds, color: Hsla| {
        scene.insert_primitive(Quad {
            bounds,
            content_mask,
            background: color.into(),
            ..Default::default()
        });
    };
    let bright = rgb(0xe8e8e8).into();
    fill(bounds, rgb(0x181818).into());
    fill(rect(16., 8., 80., 80.), bright);
    if with_word {
        // Retina-sized strokes, separate from the block of background color.
        for stroke in [
            rect(180., 36., 3., 20.),
            rect(183., 45., 7., 3.),
            rect(190., 36., 3., 20.),
            rect(197., 36., 3., 3.),
            rect(197., 42., 3., 14.),
        ] {
            fill(stroke, bright);
        }
    }
    for &(radius, tint) in layers {
        scene.insert_primitive(BackdropBlur {
            order: 0,
            radius: radius.scale(2.),
            bounds,
            content_mask,
            corner_radii: Default::default(),
            opacity: 1.,
            pad: 0,
        });
        scene.insert_primitive(Quad {
            bounds,
            content_mask,
            background: tint.into(),
            ..Default::default()
        });
    }
    scene.finish();
    renderer.render_scene_to_image(&scene, size(DevicePixels(WIDTH), DevicePixels(HEIGHT)))
}

#[test]
fn glass_keeps_broad_shapes_visible_without_sharp_strokes() -> Result<()> {
    let mut renderer = MetalRenderer::new_headless(Default::default())?;
    for theme in ThemeId::ALL {
        let t = tokens_for(theme, Material::Glass);
        let glass = [(t.glass_blur, t.glass_bg)];
        let popover = [(t.popover_blur, t.popover_bg)];
        let sheet = [(t.scrim_blur, t.scrim), (t.sheet_blur, t.sheet_bg)];
        for (name, layers, minimum_contrast) in [
            ("bar", glass.as_slice(), 45),
            ("popover", popover.as_slice(), 24),
            ("sheet over scrim", sheet.as_slice(), 11),
        ] {
            let blank = render_glass(&mut renderer, layers, false)?;
            let with_word = render_glass(&mut renderer, layers, true)?;
            let shape_contrast = blank.get_pixel(56, 48)[1].abs_diff(blank.get_pixel(234, 48)[1]);
            let word_contrast = with_word
                .pixels()
                .zip(blank.pixels())
                .map(|(word, base)| word[1].abs_diff(base[1]))
                .max()
                .unwrap();
            assert!(
                shape_contrast >= minimum_contrast && u16::from(word_contrast) * 4 < u16::from(shape_contrast),
                "{} {name}: shape contrast {shape_contrast}, word contrast {word_contrast}",
                theme.name(),
            );
            if t.dark {
                // This pixel is outside the original strokes. A difference means the
                // word still contributes a soft halo, not just a sharp glyph or nothing.
                assert_ne!(
                    with_word.get_pixel(179, 46)[1],
                    blank.get_pixel(179, 46)[1],
                    "{name}: the blurred word disappeared into the dark tint",
                );
            }
        }
    }
    Ok(())
}
