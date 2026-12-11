//! Frames of the screen for speech that no drawing covers, so a remark about the screen, such as
//! "look at these here" while scrolling, has a picture of what it refers to.

use std::ops::RangeInclusive;
use std::path::Path;
use std::time::Duration;

use super::stills::write_jpeg;
use crate::arec::{DrawMoment, SpeechFrame};
use crate::platform;
use crate::transcribe::Segment;

/// The longest edge of a frame of speech: large enough to read a page's headings and layout,
/// small enough that a take with many remarks stays light to read.
const LONG_EDGE: u32 = 1280;

/// Free space a recording's folder keeps for its document: no frame of speech is written that
/// would leave less, since the frames are optional and `recording.arec` is not.
const RESERVE_BYTES: u64 = 256 * 1024 * 1024;

/// Free files, inodes, a recording's folder keeps for its document, by the same reasoning.
const RESERVE_FILES: u64 = 1024;

/// A transcript segment that no moment's pictures cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uncovered {
    /// The segment's place in the transcript, counting from one, which names its frame.
    pub number: usize,
    pub start: Duration,
}

/// The `segments` that no moment's pictures cover: none of them falls between the first and
/// the last picture of a moment, its still and strip.
pub fn uncovered(segments: &[Segment], moments: &[DrawMoment]) -> Vec<Uncovered> {
    let pictured: Vec<RangeInclusive<Duration>> = moments
        .iter()
        .filter_map(|moment| {
            let times = moment.still.iter().map(|still| still.at).chain(
                moment
                    .strip
                    .iter()
                    .flat_map(|strip| strip.at.iter().copied()),
            );
            let first = times.clone().min()?;
            let last = times.max()?;
            Some(first..=last)
        })
        .collect();
    segments
        .iter()
        .zip(1..)
        .filter(|(segment, _)| {
            !pictured
                .iter()
                .any(|span| segment.start <= *span.end() && *span.start() <= segment.end)
        })
        .map(|(segment, number)| Uncovered {
            number,
            start: segment.start,
        })
        .collect()
}

/// Saves the frame of `video` on screen at the start of each `wanted` segment in `frames_dir`,
/// one at a time as each is read, and returns those it saved.
///
/// A frame that cannot be read or written is left out, and the reason logged; so is every frame
/// once the disk is nearly full.
pub fn save(video: &Path, frames_dir: &Path, wanted: &[Uncovered]) -> Vec<SpeechFrame> {
    // The reader wants its times in order and once each; lines that start together share a
    // frame.
    let mut starts: Vec<Duration> = wanted.iter().map(|segment| segment.start).collect();
    starts.sort_unstable();
    starts.dedup();
    let mut saved = Vec::new();
    let read = platform::read_frames(video, &starts, |start, frame| {
        let lines: Vec<usize> = wanted
            .iter()
            .filter(|segment| segment.start == start)
            .map(|segment| segment.number)
            .collect();
        let Some(&first) = lines.first() else {
            return;
        };
        if !has_room(frames_dir) {
            tracing::warn!("the disk is nearly full, so speech gets no frame of the screen");
            return;
        }
        let name = format!("{:012}-{first}-speech.jpg", start.as_millis());
        match write_jpeg(&frame.shrink(LONG_EDGE), &frames_dir.join(&name)) {
            Ok(()) => saved.extend(lines.into_iter().map(|line| SpeechFrame {
                line,
                file: format!("{}/{name}", super::FRAMES_DIR),
            })),
            Err(err) => tracing::warn!(?err, "failed to save a frame of the speech"),
        }
    });
    if let Err(err) = read {
        tracing::warn!(?err, "failed to read the frames of the speech");
    }
    saved
}

/// Whether the disk holding `folder` keeps [`RESERVE_BYTES`] and [`RESERVE_FILES`] free; a disk
/// that cannot say keeps the room for the document.
///
/// A filesystem without a fixed number of files, such as btrfs, reports none in all, and has no
/// limit on them.
fn has_room(folder: &Path) -> bool {
    rustix::fs::statvfs(folder).is_ok_and(|stats| {
        stats.f_bavail.saturating_mul(stats.f_frsize) >= RESERVE_BYTES
            && (stats.f_files == 0 || stats.f_favail >= RESERVE_FILES)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arec::{Still, Strip};
    use crate::drawing::Shape;
    use crate::geometry::Rect;

    fn segment(start: u64, end: u64) -> Segment {
        Segment {
            start: Duration::from_millis(start),
            end: Duration::from_millis(end),
            text: String::new(),
        }
    }

    /// Speech while a moment's pictures were taken is covered by it; speech outside them, and
    /// speech near a drawing that has no pictures, gets a frame of its own.
    #[test]
    fn speech_outside_every_moments_pictures_is_uncovered() {
        let moment = |still: Option<u64>, strip: &[u64]| DrawMoment {
            shape: Shape::Rectangle,
            strokes: 1,
            started: Duration::from_secs(10),
            finished: Duration::from_secs(12),
            still: still.map(|at| Still {
                file: String::new(),
                crop: None,
                at: Duration::from_millis(at),
            }),
            strip: (!strip.is_empty()).then(|| Strip {
                file: String::new(),
                at: strip.iter().copied().map(Duration::from_millis).collect(),
            }),
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 0.1,
                height: 0.1,
            },
        };
        // The strip was cut short at 12.2 s, so speech from 12.4 s on is not pictured.
        let pictured = moment(Some(12_050), &[9_100, 9_900, 12_100, 12_150]);
        let unpictured = moment(None, &[]);
        let segments = [
            segment(0, 5_000),
            segment(5_000, 9_500),
            segment(12_400, 20_000),
            segment(21_000, 25_000),
        ];
        let starts: Vec<(usize, u128)> = uncovered(&segments, &[pictured, unpictured])
            .into_iter()
            .map(|segment| (segment.number, segment.start.as_millis()))
            .collect();
        assert_eq!(starts, [(1, 0), (3, 12_400), (4, 21_000)]);
    }

    /// Each wanted start in a real video gets the frame on screen then, named after its line,
    /// and a start past the end of the video gets none rather than an earlier frame.
    #[test]
    fn each_start_gets_its_own_frame_of_the_video() {
        let video =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/three-seconds.mp4");
        let frames_dir =
            std::env::temp_dir().join(format!("screenyap-speech-{}", std::process::id()));
        std::fs::create_dir_all(&frames_dir).unwrap();
        // The order the transcript gives, which need not be the order in time.
        let wanted = [(2, 2_000), (1, 500), (3, 3_200)].map(|(number, start)| Uncovered {
            number,
            start: Duration::from_millis(start),
        });

        let saved = save(&video, &frames_dir, &wanted);

        let files: Vec<(usize, &str)> = saved
            .iter()
            .map(|frame| (frame.line, frame.file.as_str()))
            .collect();
        assert_eq!(
            files,
            [
                (1, "frames/000000000500-1-speech.jpg"),
                (2, "frames/000000002000-2-speech.jpg")
            ]
        );
        let first = std::fs::read(frames_dir.join("000000000500-1-speech.jpg")).unwrap();
        let second = std::fs::read(frames_dir.join("000000002000-2-speech.jpg")).unwrap();
        assert_ne!(first, second);
        std::fs::remove_dir_all(&frames_dir).unwrap();
    }
}
