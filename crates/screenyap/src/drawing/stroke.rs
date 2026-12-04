//! Strokes as an overlay draws them: their geometry, how they render, and what they report.
//!
//! Coordinates are the overlay's pixels.
//! `scale` is how many overlay pixels make one logical pixel, so the ink keeps its size on
//! high-resolution screens.

use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Transform};

use super::{FinishedDrawing, INK, Shape};
use crate::clock::MonotonicTime;
use crate::geometry::{Point, Rect};

/// How many points along a finished drawing are reported, so a captured frame can be checked for
/// the drawing.
const SAMPLE_COUNT: usize = 24;

/// How much wider than the ink its dark halo is, in logical pixels.
const HALO: f64 = 3.0;

/// The halo's color: a translucent black that keeps the ink readable on light and dark UIs.
const HALO_ALPHA: u8 = 115;

/// The eraser removes a drawing whose ink passes within this many logical pixels.
const ERASER_RADIUS: f64 = 12.0;

/// The smallest side a rectangle needs, in logical pixels, to count as drawn.
const MIN_RECTANGLE_SIDE: f64 = 2.0;

/// A pen stroke or a rectangle, while it is drawn and after.
#[derive(Clone, Debug)]
pub struct Stroke {
    shape: Shape,
    /// The pen's path, or a rectangle's two opposite corners.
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

    /// Moves the drawing's end to `point` and returns the geometry whose pixels changed, to be
    /// widened by [`reach`] before repainting.
    pub fn extend(&mut self, point: Point) -> Vec<Rect> {
        match self.shape {
            Shape::Pen => {
                let last = self.points.last().copied().unwrap_or(point);
                self.points.push(point);
                vec![Rect::spanning(last, point)]
            }
            Shape::Rectangle => {
                let mut changed = self.edges();
                self.points.truncate(1);
                self.points.push(point);
                changed.extend(self.edges());
                changed
            }
        }
    }

    /// The drawing's geometry, without the ink's width.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        let first = self
            .points
            .first()
            .copied()
            .unwrap_or(Point { x: 0.0, y: 0.0 });
        self.points
            .iter()
            .fold(Rect::spanning(first, first), |bounds, &point| {
                bounds.including(point)
            })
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

    /// Finishes the drawing; its bounds are the visible ink, so a straight line has an area.
    #[must_use]
    pub fn finish(&self, finished_at: MonotonicTime, scale: f64) -> FinishedDrawing {
        FinishedDrawing {
            shape: self.shape,
            started_at: self.started_at,
            finished_at,
            bounds: self.bounds().grown(INK.width * scale / 2.0),
            samples: self.samples(),
        }
    }

    /// Draws the drawing onto `pixmap`, whose top left corner is at `origin`.
    pub fn render(&self, pixmap: &mut Pixmap, origin: Point, scale: f64) {
        let points = self.outline();
        let to_pixmap = |point: &Point| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "screen coordinates are far inside f32's exact integer range"
            )]
            let local = ((point.x - origin.x) as f32, (point.y - origin.y) as f32);
            local
        };
        let mut halo = Paint::default();
        halo.set_color_rgba8(0, 0, 0, HALO_ALPHA);
        let mut ink = Paint::default();
        ink.set_color_rgba8(INK.color.red, INK.color.green, INK.color.blue, 0xFF);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "ink widths are a few pixels, exact in f32"
        )]
        let (halo_width, ink_width) = (
            ((INK.width + HALO) * scale) as f32,
            (INK.width * scale) as f32,
        );

        let Some(first) = points.first() else {
            return;
        };
        // A dot has no length to stroke, so it is drawn as two circles.
        if points.iter().all(|point| point == first) {
            let (x, y) = to_pixmap(first);
            for (paint, width) in [(&halo, halo_width), (&ink, ink_width)] {
                if let Some(circle) = PathBuilder::from_circle(x, y, width / 2.0) {
                    pixmap.fill_path(
                        &circle,
                        paint,
                        tiny_skia::FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            }
            return;
        }

        let mut path = PathBuilder::new();
        let mut local = points.iter().map(to_pixmap);
        if let Some((x, y)) = local.next() {
            path.move_to(x, y);
        }
        for (x, y) in local {
            path.line_to(x, y);
        }
        let Some(path) = path.finish() else {
            return;
        };
        // The halo goes under the whole stroke first, so it never darkens the ink of its own joints.
        for (paint, width) in [(&halo, halo_width), (&ink, ink_width)] {
            let stroke = tiny_skia::Stroke {
                width,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..tiny_skia::Stroke::default()
            };
            pixmap.stroke_path(&path, paint, &stroke, Transform::identity(), None);
        }
    }

    /// The points the ink runs through: the pen's path, or a rectangle's closed outline.
    fn outline(&self) -> Vec<Point> {
        match (self.shape, self.points.as_slice()) {
            (Shape::Rectangle, [corner, opposite, ..]) => vec![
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

/// How far any pixel of a drawing can lie from its geometry, halo and antialiasing included.
#[must_use]
pub fn reach(scale: f64) -> f64 {
    (INK.width + HALO) * scale / 2.0 + 1.0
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

    /// The color of one pixel of a premultiplied RGBA pixmap.
    fn pixel(pixmap: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let color = pixmap.pixel(x, y).map(|pixel| pixel.demultiply());
        color.map_or([0; 4], |color| {
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
    }

    #[test]
    fn a_horizontal_stroke_reports_visible_bounds_and_samples_along_it() {
        let mut stroke = Stroke::new(Shape::Pen, at(100.0, 50.0), time());
        stroke.extend(at(200.0, 50.0));
        let drawing = stroke.finish(time(), 2.0);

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
    }

    #[test]
    fn a_rectangle_repaints_its_old_and_new_edges_and_samples_its_outline() {
        let mut rectangle = Stroke::new(Shape::Rectangle, at(0.0, 0.0), time());
        rectangle.extend(at(100.0, 50.0));
        let changed = rectangle.extend(at(200.0, 100.0));

        // Four edges of the old rectangle and four of the new one.
        assert_eq!(changed.len(), 8);
        assert!(changed.contains(&Rect {
            x: 100.0,
            y: 0.0,
            width: 0.0,
            height: 50.0
        }));

        // Every sample lies on one of the four sides.
        let drawing = rectangle.finish(time(), 1.0);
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
        rectangle.extend(at(11.0, 40.0));
        assert!(rectangle.is_accidental(1.0));

        let dot = Stroke::new(Shape::Pen, at(10.0, 10.0), time());
        assert!(!dot.is_accidental(1.0));
        assert_eq!(dot.finish(time(), 1.0).samples, vec![at(10.0, 10.0)]);
    }

    #[test]
    fn the_eraser_touches_ink_within_its_radius() {
        let mut stroke = Stroke::new(Shape::Pen, at(0.0, 0.0), time());
        stroke.extend(at(100.0, 0.0));

        // Crossing the stroke, passing close to it, and staying away from it.
        assert!(stroke.touched_by(at(50.0, -30.0), at(50.0, 30.0), 1.0));
        assert!(stroke.touched_by(at(50.0, 14.0), at(60.0, 14.0), 1.0));
        assert!(!stroke.touched_by(at(50.0, 20.0), at(60.0, 20.0), 1.0));

        // The radius grows with the scale.
        assert!(stroke.touched_by(at(50.0, 20.0), at(60.0, 20.0), 2.0));
    }

    #[test]
    fn renders_ink_with_a_dark_halo_and_dots_as_circles() -> color_eyre::eyre::Result<()> {
        let mut pixmap = Pixmap::new(60, 40).ok_or_else(|| color_eyre::eyre::eyre!("no pixmap"))?;
        let mut stroke = Stroke::new(Shape::Pen, at(110.0, 120.0), time());
        stroke.extend(at(140.0, 120.0));
        stroke.render(&mut pixmap, at(100.0, 100.0), 1.0);
        Stroke::new(Shape::Pen, at(150.0, 130.0), time()).render(
            &mut pixmap,
            at(100.0, 100.0),
            1.0,
        );

        // The stroke's center is opaque ink, its edge the halo, and the space beside it empty.
        assert_eq!(pixel(&pixmap, 25, 20), [0xFF, 0x2D, 0x55, 0xFF]);
        assert_eq!(pixel(&pixmap, 25, 23)[3], HALO_ALPHA);
        assert_eq!(pixel(&pixmap, 25, 30)[3], 0);

        // The dot is ink at its center too.
        assert_eq!(pixel(&pixmap, 50, 30), [0xFF, 0x2D, 0x55, 0xFF]);
        Ok(())
    }
}
