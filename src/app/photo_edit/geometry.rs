//! Points, rectangles and the transforms that place a photo in its frame and a layer
//! over it.

/// A point, in pixels of the space it is given in.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub fn new(x: f32, y: f32) -> Self {
        Point { x, y }
    }

    pub fn distance(self, other: Point) -> f32 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    /// The point halfway to `other`.
    pub fn middle(self, other: Point) -> Point {
        Point::new((self.x + other.x) / 2., (self.y + other.y) / 2.)
    }
}

/// A rectangle by its top left corner and its size.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// `width × height` around the origin.
    pub fn centered(width: f32, height: f32) -> Self {
        Rect::new(-width / 2., -height / 2., width, height)
    }

    /// The smallest rectangle holding `points`; `None` without any.
    pub fn around(points: impl IntoIterator<Item = Point>) -> Option<Rect> {
        let mut points = points.into_iter();
        let first = points.next()?;
        let (mut from, mut to) = (first, first);
        for point in points {
            from = Point::new(from.x.min(point.x), from.y.min(point.y));
            to = Point::new(to.x.max(point.x), to.y.max(point.y));
        }
        Some(Rect::new(from.x, from.y, to.x - from.x, to.y - from.y))
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.width / 2., self.y + self.height / 2.)
    }

    /// Top left, top right, bottom right, bottom left.
    pub fn corners(self) -> [Point; 4] {
        [
            Point::new(self.x, self.y),
            Point::new(self.right(), self.y),
            Point::new(self.right(), self.bottom()),
            Point::new(self.x, self.bottom()),
        ]
    }

    /// Grown by `by` on every side.
    pub fn grown(self, by: f32) -> Rect {
        Rect::new(
            self.x - by,
            self.y - by,
            self.width + by * 2.,
            self.height + by * 2.,
        )
    }

    pub fn is_finite(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f32::is_finite)
    }

    pub fn contains(self, point: Point) -> bool {
        (self.x..=self.right()).contains(&point.x) && (self.y..=self.bottom()).contains(&point.y)
    }

    /// Shrunk and moved to hold in a `width × height` box at the origin, no smaller
    /// than `least` (unless the box is).
    pub fn within(self, width: f32, height: f32, least: f32) -> Rect {
        let w = self.width.clamp(least.min(width), width);
        let h = self.height.clamp(least.min(height), height);
        Rect::new(
            self.x.clamp(0., width - w),
            self.y.clamp(0., height - h),
            w,
            h,
        )
    }
}

/// A placement: mirrored left to right (or not) around the origin, then scaled, turned
/// by `angle` (radians, clockwise on a screen) and moved by `x`, `y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub mirror: bool,
    pub scale: f32,
    pub angle: f32,
    pub x: f32,
    pub y: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            mirror: false,
            scale: 1.,
            angle: 0.,
            x: 0.,
            y: 0.,
        }
    }
}

impl Transform {
    /// Moved by `x`, `y`, nothing else.
    pub fn at(x: f32, y: f32) -> Self {
        Transform {
            x,
            y,
            ..Default::default()
        }
    }

    pub fn apply(self, point: Point) -> Point {
        let (sin, cos) = self.angle.sin_cos();
        let x = if self.mirror { -point.x } else { point.x };
        Point::new(
            self.scale * (cos * x - sin * point.y) + self.x,
            self.scale * (sin * x + cos * point.y) + self.y,
        )
    }

    /// This one, then `next`.
    pub fn then(self, next: Transform) -> Transform {
        let moved = next.apply(Point::new(self.x, self.y));
        // Seen in the mirror, a turn goes the other way.
        let angle = if next.mirror { -self.angle } else { self.angle };
        Transform {
            mirror: self.mirror != next.mirror,
            scale: self.scale * next.scale,
            angle: normalized(next.angle + angle),
            x: moved.x,
            y: moved.y,
        }
    }

    /// What undoes it.
    pub fn inverse(self) -> Transform {
        let turned = Transform {
            mirror: self.mirror,
            scale: 1. / self.scale,
            angle: if self.mirror { self.angle } else { -self.angle },
            x: 0.,
            y: 0.,
        };
        let back = turned.apply(Point::new(self.x, self.y));
        Transform {
            x: -back.x,
            y: -back.y,
            ..turned
        }
    }
}

/// An angle in radians brought in `-π..=π`.
pub(super) fn normalized(angle: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let angle = angle.rem_euclid(TAU);
    if angle > PI { angle - TAU } else { angle }
}
