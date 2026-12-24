//! Captured video: its frames, its size, and where desktop coordinates land in it.
//!
//! The video shows one rectangle of the desktop, cropped and scaled to the video's pixels.

use std::ops::Range;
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

    /// The pixels of `region`, clipped to the frame.
    #[must_use]
    pub fn crop(&self, region: PixelRect) -> Self {
        let left = region.left.min(self.width);
        let top = region.top.min(self.height);
        let width = region.width.min(self.width - left);
        let height = region.height.min(self.height - top);
        let stride = usize::try_from(width).unwrap_or(0) * 4;
        let source = self.pixels.as_ref().as_ref();
        let mut pixels = Vec::with_capacity(stride * usize::try_from(height).unwrap_or(0));
        for row in top..top + height {
            let from = usize::try_from(row).unwrap_or(0) * self.stride
                + usize::try_from(left).unwrap_or(0) * 4;
            match source.get(from..from + stride) {
                Some(bytes) => pixels.extend_from_slice(bytes),
                None => pixels.resize(pixels.len() + stride, 0),
            }
        }
        Self {
            at: self.at,
            width,
            height,
            stride,
            pixels: Box::new(pixels),
        }
    }

    /// The frame scaled down so its long edge is at most `long_edge`, each pixel the average of
    /// the pixels it covers.
    #[must_use]
    pub fn shrink(&self, long_edge: u32) -> Self {
        let size = VideoSize::fit(self.width, self.height, long_edge);
        let (width, height) = (size.width.min(self.width), size.height.min(self.height));
        let mut pixels = Vec::new();
        for y in 0..height {
            let rows = span(y, height, self.height);
            for x in 0..width {
                let columns = span(x, width, self.width);
                let (mut blue, mut green, mut red, mut count) = (0_u32, 0_u32, 0_u32, 0_u32);
                for row in rows.clone() {
                    for column in columns.clone() {
                        if let Some(color) = self.pixel(column, row) {
                            blue += u32::from(color.blue);
                            green += u32::from(color.green);
                            red += u32::from(color.red);
                            count += 1;
                        }
                    }
                }
                let average = |total: u32| {
                    u8::try_from(total.checked_div(count).unwrap_or(0)).unwrap_or(u8::MAX)
                };
                pixels.extend([average(blue), average(green), average(red), 0]);
            }
        }
        Self {
            at: self.at,
            width,
            height,
            stride: usize::try_from(width).unwrap_or(0) * 4,
            pixels: Box::new(pixels),
        }
    }
}

/// The source pixels that pixel `index` of `scaled` covers, out of `original`.
fn span(index: u32, scaled: u32, original: u32) -> Range<u32> {
    let start = u64::from(index) * u64::from(original) / u64::from(scaled);
    let end = (u64::from(index) + 1) * u64::from(original) / u64::from(scaled);
    let start = u32::try_from(start).unwrap_or(original);
    let end = u32::try_from(end).unwrap_or(original).max(start + 1);
    start..end
}

/// The smallest side of the region around a drawing, in pixels, so a small mark keeps enough
/// of the screen around it to be read.
const MIN_FOCUS: u32 = 240;

/// A rectangle of a frame's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    /// The part of a `width` by `height` frame around a drawing whose `bounds` are fractions of
    /// the frame: the bounds with half their size added on each side, at least [`MIN_FOCUS`]
    /// pixels on a side, moved inside the frame.
    #[must_use]
    pub fn around(bounds: &Rect, width: u32, height: u32) -> Self {
        let (left, region_width) = focus(bounds.x, bounds.width, width);
        let (top, region_height) = focus(bounds.y, bounds.height, height);
        Self {
            left,
            top,
            width: region_width,
            height: region_height,
        }
    }
}

/// The start and length, in pixels, of the region around a drawing that starts at `start` and
/// spans `size`, both fractions of `total` pixels.
fn focus(start: f64, size: f64, total: u32) -> (u32, u32) {
    let total_pixels = f64::from(total);
    let length = (size * total_pixels * 2.0)
        .max(f64::from(MIN_FOCUS))
        .min(total_pixels);
    let center = (start + size / 2.0) * total_pixels;
    let first = (center - length / 2.0).clamp(0.0, total_pixels - length);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "both are clamped to the frame's non-negative u32 extent"
    )]
    let (first, length) = (first.round() as u32, length.round() as u32);
    (first, length.min(total - first))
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

    /// Maps a desktop point to fractions of the frame; `None` outside what the video shows.
    #[must_use]
    pub fn normalize_point(&self, point: Point) -> Option<Point> {
        self.source.contains(point).then_some(Point {
            x: (point.x - self.source.x) / self.source.width,
            y: (point.y - self.source.y) / self.source.height,
        })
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

    /// A point maps to fractions of what the video shows, and one outside it to nothing.
    #[test]
    fn a_point_maps_to_fractions_of_the_frame() {
        let mapping = VideoMapping {
            source: Rect {
                x: 100.0,
                y: 50.0,
                width: 400.0,
                height: 200.0,
            },
            video: VideoSize::fit(400, 200, 400),
        };
        assert_eq!(
            mapping.normalize_point(Point { x: 200.0, y: 100.0 }),
            Some(Point { x: 0.25, y: 0.25 })
        );
        assert_eq!(mapping.normalize_point(Point { x: 50.0, y: 100.0 }), None);
    }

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

    /// A frame shrunk to half its size averages each two-by-two block.
    #[test]
    fn shrinking_averages_the_pixels_each_one_covers() {
        let mut pixels = vec![0_u8; 4 * 4 * 2];
        // The top-left block is half white, the top-right black.
        pixels[0..4].copy_from_slice(&[200, 200, 200, 0]);
        pixels[16..20].copy_from_slice(&[200, 200, 200, 0]);
        let frame = Frame {
            at: Duration::ZERO,
            width: 4,
            height: 2,
            stride: 16,
            pixels: Box::new(pixels),
        };
        let small = frame.shrink(2);
        assert_eq!((small.width, small.height), (2, 2));
        assert_eq!(small.pixel(0, 0).map(|color| color.red), Some(100));
        assert_eq!(small.pixel(1, 0).map(|color| color.red), Some(0));
    }

    /// The region around a drawing doubles its size around its center, keeps a small mark's
    /// surroundings, and stays inside the frame.
    #[test]
    fn the_region_around_a_drawing_has_a_margin_and_stays_in_the_frame() {
        let middle = Rect {
            x: 0.4,
            y: 0.4,
            width: 0.2,
            height: 0.2,
        };
        assert_eq!(
            PixelRect::around(&middle, 2000, 1000),
            PixelRect {
                left: 600,
                top: 300,
                width: 800,
                height: 400
            }
        );
        let corner_dot = Rect {
            x: 0.0,
            y: 0.99,
            width: 0.001,
            height: 0.01,
        };
        assert_eq!(
            PixelRect::around(&corner_dot, 2000, 1000),
            PixelRect {
                left: 0,
                top: 760,
                width: 240,
                height: 240
            }
        );
    }

    /// A crop copies the region's pixels and clips a region reaching past the frame.
    #[test]
    fn a_crop_copies_the_region_and_clips_to_the_frame() {
        let pixels: Vec<u8> = (0..4 * 3).flat_map(|index| [index, 0, 0, 0]).collect();
        let frame = Frame {
            at: Duration::ZERO,
            width: 4,
            height: 3,
            stride: 16,
            pixels: Box::new(pixels),
        };
        let crop = frame.crop(PixelRect {
            left: 2,
            top: 1,
            width: 5,
            height: 5,
        });
        assert_eq!((crop.width, crop.height), (2, 2));
        assert_eq!(crop.pixel(0, 0).map(|color| color.blue), Some(6));
        assert_eq!(crop.pixel(1, 1).map(|color| color.blue), Some(11));
    }
}
