//! What the next stroke, shape or text looks like, the sliders ([`Knob`]) and the colours
//! ([`Ink`]) that change it, or the layer selected.

use std::sync::Arc;

use super::session::EditSession;
use super::{
    Adjustment, AdjustmentGroup, Border, Color, CropRatio, Effect, EffectKind, Fill, Form, Layer,
    LayerKind, Outline, SWATCHES, Shape, Text,
};

/// What the pointer does on the photo, with the options it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Tool {
    Select,
    Crop,
    Adjust,
    Looks,
    Brush,
    Eraser,
    Shape,
    Text,
    Image,
}

impl Tool {
    pub const ALL: [Tool; 9] = [
        Tool::Select,
        Tool::Crop,
        Tool::Adjust,
        Tool::Looks,
        Tool::Brush,
        Tool::Eraser,
        Tool::Shape,
        Tool::Text,
        Tool::Image,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Crop => "Crop",
            Tool::Adjust => "Adjust",
            Tool::Looks => "Looks",
            Tool::Brush => "Brush",
            Tool::Eraser => "Eraser",
            Tool::Shape => "Shapes",
            Tool::Text => "Text",
            Tool::Image => "Images",
        }
    }

    /// Whether `layer` is of the kind this tool makes.
    pub(super) fn makes(self, layer: &Layer) -> bool {
        matches!(
            (self, &layer.kind),
            (Tool::Shape, LayerKind::Shape(_))
                | (Tool::Text, LayerKind::Text(_))
                | (Tool::Image, LayerKind::Image(_))
                | (Tool::Brush | Tool::Eraser, LayerKind::Drawing(_))
        )
    }
}

/// How the next strokes, shapes and texts are made: as the last one was left. Sizes are
/// in the photo's pixels.
#[derive(Debug, Clone)]
pub struct Style {
    /// The brush hides what is under it instead of painting.
    pub brush_effect: Option<EffectKind>,
    pub brush_amount: f32,
    pub brush_color: Color,
    pub brush_size: f32,
    pub brush_softness: f32,
    pub eraser_size: f32,
    pub eraser_softness: f32,
    pub shape: Shape,
    /// The outline and the fills a shape gets back when they are turned on again.
    pub outline: Outline,
    pub fill_color: Color,
    pub fill_amount: f32,
    pub text: Text,
    pub background: Color,
    pub border: Border,
    pub ratio: CropRatio,
}

impl Style {
    /// For a photo whose sizes are counted in `unit`s
    /// ([`super::PhotoDoc::unit`]).
    pub fn new(unit: f32) -> Self {
        let red = SWATCHES[0];
        let outline = Outline {
            color: red,
            size: 6. * unit,
            softness: 0.,
        };
        Style {
            brush_effect: None,
            brush_amount: 14. * unit,
            brush_color: red,
            brush_size: 12. * unit,
            brush_softness: 0.2,
            eraser_size: 30. * unit,
            eraser_softness: 0.2,
            shape: Shape {
                form: Form::Rectangle,
                width: 0.,
                height: 0.,
                outline: Some(outline),
                fill: None,
                roundness: 0.,
            },
            outline,
            fill_color: red,
            fill_amount: 14. * unit,
            text: Text::new("", 60. * unit),
            background: Color::BLACK,
            border: Border {
                size: 0.05,
                color: Color::WHITE,
            },
            ratio: CropRatio::Free,
        }
    }
}

/// How a shape is filled, as the options offer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Filling {
    None,
    Color,
    Effect(EffectKind),
}

impl Filling {
    pub const ALL: [Filling; 4] = [
        Filling::None,
        Filling::Color,
        Filling::Effect(EffectKind::Blur),
        Filling::Effect(EffectKind::Mosaic),
    ];

    pub fn of(fill: Option<Fill>) -> Self {
        match fill {
            None => Filling::None,
            Some(Fill::Color(_)) => Filling::Color,
            Some(Fill::Effect(effect)) => Filling::Effect(effect.kind),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Filling::None => "None",
            Filling::Color => "Color",
            Filling::Effect(kind) => kind.label(),
        }
    }

    pub fn fill(self, style: &Style) -> Option<Fill> {
        match self {
            Filling::None => None,
            Filling::Color => Some(Fill::Color(style.fill_color)),
            Filling::Effect(kind) => Some(Fill::Effect(Effect {
                kind,
                amount: style.fill_amount,
            })),
        }
    }
}

/// A slider of the options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Knob {
    Adjust(Adjustment),
    Straighten,
    LookStrength,
    BorderSize,
    BrushSize,
    BrushSoftness,
    BrushAmount,
    EraserSize,
    EraserSoftness,
    OutlineSize,
    OutlineSoftness,
    Roundness,
    FillAmount,
    TextSize,
    /// An image's width, of the picture's.
    ImageSize,
    Opacity,
}

impl Knob {
    pub fn all() -> impl Iterator<Item = Knob> {
        (AdjustmentGroup::ALL.into_iter())
            .flat_map(|group| group.adjustments().iter().copied().map(Knob::Adjust))
            .chain([
                Knob::Straighten,
                Knob::LookStrength,
                Knob::BorderSize,
                Knob::BrushSize,
                Knob::BrushSoftness,
                Knob::BrushAmount,
                Knob::EraserSize,
                Knob::EraserSoftness,
                Knob::OutlineSize,
                Knob::OutlineSoftness,
                Knob::Roundness,
                Knob::FillAmount,
                Knob::TextSize,
                Knob::ImageSize,
                Knob::Opacity,
            ])
    }

    /// Its name: also its gesture's, undone as one.
    pub fn label(self) -> &'static str {
        match self {
            Knob::Adjust(adjustment) => adjustment.label(),
            Knob::Straighten => "Straighten",
            Knob::LookStrength => "Strength",
            Knob::BorderSize => "Border Size",
            Knob::BrushSize => "Brush Size",
            Knob::BrushSoftness => "Brush Softness",
            Knob::BrushAmount | Knob::FillAmount => "Amount",
            Knob::EraserSize => "Eraser Size",
            Knob::EraserSoftness => "Eraser Softness",
            Knob::OutlineSize => "Thickness",
            Knob::OutlineSoftness => "Softness",
            Knob::Roundness => "Round Corners",
            Knob::TextSize => "Text Size",
            Knob::ImageSize => "Image Size",
            Knob::Opacity => "Opacity",
        }
    }

    /// Its least and most values, and its step.
    pub fn range(self) -> (f32, f32, f32) {
        match self {
            Knob::Adjust(adjustment) => (adjustment.least(), 100., 1.),
            Knob::Straighten => (-45., 45., 0.1),
            Knob::BorderSize => (0., 25., 0.5),
            Knob::BrushSize | Knob::EraserSize => (1., 200., 1.),
            Knob::OutlineSize => (1., 100., 1.),
            Knob::BrushAmount | Knob::FillAmount => (2., 64., 1.),
            Knob::TextSize => (10., 400., 1.),
            Knob::ImageSize => (2., 200., 1.),
            _ => (0., 100., 1.),
        }
    }

    /// Where it goes back to when it is reset, when it has such a place.
    pub fn rest(self) -> Option<f32> {
        match self {
            Knob::Adjust(_) | Knob::Straighten | Knob::Roundness | Knob::OutlineSoftness => {
                Some(0.)
            }
            Knob::LookStrength | Knob::Opacity => Some(100.),
            _ => None,
        }
    }

    /// `value` as it is read beside the slider.
    pub fn text(self, value: f32) -> String {
        match self {
            Knob::Adjust(adjustment) if adjustment.least() < 0. && value > 0. => {
                format!("+{value:.0}")
            }
            Knob::Adjust(_) => format!("{:.0}", value + 0.),
            Knob::Straighten => format!("{value:.1}°"),
            Knob::BorderSize => format!("{value:.1}%"),
            Knob::BrushSize
            | Knob::EraserSize
            | Knob::OutlineSize
            | Knob::BrushAmount
            | Knob::FillAmount
            | Knob::TextSize => format!("{value:.0}"),
            _ => format!("{value:.0}%"),
        }
    }
}

/// A colour of the options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Ink {
    Brush,
    Outline,
    Fill,
    Text,
    Background,
    Border,
}

impl Ink {
    pub const ALL: [Ink; 6] = [
        Ink::Brush,
        Ink::Outline,
        Ink::Fill,
        Ink::Text,
        Ink::Background,
        Ink::Border,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Ink::Brush => "Brush Color",
            Ink::Outline => "Outline Color",
            Ink::Fill => "Fill Color",
            Ink::Text => "Text Color",
            Ink::Background => "Background Color",
            Ink::Border => "Border Color",
        }
    }
}

impl EditSession {
    /// The shape the options show: the one selected, else the next one's look.
    pub fn shape(&self) -> Shape {
        match self.selected_layer().map(|layer| &layer.kind) {
            Some(LayerKind::Shape(shape)) => *shape,
            _ => self.style.shape,
        }
    }

    /// The text the options show: the one selected, else the next one's look.
    pub fn text(&self) -> &Text {
        match self.selected_layer().map(|layer| &layer.kind) {
            Some(LayerKind::Text(text)) => text,
            _ => &self.style.text,
        }
    }

    /// The effect of the drawing selected with the pointer, else the brush's.
    pub fn brush_effect(&self) -> Option<Effect> {
        match self.selected_drawing() {
            Some(drawing) => drawing.effect,
            None => self.style.brush_effect.map(|kind| Effect {
                kind,
                amount: self.style.brush_amount,
            }),
        }
    }

    /// Changes the shape selected, and how the next one is made. `gesture`: a slider
    /// being dragged.
    pub fn change_shape(&mut self, gesture: Option<&str>, change: impl Fn(&mut Shape)) {
        change(&mut self.style.shape);
        self.change_layer(gesture, |kind| {
            if let LayerKind::Shape(shape) = kind {
                change(shape);
            }
        });
        // As the one selected: the next one is like it, whatever it was before.
        self.adopt_selected();
    }

    /// Changes the text selected, and how the next one is made.
    pub fn change_text(&mut self, gesture: Option<&str>, change: impl Fn(&mut Text)) {
        change(&mut self.style.text);
        self.change_layer(gesture, |kind| {
            if let LayerKind::Text(text) = kind {
                change(text);
                *text = text.clone().measured();
            }
        });
        self.adopt_selected();
    }

    fn change_layer(&mut self, gesture: Option<&str>, change: impl FnOnce(&mut LayerKind)) {
        let Some(id) = self.selected else {
            return;
        };
        self.edit(gesture, |doc| {
            if let Some(layer) = doc.layer_mut(id) {
                change(&mut layer.kind);
            }
        });
    }

    /// The next shape or text is made like the layer selected.
    pub fn adopt_selected(&mut self) {
        let Some(layer) = (self.selected).and_then(|id| self.editor.doc().layer(id)) else {
            return;
        };
        let style = &mut self.style;
        match &layer.kind {
            LayerKind::Shape(shape) => {
                style.shape = *shape;
                if let Some(outline) = shape.outline {
                    style.outline = outline;
                }
                match shape.fill {
                    Some(Fill::Color(color)) => style.fill_color = color,
                    Some(Fill::Effect(effect)) => style.fill_amount = effect.amount,
                    None => {}
                }
            }
            LayerKind::Text(text) => {
                style.text = text.clone();
                if let Some(background) = text.background {
                    style.background = background;
                }
            }
            _ => {}
        }
    }

    /// What `knob` is at.
    pub fn knob(&self, knob: Knob) -> f32 {
        let (doc, style, unit) = (self.editor.doc(), &self.style, self.editor.doc().unit());
        let outline = self.shape().outline.unwrap_or(style.outline);
        match knob {
            Knob::Adjust(adjustment) => doc.adjustments.get(adjustment),
            Knob::Straighten => doc.straighten(),
            Knob::LookStrength => doc.look.map_or(1., |(_, strength)| strength) * 100.,
            Knob::BorderSize => doc.border.unwrap_or(style.border).size * 100.,
            Knob::BrushSize => style.brush_size / unit,
            Knob::BrushSoftness => style.brush_softness * 100.,
            Knob::BrushAmount => {
                self.brush_effect()
                    .map_or(style.brush_amount, |effect| effect.amount)
                    / unit
            }
            Knob::EraserSize => style.eraser_size / unit,
            Knob::EraserSoftness => style.eraser_softness * 100.,
            Knob::OutlineSize => outline.size / unit,
            Knob::OutlineSoftness => outline.softness * 100.,
            Knob::Roundness => self.shape().roundness * 100.,
            Knob::FillAmount => {
                (match self.shape().fill {
                    Some(Fill::Effect(effect)) => effect.amount,
                    _ => style.fill_amount,
                }) / unit
            }
            Knob::TextSize => self.text().size / unit,
            Knob::ImageSize => match self.selected_layer() {
                Some(layer) => {
                    let width = layer.bounds().map_or(0., |bounds| bounds.width);
                    width * layer.place.scale / doc.crop().width * 100.
                }
                None => 100.,
            },
            Knob::Opacity => self.selected_layer().map_or(1., |layer| layer.opacity) * 100.,
        }
    }

    /// `knob` is turned to `value`, within its range: one edit until it is let go.
    pub fn turn(&mut self, knob: Knob, value: f32) {
        if !value.is_finite() {
            return;
        }
        let (least, most, _) = knob.range();
        let value = value.clamp(least, most);
        let unit = self.editor.doc().unit();
        let gesture = Some(knob.label());
        match knob {
            Knob::Adjust(adjustment) => {
                self.edit(gesture, |doc| doc.adjustments.set(adjustment, value));
            }
            Knob::Straighten => self.edit(gesture, |doc| doc.set_straighten(value)),
            Knob::LookStrength => self.edit(gesture, |doc| {
                if let Some((_, strength)) = &mut doc.look {
                    *strength = value / 100.;
                }
            }),
            Knob::BorderSize => {
                self.style.border.size = value / 100.;
                self.edit(gesture, |doc| {
                    if let Some(border) = &mut doc.border {
                        border.size = value / 100.;
                    }
                });
            }
            Knob::BrushSize => self.style.brush_size = value * unit,
            Knob::BrushSoftness => self.style.brush_softness = value / 100.,
            Knob::BrushAmount => {
                self.style.brush_amount = value * unit;
                if self.selected_drawing().is_some() {
                    self.change_layer(gesture, |kind| {
                        if let LayerKind::Drawing(drawing) = kind
                            && let Some(effect) = &mut drawing.effect
                        {
                            effect.amount = value * unit;
                        }
                    });
                }
            }
            Knob::EraserSize => self.style.eraser_size = value * unit,
            Knob::EraserSoftness => self.style.eraser_softness = value / 100.,
            Knob::OutlineSize => {
                self.style.outline.size = value * unit;
                self.change_shape(gesture, |shape| {
                    if let Some(outline) = &mut shape.outline {
                        outline.size = value * unit;
                    }
                });
            }
            Knob::OutlineSoftness => {
                self.style.outline.softness = value / 100.;
                self.change_shape(gesture, |shape| {
                    if let Some(outline) = &mut shape.outline {
                        outline.softness = value / 100.;
                    }
                });
            }
            Knob::Roundness => {
                self.change_shape(gesture, |shape| shape.roundness = value / 100.);
            }
            Knob::FillAmount => {
                self.style.fill_amount = value * unit;
                self.change_shape(gesture, |shape| {
                    if let Some(Fill::Effect(effect)) = &mut shape.fill {
                        effect.amount = value * unit;
                    }
                });
            }
            Knob::TextSize => self.change_text(gesture, |text| text.size = value * unit),
            Knob::ImageSize => {
                let Some(id) = self.selected else {
                    return;
                };
                self.edit(gesture, |doc| {
                    let width = doc.crop().width * value / 100.;
                    if let Some(layer) = doc.layer_mut(id)
                        && let Some(bounds) = layer.bounds()
                    {
                        let factor = width / (bounds.width * layer.place.scale).max(1e-3);
                        *layer = layer.clone().turned(0., factor);
                    }
                });
            }
            Knob::Opacity => {
                let Some(id) = self.selected else {
                    return;
                };
                self.edit(gesture, |doc| {
                    if let Some(layer) = doc.layer_mut(id) {
                        layer.opacity = value / 100.;
                    }
                });
            }
        }
    }

    /// The colour `ink` is.
    pub fn ink(&self, ink: Ink) -> Color {
        let style = &self.style;
        match ink {
            Ink::Brush => {
                let painted = self.selected_drawing().and_then(|d| {
                    (d.strokes.iter().rev().find(|stroke| !stroke.erase)).map(|stroke| stroke.color)
                });
                painted.unwrap_or(style.brush_color)
            }
            Ink::Outline => self.shape().outline.unwrap_or(style.outline).color,
            Ink::Fill => match self.shape().fill {
                Some(Fill::Color(color)) => color,
                _ => style.fill_color,
            },
            Ink::Text => self.text().color,
            Ink::Background => self.text().background.unwrap_or(style.background),
            Ink::Border => self.editor.doc().border.unwrap_or(style.border).color,
        }
    }

    /// `ink` is made `color`. A drawing selected with the pointer is painted again with
    /// it.
    pub fn dye(&mut self, ink: Ink, color: Color) {
        // The picker's sliders send one after the other: undone as one.
        let gesture = Some(ink.label());
        match ink {
            Ink::Brush => {
                self.style.brush_color = color;
                if self.selected_drawing().is_some() {
                    self.change_layer(gesture, |kind| {
                        if let LayerKind::Drawing(drawing) = kind {
                            for stroke in &mut drawing.strokes {
                                Arc::make_mut(stroke).color = color;
                            }
                        }
                    });
                }
            }
            Ink::Outline => {
                self.style.outline.color = color;
                self.change_shape(gesture, |shape| {
                    if let Some(outline) = &mut shape.outline {
                        outline.color = color;
                    }
                });
            }
            Ink::Fill => {
                self.style.fill_color = color;
                self.change_shape(gesture, |shape| {
                    if let Some(Fill::Color(fill)) = &mut shape.fill {
                        *fill = color;
                    }
                });
            }
            Ink::Text => self.change_text(gesture, |text| text.color = color),
            Ink::Background => {
                self.style.background = color;
                self.change_text(gesture, |text| {
                    if let Some(background) = &mut text.background {
                        *background = color;
                    }
                });
            }
            Ink::Border => {
                self.style.border.color = color;
                self.edit(gesture, |doc| {
                    if let Some(border) = &mut doc.border {
                        border.color = color;
                    }
                });
            }
        }
    }
}
