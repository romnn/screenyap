//! Painting the ink window from the drawings, and the outline of an area being dragged out.

use std::borrow::Cow;

use color_eyre::eyre;
use tiny_skia::Pixmap;
use x11rb::image::{BitsPerPixel, Image, ImageOrder, ScanlinePad};
use x11rb::protocol::xproto::{self, ChangeGCAux, ConnectionExt as _};

use super::ink;
use super::setup::OVERHANG;
use super::state::{Drag, Gesture, Mode, State};
use crate::geometry::{Point, Rect};

/// The area outline while dragging, as an opaque premultiplied ARGB pixel in the ink's color.
const OUTLINE: u32 = 0xFFFF_2D55;

/// The outline's width while an area is dragged out, in pixels.
const OUTLINE_WIDTH: u16 = 3;

impl State {
    /// Repaints the damaged areas of the ink window from the drawings.
    #[tracing::instrument(level = "debug", skip_all, fields(rects = self.damage.len(), pixels))]
    pub(super) fn repaint(&mut self) -> eyre::Result<()> {
        if self.damage.is_empty() {
            return Ok(());
        }
        let screen = Rect {
            x: 0.0,
            y: 0.0,
            width: f64::from(self.setup.size.0),
            height: f64::from(self.setup.size.1),
        };
        let reach = ink::reach(self.scale);
        let in_progress = match &self.mode {
            Mode::Drawing {
                drag:
                    Some(Drag {
                        gesture: Gesture::Ink(stroke),
                        ..
                    }),
                ..
            } => Some(stroke),
            _ => None,
        };
        let span = tracing::Span::current();
        let mut pixels = 0_u64;
        for damaged in std::mem::take(&mut self.damage) {
            let Some(area) = damaged.intersect(&screen).map(pixel_bounds) else {
                continue;
            };
            let Some(mut pixmap) = Pixmap::new(u32::from(area.width), u32::from(area.height))
            else {
                continue;
            };
            pixels += u64::from(area.width) * u64::from(area.height);
            let origin = Point {
                x: f64::from(area.x),
                y: f64::from(area.y),
            };
            let area_rect = Rect {
                x: origin.x,
                y: origin.y,
                width: f64::from(area.width),
                height: f64::from(area.height),
            };
            // The pill goes under the drawings, so a stroke across it stays on top.
            if let Some(pill) = &self.pill
                && pill.bounds().intersect(&area_rect).is_some()
            {
                pill.render(&mut pixmap, origin);
            }
            for stroke in self.strokes.iter().chain(in_progress) {
                if stroke.bounds().grown(reach).intersect(&area_rect).is_some() {
                    ink::render(stroke, &mut pixmap, origin, self.scale);
                }
            }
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
