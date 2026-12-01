//! dove patch (partial repaint): which pixels of the window a frame changed.
//! See vendor/README.md.
//!
//! Every primitive of a drawn frame leaves a [`Mark`]: a hash of all the
//! renderer reads of it except its `order`, the pixels it can touch (its
//! reach) and its place in the frame's drawing order (its rank). A batch of
//! paths and a run of backdrop blurs leave one mark each, since what they
//! draw depends on what they are batched with.
//!
//! [`Differ::diff`] compares two frames by their marks. Marks are matched
//! kind by kind by hash, whatever their position, so a primitive inserted
//! early in a list costs only itself. A mark without a match is damage, in
//! the old frame (it went away) and in the new one (it came). Two matched
//! primitives the frames draw in a different order are damage where their
//! reaches overlap. A pixel outside all of that is covered by the same
//! primitives, drawn in the same order, in both frames, so it is the same.
//!
//! `order` is left out of the hash because it is not stable: it is one more
//! than the deepest primitive painted earlier under the same bounds, so a
//! glyph typed into a line can lift the border quad of every container
//! around it (borders are painted after children). What `order` decides, the
//! drawing order of overlapping primitives, is compared through the ranks.

use collections::FxHashMap;
use gpui::{
    BackdropBlur, Bounds, Path, PrimitiveBatch, Quad, RenderStep, ScaledPixels, Scene,
    TransformationMatrix, point, size,
};

/// How many rects the damage of a frame is kept as. Each is one pass over
/// the frame's batches.
pub(super) const MAX_RECTS: usize = 6;

/// Above this share of the frame, in percent, a repaint is a full one.
const FULL_SHARE: i64 = 85;

/// Up to this many primitives drawn out of order are checked pair by pair
/// against the rest; beyond it their whole reach is damage.
const MOVERS_CHECKED: usize = 512;

/// Stretches of primitives to draw that are closer than this are drawn as
/// one (the scissor rect drops what lies between).
const STRETCH_GAP: usize = 8;

/// A quad hides what is under it (see [`Cover`]) only when the pixels it
/// hides are at least this many; smaller ones are not worth looking up.
const COVER_PIXELS: i64 = 64 * 64;

const NONE: u32 = u32::MAX;

/// A pixel rect of the frame, `x0`/`y0` inclusive and `x1`/`y1` exclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Rect {
    pub(super) x0: i32,
    pub(super) y0: i32,
    pub(super) x1: i32,
    pub(super) y1: i32,
}

impl Rect {
    pub(super) const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub(super) fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            (self.x1 - self.x0) as i64 * (self.y1 - self.y0) as i64
        }
    }

    pub(super) fn intersects(&self, other: &Rect) -> bool {
        self.x0.max(other.x0) < self.x1.min(other.x1) && self.y0.max(other.y0) < self.y1.min(other.y1)
    }

    /// The pixels in both, the default (empty) rect when there are none.
    pub(super) fn intersect(&self, other: &Rect) -> Rect {
        let rect = Rect {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        };
        if rect.is_empty() { Rect::default() } else { rect }
    }

    /// The smallest rect holding both.
    pub(super) fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        Rect {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    pub(super) fn contains(&self, other: &Rect) -> bool {
        other.is_empty()
            || (self.x0 <= other.x0 && self.y0 <= other.y0 && self.x1 >= other.x1 && self.y1 >= other.y1)
    }

    /// Grown by `by` pixels on every side.
    pub(super) fn dilate(&self, by: i32) -> Rect {
        Rect {
            x0: self.x0 - by,
            y0: self.y0 - by,
            x1: self.x1 + by,
            y1: self.y1 + by,
        }
    }

    /// The pixels of `frame` that `bounds` can cover: `bounds` rounded
    /// outward. `None` when `bounds` is not finite.
    pub(super) fn of(bounds: &Bounds<ScaledPixels>, frame: Rect) -> Option<Rect> {
        let (x, y) = (bounds.origin.x.0, bounds.origin.y.0);
        let (right, bottom) = (x + bounds.size.width.0, y + bounds.size.height.0);
        if !(x.is_finite() && y.is_finite() && right.is_finite() && bottom.is_finite()) {
            return None;
        }
        // `as` saturates, and the frame is far inside what an i32 holds.
        Some(Rect::new(x.floor() as i32, y.floor() as i32, right.ceil() as i32, bottom.ceil() as i32).intersect(&frame))
    }
}

/// A set of pixels as at most [`MAX_RECTS`] rects, no two of which overlap.
/// Rects that overlap, or whose union wastes little, are joined as they are
/// added; one too many joins the two that waste the least.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Rects(Vec<Rect>);

impl Rects {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn as_slice(&self) -> &[Rect] {
        &self.0
    }

    pub(super) fn area(&self) -> i64 {
        self.0.iter().map(Rect::area).sum()
    }

    pub(super) fn add(&mut self, mut rect: Rect) {
        if rect.is_empty() {
            return;
        }
        loop {
            let mut grew = false;
            let mut index = 0;
            while index < self.0.len() {
                let other = self.0[index];
                if other.contains(&rect) {
                    return;
                }
                if Self::joins(&other, &rect) {
                    rect = rect.union(&other);
                    self.0.swap_remove(index);
                    grew = true;
                } else {
                    index += 1;
                }
            }
            if !grew {
                break;
            }
        }
        self.0.push(rect);
        if self.0.len() > MAX_RECTS {
            let mut best = (0, 1, i64::MAX);
            for i in 0..self.0.len() {
                for j in i + 1..self.0.len() {
                    let waste = self.0[i].union(&self.0[j]).area() - self.0[i].area() - self.0[j].area();
                    if waste < best.2 {
                        best = (i, j, waste);
                    }
                }
            }
            let joined = self.0[best.0].union(&self.0[best.1]);
            self.0.swap_remove(best.1);
            self.0.swap_remove(best.0);
            self.add(joined);
        }
    }

    pub(super) fn add_all(&mut self, other: &Rects) {
        for rect in &other.0 {
            self.add(*rect);
        }
    }

    /// Whether two rects are better painted as one: they overlap, or their
    /// union holds little more than they do.
    fn joins(a: &Rect, b: &Rect) -> bool {
        if a.intersects(b) {
            return true;
        }
        let both = a.area() + b.area();
        a.union(b).area() <= both + both / 4 + 1024
    }

    /// Grows the set until every one of `reads` it touches lies inside one
    /// of its rects. `reads` are the rects backdrop blurs read: a blur whose
    /// backdrop is partly repainted must have all of it repainted, since it
    /// reads it as it was before the blur drew.
    pub(super) fn cover_touched(&mut self, reads: impl Iterator<Item = Rect> + Clone) {
        loop {
            let mut grew = false;
            for read in reads.clone() {
                let touched = self.0.iter().any(|rect| rect.intersects(&read));
                if touched && !self.0.iter().any(|rect| rect.contains(&read)) {
                    self.add(read);
                    grew = true;
                }
            }
            if !grew {
                return;
            }
        }
    }
}

/// What a presented frame changed against the one presented before it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Damage {
    /// Anything: nothing of the frame before can be kept.
    Full,
    Rects(Rects),
}

/// What a back buffer that holds the frame of `history.len() + 1` presents
/// ago lacks of the frame presented last: what each frame presented since
/// that one changed (`history`, any order). A flip-sequential swap chain of
/// N buffers hands back the buffer of N presents ago, so `history` is the
/// damage of the N - 1 frames presented before the last. The renderer
/// copies that much from the buffer of the frame presented last, and then
/// paints what the new frame changes.
pub(super) fn stale(history: &[Damage]) -> Damage {
    let mut rects = Rects::default();
    for damage in history {
        match damage {
            Damage::Full => return Damage::Full,
            Damage::Rects(damaged) => rects.add_all(damaged),
        }
    }
    Damage::Rects(rects)
}

/// Whether `rects` take up so much of `frame` that painting all of it is as
/// cheap.
pub(super) fn covers(rects: &Rects, frame: Rect) -> bool {
    rects.area() * 100 >= frame.area() * FULL_SHARE
}

/// One drawn thing of a frame: a primitive, a batch of paths or a run of
/// backdrop blurs.
#[derive(Clone, Copy, Debug)]
pub(super) struct Mark {
    /// Of everything drawing reads of it, except its `order`.
    pub(super) hash: u64,
    /// The pixels it can change. For a run of blurs, the pixels it reads.
    pub(super) reach: Rect,
    /// Its place in the frame's drawing order.
    pub(super) rank: u32,
}

pub(super) const SHADOWS: usize = 0;
pub(super) const QUADS: usize = 1;
/// One mark per batch of paths.
pub(super) const PATHS: usize = 2;
pub(super) const UNDERLINES: usize = 3;
pub(super) const MONOCHROME_SPRITES: usize = 4;
pub(super) const SUBPIXEL_SPRITES: usize = 5;
pub(super) const POLYCHROME_SPRITES: usize = 6;
/// One mark per run of backdrop blurs.
pub(super) const BLURS: usize = 7;
const KINDS: usize = 8;

/// A quad that hides everything drawn before it inside `inner`: its
/// background is one fully opaque colour, and `inner` is clear of its
/// border, its rounded corners and its antialiased edge, and inside its
/// content mask. There the quad's shader returns that colour with alpha 1
/// and the blend replaces the pixel, whatever it was. A rect painted inside
/// `inner` therefore needs nothing that is drawn before the quad, not even
/// to be cleared.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cover {
    /// The quad's place in the drawing order.
    pub(super) rank: u32,
    pub(super) inner: Rect,
}

/// The marks of a frame, by kind, in the order of the scene's lists.
#[derive(Default)]
pub(super) struct Marks {
    pub(super) kinds: [Vec<Mark>; KINDS],
    /// How many marks there are: their ranks are `0..len`.
    len: u32,
    /// A primitive's bounds were not finite: where it draws is unknown.
    pub(super) unbounded: bool,
    covers: Vec<Cover>,
}

impl Marks {
    /// Marks `scene` as drawn into `frame`. `blur_reads` tells the pixels a
    /// run of backdrop blurs reads (they hold the ones it writes).
    pub(super) fn of_scene(
        &mut self,
        scene: &Scene,
        frame: Rect,
        blur_reads: impl Fn(&[BackdropBlur]) -> Rect,
    ) {
        for marks in &mut self.kinds {
            marks.clear();
        }
        let mut unbounded = false;
        let mut bounded = |rect: Option<Rect>| {
            rect.unwrap_or_else(|| {
                unbounded = true;
                frame
            })
        };
        let mark = |hash: u64, reach: Rect| Mark { hash, reach, rank: 0 };

        let [shadows, quads, _, underlines, monochrome, subpixel, polychrome, _] = &mut self.kinds;
        shadows.extend(scene.shadows.iter().map(|shadow| {
            // As `shadow_vertex` places it.
            let bounds = if shadow.inset != 0 {
                shadow.element_bounds
            } else {
                shadow.bounds.dilate(shadow.blur_radius * 3.)
            };
            let clipped = bounds.intersect(&shadow.content_mask.bounds);
            mark(hash_after_order(shadow), bounded(Rect::of(&clipped, frame)))
        }));
        quads.extend(scene.quads.iter().map(|quad| {
            let clipped = quad.bounds.intersect(&quad.content_mask.bounds);
            mark(hash_after_order(quad), bounded(Rect::of(&clipped, frame)))
        }));
        underlines.extend(scene.underlines.iter().map(|underline| {
            let clipped = underline.bounds.intersect(&underline.content_mask.bounds);
            mark(hash_after_order(underline), bounded(Rect::of(&clipped, frame)))
        }));
        monochrome.extend(scene.monochrome_sprites.iter().map(|sprite| {
            let reach = transformed_reach(&sprite.bounds, &sprite.content_mask.bounds, &sprite.transformation, frame);
            mark(hash_after_order(sprite), bounded(reach))
        }));
        subpixel.extend(scene.subpixel_sprites.iter().map(|sprite| {
            let reach = transformed_reach(&sprite.bounds, &sprite.content_mask.bounds, &sprite.transformation, frame);
            mark(hash_after_order(sprite), bounded(reach))
        }));
        polychrome.extend(scene.polychrome_sprites.iter().map(|sprite| {
            let clipped = sprite.bounds.intersect(&sprite.content_mask.bounds);
            mark(hash_after_order(sprite), bounded(Rect::of(&clipped, frame)))
        }));

        // The drawing order, and the marks of what is drawn batch-wise.
        let mut rank = 0;
        let mut ranked = |marks: &mut [Mark]| {
            for mark in marks {
                mark.rank = rank;
                rank += 1;
            }
        };
        for step in scene.batches_with_backdrop_blurs() {
            match step {
                RenderStep::Batch(PrimitiveBatch::Shadows(range)) => ranked(&mut self.kinds[SHADOWS][range]),
                RenderStep::Batch(PrimitiveBatch::Quads(range)) => ranked(&mut self.kinds[QUADS][range]),
                RenderStep::Batch(PrimitiveBatch::Underlines(range)) => ranked(&mut self.kinds[UNDERLINES][range]),
                RenderStep::Batch(PrimitiveBatch::MonochromeSprites { range, .. }) => {
                    ranked(&mut self.kinds[MONOCHROME_SPRITES][range])
                }
                RenderStep::Batch(PrimitiveBatch::SubpixelSprites { range, .. }) => {
                    ranked(&mut self.kinds[SUBPIXEL_SPRITES][range])
                }
                RenderStep::Batch(PrimitiveBatch::PolychromeSprites { range, .. }) => {
                    ranked(&mut self.kinds[POLYCHROME_SPRITES][range])
                }
                RenderStep::Batch(PrimitiveBatch::Paths(range)) => {
                    let (hash, reach) = path_batch(&scene.paths[range], frame);
                    self.kinds[PATHS].push(mark(hash, bounded(reach)));
                    ranked(std::slice::from_mut(self.kinds[PATHS].last_mut().unwrap()));
                }
                RenderStep::BackdropBlurs(range) => {
                    let blurs = &scene.backdrop_blurs[range];
                    let mut hasher = Hasher::new();
                    for blur in blurs {
                        hasher.bytes(after_order(blur));
                    }
                    self.kinds[BLURS].push(mark(hasher.finish(), blur_reads(blurs)));
                    ranked(std::slice::from_mut(self.kinds[BLURS].last_mut().unwrap()));
                }
                // The DirectX renderer draws no surfaces.
                RenderStep::Batch(PrimitiveBatch::Surfaces(_)) => {}
            }
        }
        self.len = rank;
        self.unbounded = unbounded;
        self.covers.clear();
        for (quad, mark) in scene.quads.iter().zip(&self.kinds[QUADS]) {
            if let Some(inner) = opaque_inner(quad, frame) {
                self.covers.push(Cover { rank: mark.rank, inner });
            }
        }
    }

    /// The rank from which drawing `rect` may start: that of the last quad
    /// that hides everything before it there ([`Cover`]). `None` when
    /// nothing does, and the rect is cleared and everything drawn.
    pub(super) fn covered_from(&self, rect: &Rect) -> Option<u32> {
        self.covers
            .iter()
            .filter(|cover| cover.inner.contains(rect))
            .map(|cover| cover.rank)
            .max()
    }
}

/// Where `quad` replaces whatever is under it: see [`Cover`]. As
/// `quad_fragment` draws it, a pixel further than the border's width plus
/// half a pixel from every edge, and further than the largest corner radius,
/// gets the background colour unchanged.
fn opaque_inner(quad: &Quad, frame: Rect) -> Option<Rect> {
    if quad.background.as_solid()?.a != 1. {
        return None;
    }
    let radii = quad.corner_radii;
    let widths = quad.border_widths;
    let radius = radii.top_left.0.max(radii.top_right.0).max(radii.bottom_left.0).max(radii.bottom_right.0);
    let border = widths.top.0.max(widths.right.0).max(widths.bottom.0).max(widths.left.0);
    let inset = radius.max(0.) + border.max(0.) + 1.;
    let (bounds, mask) = (quad.bounds, quad.content_mask.bounds);
    let left = (bounds.origin.x.0 + inset).max(mask.origin.x.0).ceil();
    let top = (bounds.origin.y.0 + inset).max(mask.origin.y.0).ceil();
    let right = (bounds.origin.x.0 + bounds.size.width.0 - inset).min(mask.origin.x.0 + mask.size.width.0).floor();
    let bottom = (bounds.origin.y.0 + bounds.size.height.0 - inset).min(mask.origin.y.0 + mask.size.height.0).floor();
    if !(left.is_finite() && top.is_finite() && right.is_finite() && bottom.is_finite()) {
        return None;
    }
    let inner = Rect::new(left as i32, top as i32, right as i32, bottom as i32).intersect(&frame);
    (inner.area() >= COVER_PIXELS).then_some(inner)
}

/// A batch of paths as one mark: the paths are rasterised together into one
/// texture and copied to the frame path by path when they share an order,
/// else as one rect around them all (`draw_paths_from_intermediate`), so
/// which paths share a batch is part of what is drawn.
fn path_batch(paths: &[Path<ScaledPixels>], frame: Rect) -> (u64, Option<Rect>) {
    let mut hasher = Hasher::new();
    let mut reach = Some(Rect::default());
    let one_order = paths.first().map(|path| path.order) == paths.last().map(|path| path.order);
    hasher.bytes(&[one_order as u8; 8]);
    for path in paths {
        hasher.bytes(bytes_of(&path.bounds));
        hasher.bytes(bytes_of(&path.content_mask));
        hasher.bytes(bytes_of(&path.color));
        hasher.bytes(&(path.vertices.len() as u64).to_ne_bytes());
        // SAFETY: `PathVertex<ScaledPixels>` is `repr(C)` of twelve `f32`,
        // without padding; the renderer copies it to the GPU the same way.
        hasher.bytes(unsafe {
            std::slice::from_raw_parts(path.vertices.as_ptr().cast::<u8>(), std::mem::size_of_val(path.vertices.as_slice()))
        });
        reach = match (reach, Rect::of(&path.clipped_bounds(), frame)) {
            (Some(reach), Some(rect)) => Some(reach.union(&rect)),
            _ => None,
        };
    }
    (hasher.finish(), reach)
}

/// Where a sprite the shader places with `transformation` can draw
/// (`to_device_position_transformed`, clipped to `mask` on screen).
fn transformed_reach(
    bounds: &Bounds<ScaledPixels>,
    mask: &Bounds<ScaledPixels>,
    transformation: &TransformationMatrix,
    frame: Rect,
) -> Option<Rect> {
    if *transformation == TransformationMatrix::unit() {
        return Rect::of(&bounds.intersect(mask), frame);
    }
    let [[a, b], [c, d]] = transformation.rotation_scale;
    let [tx, ty] = transformation.translation;
    let (x0, y0) = (bounds.origin.x.0, bounds.origin.y.0);
    let (x1, y1) = (x0 + bounds.size.width.0, y0 + bounds.size.height.0);
    let (mut left, mut top, mut right, mut bottom) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        // The matrix as the shader multiplies it, and its transpose too, so
        // the reach holds whichever way the rows are read.
        for (px, py) in [(a * x + b * y, c * x + d * y), (a * x + c * y, b * x + d * y)] {
            left = left.min(px + tx);
            right = right.max(px + tx);
            top = top.min(py + ty);
            bottom = bottom.max(py + ty);
        }
    }
    let around = Bounds {
        origin: point(ScaledPixels(left), ScaledPixels(top)),
        size: size(ScaledPixels(right - left), ScaledPixels(bottom - top)),
    };
    Rect::of(&around.intersect(mask), frame)
}

/// The bytes of a value the renderer hands to the GPU byte for byte: the
/// instance structs of `gpui::scene` and their parts, `repr(C)` and laid out
/// without padding for that.
fn bytes_of<T>(value: &T) -> &[u8] {
    // SAFETY: see above; any initialised memory reads as bytes.
    unsafe { std::slice::from_raw_parts((value as *const T).cast::<u8>(), std::mem::size_of::<T>()) }
}

/// The bytes of an instance struct after its leading `order: u32`.
fn after_order<T>(value: &T) -> &[u8] {
    &bytes_of(value)[std::mem::size_of::<u32>()..]
}

fn hash_after_order<T>(value: &T) -> u64 {
    let mut hasher = Hasher::new();
    hasher.bytes(after_order(value));
    hasher.finish()
}

// `after_order` relies on `order` being the first field.
const _: () = {
    use gpui::{MonochromeSprite, PolychromeSprite, Quad, Shadow, SubpixelSprite, Underline};
    assert!(std::mem::offset_of!(Shadow, order) == 0);
    assert!(std::mem::offset_of!(Quad, order) == 0);
    assert!(std::mem::offset_of!(Underline, order) == 0);
    assert!(std::mem::offset_of!(MonochromeSprite, order) == 0);
    assert!(std::mem::offset_of!(SubpixelSprite, order) == 0);
    assert!(std::mem::offset_of!(PolychromeSprite, order) == 0);
    assert!(std::mem::offset_of!(BackdropBlur, order) == 0);
};

/// A 64-bit hash of byte runs, eight bytes a step (each step is a bijection
/// of the state, so two inputs differing in one word never collide).
struct Hasher(u64);

impl Hasher {
    fn new() -> Self {
        Self(0x9e37_79b9_7f4a_7c15)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        let mut state = self.0 ^ bytes.len() as u64;
        let mut words = bytes.chunks_exact(8);
        for word in &mut words {
            let word = u64::from_ne_bytes(word.try_into().unwrap());
            state = (state.rotate_left(29) ^ word).wrapping_mul(0xff51_afd7_ed55_8ccd);
        }
        let rest = words.remainder();
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            state = (state.rotate_left(29) ^ u64::from_ne_bytes(word)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        }
        self.0 = state;
    }

    fn finish(self) -> u64 {
        let mut state = self.0;
        state ^= state >> 33;
        state = state.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        state ^ (state >> 33)
    }
}

/// Compares the marks of two frames. Kept between frames for its buffers.
#[derive(Default)]
pub(super) struct Differ {
    /// By hash, the first unmatched old mark of the stretch being matched.
    heads: FxHashMap<u64, u32>,
    /// By old mark of that stretch, the next one with the same hash.
    next: Vec<u32>,
    taken: Vec<bool>,
    /// By old rank: the rank of the mark it matched in the new frame
    /// (`NONE` without one) and its reach.
    matched: Vec<(u32, Rect)>,
    /// The matched marks as (new rank, reach), in the old drawing order.
    sequence: Vec<(u32, Rect)>,
    tails: Vec<u32>,
    before: Vec<u32>,
    kept: Vec<bool>,
}

impl Differ {
    /// Adds to `damage` every pixel that can differ between a frame with the
    /// marks `old` and one with the marks `new`.
    pub(super) fn diff(&mut self, old: &Marks, new: &Marks, damage: &mut Rects) {
        self.matched.clear();
        self.matched.resize(old.len as usize, (NONE, Rect::default()));
        for kind in 0..KINDS {
            self.match_kind(&old.kinds[kind], &new.kinds[kind], damage);
        }
        let mut last = 0;
        let in_order = self.matched.iter().filter(|(rank, _)| *rank != NONE).all(|(rank, _)| {
            let after = *rank >= last;
            last = *rank;
            after
        });
        if !in_order {
            self.reordered(damage);
        }
    }

    /// Pairs the marks of one kind by hash: first the stretches both lists
    /// start and end with, then the rest through a table. Marks left without
    /// a pair are damage.
    fn match_kind(&mut self, old: &[Mark], new: &[Mark], damage: &mut Rects) {
        let shorter = old.len().min(new.len());
        let mut start = 0;
        while start < shorter && old[start].hash == new[start].hash {
            self.matched[old[start].rank as usize] = (new[start].rank, new[start].reach);
            start += 1;
        }
        let mut end = 0;
        while end < shorter - start && old[old.len() - 1 - end].hash == new[new.len() - 1 - end].hash {
            let (old, new) = (&old[old.len() - 1 - end], &new[new.len() - 1 - end]);
            self.matched[old.rank as usize] = (new.rank, new.reach);
            end += 1;
        }
        let old = &old[start..old.len() - end];
        let new = &new[start..new.len() - end];
        if old.is_empty() || new.is_empty() {
            for mark in old.iter().chain(new) {
                damage.add(mark.reach);
            }
            return;
        }

        self.heads.clear();
        self.next.clear();
        self.next.resize(old.len(), NONE);
        self.taken.clear();
        self.taken.resize(old.len(), false);
        // Backwards, so that equal marks pair up in drawing order.
        for (index, mark) in old.iter().enumerate().rev() {
            let head = self.heads.entry(mark.hash).or_insert(NONE);
            self.next[index] = *head;
            *head = index as u32;
        }
        for mark in new {
            match self.heads.get_mut(&mark.hash) {
                Some(head) if *head != NONE => {
                    let index = *head as usize;
                    *head = self.next[index];
                    self.taken[index] = true;
                    self.matched[old[index].rank as usize] = (mark.rank, mark.reach);
                }
                _ => damage.add(mark.reach),
            }
        }
        for (mark, taken) in old.iter().zip(&self.taken) {
            if !taken {
                damage.add(mark.reach);
            }
        }
    }

    /// Some matched marks are drawn in another order than before. Keeps the
    /// longest run of them both frames draw in the same order; every pair
    /// that swapped has one of the others (a mover) in it, and is damage
    /// where the two overlap.
    fn reordered(&mut self, damage: &mut Rects) {
        self.sequence.clear();
        self.sequence.extend(self.matched.iter().filter(|(rank, _)| *rank != NONE).copied());
        let sequence = &self.sequence;

        // The longest increasing run of new ranks, by patience sorting.
        self.tails.clear();
        self.before.clear();
        for (index, (rank, _)) in sequence.iter().enumerate() {
            let pile = self.tails.partition_point(|tail| sequence[*tail as usize].0 < *rank);
            self.before.push(if pile == 0 { NONE } else { self.tails[pile - 1] });
            if pile == self.tails.len() {
                self.tails.push(index as u32);
            } else {
                self.tails[pile] = index as u32;
            }
        }
        self.kept.clear();
        self.kept.resize(sequence.len(), false);
        let mut at = self.tails.last().copied().unwrap_or(NONE);
        while at != NONE {
            self.kept[at as usize] = true;
            at = self.before[at as usize];
        }

        let movers = self.kept.iter().filter(|kept| !**kept).count();
        for (mover, (rank, reach)) in sequence.iter().enumerate() {
            if self.kept[mover] || reach.is_empty() {
                continue;
            }
            if movers > MOVERS_CHECKED {
                damage.add(*reach);
                continue;
            }
            for (other, (other_rank, other_reach)) in sequence.iter().enumerate() {
                // Drawn before the mover in one frame and after it in the other.
                if (other < mover) != (other_rank < rank) && other != mover && other_reach.intersects(reach) {
                    damage.add(other_reach.intersect(reach));
                }
            }
        }
    }
}

/// Calls `draw(first, count)` for each stretch of `marks` that reaches into
/// `rect`, stretches less than [`STRETCH_GAP`] apart as one. Marks ranked
/// before `from_rank` are left out ([`Marks::covered_from`]).
pub(super) fn stretches<E>(
    marks: &[Mark],
    rect: &Rect,
    from_rank: u32,
    mut draw: impl FnMut(usize, usize) -> Result<(), E>,
) -> Result<(), E> {
    let mut stretch: Option<(usize, usize)> = None;
    for (index, mark) in marks.iter().enumerate() {
        if mark.rank < from_rank || !mark.reach.intersects(rect) {
            continue;
        }
        stretch = match stretch {
            Some((first, end)) if index - end < STRETCH_GAP => Some((first, index + 1)),
            Some((first, end)) => {
                draw(first, end - first)?;
                Some((index, index + 1))
            }
            None => Some((index, index + 1)),
        };
    }
    if let Some((first, end)) = stretch {
        draw(first, end - first)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ContentMask, Hsla, Quad, Shadow, hsla};

    const FRAME: Rect = Rect::new(0, 0, 1000, 800);

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(y)),
            size: size(ScaledPixels(width), ScaledPixels(height)),
        }
    }

    fn everywhere() -> ContentMask<ScaledPixels> {
        ContentMask { bounds: bounds(0., 0., 1000., 800.) }
    }

    fn quad(x: f32, y: f32, width: f32, height: f32, hue: f32) -> Quad {
        Quad {
            bounds: bounds(x, y, width, height),
            content_mask: everywhere(),
            background: hsla(hue, 0.5, 0.5, 1.).into(),
            ..Default::default()
        }
    }

    fn shadow(x: f32, y: f32, width: f32, height: f32, blur: f32) -> Shadow {
        Shadow {
            order: 0,
            blur_radius: ScaledPixels(blur),
            bounds: bounds(x, y, width, height),
            corner_radii: Default::default(),
            content_mask: everywhere(),
            color: Hsla::default(),
            element_bounds: bounds(x, y, width, height),
            element_corner_radii: Default::default(),
            inset: 0,
            pad: 0,
        }
    }

    fn scene(build: impl FnOnce(&mut Scene)) -> Marks {
        let mut scene = Scene::default();
        build(&mut scene);
        scene.finish();
        let mut marks = Marks::default();
        marks.of_scene(&scene, FRAME, |_| Rect::default());
        marks
    }

    fn damage(old: &Marks, new: &Marks) -> Vec<Rect> {
        let mut rects = Rects::default();
        Differ::default().diff(old, new, &mut rects);
        let mut rects = rects.as_slice().to_vec();
        rects.sort_by_key(|rect| (rect.y0, rect.x0));
        rects
    }

    /// A page of quads far enough apart that none joins another.
    fn page(scene: &mut Scene) {
        scene.insert_primitive(quad(0., 0., 1000., 800., 0.1));
        for row in 0..6 {
            scene.insert_primitive(quad(100., 50. + 120. * row as f32, 300., 20., 0.2));
        }
    }

    #[test]
    fn identical_scenes_give_no_damage() {
        let old = scene(page);
        let new = scene(page);
        assert_eq!(damage(&old, &new), vec![]);
    }

    #[test]
    fn inserted_primitive_damages_only_itself() {
        let old = scene(page);
        // Painted second, so every later quad moves down the list; over the
        // background only, so the others keep their order as well.
        let new = scene(|scene| {
            scene.insert_primitive(quad(0., 0., 1000., 800., 0.1));
            scene.insert_primitive(quad(600., 400., 30., 40., 0.7));
            for row in 0..6 {
                scene.insert_primitive(quad(100., 50. + 120. * row as f32, 300., 20., 0.2));
            }
        });
        assert_eq!(damage(&old, &new), vec![Rect::new(600, 400, 630, 440)]);
        // Taken out again, it damages the same pixels.
        assert_eq!(damage(&new, &old), vec![Rect::new(600, 400, 630, 440)]);
    }

    #[test]
    fn inserted_primitive_that_lifts_the_order_of_others_damages_only_itself() {
        // A border around the rows, painted after them: its `order` is one
        // more than the deepest thing under it.
        let border = |scene: &mut Scene| scene.insert_primitive(quad(50., 20., 500., 700., 0.9));
        let old = scene(|scene| {
            page(scene);
            border(scene);
        });
        // A quad over the first row lifts the border's order.
        let new = scene(|scene| {
            page(scene);
            scene.insert_primitive(quad(120., 52., 8., 16., 0.4));
            border(scene);
        });
        // The border overlaps the caret and is still drawn after it, as
        // before; only the caret itself is new.
        assert_eq!(damage(&old, &new), vec![Rect::new(120, 52, 128, 68)]);
    }

    #[test]
    fn moved_primitive_damages_both_places() {
        let old = scene(|scene| {
            page(scene);
            scene.insert_primitive(quad(900., 100., 2., 20., 0.4));
        });
        let new = scene(|scene| {
            page(scene);
            scene.insert_primitive(quad(600., 500., 2., 20., 0.4));
        });
        assert_eq!(damage(&old, &new), vec![Rect::new(900, 100, 902, 120), Rect::new(600, 500, 602, 520)]);
    }

    #[test]
    fn changed_color_damages_the_primitive() {
        let old = scene(page);
        let new = scene(|scene| {
            page(scene);
            scene.quads[3].background = hsla(0.6, 0.5, 0.5, 1.).into();
        });
        let rects = damage(&old, &new);
        assert_eq!(rects.len(), 1);
        assert_eq!((rects[0].x0, rects[0].x1), (100, 400));
    }

    #[test]
    fn shadow_reach_is_included() {
        let old = scene(page);
        let new = scene(|scene| {
            page(scene);
            scene.insert_primitive(shadow(600., 300., 100., 50., 10.));
        });
        // Three blur radii on every side, as the shader draws it.
        assert_eq!(damage(&old, &new), vec![Rect::new(570, 270, 730, 380)]);
    }

    #[test]
    fn clipped_primitive_damages_what_its_mask_leaves() {
        let old = scene(page);
        let new = scene(|scene| {
            page(scene);
            let mut quad = quad(600., 300., 100., 50., 0.3);
            quad.content_mask = ContentMask { bounds: bounds(650., 0., 20., 800.) };
            scene.insert_primitive(quad);
        });
        assert_eq!(damage(&old, &new), vec![Rect::new(650, 300, 670, 350)]);
    }

    #[test]
    fn swapped_overlapping_primitives_damage_their_overlap() {
        let first = quad(500., 300., 100., 100., 0.3);
        let second = quad(550., 350., 100., 100., 0.6);
        let old = scene(|scene| {
            page(scene);
            scene.insert_primitive(first);
            scene.insert_primitive(second);
        });
        let new = scene(|scene| {
            page(scene);
            scene.insert_primitive(second);
            scene.insert_primitive(first);
        });
        assert_eq!(damage(&old, &new), vec![Rect::new(550, 350, 600, 400)]);
    }

    #[test]
    fn primitive_with_bounds_that_are_not_finite_is_unbounded() {
        // A mask bounds whatever is inside it; without a finite one there
        // is no telling where the primitive draws.
        let marks = scene(|scene| {
            let mut quad = quad(10., 10., f32::INFINITY, 10., 0.3);
            quad.content_mask = ContentMask { bounds: bounds(0., 0., f32::INFINITY, 800.) };
            scene.insert_primitive(quad);
        });
        assert!(marks.unbounded);
        let marks = scene(|scene| scene.insert_primitive(quad(10., 10., f32::INFINITY, 10., 0.3)));
        assert!(!marks.unbounded);
        assert_eq!(marks.kinds[QUADS][0].reach, Rect::new(10, 10, 1000, 20));
    }

    #[test]
    fn rects_join_neighbours_and_keep_far_ones_apart() {
        let mut rects = Rects::default();
        // Glyphs of a line.
        for glyph in 0..40 {
            rects.add(Rect::new(100 + glyph * 12, 200, 110 + glyph * 12, 220));
        }
        assert_eq!(rects.as_slice(), &[Rect::new(100, 200, 578, 220)]);
        // A status item at the other end of the window stays its own rect.
        rects.add(Rect::new(900, 780, 960, 796));
        assert_eq!(rects.as_slice().len(), 2);
        // Overlapping rects never stay apart.
        rects.add(Rect::new(500, 210, 950, 790));
        assert_eq!(rects.as_slice(), &[Rect::new(100, 200, 960, 796)]);
    }

    #[test]
    fn rects_stay_within_their_limit() {
        let mut rects = Rects::default();
        for index in 0..20 {
            rects.add(Rect::new(index * 50, index * 40, index * 50 + 4, index * 40 + 4));
        }
        assert!(rects.as_slice().len() <= MAX_RECTS);
        for index in 0..20 {
            let rect = Rect::new(index * 50, index * 40, index * 50 + 4, index * 40 + 4);
            assert!(rects.as_slice().iter().any(|held| held.contains(&rect)));
        }
        for (index, a) in rects.as_slice().iter().enumerate() {
            for b in &rects.as_slice()[index + 1..] {
                assert!(!a.intersects(b));
            }
        }
    }

    fn rects(of: &[Rect]) -> Rects {
        let mut rects = Rects::default();
        for rect in of {
            rects.add(*rect);
        }
        rects
    }

    #[test]
    fn stale_is_the_union_over_the_buffers_since() {
        // Three buffers: the back buffer holds the frame of three presents
        // ago, which lacks what the two frames before the last one changed.
        let caret = Rect::new(100, 100, 102, 120);
        let caret_before = Rect::new(300, 100, 302, 120);
        let status = Rect::new(900, 780, 960, 796);
        let history = [Damage::Rects(rects(&[caret, status])), Damage::Rects(rects(&[caret_before]))];
        let Damage::Rects(lacking) = stale(&history) else {
            panic!("the whole frame");
        };
        let mut lacking = lacking.as_slice().to_vec();
        lacking.sort_by_key(|rect| rect.x0);
        assert_eq!(lacking, vec![caret, caret_before, status]);
        // A buffer as old as the frame presented last lacks nothing.
        assert_eq!(stale(&[]), Damage::Rects(Rects::default()));
    }

    #[test]
    fn stale_is_everything_while_a_frame_since_changed_everything() {
        let some = Damage::Rects(rects(&[Rect::new(100, 100, 102, 120)]));
        let none = Damage::Rects(Rects::default());
        assert_eq!(stale(&[none.clone(), Damage::Full]), Damage::Full);
        assert_eq!(stale(&[Damage::Full, some.clone()]), Damage::Full);
        assert_eq!(stale(&[some.clone(), none]), some);
    }

    #[test]
    fn damage_of_most_of_the_frame_is_painted_whole() {
        assert!(covers(&rects(&[Rect::new(0, 0, 1000, 700)]), FRAME));
        assert!(!covers(&rects(&[Rect::new(0, 0, 1000, 600)]), FRAME));
    }

    #[test]
    fn rects_grow_over_a_blur_they_touch() {
        // A blur reads x 400..600; damage that touches it must hold all of it.
        let read = Rect::new(400, 300, 600, 400);
        let mut touching = rects(&[Rect::new(380, 320, 410, 330)]);
        touching.cover_touched(std::iter::once(read));
        assert_eq!(touching.as_slice(), &[Rect::new(380, 300, 600, 400)]);
        let mut apart = rects(&[Rect::new(10, 10, 20, 20)]);
        apart.cover_touched(std::iter::once(read));
        assert_eq!(apart.as_slice(), &[Rect::new(10, 10, 20, 20)]);
    }

    #[test]
    fn stretches_cover_what_reaches_the_rect() {
        let marks: Vec<Mark> = (0..100)
            .map(|index| Mark { hash: 0, reach: Rect::new(index * 10, 0, index * 10 + 10, 10), rank: index as u32 })
            .collect();
        let drawn = |marks: &[Mark], from_rank: u32| {
            let mut drawn = Vec::new();
            stretches(marks, &Rect::new(95, 0, 125, 10), from_rank, |first, count| {
                drawn.push((first, count));
                Ok::<(), ()>(())
            })
            .unwrap();
            drawn
        };
        assert_eq!(drawn(&marks, 0), vec![(9, 4)]);
        // What is ranked before a cover is left out.
        assert_eq!(drawn(&marks, 11), vec![(11, 2)]);
        // Two stretches far apart are two draws.
        let mut marks = marks;
        marks[60].reach = Rect::new(100, 0, 110, 10);
        assert_eq!(drawn(&marks, 0), vec![(9, 4), (60, 1)]);
    }

    #[test]
    fn opaque_quad_covers_what_is_under_its_inside() {
        let marks = scene(|scene| {
            // The window's background, then a rounded, bordered panel, a
            // translucent quad and a row.
            scene.insert_primitive(quad(0., 0., 1000., 800., 0.1));
            let mut panel = quad(100., 100., 600., 500., 0.2);
            panel.corner_radii = gpui::Corners::all(ScaledPixels(12.));
            panel.border_widths = gpui::Edges::all(ScaledPixels(2.));
            scene.insert_primitive(panel);
            let mut veil = quad(150., 150., 400., 300., 0.3);
            veil.background = hsla(0.3, 0.5, 0.5, 0.5).into();
            scene.insert_primitive(veil);
            scene.insert_primitive(quad(200., 200., 100., 20., 0.4));
        });
        let rank = |index: usize| marks.kinds[QUADS][index].rank;
        // Inside the panel, clear of its border and corners: from the panel
        // on. The veil over it hides nothing.
        assert_eq!(marks.covered_from(&Rect::new(300, 300, 400, 320)), Some(rank(1)));
        // At the panel's rounded corner, and across its edge: from the
        // window's background on.
        assert_eq!(marks.covered_from(&Rect::new(100, 100, 140, 140)), Some(rank(0)));
        assert_eq!(marks.covered_from(&Rect::new(50, 300, 400, 320)), Some(rank(0)));
        // The row is too small to be looked up; the window's edge is under
        // no quad's inside.
        assert_eq!(marks.covered_from(&Rect::new(210, 202, 220, 210)), Some(rank(1)));
        assert_eq!(marks.covered_from(&Rect::new(0, 0, 50, 50)), None);
    }

    #[test]
    fn hash_ignores_order_and_nothing_else() {
        let mut a = quad(10., 10., 20., 20., 0.3);
        let mut b = a;
        b.order = 7;
        assert_eq!(hash_after_order(&a), hash_after_order(&b));
        a.bounds.origin.x = ScaledPixels(10.5);
        assert_ne!(hash_after_order(&a), hash_after_order(&b));
    }
}
