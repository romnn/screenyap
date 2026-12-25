//! Painting the ink window from the drawings, and the outline of an area being dragged out.

use std::borrow::Cow;

use color_eyre::eyre;
use tiny_skia::{Pixmap, Transform};
use x11rb::image::{BitsPerPixel, Image, ImageOrder, ScanlinePad};
use x11rb::protocol::xproto::{self, ChangeGCAux, ConnectionExt as _};

use super::setup::OVERHANG;
use super::state::{Mode, State};
use crate::geometry::{Point, Rect};

/// The area outline while dragging, as an opaque premultiplied ARGB pixel in the ink's color.
const OUTLINE: u32 = 0xFFFF_2D55;

/// The outline's width while an area is dragged out, in pixels.
const OUTLINE_WIDTH: u16 = 3;

impl State {
    /// Repaints the damaged areas of the ink window from the drawings.
    #[tracing::instrument(level = "debug", skip_all, fields(rects, pixels))]
    pub(super) fn repaint(&mut self) -> eyre::Result<()> {
        let screen = self.setup.screen();
        let Mode::Drawing { sketch, .. } = &mut self.mode else {
            return Ok(());
        };
        let damage = sketch.take_damage();
        let span = tracing::Span::current();
        span.record("rects", damage.len());
        let mut pixels = 0_u64;
        for damaged in damage {
            let Some(area) = damaged.intersect(&screen).map(pixel_bounds) else {
                continue;
            };
            let Some(mut pixmap) = Pixmap::new(u32::from(area.width), u32::from(area.height))
            else {
                continue;
            };
            pixels += u64::from(area.width) * u64::from(area.height);
            let painted = Rect {
                x: f64::from(area.x),
                y: f64::from(area.y),
                width: f64::from(area.width),
                height: f64::from(area.height),
            };
            let to_pixels = Transform::from_translate(-f32::from(area.x), -f32::from(area.y));
            sketch.paint(painted, &mut pixmap, to_pixels);
            // tiny-skia stores premultiplied RGBA; the 32-bit visual takes premultiplied BGRA.
            let mut pixels = pixmap.take();
            let (chunks, _) = pixels.as_chunks_mut::<4>();
            for [red, _, blue, _] in chunks {
                std::mem::swap(red, blue);
            }
            let image = Image::new(
                area.width,
                area.height,
                ScanlinePad::Pad32,
                32,
                BitsPerPixel::B32,
                ImageOrder::LsbFirst,
                Cow::Owned(pixels),
            )?;
            image.put(
                self.connection.as_ref(),
                self.setup.windows.ink,
                self.setup.gc,
                area.x.saturating_add(OVERHANG),
                area.y.saturating_add(OVERHANG),
            )?;
        }
        span.record("pixels", pixels);
        Ok(())
    }

    /// Draws the outline of the area being dragged out.
    pub(super) fn draw_outline(&self) -> eyre::Result<()> {
        let Mode::Selecting {
            from: Some(from),
            to,
            ..
        } = &self.mode
        else {
            return Ok(());
        };
        let area = pixel_bounds(Rect::spanning(*from, *to));
        self.connection.change_gc(
            self.setup.gc,
            &ChangeGCAux::new()
                .foreground(OUTLINE)
                .line_width(u32::from(OUTLINE_WIDTH)),
        )?;
        self.connection.poly_rectangle(
            self.setup.windows.catch,
            self.setup.gc,
            &[on_window(area)],
        )?;
        Ok(())
    }

    /// Restores the dimmed background where the outline ending at `previous` was.
    pub(super) fn clear_outline(&self, previous: Point) -> eyre::Result<()> {
        let Mode::Selecting {
            from: Some(from), ..
        } = &self.mode
        else {
            return Ok(());
        };
        let area = on_window(pixel_bounds(
            Rect::spanning(*from, previous).grown(f64::from(OUTLINE_WIDTH)),
        ));
        self.connection.clear_area(
            false,
            self.setup.windows.catch,
            area.x,
            area.y,
            area.width,
            area.height,
        )?;
        Ok(())
    }
}

/// A rectangle in screen coordinates moved to the overlay windows' own coordinates.
fn on_window(rectangle: xproto::Rectangle) -> xproto::Rectangle {
    xproto::Rectangle {
        x: rectangle.x.saturating_add(OVERHANG),
        y: rectangle.y.saturating_add(OVERHANG),
        ..rectangle
    }
}

/// The whole pixels covering `rect`, at least one, clipped to the screen's top left.
fn pixel_bounds(rect: Rect) -> xproto::Rectangle {
    let left = rect.x.floor().max(0.0);
    let top = rect.y.floor().max(0.0);
    let right = (rect.x + rect.width).ceil().max(left + 1.0);
    let bottom = (rect.y + rect.height).ceil().max(top + 1.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the values are non-negative screen coordinates, which fit X's 16-bit fields"
    )]
    let rectangle = xproto::Rectangle {
        x: left as i16,
        y: top as i16,
        width: (right - left) as u16,
        height: (bottom - top) as u16,
    };
    rectangle
}
