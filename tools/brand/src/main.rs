//! Draws dove's icons from the origami dove in `assets/brand`: the mark's
//! three versions, exported from the "new dove" design's components
//! (`dove-mark-on-dark.svg` 189762, `dove-mark-on-light.svg` 189773,
//! `dove-mark-one-colour.svg` 189784). Run it after changing one of them:
//!
//! ```sh
//! cargo run --release --manifest-path tools/brand/Cargo.toml
//! ```
//!
//! The app icon follows the design's mock 189400: a rounded square (corners
//! 22.5% of its side, a thin inside border) with the folded mark from 32 px
//! up and the one-colour mark below, where the folds can't be seen. Dusk's
//! tile is near-black with the on-dark mark, Ivory's white with the on-light
//! one. It writes, into `assets/brand`:
//!
//! - `dove-mark-folds.svg`, `dove-mark-shade.svg`: the folded mark's
//!   front-wing-head-tail and beak-belly pieces, one colour each, which the
//!   app tints and lays over the one-colour silhouette (`kit::dove_mark`),
//!   so the mark stays sharp at any size.
//! - `dove-dark.ico`, `dove-light.ico` (16 to 256 px): the exe's and the
//!   installer's icon, and the window icon of each theme.
//! - `app-icon-dark-<size>.png`: the Linux desktop icons; the 256 px one
//!   also shows on notifications.
//! - `tray-icon.png`: the tray / menu bar icon (macOS, Linux), one colour,
//!   as the icon is at that size.
//! - `dove.icns`: the macOS app icon, the tile shrunk to macOS's 824 px body
//!   on a 1024 px canvas.

use std::{collections::HashMap, fs, path::Path};

use resvg::{tiny_skia, usvg};

/// The .ico's and Linux's sizes.
const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];
/// From this tile side up the mark shows its folds.
const FOLDS_FROM: f32 = 32.;
/// The mark's box (the components' size).
const MARK_W: f32 = 340.;
const MARK_H: f32 = 335.9;
/// The tile's corners, and the mark's place and width in it, as parts of
/// its side (189401: 57.6, and 48.64 / 49.63 / 163.84 of 256).
const RADIUS: f32 = 0.225;
const MARK_X: f32 = 0.19;
const MARK_Y: f32 = 49.63 / 256.;
const MARK_SIDE: f32 = 0.64;
/// macOS's icon body on its canvas.
const MAC_BODY: f32 = 824. / 1024.;

/// One filled piece of the mark.
struct Piece {
    transform: String,
    d: String,
    fill: String,
}

impl Piece {
    fn svg(&self, fill: &str) -> String {
        format!(r#"<path transform="{}" d="{}" fill="{fill}"/>"#, self.transform, self.d)
    }
}

/// The pieces of an SVG the design exported, in paint order.
fn pieces(svg: &str) -> Vec<Piece> {
    let attr = |tag: &str, name: &str| -> String {
        let start = tag.find(&format!(" {name}=\"")).unwrap_or_else(|| panic!("a piece without {name}: {tag}")) + name.len() + 3;
        let len = tag[start..].find('"').expect("an unclosed attribute");
        tag[start..start + len].to_string()
    };
    svg.split("<path")
        .skip(1)
        .map(|rest| {
            let tag = &rest[..rest.find("/>").expect("an unclosed <path")];
            Piece { transform: attr(tag, "transform"), d: attr(tag, "d"), fill: attr(tag, "fill") }
        })
        .collect()
}

/// A theme's icon.
struct Look<'a> {
    tile: &'static str,
    border: &'static str,
    folded: &'a [Piece],
    /// The one-colour mark's colour.
    flat: &'static str,
}

/// The tile of side `body` centred on a `canvas` px square, as SVG.
fn icon_svg(look: &Look, silhouette: &Piece, canvas: f32, body: f32, folded: bool) -> String {
    let at = (canvas - body) / 2.;
    // The design's border: 2 px at 256, 1 px below.
    let stroke = (body / 128.).floor().max(1.);
    let radius = RADIUS * body;
    let (w, x, y) = (MARK_SIDE * body, at + MARK_X * body, at + MARK_Y * body);
    let h = w * MARK_H / MARK_W;
    let mark: String = if folded {
        look.folded.iter().map(|piece| piece.svg(&piece.fill)).collect()
    } else {
        silhouette.svg(look.flat)
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{canvas}" height="{canvas}" viewBox="0 0 {canvas} {canvas}">
<rect x="{at}" y="{at}" width="{body}" height="{body}" rx="{radius}" fill="{tile}"/>
<rect x="{bx}" y="{bx}" width="{bw}" height="{bw}" rx="{br}" fill="none" stroke="{border}" stroke-opacity="0.12" stroke-width="{stroke}"/>
<svg x="{x}" y="{y}" width="{w}" height="{h}" viewBox="0 0 {MARK_W} {MARK_H}">{mark}</svg>
</svg>"#,
        tile = look.tile,
        border = look.border,
        bx = at + stroke / 2.,
        bw = body - stroke,
        br = radius - stroke / 2.,
    )
}

fn png(svg: &str, side: u32) -> Vec<u8> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).expect("the icon's SVG parses");
    let mut pixmap = tiny_skia::Pixmap::new(side, side).expect("a non-empty icon");
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
    pixmap.encode_png().expect("the icon encodes")
}

/// The app icon at `side` px: the tile fills it.
fn app_icon(look: &Look, silhouette: &Piece, side: u32) -> Vec<u8> {
    let side_f = side as f32;
    png(&icon_svg(look, silhouette, side_f, side_f, side_f >= FOLDS_FROM), side)
}

/// An .ico of PNG images.
fn ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (side, png) in images {
        // 256 is written as 0.
        let side = (*side % 256) as u8;
        out.extend_from_slice(&[side, side, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += png.len();
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}

/// An .icns of PNG images, each under its type.
fn icns(images: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let len: usize = 8 + images.iter().map(|(_, png)| 8 + png.len()).sum::<usize>();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&(len as u32).to_be_bytes());
    for (kind, png) in images {
        out.extend_from_slice(*kind);
        out.extend_from_slice(&((8 + png.len()) as u32).to_be_bytes());
        out.extend_from_slice(png);
    }
    out
}

/// One colour's pieces as their own SVG, for the app to tint.
fn layer(pieces: &[Piece], fill: &str) -> String {
    let paths: String = pieces.iter().filter(|piece| piece.fill == fill).map(|piece| piece.svg("#FFFFFF")).collect();
    format!(r#"<svg width="{MARK_W}" height="{MARK_H}" viewBox="0 0 {MARK_W} {MARK_H}" fill="none" xmlns="http://www.w3.org/2000/svg">{paths}</svg>"#)
}

fn write(dir: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    fs::write(dir.join(name), bytes).unwrap_or_else(|err| panic!("writing {name}: {err}"));
    println!("wrote assets/brand/{name}");
}

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/brand");
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_else(|err| panic!("reading {name}: {err}"));
    let on_dark = pieces(&read("dove-mark-on-dark.svg"));
    let on_light = pieces(&read("dove-mark-on-light.svg"));
    let one_colour = pieces(&read("dove-mark-one-colour.svg"));
    let [silhouette] = one_colour.as_slice() else { panic!("the one-colour mark is one piece") };
    // The versions are one shape: the same pieces, coloured alike.
    assert_eq!(on_dark.len(), on_light.len(), "the folded marks have the same pieces");
    let pairs: HashMap<&str, &str> = on_dark.iter().zip(&on_light).map(|(dark, light)| (dark.fill.as_str(), light.fill.as_str())).collect();
    for (dark, light) in on_dark.iter().zip(&on_light) {
        assert!(dark.d == light.d && dark.transform == light.transform, "the folded marks have the same pieces");
        assert_eq!(pairs[dark.fill.as_str()], light.fill, "a colour of the on-dark mark is one colour on light");
    }
    assert!(on_dark[0].d == silhouette.d && on_dark[0].transform == silhouette.transform, "the folded marks start with the silhouette");

    // Over the silhouette: the lightest pieces (front wing, head, tail) and
    // the middle ones (beak, belly) on dark; the others are the silhouette's.
    write(&dir, "dove-mark-folds.svg", layer(&on_dark, "#FFFFFF"));
    write(&dir, "dove-mark-shade.svg", layer(&on_dark, "#D0D4D8"));
    let layered = on_dark.iter().filter(|piece| ["#FFFFFF", "#D0D4D8", on_dark[0].fill.as_str()].contains(&piece.fill.as_str())).count();
    assert_eq!(layered, on_dark.len(), "the folded mark has three colours");

    let dark = Look { tile: "#1C1C1E", border: "#FFFFFF", folded: &on_dark, flat: "#FFFFFF" };
    let light = Look { tile: "#FFFFFF", border: "#000000", folded: &on_light, flat: "#1C1C1E" };
    for (look, name) in [(&dark, "dove-dark.ico"), (&light, "dove-light.ico")] {
        let images: Vec<(u32, Vec<u8>)> = SIZES.iter().map(|&side| (side, app_icon(look, silhouette, side))).collect();
        if name == "dove-dark.ico" {
            for (side, png) in &images {
                write(&dir, &format!("app-icon-dark-{side}.png"), png);
            }
        }
        write(&dir, name, ico(&images));
    }
    write(&dir, "tray-icon.png", png(&icon_svg(&dark, silhouette, 64., 64., false), 64));

    let mac = |side: u32| {
        let canvas = side as f32;
        let body = (canvas * MAC_BODY).round();
        png(&icon_svg(&dark, silhouette, canvas, body, body >= FOLDS_FROM), side)
    };
    let mut drawn: HashMap<u32, Vec<u8>> = HashMap::new();
    let kinds: [(&[u8; 4], u32); 11] = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"icp6", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024),
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic13", 256),
        (b"ic14", 512),
    ];
    for (_, side) in kinds {
        drawn.entry(side).or_insert_with(|| mac(side));
    }
    let images: Vec<(&[u8; 4], &[u8])> = kinds.iter().map(|(kind, side)| (*kind, drawn[side].as_slice())).collect();
    write(&dir, "dove.icns", icns(&images));
}
