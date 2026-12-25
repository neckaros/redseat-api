//! A photo and its edits as pixels.

use std::collections::HashMap;
use std::sync::Arc;

use super::color::{Adjustment, Adjustments, Look, Lut, detail, finish};
use super::geometry::{Point, Rect, Transform};
use super::layers::{Drawing, ImageLayer, Layer, LayerKind, Picture, Stroke, Text};
use super::raster::{
    Canvas, Levels, Space, Sprite, draw_shape, draw_sheet, draw_sprite, draw_stroke, quads_mut,
};
use super::{Border, PhotoDoc, text};
use crate::app::photos::{DecodedPhoto, PixelLayout, resize};

/// What of a photo is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    /// The new photo: its crop and its border ([`PhotoDoc::picture`]).
    Picture,
    /// The whole frame, to choose the crop in.
    Frame,
}

/// A look, seen on the photo ([`Renderer::looks`]).
#[derive(Debug, Clone)]
pub struct LookPreview {
    /// `None` for the photo without one.
    pub look: Option<Look>,
    pub photo: DecodedPhoto,
}

/// Draws one photo with its edits, keeping what does not change from one draw to the
/// next: moving a layer draws neither the photo nor the layers under it again. What it
/// keeps is as big as what it draws: have one for quick small draws and another
/// ([`Self::sibling`]) for the fine ones.
pub struct Renderer {
    photo: Levels,
    /// The photo turned and scaled, then with its light and colours.
    base: Option<(Base, Canvas)>,
    graded: Option<(Graded, Canvas)>,
    /// The layers last drawn, and those under the first one that changed since.
    last: Vec<Layer>,
    under: Option<(Vec<Layer>, Canvas)>,
    /// All the strokes but the last of the drawing last drawn.
    sheet: Option<Sheet>,
    images: HashMap<(usize, u32), (Picture, Arc<Sprite>)>,
    texts: Vec<(Text, f32, Arc<Sprite>, Rect)>,
}

/// What the photo drawn depends on.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Base {
    space: Space,
    size: (u32, u32),
    placed: Transform,
    fine: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Graded {
    base: Base,
    adjustments: Adjustments,
    look: Option<(Look, f32)>,
    /// The vignette's.
    crop: Rect,
}

struct Sheet {
    layer: u64,
    space: Space,
    place: Transform,
    strokes: Vec<Arc<Stroke>>,
    canvas: Canvas,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer")
            .field("size", &self.size())
            .finish_non_exhaustive()
    }
}

impl Renderer {
    /// For `photo`, decoded with [`super::SOURCE`]. Takes some time.
    pub fn new(photo: DecodedPhoto) -> Self {
        Renderer::of(Levels::new(photo))
    }

    fn of(photo: Levels) -> Self {
        Renderer {
            photo,
            base: None,
            graded: None,
            last: Vec::new(),
            under: None,
            sheet: None,
            images: HashMap::new(),
            texts: Vec::new(),
        }
    }

    /// Another one for the same photo, which both share.
    pub fn sibling(&self) -> Renderer {
        Renderer::of(self.photo.clone())
    }

    /// The photo's size, what [`PhotoDoc::new`] takes.
    pub fn size(&self) -> (u32, u32) {
        self.photo.size()
    }

    /// `doc` drawn at its size, or smaller to hold in `max_pixels`.
    pub fn render(
        &mut self,
        doc: &PhotoDoc,
        view: View,
        max_pixels: u64,
        layout: PixelLayout,
    ) -> DecodedPhoto {
        self.draw(doc, view, max_pixels, false).into_photo(layout)
    }

    /// The new photo, at its full size.
    pub fn export(&self, doc: &PhotoDoc) -> DecodedPhoto {
        (self.sibling())
            .draw(doc, View::Picture, u64::MAX, true)
            .into_photo(PixelLayout::Rgba)
    }

    /// The adjustments that give the photo the light it lacks, over those `doc` has for
    /// the rest.
    pub fn auto(&self, doc: &PhotoDoc) -> Adjustments {
        let plain = PhotoDoc {
            border: None,
            ..doc.plain()
        };
        let canvas = self.sibling().draw(&plain, View::Picture, 250_000, false);
        let found = Adjustments::auto(&canvas);
        let mut adjustments = doc.adjustments;
        for adjustment in [
            Adjustment::Exposure,
            Adjustment::Contrast,
            Adjustment::Highlights,
            Adjustment::Shadows,
            Adjustment::Whites,
            Adjustment::Blacks,
            Adjustment::Vibrance,
        ] {
            adjustments.set(adjustment, found.get(adjustment));
        }
        adjustments
    }

    /// The photo without a look, then with each, in `max_pixels` each.
    pub fn looks(&self, doc: &PhotoDoc, max_pixels: u64, layout: PixelLayout) -> Vec<LookPreview> {
        let plain = PhotoDoc {
            adjustments: doc.adjustments,
            border: None,
            ..doc.plain()
        };
        let mut renderer = self.sibling();
        (std::iter::once(None).chain(Look::ALL.map(Some)))
            .map(|look| {
                let doc = PhotoDoc {
                    look: look.map(|look| (look, 1.)),
                    ..plain.clone()
                };
                LookPreview {
                    look,
                    photo: renderer.render(&doc, View::Picture, max_pixels, layout),
                }
            })
            .collect()
    }

    fn draw(&mut self, doc: &PhotoDoc, view: View, max_pixels: u64, fine: bool) -> Canvas {
        let (width, height) = doc.frame();
        let region = match view {
            View::Picture => doc.crop,
            View::Frame => Rect::new(0., 0., width, height),
        };
        // The border is around the picture, and counts in its pixels.
        let border = match view {
            View::Picture => doc.border_width(),
            View::Frame => 0.,
        };
        let long = |side: f32| f64::from(side + 2. * border);
        let pixels = long(region.width) * long(region.height);
        let scale = (max_pixels.max(1) as f64 / pixels.max(1.)).sqrt().min(1.) as f32;
        let side = |side: f32| (side * scale).round().max(1.) as u32;
        let base = Base {
            space: Space {
                origin: Point::new(region.x, region.y),
                scale,
            },
            size: (side(region.width), side(region.height)),
            placed: doc.placed(),
            fine,
        };
        let canvas = self.layers(doc, base);
        match doc.border {
            Some(border) if view == View::Picture => {
                framed(canvas, border, (doc.border_width() * scale).round() as u32)
            }
            _ => canvas,
        }
    }

    /// The photo, its light and colours done.
    fn graded(&mut self, doc: &PhotoDoc, base: Base) -> &Canvas {
        let vignette = doc.adjustments.get(Adjustment::Vignette) != 0.;
        let key = Graded {
            base,
            adjustments: doc.adjustments,
            look: doc.look,
            crop: if vignette { doc.crop } else { Rect::default() },
        };
        if self.graded.as_ref().is_none_or(|(of, _)| *of != key) {
            let Space { origin, scale } = base.space;
            let plain = doc.adjustments.is_neutral() && doc.look.is_none();
            let mut canvas = match self.base.take() {
                Some((of, canvas)) if of == base => canvas,
                _ => {
                    let to_photo = Transform {
                        scale: 1. / scale,
                        ..Transform::at(origin.x, origin.y)
                    }
                    .then(base.placed.inverse());
                    (self.photo).draw(base.size.0, base.size.1, to_photo, base.fine)
                }
            };
            // Kept apart only while there is something to change of it.
            if !plain && !base.fine {
                self.base = Some((base, canvas.clone()));
            }
            if let Some(lut) = Lut::new(&doc.adjustments, doc.look) {
                lut.apply(&mut canvas);
            }
            let (width, height) = doc.frame();
            let long = width.max(height);
            detail(&mut canvas, &doc.adjustments, scale, long);
            finish(
                &mut canvas,
                &doc.adjustments,
                doc.crop,
                origin,
                scale,
                doc.unit(),
            );
            self.graded = Some((key, canvas));
            // What was over it is over something else.
            self.under = None;
            self.last.clear();
        }
        // Always there: made just above when it was not.
        &self
            .graded
            .get_or_insert_with(|| (key, Canvas::new(1, 1)))
            .1
    }

    /// The photo with its layers.
    fn layers(&mut self, doc: &PhotoDoc, base: Base) -> Canvas {
        self.graded(doc, base);
        let same = (doc.layers.iter().zip(&self.last))
            .take_while(|(now, before)| now == before)
            .count();
        let kept = (self.under.take()).filter(|(under, _)| doc.layers.starts_with(under));
        let (from, mut canvas) = match &kept {
            Some((under, canvas)) => (under.len(), canvas.clone()),
            // Drawn in full, once: a copy to keep would double what a big photo takes.
            None if base.fine => match self.graded.take() {
                Some((_, canvas)) => (0, canvas),
                None => (0, Canvas::new(1, 1)),
            },
            None => (0, self.graded(doc, base).clone()),
        };
        self.under = kept;
        for (at, layer) in doc.layers.iter().enumerate().skip(from) {
            // Everything under the first layer that changed: it will change again.
            if at == same && at > from {
                let under = doc.layers.iter().take(at).cloned().collect();
                self.under = Some((under, canvas.clone()));
            }
            if !layer.hidden && layer.opacity > 0. {
                self.layer(&mut canvas, base, layer);
            }
        }
        self.last.clone_from(&doc.layers);
        self.forget(doc);
        canvas
    }

    fn layer(&mut self, canvas: &mut Canvas, base: Base, layer: &Layer) {
        let space = base.space;
        let (place, opacity) = (layer.place, layer.opacity);
        match &layer.kind {
            LayerKind::Drawing(drawing) => self.drawing(canvas, base, layer, drawing),
            LayerKind::Shape(shape) => draw_shape(canvas, space, place, shape, opacity),
            LayerKind::Text(text) => {
                let (sprite, within) = self.text(text, place.scale * space.scale);
                draw_sprite(canvas, space, place, &sprite, within, opacity);
            }
            LayerKind::Image(image) => {
                let sprite = self.image(image, place.scale * space.scale);
                let size = &image.image.0;
                let within = Rect::centered(size.width as f32, size.height as f32);
                draw_sprite(canvas, space, place, &sprite, within, opacity);
            }
        }
    }

    fn drawing(&mut self, canvas: &mut Canvas, base: Base, layer: &Layer, drawing: &Drawing) {
        let Some((last, before)) = drawing.strokes.split_last() else {
            return;
        };
        let (space, place) = (base.space, layer.place);
        let size = (canvas.width, canvas.height);
        let mut sheet = (self.sheet.take())
            .filter(|sheet| {
                (sheet.layer, sheet.space, sheet.place) == (layer.id, space, place)
                    && (sheet.canvas.width, sheet.canvas.height) == size
                    && sheet.strokes.len() <= before.len()
                    && (sheet.strokes.iter().zip(before)).all(|(a, b)| Arc::ptr_eq(a, b))
            })
            .unwrap_or_else(|| Sheet {
                layer: layer.id,
                space,
                place,
                strokes: Vec::new(),
                canvas: Canvas::new(size.0, size.1),
            });
        for stroke in before.iter().skip(sheet.strokes.len()) {
            draw_stroke(&mut sheet.canvas, space, place, stroke);
            sheet.strokes.push(Arc::clone(stroke));
        }
        let mut whole = if base.fine {
            sheet.canvas
        } else {
            let whole = sheet.canvas.clone();
            self.sheet = Some(sheet);
            whole
        };
        draw_stroke(&mut whole, space, place, last);
        let effect = drawing.effect.map(|effect| (effect, place.scale));
        draw_sheet(canvas, space, &whole, effect, layer.opacity);
    }

    /// `image` near the size it is drawn at: halved as long as it stays bigger.
    fn image(&mut self, image: &ImageLayer, scale: f32) -> Arc<Sprite> {
        let halved = (1. / scale.max(1e-3)).log2().floor().clamp(0., 8.) as u32;
        let key = (Arc::as_ptr(&image.image.0) as usize, halved);
        let (_, sprite) = self.images.entry(key).or_insert_with(|| {
            let mut sprite = Sprite::new(&image.image.0);
            for _ in 0..halved {
                let (width, height) = (sprite.width.div_ceil(2), sprite.height.div_ceil(2));
                let whole = DecodedPhoto {
                    width: sprite.width,
                    height: sprite.height,
                    layout: PixelLayout::Rgba,
                    pixels: std::mem::take(&mut sprite.pixels),
                };
                let half = resize(&whole, width, height).unwrap_or(whole);
                sprite = Sprite {
                    width: half.width,
                    height: half.height,
                    pixels: half.pixels,
                };
            }
            (image.image.clone(), Arc::new(sprite))
        });
        Arc::clone(sprite)
    }

    fn text(&mut self, text: &Text, scale: f32) -> (Arc<Sprite>, Rect) {
        let made = (self.texts.iter()).find(|(of, at, _, _)| of == text && *at == scale);
        if let Some((_, _, sprite, within)) = made {
            return (Arc::clone(sprite), *within);
        }
        let (sprite, within) = text::sprite(text, scale);
        let sprite = Arc::new(sprite);
        if self.texts.len() >= 16 {
            self.texts.remove(0);
        }
        (self.texts).push((text.clone(), scale, Arc::clone(&sprite), within));
        (sprite, within)
    }

    /// Lets go of what `doc` no longer has.
    fn forget(&mut self, doc: &PhotoDoc) {
        if (self.sheet.as_ref()).is_some_and(|sheet| doc.layer(sheet.layer).is_none()) {
            self.sheet = None;
        }
        self.images.retain(|_, (picture, _)| {
            (doc.layers.iter())
                .any(|layer| matches!(&layer.kind, LayerKind::Image(i) if i.image == *picture))
        });
    }
}

impl Canvas {
    fn into_photo(self, layout: PixelLayout) -> DecodedPhoto {
        DecodedPhoto {
            width: self.width,
            height: self.height,
            layout: PixelLayout::Rgba,
            pixels: self.pixels,
        }
        .into_layout(layout)
    }
}

/// `canvas` with `border` around it, `width` pixels wide.
fn framed(canvas: Canvas, border: Border, width: u32) -> Canvas {
    if width == 0 {
        return canvas;
    }
    let mut out = Canvas::new(canvas.width + width * 2, canvas.height + width * 2);
    let color = border.color;
    for pixel in quads_mut(&mut out.pixels) {
        pixel.copy_from_slice(&[color.r, color.g, color.b, 255]);
    }
    let (from, to) = (canvas.width as usize * 4, out.width as usize * 4);
    let left = width as usize * 4;
    let rows = out.pixels.chunks_exact_mut(to).skip(width as usize);
    for (row, inner) in rows.zip(canvas.pixels.chunks_exact(from)) {
        if let Some(part) = row.get_mut(left..left + from) {
            part.copy_from_slice(inner);
        }
    }
    out
}
