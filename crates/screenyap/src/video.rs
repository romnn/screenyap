//! Captured video: its frames, its size, and where desktop coordinates land in it.
//!
//! The video shows one rectangle of the desktop, cropped and scaled to the video's pixels.

use std::time::Duration;

use crate::drawing::Rgb;
use crate::geometry::{Point, Rect};

/// One captured frame, after cropping and scaling to the video's size.
pub struct Frame {
    /// The frame's position in the video.
    pub at: Duration,
    pub width: u32,
    pub height: u32,
    /// Bytes from the start of one row to the next.
    pub stride: usize,
    /// Four bytes per pixel in blue, green, red, unused order (`BGRx` or `BGRA`).
    pub pixels: Box<dyn AsRef<[u8]> + Send + Sync>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Frame")
            .field("at", &self.at)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl Frame {
    /// The color at a pixel, or `None` outside the frame.
    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgb> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = usize::try_from(y).ok()? * self.stride + usize::try_from(x).ok()? * 4;
        let bytes = self.pixels.as_ref().as_ref().get(offset..offset + 3)?;
        let &[blue, green, red] = bytes else {
            return None;
        };
        Some(Rgb { red, green, blue })
    }
}

/// A video frame size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoSize {
    pub width: u32,
    pub height: u32,
}

impl VideoSize {
    /// The size a `width` × `height` source is scaled to so its long edge is at most
    /// `max_long_edge`, keeping the aspect ratio and making both sides even, as H.264 needs.
    #[must_use]
    pub fn fit(width: u32, height: u32, max_long_edge: u32) -> Self {
        let long_edge = width.max(height).max(1);
        let scale = (f64::from(max_long_edge) / f64::from(long_edge)).min(1.0);
        let even = |side: u32| {
            // The scaled side is within u32 because the scale is at most one.
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the scaled side is non-negative and at most the original u32 side"
            )]
            let scaled = (f64::from(side) * scale).round() as u32;
            (scaled & !1).max(2)
        };
        Self {
            width: even(width),
            height: even(height),
        }
    }
}

/// How desktop coordinates map onto the video's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoMapping {
    /// The part of the desktop the video shows.
    pub source: Rect,
    pub video: VideoSize,
}

impl VideoMapping {
    /// Maps a desktop point to video pixels.
    #[must_use]
    pub fn to_video(self, point: Point) -> Point {
        Point {
            x: (point.x - self.source.x) * f64::from(self.video.width) / self.source.width,
            y: (point.y - self.source.y) * f64::from(self.video.height) / self.source.height,
        }
    }

    /// Maps a desktop rectangle to fractions of the frame, clipped to what the video shows.
    ///
    /// Returns `None` when the rectangle lies entirely outside the video.
    #[must_use]
    pub fn normalize_rect(&self, rect: &Rect) -> Option<Rect> {
        let visible = rect.intersect(&self.source)?;
        Some(Rect {
            x: (visible.x - self.source.x) / self.source.width,
            y: (visible.y - self.source.y) / self.source.height,
            width: visible.width / self.source.width,
            height: visible.height / self.source.height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_a_5k_monitor_into_2560_pixels_with_even_sides() {
        assert_eq!(
            VideoSize::fit(5120, 2880, 2560),
            VideoSize {
                width: 2560,
                height: 1440
            }
        );
        // A small window keeps its size, rounded down to even sides.
        assert_eq!(
            VideoSize::fit(1501, 999, 2560),
            VideoSize {
                width: 1500,
                height: 998
            }
        );
        // A portrait source is limited by its height.
        assert_eq!(VideoSize::fit(1440, 5120, 2560).height, 2560);
    }

    #[test]
    fn maps_a_window_crop_into_video_pixels_and_fractions() {
        // A 1000×500 window at (200, 100), recorded at twice its size.
        let mapping = VideoMapping {
            source: Rect {
                x: 200.0,
                y: 100.0,
                width: 1000.0,
                height: 500.0,
            },
            video: VideoSize {
                width: 2000,
                height: 1000,
            },
        };
        assert_eq!(
            mapping.to_video(Point { x: 700.0, y: 350.0 }),
            Point {
                x: 1000.0,
                y: 500.0
            }
        );

        // A drawing hanging over the window's left edge keeps only its visible part.
        let drawing = Rect {
            x: 100.0,
            y: 100.0,
            width: 200.0,
            height: 250.0,
        };
        assert_eq!(
            mapping.normalize_rect(&drawing),
            Some(Rect {
                x: 0.0,
                y: 0.0,
                width: 0.1,
                height: 0.5
            })
        );

        // A drawing entirely outside the window is not in the video.
        let outside = Rect {
            x: 0.0,
            y: 0.0,
            width: 50.0,
            height: 50.0,
        };
        assert_eq!(mapping.normalize_rect(&outside), None);
    }
}
