//! The drawing tools, the ink, and the drawings an overlay reports.

pub mod pill;
pub mod stroke;

use crate::clock::MonotonicTime;
use crate::geometry::{Point, Rect};

/// A drawing tool, active while its chord is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Pen,
    Rectangle,
    /// Removes every drawing it touches.
    Eraser,
}

/// The kind of mark a finished drawing left on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Pen,
    Rectangle,
}

impl Shape {
    /// The shape's name in the recording's moments.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Shape::Pen => "pen",
            Shape::Rectangle => "rectangle",
        }
    }

    /// What the shape is called in prose, such as "a pen stroke".
    #[must_use]
    pub fn noun(self) -> &'static str {
        match self {
            Shape::Pen => "pen stroke",
            Shape::Rectangle => "rectangle",
        }
    }
}

/// An sRGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

/// How drawings look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InkStyle {
    pub color: Rgb,
    /// The stroke width in logical pixels.
    pub width: f64,
}

/// The ink every overlay draws with: a saturated pink-red that reads on light and dark UIs.
pub const INK: InkStyle = InkStyle {
    color: Rgb {
        red: 0xFF,
        green: 0x2D,
        blue: 0x55,
    },
    width: 5.0,
};

/// A drawing the user finished, as the overlay reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedDrawing {
    pub shape: Shape,
    pub started_at: MonotonicTime,
    pub finished_at: MonotonicTime,
    /// The drawing's bounds in logical desktop coordinates, without the stroke width.
    pub bounds: Rect,
    /// Points on the stroke in logical desktop coordinates, spread along its length.
    pub samples: Vec<Point>,
    /// Whether the user cleared or erased ink since the drawing before this one.
    pub after_removal: bool,
}
