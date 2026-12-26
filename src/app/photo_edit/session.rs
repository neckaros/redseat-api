//! A photo edited by hand: the tool in use, the layer selected, how the next stroke or
//! shape is made, and presses and drags turned into edits. An app draws what
//! [`EditSession::shot`] and [`EditSession::marks`] say, and gives back what the user does.
//!
//! Points and distances are in the pixels of the frame (see [`super`]): the app brings
//! those of its screen there.

use std::sync::Arc;

use super::crop::Cropper;
use super::style::{Filling, Knob, Style, Tool};
use super::{
    Adjustment, AdjustmentGroup, Adjustments, CropRatio, Drawing, Editor, Effect, EffectKind, Form,
    Guide, Handle, ImageLayer, Layer, LayerKind, Look, PhotoDoc, Picture, Point, Rect, Shape,
    Stroke, Transform, View,
};
use crate::app::photos::DecodedPhoto;

/// How far things are taken from, in the frame's pixels: what looks the same on screen
/// however the photo is zoomed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Reach {
    /// A handle or a layer is taken this far from it.
    pub grab: f32,
    /// How far above a layer its turning handle is.
    pub turn: f32,
    /// A layer moved is held to a line this close.
    pub snap: f32,
    /// A press moves nothing before it went this far.
    pub still: f32,
}

/// What is held during a drag: none of them on a touch screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Held {
    /// Straight lines, squares and circles, turns by 15°, a move along one side.
    pub constrained: bool,
    /// A shape is drawn around where it started.
    pub centered: bool,
    /// A layer moved is held to nothing.
    pub loose: bool,
}

/// What a press took ([`EditSession::press`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Pressed {
    /// Something the drag that follows edits.
    Taken,
    /// A text to type in, now selected: once the press is let go.
    Text,
    /// Nothing: the drag that follows moves the view.
    Nothing,
}

/// What is under the finger or the pointer from its press to its release.
#[derive(Debug, Clone)]
enum Gesture {
    Crop(Cropper),
    /// Moves a layer, as it was at the press.
    Move {
        layer: Box<Layer>,
        from: Point,
        moved: bool,
    },
    /// Resizes or turns it.
    Handle {
        layer: Box<Layer>,
        handle: Handle,
    },
    /// Adds to the last stroke of a drawing.
    Stroke {
        layer: u64,
    },
    /// Draws a shape, once the press went far enough.
    Shape {
        from: Point,
        layer: Option<u64>,
    },
}

/// The gesture's edits are undone as one.
const GESTURE: &str = "pointer";
/// The gesture of the keyboard.
const TYPING: &str = "Text";

/// What a background thread brought during a gesture: it neither cuts it in two nor takes
/// its layer.
#[derive(Debug, Clone)]
enum Later {
    Image {
        name: String,
        image: Picture,
        watermark: bool,
    },
    Light {
        before: Adjustments,
        found: Adjustments,
    },
}

/// What to draw now ([`super::Renderer::render`]). Two that are equal look the same.
#[derive(Debug, Clone, PartialEq)]
pub struct Shot {
    pub doc: PhotoDoc,
    pub view: View,
    /// What it covers of the frame.
    pub rect: Rect,
}

/// What is drawn over the photo, in the frame's pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Marks {
    /// The selected layer's box, from its top left clockwise.
    pub corners: Option<[Point; 4]>,
    /// Its handles, the ones on top last.
    pub handles: Vec<(Handle, Point)>,
    /// The lines the layer moved is held to.
    pub guides: Vec<Guide>,
    /// While cropping: the frame and its grips.
    pub crop: Option<Cropper>,
    /// The diameter of the brush or the eraser.
    pub brush: Option<f32>,
}

/// What the app shows the options of: the layer selected, else the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Options {
    /// Nothing to change yet: a layer is to be picked.
    Select,
    Crop,
    Adjust,
    Looks,
    Brush,
    Eraser,
    /// Images to add.
    Images,
    Drawing,
    Shape,
    Text,
    Image,
}

/// See the [module](self).
#[derive(Debug)]
pub struct EditSession {
    pub(super) editor: Editor,
    pub(super) style: Style,
    pub(super) tool: Tool,
    pub(super) selected: Option<u64>,
    gesture: Option<Gesture>,
    reach: Reach,
    later: Vec<Later>,
    guides: Vec<Guide>,
    /// The photo shows without its edits.
    comparing: bool,
    /// The edits as last saved, in the library or as a file: left without asking.
    saved: PhotoDoc,
    /// The edits as last added to the library: not added twice.
    added: Option<PhotoDoc>,
}

impl EditSession {
    /// For a photo of `width × height` pixels ([`super::Renderer::size`]).
    pub fn new(width: u32, height: u32) -> Self {
        let doc = PhotoDoc::new(width, height);
        EditSession {
            style: Style::new(doc.unit()),
            saved: doc.clone(),
            editor: Editor::new(doc),
            tool: Tool::Adjust,
            selected: None,
            gesture: None,
            reach: Reach::default(),
            later: Vec::new(),
            guides: Vec::new(),
            comparing: false,
            added: None,
        }
    }

    pub fn doc(&self) -> &PhotoDoc {
        self.editor.doc()
    }

    /// How the next strokes, shapes and texts are made.
    pub fn style(&self) -> &Style {
        &self.style
    }

    pub fn tool(&self) -> Tool {
        self.tool
    }

    pub fn is_comparing(&self) -> bool {
        self.comparing
    }

    /// Shows the photo without its edits, or with them again.
    pub fn compare(&mut self, on: bool) {
        self.comparing = on;
    }

    // --- Edits -----------------------------------------------------------------------

    /// Changes the document: one edit, or one of the many of `gesture`, undone together
    /// until [`Self::settle`]. A press going on is let go first: another finger can be on
    /// a slider.
    pub fn edit<R>(&mut self, gesture: Option<&str>, change: impl FnOnce(&mut PhotoDoc) -> R) -> R {
        if gesture != Some(GESTURE) {
            self.release();
        }
        // Edits are seen as they are made.
        self.comparing = false;
        let result = match gesture {
            Some(gesture) => self.editor.drag(gesture, change),
            None => self.editor.edit(change),
        };
        self.keep_selected();
        result
    }

    /// A slider is let go, a colour is picked, a text is typed: the next change is
    /// undone on its own.
    pub fn settle(&mut self) {
        // The one of a drag is over with it.
        if self.gesture.is_none() {
            self.editor.settle();
        }
    }

    pub fn can_undo(&self) -> bool {
        self.gesture.is_none() && self.editor.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.gesture.is_none() && self.editor.can_redo()
    }

    pub fn undo(&mut self) {
        if self.can_undo() {
            self.editor.undo();
            self.stepped();
        }
    }

    pub fn redo(&mut self) {
        if self.can_redo() {
            self.editor.redo();
            self.stepped();
        }
    }

    fn stepped(&mut self) {
        self.comparing = false;
        self.keep_selected();
        let doc = self.editor.doc();
        // The crop is not of the shape picked since.
        let (crop, shape) = (doc.crop(), self.style.ratio.aspect(doc.frame()));
        if shape.is_some_and(|shape| (crop.width - crop.height * shape).abs() > 2.) {
            self.style.ratio = CropRatio::Free;
        }
    }

    /// The selection goes with its layer.
    fn keep_selected(&mut self) {
        let doc = self.editor.doc();
        self.selected = self.selected.filter(|id| doc.layer(*id).is_some());
    }

    // --- Saving ----------------------------------------------------------------------

    /// Whether there are edits neither saved nor undone.
    pub fn is_unsaved(&self) -> bool {
        let doc = self.doc();
        !doc.is_untouched() && *doc != self.saved
    }

    /// Whether what a background thread brought waits for the drag under way: nothing is
    /// saved without it.
    pub fn is_expecting(&self) -> bool {
        !self.later.is_empty()
    }

    /// Whether there are edits its library does not have yet.
    pub fn can_add(&self) -> bool {
        !self.doc().is_untouched() && self.added.as_ref() != Some(self.doc())
    }

    /// `doc` was saved, `in_library` as a new photo there.
    pub fn mark_saved(&mut self, doc: PhotoDoc, in_library: bool) {
        if in_library {
            self.added = Some(doc.clone());
        }
        self.saved = doc;
    }

    // --- Drawing ---------------------------------------------------------------------

    /// What of the photo is shown: the whole frame while it is cropped.
    pub fn view(&self) -> View {
        match self.tool {
            Tool::Crop => View::Frame,
            _ => View::Picture,
        }
    }

    /// The part of the frame shown.
    pub fn shown(&self) -> Rect {
        let doc = self.doc();
        match self.view() {
            View::Picture => doc.picture(),
            View::Frame => {
                let (width, height) = doc.frame();
                Rect::new(0., 0., width, height)
            }
        }
    }

    /// What to draw now.
    pub fn shot(&self) -> Shot {
        let mut doc = match self.comparing {
            true => self.doc().plain(),
            false => self.doc().clone(),
        };
        let view = self.view();
        if view == View::Frame {
            // Neither shows in the whole frame: moving the crop draws nothing again.
            doc.border = None;
            if doc.adjustments.get(Adjustment::Vignette) == 0. {
                let (width, height) = doc.frame();
                doc.set_crop(Rect::new(0., 0., width, height));
            }
        }
        let rect = self.shown();
        Shot { doc, view, rect }
    }

    /// What the looks' previews are drawn from ([`super::Renderer::looks`]): they are
    /// drawn again when it changes.
    pub fn looks_doc(&self) -> PhotoDoc {
        let doc = self.doc();
        PhotoDoc {
            adjustments: doc.adjustments,
            border: None,
            ..doc.plain()
        }
    }

    /// What to draw over the photo, the turning handle `turn` away from its layer.
    pub fn marks(&self, turn: f32) -> Marks {
        let handled = self.handled();
        Marks {
            corners: handled.and_then(Layer::corners),
            handles: (handled.into_iter())
                .flat_map(|layer| {
                    (layer.handles().into_iter())
                        .filter_map(move |handle| Some((handle, layer.handle_at(handle, turn)?)))
                })
                .collect(),
            guides: self.guides.clone(),
            crop: (self.tool == Tool::Crop).then(|| match &self.gesture {
                Some(Gesture::Crop(cropper)) => *cropper,
                _ => self.cropper(),
            }),
            brush: match self.tool {
                Tool::Brush => Some(self.style.brush_size),
                Tool::Eraser => Some(self.style.eraser_size),
                _ => None,
            },
        }
    }

    // --- Tools and layers ------------------------------------------------------------

    pub fn use_tool(&mut self, tool: Tool) {
        if self.gesture.is_some() {
            return;
        }
        self.editor.settle();
        if self.tool == tool {
            return;
        }
        self.tool = tool;
        // A layer of another kind would answer to this tool's options.
        let kept = tool == Tool::Select || self.selected_layer().is_some_and(|l| tool.makes(l));
        if !kept {
            self.selected = None;
        }
    }

    pub fn options(&self) -> Options {
        match self.selected_layer().map(|layer| &layer.kind) {
            Some(LayerKind::Shape(_)) => Options::Shape,
            Some(LayerKind::Text(_)) => Options::Text,
            Some(LayerKind::Image(_)) => Options::Image,
            Some(LayerKind::Drawing(_)) if self.tool == Tool::Select => Options::Drawing,
            _ => match self.tool {
                Tool::Select => Options::Select,
                Tool::Crop => Options::Crop,
                Tool::Adjust => Options::Adjust,
                Tool::Looks => Options::Looks,
                Tool::Brush => Options::Brush,
                Tool::Eraser => Options::Eraser,
                Tool::Shape => Options::Shape,
                Tool::Text => Options::Text,
                Tool::Image => Options::Images,
            },
        }
    }

    pub fn selected_layer(&self) -> Option<&Layer> {
        self.doc().layer(self.selected?)
    }

    /// The drawing selected with the pointer, whose colour and effect the options change:
    /// the brush itself only adds to it.
    pub fn selected_drawing(&self) -> Option<&Drawing> {
        match &self.selected_layer()?.kind {
            LayerKind::Drawing(drawing) if self.tool == Tool::Select => Some(drawing),
            _ => None,
        }
    }

    /// The selected layer, when its handles show: not under a brush.
    fn handled(&self) -> Option<&Layer> {
        let shown = !matches!(self.tool, Tool::Brush | Tool::Eraser | Tool::Crop);
        (self.selected_layer()).filter(|layer| shown && !layer.hidden && !self.comparing)
    }

    pub fn select(&mut self, layer: Option<u64>) {
        if self.gesture.is_some() {
            return;
        }
        self.editor.settle();
        if self.selected != layer {
            self.selected = layer;
            self.keep_selected();
            self.adopt_selected();
        }
    }

    /// A layer picked in the list: the Select tool shows its handles, whatever the tool
    /// was, unless it is of the tool's own kind.
    pub fn pick_layer(&mut self, id: u64) {
        self.select(Some(id));
        if !(self.selected_layer()).is_some_and(|layer| self.tool.makes(layer)) {
            self.use_tool(Tool::Select);
        }
    }

    /// Adds a layer above the others and selects it.
    fn add_layer(&mut self, layer: Layer) {
        self.selected = Some(self.edit(None, |doc| doc.add(layer)));
    }

    /// The selected layer, to be changed as a whole: not during a drag.
    fn free_layer(&self) -> Option<u64> {
        self.selected.filter(|_| self.gesture.is_none())
    }

    pub fn delete_selected(&mut self) {
        if let Some(id) = self.free_layer() {
            self.selected = None;
            self.edit(None, |doc| doc.remove(id));
        }
    }

    pub fn duplicate_selected(&mut self) {
        if let Some(id) = self.free_layer() {
            self.selected = self.edit(None, |doc| doc.duplicate(id));
        }
    }

    /// Moves the layer selected above the next one, or under the previous one.
    pub fn raise_selected(&mut self, up: bool) {
        if let Some(id) = self.free_layer() {
            self.edit(None, |doc| doc.raise(id, up));
        }
    }

    /// Shows a layer, or hides it.
    pub fn show_layer(&mut self, id: u64, shown: bool) {
        if self.gesture.is_none() {
            self.edit(None, |doc| {
                if let Some(layer) = doc.layer_mut(id) {
                    layer.hidden = !shown;
                }
            });
        }
    }

    /// Adds a text whose middle is at `at` (the picture's when `None`), selected, to type
    /// over at once.
    pub fn add_text(&mut self, at: Option<Point>) {
        let at = at.unwrap_or_else(|| self.doc().crop().center());
        let mut text = self.style.text.clone();
        text.text = "Text".to_owned();
        let kind = LayerKind::Text(text.measured());
        self.add_layer(Layer::new(kind, Transform::at(at.x, at.y)));
    }

    /// The text selected says `typed`: one edit until [`Self::end_typing`].
    pub fn write(&mut self, typed: &str) {
        let written = matches!(
            self.selected_layer().map(|layer| &layer.kind),
            Some(LayerKind::Text(text)) if text.text != typed
        );
        if written && self.gesture.is_none() {
            self.change_text(Some(TYPING), |text| typed.clone_into(&mut text.text));
        }
    }

    /// The keyboard left the text: one with nothing in it goes.
    pub fn end_typing(&mut self) {
        let empty = self.selected_layer().filter(
            |layer| matches!(&layer.kind, LayerKind::Text(text) if text.text.trim().is_empty()),
        );
        // Undone with what was typed.
        if let Some(id) = empty.map(|layer| layer.id) {
            self.edit(Some(TYPING), |doc| doc.remove(id));
        }
        self.settle();
    }

    /// Lays `image` over the photo: a watermark in the lower right corner, any other image
    /// in the middle. During a gesture, once it ends.
    pub fn add_image(&mut self, name: String, image: DecodedPhoto, watermark: bool) {
        let image = Picture(Arc::new(image));
        self.once_still(Later::Image {
            name,
            image,
            watermark,
        });
    }

    /// Gives the photo the light [`super::Renderer::auto`] `found` from a document that
    /// had `before`: only what it changed, the rest may have changed meanwhile. During a
    /// gesture, once it ends.
    pub fn light(&mut self, before: Adjustments, found: Adjustments) {
        self.once_still(Later::Light { before, found });
    }

    fn once_still(&mut self, later: Later) {
        self.later.push(later);
        if self.gesture.is_none() {
            self.run_later();
        }
    }

    fn run_later(&mut self) {
        for later in std::mem::take(&mut self.later) {
            match later {
                Later::Image {
                    name,
                    image,
                    watermark,
                } => self.lay(name, image, watermark),
                Later::Light { before, found } => {
                    self.edit(None, |doc| {
                        for one in AdjustmentGroup::ALL.iter().flat_map(|g| g.adjustments()) {
                            if found.get(*one) != before.get(*one) {
                                doc.adjustments.set(*one, found.get(*one));
                            }
                        }
                    });
                }
            }
        }
    }

    fn lay(&mut self, name: String, image: Picture, watermark: bool) {
        let crop = self.doc().crop();
        let (width, height) = (image.0.width.max(1) as f32, image.0.height.max(1) as f32);
        let mut layer = Layer::new(
            LayerKind::Image(ImageLayer { name, image }),
            Transform::default(),
        );
        layer.place = if watermark {
            layer.opacity = 0.85;
            let margin = crop.width.min(crop.height) * 0.03;
            let scale = (crop.width * 0.25 / width).min(crop.height * 0.5 / height);
            Transform {
                scale,
                ..Transform::at(
                    crop.right() - margin - width * scale / 2.,
                    crop.bottom() - margin - height * scale / 2.,
                )
            }
        } else {
            let middle = crop.center();
            Transform {
                scale: (crop.width * 0.5 / width).min(crop.height * 0.5 / height),
                ..Transform::at(middle.x, middle.y)
            }
        };
        self.add_layer(layer);
    }

    // --- Options ---------------------------------------------------------------------

    /// Holds the crop to a shape.
    pub fn pick_ratio(&mut self, ratio: CropRatio) {
        self.style.ratio = ratio;
        let doc = self.editor.doc();
        let (frame, crop) = (doc.frame(), doc.crop());
        if let Some(aspect) = ratio.aspect(frame) {
            self.edit(None, |doc| doc.set_crop(crop.shaped(aspect, frame)));
        }
    }

    /// Crops to the largest frame of `ratio`, where faces usually are: for a portrait or a
    /// poster.
    pub fn frame_portrait(&mut self, ratio: CropRatio) {
        self.release();
        self.use_tool(Tool::Crop);
        self.style.ratio = ratio;
        let frame = self.doc().frame();
        if let Some(aspect) = ratio.aspect(frame) {
            self.edit(None, |doc| doc.set_crop(Rect::largest(frame, aspect)));
        }
    }

    /// A quarter turn: the shape picked turns too.
    pub fn turn_photo(&mut self, clockwise: bool) {
        self.edit(None, |doc| doc.turn(clockwise));
        if let CropRatio::Ratio(width, height) = self.style.ratio {
            self.style.ratio = CropRatio::Ratio(height, width);
        }
    }

    /// Whether the photo is turned, flipped, straightened or cropped.
    pub fn is_framed(&self) -> bool {
        let mut fresh = self.doc().clone();
        fresh.reset_frame();
        fresh != *self.doc()
    }

    pub fn reset_frame(&mut self) {
        self.style.ratio = CropRatio::Free;
        self.edit(None, PhotoDoc::reset_frame);
    }

    pub fn show_border(&mut self, on: bool) {
        let border = on.then_some(self.style.border);
        self.edit(None, |doc| doc.border = border);
    }

    pub fn reset_adjustments(&mut self) {
        self.edit(None, |doc| doc.adjustments = Adjustments::default());
    }

    /// Another look keeps the strength.
    pub fn pick_look(&mut self, look: Option<Look>) {
        let strength = self.doc().look.map_or(1., |(_, strength)| strength);
        self.edit(None, |doc| doc.look = look.map(|look| (look, strength)));
    }

    /// The brush hides what is under it, or paints its colour: on a drawing of its own.
    pub fn pick_paint(&mut self, paint: Option<EffectKind>) {
        self.release();
        self.style.brush_effect = paint;
        self.selected = None;
    }

    /// The shape is made `form`: a line selected has no height to become a rectangle, and
    /// nothing but its outline.
    pub fn pick_form(&mut self, form: Form) {
        self.release();
        if self.shape().form.is_line() != form.is_line() {
            self.selected = None;
        }
        let outline = self.style.outline;
        self.change_shape(None, |shape| {
            shape.form = form;
            if form.is_line() {
                shape.outline = shape.outline.or(Some(outline));
            }
        });
    }

    pub fn show_outline(&mut self, on: bool) {
        let outline = on.then_some(self.style.outline);
        self.change_shape(None, |shape| shape.outline = outline);
    }

    pub fn pick_filling(&mut self, filling: Filling) {
        let fill = filling.fill(&self.style);
        self.change_shape(None, |shape| shape.fill = fill);
    }

    pub fn show_background(&mut self, on: bool) {
        let background = on.then_some(self.style.background);
        self.change_text(None, |text| text.background = background);
    }

    /// Puts a slider back, when it has such a place.
    pub fn put_back(&mut self, knob: Knob) {
        if let Some(rest) = knob.rest() {
            self.settle();
            self.turn(knob, rest);
            self.settle();
        }
    }

    // --- Presses and drags -----------------------------------------------------------

    /// The crop's frame, held to the shape picked.
    fn cropper(&self) -> Cropper {
        let doc = self.editor.doc();
        let aspect = self.style.ratio.aspect(doc.frame());
        Cropper::new(doc.frame(), aspect, doc.crop())
    }

    /// The selected layer's handle under `at`: the closest one, the one on top first.
    fn handle_under(&self, at: Point, reach: Reach) -> Option<Handle> {
        let layer = self.handled()?;
        (layer.handles().into_iter().rev())
            .filter_map(|handle| Some((layer.handle_at(handle, reach.turn)?.distance(at), handle)))
            .filter(|(away, _)| *away <= reach.grab)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, handle)| handle)
    }

    /// The photo is pressed at `at`. `taps` is how many times in a row, 0 on a touch
    /// screen for a finger that moves already: it writes no text. Goes on with
    /// [`Self::drag`], until [`Self::release`] or [`Self::cancel`].
    pub fn press(&mut self, at: Point, reach: Reach, taps: u32) -> Pressed {
        if self.gesture.is_some() || !at.x.is_finite() || !at.y.is_finite() {
            return Pressed::Nothing;
        }
        // What was typed or turned before is its own edit.
        self.editor.settle();
        self.reach = reach;
        // The next edit is made on what is seen.
        self.comparing = false;
        match self.tool {
            Tool::Crop => {
                let mut cropper = self.cropper();
                cropper.press(at, cropper.grip_at(at, reach.grab));
                self.gesture = Some(Gesture::Crop(cropper));
                self.crop_to(cropper);
                Pressed::Taken
            }
            Tool::Brush | Tool::Eraser => {
                self.start_stroke(at);
                Pressed::Taken
            }
            _ => self.press_layer(at, taps),
        }
    }

    /// A press with a tool that selects: a handle, a layer, else what the tool adds.
    fn press_layer(&mut self, at: Point, taps: u32) -> Pressed {
        let reach = self.reach;
        if let Some(handle) = self.handle_under(at, reach)
            && let Some(layer) = self.handled().cloned()
        {
            let layer = Box::new(layer);
            self.gesture = Some(Gesture::Handle { layer, handle });
            return Pressed::Taken;
        }
        let near = reach.grab / 2.;
        let doc = self.editor.doc();
        // The one selected first: it may be under another.
        let kept = (self.handled()).filter(|layer| layer.is_at(at, near));
        if let Some(layer) = (kept.or_else(|| doc.layer(doc.layer_at(at, near)?))).cloned() {
            let is_text = matches!(layer.kind, LayerKind::Text(_));
            self.select(Some(layer.id));
            self.gesture = Some(Gesture::Move {
                layer: Box::new(layer),
                from: at,
                moved: false,
            });
            let typed = is_text && (taps >= 2 || (taps == 1 && self.tool == Tool::Text));
            return if typed { Pressed::Text } else { Pressed::Taken };
        }
        match self.tool {
            Tool::Shape => {
                self.select(None);
                let layer = None;
                self.gesture = Some(Gesture::Shape { from: at, layer });
                Pressed::Taken
            }
            // Done with the text selected; the next press writes another.
            Tool::Text if self.selected.is_none() && taps > 0 => {
                self.add_text(Some(at));
                Pressed::Text
            }
            _ => {
                if taps > 0 {
                    self.select(None);
                }
                Pressed::Nothing
            }
        }
    }

    fn start_stroke(&mut self, at: Point) {
        let erase = self.tool == Tool::Eraser;
        let style = &self.style;
        let effect = style.brush_effect.map(|kind| Effect {
            kind,
            amount: style.brush_amount,
        });
        let (size, softness) = match erase {
            true => (style.eraser_size, style.eraser_softness),
            false => (style.brush_size, style.brush_softness),
        };
        let color = style.brush_color;
        let doc = self.editor.doc();
        let drawing = |layer: &Layer| match &layer.kind {
            LayerKind::Drawing(drawing) if !layer.hidden => Some(drawing.effect),
            _ => None,
        };
        // The brush goes on with the drawing selected while it paints the same; the
        // eraser takes from it, else from the highest one under it, else (it often starts
        // beside what it goes over) from the highest one.
        let selected = (self.selected_layer())
            .filter(|layer| drawing(layer).is_some_and(|had| erase || had == effect));
        let drawings = || (doc.layers.iter().rev()).filter(|layer| drawing(layer).is_some());
        let into = match selected {
            None if erase => {
                (drawings().find(|layer| layer.is_at(at, size / 2.))).or_else(|| drawings().next())
            }
            selected => selected,
        };
        let into = into.map(|layer| layer.id);
        if erase && into.is_none() {
            return;
        }
        let id = self.edit(Some(GESTURE), |doc| {
            let id = into.unwrap_or_else(|| {
                let strokes = Vec::new();
                let kind = LayerKind::Drawing(Drawing { effect, strokes });
                doc.add(Layer::new(kind, Transform::default()))
            });
            if let Some(layer) = doc.layer_mut(id) {
                let back = layer.place.inverse();
                if let LayerKind::Drawing(drawing) = &mut layer.kind {
                    drawing.strokes.push(Arc::new(Stroke {
                        erase,
                        color,
                        size: size * back.scale,
                        softness,
                        points: vec![back.apply(at)],
                    }));
                }
            }
            id
        });
        self.selected = Some(id);
        self.gesture = Some(Gesture::Stroke { layer: id });
    }

    /// Goes on with the press: whether it changed the photo.
    pub fn drag(&mut self, at: Point, held: Held) -> bool {
        if !at.x.is_finite() || !at.y.is_finite() {
            return false;
        }
        let Some(mut gesture) = self.gesture.take() else {
            return false;
        };
        let edited = self.follow(&mut gesture, at, held);
        self.gesture = Some(gesture);
        edited
    }

    fn follow(&mut self, gesture: &mut Gesture, at: Point, held: Held) -> bool {
        let reach = self.reach;
        match gesture {
            Gesture::Crop(cropper) => {
                cropper.drag_to(at);
                self.crop_to(*cropper);
            }
            Gesture::Move { layer, from, moved } => {
                *moved |= from.distance(at) >= reach.still;
                if !*moved {
                    return false;
                }
                let (mut dx, mut dy) = (at.x - from.x, at.y - from.y);
                if held.constrained {
                    // Along one side only.
                    match dx.abs() < dy.abs() {
                        true => dx = 0.,
                        false => dy = 0.,
                    }
                }
                let mut to = layer.as_ref().clone().moved(dx, dy);
                self.guides.clear();
                if !held.loose {
                    (to, self.guides) = self.editor.doc().snapped(to, reach.snap);
                }
                self.put_layer(to);
            }
            Gesture::Handle { layer, handle } => {
                self.put_layer((layer.as_ref().clone()).dragged(*handle, at, held.constrained));
            }
            Gesture::Stroke { layer } => {
                let id = *layer;
                self.edit(Some(GESTURE), |doc| {
                    let Some(layer) = doc.layer_mut(id) else {
                        return;
                    };
                    let at = layer.place.inverse().apply(at);
                    if let LayerKind::Drawing(drawing) = &mut layer.kind
                        && let Some(stroke) = drawing.strokes.last_mut()
                    {
                        let stroke = Arc::make_mut(stroke);
                        if held.constrained {
                            // Straight from where it started.
                            stroke.points.truncate(1);
                        }
                        stroke.points.push(at);
                    }
                });
            }
            Gesture::Shape { from, layer } => {
                if layer.is_none() && from.distance(at) < reach.still {
                    return false;
                }
                let (shape, place) =
                    Shape::between(self.style.shape, *from, at, held.constrained, held.centered);
                let kind = LayerKind::Shape(shape);
                let had = *layer;
                let id = self.edit(Some(GESTURE), |doc| match had {
                    Some(id) => {
                        if let Some(layer) = doc.layer_mut(id) {
                            (layer.kind, layer.place) = (kind, place);
                        }
                        id
                    }
                    None => doc.add(Layer::new(kind, place)),
                });
                *layer = Some(id);
                self.selected = Some(id);
            }
        }
        true
    }

    fn put_layer(&mut self, to: Layer) {
        self.edit(Some(GESTURE), |doc| {
            if let Some(layer) = doc.layer_mut(to.id) {
                *layer = to;
            }
        });
    }

    fn crop_to(&mut self, cropper: Cropper) {
        self.edit(Some(GESTURE), |doc| doc.set_crop(cropper.frame()));
    }

    /// The press is let go: its edits are one.
    pub fn release(&mut self) {
        if self.gesture.take().is_some() {
            self.guides.clear();
            self.editor.settle();
            self.run_later();
        }
    }

    /// The press is given up: as if it never started.
    pub fn cancel(&mut self) {
        if self.gesture.take().is_some() {
            self.guides.clear();
            self.editor.cancel();
            self.keep_selected();
            self.run_later();
        }
    }

    /// Whether a press goes on.
    pub fn is_held(&self) -> bool {
        self.gesture.is_some()
    }

    /// Whether a drag moves or resizes the crop: the lines to compose with show.
    pub fn is_cropping(&self) -> bool {
        matches!(&self.gesture, Some(Gesture::Crop(cropper)) if cropper.drag().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Fill, Ink, SWATCHES};
    use super::*;

    /// A photo of 1200 × 800 with `tool` in use.
    fn session(tool: Tool) -> EditSession {
        let mut session = EditSession::new(1200, 800);
        session.use_tool(tool);
        session
    }

    fn at(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    const REACH: Reach = Reach {
        grab: 20.,
        turn: 40.,
        snap: 5.,
        still: 4.,
    };

    fn drag(session: &mut EditSession, from: (f32, f32), to: (f32, f32)) {
        session.press(at(from.0, from.1), REACH, 1);
        let half = at((from.0 + to.0) / 2., (from.1 + to.1) / 2.);
        session.drag(half, Held::default());
        session.drag(at(to.0, to.1), Held::default());
        session.release();
    }

    fn strokes(session: &EditSession) -> Vec<bool> {
        (session.doc().layers.iter())
            .filter_map(|layer| match &layer.kind {
                LayerKind::Drawing(drawing) => Some(&drawing.strokes),
                _ => None,
            })
            .flat_map(|strokes| strokes.iter().map(|stroke| stroke.erase))
            .collect()
    }

    fn image(width: u32, height: u32) -> DecodedPhoto {
        DecodedPhoto {
            width,
            height,
            layout: crate::app::photos::PixelLayout::Rgba,
            pixels: vec![255; (width * height * 4) as usize],
        }
    }

    #[test]
    fn crops_turns_and_undoes() {
        let mut session = session(Tool::Crop);
        assert_eq!(session.view(), View::Frame);
        drag(&mut session, (1200., 800.), (900., 500.));
        assert_eq!(session.doc().crop(), Rect::new(0., 0., 900., 500.));
        // From its middle, it moves whole: an edit of its own.
        drag(&mut session, (450., 250.), (550., 300.));
        assert_eq!(session.doc().crop(), Rect::new(100., 50., 900., 500.));
        session.undo();
        assert_eq!(session.doc().crop(), Rect::new(0., 0., 900., 500.));
        assert!(session.is_framed());
        session.pick_ratio(CropRatio::Ratio(4, 5));
        let crop = session.doc().crop();
        assert!((crop.width / crop.height - 0.8).abs() < 0.01, "{crop:?}");
        // The shape turns with the photo.
        session.turn_photo(false);
        assert_eq!(session.style().ratio, CropRatio::Ratio(5, 4));
        // Undone past the shape, the crop is free again.
        session.undo();
        session.undo();
        assert_eq!(session.style().ratio, CropRatio::Free);
        session.reset_frame();
        assert!(!session.is_framed());
        assert_eq!(session.doc().size(), (1200, 800));
    }

    #[test]
    fn frames_a_portrait() {
        let mut session = session(Tool::Adjust);
        session.frame_portrait(CropRatio::Ratio(4, 5));
        assert_eq!(session.tool(), Tool::Crop);
        assert_eq!(session.doc().crop(), Rect::new(280., 0., 640., 800.));
    }

    #[test]
    fn a_drag_of_the_crop_draws_nothing_again() {
        let mut session = session(Tool::Crop);
        session.show_border(true);
        let shot = session.shot();
        drag(&mut session, (1200., 800.), (900., 500.));
        assert_eq!(session.shot(), shot);
        // Its darker corners go with the crop.
        session.turn(Knob::Adjust(Adjustment::Vignette), 50.);
        let shot = session.shot();
        drag(&mut session, (900., 500.), (800., 400.));
        assert_ne!(session.shot(), shot);
        session.use_tool(Tool::Adjust);
        assert_eq!(session.shot().rect, session.doc().picture());
    }

    #[test]
    fn a_drag_of_a_slider_is_one_edit() {
        let mut session = session(Tool::Adjust);
        let light = Knob::Adjust(Adjustment::Exposure);
        for value in [10., 20., 35.] {
            session.turn(light, value);
        }
        assert_eq!(session.knob(light), 35.);
        session.settle();
        session.put_back(light);
        assert_eq!(session.knob(light), 0.);
        session.undo();
        assert_eq!(session.knob(light), 35.);
        session.compare(true);
        assert!(session.shot().doc.is_untouched());
        session.undo();
        assert!(session.doc().is_untouched() && !session.is_comparing());
        session.redo();
        session.reset_adjustments();
        assert!(session.doc().adjustments.is_neutral());
    }

    #[test]
    fn a_look_keeps_its_strength() {
        let mut session = session(Tool::Looks);
        session.pick_look(Some(Look::ALL[0]));
        session.turn(Knob::LookStrength, 40.);
        session.pick_look(Some(Look::ALL[1]));
        assert_eq!(session.doc().look, Some((Look::ALL[1], 0.4)));
        assert_eq!(session.looks_doc().look, None);
        session.pick_look(None);
        assert_eq!(session.doc().look, None);
    }

    #[test]
    fn draws_erases_and_selects() {
        let mut session = session(Tool::Brush);
        drag(&mut session, (200., 200.), (600., 200.));
        drag(&mut session, (200., 400.), (600., 400.));
        // Both on one drawing, each undone on its own.
        assert_eq!(session.doc().layers.len(), 1);
        assert_eq!(strokes(&session), [false, false]);
        session.undo();
        assert_eq!(strokes(&session), [false]);
        // Another paint is on a drawing of its own.
        session.pick_paint(Some(EffectKind::Blur));
        drag(&mut session, (200., 600.), (600., 600.));
        assert_eq!(session.doc().layers.len(), 2);
        session.undo();
        session.use_tool(Tool::Eraser);
        drag(&mut session, (300., 100.), (300., 300.));
        assert_eq!(strokes(&session), [false, true]);
        // Selected by a press on what is left of it, moved, then deleted.
        session.select(None);
        session.use_tool(Tool::Select);
        assert_eq!(session.options(), Options::Select);
        drag(&mut session, (550., 200.), (550., 500.));
        assert_eq!(session.options(), Options::Drawing);
        assert!(session.doc().layers[0].place.y > 200.);
        session.dye(Ink::Brush, SWATCHES[3]);
        assert_eq!(session.ink(Ink::Brush), SWATCHES[3]);
        session.delete_selected();
        assert!(session.doc().layers.is_empty());
        // Nothing to erase.
        session.use_tool(Tool::Eraser);
        assert_eq!(session.press(at(900., 700.), REACH, 1), Pressed::Taken);
        assert!(!session.is_held());
    }

    #[test]
    fn draws_a_shape_and_changes_it() {
        let mut session = session(Tool::Shape);
        // A press alone draws nothing.
        assert_eq!(session.press(at(100., 100.), REACH, 1), Pressed::Taken);
        assert!(!session.drag(at(102., 101.), Held::default()));
        session.release();
        assert!(session.doc().is_untouched());
        drag(&mut session, (200., 200.), (700., 500.));
        let drawn = session.shape();
        assert_eq!((drawn.width, drawn.height), (500., 300.));
        let marks = session.marks(40.);
        assert!(marks.corners.is_some() && !marks.handles.is_empty());
        session.pick_form(Form::Ellipse);
        session.show_outline(false);
        session.pick_filling(Filling::Effect(EffectKind::Mosaic));
        session.turn(Knob::FillAmount, 30.);
        let changed = session.shape();
        assert_eq!((changed.form, changed.outline), (Form::Ellipse, None));
        assert!(matches!(changed.fill, Some(Fill::Effect(effect))
            if effect.amount == 30. * session.doc().unit()));
        // Given up, the drag never was.
        let before = session.doc().clone();
        session.press(at(450., 350.), REACH, 1);
        session.drag(at(800., 600.), Held::default());
        assert_ne!(*session.doc(), before);
        assert!(!session.can_undo());
        session.cancel();
        assert_eq!(*session.doc(), before);
        // The handle on its right side makes it wider.
        drag(&mut session, (700., 350.), (900., 350.));
        assert!((session.shape().width - 700.).abs() < 1.);
        // A line has nothing in common with it: the next shape is one.
        session.pick_form(Form::Arrow);
        assert_eq!(session.selected_layer(), None);
        assert!(session.shape().outline.is_some());
        session.use_tool(Tool::Adjust);
        session.pick_layer(session.doc().layers[0].id);
        assert_eq!(session.tool(), Tool::Select);
        session.duplicate_selected();
        assert_eq!(session.doc().layers.len(), 2);
    }

    #[test]
    fn writes_a_text() {
        let mut session = session(Tool::Text);
        // A finger that moves writes nothing.
        assert_eq!(session.press(at(400., 400.), REACH, 0), Pressed::Nothing);
        assert_eq!(session.press(at(400., 400.), REACH, 1), Pressed::Text);
        assert_eq!(session.text().text, "Text");
        session.write("S");
        session.write("Sea");
        session.end_typing();
        assert_eq!(session.text().text, "Sea");
        session.undo();
        assert_eq!(session.text().text, "Text");
        session.redo();
        session.use_tool(Tool::Select);
        assert_eq!(session.press(at(400., 400.), REACH, 1), Pressed::Taken);
        session.release();
        assert_eq!(session.press(at(400., 400.), REACH, 2), Pressed::Text);
        session.release();
        // One left empty goes.
        session.write(" ");
        session.end_typing();
        assert!(session.doc().layers.is_empty());
        session.undo();
        session.select(Some(1));
        assert_eq!(session.text().text, "Sea");
    }

    #[test]
    fn an_option_changed_during_a_drag_ends_it() {
        let mut session = session(Tool::Crop);
        session.press(at(0., 0.), REACH, 0);
        session.drag(at(200., 100.), Held::default());
        session.turn_photo(true);
        assert!(!session.is_held());
        assert!(!session.drag(at(900., 700.), Held::default()));
        // Given up after, the edits made stay, each its own.
        session.cancel();
        assert_eq!(session.doc().frame(), (800., 1200.));
        session.undo();
        assert_eq!(session.doc().crop(), Rect::new(200., 100., 1000., 700.));
        session.undo();
        assert_eq!(*session.doc(), PhotoDoc::new(1200, 800));
    }

    #[test]
    fn a_slider_stays_in_its_range() {
        let mut session = session(Tool::Text);
        session.add_text(None);
        session.turn(Knob::Opacity, f32::NAN);
        assert_eq!(session.knob(Knob::Opacity), 100.);
        session.turn(Knob::Opacity, 400.);
        assert_eq!(session.knob(Knob::Opacity), 100.);
        session.turn(Knob::Opacity, -4.);
        assert_eq!(session.knob(Knob::Opacity), 0.);
    }

    #[test]
    fn lays_images() {
        let mut session = session(Tool::Image);
        session.add_image("logo".to_owned(), image(100, 50), true);
        let Some([_, _, corner, _]) = session.selected_layer().and_then(Layer::corners) else {
            panic!("its box");
        };
        assert!(corner.distance(at(1176., 776.)) < 0.1, "{corner:?}");
        assert_eq!(session.knob(Knob::ImageSize).round(), 25.);
        session.add_image("cat".to_owned(), image(100, 50), false);
        let middle = session.selected_layer().and_then(Layer::center);
        assert_eq!(middle, Some(at(600., 400.)));
        let id = session.doc().layers[0].id;
        session.show_layer(id, false);
        assert!(session.doc().layers[0].hidden);
    }

    #[test]
    fn what_comes_during_a_drag_waits_for_its_end() {
        let mut session = session(Tool::Shape);
        drag(&mut session, (200., 200.), (700., 500.));
        let before = session.doc().adjustments;
        let mut found = before;
        found.set(Adjustment::Exposure, 20.);
        // Changed meanwhile: it stays.
        session.turn(Knob::Adjust(Adjustment::Temperature), 30.);
        session.press(at(450., 350.), REACH, 1);
        session.drag(at(500., 380.), Held::default());
        session.light(before, found);
        assert!(session.is_expecting());
        assert_eq!(session.doc().adjustments.get(Adjustment::Exposure), 0.);
        session.release();
        let moved = session.doc().layers[0].place;
        let lit = session.doc().adjustments;
        assert_eq!(lit.get(Adjustment::Exposure), 20.);
        assert_eq!(lit.get(Adjustment::Temperature), 30.);
        // The drag is one edit, the light another.
        session.undo();
        assert_eq!(session.doc().adjustments.get(Adjustment::Exposure), 0.);
        assert_eq!(session.doc().layers[0].place, moved);
    }

    #[test]
    fn knows_what_is_saved() {
        let mut session = session(Tool::Adjust);
        assert!(!session.is_unsaved() && !session.can_add());
        session.pick_look(Some(Look::ALL[0]));
        assert!(session.is_unsaved() && session.can_add());
        session.mark_saved(session.doc().clone(), false);
        assert!(!session.is_unsaved() && session.can_add());
        session.mark_saved(session.doc().clone(), true);
        assert!(!session.can_add());
        session.undo();
        assert!(!session.is_unsaved());
        session.redo();
        assert!(!session.is_unsaved());
    }
}
