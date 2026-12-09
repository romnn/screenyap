//! Frame strips: a few small frames from around each drawing, read back from the finished video,
//! so the motion a speaker points at shows without decoding the video.

use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use super::stills::write_png;
use crate::arec::Strip;
use crate::platform;
use crate::video::Frame;

/// The frames in a strip, at most, and how many go in a row.
const FRAMES: u32 = 8;
const COLUMNS: u32 = 4;

/// The longest edge of a frame in a strip, which keeps a strip of eight about half a megapixel.
const LONG_EDGE: u32 = 320;

/// How long before a drawing starts and after it ends a strip reaches.
const BEFORE: Duration = Duration::from_secs(1);
const AFTER: Duration = Duration::from_secs(1);

/// The dark line between the frames of a strip, in pixels.
const GAP: u32 = 4;

/// A strip of the frames of `video` around each drawing, from its start to its end, saved in
/// `frames_dir`; `length` is the video's, when the capture knows it.
///
/// A drawing whose strip cannot be read or written gets none; the reason is logged.
pub fn strips(
    video: &Path,
    frames_dir: &Path,
    drawings: &[Range<Duration>],
    cuts: &[Duration],
    length: Option<Duration>,
) -> Vec<Option<Strip>> {
    drawings
        .iter()
        .map(|drawing| {
            strip(
                video,
                frames_dir,
                drawing.end,
                window(drawing, cuts, length),
            )
        })
        .collect()
}

/// The strip of the frames of `video` in `window`, named after `finished`, the drawing's moment.
fn strip(
    video: &Path,
    frames_dir: &Path,
    finished: Duration,
    window: Range<Duration>,
) -> Option<Strip> {
    let frames = platform::read_frames(video, &times(&window), LONG_EDGE)
        .inspect_err(|err| tracing::warn!(?err, "failed to read the frames of a strip"))
        .ok()?;
    let mut frames: Vec<Frame> = frames
        .into_iter()
        .filter(|frame| window.contains(&frame.at))
        .collect();
    frames.dedup_by_key(|frame| frame.at);
    if frames.len() < 2 {
        tracing::debug!(?window, "too few frames around a drawing for a strip");
        return None;
    }
    let name = format!("{:012}-strip.png", finished.as_millis());
    write_png(&grid(&frames), &frames_dir.join(&name))
        .inspect_err(|err| tracing::warn!(?err, "failed to save a frame strip"))
        .ok()?;
    Some(Strip {
        file: format!("{}/{name}", super::FRAMES_DIR),
        at: frames.iter().map(|frame| frame.at).collect(),
    })
}

/// The stretch a strip of `drawing` shows: from [`BEFORE`] it to [`AFTER`] it, kept between the
/// cuts around it so a strip never joins two sides of a cut, and within the video's `length`.
fn window(
    drawing: &Range<Duration>,
    cuts: &[Duration],
    length: Option<Duration>,
) -> Range<Duration> {
    let (started, finished) = (drawing.start, drawing.end);
    let cut_before = cuts.iter().copied().filter(|cut| *cut <= started).max();
    let cut_after = cuts.iter().copied().filter(|cut| *cut > finished).min();
    let start = started
        .saturating_sub(BEFORE)
        .max(cut_before.unwrap_or_default());
    let end = [cut_after, length]
        .into_iter()
        .flatten()
        .fold(finished + AFTER, Duration::min);
    start..end
}

/// The middles of [`FRAMES`] equal parts of `window`.
fn times(window: &Range<Duration>) -> Vec<Duration> {
    let Some(span) = window.end.checked_sub(window.start) else {
        return Vec::new();
    };
    (0..FRAMES)
        .map(|part| window.start + span * (2 * part + 1) / (2 * FRAMES))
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

    /// A strip reaches a second either side of its drawing, in eight even steps.
    #[test]
    fn a_strip_spans_a_second_either_side_of_its_drawing() {
        let drawing = Duration::from_secs(10)..Duration::from_secs(12);
        let times = times(&window(&drawing, &[], None));
        let millis: Vec<u128> = times.iter().map(Duration::as_millis).collect();
        assert_eq!(
            millis,
            [9250, 9750, 10250, 10750, 11250, 11750, 12250, 12750]
        );
    }

    /// A strip stays between the cuts around its drawing, so it never shows both sides of one.
    #[test]
    fn a_strip_stays_between_the_cuts_around_its_drawing() {
        let cuts = [Duration::from_millis(9_600), Duration::from_millis(12_400)];
        let drawing = Duration::from_secs(10)..Duration::from_secs(12);
        assert_eq!(window(&drawing, &cuts, None), cuts[0]..cuts[1]);
    }

    /// A drawing finished just before the take stopped gets a strip that ends with the video,
    /// so none of its frames are asked for past the end.
    #[test]
    fn a_strip_ends_with_the_video() {
        let drawing = Duration::from_secs(10)..Duration::from_secs(12);
        let length = Duration::from_millis(12_300);
        assert_eq!(window(&drawing, &[], Some(length)).end, length);
    }

    /// A drawing in a real video gets a strip of eight frames around it, read back through the
    /// platform's decoder and saved as one image.
    #[test]
    fn a_drawing_in_a_video_gets_a_strip_of_its_frames() {
        let video =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/three-seconds.mp4");
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-strips-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir).unwrap();
        let drawing = Duration::from_millis(1_200)..Duration::from_millis(1_500);

        let strips = strips(
            &video,
            &frames_dir,
            std::slice::from_ref(&drawing),
            &[],
            None,
        );

        let strip = strips[0].as_ref().expect("the drawing has a strip");
        assert_eq!(strip.at.len(), 8);
        // Every time is a real frame's of the 60 fps video, not the time a seek asked for:
        // the first wanted time, 343.75 ms, falls between frames.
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
        assert!(
            strip
                .at
                .first()
                .is_some_and(|first| *first >= Duration::from_millis(200))
        );
        assert!(
            strip
                .at
                .last()
                .is_some_and(|last| *last < Duration::from_millis(2_500))
        );
        let image = frames_dir.join("000000001500-strip.png");
        let decoder = png::Decoder::new(std::io::BufReader::new(
            std::fs::File::open(&image).unwrap(),
        ));
        let info = decoder.read_info().unwrap().info().clone();
        assert_eq!(
            (info.width, info.height),
            (4 * 320 + 3 * GAP, 2 * 180 + GAP)
        );
        std::fs::remove_dir_all(&frames_dir).unwrap();
    }

    /// Where the encoder dropped frames, the frame read for a time inside the gap is the one
    /// still on screen then, from before the gap, and the first frame after the gap stays for
    /// the times it shows.
    ///
    /// The fixture's frames stop at 0.983 s, a keyframe a seek lands on, and resume at 1.6 s.
    #[test]
    fn a_time_inside_a_gap_reads_the_frame_before_it() {
        let video = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/gap.mp4");
        let wanted = [1_250, 1_600, 1_700].map(Duration::from_millis);
        let frames = platform::read_frames(&video, &wanted, LONG_EDGE).unwrap();
        let at: Vec<u128> = frames.iter().map(|frame| frame.at.as_millis()).collect();
        assert_eq!(at, [983, 1600, 1700]);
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
