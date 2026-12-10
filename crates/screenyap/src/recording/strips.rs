//! Frame strips: a few frames of the region around each drawing, from just before it and just
//! after it, read back from the finished video, so the change a speaker points at shows without
//! decoding the video.

use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use super::stills::write_jpeg;
use crate::arec::Strip;
use crate::geometry::Rect;
use crate::platform;
use crate::video::{Frame, PixelRect};

/// The frames in a strip, at most, half from before the drawing and half from after it, and how
/// many go in a row.
const FRAMES: u32 = 8;
const COLUMNS: u32 = 4;

/// The longest edge of a frame in a strip; a region around a drawing usually fits, so its text
/// stays at the video's own resolution.
const LONG_EDGE: u32 = 480;

/// How long before a drawing starts and after it ends a strip reaches.
const BEFORE: Duration = Duration::from_secs(1);
const AFTER: Duration = Duration::from_secs(1);

/// The dark line between the frames of a strip, in pixels.
const GAP: u32 = 4;

/// A drawing to make a strip for.
pub struct Drawing {
    pub started: Duration,
    pub finished: Duration,
    /// The drawing's bounds as fractions of the frame.
    pub bounds: Rect,
}

/// A strip of the frames of `video` around each drawing, saved in `frames_dir`; `length` is the
/// video's, when the capture knows it.
///
/// A drawing whose strip cannot be read or written gets none; the reason is logged.
pub fn strips(
    video: &Path,
    frames_dir: &Path,
    drawings: &[Drawing],
    cuts: &[Duration],
    length: Option<Duration>,
) -> Vec<Option<Strip>> {
    drawings
        .iter()
        .zip(1..)
        .map(|(drawing, number)| {
            strip(
                video,
                frames_dir,
                drawing,
                number,
                &window(drawing, cuts, length),
            )
        })
        .collect()
}

/// The strip of the frames of `video` in `window`, of the region around `drawing`, named after
/// the drawing's moment.
fn strip(
    video: &Path,
    frames_dir: &Path,
    drawing: &Drawing,
    number: usize,
    window: &Window,
) -> Option<Strip> {
    // Each side is read on its own and keeps only its own frames, so a frame read for the time
    // after the drawing never stands in for the time before it.
    let mut frames = Vec::new();
    for stretch in [&window.before, &window.after] {
        let read = platform::read_frames(video, &times(stretch), |_, frame| {
            let crop = frame.crop(PixelRect::around(
                &drawing.bounds,
                frame.width,
                frame.height,
            ));
            if crop.width.max(crop.height) <= LONG_EDGE {
                crop
            } else {
                crop.shrink(LONG_EDGE)
            }
        })
        .inspect_err(|err| tracing::warn!(?err, "failed to read the frames of a strip"))
        .ok()?;
        frames.extend(read.into_iter().filter(|frame| stretch.contains(&frame.at)));
    }
    frames.dedup_by_key(|frame| frame.at);
    if frames.len() < 2 {
        tracing::debug!(?window, "too few frames around a drawing for a strip");
        return None;
    }
    // Named after the drawing's time and its place in the take, which no two drawings share.
    let name = format!("{:012}-{number}-strip.jpg", drawing.finished.as_millis());
    write_jpeg(&grid(&frames), &frames_dir.join(&name))
        .inspect_err(|err| tracing::warn!(?err, "failed to save a frame strip"))
        .ok()?;
    Some(Strip {
        file: format!("{}/{name}", super::FRAMES_DIR),
        at: frames.iter().map(|frame| frame.at).collect(),
    })
}

/// What a strip shows: the stretch before its drawing started and the one after it was
/// finished.
#[derive(Debug)]
struct Window {
    before: Range<Duration>,
    after: Range<Duration>,
}

/// The stretches a strip of `drawing` shows: [`BEFORE`] it and [`AFTER`] it, kept between the
/// cuts around it so a strip never joins two sides of a cut, and within the video's `length`.
fn window(drawing: &Drawing, cuts: &[Duration], length: Option<Duration>) -> Window {
    let (started, finished) = (drawing.started, drawing.finished);
    let cut_before = cuts.iter().copied().filter(|cut| *cut <= started).max();
    let cut_after = cuts.iter().copied().filter(|cut| *cut > finished).min();
    let start = started
        .saturating_sub(BEFORE)
        .max(cut_before.unwrap_or_default());
    let end = [cut_after, length]
        .into_iter()
        .flatten()
        .fold(finished + AFTER, Duration::min);
    let length = length.unwrap_or(Duration::MAX);
    Window {
        before: start..started.min(length),
        after: finished..end,
    }
}

/// The middles of `FRAMES / 2` equal parts of `stretch`, none when it has no length.
fn times(stretch: &Range<Duration>) -> Vec<Duration> {
    if stretch.is_empty() {
        return Vec::new();
    }
    let parts = FRAMES / 2;
    let span = stretch.end.saturating_sub(stretch.start);
    (0..parts)
        .map(|part| stretch.start + span * (2 * part + 1) / (2 * parts))
        .collect()
}

/// `frames`, which share a size, laid out left to right and then top to bottom, with a dark
/// line between them.
fn grid(frames: &[Frame]) -> Frame {
    let (width, height) = frames
        .first()
        .map_or((0, 0), |frame| (frame.width, frame.height));
    let count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
    let columns = count.min(COLUMNS);
    let rows = count.div_ceil(COLUMNS);
    let grid_width = columns * width + (columns - 1) * GAP;
    let grid_height = rows * height + (rows - 1) * GAP;
    let stride = usize::try_from(grid_width).unwrap_or(0) * 4;
    let mut pixels = vec![0_u8; stride * usize::try_from(grid_height).unwrap_or(0)];
    for (index, frame) in (0..count).zip(frames) {
        let left = (index % COLUMNS) * (width + GAP);
        let top = (index / COLUMNS) * (height + GAP);
        let source = frame.pixels.as_ref().as_ref();
        for row in 0..frame.height.min(height) {
            let from = usize::try_from(row).unwrap_or(0) * frame.stride;
            let to = usize::try_from(top + row).unwrap_or(0) * stride
                + usize::try_from(left).unwrap_or(0) * 4;
            let length = usize::try_from(frame.width.min(width)).unwrap_or(0) * 4;
            if let (Some(source), Some(target)) = (
                source.get(from..from + length),
                pixels.get_mut(to..to + length),
            ) {
                target.copy_from_slice(source);
            }
        }
    }
    Frame {
        at: frames.first().map_or(Duration::ZERO, |frame| frame.at),
        width: grid_width,
        height: grid_height,
        stride,
        pixels: Box::new(pixels),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawing(started: u64, finished: u64) -> Drawing {
        Drawing {
            started: Duration::from_millis(started),
            finished: Duration::from_millis(finished),
            bounds: Rect {
                x: 0.25,
                y: 0.25,
                width: 0.25,
                height: 0.25,
            },
        }
    }

    /// A strip takes four frames from the second before its drawing and four from the second
    /// after it, none from while it is drawn.
    #[test]
    fn a_strip_shows_the_second_before_and_after_its_drawing() {
        let window = window(&drawing(10_000, 12_000), &[], None);
        let times = [times(&window.before), times(&window.after)].concat();
        let millis: Vec<u128> = times.iter().map(Duration::as_millis).collect();
        assert_eq!(millis, [9125, 9375, 9625, 9875, 12125, 12375, 12625, 12875]);
    }

    /// A strip stays between the cuts around its drawing, so it never shows both sides of one.
    #[test]
    fn a_strip_stays_between_the_cuts_around_its_drawing() {
        let cuts = [Duration::from_millis(9_600), Duration::from_millis(12_400)];
        let window = window(&drawing(10_000, 12_000), &cuts, None);
        assert_eq!(window.before.start, cuts[0]);
        assert_eq!(window.after.end, cuts[1]);
    }

    /// A drawing finished just before the take stopped gets a strip that ends with the video,
    /// so none of its frames are asked for past the end, and one started at the very beginning
    /// gets frames from after it only.
    #[test]
    fn a_strip_keeps_to_the_video() {
        let length = Duration::from_millis(12_300);
        assert_eq!(
            window(&drawing(10_000, 12_000), &[], Some(length))
                .after
                .end,
            length
        );
        let first = window(&drawing(0, 500), &[], None);
        assert_eq!(times(&first.before), []);
        assert_eq!(times(&first.after).len(), 4);
        // A drawing begun after the last frame that reached the file asks for none past it.
        let late = window(&drawing(3_900, 4_000), &[], Some(Duration::from_secs(3)));
        assert!(
            times(&late.before)
                .iter()
                .all(|at| *at < Duration::from_secs(3))
        );
        assert_eq!(times(&late.after), []);
    }

    /// A drawing in a real video gets a strip of eight frames of the region around it, read
    /// back through the platform's decoder and saved as one image.
    #[test]
    fn a_drawing_in_a_video_gets_a_strip_of_its_frames() {
        let video =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/three-seconds.mp4");
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-strips-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir).unwrap();

        let strips = strips(&video, &frames_dir, &[drawing(1_200, 1_500)], &[], None);

        let strip = strips[0].as_ref().expect("the drawing has a strip");
        assert_eq!(strip.at.len(), 8);
        // Every time is a real frame's of the 60 fps video, not the time a seek asked for:
        // the first wanted time, 325 ms, falls between frames.
        let on_a_frame = |at: &Duration| {
            let frames = at.as_secs_f64() * 60.0;
            (frames - frames.round()).abs() < 0.01
        };
        assert!(strip.at.iter().all(on_a_frame), "{:?}", strip.at);
        assert!(
            strip.at.windows(2).all(|pair| pair[0] < pair[1]),
            "{:?}",
            strip.at
        );
        let during = Duration::from_millis(1_200)..Duration::from_millis(1_500);
        assert!(
            strip.at.iter().all(|at| !during.contains(at)),
            "{:?}",
            strip.at
        );
        let image = std::fs::read(frames_dir.join("000000001500-1-strip.jpg")).unwrap();
        // A baseline JPEG's frame header, `FF C0`, gives its height and then its width.
        let header = image
            .windows(2)
            .position(|marker| marker == [0xFF, 0xC0])
            .unwrap();
        let side = |at: usize| u32::from(u16::from_be_bytes([image[at], image[at + 1]]));
        // The region around the drawing is 240 pixels wide, the smallest a region gets, and
        // as tall as the 180-pixel video, at the video's own resolution.
        assert_eq!(
            (side(header + 7), side(header + 5)),
            (4 * 240 + 3 * GAP, 2 * 180 + GAP)
        );
        std::fs::remove_dir_all(&frames_dir).unwrap();
    }

    /// Where the encoder dropped frames, the frame read for a time inside the gap is the one
    /// still on screen then, from before the gap, and the first frame after the gap stays for
    /// the times it shows.
    ///
    /// The fixture's frames stop at 0.983 s, a keyframe a seek lands on, and resume at 1.6 s,
    /// in a plain MP4 and in the fragmented one the recorder writes, where a seek lands at the
    /// time asked for rather than at the keyframe.
    #[test]
    fn a_time_inside_a_gap_reads_the_frame_before_it() {
        for fixture in ["gap.mp4", "gap-fragmented.mp4"] {
            let video = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/recording/fixtures")
                .join(fixture);
            let wanted = [1_250, 1_600, 1_700].map(Duration::from_millis);
            let frames = platform::read_frames(&video, &wanted, |_, frame| frame).unwrap();
            let at: Vec<u128> = frames.iter().map(|frame| frame.at.as_millis()).collect();
            assert_eq!(at, [983, 1600, 1700], "{fixture}");
        }
    }

    /// Where the encoder dropped frames after a drawing, the frame on screen then is from before
    /// it and is left out, so the after half never shows the screen from before the drawing.
    #[test]
    fn a_strip_keeps_each_half_to_its_side_of_the_drawing() {
        let video =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/gap-fragmented.mp4");
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-strip-sides-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir).unwrap();

        let strips = strips(&video, &frames_dir, &[drawing(1_000, 1_250)], &[], None);

        let strip = strips[0].as_ref().expect("the drawing has a strip");
        let (before, after): (Vec<Duration>, Vec<Duration>) = strip
            .at
            .iter()
            .partition(|at| **at < Duration::from_millis(1_000));
        assert_eq!(before.len(), 4, "{:?}", strip.at);
        assert!(
            after.iter().all(|at| *at >= Duration::from_millis(1_250)),
            "{:?}",
            strip.at
        );
        std::fs::remove_dir_all(&frames_dir).unwrap();
    }

    /// Eight frames make two rows of four, with a dark line between them.
    #[test]
    fn eight_frames_make_two_rows_of_four() {
        let frame = |at| Frame {
            at: Duration::from_millis(at),
            width: 16,
            height: 9,
            stride: 64,
            pixels: Box::new(vec![255_u8; 64 * 9]),
        };
        let frames: Vec<Frame> = (0..8).map(frame).collect();
        let strip = grid(&frames);
        assert_eq!((strip.width, strip.height), (4 * 16 + 3 * GAP, 2 * 9 + GAP));
        assert_eq!(strip.pixel(0, 0).map(|color| color.red), Some(255));
        assert_eq!(strip.pixel(16, 0).map(|color| color.red), Some(0));
    }
}
