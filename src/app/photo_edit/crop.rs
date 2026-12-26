//! The crop's frame moved and resized by hand, free or of a fixed shape. All in the
//! pixels of the image under it.

use super::geometry::{Point, Rect};

/// The smallest frame: its shorter side.
const MIN_SIDE: f32 = 24.;

/// What the frame is resized by: dragged, the opposite corner or edge stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grip {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Top,
    Bottom,
    Left,
    Right,
}

impl Grip {
    /// The corners first.
    const ALL: [Grip; 8] = [
        Grip::TopLeft,
        Grip::TopRight,
        Grip::BottomLeft,
        Grip::BottomRight,
        Grip::Top,
        Grip::Bottom,
        Grip::Left,
        Grip::Right,
    ];

    /// Those of a frame: its corners, and its edges too when its shape is free.
    pub fn of(aspect: Option<f32>) -> impl Iterator<Item = Grip> {
        let count = if aspect.is_some() { 4 } else { 8 };
        Self::ALL.into_iter().take(count)
    }

    /// Where it is on the frame from its middle: -1 (left, top), 0 or 1.
    pub fn sides(self) -> (f32, f32) {
        match self {
            Grip::TopLeft => (-1., -1.),
            Grip::TopRight => (1., -1.),
            Grip::BottomLeft => (-1., 1.),
            Grip::BottomRight => (1., 1.),
            Grip::Top => (0., -1.),
            Grip::Bottom => (0., 1.),
            Grip::Left => (-1., 0.),
            Grip::Right => (1., 0.),
        }
    }
}

impl Rect {
    /// The largest frame of `aspect` (width over height) in an image: centered across,
    /// and a third of the way down when the image is taller, where faces usually are.
    pub fn largest(image: (f32, f32), aspect: f32) -> Rect {
        let (width, height) = if image.0 / image.1 > aspect {
            (image.1 * aspect, image.1)
        } else {
            (image.0, image.0 / aspect)
        };
        Rect::new(
            (image.0 - width) / 2.,
            (image.1 - height) / 3.,
            width,
            height,
        )
    }

    /// Moved by `dx`, `dy`, kept in the image.
    pub fn moved_in(self, dx: f32, dy: f32, image: (f32, f32)) -> Rect {
        Rect {
            x: (self.x + dx).clamp(0., (image.0 - self.width).max(0.)),
            y: (self.y + dy).clamp(0., (image.1 - self.height).max(0.)),
            ..self
        }
    }

    /// Resized by dragging `grip` to `to`, within the image and never too small to
    /// hold: the opposite corner or edge stays. With an `aspect`, a corner keeps it, the
    /// pointer's farther side leading; free, each side follows the pointer.
    pub fn dragged(self, grip: Grip, to: Point, aspect: Option<f32>, image: (f32, f32)) -> Rect {
        let (across, down) = grip.sides();
        let Some(aspect) = aspect else {
            let (x, width) = side_dragged(across, (self.x, self.width), to.x, image.0);
            let (y, height) = side_dragged(down, (self.y, self.height), to.y, image.1);
            return Rect::new(x, y, width, height);
        };
        if across == 0. || down == 0. {
            return self;
        }
        let (left, top) = (across < 0., down < 0.);
        // The corner that stays.
        let anchor_x = if left { self.right() } else { self.x };
        let anchor_y = if top { self.bottom() } else { self.y };
        let (dx, dy) = ((to.x - anchor_x) * across, (to.y - anchor_y) * down);
        let room_x = if left { anchor_x } else { image.0 - anchor_x };
        let room_y = if top { anchor_y } else { image.1 - anchor_y };
        let width = sized(dx.max(dy * aspect), room_x.min(room_y * aspect), aspect);
        let height = width / aspect;
        Rect::new(
            if left { anchor_x - width } else { anchor_x },
            if top { anchor_y - height } else { anchor_y },
            width,
            height,
        )
    }

    /// Scaled by `factor` around its middle, its shape kept, within the image.
    pub fn scaled_in(self, factor: f32, image: (f32, f32)) -> Rect {
        self.middle_sized(self.width * factor, self.width / self.height, image)
    }

    /// Of `aspect`, as large as it was and around the same middle, as far as the image
    /// goes: the largest there is when it was the whole image.
    pub fn shaped(self, aspect: f32, image: (f32, f32)) -> Rect {
        self.middle_sized((self.width * self.height * aspect).sqrt(), aspect, image)
    }

    fn middle_sized(self, width: f32, aspect: f32, image: (f32, f32)) -> Rect {
        let width = sized(width, image.0.min(image.1 * aspect), aspect);
        let height = width / aspect;
        let center = self.center();
        Rect::new(center.x - width / 2., center.y - height / 2., width, height)
            .moved_in(0., 0., image)
    }

    /// Where `grip` is on it.
    pub fn grip(self, grip: Grip) -> Point {
        let (across, down) = grip.sides();
        Point::new(
            self.x + self.width * (across + 1.) / 2.,
            self.y + self.height * (down + 1.) / 2.,
        )
    }
}

/// A frame's width: `wanted`, within `most` (the room there is) and no smaller than
/// [`MIN_SIDE`] on its shorter side (unless the room is smaller still).
fn sized(wanted: f32, most: f32, aspect: f32) -> f32 {
    let least = if aspect < 1. {
        MIN_SIDE
    } else {
        MIN_SIDE * aspect
    };
    wanted.max(least.min(most)).min(most)
}

/// A free frame's start and length along one side of an image `most` long, its `edge`
/// (-1 the start, 1 the end, 0 neither) dragged to `to`.
fn side_dragged(edge: f32, (start, length): (f32, f32), to: f32, most: f32) -> (f32, f32) {
    let end = start + length;
    let least = MIN_SIDE.min(length);
    if edge < 0. {
        let start = to.min(end - least).max(0.);
        (start, end - start)
    } else if edge > 0. {
        (start, to.max(start + least).min(most) - start)
    } else {
        (start, length)
    }
}

/// A frame being moved and resized over an image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cropper {
    image: (f32, f32),
    /// The shape it keeps, width over height; free when `None`.
    aspect: Option<f32>,
    frame: Rect,
    drag: Option<CropDrag>,
}

/// What of the frame is dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CropDrag {
    /// All of it, held at this offset from its top left.
    Frame {
        grab: Point,
    },
    Grip(Grip),
}

impl Cropper {
    pub fn new(image: (f32, f32), aspect: Option<f32>, frame: Rect) -> Self {
        Cropper {
            image,
            aspect,
            frame,
            drag: None,
        }
    }

    pub fn frame(&self) -> Rect {
        self.frame
    }

    pub fn grips(&self) -> impl Iterator<Item = Grip> {
        Grip::of(self.aspect)
    }

    pub fn drag(&self) -> Option<CropDrag> {
        self.drag
    }

    /// The closest grip within `reach` of `at`.
    pub fn grip_at(&self, at: Point, reach: f32) -> Option<Grip> {
        let away = |grip: Grip| {
            let spot = self.frame.grip(grip);
            (spot.x - at.x).abs().max((spot.y - at.y).abs())
        };
        self.grips()
            .filter(|grip| away(*grip) <= reach)
            .min_by(|a, b| away(*a).total_cmp(&away(*b)))
    }

    /// The pointer pressed at `at`, on `grip` if any: drags it, else the frame (brought
    /// under the pointer when pressed outside).
    pub fn press(&mut self, at: Point, grip: Option<Grip>) {
        self.drag = Some(match grip {
            Some(grip) => CropDrag::Grip(grip),
            None => {
                let frame = &mut self.frame;
                if !frame.contains(at) {
                    let middle = frame.center();
                    *frame = frame.moved_in(at.x - middle.x, at.y - middle.y, self.image);
                }
                let grab = Point::new(at.x - frame.x, at.y - frame.y);
                CropDrag::Frame { grab }
            }
        });
    }

    /// The pointer moved to `at`: whether it drags something.
    pub fn drag_to(&mut self, at: Point) -> bool {
        let (frame, image) = (self.frame, self.image);
        self.frame = match self.drag {
            None => return false,
            Some(CropDrag::Frame { grab }) => {
                frame.moved_in(at.x - grab.x - frame.x, at.y - grab.y - frame.y, image)
            }
            Some(CropDrag::Grip(grip)) => frame.dragged(grip, at, self.aspect, image),
        };
        true
    }

    /// The pointer let go: whether it dragged something.
    pub fn release(&mut self) -> bool {
        self.drag.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{Cropper, Grip, MIN_SIDE, Point, Rect};

    const IMAGE: (f32, f32) = (1000., 600.);
    const ASPECT: f32 = 0.8;

    fn frame(x: f32, y: f32, width: f32) -> Rect {
        Rect::new(x, y, width, width / ASPECT)
    }

    fn at(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn starts_as_the_largest_frame_that_fits() {
        // A wide image: as tall as it, centered across.
        assert_eq!(Rect::largest(IMAGE, ASPECT), frame(260., 0., 480.));
        // A tall image: as wide as it, a third of the way down.
        assert_eq!(Rect::largest((400., 800.), ASPECT), frame(0., 100., 400.));
    }

    #[test]
    fn moves_within_the_image() {
        let start = frame(100., 50., 400.);
        assert_eq!(start.moved_in(50., -20., IMAGE), frame(150., 30., 400.));
        assert_eq!(start.moved_in(-500., 500., IMAGE), frame(0., 100., 400.));
        assert_eq!(start.moved_in(900., -90., IMAGE), frame(600., 0., 400.));
    }

    #[test]
    fn a_corner_resizes_with_the_opposite_one_staying() {
        let start = frame(100., 50., 400.);
        let grown = start.dragged(Grip::BottomRight, at(560., 0.), Some(ASPECT), IMAGE);
        assert_eq!((grown.x, grown.y), (100., 50.));
        // The farther side leads, within the image's height.
        assert_eq!(grown.width, 440.);
        let tall = start.dragged(Grip::BottomRight, at(0., 900.), Some(ASPECT), IMAGE);
        assert_eq!((tall.height, tall.bottom()), (550., 600.));
        // The top left dragged in: the bottom right stays.
        let shrunk = start.dragged(Grip::TopLeft, at(300., 300.), Some(ASPECT), IMAGE);
        assert_eq!((shrunk.right(), shrunk.bottom()), (500., 550.));
        assert_eq!(shrunk.width, 200.);
        // Never smaller than its least, even dragged past the opposite corner.
        let least = start.dragged(Grip::TopLeft, at(900., 900.), Some(ASPECT), IMAGE);
        assert_eq!(least.width, MIN_SIDE);
    }

    #[test]
    fn a_free_frame_s_sides_follow_the_pointer_each_on_its_own() {
        let start = Rect::new(100., 50., 400., 300.);
        let corner = start.dragged(Grip::BottomRight, at(700., 200.), None, IMAGE);
        assert_eq!((corner.width, corner.height), (600., 150.));
        // An edge moves alone, within the image.
        let edge = start.dragged(Grip::Left, at(-50., 900.), None, IMAGE);
        assert_eq!((edge.x, edge.width), (0., 500.));
        assert_eq!((edge.y, edge.height), (50., 300.));
        // Never past the opposite one.
        let least = start.dragged(Grip::Top, at(0., 900.), None, IMAGE);
        assert_eq!((least.y, least.height), (350. - MIN_SIDE, MIN_SIDE));
    }

    #[test]
    fn takes_a_shape_around_its_middle_as_large_as_it_was() {
        let whole = Rect::new(0., 0., IMAGE.0, IMAGE.1);
        // The whole image: the largest there is.
        assert_eq!(whole.shaped(1., IMAGE).width, 600.);
        let square = Rect::new(400., 200., 400., 100.).shaped(1., IMAGE);
        assert_eq!(square, Rect::new(500., 150., 200., 200.));
    }

    #[test]
    fn scales_around_its_middle_within_the_image() {
        let start = frame(300., 100., 200.);
        // Its middle stays where it fits: here it moves up, to stay in the image.
        assert_eq!(start.scaled_in(2., IMAGE), frame(200., 0., 400.));
        assert_eq!(start.scaled_in(10., IMAGE).height, 600.);
    }

    #[test]
    fn a_press_outside_brings_the_frame() {
        let mut cropper = Cropper::new(IMAGE, None, Rect::new(0., 0., 200., 100.));
        assert_eq!(cropper.grip_at(at(205., 95.), 12.), Some(Grip::BottomRight));
        assert_eq!(cropper.grip_at(at(100., 50.), 12.), None);
        cropper.press(at(500., 300.), None);
        assert_eq!(cropper.frame(), Rect::new(400., 250., 200., 100.));
        assert!(cropper.drag_to(at(510., 320.)));
        assert_eq!(cropper.frame(), Rect::new(410., 270., 200., 100.));
        assert!(cropper.release());
        assert!(!cropper.drag_to(at(0., 0.)));
        // Held to a shape, only its corners resize it.
        let shaped = Cropper::new(IMAGE, Some(1.), Rect::new(0., 0., 100., 100.));
        assert_eq!(shaped.grip_at(at(50., 0.), 12.), None);
    }
}
