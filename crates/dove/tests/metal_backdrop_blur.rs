#![cfg(target_os = "macos")]

use anyhow::Result;
use gpui_apple::metal_renderer::MetalRenderer;
use gpui_test::{
    BackdropBlur, Bounds, ContentMask, Corners, DevicePixels, Quad, ScaledPixels, Scene, point, rgb,
    size,
};
use image::RgbaImage;

const WIDTH: i32 = 129;
const HEIGHT: i32 = 93;

fn rect(x: i32, y: i32, width: i32, height: i32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: point(ScaledPixels(x as f32), ScaledPixels(y as f32)),
        size: size(ScaledPixels(width as f32), ScaledPixels(height as f32)),
    }
}

fn viewport() -> Bounds<ScaledPixels> {
    rect(0, 0, WIDTH, HEIGHT)
}

fn quad(scene: &mut Scene, bounds: Bounds<ScaledPixels>, color: u32) {
    scene.insert_primitive(Quad {
        bounds,
        content_mask: ContentMask { bounds: viewport() },
        background: rgb(color).into(),
        ..Default::default()
    });
}

fn striped_scene() -> Scene {
    let mut scene = Scene::default();
    quad(&mut scene, viewport(), 0x000000);
    // Independent horizontal and vertical detail, with different colors so a
    // uniform fill cannot pass as a blur.
    for x in (0..64).step_by(8) {
        quad(&mut scene, rect(x, 0, 4, HEIGHT), 0xff0000);
    }
    for y in (0..HEIGHT).step_by(8) {
        quad(&mut scene, rect(64, y, WIDTH - 64, 4), 0x0000ff);
    }
    scene
}

fn blur(
    scene: &mut Scene,
    sigma: f32,
    bounds: Bounds<ScaledPixels>,
    clip: Bounds<ScaledPixels>,
    corner_radius: f32,
) {
    scene.insert_primitive(BackdropBlur {
        order: 0,
        radius: ScaledPixels(sigma),
        bounds,
        content_mask: ContentMask { bounds: clip },
        corner_radii: Corners::all(ScaledPixels(corner_radius)),
        opacity: 1.,
        pad: 0,
    });
}

fn render(renderer: &mut MetalRenderer, mut scene: Scene) -> Result<RgbaImage> {
    scene.finish();
    renderer.render_scene_to_image(&scene, size(DevicePixels(WIDTH), DevicePixels(HEIGHT)))
}

#[test]
fn gaussian_and_kawase_blur_only_the_clipped_rounded_backdrop() -> Result<()> {
    let mut renderer = MetalRenderer::new_headless(Default::default())?;
    let foreground = rect(40, 44, 2, 8);
    let mut baseline = striped_scene();
    quad(&mut baseline, foreground, 0x00ff00);
    let baseline = render(&mut renderer, baseline)?;

    // Sigma 3 uses Gaussian; sigma 12 uses dual Kawase. The output starts
    // offscreen on the left and ends at y=77 because of the content mask.
    for sigma in [3., 12.] {
        let mut scene = striped_scene();
        blur(
            &mut scene,
            sigma,
            rect(-10, 8, 131, 80),
            rect(0, 0, WIDTH, 77),
            24.,
        );
        quad(&mut scene, foreground, 0x00ff00);
        let blurred = render(&mut renderer, scene)?;

        for (channel, other, (bx, by), (dx, dy)) in
            [(0, 2, (26, 44), (30, 44)), (2, 0, (100, 42), (100, 46))]
        {
            let bright = blurred.get_pixel(bx, by);
            let dark = blurred.get_pixel(dx, dy);
            let base_bright = baseline.get_pixel(bx, by)[channel];
            let base_dark = baseline.get_pixel(dx, dy)[channel];
            assert!(
                base_bright.saturating_sub(bright[channel]) > 24
                    && dark[channel].saturating_sub(base_dark) > 24,
                "sigma {sigma}: neighboring stripes did not soften (channel {channel})"
            );
            assert!(
                dark[channel].saturating_sub(dark[other]) > 24,
                "sigma {sigma}: the dark stripe did not pick up its neighboring color"
            );
        }

        assert_ne!(
            blurred.get_pixel(2, 48),
            baseline.get_pixel(2, 48),
            "sigma {sigma}: blur did not reach the visible part of the offscreen rect"
        );
        for (x, y, pixel) in blurred.enumerate_pixels() {
            if x >= 121 || !(8..77).contains(&y) {
                assert_eq!(
                    pixel,
                    baseline.get_pixel(x, y),
                    "sigma {sigma}: output escaped its bounds or content mask at ({x}, {y})"
                );
            }
        }
        assert_eq!(
            blurred.get_pixel(119, 9),
            baseline.get_pixel(119, 9),
            "sigma {sigma}: blur painted outside the rounded corner"
        );
        assert_ne!(
            blurred.get_pixel(119, 35),
            baseline.get_pixel(119, 35),
            "sigma {sigma}: blur did not paint the straight edge below the corner"
        );
        assert_eq!(
            blurred.get_pixel(40, 48),
            baseline.get_pixel(40, 48),
            "sigma {sigma}: later foreground pixel was blurred"
        );
        for x in [39, 42] {
            assert_eq!(
                blurred.get_pixel(x, 48)[1],
                baseline.get_pixel(x, 48)[1],
                "sigma {sigma}: later foreground color leaked into the backdrop"
            );
        }
    }
    Ok(())
}

#[test]
fn consecutive_overlapping_blurs_sample_the_same_backdrop() -> Result<()> {
    let mut renderer = MetalRenderer::new_headless(Default::default())?;
    let first_bounds = rect(14, 16, 61, 57);
    let second_bounds = rect(43, 16, 69, 57);

    let mut second_only = striped_scene();
    blur(&mut second_only, 2., second_bounds, viewport(), 0.);
    let second_only = render(&mut renderer, second_only)?;

    let mut both = striped_scene();
    blur(&mut both, 12., first_bounds, viewport(), 0.);
    blur(&mut both, 2., second_bounds, viewport(), 0.);
    let both = render(&mut renderer, both)?;

    assert_ne!(
        both.get_pixel(26, 46),
        second_only.get_pixel(26, 46),
        "the first blur must still paint outside the overlap"
    );
    // The second blur should match whether or not the first ran, both where
    // their outputs overlap and where only their sampling regions overlap.
    for y in 25..67 {
        for x in 48..107 {
            let expected = second_only.get_pixel(x, y);
            let actual = both.get_pixel(x, y);
            assert!(
                actual
                    .0
                    .iter()
                    .zip(expected.0)
                    .all(|(&a, b)| a.abs_diff(b) <= 1),
                "the second blur sampled the first at ({x}, {y}): {actual:?} vs {expected:?}"
            );
        }
    }
    Ok(())
}
