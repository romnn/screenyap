//! Frames of the screen for speech that no drawing covers, so a remark about the screen, such as
//! "look at these here" while scrolling, has a picture of what it refers to.

use std::path::Path;
use std::time::Duration;

use super::stills::write_png;
use crate::arec::{DrawMoment, SpeechFrame};
use crate::platform;
use crate::transcribe::Segment;

/// The longest edge of a frame of speech: large enough to read a page's headings and layout,
/// small enough that a take with many remarks stays light to read.
const LONG_EDGE: u32 = 1280;

/// How far before a drawing starts and after it ends its moment's pictures reach, as its strip
/// does, so speech in that stretch is covered.
const REACH: Duration = Duration::from_secs(1);

/// The starts of the `segments` that no moment's pictures cover.
pub fn uncovered(segments: &[Segment], moments: &[DrawMoment]) -> Vec<Duration> {
    segments
        .iter()
        .filter(|segment| {
            !moments.iter().any(|moment| {
                segment.start <= moment.finished + REACH
                    && moment.started.saturating_sub(REACH) <= segment.end
            })
        })
        .map(|segment| segment.start)
        .collect()
}

/// Saves the frame of `video` at each of `starts`, in order, in `frames_dir`, and returns those
/// it saved.
///
/// A frame that cannot be read or written is left out; the reason is logged.
pub fn save(video: &Path, frames_dir: &Path, starts: &[Duration]) -> Vec<SpeechFrame> {
    let frames = match platform::read_frames(video, starts, |frame| frame.shrink(LONG_EDGE)) {
        Ok(frames) => frames,
        Err(err) => {
            tracing::warn!(?err, "failed to read the frames of the speech");
            return Vec::new();
        }
    };
    // A frame shows the screen from its time to the next one's, so each start takes the last
    // frame read at or before it, a frame being read for each start that has one.
    let half_frame = Duration::from_secs(1) / (2 * platform::FRAMES_PER_SECOND);
    starts
        .iter()
        .filter_map(|&start| {
            let frame = frames
                .iter()
                .rev()
                .find(|frame| frame.at <= start + half_frame)?;
            let name = format!("{:012}-speech.png", start.as_millis());
            write_png(frame, &frames_dir.join(&name))
                .inspect_err(|err| tracing::warn!(?err, "failed to save a frame of the speech"))
                .ok()?;
            Some(SpeechFrame {
                start,
                file: format!("{}/{name}", super::FRAMES_DIR),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drawing::Shape;
    use crate::geometry::Rect;

    fn segment(start: u64, end: u64) -> Segment {
        Segment {
            start: Duration::from_millis(start),
            end: Duration::from_millis(end),
            text: String::new(),
        }
    }

    /// Speech during a drawing, or within a second of it, is covered by its moment; speech
    /// further away gets a frame of its own.
    #[test]
    fn speech_away_from_every_drawing_is_uncovered() {
        let moment = DrawMoment {
            shape: Shape::Rectangle,
            started: Duration::from_secs(10),
            finished: Duration::from_secs(12),
            still: None,
            strip: None,
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 0.1,
                height: 0.1,
            },
        };
        let segments = [
            segment(0, 5_000),
            segment(5_000, 9_500),
            segment(12_500, 20_000),
            segment(21_000, 25_000),
        ];
        assert_eq!(
            uncovered(&segments, std::slice::from_ref(&moment)),
            [Duration::ZERO, Duration::from_secs(21)]
        );
    }

    /// Each uncovered start in a real video gets its frame, named after the start.
    #[test]
    fn each_start_gets_a_frame_of_the_video() {
        let video =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/three-seconds.mp4");
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-speech-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir).unwrap();

        let saved = save(
            &video,
            &frames_dir,
            &[Duration::from_millis(500), Duration::from_millis(2_000)],
        );

        let files: Vec<&str> = saved.iter().map(|frame| frame.file.as_str()).collect();
        assert_eq!(
            files,
            [
                "frames/000000000500-speech.png",
                "frames/000000002000-speech.png"
            ]
        );
        assert!(frames_dir.join("000000002000-speech.png").exists());
        std::fs::remove_dir_all(&frames_dir).unwrap();
    }
}
