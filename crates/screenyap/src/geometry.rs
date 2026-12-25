//! Positions and rectangles in desktop coordinates.
//!
//! The overlay reports positions in its own desktop coordinates, which window areas and monitor
//! areas are given in too.

/// A position in desktop coordinates, or in video pixels where stated.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// An axis-aligned rectangle with its origin at the top left.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    /// The smallest rectangle containing both points; it has no area when they share a
    /// coordinate.
    #[must_use]
    pub fn spanning(a: Point, b: Point) -> Rect {
        Rect {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            width: (a.x - b.x).abs(),
            height: (a.y - b.y).abs(),
        }
    }

    /// The smallest rectangle containing this one and `point`.
    #[must_use]
    pub fn including(&self, point: Point) -> Rect {
        let right = (self.x + self.width).max(point.x);
        let bottom = (self.y + self.height).max(point.y);
        let x = self.x.min(point.x);
        let y = self.y.min(point.y);
        Rect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }

    #[must_use]
    pub fn area(&self) -> f64 {
        self.width * self.height
    }

    /// This rectangle with `margin` added on every side.
    #[must_use]
    pub fn grown(&self, margin: f64) -> Rect {
        Rect {
            x: self.x - margin,
            y: self.y - margin,
            width: self.width + 2.0 * margin,
            height: self.height + 2.0 * margin,
        }
    }

    /// The smallest rectangle holding both.
    #[must_use]
    pub fn union(&self, other: &Rect) -> Rect {
        Rect::spanning(
            Point {
                x: self.x.min(other.x),
                y: self.y.min(other.y),
            },
            Point {
                x: (self.x + self.width).max(other.x + other.width),
                y: (self.y + self.height).max(other.y + other.height),
            },
        )
    }

    /// Whether the two rectangles share a point, edges included, so a straight line, which has
    /// no area, can touch another.
    #[must_use]
    pub fn touches(&self, other: &Rect) -> bool {
        self.x <= other.x + other.width
            && other.x <= self.x + self.width
            && self.y <= other.y + other.height
            && other.y <= self.y + self.height
    }

    /// The overlapping part of two rectangles, if they overlap with a non-zero area.
    #[must_use]
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        (right > left && bottom > top).then_some(Rect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }

    /// Whether `point` lies in the rectangle, whose right and bottom edges lie outside it.
    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        (self.x..self.x + self.width).contains(&point.x)
            && (self.y..self.y + self.height).contains(&point.y)
    }

    /// The center of the rectangle.
    #[must_use]
    pub fn center(&self) -> Point {
        Point {
            x: self.x + self.width / 2.0,
            y: self.y + self.height / 2.0,
        }
    }
}
