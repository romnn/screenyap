//! The ink as the overlay paints it into a bitmap: each stroke's dark halo under its ink.
//!
//! Coordinates are the overlay's, and `scale` is how many of its units make one logical pixel.

use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Transform};

use crate::drawing::INK;
use crate::drawing::stroke::{HALO, HALO_ALPHA, Stroke};
use crate::geometry::Point;

/// How far any pixel of a drawing can lie from its geometry, halo and antialiasing included.
#[must_use]
pub(super) fn reach(scale: f64) -> f64 {
    (INK.width + HALO) * scale / 2.0 + 1.0
}

/// Draws `stroke` onto `pixmap`, whose pixels `to_pixels` leads to.
pub(super) fn render(stroke: &Stroke, pixmap: &mut Pixmap, scale: f64, to_pixels: Transform) {
    let points = stroke.outline();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "screen coordinates are far inside f32's exact integer range"
    )]
    let to_f32 = |point: &Point| (point.x as f32, point.y as f32);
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
        let (x, y) = to_f32(first);
        for (paint, width) in [(&halo, halo_width), (&ink, ink_width)] {
            if let Some(circle) = PathBuilder::from_circle(x, y, width / 2.0) {
                pixmap.fill_path(
                    &circle,
                    paint,
                    tiny_skia::FillRule::Winding,
                    to_pixels,
                    None,
                );
            }
        }
        return;
    }

    let mut path = PathBuilder::new();
    let mut local = points.iter().map(to_f32);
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
        pixmap.stroke_path(&path, paint, &stroke, to_pixels, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::MonotonicTime;
    use crate::drawing::Shape;

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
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
    fn renders_ink_with_a_dark_halo_and_dots_as_circles() -> color_eyre::eyre::Result<()> {
        let mut pixmap = Pixmap::new(60, 40).ok_or_else(|| color_eyre::eyre::eyre!("no pixmap"))?;
        let mut stroke = Stroke::new(Shape::Pen, at(110.0, 120.0), time());
        stroke.extend(&[at(140.0, 120.0)]);
        let to_pixels = Transform::from_translate(-100.0, -100.0);
        render(&stroke, &mut pixmap, 1.0, to_pixels);
        let dot = Stroke::new(Shape::Pen, at(150.0, 130.0), time());
        render(&dot, &mut pixmap, 1.0, to_pixels);

        // The stroke's center is opaque ink, its edge the halo, and the space beside it empty.
        assert_eq!(pixel(&pixmap, 25, 20), [0xFF, 0x2D, 0x55, 0xFF]);
        assert_eq!(pixel(&pixmap, 25, 23)[3], HALO_ALPHA);
        assert_eq!(pixel(&pixmap, 25, 30)[3], 0);

        // The dot is ink at its center too.
        assert_eq!(pixel(&pixmap, 50, 30), [0xFF, 0x2D, 0x55, 0xFF]);
        Ok(())
    }
}
