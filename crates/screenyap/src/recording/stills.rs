//! Still images of drawings: a captured frame that shows each one, saved as a PNG.
//!
//! A drawing's still is the first frame the search sees that shows it.
//! The ink reaches the screen a frame after the overlay draws it and the capture a frame or two
//! later, and the user may have clicked on to the next page by then, so a frame taken at a fixed
//! delay can miss it.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre;
use tokio::sync::watch;

use crate::arec::Still;
use crate::drawing::{INK, Rgb};
use crate::geometry::Point;
use crate::video::Frame;

/// How long after a drawing is finished a captured frame may still show it first.
const STILL_TIMEOUT: Duration = Duration::from_millis(1500);

/// The folder inside a recording that holds the still images.
pub const FRAMES_DIR: &str = "frames";

/// How far each channel may drift from the ink color, after scaling and encoding blur it.
const CHANNEL_TOLERANCE: u8 = 56;

/// The share of a drawing's sample points that must show ink for a frame to show the drawing.
const REQUIRED_SHARE: f64 = 0.6;

/// Whether `frame` shows ink at most of the `samples` inside it, given in the frame's pixels.
///
/// Samples outside the frame, from a drawing that crosses the edge of a cropped recording, do
/// not count either way.
/// Each sample also accepts ink one pixel away, because scaling can shift a thin stroke.
#[must_use]
fn shows_ink(frame: &Frame, samples: &[Point], ink: Rgb) -> bool {
    let visible: Vec<Point> = samples
        .iter()
        .copied()
        .filter(|sample| {
            (0.0..f64::from(frame.width)).contains(&sample.x)
                && (0.0..f64::from(frame.height)).contains(&sample.y)
        })
        .collect();
    if visible.is_empty() {
        return false;
    }
    let inked = visible
        .iter()
        .filter(|sample| ink_near(frame, **sample, ink))
        .count();
    #[expect(
        clippy::cast_precision_loss,
        reason = "sample counts are tiny, far below f64's exact integer range"
    )]
    let share = inked as f64 / visible.len() as f64;
    share >= REQUIRED_SHARE
}

fn ink_near(frame: &Frame, sample: Point, ink: Rgb) -> bool {
    if !(sample.x >= 0.0 && sample.y >= 0.0) {
        return false;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the sample is non-negative and pixel coordinates fit in u32"
    )]
    let (x, y) = (sample.x.round() as u32, sample.y.round() as u32);
    let neighbors = [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)];
    neighbors.into_iter().any(|(dx, dy)| {
        let (Some(px), Some(py)) = (x.checked_add_signed(dx), y.checked_add_signed(dy)) else {
            return false;
        };
        frame
            .pixel(px, py)
            .is_some_and(|color| close_to(color, ink))
    })
}

fn close_to(color: Rgb, ink: Rgb) -> bool {
    color.red.abs_diff(ink.red) <= CHANNEL_TOLERANCE
        && color.green.abs_diff(ink.green) <= CHANNEL_TOLERANCE
        && color.blue.abs_diff(ink.blue) <= CHANNEL_TOLERANCE
}

/// A still image could not be written.
#[derive(Debug, thiserror::Error)]
pub(super) enum StillError {
    #[error("failed to create still image {path}")]
    Create {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to encode still image {path}")]
    Encode {
        path: PathBuf,
        #[source]
        source: png::EncodingError,
    },
    #[error("captured frame is smaller than its size says")]
    Truncated,
}

/// The file name of the still taken at `at`, as the AREC convention names frames: the time in
/// milliseconds, zero-padded so names sort by time.
#[must_use]
fn file_name(at: Duration) -> String {
    format!("{:012}.png", at.as_millis())
}

/// Writes `frame` as an RGB PNG.
///
/// # Errors
///
/// Returns [`StillError`] when the file cannot be created or encoded.
pub(super) fn write_png(frame: &Frame, path: &Path) -> Result<(), StillError> {
    let width = usize::try_from(frame.width).map_err(|_| StillError::Truncated)?;
    let mut rgb = Vec::with_capacity(width * 3 * usize::try_from(frame.height).unwrap_or(0));
    let pixels = frame.pixels.as_ref().as_ref();
    for row in 0..usize::try_from(frame.height).map_err(|_| StillError::Truncated)? {
        let start = row * frame.stride;
        let row_bytes = pixels
            .get(start..start + width * 4)
            .ok_or(StillError::Truncated)?;
        let (pixels, _) = row_bytes.as_chunks::<4>();
        for &[blue, green, red, _] in pixels {
            rgb.extend_from_slice(&[red, green, blue]);
        }
    }
    let file = File::create(path).map_err(|source| StillError::Create {
        path: path.to_owned(),
        source,
    })?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    // Fast compression keeps a 2560×1440 frame well under a tenth of a second.
    encoder.set_compression(png::Compression::Fast);
    let encode = |source| StillError::Encode {
        path: path.to_owned(),
        source,
    };
    let mut writer = encoder.write_header().map_err(encode)?;
    writer.write_image_data(&rgb).map_err(encode)?;
    writer.finish().map_err(encode)
}

/// Watches the frames from `not_before` on and saves the first one it sees that shows the
/// drawing; the search sees the newest frame each time it looks, so it can skip some.
///
/// It stops at the first of the `cuts` after `not_before`: the frames after a cut may show other
/// things under the same ink.
pub async fn find_still(
    mut frames: watch::Receiver<Option<Arc<Frame>>>,
    cuts: watch::Receiver<Vec<Duration>>,
    samples: Vec<Point>,
    not_before: Duration,
    frames_dir: PathBuf,
) -> Option<Still> {
    let deadline = tokio::time::Instant::now() + STILL_TIMEOUT;
    loop {
        let frame = frames.borrow_and_update().clone();
        let cut = cuts.borrow().iter().copied().find(|&cut| cut >= not_before);
        if let Some(frame) = frame {
            if cut.is_some_and(|cut| frame.at >= cut) {
                return None;
            }
            if frame.at >= not_before && shows_ink(&frame, &samples, INK.color) {
                return save_still(frame, frames_dir).await;
            }
        }
        match tokio::time::timeout_at(deadline, frames.changed()).await {
            Ok(Ok(())) => {}
            // The deadline passed or the capture ended without a frame showing the drawing.
            Ok(Err(_)) | Err(_) => return None,
        }
    }
}

async fn save_still(frame: Arc<Frame>, frames_dir: PathBuf) -> Option<Still> {
    let name = file_name(frame.at);
    let at = frame.at;
    let path = frames_dir.join(&name);
    let written = tokio::task::spawn_blocking(move || write_png(&frame, &path)).await;
    match written {
        Ok(Ok(())) => Some(Still {
            file: format!("{FRAMES_DIR}/{name}"),
            at,
        }),
        Ok(Err(err)) => {
            tracing::warn!(err = %eyre::Report::from(err), "failed to save a still image");
            None
        }
        Err(err) => {
            tracing::warn!(?err, "the still image writer failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Rgb = Rgb {
        red: 0xFF,
        green: 0x2D,
        blue: 0x55,
    };

    /// A white frame with an ink-colored horizontal line through row 10.
    fn frame_with_line(width: u32, height: u32) -> Frame {
        let stride = usize::try_from(width).unwrap() * 4;
        let mut pixels = vec![0xFF_u8; stride * usize::try_from(height).unwrap()];
        for x in 0..usize::try_from(width).unwrap() {
            let offset = 10 * stride + x * 4;
            // Slightly off the exact ink color, as scaling and encoding leave it.
            pixels[offset..offset + 4].copy_from_slice(&[0x60, 0x38, 0xF0, 0xFF]);
        }
        Frame {
            at: Duration::from_millis(500),
            width,
            height,
            stride,
            pixels: Box::new(pixels),
        }
    }

    #[test]
    fn detects_a_stroke_along_its_samples_even_one_pixel_off() {
        let frame = frame_with_line(64, 32);
        let on_line: Vec<Point> = (0..10)
            .map(|index| Point {
                x: f64::from(index) * 6.0,
                y: if index % 2 == 0 { 10.0 } else { 11.0 },
            })
            .collect();
        assert!(shows_ink(&frame, &on_line, INK));
    }

    #[test]
    fn a_frame_without_the_stroke_does_not_count() {
        let frame = frame_with_line(64, 32);
        let elsewhere: Vec<Point> = (0..10)
            .map(|index| Point {
                x: f64::from(index) * 6.0,
                y: 25.0,
            })
            .collect();
        assert!(!shows_ink(&frame, &elsewhere, INK));
        assert!(!shows_ink(&frame, &[], INK));

        // Samples outside the frame are not ink.
        let outside = [Point { x: -3.0, y: 10.0 }, Point { x: 500.0, y: 10.0 }];
        assert!(!shows_ink(&frame, &outside, INK));
    }

    #[test]
    fn a_drawing_crossing_the_frame_edge_counts_by_its_visible_part() {
        // Two of five samples lie beyond the right edge of a cropped recording; the three inside
        // all show ink.
        let frame = frame_with_line(64, 32);
        let crossing: Vec<Point> = [30.0, 45.0, 60.0, 80.0, 100.0]
            .into_iter()
            .map(|x| Point { x, y: 10.0 })
            .collect();
        assert!(shows_ink(&frame, &crossing, INK));
    }

    #[test]
    fn names_stills_by_their_time() {
        assert_eq!(file_name(Duration::from_millis(8_433)), "000000008433.png");
    }

    #[test]
    fn writes_a_png_with_rgb_channel_order() {
        let directory =
            std::env::temp_dir().join(format!("screenyap-still-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("frame.png");
        write_png(&frame_with_line(16, 16), &path).unwrap();

        let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buffer).unwrap();

        // Row 10 holds the line, written as red, green, blue.
        let line = 10 * 16 * 3;
        assert_eq!(&buffer[line..line + 3], &[0xF0, 0x38, 0x60]);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
