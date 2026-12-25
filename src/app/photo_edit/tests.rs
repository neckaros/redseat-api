use std::sync::Arc;

use super::geometry::{Point, Rect, Transform};
use super::*;
use crate::app::photos::{DecodedPhoto, PixelLayout, decode, image_size};

const RED: Color = Color::rgb(255, 0, 0);

/// A photo whose every pixel tells where it is: x in red, y in green.
fn photo(width: u32, height: u32) -> DecodedPhoto {
    let pixels = (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 77, 255]))
        .collect();
    DecodedPhoto::new(width, height, PixelLayout::Rgba, pixels).unwrap()
}

/// One of a single colour.
fn flat(width: u32, height: u32, color: [u8; 3]) -> DecodedPhoto {
    let [r, g, b] = color;
    let pixels = [r, g, b, 255].repeat(width as usize * height as usize);
    DecodedPhoto::new(width, height, PixelLayout::Rgba, pixels).unwrap()
}

/// Black and white columns, one pixel each: nothing survives of them once hidden.
fn stripes(width: u32, height: u32) -> DecodedPhoto {
    let pixels = (0..height)
        .flat_map(|_| (0..width).flat_map(|x| if x % 2 == 0 { [255; 4] } else { [0, 0, 0, 255] }))
        .collect();
    DecodedPhoto::new(width, height, PixelLayout::Rgba, pixels).unwrap()
}

fn export(photo: DecodedPhoto, doc: &PhotoDoc) -> DecodedPhoto {
    let out = Renderer::new(photo).export(doc);
    assert_eq!((out.width, out.height), doc.size(), "the size told");
    out
}

fn at(photo: &DecodedPhoto, x: u32, y: u32) -> [u8; 3] {
    let [r, g, b, a] = photo.pixel(x, y).unwrap();
    assert_eq!(a, 255);
    [r, g, b]
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

fn shape(form: Form, width: f32, height: f32) -> Shape {
    Shape {
        form,
        width,
        height,
        outline: None,
        fill: Some(Fill::Color(RED)),
        roundness: 0.,
    }
}

fn layer(kind: LayerKind, x: f32, y: f32) -> Layer {
    Layer::new(kind, Transform::at(x, y))
}

fn stroke(points: &[(f32, f32)], size: f32) -> Arc<Stroke> {
    Arc::new(Stroke {
        erase: false,
        color: RED,
        size,
        softness: 0.,
        points: points.iter().map(|(x, y)| Point::new(*x, *y)).collect(),
    })
}

// --- The frame ---------------------------------------------------------------------

#[test]
fn transforms_undo_themselves_and_follow_each_other() {
    let a = Transform {
        mirror: true,
        scale: 2.,
        angle: 0.7,
        x: 10.,
        y: -4.,
    };
    let b = Transform {
        mirror: true,
        scale: 0.3,
        angle: -2.,
        x: 1.,
        y: 8.,
    };
    let p = Point::new(3., 5.);
    let back = a.inverse().apply(a.apply(p));
    assert!(near(back.x, p.x) && near(back.y, p.y));
    let (one, two) = (a.then(b).apply(p), b.apply(a.apply(p)));
    assert!(near(one.x, two.x) && near(one.y, two.y));
}

#[test]
fn an_untouched_photo_comes_out_as_it_was() {
    let doc = PhotoDoc::new(200, 100);
    assert!(doc.is_untouched());
    assert_eq!(export(photo(200, 100), &doc), photo(200, 100));
}

#[test]
fn turns_and_flips_move_pixels_exactly() {
    let mut doc = PhotoDoc::new(200, 100);
    doc.turn(true);
    let out = export(photo(200, 100), &doc);
    assert_eq!((out.width, out.height), (100, 200));
    // The bottom left corner goes to the top left.
    assert_eq!(at(&out, 0, 0), [0, 99, 77]);
    assert_eq!(at(&out, 99, 199), [199, 0, 77]);
    doc.turn(false);
    assert!(doc.is_untouched());

    doc.flip_horizontally();
    let out = export(photo(200, 100), &doc);
    assert_eq!(at(&out, 0, 0), [199, 0, 77]);
    doc.flip_horizontally();
    doc.flip_vertically();
    let out = export(photo(200, 100), &doc);
    assert_eq!(at(&out, 0, 0), [0, 99, 77]);
    // Turned then flipped: what is seen is flipped, not the photo under it.
    doc.flip_vertically();
    doc.turn(true);
    doc.flip_horizontally();
    let out = export(photo(200, 100), &doc);
    assert_eq!(at(&out, 99, 0), [0, 99, 77]);
}

#[test]
fn a_crop_keeps_its_part_through_turns() {
    let mut doc = PhotoDoc::new(200, 100);
    doc.set_crop(Rect::new(20.3, 10., 50., 30.));
    assert_eq!(doc.crop(), Rect::new(20., 10., 50., 30.));
    let before = export(photo(200, 100), &doc);
    assert_eq!(at(&before, 0, 0), [20, 10, 77]);
    doc.turn(true);
    let turned = export(photo(200, 100), &doc);
    assert_eq!((turned.width, turned.height), (30, 50));
    assert_eq!(at(&turned, 29, 0), [20, 10, 77]);
    doc.flip_vertically();
    let flipped = export(photo(200, 100), &doc);
    assert_eq!(at(&flipped, 29, 49), [20, 10, 77]);
    // Never outside, never too small.
    doc.set_crop(Rect::new(-50., 190., 1000., 2.));
    assert_eq!(doc.crop(), Rect::new(0., 184., 100., LEAST_CROP));
    doc.reset_frame();
    assert!(doc.is_untouched());
}

#[test]
fn a_straightened_photo_covers_its_frame() {
    for degrees in [-45., -10., 3., 30.] {
        let mut doc = PhotoDoc::new(300, 200);
        doc.set_straighten(degrees);
        let placed = doc.placed().inverse();
        for corner in Rect::new(0., 0., 300., 200.).corners() {
            let p = placed.apply(corner);
            assert!((-0.01..=300.01).contains(&p.x) && (-0.01..=200.01).contains(&p.y));
        }
        let out = export(flat(300, 200, [9, 9, 9]), &doc);
        assert!(
            out.pixels
                .as_chunks()
                .0
                .iter()
                .all(|p| *p == [9, 9, 9, 255])
        );
    }
}

#[test]
fn layers_stay_on_what_they_mark() {
    let mut doc = PhotoDoc::new(200, 100);
    let mark = Point::new(30., 80.);
    let id = doc.add(layer(
        LayerKind::Shape(shape(Form::Ellipse, 10., 10.)),
        mark.x,
        mark.y,
    ));
    let on_photo = |doc: &PhotoDoc| {
        let center = doc.layer(id).unwrap().center().unwrap();
        doc.placed().inverse().apply(center)
    };
    doc.turn(true);
    doc.set_straighten(12.);
    doc.flip_horizontally();
    doc.turn(true);
    let p = on_photo(&doc);
    assert!(
        (p.x - mark.x).abs() < 0.1 && (p.y - mark.y).abs() < 0.1,
        "{p:?}"
    );
    // A text follows too, but stays upright and readable.
    let text = doc.add(layer(LayerKind::Text(Text::new("Hi", 10.)), 50., 50.));
    doc.flip_horizontally();
    let place = doc.layer(text).unwrap().place;
    assert!(!place.mirror && place.angle == 0.);
}

#[test]
fn a_border_goes_around_the_crop() {
    let mut doc = PhotoDoc::new(200, 100);
    doc.border = Some(Border {
        size: 0.1,
        color: RED,
    });
    let out = export(photo(200, 100), &doc);
    assert_eq!((out.width, out.height), (220, 120));
    assert_eq!(at(&out, 9, 60), [255, 0, 0]);
    assert_eq!(at(&out, 10, 10), [0, 0, 77]);
    assert_eq!(doc.picture(), Rect::new(-10., -10., 220., 120.));
}

#[test]
fn a_transparent_photo_is_laid_on_white() {
    let clear = DecodedPhoto::new(20, 20, PixelLayout::Bgra, [10, 20, 30, 0].repeat(400)).unwrap();
    assert_eq!(at(&export(clear, &PhotoDoc::new(20, 20)), 3, 3), [255; 3]);
}

// --- Light and colours -------------------------------------------------------------

fn graded(color: [u8; 3], adjustment: Adjustment, value: f32) -> [u8; 3] {
    let mut doc = PhotoDoc::new(40, 40);
    doc.adjustments.set(adjustment, value);
    at(&export(flat(40, 40, color), &doc), 20, 20)
}

#[test]
fn adjustments_do_what_they_say() {
    let light = |[r, g, b]: [u8; 3]| i32::from(r) + i32::from(g) + i32::from(b);
    let grey = [110; 3];
    assert!(light(graded(grey, Adjustment::Exposure, 50.)) > light(grey) + 60);
    assert!(light(graded(grey, Adjustment::Exposure, -50.)) < light(grey) - 60);
    assert!(light(graded([60; 3], Adjustment::Contrast, 60.)) < 180);
    assert!(light(graded([200; 3], Adjustment::Contrast, 60.)) > 600);
    assert!(light(graded([50; 3], Adjustment::Shadows, 80.)) > 150 + 40);
    assert!(light(graded([210; 3], Adjustment::Highlights, -80.)) < 630 - 30);
    let [r, _, b] = graded(grey, Adjustment::Temperature, 60.);
    assert!(r > 120 && b < 100);
    let [r, g, b] = graded([180, 90, 60], Adjustment::Saturation, -100.);
    assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1);
    // A grey stays grey whatever its light becomes.
    for adjustment in AdjustmentGroup::Light.adjustments() {
        let [r, g, b] = graded(grey, *adjustment, 70.);
        assert!(r == g && g == b, "{adjustment:?}");
    }
    // Black and white stay so with more contrast.
    assert_eq!(graded([0; 3], Adjustment::Contrast, 100.), [0; 3]);
    assert_eq!(graded([255; 3], Adjustment::Contrast, 100.), [255; 3]);
}

#[test]
fn values_stay_within_their_bounds() {
    let mut adjustments = Adjustments::default();
    adjustments.set(Adjustment::Sharpness, -30.);
    adjustments.set(Adjustment::Exposure, 400.);
    assert_eq!(adjustments.get(Adjustment::Sharpness), 0.);
    assert_eq!(adjustments.get(Adjustment::Exposure), 100.);
    let shown: usize = AdjustmentGroup::ALL
        .iter()
        .map(|g| g.adjustments().len())
        .sum();
    assert_eq!(shown, 14);
}

#[test]
fn a_vignette_darkens_the_corners_of_the_crop() {
    let mut doc = PhotoDoc::new(400, 200);
    doc.adjustments.set(Adjustment::Vignette, 80.);
    doc.set_crop(Rect::new(200., 0., 200., 200.));
    let out = export(flat(400, 200, [180; 3]), &doc);
    assert_eq!(at(&out, 100, 100), [180; 3]);
    assert!(at(&out, 1, 1)[0] < 100 && at(&out, 198, 198)[0] < 100);
}

#[test]
fn a_look_goes_with_its_strength() {
    let mut doc = PhotoDoc::new(40, 40);
    let color = [180, 90, 60];
    doc.look = Some((Look::Mono, 0.));
    assert_eq!(at(&export(flat(40, 40, color), &doc), 5, 5), color);
    doc.look = Some((Look::Mono, 1.));
    let [r, g, b] = at(&export(flat(40, 40, color), &doc), 5, 5);
    assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1);
    let previews = Renderer::new(photo(200, 100)).looks(&doc, 2000, PixelLayout::Rgba);
    assert_eq!(previews.len(), Look::ALL.len() + 1);
    assert!(
        previews
            .iter()
            .all(|p| p.photo.width * p.photo.height <= 2100)
    );
}

#[test]
fn auto_gives_a_dull_photo_its_light() {
    // From dark to middle grey only.
    let pixels: Vec<u8> = (0..100 * 100)
        .flat_map(|at| {
            let light = 40 + (at % 100) as u8;
            [light, light, light, 255]
        })
        .collect();
    let dull = DecodedPhoto::new(100, 100, PixelLayout::Rgba, pixels).unwrap();
    let mut doc = PhotoDoc::new(100, 100);
    doc.adjustments.set(Adjustment::Grain, 10.);
    let renderer = Renderer::new(dull.clone());
    doc.adjustments = renderer.auto(&doc);
    assert_eq!(doc.adjustments.get(Adjustment::Grain), 10.);
    doc.adjustments.set(Adjustment::Grain, 0.);
    let out = renderer.export(&doc);
    assert!(
        at(&out, 0, 0)[0] < 40 && at(&out, 99, 0)[0] > 160,
        "{:?}",
        doc.adjustments
    );
    // One colour has nothing to spread.
    let plain = Renderer::new(flat(50, 50, [90; 3])).auto(&PhotoDoc::new(50, 50));
    assert!(plain.is_neutral());
}

// --- Layers ------------------------------------------------------------------------

#[test]
fn shapes_are_filled_and_outlined() {
    let mut doc = PhotoDoc::new(200, 100);
    let blue = Color::rgb(0, 0, 255);
    let mut boxed = shape(Form::Rectangle, 60., 40.);
    boxed.outline = Some(Outline {
        color: blue,
        size: 6.,
        softness: 0.,
    });
    doc.add(layer(LayerKind::Shape(boxed), 60., 50.));
    doc.add(layer(
        LayerKind::Shape(shape(Form::Ellipse, 40., 40.)),
        150.,
        50.,
    ));
    let out = export(flat(200, 100, [9; 3]), &doc);
    assert_eq!(at(&out, 60, 50), [255, 0, 0]);
    assert_eq!(at(&out, 30, 50), [0, 0, 255]);
    assert_eq!(at(&out, 25, 50), [9; 3]);
    assert_eq!(at(&out, 150, 50), [255, 0, 0]);
    // The corner of the circle's box is outside of it.
    assert_eq!(at(&out, 132, 32), [9; 3]);
}

#[test]
fn an_arrow_points_where_it_ends() {
    let drawn = Shape {
        fill: None,
        outline: Some(Outline {
            color: RED,
            size: 6.,
            softness: 0.,
        }),
        ..shape(Form::Arrow, 0., 0.)
    };
    let (arrow, place) = drawn.between(Point::new(20., 50.), Point::new(180., 50.), false, false);
    assert!(near(arrow.width, 160.));
    let mut doc = PhotoDoc::new(200, 100);
    doc.add(Layer::new(LayerKind::Shape(arrow), place));
    let out = export(flat(200, 100, [9; 3]), &doc);
    assert_eq!(at(&out, 60, 50), [255, 0, 0]);
    assert_eq!(at(&out, 60, 58), [9; 3]);
    // Its head is wider than its line, and at its end.
    assert_eq!(at(&out, 159, 58), [255, 0, 0]);
    assert_eq!(at(&out, 175, 50), [255, 0, 0]);
    assert_eq!(at(&out, 22, 58), [9; 3]);
}

#[test]
fn a_shape_is_drawn_from_a_drag() {
    let (a, b) = (Point::new(50., 60.), Point::new(20., 100.));
    let (free, place) = shape(Form::Rectangle, 0., 0.).between(a, b, false, false);
    assert_eq!((free.width, free.height), (30., 40.));
    assert_eq!((place.x, place.y), (35., 80.));
    let (square, place) = shape(Form::Rectangle, 0., 0.).between(a, b, true, true);
    assert_eq!((square.width, square.height), (80., 80.));
    assert_eq!((place.x, place.y), (50., 60.));
    let (_, place) = shape(Form::Line, 0., 0.).between(a, Point::new(90., 63.), true, false);
    assert_eq!(place.angle, 0.);
}

#[test]
fn what_is_hidden_cannot_be_read_back() {
    for kind in EffectKind::ALL {
        let mut doc = PhotoDoc::new(200, 100);
        let effect = Effect { kind, amount: 12. };
        let mut hidden = shape(Form::Rectangle, 80., 60.);
        hidden.fill = Some(Fill::Effect(effect));
        doc.add(layer(LayerKind::Shape(hidden), 60., 50.));
        let drawing = Drawing {
            effect: Some(effect),
            strokes: vec![stroke(&[(150., 30.), (150., 70.)], 30.)],
        };
        doc.add(layer(LayerKind::Drawing(drawing), 0., 0.));
        let out = export(stripes(200, 100), &doc);
        for (x, y) in [(40, 50), (41, 50), (80, 40), (81, 40), (150, 50), (151, 50)] {
            let [r, ..] = at(&out, x, y);
            assert!((115..=140).contains(&r), "{kind:?} at {x}, {y}: {r}");
        }
        assert_eq!(at(&out, 10, 50), [255; 3]);
        assert_eq!(at(&out, 11, 50), [0; 3]);
    }
}

#[test]
fn strokes_do_not_add_up_and_can_be_erased() {
    let mut half = (*stroke(&[(20., 50.), (180., 50.), (20., 50.)], 20.)).clone();
    half.color.a = 128;
    let rubber = Stroke {
        erase: true,
        ..(*stroke(&[(100., 0.), (100., 100.)], 20.)).clone()
    };
    let mut doc = PhotoDoc::new(200, 100);
    let drawing = Drawing {
        effect: None,
        strokes: vec![Arc::new(half), Arc::new(rubber)],
    };
    let id = doc.add(layer(LayerKind::Drawing(drawing), 0., 0.));
    let out = export(flat(200, 100, [0; 3]), &doc);
    let [r, g, b] = at(&out, 50, 50);
    assert!((126..=130).contains(&r) && g == 0 && b == 0, "{r}");
    assert_eq!(at(&out, 100, 50), [0; 3]);
    // Picked where it is drawn only.
    assert_eq!(doc.layer_at(Point::new(50., 50.), 0.), Some(id));
    assert_eq!(doc.layer_at(Point::new(100., 50.), 0.), None);
    assert_eq!(doc.layer_at(Point::new(50., 80.), 0.), None);
}

#[test]
fn a_soft_brush_fades() {
    let mut soft = (*stroke(&[(20., 50.), (180., 50.)], 40.)).clone();
    soft.softness = 1.;
    let mut doc = PhotoDoc::new(200, 100);
    let drawing = Drawing {
        effect: None,
        strokes: vec![Arc::new(soft)],
    };
    doc.add(layer(LayerKind::Drawing(drawing), 0., 0.));
    let out = export(flat(200, 100, [0; 3]), &doc);
    let across: Vec<u8> = (50..72).map(|y| at(&out, 100, y)[0]).collect();
    assert!(across[0] > 245 && across[10] > 60 && across[10] < 200 && across[21] == 0);
    assert!(across.is_sorted_by(|a, b| a >= b));
}

#[test]
fn an_image_is_laid_with_its_alpha() {
    let mut mark = flat(40, 20, [0, 200, 0]);
    for pixel in mark.pixels.as_chunks_mut::<4>().0.iter_mut().take(400) {
        pixel[3] = 0;
    }
    let mut doc = PhotoDoc::new(200, 100);
    let image = ImageLayer {
        name: "logo.png".into(),
        image: Picture(Arc::new(mark.into_layout(PixelLayout::Bgra))),
    };
    let mut over = layer(LayerKind::Image(image), 100., 50.);
    over.place.scale = 2.;
    over.opacity = 0.5;
    assert_eq!(over.label(), "logo.png");
    doc.add(over);
    let out = export(flat(200, 100, [0; 3]), &doc);
    assert_eq!(at(&out, 100, 40), [0; 3]);
    assert!(at(&out, 100, 62)[1].abs_diff(100) <= 1);
    assert_eq!(at(&out, 20, 62), [0; 3]);
}

#[test]
fn a_text_has_its_box_and_its_letters() {
    let mut text = Text::new("Hello\nyou", 30.);
    text.shadow = false;
    text.background = Some(Color::rgb(0, 0, 255));
    let long = text.clone();
    let one = Text::new("Hello", 30.);
    let (width, height) = (long.box_size.0, long.box_size.1);
    assert!(height > one.box_size.1 * 1.7 && near(width, one.box_size.0));
    let mut doc = PhotoDoc::new(300, 200);
    doc.add(layer(LayerKind::Text(text), 150., 100.));
    let out = export(flat(300, 200, [0; 3]), &doc);
    assert_eq!(at(&out, 150 + (width / 2.) as u32 - 3, 100), [0, 0, 255]);
    assert_eq!(at(&out, 5, 5), [0; 3]);
    // Without a font on the machine there is nothing to draw.
    if !font_families().is_empty() {
        let white = out
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[..3] == [255; 3]);
        assert!(white.count() > 100);
    }
}

#[test]
fn handles_resize_and_turn() {
    let boxed = layer(
        LayerKind::Shape(shape(Form::Rectangle, 40., 20.)),
        100.,
        50.,
    );
    let size = |layer: &Layer| layer.bounds().map(|b| (b.width, b.height)).unwrap();
    // A corner: the opposite one stays.
    let pulled = boxed
        .clone()
        .dragged(Handle::BottomRight, Point::new(160., 80.), false);
    assert_eq!(size(&pulled), (80., 40.));
    assert_eq!(pulled.corners().unwrap()[0], Point::new(80., 40.));
    let kept = boxed
        .clone()
        .dragged(Handle::BottomRight, Point::new(160., 45.), true);
    assert_eq!(size(&kept), (80., 40.));
    // An edge: one side only.
    let wide = boxed
        .clone()
        .dragged(Handle::Left, Point::new(60., 0.), false);
    assert_eq!(size(&wide), (60., 20.));
    assert_eq!(wide.corners().unwrap()[1], Point::new(120., 40.));
    // Past the other side, it is as small as it can be, never turned over.
    let least = boxed
        .clone()
        .dragged(Handle::Left, Point::new(400., 0.), false);
    assert_eq!(size(&least).0, 4.);
    // The handle above, brought to the right: a quarter turn, its middle staying.
    let turned = boxed
        .clone()
        .dragged(Handle::Turn, Point::new(180., 51.), false);
    assert!(near(turned.place.angle, std::f32::consts::FRAC_PI_2));
    assert!(near(turned.center().unwrap().x, 100.));
    let handle = turned.handle_at(Handle::Turn, 30.).unwrap();
    assert!(near(handle.x, 140.) && near(handle.y, 50.), "{handle:?}");

    // An image keeps its shape.
    let image = ImageLayer {
        name: String::new(),
        image: Picture(Arc::new(flat(40, 20, [0; 3]))),
    };
    let image = layer(LayerKind::Image(image), 100., 50.);
    let pulled = image.dragged(Handle::BottomRight, Point::new(160., 80.), false);
    assert!(near(pulled.place.scale, 2.));
    assert!(near(pulled.corners().unwrap()[0].x, 80.));

    // A line's ends move on their own.
    let (line, place) =
        shape(Form::Line, 0., 0.).between(Point::new(10., 10.), Point::new(50., 10.), false, false);
    let line = Layer::new(LayerKind::Shape(line), place);
    let moved = line
        .clone()
        .dragged(Handle::Start, Point::new(50., 60.), false);
    let (start, end) = (
        moved.handle_at(Handle::Start, 0.).unwrap(),
        moved.handle_at(Handle::End, 0.).unwrap(),
    );
    assert!(near(start.x, 50.) && near(start.y, 60.), "{start:?}");
    assert!(near(end.x, 50.) && near(end.y, 10.), "{end:?}");
}

#[test]
fn a_moved_layer_is_held_to_the_middle() {
    let mut doc = PhotoDoc::new(200, 100);
    doc.add(layer(
        LayerKind::Shape(shape(Form::Rectangle, 20., 20.)),
        40.,
        20.,
    ));
    let mut moving = layer(LayerKind::Shape(shape(Form::Rectangle, 40., 20.)), 97., 23.);
    moving.id = 99;
    let (held, guides) = doc.snapped(moving.clone(), 5.);
    assert_eq!((held.place.x, held.place.y), (100., 20.));
    assert_eq!(guides, [Guide::Vertical(100.), Guide::Horizontal(20.)]);
    let (free, guides) = doc.snapped(moving.moved(-20., 10.), 1.);
    assert_eq!((free.place.x, free.place.y), (77., 33.));
    assert!(guides.is_empty());
}

#[test]
fn layers_are_ordered_and_copied() {
    let mut doc = PhotoDoc::new(1000, 1000);
    let a = doc.add(layer(
        LayerKind::Shape(shape(Form::Rectangle, 20., 20.)),
        40.,
        20.,
    ));
    let b = doc.add(layer(
        LayerKind::Shape(shape(Form::Ellipse, 20., 20.)),
        40.,
        20.,
    ));
    let order = |doc: &PhotoDoc| doc.layers.iter().map(|l| l.id).collect::<Vec<_>>();
    assert_eq!(doc.layer_at(Point::new(40., 20.), 0.), Some(b));
    doc.raise(a, true);
    doc.raise(a, true);
    assert_eq!(order(&doc), [b, a]);
    let copy = doc.duplicate(b).unwrap();
    assert_eq!(order(&doc), [b, copy, a]);
    assert_eq!(doc.layer(copy).unwrap().place.x, 60.);
    doc.remove(b);
    doc.raise(copy, false);
    assert_eq!(order(&doc), [copy, a]);
}

// --- What is kept between draws ----------------------------------------------------

#[test]
fn a_draw_after_others_is_the_same_as_a_first_one() {
    // One for each size and view, or nothing one keeps would be of use to the next draw.
    let views = [
        (View::Picture, u64::MAX),
        (View::Picture, 9000),
        (View::Frame, 9000),
    ];
    let mut kept = views.map(|_| Renderer::new(photo(240, 160)));
    let mut doc = PhotoDoc::new(240, 160);
    let check = |kept: &mut [Renderer; 3], doc: &PhotoDoc| {
        for ((view, most), kept) in views.into_iter().zip(kept) {
            let one = kept.render(doc, view, most, PixelLayout::Rgba);
            // Drawn a second time with nothing changed.
            assert_eq!(one, kept.render(doc, view, most, PixelLayout::Rgba));
            let new = kept.sibling().render(doc, view, most, PixelLayout::Rgba);
            assert!(one == new, "{view:?} {most}");
        }
    };
    check(&mut kept, &doc);
    let drawing = Drawing {
        effect: None,
        strokes: vec![stroke(&[(20., 50.), (80., 60.)], 9.)],
    };
    let drawn = doc.add(layer(LayerKind::Drawing(drawing), 0., 0.));
    check(&mut kept, &doc);
    let hidden = Shape {
        fill: Some(Fill::Effect(Effect {
            kind: EffectKind::Mosaic,
            amount: 8.,
        })),
        ..shape(Form::Rectangle, 50., 50.)
    };
    let boxed = doc.add(layer(LayerKind::Shape(hidden), 60., 60.));
    check(&mut kept, &doc);
    for step in 0..3 {
        doc.layer_mut(boxed).unwrap().place.x += 7.;
        check(&mut kept, &doc);
        if let LayerKind::Drawing(drawing) = &mut doc.layer_mut(drawn).unwrap().kind {
            let y = 20. * step as f32;
            drawing.strokes.push(stroke(&[(100., y), (180., 60.)], 9.));
        }
        check(&mut kept, &doc);
    }
    if let LayerKind::Drawing(drawing) = &mut doc.layer_mut(drawn).unwrap().kind {
        drawing.strokes.remove(1);
    }
    check(&mut kept, &doc);
    doc.adjustments.set(Adjustment::Exposure, 20.);
    check(&mut kept, &doc);
    doc.adjustments.set(Adjustment::Clarity, 40.);
    doc.raise(drawn, true);
    check(&mut kept, &doc);
    doc.layer_mut(boxed).unwrap().hidden = true;
    doc.set_crop(Rect::new(10., 10., 120., 90.));
    check(&mut kept, &doc);
    doc.remove(drawn);
    doc.set_straighten(5.);
    check(&mut kept, &doc);
}

#[test]
fn edits_are_undone_one_gesture_at_a_time() {
    let mut editor = Editor::new(PhotoDoc::new(200, 100));
    let exposure = |editor: &Editor| editor.doc().adjustments.get(Adjustment::Exposure);
    for value in [5., 10., 15.] {
        editor.drag("exposure", |doc| {
            doc.adjustments.set(Adjustment::Exposure, value)
        });
    }
    editor.settle();
    editor.drag("exposure", |doc| {
        doc.adjustments.set(Adjustment::Exposure, 40.)
    });
    editor.edit(|doc| doc.turn(true));
    assert_eq!(editor.doc().frame(), (100., 200.));
    editor.undo();
    assert_eq!(
        (editor.doc().frame(), exposure(&editor)),
        ((200., 100.), 40.)
    );
    editor.undo();
    assert_eq!(exposure(&editor), 15.);
    editor.undo();
    assert!(!editor.can_undo() && editor.doc().is_untouched());
    editor.redo();
    assert_eq!(exposure(&editor), 15.);
    // A new edit leaves nothing to redo; one that changes nothing is not one.
    editor.edit(|doc| doc.adjustments.set(Adjustment::Exposure, 15.));
    assert!(editor.can_redo());
    editor.edit(|doc| doc.adjustments.set(Adjustment::Exposure, 1.));
    assert!(!editor.can_redo());
    // A drag that came back where it started neither.
    editor.drag("turn", |doc| doc.set_straighten(5.));
    editor.drag("turn", |doc| doc.set_straighten(0.));
    editor.settle();
    editor.undo();
    assert_eq!(exposure(&editor), 15.);
}

#[test]
fn a_gesture_given_up_leaves_no_trace() {
    let mut editor = Editor::new(PhotoDoc::new(200, 100));
    editor.edit(|doc| doc.set_straighten(5.));
    editor.drag("turn", |doc| doc.set_straighten(9.));
    editor.drag("turn", |doc| doc.set_straighten(12.));
    editor.cancel();
    assert_eq!(editor.doc().straighten(), 5.);
    editor.undo();
    assert!(editor.doc().is_untouched());
    // Nothing under way, or nothing changed by it: the last edit stays.
    editor.edit(|doc| doc.set_straighten(5.));
    editor.cancel();
    editor.drag("turn", |doc| doc.set_straighten(5.));
    editor.cancel();
    assert_eq!(editor.doc().straighten(), 5.);
    // What was undone before it can still be redone, once it is given up.
    editor.undo();
    editor.drag("turn", |doc| doc.set_straighten(9.));
    assert!(editor.can_undo() && !editor.can_redo());
    editor.cancel();
    assert!(!editor.can_undo() && editor.can_redo());
    editor.redo();
    assert_eq!(editor.doc().straighten(), 5.);
}

#[test]
fn a_border_counts_in_the_pixels_drawn() {
    let mut doc = PhotoDoc::new(1000, 1000);
    doc.border = Some(Border {
        size: 0.5,
        color: Color::WHITE,
    });
    let mut renderer = Renderer::new(photo(1000, 1000));
    let drawn = renderer.render(&doc, View::Picture, 250_000, PixelLayout::Rgba);
    assert_eq!((drawn.width, drawn.height), (500, 500));
    let whole = renderer.export(&doc);
    assert_eq!((whole.width, whole.height), (2000, 2000));
}

// --- The file ----------------------------------------------------------------------

#[test]
fn the_file_keeps_a_few_infos() {
    use image::ImageDecoder as _;

    let infos = PhotoInfos {
        taken: Some(1_700_000_000_123),
        utc_offset: 3600,
        position: Some((-48.8584, 2.2945)),
        camera: Some("Maker One".into()),
        exposure: Some("1/250".into()),
        f_number: Some(1.8),
        iso: Some(100),
        focal: Some(26),
    };
    let edited = EditedPhoto::new(photo(200, 100), &infos).unwrap();
    assert_eq!((edited.width, edited.height), (200, 100));
    assert_eq!(image_size(&edited.jpeg), Some((200, 100)));
    let again = decode(&edited.jpeg, &SOURCE).unwrap();
    assert_eq!((again.width, again.height), (200, 100));

    let reader = std::io::Cursor::new(&edited.jpeg);
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(reader).unwrap();
    let exif = decoder.exif_metadata().unwrap().unwrap();
    let text = String::from_utf8_lossy(&exif);
    // In the time zone given.
    assert!(text.contains("2023:11:14 23:13:20\0") && text.contains("+01:00\0"));
    assert!(text.contains("Maker One\0"));
    let word = |at: usize| u16::from_le_bytes([exif[at], exif[at + 1]]);
    let long = |at: usize| u32::from_le_bytes(exif[at..at + 4].try_into().unwrap());
    let field = |block: usize, tag: u16| {
        let fields = (0..word(block) as usize).map(|i| block + 2 + i * 12);
        let tags: Vec<u16> = fields.clone().map(word).collect();
        assert!(tags.is_sorted(), "{tags:x?}");
        fields.into_iter().find(|at| word(*at) == tag).unwrap() + 8
    };
    let (shot, gps) = (
        long(field(8, 0x8769)) as usize,
        long(field(8, 0x8825)) as usize,
    );
    assert_eq!(word(field(shot, 0x8827)), 100);
    let exposure = long(field(shot, 0x829A)) as usize;
    assert_eq!((long(exposure), long(exposure + 4)), (1, 250));
    assert_eq!(exif[field(gps, 1)], b'S');
    let lat = long(field(gps, 2)) as usize;
    assert_eq!((long(lat), long(lat + 8)), (48, 51));

    // Nothing known: still a photo.
    let bare = EditedPhoto::new(photo(20, 20), &PhotoInfos::default()).unwrap();
    assert!(decode(&bare.jpeg, &SOURCE).is_ok());
}

/// Draws a sample of everything to `PHOTO_EDIT_SAMPLE` (a folder), with the times it
/// takes on 24 MP: `cargo test --release photo_edit::tests::sample -- --ignored --nocapture`.
#[test]
#[ignore = "for a person to look at"]
fn sample() {
    use std::time::Instant;

    let folder = std::path::PathBuf::from(std::env::var("PHOTO_EDIT_SAMPLE").unwrap());
    let (width, height) = (6000u32, 4000u32);
    let pixels: Vec<u8> = (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                let (fx, fy) = (x as f32 / width as f32, y as f32 / height as f32);
                let wave = ((fx * 40.).sin() * (fy * 30.).cos() * 30.) as i32;
                let c = |v: f32| ((v * 200.) as i32 + 20 + wave).clamp(0, 255) as u8;
                [c(fx), c(1. - fy), c((fx + fy) / 2.), 255]
            })
        })
        .collect();
    let photo = DecodedPhoto::new(width, height, PixelLayout::Rgba, pixels).unwrap();
    let time = |name: &str, since: Instant| println!("{name}: {:?}", since.elapsed());

    let start = Instant::now();
    let mut renderer = Renderer::new(photo);
    time("new", start);
    let mut doc = PhotoDoc::new(width, height);
    let unit = doc.unit();
    let mut most = |name: &str, doc: &PhotoDoc| {
        let start = Instant::now();
        renderer.render(doc, View::Picture, 2_000_000, PixelLayout::Bgra);
        time(name, start);
    };
    most("2 MP, plain", &doc);
    doc.adjustments.set(Adjustment::Exposure, 10.);
    doc.adjustments.set(Adjustment::Vignette, 50.);
    most("2 MP, light", &doc);
    doc.adjustments.set(Adjustment::Clarity, 30.);
    most("2 MP, clarity", &doc);
    let points: Vec<(f32, f32)> = (0..400)
        .map(|i| (1000. + i as f32 * 8., 3200. + (i as f32 / 20.).sin() * 300.))
        .collect();
    let mut soft = (*stroke(&points, 60. * unit)).clone();
    soft.softness = 0.5;
    let drawing = Drawing {
        effect: None,
        strokes: vec![Arc::new(soft)],
    };
    doc.add(layer(LayerKind::Drawing(drawing), 0., 0.));
    most("2 MP, a stroke", &doc);
    for (at, kind) in EffectKind::ALL.into_iter().enumerate() {
        let hidden = Shape {
            fill: Some(Fill::Effect(Effect {
                kind,
                amount: 12. * unit,
            })),
            outline: Some(Outline {
                color: Color::WHITE,
                size: 5. * unit,
                softness: 0.,
            }),
            roundness: 0.3,
            ..shape(Form::Rectangle, 1200., 800.)
        };
        let id = doc.add(layer(
            LayerKind::Shape(hidden),
            1200. + 1600. * at as f32,
            900.,
        ));
        most("2 MP, an effect", &doc);
        doc.layer_mut(id).unwrap().place.angle = 0.2;
        most("2 MP, an effect moved", &doc);
    }
    let arrow = Shape {
        fill: None,
        outline: Some(Outline {
            color: SWATCHES[2],
            size: 10. * unit,
            softness: 0.,
        }),
        ..shape(Form::Arrow, 0., 0.)
    };
    let (arrow, place) = arrow.between(
        Point::new(5400., 2600.),
        Point::new(4300., 1700.),
        false,
        false,
    );
    doc.add(Layer::new(LayerKind::Shape(arrow), place));
    let start = Instant::now();
    let mut text = Text::new("Summer 2026 ☀️\nمرحبا · 你好", 60. * unit);
    time("fonts", start);
    text.background = None;
    let mut over = layer(LayerKind::Text(text), 3000., 2200.);
    over.place.angle = -0.1;
    doc.add(over);
    most("2 MP, a text", &doc);
    doc.look = Some((Look::Film, 1.));
    doc.set_straighten(4.);
    most("2 MP, turned", &doc);
    doc.border = Some(Border {
        size: 0.04,
        color: Color::WHITE,
    });
    let start = Instant::now();
    let out = renderer.export(&doc);
    time("export", start);
    let start = Instant::now();
    let edited = EditedPhoto::new(out, &PhotoInfos::default()).unwrap();
    time("jpeg", start);
    std::fs::write(folder.join("sample.jpg"), edited.jpeg).unwrap();
    for preview in renderer.looks(&doc, 60_000, PixelLayout::Rgba) {
        let name = preview.look.map_or("None", Look::label);
        let jpeg = crate::app::photos::encode_jpeg(&preview.photo, 90).unwrap();
        std::fs::write(folder.join(format!("look-{name}.jpg")), jpeg).unwrap();
    }
}

// --- What makes no sense -----------------------------------------------------------

#[test]
fn what_is_no_number_changes_nothing() {
    let mut doc = PhotoDoc::new(100, 80);
    doc.add(layer(
        LayerKind::Shape(shape(Form::Rectangle, 20., 20.)),
        40.,
        20.,
    ));
    let before = doc.clone();
    for value in [f32::NAN, f32::INFINITY] {
        doc.set_straighten(value);
        doc.set_crop(Rect::new(0., value, 50., 50.));
        doc.set_crop(Rect::new(0., 0., value, 50.));
        doc.adjustments.set(Adjustment::Exposure, value);
    }
    assert_eq!(doc, before);
    // However wide it is asked, a border is no wider than the crop.
    for (size, width) in [(f32::NAN, 100), (f32::INFINITY, 260), (1e9, 260)] {
        let color = Color::BLACK;
        doc.border = Some(Border { size, color });
        assert_eq!(doc.size().0, width);
    }
}

#[test]
fn a_layer_added_then_removed_leaves_nothing_to_undo() {
    let mut editor = Editor::new(PhotoDoc::new(100, 80));
    editor.drag("text", |doc| {
        let id = doc.add(layer(
            LayerKind::Shape(shape(Form::Rectangle, 20., 20.)),
            0.,
            0.,
        ));
        doc.remove(id);
    });
    editor.settle();
    assert!(!editor.can_undo());
}

#[test]
fn nothing_to_draw_is_drawn_as_nothing() {
    let empty = |width, height| DecodedPhoto {
        width,
        height,
        layout: PixelLayout::Rgba,
        pixels: Vec::new(),
    };
    // A photo without a pixel, and no pixel asked.
    let mut renderer = Renderer::new(empty(0, 0));
    let doc = PhotoDoc::new(0, 0);
    renderer.render(&doc, View::Picture, 0, PixelLayout::Rgba);
    renderer.export(&doc);

    let mut renderer = Renderer::new(photo(60, 40));
    let mut doc = PhotoDoc::new(60, 40);
    let plain = renderer.render(&doc, View::Picture, u64::MAX, PixelLayout::Rgba);
    let one = renderer.render(&doc, View::Picture, 0, PixelLayout::Rgba);
    assert_eq!((one.width, one.height), (1, 1));
    // An image without a pixel, a line and a stroke without a width.
    doc.add(layer(
        LayerKind::Image(ImageLayer {
            name: "Logo".into(),
            image: Picture(Arc::new(empty(0, 5))),
        }),
        30.,
        20.,
    ));
    let line = Shape {
        fill: None,
        outline: Some(Outline {
            size: 0.,
            color: Color::BLACK,
            softness: 0.,
        }),
        ..shape(Form::Line, 40., 0.)
    };
    doc.add(layer(LayerKind::Shape(line), 30., 20.));
    let drawing = Drawing {
        effect: None,
        strokes: vec![stroke(&[(5., 5.), (50., 30.)], 0.)],
    };
    doc.add(layer(LayerKind::Drawing(drawing), 0., 0.));
    assert!(plain == renderer.render(&doc, View::Picture, u64::MAX, PixelLayout::Rgba));
}

#[test]
fn an_arrow_of_no_length_is_a_dot() {
    let mut renderer = Renderer::new(photo(60, 40));
    let mut doc = PhotoDoc::new(60, 40);
    let plain = renderer.render(&doc, View::Picture, u64::MAX, PixelLayout::Rgba);
    let arrow = Shape {
        fill: None,
        outline: Some(Outline {
            size: 4.,
            color: Color::BLACK,
            softness: 0.,
        }),
        ..shape(Form::Arrow, 0., 0.)
    };
    doc.add(layer(LayerKind::Shape(arrow), 30., 20.));
    let drawn = renderer.render(&doc, View::Picture, u64::MAX, PixelLayout::Rgba);
    let changed = (plain.pixels.chunks(4).zip(drawn.pixels.chunks(4)))
        .filter(|(a, b)| a != b)
        .count();
    assert!((8..=21).contains(&changed), "{changed}");
}

#[test]
fn infos_that_make_no_sense_are_left_out() {
    let exif = |infos: PhotoInfos| infos.exif();
    let none = exif(PhotoInfos::default());
    let odd = PhotoInfos {
        // The year -5000.
        taken: Some(-220_000_000_000_000),
        f_number: Some(f64::NAN),
        exposure: Some("0/10".into()),
        camera: Some("  ".into()),
        ..PhotoInfos::default()
    };
    assert_eq!(exif(odd), none);
    for (exposure, f_number) in [("inf", 0.), ("-1", -2.), ("NaN", f64::INFINITY)] {
        let odd = PhotoInfos {
            exposure: Some(exposure.into()),
            f_number: Some(f_number),
            ..PhotoInfos::default()
        };
        assert_eq!(exif(odd), none, "{exposure}");
    }
    // A very short one is kept, and a very long name does not lose the rest.
    let short = exif(PhotoInfos {
        exposure: Some("0.000125".into()),
        camera: Some("a".repeat(100_000)),
        ..PhotoInfos::default()
    });
    let value = [125u32.to_le_bytes(), 1_000_000u32.to_le_bytes()].concat();
    assert!(short.windows(8).any(|part| part == value));
    assert!(short.len() < 1000);
}
