//! Pixels: photos sampled through a transform, strokes, shapes and sprites laid over a
//! canvas, blur and mosaic. Everything works by rows on rayon's threads.

use std::sync::Arc;

use rayon::prelude::*;

use super::geometry::{Point, Rect, Transform};
use super::layers::{Color, Effect, EffectKind, Fill, Form, Shape, Stroke, segment_distance};
use crate::app::photos::{DecodedPhoto, PixelLayout, resize};

/// RGBA pixels being composed; a photo's are opaque, a drawing's sheet has its colours
/// multiplied by their alpha.
#[derive(Clone)]
pub(super) struct Canvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Canvas {
    pub(super) fn new(width: u32, height: u32) -> Self {
        Canvas {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
    }

    /// Its rows, each with its number, in parallel.
    pub(super) fn rows(&mut self) -> impl IndexedParallelIterator<Item = (usize, &mut [u8])> {
        let stride = (self.width as usize * 4).max(1);
        self.pixels.par_chunks_mut(stride).enumerate()
    }
}

/// The pixels of a buffer or a row, four bytes each.
pub(super) fn quads(bytes: &[u8]) -> std::slice::Iter<'_, [u8; 4]> {
    bytes.as_chunks().0.iter()
}

pub(super) fn quads_mut(bytes: &mut [u8]) -> std::slice::IterMut<'_, [u8; 4]> {
    bytes.as_chunks_mut().0.iter_mut()
}

/// Where a canvas is over the frame: its top left at `origin`, `scale` of its pixels
/// per pixel of the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Space {
    pub origin: Point,
    pub scale: f32,
}

impl Space {
    /// From a point of the canvas to the frame.
    fn to_frame(self) -> Transform {
        Transform {
            scale: 1. / self.scale,
            ..Transform::at(self.origin.x, self.origin.y)
        }
    }

    /// From a point of a layer placed at `place` to the canvas.
    fn layer_to_canvas(self, place: Transform) -> Transform {
        place.then(self.to_frame().inverse())
    }
}

/// A transform as steps from a pixel to its neighbours.
#[derive(Clone, Copy)]
struct Steps {
    start: (f64, f64),
    right: (f64, f64),
    down: (f64, f64),
}

impl Steps {
    fn new(transform: Transform) -> Self {
        let (sin, cos) = f64::from(transform.angle).sin_cos();
        let scale = f64::from(transform.scale);
        let mirror = if transform.mirror { -1. } else { 1. };
        let right = (scale * cos * mirror, scale * sin * mirror);
        let down = (-scale * sin, scale * cos);
        // The first pixel's middle.
        let start = (
            f64::from(transform.x) + (right.0 + down.0) / 2.,
            f64::from(transform.y) + (right.1 + down.1) / 2.,
        );
        Steps { start, right, down }
    }

    fn at(&self, x: usize, y: usize) -> Point {
        let (x, y) = (x as f64, y as f64);
        Point::new(
            (self.start.0 + self.right.0 * x + self.down.0 * y) as f32,
            (self.start.1 + self.right.1 * x + self.down.1 * y) as f32,
        )
    }
}

/// Whole pixels of a canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    x: usize,
    y: usize,
    right: usize,
    bottom: usize,
}

impl Area {
    /// The pixels of `canvas` that `around` touches; `None` when it is outside.
    fn of(around: Rect, canvas: &Canvas) -> Option<Area> {
        let area = Area {
            x: around.x.floor().max(0.) as usize,
            y: around.y.floor().max(0.) as usize,
            right: (around.right().ceil().max(0.) as usize).min(canvas.width as usize),
            bottom: (around.bottom().ceil().max(0.) as usize).min(canvas.height as usize),
        };
        (area.x < area.right && area.y < area.bottom).then_some(area)
    }

    fn width(self) -> usize {
        self.right - self.x
    }

    fn height(self) -> usize {
        self.bottom - self.y
    }
}

fn smooth(value: f32) -> f32 {
    let value = value.clamp(0., 1.);
    value * value * (3. - 2. * value)
}

/// How much of a pixel is covered, `inside` pixels inside an edge that fades over
/// `fade` pixels, inwards.
fn cover(inside: f32, fade: f32) -> f32 {
    if fade <= 1. {
        (inside + 0.5).clamp(0., 1.)
    } else {
        smooth((inside + 0.5) / fade)
    }
}

// --- The photo ---------------------------------------------------------------------

/// A photo and its halves, so that scaled down it is read near its size.
#[derive(Clone)]
pub(super) struct Levels(Arc<Vec<DecodedPhoto>>);

impl Levels {
    /// `photo` opaque (over white), in RGBA, and its halves down to some 512 pixels.
    pub(super) fn new(photo: DecodedPhoto) -> Levels {
        let mut photo = photo.into_layout(PixelLayout::Rgba);
        photo.pixels.par_chunks_mut(4 * 4096).for_each(|chunk| {
            for pixel in quads_mut(chunk) {
                if let [r, g, b, a] = pixel
                    && *a < 255
                {
                    let alpha = u32::from(*a);
                    for c in [r, g, b] {
                        *c = ((u32::from(*c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
                    }
                    *a = 255;
                }
            }
        });
        let mut levels = vec![photo];
        while let Some(last) = levels.last() {
            if last.width.max(last.height) <= 1024 {
                break;
            }
            let (width, height) = (last.width.div_ceil(2), last.height.div_ceil(2));
            match resize(last, width, height) {
                Ok(half) => levels.push(half),
                Err(_) => break,
            }
        }
        Levels(Arc::new(levels))
    }

    /// The photo's own size.
    pub(super) fn size(&self) -> (u32, u32) {
        self.0.first().map_or((0, 0), |p| (p.width, p.height))
    }

    /// The photo seen through `to_photo`, from the canvas's pixels to its own; `fine`,
    /// it stays sharper when turned (slower).
    pub(super) fn draw(&self, width: u32, height: u32, to_photo: Transform, fine: bool) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        // The smallest one still as big as what is drawn.
        let level = (self.0.iter().enumerate())
            .take_while(|(at, _)| (1u32 << at) as f32 <= to_photo.scale * 1.01)
            .last()
            .or_else(|| self.0.iter().enumerate().next());
        let (Some((_, level)), (full, full_height)) = (level, self.size()) else {
            return canvas;
        };
        let ratio = (
            level.width as f32 / full.max(1) as f32,
            level.height as f32 / full_height.max(1) as f32,
        );
        let steps = Steps::new(to_photo);
        let quarter = to_photo.angle / std::f32::consts::FRAC_PI_2;
        let turned = (quarter - quarter.round()).abs() > 1e-5;
        let fine = fine && (turned || to_photo.scale < 0.99);
        canvas.rows().for_each(|(y, row)| {
            for (x, pixel) in quads_mut(row).enumerate() {
                let at = steps.at(x, y);
                let (px, py) = (at.x * ratio.0, at.y * ratio.1);
                let [r, g, b, _] = match fine {
                    true => bicubic(level, px, py),
                    false => bilinear(&level.pixels, level.width, level.height, px, py),
                };
                pixel.copy_from_slice(&[round(r), round(g), round(b), 255]);
            }
        });
        canvas
    }
}

fn round(value: f32) -> u8 {
    (value + 0.5) as u8
}

fn texel(pixels: &[u8], width: u32, height: u32, x: i32, y: i32) -> [f32; 4] {
    // In this order, an image without a pixel is read as nothing.
    let x = x.min(width as i32 - 1).max(0) as usize;
    let y = y.min(height as i32 - 1).max(0) as usize;
    let at = (y * width as usize + x) * 4;
    match pixels.get(at..at + 4) {
        Some([r, g, b, a]) => [f32::from(*r), f32::from(*g), f32::from(*b), f32::from(*a)],
        _ => [0.; 4],
    }
}

/// The colour at a point, between its four neighbours, the edges going on outside.
fn bilinear(pixels: &[u8], width: u32, height: u32, x: f32, y: f32) -> [f32; 4] {
    let (x, y) = (x - 0.5, y - 0.5);
    let (left, top) = (x.floor(), y.floor());
    let (dx, dy) = (x - left, y - top);
    let (left, top) = (left as i32, top as i32);
    let mut out = [0.; 4];
    for (weight, ox, oy) in [
        ((1. - dx) * (1. - dy), 0, 0),
        (dx * (1. - dy), 1, 0),
        ((1. - dx) * dy, 0, 1),
        (dx * dy, 1, 1),
    ] {
        // A pixel read right at its middle needs none of its neighbours.
        if weight > 0.001 {
            let texel = texel(pixels, width, height, left + ox, top + oy);
            for (sum, c) in out.iter_mut().zip(texel) {
                *sum += c * weight;
            }
        }
    }
    out
}

/// Catmull-Rom, between the sixteen neighbours: keeps a turned photo's details.
fn bicubic(photo: &DecodedPhoto, x: f32, y: f32) -> [f32; 4] {
    fn weights(t: f32) -> [f32; 4] {
        let (t2, t3) = (t * t, t * t * t);
        [
            0.5 * (-t3 + 2. * t2 - t),
            0.5 * (3. * t3 - 5. * t2 + 2.),
            0.5 * (-3. * t3 + 4. * t2 + t),
            0.5 * (t3 - t2),
        ]
    }
    let (x, y) = (x - 0.5, y - 0.5);
    let (left, top) = (x.floor(), y.floor());
    let (across, along) = (weights(x - left), weights(y - top));
    let mut out = [0.; 4];
    for (oy, wy) in (-1..3).zip(along) {
        for (ox, wx) in (-1..3).zip(across) {
            let texel = texel(
                &photo.pixels,
                photo.width,
                photo.height,
                left as i32 + ox,
                top as i32 + oy,
            );
            for (sum, c) in out.iter_mut().zip(texel) {
                *sum += c * wx * wy;
            }
        }
    }
    out
}

// --- Images and texts --------------------------------------------------------------

/// An image ready to be laid over: its colours multiplied by their alpha.
#[derive(Clone)]
pub(super) struct Sprite {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Sprite {
    pub(super) fn new(photo: &DecodedPhoto) -> Sprite {
        let mut pixels = photo.pixels.clone();
        pixels.par_chunks_mut(4 * 4096).for_each(|chunk| {
            for pixel in quads_mut(chunk) {
                let [r, g, b, a] = pixel;
                if photo.layout == PixelLayout::Bgra {
                    std::mem::swap(r, b);
                }
                let alpha = u32::from(*a);
                for c in [r, g, b] {
                    *c = ((u32::from(*c) * alpha + 127) / 255) as u8;
                }
            }
        });
        Sprite {
            width: photo.width,
            height: photo.height,
            pixels,
        }
    }
}

/// Lays `sprite` over `canvas`, filling `within` of a layer's space placed at `place`.
pub(super) fn draw_sprite(
    canvas: &mut Canvas,
    space: Space,
    place: Transform,
    sprite: &Sprite,
    within: Rect,
    opacity: f32,
) {
    let to_canvas = space.layer_to_canvas(place);
    let Some(around) = Rect::around(within.corners().map(|p| to_canvas.apply(p))) else {
        return;
    };
    let Some(area) = Area::of(around.grown(1.), canvas) else {
        return;
    };
    let steps = Steps::new(to_canvas.inverse());
    let (sx, sy) = (
        sprite.width as f32 / within.width.max(1e-6),
        sprite.height as f32 / within.height.max(1e-6),
    );
    // Pixels of the canvas per pixel of the sprite.
    let size = (to_canvas.scale / sx, to_canvas.scale / sy);
    canvas.rows().enumerate_range(area).for_each(|(y, row)| {
        for (x, pixel) in quads_mut(row).enumerate().take(area.right).skip(area.x) {
            let at = steps.at(x, y);
            let (px, py) = ((at.x - within.x) * sx, (at.y - within.y) * sy);
            let edge = (px.min(sprite.width as f32 - px) * size.0)
                .min(py.min(sprite.height as f32 - py) * size.1);
            let edge = (edge + 0.5).clamp(0., 1.) * opacity;
            if edge > 0. {
                let [r, g, b, a] = bilinear(&sprite.pixels, sprite.width, sprite.height, px, py);
                let left = 1. - a / 255. * edge;
                for (c, over) in pixel.iter_mut().zip([r, g, b]) {
                    *c = round(f32::from(*c) * left + over * edge);
                }
            }
        }
    });
}

/// The rows of an area only.
trait Rows<'a>: IndexedParallelIterator<Item = (usize, &'a mut [u8])> + Sized {
    fn enumerate_range(self, area: Area) -> impl ParallelIterator<Item = (usize, &'a mut [u8])> {
        self.skip(area.y).take(area.height())
    }
}

impl<'a, T: IndexedParallelIterator<Item = (usize, &'a mut [u8])>> Rows<'a> for T {}

// --- Shapes ------------------------------------------------------------------------

/// Lays `shape`, placed at `place`, over `canvas`.
pub(super) fn draw_shape(
    canvas: &mut Canvas,
    space: Space,
    place: Transform,
    shape: &Shape,
    opacity: f32,
) {
    let to_canvas = space.layer_to_canvas(place);
    let outline = shape.outline.filter(|outline| outline.size > 0.);
    let line = outline.map_or(0., |outline| outline.size);
    let reach = match shape.form {
        Form::Arrow => line * ARROW_WIDTH,
        _ => line / 2.,
    };
    let bounds = Rect::centered(shape.width, shape.height).grown(reach);
    let Some(around) = Rect::around(bounds.corners().map(|p| to_canvas.apply(p))) else {
        return;
    };
    let Some(area) = Area::of(around.grown(1.), canvas) else {
        return;
    };
    let effect = match shape.fill {
        Some(Fill::Effect(effect)) if !shape.form.is_line() => {
            Some(EffectImage::new(canvas, space, area, effect, place.scale))
        }
        _ => None,
    };
    let steps = Steps::new(to_canvas.inverse());
    let scale = to_canvas.scale;
    let softest = shape.width.min(shape.height) * scale / 4.;
    let fill_fade = outline.map_or(0., |outline| outline.softness) * softest;
    canvas.rows().enumerate_range(area).for_each(|(y, row)| {
        for (x, pixel) in quads_mut(row).enumerate().take(area.right).skip(area.x) {
            // How far outside its edge, in pixels of the canvas.
            let outside = shape_distance(shape, line, steps.at(x, y)) * scale;
            if outside > line * scale / 2. + 1. {
                continue;
            }
            if !shape.form.is_line() {
                let covered = cover(-outside, fill_fade) * opacity;
                match (&effect, shape.fill) {
                    (Some(effect), _) => mix(pixel, effect.at(x, y), covered),
                    (None, Some(Fill::Color(color))) => paint(pixel, color, covered),
                    _ => {}
                }
            }
            if let Some(outline) = outline {
                let half = outline.size * scale / 2.;
                let inside = match shape.form.is_line() {
                    true => -outside,
                    false => half - outside.abs(),
                };
                let covered = cover(inside, outline.softness * half) * opacity;
                paint(pixel, outline.color, covered);
            }
        }
    });
}

/// An arrow head's length and half its width, for a line 1 wide.
const ARROW_LENGTH: f32 = 4.;
const ARROW_WIDTH: f32 = 1.9;

/// How far `at` is outside `shape`'s edge, negative inside. A line's edge is its
/// stroke's, `line` wide.
fn shape_distance(shape: &Shape, line: f32, at: Point) -> f32 {
    let (hw, hh) = (shape.width / 2., shape.height / 2.);
    match shape.form {
        Form::Rectangle => {
            let round = hw.min(hh) * shape.roundness.clamp(0., 1.);
            let (dx, dy) = (at.x.abs() - hw + round, at.y.abs() - hh + round);
            dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - round
        }
        Form::Ellipse => {
            let (hw, hh) = (hw.max(1e-3), hh.max(1e-3));
            let near = (at.x / hw).hypot(at.y / hh);
            let slope = (at.x / (hw * hw)).hypot(at.y / (hh * hh));
            if slope < 1e-9 {
                -hw.min(hh)
            } else {
                near * (near - 1.) / slope
            }
        }
        Form::Line => segment_distance(at, Point::new(-hw, 0.), Point::new(hw, 0.)) - line / 2.,
        Form::Arrow => {
            // Shorter than its head, the head is all there is of it.
            let head = (line * ARROW_LENGTH).min(shape.width);
            let half = head * ARROW_WIDTH / ARROW_LENGTH;
            let neck = hw - head * 0.8;
            let shaft = segment_distance(at, Point::new(-hw, 0.), Point::new(neck, 0.)) - line / 2.;
            // Of no length yet, it is a dot.
            if head <= 0. {
                return shaft;
            }
            // The two slanted sides and the back of the head.
            let slant = (at.y.abs() * head - (hw - at.x) * half) / head.hypot(half);
            let back = (hw - head) - at.x;
            shaft.min(slant.max(back))
        }
    }
}

fn paint(pixel: &mut [u8], color: Color, covered: f32) {
    let alpha = covered * f32::from(color.a) / 255.;
    mix(
        pixel,
        [f32::from(color.r), f32::from(color.g), f32::from(color.b)],
        alpha,
    );
}

/// `pixel` brought to `color` by `alpha`.
fn mix(pixel: &mut [u8], color: [f32; 3], alpha: f32) {
    if alpha > 0. {
        for (c, over) in pixel.iter_mut().zip(color) {
            *c = round(f32::from(*c) + (over - f32::from(*c)) * alpha);
        }
    }
}

// --- Strokes -----------------------------------------------------------------------

/// Adds `stroke` of a layer placed at `place` to its layer's `sheet`.
pub(super) fn draw_stroke(sheet: &mut Canvas, space: Space, place: Transform, stroke: &Stroke) {
    if stroke.size <= 0. {
        return;
    }
    let to_canvas = space.layer_to_canvas(place);
    let points: Vec<Point> = (stroke.points.iter())
        .map(|point| to_canvas.apply(*point))
        .collect();
    let radius = stroke.size * to_canvas.scale / 2.;
    let fade = stroke.softness.clamp(0., 1.) * radius;
    // A dot is a segment going nowhere.
    let segments: Vec<(Point, Point)> = match points.as_slice() {
        [only] => vec![(*only, *only)],
        _ => (points.windows(2))
            .filter_map(|ends| Some((*ends.first()?, *ends.last()?)))
            .collect(),
    };
    let around = Rect::around(points).map(|around| around.grown(radius + 1.));
    let Some(area) = around.and_then(|around| Area::of(around, sheet)) else {
        return;
    };
    let reach = radius + 1.;
    sheet.rows().enumerate_range(area).for_each(|(y, row)| {
        let middle = y as f32 + 0.5;
        // The nearest of the segments: one going back over another does not add up.
        let mut nearest = vec![f32::INFINITY; area.width()];
        for (from, to) in &segments {
            if middle < from.y.min(to.y) - reach || middle > from.y.max(to.y) + reach {
                continue;
            }
            let start = (from.x.min(to.x) - reach).floor().max(area.x as f32) as usize;
            let end = ((from.x.max(to.x) + reach).ceil().max(0.) as usize).min(area.right);
            for x in start..end {
                if let Some(distance) = nearest.get_mut(x - area.x) {
                    let at = Point::new(x as f32 + 0.5, middle);
                    *distance = distance.min(segment_distance(at, *from, *to));
                }
            }
        }
        for (pixel, distance) in (quads_mut(row).skip(area.x)).zip(nearest) {
            let mut alpha = cover(radius - distance, fade);
            if alpha <= 0. {
                continue;
            }
            let color = stroke.color;
            let over = match stroke.erase {
                true => [0.; 4],
                false => {
                    alpha *= f32::from(color.a) / 255.;
                    [
                        f32::from(color.r) * alpha,
                        f32::from(color.g) * alpha,
                        f32::from(color.b) * alpha,
                        255. * alpha,
                    ]
                }
            };
            for (c, over) in pixel.iter_mut().zip(over) {
                *c = round(f32::from(*c) * (1. - alpha) + over);
            }
        }
    });
}

/// Lays a drawing's `sheet` over `canvas`, of the same size: its colours, or `effect`
/// where it is drawn.
pub(super) fn draw_sheet(
    canvas: &mut Canvas,
    space: Space,
    sheet: &Canvas,
    effect: Option<(Effect, f32)>,
    opacity: f32,
) {
    let stride = (canvas.width as usize * 4).max(1);
    let effect = match effect {
        Some((effect, scale)) => {
            let Some(area) = drawn_area(sheet) else {
                return;
            };
            Some(EffectImage::new(canvas, space, area, effect, scale))
        }
        None => None,
    };
    (canvas.rows().zip(sheet.pixels.par_chunks(stride))).for_each(|((y, row), over)| {
        for (x, (pixel, over)) in quads_mut(row).zip(quads(over)).enumerate() {
            let [r, g, b, a] = over;
            if *a == 0 {
                continue;
            }
            let alpha = f32::from(*a) / 255. * opacity;
            match &effect {
                Some(effect) => mix(pixel, effect.at(x, y), alpha),
                None => {
                    for (c, over) in pixel.iter_mut().zip([r, g, b]) {
                        *c = round(f32::from(*c) * (1. - alpha) + f32::from(*over) * opacity);
                    }
                }
            }
        }
    });
}

/// The pixels of a sheet that hold something.
fn drawn_area(sheet: &Canvas) -> Option<Area> {
    let stride = (sheet.width as usize * 4).max(1);
    (sheet.pixels.par_chunks(stride).enumerate())
        .filter_map(|(y, row)| {
            let mut drawn = (quads(row).enumerate())
                .filter(|(_, pixel)| pixel.last().is_some_and(|alpha| *alpha > 0))
                .map(|(x, _)| x);
            let first = drawn.next()?;
            let last = drawn.next_back().unwrap_or(first);
            Some(Area {
                x: first,
                y,
                right: last + 1,
                bottom: y + 1,
            })
        })
        .reduce_with(|a, b| Area {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        })
}

// --- Blur and mosaic ---------------------------------------------------------------

/// Part of a canvas, blurred or tiled, read back at a lower size.
struct EffectImage {
    /// The canvas's pixel at its top left, and how many of them make one of its own.
    origin: (f32, f32),
    step: f32,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    tiled: bool,
}

impl EffectImage {
    /// `area` of `canvas` with `effect`, its amount scaled by `scale`.
    fn new(canvas: &Canvas, space: Space, area: Area, effect: Effect, scale: f32) -> Self {
        let amount = (effect.amount * scale * space.scale).max(1.);
        match effect.kind {
            EffectKind::Blur => {
                // A few pixels for the blur's radius are enough, it has no detail.
                let step = (amount / 4.).floor().max(1.);
                let reach = (amount * 3.).ceil();
                let (x, y) = (area.x as f32 - reach, area.y as f32 - reach);
                let (x, y) = (x.max(0.), y.max(0.));
                let right = (area.right as f32 + reach).min(canvas.width as f32);
                let bottom = (area.bottom as f32 + reach).min(canvas.height as f32);
                let mut out = EffectImage {
                    origin: (x, y),
                    step,
                    width: ((right - x) / step).ceil().max(1.) as u32,
                    height: ((bottom - y) / step).ceil().max(1.) as u32,
                    pixels: Vec::new(),
                    tiled: false,
                };
                out.pixels = out.averages(canvas);
                let (width, height) = (out.width as usize, out.height as usize);
                for channel in 0..3 {
                    let plane: Vec<f32> = (out.pixels.par_chunks_exact(4))
                        .map(|pixel| pixel.get(channel).copied().map_or(0., f32::from))
                        .collect();
                    let plane = blur_plane(&plane, width, height, amount / step);
                    (out.pixels.par_chunks_exact_mut(4).zip(&plane)).for_each(|(pixel, value)| {
                        if let Some(c) = pixel.get_mut(channel) {
                            *c = round(*value);
                        }
                    });
                }
                out
            }
            EffectKind::Mosaic => {
                // Tiles counted from the frame's corner: they stay as the crop moves.
                let step = amount.max(2.);
                let start = |at: usize, origin: f32| {
                    let frame = origin * space.scale;
                    ((at as f32 + frame) / step).floor() * step - frame
                };
                let (x, y) = (start(area.x, space.origin.x), start(area.y, space.origin.y));
                let mut out = EffectImage {
                    origin: (x, y),
                    step,
                    width: ((area.right as f32 - x) / step).ceil().max(1.) as u32,
                    height: ((area.bottom as f32 - y) / step).ceil().max(1.) as u32,
                    pixels: Vec::new(),
                    tiled: true,
                };
                out.pixels = out.averages(canvas);
                out
            }
        }
    }

    /// The mean colour of each of its pixels' squares on the canvas.
    fn averages(&self, canvas: &Canvas) -> Vec<u8> {
        let stride = canvas.width as usize * 4;
        let span = |at: usize, origin: f32, most: u32| {
            let from = origin + at as f32 * self.step;
            let start = (from.round().max(0.) as usize).min(most as usize - 1);
            let end = ((from + self.step).round().max(0.) as usize).min(most as usize);
            (start, end.max(start + 1))
        };
        let width = self.width as usize;
        let mut pixels = vec![255u8; width * self.height as usize * 4];
        (pixels.par_chunks_mut(width * 4).enumerate()).for_each(|(row, out)| {
            let (top, bottom) = span(row, self.origin.1, canvas.height);
            for (column, out) in quads_mut(out).enumerate() {
                let (left, right) = span(column, self.origin.0, canvas.width);
                let mut sum = [0u64; 3];
                for y in top..bottom {
                    let line = canvas
                        .pixels
                        .get(y * stride + left * 4..y * stride + right * 4);
                    for pixel in quads(line.unwrap_or_default()) {
                        for (sum, c) in sum.iter_mut().zip(pixel) {
                            *sum += u64::from(*c);
                        }
                    }
                }
                let count = ((bottom - top) * (right - left)) as u64;
                for (out, sum) in out.iter_mut().zip(sum) {
                    *out = ((sum + count / 2) / count) as u8;
                }
            }
        });
        pixels
    }

    /// The colour over the canvas's pixel at `x`, `y`.
    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let px = (x as f32 + 0.5 - self.origin.0) / self.step;
        let py = (y as f32 + 0.5 - self.origin.1) / self.step;
        let [r, g, b, _] = match self.tiled {
            true => texel(&self.pixels, self.width, self.height, px as i32, py as i32),
            false => bilinear(&self.pixels, self.width, self.height, px, py),
        };
        [r, g, b]
    }
}

/// `plane` blurred (nearly a gaussian of deviation `radius`, three boxes each way), its
/// edges going on outside.
pub(super) fn blur_plane(plane: &[f32], width: usize, height: usize, radius: f32) -> Vec<f32> {
    let half = (((4. * radius * radius + 1.).sqrt() - 1.) / 2.).max(0.);
    if width == 0 || height == 0 || half < 0.01 {
        return plane.to_vec();
    }
    // One kept at a time: a big photo's are 256 MB each.
    let turned = {
        let across = box_rows(plane.to_vec(), width, half);
        transposed(&across, width, height)
    };
    let along = box_rows(turned, height, half);
    transposed(&along, height, width)
}

/// Each row averaged three times over `half` values on both sides, the last ones by
/// their part.
fn box_rows(mut plane: Vec<f32>, width: usize, half: f32) -> Vec<f32> {
    let whole = half.floor() as usize;
    let part = half - whole as f32;
    let total = 2. * half + 1.;
    plane.par_chunks_mut(width).for_each_init(
        || vec![0f32; width],
        |copy, row| {
            for _ in 0..3 {
                copy.copy_from_slice(row);
                let last = width as isize - 1;
                let get = |at: isize| {
                    let at = at.clamp(0, last) as usize;
                    copy.get(at).copied().unwrap_or(0.)
                };
                let reach = whole as isize;
                let mut sum: f64 = (-reach..=reach).map(|at| f64::from(get(at))).sum();
                for (x, value) in row.iter_mut().enumerate() {
                    let x = x as isize;
                    let ends = get(x - reach - 1) + get(x + reach + 1);
                    *value = (sum as f32 + part * ends) / total;
                    sum += f64::from(get(x + reach + 1)) - f64::from(get(x - reach));
                }
            }
        },
    );
    plane
}

fn transposed(plane: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut out = vec![0f32; plane.len()];
    out.par_chunks_mut(height)
        .enumerate()
        .for_each(|(x, column)| {
            for (y, value) in column.iter_mut().enumerate() {
                *value = plane.get(y * width + x).copied().unwrap_or(0.);
            }
        });
    out
}
