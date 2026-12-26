//! Editing a photo (feature `photo-edit`, native only): the edits as data, what they do
//! to pixels, undo, and the new file. An app draws the result and its handles, and
//! turns gestures into the calls here.
//!
//! - [`PhotoDoc`] is the edited photo: how it is turned, straightened and cropped, its
//!   [`Adjustments`] and [`Look`], its [`Layer`]s (drawings, shapes, texts, images) and
//!   its border. Nothing is lost: every edit can be changed again.
//! - [`Editor`] holds it with undo and redo.
//! - [`EditSession`] is that editor in an app's hands: its tools, sliders and colours, the
//!   layer selected, presses and drags. An app shows what it says.
//! - [`Renderer`] draws it, as small as the screen needs or in full
//!   ([`Renderer::export`]). It takes time: call it on a background thread.
//! - [`EditedPhoto`] is the new file, sent beside its original
//!   ([`EditedPhoto::add_beside`]) or saved by the app, with a few of the original's infos
//!   ([`PhotoInfos`]) and never its EXIF block, whose thumbnail would show what an edit
//!   hides.
//!
//! **The frame** is the space all edits are placed in: the photo's pixels once turned
//! and flipped, its top left at the origin. The photo is scaled up as it is
//! straightened, so it always covers its frame. Layers follow the photo when it turns,
//! flips or straightens: what hides a face stays on it.

#[cfg(target_vendor = "apple")]
mod apple;
mod color;
mod crop;
mod exif;
mod geometry;
mod history;
mod layers;
mod raster;
mod render;
mod save;
mod session;
mod style;
#[cfg(test)]
mod tests;
mod text;

pub use color::{Adjustment, AdjustmentGroup, Adjustments, Look};
pub use crop::{CropDrag, Cropper, Grip};
pub use exif::PhotoInfos;
pub use geometry::{Point, Rect, Transform};
pub use history::Editor;
pub use layers::{
    Align, Color, Drawing, Effect, EffectKind, Fill, Form, Handle, ImageLayer, Layer, LayerKind,
    Outline, Picture, SWATCHES, Shape, Stroke, Text,
};
pub use render::{LookPreview, Renderer, View};
pub use save::{EditedPhoto, QUALITY, edited_name};
pub use session::{EditSession, Held, Marks, Options, Pressed, Reach, Shot};
pub use style::{Filling, Ink, Knob, Style, Tool};
pub use text::font_families;

use crate::app::photos::{DecodeOptions, PixelLayout};

/// How to decode a photo to edit it: at its full size up to 64 MP, where a viewer takes
/// less, since what is saved is made from it.
pub const SOURCE: DecodeOptions = DecodeOptions {
    layout: PixelLayout::Rgba,
    max_side: 16_384,
    max_pixels: 64_000_000,
};

/// The furthest a photo is straightened, in degrees.
pub const MAX_STRAIGHTEN: f32 = 45.;
/// The smallest side of a crop, in pixels.
pub const LEAST_CROP: f32 = 16.;

/// Room added around the photo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    /// Its width, as a share of the crop's shorter side (0.05 is 5%), 1 at most.
    pub size: f32,
    pub color: Color,
}

/// The shapes a crop can be held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CropRatio {
    #[default]
    Free,
    /// The photo's own.
    Original,
    /// Width to height.
    Ratio(u8, u8),
}

impl CropRatio {
    pub const ALL: [CropRatio; 11] = [
        CropRatio::Free,
        CropRatio::Original,
        CropRatio::Ratio(1, 1),
        CropRatio::Ratio(4, 5),
        CropRatio::Ratio(5, 4),
        CropRatio::Ratio(3, 4),
        CropRatio::Ratio(4, 3),
        CropRatio::Ratio(2, 3),
        CropRatio::Ratio(3, 2),
        CropRatio::Ratio(16, 9),
        CropRatio::Ratio(9, 16),
    ];

    pub fn label(self) -> String {
        match self {
            CropRatio::Free => "Free".to_owned(),
            CropRatio::Original => "Original".to_owned(),
            CropRatio::Ratio(1, 1) => "Square".to_owned(),
            CropRatio::Ratio(width, height) => format!("{width}:{height}"),
        }
    }

    /// Its width over its height in a frame of `size`; `None` when free.
    pub fn aspect(self, size: (f32, f32)) -> Option<f32> {
        match self {
            CropRatio::Free => None,
            CropRatio::Original => Some(size.0 / size.1.max(1.)),
            CropRatio::Ratio(0, _) | CropRatio::Ratio(_, 0) => None,
            CropRatio::Ratio(width, height) => Some(f32::from(width) / f32::from(height)),
        }
    }
}

/// A photo with its edits.
#[derive(Debug, Clone, PartialEq)]
pub struct PhotoDoc {
    /// The photo's own size, in pixels.
    source: (u32, u32),
    mirror: bool,
    /// Quarter turns, clockwise, after the mirror.
    turns: u8,
    /// Degrees, clockwise.
    straighten: f32,
    /// In the frame, on whole pixels.
    crop: Rect,
    pub adjustments: Adjustments,
    /// With its strength, 0 to 1.
    pub look: Option<(Look, f32)>,
    /// From the lowest up.
    pub layers: Vec<Layer>,
    pub border: Option<Border>,
}

/// A line shown while a layer is held to it, across the whole picture.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Guide {
    /// At this x of the frame.
    Vertical(f32),
    /// At this y of the frame.
    Horizontal(f32),
}

impl PhotoDoc {
    /// A photo of `width × height` pixels ([`Renderer::size`]), as it is.
    pub fn new(width: u32, height: u32) -> Self {
        let source = (width.max(1), height.max(1));
        PhotoDoc {
            source,
            mirror: false,
            turns: 0,
            straighten: 0.,
            crop: Rect::new(0., 0., source.0 as f32, source.1 as f32),
            adjustments: Adjustments::default(),
            look: None,
            layers: Vec::new(),
            border: None,
        }
    }

    /// Whether nothing is changed.
    pub fn is_untouched(&self) -> bool {
        *self == PhotoDoc::new(self.source.0, self.source.1)
    }

    /// The same photo, turned and cropped the same, without the rest: what to compare
    /// the edits with.
    pub fn plain(&self) -> PhotoDoc {
        PhotoDoc {
            adjustments: Adjustments::default(),
            look: None,
            layers: Vec::new(),
            ..self.clone()
        }
    }

    // --- The frame -------------------------------------------------------------------

    /// The frame's size.
    pub fn frame(&self) -> (f32, f32) {
        let (width, height) = (self.source.0 as f32, self.source.1 as f32);
        match self.turns % 2 {
            0 => (width, height),
            _ => (height, width),
        }
    }

    /// What sizes are counted in, so that a brush looks the same on any photo: a
    /// thousandth of the photo's long side.
    pub fn unit(&self) -> f32 {
        self.source.0.max(self.source.1) as f32 / 1000.
    }

    /// From the photo's own pixels to the frame.
    fn placed(&self) -> Transform {
        let (width, height) = self.frame();
        let straighten = self.straighten.to_radians();
        // Just as large as it takes for its corners to stay out of the frame.
        let (sin, cos) = straighten.abs().sin_cos();
        let scale = cos + sin * (width / height).max(height / width);
        Transform::at(-(self.source.0 as f32) / 2., -(self.source.1 as f32) / 2.).then(Transform {
            mirror: self.mirror,
            scale,
            angle: f32::from(self.turns) * std::f32::consts::FRAC_PI_2 + straighten,
            x: width / 2.,
            y: height / 2.,
        })
    }

    /// Changes how the photo is placed with `change`, its layers following it.
    fn place(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.placed();
        change(self);
        let moved = before.inverse().then(self.placed());
        for layer in &mut self.layers {
            layer.follow(moved);
        }
    }

    /// The crop where `to` brings its corners.
    fn move_crop(&mut self, to: Transform) {
        if let Some(crop) = Rect::around(self.crop.corners().map(|p| to.apply(p))) {
            self.set_crop(crop);
        }
    }

    /// A quarter turn clockwise, or the other way.
    pub fn turn(&mut self, clockwise: bool) {
        let (width, height) = self.frame();
        self.place(|doc| doc.turns = (doc.turns + if clockwise { 1 } else { 3 }) % 4);
        let quarter = std::f32::consts::FRAC_PI_2;
        self.move_crop(match clockwise {
            true => Transform {
                angle: quarter,
                ..Transform::at(height, 0.)
            },
            false => Transform {
                angle: -quarter,
                ..Transform::at(0., width)
            },
        });
    }

    /// Mirrored left to right, as it is seen.
    pub fn flip_horizontally(&mut self) {
        let (width, _) = self.frame();
        self.place(|doc| {
            doc.mirror = !doc.mirror;
            doc.turns = (4 - doc.turns) % 4;
            doc.straighten = -doc.straighten;
        });
        self.move_crop(Transform {
            mirror: true,
            ..Transform::at(width, 0.)
        });
    }

    /// Mirrored top to bottom, as it is seen.
    pub fn flip_vertically(&mut self) {
        let (_, height) = self.frame();
        self.place(|doc| {
            doc.mirror = !doc.mirror;
            doc.turns = (6 - doc.turns) % 4;
            doc.straighten = -doc.straighten;
        });
        self.move_crop(Transform {
            mirror: true,
            angle: std::f32::consts::PI,
            ..Transform::at(0., height)
        });
    }

    /// In degrees, clockwise.
    pub fn straighten(&self) -> f32 {
        self.straighten
    }

    pub fn set_straighten(&mut self, degrees: f32) {
        // The layers follow each change: one that is no number would lose them for good.
        if !degrees.is_finite() {
            return;
        }
        let degrees = degrees.clamp(-MAX_STRAIGHTEN, MAX_STRAIGHTEN);
        self.place(|doc| doc.straighten = degrees);
    }

    /// What is kept of the frame.
    pub fn crop(&self) -> Rect {
        self.crop
    }

    /// Set on whole pixels, inside the frame.
    pub fn set_crop(&mut self, crop: Rect) {
        if !crop.is_finite() {
            return;
        }
        let (width, height) = self.frame();
        let crop = crop.within(width, height, LEAST_CROP);
        let (x, y) = (crop.x.round(), crop.y.round());
        self.crop = Rect::new(
            x,
            y,
            (crop.width.round()).min(width - x),
            (crop.height.round()).min(height - y),
        );
    }

    pub fn is_cropped(&self) -> bool {
        let (width, height) = self.frame();
        self.crop != Rect::new(0., 0., width, height)
    }

    /// Neither turned, flipped, straightened nor cropped any more.
    pub fn reset_frame(&mut self) {
        self.place(|doc| {
            doc.mirror = false;
            doc.turns = 0;
            doc.straighten = 0.;
        });
        let (width, height) = self.frame();
        self.crop = Rect::new(0., 0., width, height);
    }

    /// The whole picture in the frame: the crop and its border around it.
    pub fn picture(&self) -> Rect {
        self.crop.grown(self.border_width())
    }

    /// The border's width in the frame's pixels.
    fn border_width(&self) -> f32 {
        let border = self.border.filter(|border| !border.size.is_nan());
        let size = border.map_or(0., |border| border.size.clamp(0., 1.));
        (size * self.crop.width.min(self.crop.height)).round()
    }

    /// The new photo's size in pixels.
    pub fn size(&self) -> (u32, u32) {
        let picture = self.picture();
        (picture.width as u32, picture.height as u32)
    }

    // --- Layers ----------------------------------------------------------------------

    /// An id none of the layers has. Not counted apart: a layer added then removed
    /// leaves nothing of it, or it would be one more thing to undo.
    fn free_id(&self) -> u64 {
        (self.layers.iter()).fold(0, |most, layer| most.max(layer.id)) + 1
    }

    /// Adds `layer` above the others and gives its id.
    pub fn add(&mut self, mut layer: Layer) -> u64 {
        let id = self.free_id();
        layer.id = id;
        self.layers.push(layer);
        id
    }

    pub fn layer(&self, id: u64) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }

    pub fn layer_mut(&mut self, id: u64) -> Option<&mut Layer> {
        self.layers.iter_mut().find(|layer| layer.id == id)
    }

    pub fn remove(&mut self, id: u64) {
        self.layers.retain(|layer| layer.id != id);
    }

    /// A copy of a layer just above it, a little lower to the right, and its id.
    pub fn duplicate(&mut self, id: u64) -> Option<u64> {
        let at = self.layers.iter().position(|layer| layer.id == id)?;
        let step = self.unit() * 20.;
        let mut copy = self.layers.get(at)?.clone().moved(step, step);
        let id = self.free_id();
        copy.id = id;
        self.layers.insert(at + 1, copy);
        Some(id)
    }

    /// Moves a layer above the next one, or under the previous one.
    pub fn raise(&mut self, id: u64, up: bool) {
        if let Some(at) = self.layers.iter().position(|layer| layer.id == id) {
            let to = if up { at + 1 } else { at.wrapping_sub(1) };
            if to < self.layers.len() {
                self.layers.swap(at, to);
            }
        }
    }

    /// The highest layer seen at `point` of the frame, or within `tolerance` of it.
    pub fn layer_at(&self, point: Point, tolerance: f32) -> Option<u64> {
        (self.layers.iter().rev())
            .find(|layer| !layer.hidden && layer.is_at(point, tolerance))
            .map(|layer| layer.id)
    }

    /// `layer` being moved, held to the middle and the sides of the crop and to the
    /// middles of the other layers when it comes within `reach` of them, with the
    /// lines it is held to.
    pub fn snapped(&self, layer: Layer, reach: f32) -> (Layer, Vec<Guide>) {
        let Some(around) = layer.corners().and_then(Rect::around) else {
            return (layer, Vec::new());
        };
        let crop = self.crop;
        let middles: Vec<Point> = (self.layers.iter())
            .filter(|other| other.id != layer.id && !other.hidden)
            .filter_map(Layer::center)
            .collect();
        let (center, middle) = (around.center(), crop.center());
        let (dx, x) = nearest(
            [(around.x, crop.x), (around.right(), crop.right())]
                .into_iter()
                .chain([(center.x, middle.x)])
                .chain(middles.iter().map(|other| (center.x, other.x))),
            reach,
        );
        let (dy, y) = nearest(
            [(around.y, crop.y), (around.bottom(), crop.bottom())]
                .into_iter()
                .chain([(center.y, middle.y)])
                .chain(middles.iter().map(|other| (center.y, other.y))),
            reach,
        );
        let guides = (x.map(Guide::Vertical).into_iter())
            .chain(y.map(Guide::Horizontal))
            .collect();
        (layer.moved(dx, dy), guides)
    }
}

/// How far to move for the closest of `(from, to)` pairs within `reach`, and its `to`.
fn nearest(pairs: impl Iterator<Item = (f32, f32)>, reach: f32) -> (f32, Option<f32>) {
    pairs
        .map(|(from, to)| (to - from, to))
        .filter(|(by, _)| by.abs() <= reach)
        .min_by(|(a, _), (b, _)| a.abs().total_cmp(&b.abs()))
        .map_or((0., None), |(by, to)| (by, Some(to)))
}
