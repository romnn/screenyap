//! Still images of drawings: a captured frame that shows each one, saved as a JPEG, and its
//! region around the drawing, saved as a PNG.
//!
//! A drawing's still is the first frame the search sees that shows its last stroke to the end, or
//! soon after the first frame that shows the drawing, the one where the least of it is missing.
//! The ink reaches the screen a frame after the overlay draws it and the capture a frame or two
//! later, and the user may have clicked on to the next page by then, so a frame taken at a fixed
//! delay can miss it.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre;
use tokio::sync::watch;

use super::room;
use crate::arec::Still;
use crate::drawing::{INK, Rgb};
use crate::geometry::{Point, Rect};
use crate::video::{Frame, PixelRect};

/// How long after a drawing is finished, in the video, a captured frame may still show it first.
const STILL_WINDOW: Duration = Duration::from_millis(1500);

/// How long after the first frame that shows a drawing, in the video, a later one may show more of
/// it: the end of its last stroke can reach the capture some frames after the rest, and the user is
/// hardly on the next page yet.
const CATCH_UP: Duration = Duration::from_millis(100);

/// The folder inside a recording that holds the still images.
pub const FRAMES_DIR: &str = "frames";

/// How far each channel may drift from the ink color, after scaling and encoding blur it.
const CHANNEL_TOLERANCE: u8 = 56;

/// The share of a drawing's sample points that must show ink for a frame to show the drawing.
const REQUIRED_SHARE: f64 = 0.6;

/// Whether `frame` shows each stroke of a drawing, given as points along it in the frame's
/// pixels, the last one finished last: ink at most of every stroke's points inside the frame.
/// Returns at how many points of the last stroke the ink is missing.
///
/// Each stroke counts on its own, so the earlier strokes of a gesture cannot make up for its
/// last one, which can reach the capture a frame later.
/// An earlier stroke wholly outside the frame, from a gesture that crosses the edge of a cropped
/// recording, does not count either way, but the last one must show.
#[must_use]
fn shows_strokes(frame: &Frame, strokes: &[Vec<Point>], ink: Rgb) -> Option<usize> {
    let (last, earlier) = strokes.split_last()?;
    let missing = shows_ink(frame, last, ink)?;
    earlier
        .iter()
        .filter(|samples| samples.iter().any(|sample| inside(frame, *sample)))
        .all(|samples| shows_ink(frame, samples, ink).is_some())
        .then_some(missing)
}

/// Whether `point` lies in `frame`.
fn inside(frame: &Frame, point: Point) -> bool {
    (0.0..f64::from(frame.width)).contains(&point.x)
        && (0.0..f64::from(frame.height)).contains(&point.y)
}

/// Whether `frame` shows ink at most of the `samples` inside it, given in the frame's pixels, and
/// at how many it is missing.
///
/// Samples outside the frame do not count either way.
/// Each sample also accepts ink one pixel away, because scaling can shift a thin stroke.
#[must_use]
fn shows_ink(frame: &Frame, samples: &[Point], ink: Rgb) -> Option<usize> {
    let visible: Vec<Point> = samples
        .iter()
        .copied()
        .filter(|sample| inside(frame, *sample))
        .collect();
    if visible.is_empty() {
        return None;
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
    (share >= REQUIRED_SHARE).then_some(visible.len() - inked)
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
    #[error("failed to write still image {path}")]
    EncodeJpeg {
        path: PathBuf,
        #[source]
        source: jpeg_encoder::EncodingError,
    },
    #[error("captured frame is smaller than its size says")]
    Truncated,
    #[error("the disk is nearly full, and keeps its room for the recording's document")]
    NoRoom,
}

/// The file name of the still taken at `at`, as the AREC convention names frames: the time in
/// milliseconds, zero-padded so names sort by time.
#[must_use]
fn file_name(at: Duration) -> String {
    format!("{:012}.jpg", at.as_millis())
}

/// The file name of the crop for `drawing`, named after the drawing rather than its frame,
/// since two drawings can share a frame, and even the millisecond they were finished in.
#[must_use]
fn crop_name(drawing: &Drawing) -> String {
    format!(
        "{:012}-{}-crop.png",
        drawing.finished.as_millis(),
        drawing.number
    )
}

/// A finished drawing whose still is saved.
pub struct Drawing {
    /// The drawing's bounds as fractions of the frame.
    pub bounds: Rect,
    pub finished: Duration,
    /// The drawing's place in the take, counting from one.
    pub number: usize,
}

/// How faithful a JPEG is, on the encoder's scale to 100: high enough that text and thin ink
/// stay sharp, at about a third of a PNG's size for a screen.
const JPEG_QUALITY: u8 = 90;

/// The pixels of `frame` as RGB rows without padding.
fn rgb(frame: &Frame) -> Result<Vec<u8>, StillError> {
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
    Ok(rgb)
}

/// Writes `frame` as a JPEG, with full color resolution so thin red ink keeps its edges.
///
/// # Errors
///
/// Returns [`StillError`] when the frame is too large for a JPEG or the file cannot be written.
pub(super) fn write_jpeg(frame: &Frame, path: &Path) -> Result<(), StillError> {
    let rgb = rgb(frame)?;
    let (Ok(width), Ok(height)) = (u16::try_from(frame.width), u16::try_from(frame.height)) else {
        return Err(StillError::Truncated);
    };
    let mut bytes = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, JPEG_QUALITY);
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
    encoder
        .encode(&rgb, width, height, jpeg_encoder::ColorType::Rgb)
        .map_err(|source| StillError::EncodeJpeg {
            path: path.to_owned(),
            source,
        })?;
    publish(&bytes, path)
}

/// Writes `frame` as an RGB PNG, without loss.
///
/// # Errors
///
/// Returns [`StillError`] when the file cannot be created or encoded.
pub(super) fn write_png(frame: &Frame, path: &Path) -> Result<(), StillError> {
    let rgb = rgb(frame)?;
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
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
    writer.finish().map_err(encode)?;
    publish(&bytes, path)
}

/// Writes an encoded image to `path` whole or not at all: into a file beside it that replaces
/// it only once every byte is written, so a full disk never leaves a cut-off image the
/// document links.
fn publish(bytes: &[u8], path: &Path) -> Result<(), StillError> {
    let create = |source| StillError::Create {
        path: path.to_owned(),
        source,
    };
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    if !room::for_picture(folder) {
        return Err(StillError::NoRoom);
    }
    // Hidden while it is written, and readable as any file the user writes, as the umask
    // allows.
    let mut partial = tempfile::Builder::new()
        .prefix(".frame.")
        .suffix(".partial")
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(folder)
        .map_err(create)?;
    partial.write_all(bytes).map_err(create)?;
    partial.persist(path).map_err(|err| create(err.error))?;
    Ok(())
}

/// Watches the frames from when a drawing was `finished` on and returns the first one it sees
/// that shows its `strokes`, given as points along each in video pixels, with the last one to its
/// end; the search sees the newest frame each time it looks, so it can skip some.
///
/// The mouse often covers the end: when no frame shows it within [`CATCH_UP`] of the first that
/// shows the drawing, the earliest one where the least of the last stroke is missing is returned.
///
/// The search is bounded in video time, not wall time, so a capture that falls behind still
/// gets its look at every drawing.
/// It stops at the frame [`STILL_WINDOW`] after the drawing, at the first of the `cuts` after
/// it, since the frames after a cut may show other things under the same ink, or when the
/// `cuts` close, once the capture is finished and no frame comes after the newest one.
///
/// Stopping or hiding ends a drawing in progress and lets no later frame show it.
/// The frame before its end is then the one, since it shows until the next frame comes.
pub async fn find_frame(
    mut frames: watch::Receiver<Option<Arc<Frame>>>,
    mut cuts: watch::Receiver<Vec<Duration>>,
    strokes: Vec<Vec<Point>>,
    finished: Duration,
) -> Option<Arc<Frame>> {
    let mut capture_finished = false;
    let mut before = None;
    let mut end = finished + STILL_WINDOW;
    // The frame where the least of the last stroke is missing so far, and how much is.
    let mut best: Option<(Arc<Frame>, usize)> = None;
    loop {
        let frame = frames.borrow_and_update().clone();
        let (last_cut, cut) = {
            let cuts = cuts.borrow_and_update();
            let (earlier, later) = cuts.split_at(cuts.partition_point(|&cut| cut < finished));
            (earlier.last().copied(), later.first().copied())
        };
        if let Some(frame) = frame {
            if frame.at >= end || cut.is_some_and(|cut| frame.at >= cut) {
                break;
            }
            if frame.at < finished {
                // One from before an earlier cut shows what the screen did before the cut.
                before = last_cut.is_none_or(|cut| frame.at >= cut).then_some(frame);
            } else if let Some(missing) = shows_strokes(&frame, &strokes, INK.color) {
                if missing == 0 {
                    return Some(frame);
                }
                if best.is_none() {
                    end = end.min(frame.at + CATCH_UP);
                }
                if best.as_ref().is_none_or(|(_, least)| missing < *least) {
                    best = Some((frame, missing));
                }
            }
        }
        if capture_finished {
            break;
        }
        // Once the capture is finished, the newest frame gets one last look.
        tokio::select! {
            biased;
            changed = cuts.changed() => capture_finished = changed.is_err(),
            changed = frames.changed() => capture_finished = changed.is_err(),
        }
    }
    best.map(|(frame, _)| frame)
        .or_else(|| before.filter(|frame| shows_strokes(frame, &strokes, INK.color).is_some()))
}

/// Saves `frame` and its region around the drawing's `bounds`; a crop that cannot be written
/// leaves the still without one.
pub async fn save_still(
    frame: Arc<Frame>,
    drawing: &Drawing,
    frames_dir: PathBuf,
) -> Option<Still> {
    let (name, crop) = (file_name(frame.at), crop_name(drawing));
    let bounds = drawing.bounds;
    let at = frame.at;
    let (path, crop_path) = (frames_dir.join(&name), frames_dir.join(&crop));
    let written = tokio::task::spawn_blocking(move || {
        write_jpeg(&frame, &path)?;
        let region = PixelRect::around(&bounds, frame.width, frame.height);
        let cropped = write_png(&frame.crop(region), &crop_path)
            .inspect_err(|err| tracing::warn!(?err, "failed to save the crop of a still"))
            .is_ok();
        Ok::<_, StillError>(cropped)
    })
    .await;
    match written {
        Ok(Ok(cropped)) => Some(Still {
            file: format!("{FRAMES_DIR}/{name}"),
            crop: cropped.then(|| format!("{FRAMES_DIR}/{crop}")),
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
    use futures_util::FutureExt as _;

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
        assert!(shows_ink(&frame, &on_line, INK).is_some());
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
        assert!(shows_ink(&frame, &elsewhere, INK).is_none());
        assert!(shows_ink(&frame, &[], INK).is_none());

        // Samples outside the frame are not ink.
        let outside = [Point { x: -3.0, y: 10.0 }, Point { x: 500.0, y: 10.0 }];
        assert!(shows_ink(&frame, &outside, INK).is_none());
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
        assert!(shows_ink(&frame, &crossing, INK).is_some());
    }

    /// A gesture shows only once each of its strokes does, so its earlier strokes cannot make
    /// up for a last one the capture does not show yet; an earlier stroke outside the frame does
    /// not count, but the last one must show.
    #[test]
    fn a_gesture_shows_once_each_of_its_strokes_does() {
        let frame = frame_with_line(64, 32);
        let row = |y| -> Vec<Point> {
            (0..10)
                .map(|index| Point {
                    x: f64::from(index) * 6.0,
                    y,
                })
                .collect()
        };
        let outside = vec![Point { x: 500.0, y: 10.0 }];
        assert!(shows_strokes(&frame, &[row(10.0), row(10.0)], INK).is_some());
        // The last stroke, or an earlier one, missing
        assert!(shows_strokes(&frame, &[row(10.0), row(10.0), row(25.0)], INK).is_none());
        assert!(shows_strokes(&frame, &[row(25.0), row(10.0)], INK).is_none());
        // An earlier stroke outside the frame does not count, but the last one must show
        assert!(shows_strokes(&frame, &[outside.clone(), row(10.0)], INK).is_some());
        assert!(shows_strokes(&frame, &[row(10.0), outside], INK).is_none());
        assert!(shows_strokes(&frame, &[], INK).is_none());
    }

    /// The frame with the line through row 10, captured at `at`.
    fn frame_at(at: Duration) -> Arc<Frame> {
        Arc::new(Frame {
            at,
            ..frame_with_line(64, 32)
        })
    }

    /// Points along the line through row 10.
    fn line() -> Vec<Point> {
        (0..10)
            .map(|index| Point {
                x: f64::from(index) * 6.0,
                y: 10.0,
            })
            .collect()
    }

    /// Searches for the line through row 10 from one second on, as frames arrive, and saves
    /// the frame found.
    fn search(
        frames: &watch::Sender<Option<Arc<Frame>>>,
        cuts: &watch::Sender<Vec<Duration>>,
        frames_dir: &Path,
    ) -> tokio::task::JoinHandle<Option<Still>> {
        let (frames, cuts) = (frames.subscribe(), cuts.subscribe());
        let frames_dir = frames_dir.to_owned();
        tokio::spawn(async move {
            let finished = Duration::from_secs(1);
            let frame = find_frame(frames, cuts, vec![line()], finished).await?;
            let drawing = Drawing {
                bounds: Rect {
                    x: 0.0,
                    y: 0.25,
                    width: 1.0,
                    height: 0.1,
                },
                finished,
                number: 1,
            };
            save_still(frame, &drawing, frames_dir).await
        })
    }

    /// A capture that falls behind delivers the drawing's frame long after it in wall time, but
    /// at its time in the video, so the search still finds it.
    #[tokio::test(start_paused = true)]
    async fn a_late_frame_inside_the_window_is_the_still() -> eyre::Result<()> {
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-late-still-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir)?;
        let frames = watch::Sender::new(Some(frame_at(Duration::from_millis(900))));
        let cuts = watch::Sender::new(Vec::new());
        let still = search(&frames, &cuts, &frames_dir);
        tokio::time::sleep(Duration::from_secs(5)).await;
        frames.send_replace(Some(frame_at(Duration::from_millis(2_400))));
        let still = still.await?.ok_or_else(|| eyre::eyre!("no still"))?;
        assert_eq!(still.at, Duration::from_millis(2_400));
        // The crop is named after the drawing, finished at one second.
        assert_eq!(
            still.crop.as_deref(),
            Some("frames/000000001000-1-crop.png")
        );
        assert!(frames_dir.join("000000001000-1-crop.png").exists());
        std::fs::remove_dir_all(&frames_dir)?;
        Ok(())
    }

    /// The first frame that shows most of a drawing can lack its end, which follows within a few
    /// frames; one that never shows, as under the mouse, is not waited for.
    #[test]
    fn a_still_shows_a_drawing_to_its_end() {
        // A frame at `ms` with the line drawn as far as the column `end`.
        let drawn_to = |ms: u64, end: usize| {
            let blank = vec![0xFF; 64 * 4 * 32];
            let line = frame_with_line(64, 32);
            let mut pixels = blank;
            let row = 10 * line.stride..10 * line.stride + end * 4;
            pixels[row.clone()].copy_from_slice(&line.pixels.as_ref().as_ref()[row]);
            Some(Arc::new(Frame {
                at: Duration::from_millis(ms),
                pixels: Box::new(pixels),
                ..line
            }))
        };
        // When the frame was captured that the search takes, once it has seen each of these.
        let taken = |shown: Vec<Option<Arc<Frame>>>| {
            let frames = watch::Sender::new(None);
            let cuts = watch::Sender::new(Vec::new());
            let finished = Duration::from_secs(1);
            let strokes = vec![line()];
            let search = find_frame(frames.subscribe(), cuts.subscribe(), strokes, finished);
            let mut search = std::pin::pin!(search);
            for frame in shown {
                assert!(
                    search.as_mut().now_or_never().is_none(),
                    "it took a frame too early"
                );
                frames.send_replace(frame);
            }
            search.now_or_never().flatten().map(|frame| frame.at)
        };

        let lagging = vec![
            drawn_to(1_017, 40),
            drawn_to(1_033, 40),
            drawn_to(1_050, 64),
        ];
        assert_eq!(taken(lagging), Some(Duration::from_millis(1_050)));

        let covered = vec![
            drawn_to(1_017, 40),
            drawn_to(1_033, 52),
            drawn_to(1_050, 52),
            drawn_to(1_117, 64),
        ];
        assert_eq!(taken(covered), Some(Duration::from_millis(1_033)));
    }

    /// The frame at the end of the window is past it, so the search ends without a still.
    #[tokio::test]
    async fn the_search_ends_past_its_window() -> eyre::Result<()> {
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-past-still-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir)?;
        let frames = watch::Sender::new(None);
        let cuts = watch::Sender::new(Vec::new());
        let past = search(&frames, &cuts, &frames_dir);
        frames.send_replace(Some(frame_at(Duration::from_millis(2_500))));
        assert!(past.await?.is_none());
        assert_eq!(std::fs::read_dir(&frames_dir)?.count(), 0);
        std::fs::remove_dir_all(&frames_dir)?;
        Ok(())
    }

    /// Once the capture is finished, the newest frame gets a last look, and is the still when it
    /// shows the drawing.
    #[tokio::test]
    async fn a_finished_capture_ends_the_search_after_its_last_frame() -> eyre::Result<()> {
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-last-still-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir)?;
        let frames = watch::Sender::new(Some(frame_at(Duration::from_millis(900))));
        let cuts = watch::Sender::new(Vec::new());
        let last = search(&frames, &cuts, &frames_dir);
        // The search has looked at the frame before its drawing and waits.
        tokio::task::yield_now().await;
        frames.send_replace(Some(frame_at(Duration::from_millis(1_200))));
        // Closing the cuts finishes the capture.
        // ast-grep-ignore: no-explicit-drop
        drop(cuts);
        let still = last.await?.ok_or_else(|| eyre::eyre!("no still"))?;
        assert_eq!(still.at, Duration::from_millis(1_200));

        std::fs::remove_dir_all(&frames_dir)?;
        Ok(())
    }

    /// Stopping, which finishes the capture, and hiding, which cuts, let no frame after a drawing
    /// show it, so the frame it ended on does.
    #[tokio::test]
    async fn the_frame_an_interrupted_drawing_ended_on_is_its_still() -> eyre::Result<()> {
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-interrupted-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir)?;
        let ended_on = Duration::from_millis(900);

        let frames = watch::Sender::new(Some(frame_at(ended_on)));
        let cuts = watch::Sender::new(Vec::new());
        let stopped = search(&frames, &cuts, &frames_dir);
        // ast-grep-ignore: no-explicit-drop
        drop(cuts);
        let still = stopped.await?.ok_or_else(|| eyre::eyre!("no still"))?;
        assert_eq!(still.at, ended_on);

        let frames = watch::Sender::new(Some(frame_at(ended_on)));
        let cuts = watch::Sender::new(vec![Duration::from_millis(1_010)]);
        let hidden = search(&frames, &cuts, &frames_dir);
        // The search has looked at the frame before the cut and waits.
        tokio::task::yield_now().await;
        frames.send_replace(Some(frame_at(Duration::from_millis(1_020))));
        let still = hidden.await?.ok_or_else(|| eyre::eyre!("no still"))?;
        assert_eq!(still.at, ended_on);

        // One from before an earlier cut, which shows what the screen did before it, does not
        // stand in, nor does one without the ink.
        let frames = watch::Sender::new(Some(frame_at(ended_on)));
        let cuts = watch::Sender::new(vec![Duration::from_millis(950)]);
        let after_a_cut = search(&frames, &cuts, &frames_dir);
        // ast-grep-ignore: no-explicit-drop
        drop(cuts);
        assert!(after_a_cut.await?.is_none());

        let blank = Frame {
            at: ended_on,
            pixels: Box::new(vec![0xFF_u8; 64 * 4 * 32]),
            ..frame_with_line(64, 32)
        };
        let frames = watch::Sender::new(Some(Arc::new(blank)));
        let cuts = watch::Sender::new(Vec::new());
        let without_ink = search(&frames, &cuts, &frames_dir);
        // ast-grep-ignore: no-explicit-drop
        drop(cuts);
        assert!(without_ink.await?.is_none());
        std::fs::remove_dir_all(&frames_dir)?;
        Ok(())
    }

    #[test]
    fn names_stills_by_their_time() {
        assert_eq!(file_name(Duration::from_millis(8_433)), "000000008433.jpg");
    }

    #[test]
    fn writes_a_png_with_rgb_channel_order() {
        let directory =
            std::env::temp_dir().join(format!("screenyap-still-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("frame.png");
        write_png(&frame_with_line(16, 16), &path).unwrap();
        // Only the finished image is left, with no partial file beside it.
        let names: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["frame.png"]);

        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buffer).unwrap();

        // Row 10 holds the line, written as red, green, blue.
        let line = 10 * 16 * 3;
        assert_eq!(&buffer[line..line + 3], &[0xF0, 0x38, 0x60]);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
