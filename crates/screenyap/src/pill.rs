//! The recording pill: a small dark capsule with a red dot and the elapsed time, at the bottom
//! center of the recorded area, as the X11 overlay and macOS draw it.
//!
//! Its colors keep it apart from the ink: the dot is a warm red with no blue, which the still
//! search does not take for the ink's pink, and the capsule's dark fill separates it from the
//! screen below.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect as SkiaRect, Transform};
use ttf_parser::{Face, OutlineBuilder};

use crate::geometry::{Point, Rect};

/// The digits and the colon of the Inter font in its semibold weight, under the SIL Open Font
/// License (`assets/LICENSE-Inter.txt`).
static FONT: &[u8] = include_bytes!("../assets/Inter-SemiBold-digits.ttf");

/// The font, or `None` when it does not parse, which leaves the pill out.
static FACE: LazyLock<Option<Face<'static>>> = LazyLock::new(|| Face::parse(FONT, 0).ok());

/// The capsule's size and spacing, in logical pixels.
const HEIGHT: f64 = 30.0;
const PADDING: f64 = 12.0;
const DOT: f64 = 10.0;
const GAP: f64 = 8.0;
const TEXT_SIZE: f64 = 15.0;
/// How far the capsule sits above the recorded area's bottom edge.
const MARGIN: f64 = 24.0;

/// The capsule, a near-black with a little transparency.
const FILL: [u8; 4] = [28, 28, 30, 230];
/// A faint edge, so the capsule stays visible on a dark screen.
const EDGE: [u8; 4] = [255, 255, 255, 36];
/// The dot: a warm red with no blue, unlike the ink's pink.
const DOT_COLOR: [u8; 4] = [255, 56, 0, 255];
const TEXT_COLOR: [u8; 4] = [242, 242, 247, 255];

/// The pill of one recording.
pub(crate) struct Pill {
    face: &'static Face<'static>,
    /// The recorded area, in the overlay's pixels.
    recorded: Rect,
    /// Overlay pixels per logical pixel.
    scale: f64,
    started: Instant,
    /// Since when the clock stands still, while the recording is cut.
    paused: Option<Instant>,
    /// The time shown now, as `M:SS`.
    label: String,
}

impl Pill {
    /// The pill of a recording of `recorded` that starts now, or `None` when the font does not
    /// load or the area is too small to hold it with the widest time below ten hours.
    pub(crate) fn new(recorded: Rect, scale: f64) -> Option<Self> {
        let pill = Self {
            face: FACE.as_ref()?,
            recorded,
            scale,
            started: Instant::now(),
            paused: None,
            label: label(Duration::ZERO),
        };
        let widest = pill.width("0:00:00");
        let fits = widest <= recorded.width && HEIGHT * scale * 2.0 <= recorded.height;
        fits.then_some(pill)
    }

    /// Counts from now again, for a pill prepared before its recording showed it.
    pub(crate) fn restart(&mut self) {
        self.started = Instant::now();
        self.paused = None;
        self.label = label(Duration::ZERO);
    }

    /// Stops the clock while the recording is cut, or starts it again where it stopped, so the
    /// pill shows the video's time.
    #[allow(
        dead_code,
        reason = "only the Linux capture cuts yet; macOS keeps recording while hidden (#26)"
    )]
    pub(crate) fn set_paused(&mut self, paused: bool) {
        match (paused, self.paused) {
            (true, None) => self.paused = Some(Instant::now()),
            (false, Some(since)) => {
                self.started += since.elapsed();
                self.paused = None;
            }
            _ => {}
        }
    }

    /// Updates the time shown and returns the area to repaint when it changed: the old and the
    /// new bounds, which differ when the time gains a digit.
    pub(crate) fn tick(&mut self) -> Option<Rect> {
        if self.paused.is_some() {
            return None;
        }
        let shown = label(self.started.elapsed());
        if shown == self.label {
            return None;
        }
        let before = self.bounds();
        self.label = shown;
        let after = self.bounds();
        Some(
            before
                .including(Point {
                    x: after.x,
                    y: after.y,
                })
                .including(Point {
                    x: after.x + after.width,
                    y: after.y + after.height,
                }),
        )
    }

    /// The pill's area in the overlay's pixels, its edge included.
    pub(crate) fn bounds(&self) -> Rect {
        let height = HEIGHT * self.scale;
        let width = self.width(&self.label);
        Rect {
            x: self.recorded.x + (self.recorded.width - width) / 2.0,
            y: self.recorded.y + self.recorded.height - height - MARGIN * self.scale,
            width,
            height,
        }
    }

    /// The pill's width while it shows `label`.
    fn width(&self, label: &str) -> f64 {
        (PADDING * 2.0 + DOT + GAP) * self.scale + text_width(self.face, label, self.text_size())
    }

    /// Draws the pill onto `pixmap`, whose top left corner is at `origin`.
    pub(crate) fn render(&self, pixmap: &mut Pixmap, origin: Point) {
        let face = self.face;
        let bounds = self.bounds();
        let local = |x: f64, y: f64| (to_f32(x - origin.x), to_f32(y - origin.y));
        let (left, top) = local(bounds.x, bounds.y);
        let (width, height) = (to_f32(bounds.width), to_f32(bounds.height));

        // The capsule, then its edge, drawn inside the bounds so a repaint of them covers it.
        let edge_width = to_f32(self.scale);
        let inset = edge_width / 2.0;
        if let Some(capsule) = capsule(
            left + inset,
            top + inset,
            width - edge_width,
            height - edge_width,
        ) {
            pixmap.fill_path(
                &capsule,
                &paint(FILL),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            let edge = tiny_skia::Stroke {
                width: edge_width,
                ..tiny_skia::Stroke::default()
            };
            pixmap.stroke_path(&capsule, &paint(EDGE), &edge, Transform::identity(), None);
        }

        // The dot, centered vertically.
        let center_y = top + height / 2.0;
        let dot_x = left + to_f32((PADDING + DOT / 2.0) * self.scale);
        if let Some(dot) = PathBuilder::from_circle(dot_x, center_y, to_f32(DOT * self.scale / 2.0))
        {
            pixmap.fill_path(
                &dot,
                &paint(DOT_COLOR),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }

        // The time, its digits centered on the capsule's middle.
        let size = self.text_size();
        let units = f64::from(face.units_per_em());
        let digit_height = face
            .glyph_index('0')
            .and_then(|glyph| face.glyph_bounding_box(glyph))
            .map_or(units * 0.7, |bounds| f64::from(bounds.y_max));
        let baseline = f64::from(center_y) + digit_height * size / units / 2.0;
        let mut x = f64::from(left) + (PADDING + DOT + GAP) * self.scale;
        let mut text = PathBuilder::new();
        for character in self.label.chars() {
            let Some(glyph) = face.glyph_index(character) else {
                continue;
            };
            let cell = advance(face, character, size);
            // Digits share one width, so the time does not shift as it counts.
            let own = f64::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * size / units;
            let mut outline = Outline {
                path: &mut text,
                x: x + (cell - own) / 2.0,
                baseline,
                scale: size / units,
            };
            face.outline_glyph(glyph, &mut outline);
            x += cell;
        }
        if let Some(text) = text.finish() {
            pixmap.fill_path(
                &text,
                &paint(TEXT_COLOR),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    fn text_size(&self) -> f64 {
        TEXT_SIZE * self.scale
    }
}

/// `elapsed` as `M:SS`, or `H:MM:SS` from an hour on.
fn label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// How much room `character` takes at `size`: every digit the widest digit's, so the time keeps
/// its width, and anything else its own.
fn advance(face: &Face<'_>, character: char, size: f64) -> f64 {
    let units = f64::from(face.units_per_em());
    let own = |character: char| {
        face.glyph_index(character)
            .and_then(|glyph| face.glyph_hor_advance(glyph))
            .map_or(0.0, f64::from)
    };
    let width = if character.is_ascii_digit() {
        ('0'..='9').map(own).fold(0.0, f64::max)
    } else {
        own(character)
    };
    width * size / units
}

fn text_width(face: &Face<'_>, text: &str, size: f64) -> f64 {
    text.chars()
        .map(|character| advance(face, character, size))
        .sum()
}

/// A rectangle with fully rounded ends.
fn capsule(left: f32, top: f32, width: f32, height: f32) -> Option<tiny_skia::Path> {
    let radius = height / 2.0;
    let rect = SkiaRect::from_xywh(left, top, width, height)?;
    let mut path = PathBuilder::new();
    path.move_to(rect.left() + radius, rect.top());
    path.line_to(rect.right() - radius, rect.top());
    path.quad_to(rect.right(), rect.top(), rect.right(), rect.top() + radius);
    path.quad_to(
        rect.right(),
        rect.bottom(),
        rect.right() - radius,
        rect.bottom(),
    );
    path.line_to(rect.left() + radius, rect.bottom());
    path.quad_to(rect.left(), rect.bottom(), rect.left(), rect.top() + radius);
    path.quad_to(rect.left(), rect.top(), rect.left() + radius, rect.top());
    path.close();
    path.finish()
}

fn paint([red, green, blue, alpha]: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(red, green, blue, alpha));
    paint
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "overlay coordinates are far inside f32's exact integer range"
)]
fn to_f32(value: f64) -> f32 {
    value as f32
}

/// Places a glyph's outline, whose y axis points up from the baseline, into a pixmap path.
struct Outline<'path> {
    path: &'path mut PathBuilder,
    x: f64,
    baseline: f64,
    scale: f64,
}

impl Outline<'_> {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (
            to_f32(self.x + f64::from(x) * self.scale),
            to_f32(self.baseline - f64::from(y) * self.scale),
        )
    }
}

impl OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.line_to(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let ((x1, y1), (x, y)) = (self.at(x1, y1), self.at(x, y));
        self.path.quad_to(x1, y1, x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let ((x1, y1), (x2, y2), (x, y)) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.path.cubic_to(x1, y1, x2, y2, x, y);
    }

    fn close(&mut self) {
        self.path.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_counts_minutes_and_then_hours() {
        assert_eq!(label(Duration::from_secs(0)), "0:00");
        assert_eq!(label(Duration::from_secs(42)), "0:42");
        assert_eq!(label(Duration::from_secs(605)), "10:05");
        assert_eq!(label(Duration::from_secs(3725)), "1:02:05");
    }

    /// An area that holds the first minutes' pill but not an hour's leaves the pill out, so it
    /// never outgrows the area.
    #[test]
    fn the_pill_is_left_out_of_an_area_too_narrow_for_an_hour() {
        let area = |width| Rect {
            x: 0.0,
            y: 0.0,
            width,
            height: 400.0,
        };
        assert!(Pill::new(area(90.0), 1.0).is_none());
        assert!(Pill::new(area(140.0), 1.0).is_some());
    }

    /// The pill sits at the bottom center of the recorded area, and its digits draw: the capsule
    /// is dark, the dot red without blue, and the text light.
    #[test]
    fn the_pill_draws_at_the_bottom_center() -> color_eyre::eyre::Result<()> {
        let recorded = Rect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };
        let pill = Pill::new(recorded, 1.0).ok_or_else(|| color_eyre::eyre::eyre!("no pill"))?;
        let bounds = pill.bounds();
        assert!((bounds.x + bounds.width / 2.0 - 400.0).abs() < 1.0);
        assert!((bounds.y + bounds.height - (600.0 - MARGIN)).abs() < 1.0);

        let mut pixmap =
            Pixmap::new(800, 600).ok_or_else(|| color_eyre::eyre::eyre!("no pixmap"))?;
        pill.render(&mut pixmap, Point { x: 0.0, y: 0.0 });
        let pixel = |x: f64, y: f64| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "test points"
            )]
            let color = pixmap
                .pixel(x as u32, y as u32)
                .map(|pixel| pixel.demultiply());
            color.map_or([0; 4], |color| {
                [color.red(), color.green(), color.blue(), color.alpha()]
            })
        };
        let middle = bounds.y + bounds.height / 2.0;
        let dot = pixel(bounds.x + PADDING + DOT / 2.0, middle);
        assert_eq!(dot[2], 0, "the dot has no blue: {dot:?}");
        assert!(dot[0] > 200, "the dot is red: {dot:?}");
        let corner = pixel(bounds.x + bounds.height / 2.0, bounds.y + 2.0);
        assert!(
            corner[0] < 60 && corner[3] > 150,
            "the capsule is dark: {corner:?}"
        );
        let text_start = bounds.x + PADDING + DOT + GAP;
        let lit = (0..120)
            .map(|step| pixel(text_start + f64::from(step) * 0.5, middle))
            .filter(|color| color[0] > 180 && color[2] > 180)
            .count();
        assert!(lit > 0, "the digits draw light pixels");
        Ok(())
    }
}
