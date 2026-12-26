//! What is laid over a photo: drawings, shapes, texts and images, each on its layer,
//! with the math a UI needs to pick, move, resize and turn them.

use std::sync::Arc;

use super::geometry::{Point, Rect, Transform, normalized};
use super::text;
use crate::app::photos::DecodedPhoto;

/// A colour, 8-bit sRGB, alpha not premultiplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    pub const BLACK: Color = Color::rgb(0, 0, 0);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color { r, g, b, a: 255 }
    }
}

/// The colours offered first, for a brush, a shape or a text.
pub const SWATCHES: [Color; 10] = [
    Color::rgb(0xEF, 0x44, 0x44),
    Color::rgb(0xF9, 0x73, 0x16),
    Color::rgb(0xFA, 0xCC, 0x15),
    Color::rgb(0x22, 0xC5, 0x5E),
    Color::rgb(0x06, 0xB6, 0xD4),
    Color::rgb(0x3B, 0x82, 0xF6),
    Color::rgb(0xA8, 0x55, 0xF7),
    Color::rgb(0xEC, 0x48, 0x99),
    Color::WHITE,
    Color::BLACK,
];

/// Hides what is under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum EffectKind {
    Blur,
    Mosaic,
}

impl EffectKind {
    pub const ALL: [EffectKind; 2] = [EffectKind::Blur, EffectKind::Mosaic];

    pub fn label(self) -> &'static str {
        match self {
            EffectKind::Blur => "Blur",
            EffectKind::Mosaic => "Mosaic",
        }
    }

    /// What its amount is.
    pub fn amount_label(self) -> &'static str {
        match self {
            EffectKind::Blur => "Blur Amount",
            EffectKind::Mosaic => "Tile Size",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Effect {
    pub kind: EffectKind,
    /// The blur's radius or the mosaic's tile, in the frame's pixels.
    pub amount: f32,
}

/// One stroke of the brush or the eraser, its points in its layer's space.
#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    /// Takes away from the layer instead of adding to it.
    pub erase: bool,
    pub color: Color,
    /// The brush's diameter.
    pub size: f32,
    /// How much its edge fades, 0 (hard) to 1.
    pub softness: f32,
    pub points: Vec<Point>,
}

/// Strokes, in the order they were made.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Drawing {
    /// The strokes blur or tile what is under them, instead of their colour.
    pub effect: Option<Effect>,
    pub strokes: Vec<Arc<Stroke>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Form {
    Rectangle,
    Ellipse,
    Line,
    Arrow,
}

impl Form {
    pub const ALL: [Form; 4] = [Form::Rectangle, Form::Ellipse, Form::Line, Form::Arrow];

    pub fn label(self) -> &'static str {
        match self {
            Form::Rectangle => "Rectangle",
            Form::Ellipse => "Ellipse",
            Form::Line => "Line",
            Form::Arrow => "Arrow",
        }
    }

    /// A line or an arrow: it goes from one end to the other, with nothing to fill.
    pub fn is_line(self) -> bool {
        matches!(self, Form::Line | Form::Arrow)
    }
}

/// A shape's border; a line's own stroke.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outline {
    pub color: Color,
    pub size: f32,
    /// How much its edge fades, 0 (hard) to 1.
    pub softness: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fill {
    Color(Color),
    Effect(Effect),
}

/// A shape around its layer's origin. A line goes along x, `width` long.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    pub form: Form,
    pub width: f32,
    pub height: f32,
    pub outline: Option<Outline>,
    pub fill: Option<Fill>,
    /// How round a rectangle's corners are, 0 to 1 (a half circle on its shorter side).
    pub roundness: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

/// A text around its layer's origin.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub text: String,
    /// A font family of the system. Its sans serif when `None`, or when that family is
    /// not there.
    pub font: Option<String>,
    /// The letters' height.
    pub size: f32,
    pub color: Color,
    pub bold: bool,
    pub italic: bool,
    pub align: Align,
    /// A box behind it.
    pub background: Option<Color>,
    pub shadow: bool,
    /// The box it takes, set by [`Text::measured`].
    pub(super) box_size: (f32, f32),
}

impl Text {
    pub fn new(text: impl Into<String>, size: f32) -> Self {
        Text {
            text: text.into(),
            font: None,
            size,
            color: Color::WHITE,
            bold: true,
            italic: false,
            align: Align::Center,
            background: None,
            shadow: true,
            box_size: (0., 0.),
        }
        .measured()
    }

    /// Measured again after a change: its layer's box follows its letters.
    pub fn measured(mut self) -> Self {
        self.box_size = text::measure(&self);
        self
    }
}

/// An image given by the app, compared by identity: two decoded copies differ.
#[derive(Debug, Clone)]
pub struct Picture(pub Arc<DecodedPhoto>);

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// An image around its layer's origin, at its own size: a watermark, a sticker,
/// another photo.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageLayer {
    pub name: String,
    pub image: Picture,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayerKind {
    Drawing(Drawing),
    Shape(Shape),
    Text(Text),
    Image(ImageLayer),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// Its identity in the document, given by [`super::PhotoDoc::add`].
    pub id: u64,
    pub hidden: bool,
    /// 0 to 1.
    pub opacity: f32,
    /// From its own space to the frame.
    pub place: Transform,
    pub kind: LayerKind,
}

/// What a UI drags to resize or turn a layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    /// Above the box: turns it.
    Turn,
    /// The ends of a line.
    Start,
    End,
}

impl Handle {
    const CORNERS: [Handle; 4] = [
        Handle::TopLeft,
        Handle::TopRight,
        Handle::BottomRight,
        Handle::BottomLeft,
    ];
    const EDGES: [Handle; 4] = [Handle::Top, Handle::Right, Handle::Bottom, Handle::Left];

    /// Where it is on a box from -1 to 1.
    fn unit(self) -> (f32, f32) {
        match self {
            Handle::TopLeft => (-1., -1.),
            Handle::Top | Handle::Turn => (0., -1.),
            Handle::TopRight => (1., -1.),
            Handle::Right | Handle::End => (1., 0.),
            Handle::BottomRight => (1., 1.),
            Handle::Bottom => (0., 1.),
            Handle::BottomLeft => (-1., 1.),
            Handle::Left | Handle::Start => (-1., 0.),
        }
    }
}

/// The smallest side a layer is resized to, in the frame's pixels.
const LEAST: f32 = 4.;

impl Layer {
    /// A layer of `kind` at `place`, seen in full.
    pub fn new(kind: LayerKind, place: Transform) -> Self {
        Layer {
            id: 0,
            hidden: false,
            opacity: 1.,
            place,
            kind,
        }
    }

    /// What a list of layers calls it: "Drawing", "Rectangle · Blur", "Arrow", a text's
    /// first line, an image's name.
    pub fn label(&self) -> String {
        match &self.kind {
            LayerKind::Drawing(drawing) => match drawing.effect {
                Some(effect) => format!("Drawing · {}", effect.kind.label()),
                None => "Drawing".to_owned(),
            },
            LayerKind::Shape(shape) => match shape.fill {
                Some(Fill::Effect(effect)) if !shape.form.is_line() => {
                    format!("{} · {}", shape.form.label(), effect.kind.label())
                }
                _ => shape.form.label().to_owned(),
            },
            LayerKind::Text(text) => {
                let line = text.text.lines().map(str::trim).find(|l| !l.is_empty());
                line.unwrap_or("Text").to_owned()
            }
            LayerKind::Image(image) => image.name.clone(),
        }
    }

    /// Its box in its own space; `None` for a drawing without a stroke.
    pub fn bounds(&self) -> Option<Rect> {
        match &self.kind {
            LayerKind::Drawing(drawing) => Rect::around(
                (drawing.strokes.iter())
                    .filter(|stroke| !stroke.erase)
                    .filter_map(|stroke| {
                        let around = Rect::around(stroke.points.iter().copied())?;
                        Some(around.grown(stroke.size / 2.))
                    })
                    .flat_map(Rect::corners),
            ),
            LayerKind::Shape(shape) => Some(Rect::centered(shape.width, shape.height)),
            LayerKind::Text(text) => Some(Rect::centered(text.box_size.0, text.box_size.1)),
            LayerKind::Image(layer) => {
                let image = &layer.image.0;
                Some(Rect::centered(image.width as f32, image.height as f32))
            }
        }
    }

    /// Its box's corners in the frame, from its top left clockwise.
    pub fn corners(&self) -> Option<[Point; 4]> {
        Some(self.bounds()?.corners().map(|p| self.place.apply(p)))
    }

    /// The middle of its box, in the frame.
    pub fn center(&self) -> Option<Point> {
        Some(self.place.apply(self.bounds()?.center()))
    }

    /// The handles it is resized and turned with, the ones on top last.
    pub fn handles(&self) -> Vec<Handle> {
        match &self.kind {
            LayerKind::Shape(shape) if shape.form.is_line() => vec![Handle::Start, Handle::End],
            LayerKind::Shape(_) => (Handle::EDGES.into_iter())
                .chain(Handle::CORNERS)
                .chain([Handle::Turn])
                .collect(),
            _ => Handle::CORNERS.into_iter().chain([Handle::Turn]).collect(),
        }
    }

    /// Where `handle` is in the frame, the turning one `reach` away from the box.
    pub fn handle_at(&self, handle: Handle, reach: f32) -> Option<Point> {
        let bounds = self.bounds()?;
        let (x, y) = handle.unit();
        let center = bounds.center();
        let reach = match handle {
            Handle::Turn => reach / self.place.scale,
            _ => 0.,
        };
        Some(self.place.apply(Point::new(
            center.x + x * bounds.width / 2.,
            center.y + y * (bounds.height / 2. + reach),
        )))
    }

    /// Whether `point` of the frame is on it, or within `tolerance` of it: a drawing
    /// by its strokes, a line by its length, the others by their box.
    pub fn is_at(&self, point: Point, tolerance: f32) -> bool {
        let point = self.place.inverse().apply(point);
        let tolerance = tolerance / self.place.scale;
        match &self.kind {
            LayerKind::Drawing(drawing) => {
                let mut on = false;
                for stroke in &drawing.strokes {
                    // What the eraser took away is not there to pick.
                    let more = if stroke.erase { 0. } else { tolerance };
                    if near_path(&stroke.points, point, stroke.size / 2. + more) {
                        on = !stroke.erase;
                    }
                }
                on
            }
            LayerKind::Shape(shape) if shape.form.is_line() => {
                let size = shape.outline.map_or(0., |outline| outline.size);
                let half = shape.width / 2.;
                let ends = [Point::new(-half, 0.), Point::new(half, 0.)];
                near_path(&ends, point, size / 2. + tolerance)
            }
            _ => (self.bounds()).is_some_and(|bounds| bounds.grown(tolerance).contains(point)),
        }
    }

    /// Moved by `dx`, `dy` in the frame.
    pub fn moved(mut self, dx: f32, dy: f32) -> Layer {
        self.place.x += dx;
        self.place.y += dy;
        self
    }

    /// Turned by `angle` (radians) and scaled by `factor`, its middle staying.
    pub fn turned(mut self, angle: f32, factor: f32) -> Layer {
        let Some(bounds) = self.bounds() else {
            return self;
        };
        let before = self.place.apply(bounds.center());
        self.place.angle = normalized(self.place.angle + angle);
        self.place.scale *= factor;
        let after = self.place.apply(bounds.center());
        self.moved(before.x - after.x, before.y - after.y)
    }

    /// As `handle`, dragged to `to` in the frame, leaves it: call it on the layer as it
    /// was when the drag started. A corner or an edge resizes it, the opposite one
    /// staying: a shape each side on its own unless `constrained` (its ratio kept),
    /// anything else as a whole. The turning handle turns it around its middle, a
    /// line's end moves; `constrained`, both go by 15°.
    pub fn dragged(mut self, handle: Handle, to: Point, constrained: bool) -> Layer {
        let Some(bounds) = self.bounds() else {
            return self;
        };
        match handle {
            Handle::Turn => {
                let center = self.place.apply(bounds.center());
                let up = (to.y - center.y).atan2(to.x - center.x) + std::f32::consts::FRAC_PI_2;
                let up = if constrained { by_15(up) } else { magnetic(up) };
                let turn = up - self.place.angle;
                self.turned(turn, 1.)
            }
            Handle::Start | Handle::End => {
                let half = bounds.width / 2.;
                let other = if handle == Handle::Start { half } else { -half };
                let fixed = self.place.apply(Point::new(other, 0.));
                // The line drawn from the end that stays, then seen from its start.
                let (mut place, length) = line_between(fixed, to, constrained);
                if handle == Handle::Start {
                    place.angle = normalized(place.angle + std::f32::consts::PI);
                }
                if let LayerKind::Shape(shape) = &mut self.kind {
                    shape.width = length / self.place.scale;
                }
                self.place = Transform {
                    scale: self.place.scale,
                    ..place
                };
                self
            }
            _ => self.resized(bounds, handle.unit(), to, constrained),
        }
    }

    fn resized(mut self, bounds: Rect, (x, y): (f32, f32), to: Point, constrained: bool) -> Layer {
        // The side or corner that stays, and how far from it the pointer is, in the
        // layer's space.
        let center = bounds.center();
        let fixed = Point::new(
            center.x - x * bounds.width / 2.,
            center.y - y * bounds.height / 2.,
        );
        let anchor = self.place.apply(fixed);
        let at = self.place.inverse().apply(to);
        let (dx, dy) = ((at.x - fixed.x) * x, (at.y - fixed.y) * y);
        let least = LEAST / self.place.scale;
        let shortest = bounds.width.min(bounds.height).max(least);
        let fixed = if let LayerKind::Shape(shape) = &mut self.kind {
            let (width, height) = (bounds.width.max(least), bounds.height.max(least));
            (shape.width, shape.height) = if x != 0. && y != 0. && constrained {
                let factor = (dx / width).max(dy / height).max(least / shortest);
                (width * factor, height * factor)
            } else {
                (
                    if x == 0. { width } else { dx.max(least) },
                    if y == 0. { height } else { dy.max(least) },
                )
            };
            Point::new(-x * shape.width / 2., -y * shape.height / 2.)
        } else {
            // The pointer's way along the box's diagonal.
            let diagonal = bounds.width.powi(2) + bounds.height.powi(2);
            let factor = (dx * bounds.width + dy * bounds.height) / diagonal.max(1e-6);
            self.place.scale *= factor.max(least / shortest);
            fixed
        };
        // Its middle moved: the side that stays goes back where it was.
        let now = self.place.apply(fixed);
        self.moved(anchor.x - now.x, anchor.y - now.y)
    }

    /// Follows the photo as the frame changes by `change`: whole for a drawing or a
    /// shape, which stay on what they mark; only its middle for a text or an image,
    /// never seen in the mirror nor turned over.
    pub(super) fn follow(&mut self, change: Transform) {
        if matches!(self.kind, LayerKind::Text(_) | LayerKind::Image(_)) {
            let place = change.apply(Point::new(self.place.x, self.place.y));
            self.place.x = place.x;
            self.place.y = place.y;
        } else {
            self.place = self.place.then(change);
        }
    }
}

impl Shape {
    /// The shape a drag from `from` to `to` makes, with its place in the frame: its box
    /// between both, or around `from` when `centered`; a square or a circle when
    /// `constrained`. A line goes from one to the other, by 15° when `constrained`.
    /// The rest of `self` is kept.
    pub fn between(
        mut self,
        from: Point,
        to: Point,
        constrained: bool,
        centered: bool,
    ) -> (Shape, Transform) {
        if self.form.is_line() {
            let (place, length) = line_between(from, to, constrained);
            self.width = length;
            self.height = 0.;
            return (self, place);
        }
        let (mut dx, mut dy) = (to.x - from.x, to.y - from.y);
        if constrained {
            let side = dx.abs().max(dy.abs());
            dx = side.copysign(dx);
            dy = side.copysign(dy);
        }
        let (factor, center) = match centered {
            true => (2., from),
            false => (1., Point::new(from.x + dx / 2., from.y + dy / 2.)),
        };
        self.width = dx.abs() * factor;
        self.height = dy.abs() * factor;
        (self, Transform::at(center.x, center.y))
    }
}

/// The place and the length of a line from `from` to `to`, by 15° when `constrained`.
fn line_between(from: Point, mut to: Point, constrained: bool) -> (Transform, f32) {
    let length = from.distance(to);
    let mut angle = (to.y - from.y).atan2(to.x - from.x);
    if constrained {
        angle = by_15(angle);
        let (sin, cos) = angle.sin_cos();
        to = Point::new(from.x + cos * length, from.y + sin * length);
    }
    let middle = from.middle(to);
    let place = Transform {
        angle,
        ..Transform::at(middle.x, middle.y)
    };
    (place, length)
}

fn by_15(angle: f32) -> f32 {
    let step = 15f32.to_radians();
    (angle / step).round() * step
}

/// An angle within 2.5° of a quarter turn becomes that quarter turn.
fn magnetic(angle: f32) -> f32 {
    let step = std::f32::consts::FRAC_PI_2;
    let nearest = (angle / step).round() * step;
    if (angle - nearest).abs() < 2.5f32.to_radians() {
        nearest
    } else {
        angle
    }
}

/// Whether `point` is within `reach` of the line through `points`.
fn near_path(points: &[Point], point: Point, reach: f32) -> bool {
    match points {
        [] => false,
        [only] => only.distance(point) <= reach,
        _ => points.windows(2).any(|ends| match ends {
            [from, to] => segment_distance(point, *from, *to) <= reach,
            _ => false,
        }),
    }
}

/// How far `point` is from the segment `from`–`to`.
pub(super) fn segment_distance(point: Point, from: Point, to: Point) -> f32 {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let length = dx * dx + dy * dy;
    let along = if length > 0. {
        (((point.x - from.x) * dx + (point.y - from.y) * dy) / length).clamp(0., 1.)
    } else {
        0.
    };
    point.distance(Point::new(from.x + dx * along, from.y + dy * along))
}
