//! Strokes as an overlay draws them: their geometry and what they report.
//!
//! Coordinates are the overlay's pixels.
//! `scale` is how many overlay pixels make one logical pixel, so the ink keeps its size on
//! high-resolution screens.

use super::{FinishedDrawing, INK, Shape};
use crate::clock::MonotonicTime;
use crate::geometry::{Point, Rect};

/// How many points along a finished drawing are reported, so a captured frame can be checked for
/// the drawing: also on a stroke across a screen, they are closer together than the mouse is wide,
/// which often covers its end.
const SAMPLE_COUNT: usize = 240;

/// How much wider than the ink its dark halo is, in logical pixels.
pub const HALO: f64 = 3.0;

/// The halo's color: a translucent black that keeps the ink readable on light and dark UIs.
pub const HALO_ALPHA: u8 = 115;

/// The eraser removes a drawing whose ink passes within this many logical pixels.
const ERASER_RADIUS: f64 = 12.0;

/// The smallest side a rectangle needs, in logical pixels, to count as drawn.
const MIN_RECTANGLE_SIDE: f64 = 2.0;

/// A pen stroke or a rectangle, while it is drawn and after.
#[derive(Clone, Debug)]
pub struct Stroke {
    shape: Shape,
    /// Where the pointer went; a rectangle lies between the first and the last point.
    points: Vec<Point>,
    started_at: MonotonicTime,
}

impl Stroke {
    /// Starts a drawing at `start`.
    #[must_use]
    pub fn new(shape: Shape, start: Point, started_at: MonotonicTime) -> Self {
        Self {
            shape,
            points: vec![start],
            started_at,
        }
    }

    /// Moves the drawing's end along `points` and returns the geometry whose pixels changed, to
    /// be widened by the ink's reach before repainting.
    ///
    /// However many points come at once, it is one area for a pen stroke, and a rectangle's edges
    /// before and after: what it passed in between was never painted.
    pub fn extend(&mut self, points: &[Point]) -> Vec<Rect> {
        let Some(&end) = points.last() else {
            return Vec::new();
        };
        match self.shape {
            Shape::Pen => {
                let from = self.points.last().copied().unwrap_or(end);
                self.points.extend(points);
                let changed = points
                    .iter()
                    .fold(Rect::spanning(from, from), |changed, &point| {
                        changed.including(point)
                    });
                vec![changed]
            }
            Shape::Rectangle => {
                let mut changed = self.edges();
                self.points.extend(points);
                changed.extend(self.edges());
                changed
            }
        }
    }

    /// Makes this a drawing of `shape` from where it started to where it is now.
    ///
    /// What it covered before needs repainting.
    pub fn reshape(&mut self, shape: Shape) {
        self.shape = shape;
    }

    /// Where the drawing has got to.
    #[must_use]
    pub fn end(&self) -> Point {
        self.points
            .last()
            .copied()
            .unwrap_or(Point { x: 0.0, y: 0.0 })
    }

    /// The drawing's geometry, without the ink's width.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        let first = self.points.first().copied().unwrap_or(self.end());
        match self.shape {
            Shape::Rectangle => Rect::spanning(first, self.end()),
            Shape::Pen => self
                .points
                .iter()
                .fold(Rect::spanning(first, first), |bounds, &point| {
                    bounds.including(point)
                }),
        }
    }

    /// Whether this is a rectangle too small to have been meant.
    #[must_use]
    pub fn is_accidental(&self, scale: f64) -> bool {
        let bounds = self.bounds();
        let min = MIN_RECTANGLE_SIDE * scale;
        self.shape == Shape::Rectangle && (bounds.width < min || bounds.height < min)
    }

    /// Whether the eraser moving from `from` to `to` touches this drawing's ink.
    #[must_use]
    pub fn touched_by(&self, from: Point, to: Point, scale: f64) -> bool {
        let reach = (ERASER_RADIUS + INK.width / 2.0) * scale;
        self.segments()
            .iter()
            .any(|&(start, end)| segment_distance(from, to, start, end) <= reach)
    }

    /// Finishes the drawing, before which ink was removed or not; its bounds are the visible ink,
    /// so a straight line has an area.
    #[must_use]
    pub fn finish(
        &self,
        finished_at: MonotonicTime,
        scale: f64,
        after_removal: bool,
    ) -> FinishedDrawing {
        FinishedDrawing {
            shape: self.shape,
            started_at: self.started_at,
            finished_at,
            bounds: self.bounds().grown(INK.width * scale / 2.0),
            samples: self.samples(),
            after_removal,
        }
    }

    /// The points the ink runs through: the pen's path, or a rectangle's closed outline.
    #[must_use]
    pub fn outline(&self) -> Vec<Point> {
        match (self.shape, self.points.as_slice()) {
            (Shape::Rectangle, [corner, .., opposite]) => vec![
                *corner,
                Point {
                    x: opposite.x,
                    y: corner.y,
                },
                *opposite,
                Point {
                    x: corner.x,
                    y: opposite.y,
                },
                *corner,
            ],
            _ => self.points.clone(),
        }
    }

    /// The ink as line segments; a single point is one segment of zero length.
    fn segments(&self) -> Vec<(Point, Point)> {
        let points = self.outline();
        match points.as_slice() {
            [] => Vec::new(),
            [point] => vec![(*point, *point)],
            _ => points
                .iter()
                .copied()
                .zip(points.iter().copied().skip(1))
                .collect(),
        }
    }

    /// A rectangle's four edges as thin rectangles; a pen stroke has none.
    fn edges(&self) -> Vec<Rect> {
        if self.shape != Shape::Rectangle {
            return Vec::new();
        }
        self.segments()
            .into_iter()
            .map(|(start, end)| Rect::spanning(start, end))
            .collect()
    }

    /// Points spread evenly along the ink's length.
    fn samples(&self) -> Vec<Point> {
        let segments = self.segments();
        let lengths: Vec<f64> = segments
            .iter()
            .map(|&(start, end)| distance(start, end))
            .collect();
        let total: f64 = lengths.iter().sum();
        let Some(&(first, _)) = segments.first() else {
            return Vec::new();
        };
        if total == 0.0 {
            return vec![first];
        }
        let mut samples = Vec::with_capacity(SAMPLE_COUNT);
        for index in 0..SAMPLE_COUNT {
            #[expect(
                clippy::cast_precision_loss,
                reason = "the sample index is below SAMPLE_COUNT, exact in f64"
            )]
            let mut along = total * (index as f64 + 0.5) / SAMPLE_COUNT as f64;
            for (position, (&(start, end), &length)) in segments.iter().zip(&lengths).enumerate() {
                if along <= length || position + 1 == segments.len() {
                    let t = if length == 0.0 {
                        0.0
                    } else {
                        (along / length).min(1.0)
                    };
                    samples.push(Point {
                        x: start.x + (end.x - start.x) * t,
                        y: start.y + (end.y - start.y) * t,
                    });
                    break;
                }
                along -= length;
            }
        }
        samples
    }
}

fn distance(a: Point, b: Point) -> f64 {
    (b.x - a.x).hypot(b.y - a.y)
}

/// The shortest distance between the segments `a0`–`a1` and `b0`–`b1`.
fn segment_distance(a0: Point, a1: Point, b0: Point, b1: Point) -> f64 {
    if segments_cross(a0, a1, b0, b1) {
        return 0.0;
    }
    [
        point_segment_distance(a0, b0, b1),
        point_segment_distance(a1, b0, b1),
        point_segment_distance(b0, a0, a1),
        point_segment_distance(b1, a0, a1),
    ]
    .into_iter()
    .fold(f64::INFINITY, f64::min)
}

fn point_segment_distance(point: Point, start: Point, end: Point) -> f64 {
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared == 0.0 {
        0.0
    } else {
        (((point.x - start.x) * dx + (point.y - start.y) * dy) / length_squared).clamp(0.0, 1.0)
    };
    distance(
        point,
        Point {
            x: start.x + t * dx,
            y: start.y + t * dy,
        },
    )
}

fn segments_cross(a0: Point, a1: Point, b0: Point, b1: Point) -> bool {
    let cross =
        |o: Point, p: Point, q: Point| (p.x - o.x) * (q.y - o.y) - (p.y - o.y) * (q.x - o.x);
    let (d1, d2) = (cross(b0, b1, a0), cross(b0, b1, a1));
    let (d3, d4) = (cross(a0, a1, b0), cross(a0, a1, b1));
    d1 * d2 < 0.0 && d3 * d4 < 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn near(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() < 1e-9
    }

    fn time() -> MonotonicTime {
        MonotonicTime::from_nanos(0)
    }

    #[test]
    fn a_horizontal_stroke_reports_visible_bounds_and_samples_along_it() {
        let mut stroke = Stroke::new(Shape::Pen, at(100.0, 50.0), time());
        stroke.extend(&[at(200.0, 50.0)]);
        let drawing = stroke.finish(time(), 2.0, false);

        // The bounds cover the ink, five logical pixels wide at twice the scale.
        assert_eq!(
            drawing.bounds,
            Rect {
                x: 95.0,
                y: 45.0,
                width: 110.0,
                height: 10.0
            }
        );
        // Samples lie on the line, from near its start to near its end.
        assert_eq!(drawing.samples.len(), SAMPLE_COUNT);
        assert!(drawing.samples.iter().all(|sample| near(sample.y, 50.0)));
        assert!(drawing.samples[0].x < 105.0 && drawing.samples[SAMPLE_COUNT - 1].x > 195.0);

        // A missing end shows also on a stroke across a screen, next to the mouse that covers it.
        let mut stroke = Stroke::new(Shape::Pen, at(0.0, 50.0), time());
        stroke.extend(&[at(2560.0, 50.0)]);
        let samples = stroke.finish(time(), 1.0, false).samples;
        let near_the_end = samples.iter().filter(|sample| sample.x > 2520.0);
        assert!(near_the_end.count() >= 3);
    }

    #[test]
    fn a_rectangle_repaints_its_old_and_new_edges_and_samples_its_outline() {
        let mut rectangle = Stroke::new(Shape::Rectangle, at(0.0, 0.0), time());
        rectangle.extend(&[at(100.0, 50.0)]);
        // However many motions come at once, only the four edges before them and the
        // four after them are repainted.
        let changed = rectangle.extend(&[at(900.0, 900.0), at(20.0, 700.0), at(200.0, 100.0)]);
        assert_eq!(changed.len(), 8);

        assert!(changed.contains(&Rect {
            x: 100.0,
            y: 0.0,
            width: 0.0,
            height: 50.0
        }));

        // Every sample lies on one of the four sides.
        let drawing = rectangle.finish(time(), 1.0, false);
        assert!(drawing.samples.iter().all(|sample| {
            near(sample.x, 0.0)
                || near(sample.x, 200.0)
                || near(sample.y, 0.0)
                || near(sample.y, 100.0)
        }));
    }

    #[test]
    fn a_tiny_rectangle_is_accidental_and_a_dot_is_not() {
        let mut rectangle = Stroke::new(Shape::Rectangle, at(10.0, 10.0), time());
        rectangle.extend(&[at(11.0, 40.0)]);
        assert!(rectangle.is_accidental(1.0));

        let dot = Stroke::new(Shape::Pen, at(10.0, 10.0), time());
        assert!(!dot.is_accidental(1.0));
        assert_eq!(dot.finish(time(), 1.0, false).samples, vec![at(10.0, 10.0)]);
    }

    #[test]
    fn the_eraser_touches_ink_within_its_radius() {
        let mut stroke = Stroke::new(Shape::Pen, at(0.0, 0.0), time());
        stroke.extend(&[at(100.0, 0.0)]);

        // Crossing the stroke, passing close to it, and staying away from it.
        assert!(stroke.touched_by(at(50.0, -30.0), at(50.0, 30.0), 1.0));
        assert!(stroke.touched_by(at(50.0, 14.0), at(60.0, 14.0), 1.0));
        assert!(!stroke.touched_by(at(50.0, 20.0), at(60.0, 20.0), 1.0));

        // The radius grows with the scale.
        assert!(stroke.touched_by(at(50.0, 20.0), at(60.0, 20.0), 2.0));
    }

    /// A pen stroke whose rectangle key came late is the rectangle from its start to its end.
    #[test]
    fn a_reshaped_stroke_is_a_rectangle_from_its_start() {
        let mut stroke = Stroke::new(Shape::Pen, at(10.0, 10.0), time());
        stroke.extend(&[at(90.0, 5.0), at(60.0, 40.0)]);
        stroke.reshape(Shape::Rectangle);
        assert_eq!(
            stroke.bounds(),
            Rect::spanning(at(10.0, 10.0), at(60.0, 40.0))
        );
        stroke.extend(&[at(110.0, 80.0)]);
        // Nothing is lost on the way, so the other way round it is the pointer's whole path.
        let mut path = stroke.clone();
        path.reshape(Shape::Pen);
        assert_eq!(path.outline().len(), 4);

        let drawing = stroke.finish(time(), 1.0, false);
        assert_eq!(drawing.shape, Shape::Rectangle);
        assert_eq!(
            stroke.bounds(),
            Rect::spanning(at(10.0, 10.0), at(110.0, 80.0))
        );
    }
}
