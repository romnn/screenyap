//! What a finished recording folder holds, checked without any of screenyap's own code.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use super::daemon::SPOKEN;
use super::{Point, Size, at, platform};

const VIDEO: &str = "recording.mp4";

/// How long before a drawing begins the video is looked at.
const BEFORE_MS: u64 = 100;

/// How many pixels off a rectangle may be in a picture, where the mouse stops at whole pixels.
const SHIFT: f64 = 2.0;

/// How far apart the video may have a drawing and the beep that was made with it.
const APART: Duration = Duration::from_millis(150);

/// A drawing the user made between two points, as fractions of what was recorded.
pub enum Drawn {
    Pen([Point; 2]),
    Rectangle([Point; 2]),
}

impl Drawn {
    /// Its name in the document, and between which points it was made.
    fn tool(&self) -> (&'static str, [Point; 2]) {
        match *self {
            Self::Pen(ends) => ("pen", ends),
            Self::Rectangle(corners) => ("rectangle", corners),
        }
    }

    fn middle(&self) -> Point {
        let (_, [from, to]) = self.tool();
        at(f64::midpoint(from.x, to.x), f64::midpoint(from.y, to.y))
    }

    /// Points it goes through, and points beside those that it leaves free.
    fn points(&self) -> (Vec<Point>, Vec<Point>) {
        let (_, [from, to]) = self.tool();
        let middle = self.middle();
        match self {
            Self::Pen(_) => {
                // As near to its end as the mouse there leaves it free.
                let along = |share| {
                    at(
                        from.x + (to.x - from.x) * share,
                        from.y + (to.y - from.y) * share,
                    )
                };
                (
                    vec![middle, along(0.97)],
                    vec![at(to.x, from.y), at(from.x, to.y)],
                )
            }
            Self::Rectangle(_) => (
                vec![
                    at(middle.x, from.y),
                    at(middle.x, to.y),
                    at(from.x, middle.y),
                    at(to.x, middle.y),
                ],
                vec![middle],
            ),
        }
    }
}

/// What the document says happened.
#[derive(serde::Deserialize)]
#[serde(tag = "source", rename_all = "lowercase")]
enum Moment {
    Draw(Drawing),
    Click(Point),
}

/// A drawing in the document.
#[derive(Debug, serde::Deserialize)]
struct Drawing {
    tool: String,
    started_ms: u64,
    /// The time of the video's frame that shows it.
    frame_at_ms: u64,
    /// The left and top edge, the width and the height, as fractions of the frame.
    bbox: [f64; 4],
    /// That frame as a picture.
    frame_url: String,
    /// The part of it around the drawing.
    crop_url: String,
}

/// A finished recording folder.
pub struct Take {
    folder: PathBuf,
    drawings: Vec<Drawing>,
    clicks: Vec<Point>,
}

impl Take {
    /// Opens a folder whose document has to be valid and complete, and whose video has to decode
    /// to its end.
    pub fn open(folder: PathBuf) -> eyre::Result<Self> {
        let document = document(&folder, "Complete")?;
        let (_, moments) = document
            .split_once("```json\n")
            .ok_or_eyre("the document lists no moments")?;
        let (moments, _) = moments
            .split_once("```")
            .ok_or_eyre("the list of moments does not end")?;
        run(ffmpeg()
            .args(["-xerror", "-i"])
            .arg(folder.join(VIDEO))
            // Without a fixed frame rate, which would give two close frames the same time.
            .args(["-fps_mode", "vfr", "-f", "null", "-"]))?;
        let (mut drawings, mut clicks) = (Vec::new(), Vec::new());
        for moment in serde_json::from_str::<Vec<Moment>>(moments)? {
            match moment {
                Moment::Draw(drawing) => drawings.push(drawing),
                Moment::Click(at) => clicks.push(at),
            }
        }
        Ok(Self {
            folder,
            drawings,
            clicks,
        })
    }

    /// The document lists these drawings and no others, and the video, which has this size, and
    /// the pictures show each where and when it was made, over the app.
    pub fn shows(&self, size: Size, drawings: &[Drawn]) -> eyre::Result<()> {
        assert_eq!(self.drawings.len(), drawings.len(), "{:?}", self.drawings);
        if !platform::BEEP.is_zero() {
            self.beeps_with_each_drawing()?;
        }
        for (moment, drawn) in self.drawings.iter().zip(drawings) {
            let (tool, [from, to]) = drawn.tool();
            assert_eq!(moment.tool, tool);
            let [left, top, width, height] = moment.bbox;
            for (found, made) in [
                (left, from.x),
                (top, from.y),
                (left + width, to.x),
                (top + height, to.y),
            ] {
                // The bounds reach half the ink's width beyond where the mouse went.
                assert!(
                    (found - made).abs() < 0.015,
                    "{moment:?} is not at {from:?}, {to:?}"
                );
            }

            let (inked, free) = drawn.points();
            let before = video_at(&self.folder, moment.started_ms.saturating_sub(BEFORE_MS))?;
            for point in &inked {
                assert!(
                    !before.has_ink(*point),
                    "{point:?} had ink before {moment:?}"
                );
            }
            let video = video_at(&self.folder, moment.frame_at_ms)?;
            let still = self.picture(&moment.frame_url)?;
            for (name, frame) in [("video", &video), ("still", &still)] {
                assert_eq!(frame.size, size, "the {name}'s size");
                assert_eq!(
                    frame.has_pill(at(0.5, 1.0)),
                    platform::RECORDS_PILL,
                    "the pill in the {name}: {moment:?}"
                );
                for point in &inked {
                    assert!(
                        frame.has_ink(*point),
                        "no ink at {point:?} in the {name}: {moment:?}"
                    );
                }
                // The mouse covers the end of a line, but only one corner of a rectangle, so its
                // edges tell exactly which part of the screen the picture shows.
                if let Drawn::Rectangle(_) = drawn {
                    let (off_x, off_y) = frame.ink_beside(drawn.middle(), moment.bbox);
                    assert!(
                        off_x.abs() <= SHIFT && off_y.abs() <= SHIFT,
                        "the ink is {off_x}, {off_y} pixels off in the {name}: {moment:?}"
                    );
                }
                for point in &free {
                    assert!(
                        !frame.has_ink(*point),
                        "ink at {point:?} in the {name}: {moment:?}"
                    );
                    assert!(
                        frame.has_app(*point),
                        "no app at {point:?} in the {name}: {moment:?}"
                    );
                }
            }
            // The crop has the drawing in its middle, at the frame's own scale.
            let crop = self.picture(&moment.crop_url)?;
            let zoom = |whole: u32, part: u32| f64::from(whole) / f64::from(part);
            for Point { x, y } in inked {
                let at = at(
                    0.5 + (x - left - width / 2.0) * zoom(size.width, crop.size.width),
                    0.5 + (y - top - height / 2.0) * zoom(size.height, crop.size.height),
                );
                assert!(crop.has_ink(at), "no ink at {at:?} in the crop: {moment:?}");
            }
        }
        Ok(())
    }

    /// The video has a beep where the user began each drawing, and no other sound.
    fn beeps_with_each_drawing(&self) -> eyre::Result<()> {
        let heard = run(ffmpeg().arg("-i").arg(self.folder.join(VIDEO)).args([
            "-map",
            "0:a",
            "-af",
            "silencedetect=noise=-30dB:duration=0.03,ametadata=print:file=-",
            "-f",
            "null",
            "-",
        ]))?;
        let heard = String::from_utf8(heard)?;
        let times = |what: &str| {
            heard
                .lines()
                .filter_map(|line| line.strip_prefix(what))
                .map(|second| Ok(Duration::from_secs_f64(second.parse()?)))
                .collect::<eyre::Result<Vec<_>>>()
        };
        // The video begins and ends silent, so each beep is between two silences.
        let begins = times("lavfi.silence_end=")?;
        let silences = times("lavfi.silence_start=")?;
        let (first, ends) = silences
            .split_first()
            .ok_or_eyre("the video is never silent")?;
        assert!(
            *first < Duration::from_millis(30),
            "the video begins with a sound"
        );
        let drawn: Vec<_> = self
            .drawings
            .iter()
            .map(|drawing| Duration::from_millis(drawing.started_ms))
            .collect();
        let in_time = |(begin, drawn): (&Duration, &Duration)| begin.abs_diff(*drawn) <= APART;
        let whole = |(begin, end): (&Duration, &Duration)| {
            end.saturating_sub(*begin).abs_diff(platform::BEEP) <= Duration::from_millis(30)
        };
        assert!(
            (begins.len(), ends.len()) == (drawn.len(), drawn.len())
                && begins.iter().zip(&drawn).all(in_time)
                && begins.iter().zip(ends).all(whole),
            "the video beeps from {begins:?} to {ends:?}, and the drawings began at {drawn:?}"
        );
        Ok(())
    }

    /// The document lists clicks at these places and no others.
    pub fn lists_clicks(&self, made: &[Point]) {
        let near = |found: &Point, made: &Point| {
            (found.x - made.x).abs() < 0.005 && (found.y - made.y).abs() < 0.005
        };
        assert!(
            self.clicks.len() == made.len()
                && self
                    .clicks
                    .iter()
                    .zip(made)
                    .all(|(found, made)| near(found, made)),
            "the document lists clicks at {:?} instead of {made:?}",
            self.clicks
        );
    }

    /// One of the folder's pictures.
    fn picture(&self, name: &str) -> eyre::Result<Frame> {
        Frame::read(ffmpeg().arg("-i").arg(self.folder.join(name)))
            .wrap_err_with(|| format!("{name} is no picture"))
    }
}

/// The folder of a take that was cut off has a valid document and a video of at least `length`,
/// whose last frame shows the drawing.
pub fn holds_until_cut_off(folder: &Path, length: Duration, drawn: &Drawn) -> eyre::Result<()> {
    let document = document(folder, "Partial")?;
    let (_, stated) = document
        .split_once("- Duration: ")
        .ok_or_eyre("the document states no length")?;
    let (stated, _) = stated.split_once(" ms").ok_or_eyre("no milliseconds")?;
    let (last, frame) = last_frame(folder)?;
    for (what, end) in [("document", stated.parse()?), ("video", last)] {
        assert!(
            Duration::from_millis(end) >= length,
            "the {what} ends at {end} ms, before {length:?}"
        );
    }
    let (inked, _) = drawn.points();
    for point in inked {
        assert!(frame.has_ink(point), "no ink at {point:?} at the end");
    }
    Ok(())
}

/// Decodes a video that was cut off, and returns its last frame with its time in milliseconds.
///
/// `ffmpeg` may complain about the packet that was being written, so only its exit code counts.
fn last_frame(folder: &Path) -> eyre::Result<(u64, Frame)> {
    let picture = folder.join("last.bmp");
    let decoded = ffmpeg()
        .arg("-i")
        .arg(folder.join(VIDEO))
        .args(["-map", "0:v", "-fps_mode", "passthrough"])
        // A line with the time of each frame, in milliseconds.
        .args(["-enc_time_base", "1:1000", "-stats_mux_pre", "pipe:1"])
        .args(["-stats_mux_pre_fmt", "{pts}"])
        // Each frame replaces the picture of the one before.
        .args(["-update", "1"])
        .arg(&picture)
        .output()?;
    assert!(
        decoded.status.success(),
        "the video does not decode: {}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let times = String::from_utf8(decoded.stdout)?;
    let last = times.lines().last().ok_or_eyre("the video has no frame")?;
    let frame = Frame::read(ffmpeg().arg("-i").arg(picture))?;
    Ok((last.trim().parse()?, frame))
}

/// The frame of the folder's video at `ms`.
fn video_at(folder: &Path, ms: u64) -> eyre::Result<Frame> {
    Frame::read(
        ffmpeg()
            .args(["-ss", &format!("{ms}ms"), "-i"])
            .arg(folder.join(VIDEO)),
    )
    .wrap_err_with(|| format!("the video has no frame at {ms} ms"))
}

/// The folder's document, which has to be valid, have this status and hold what was said.
fn document(folder: &Path, status: &str) -> eyre::Result<String> {
    let document = folder.join("recording.arec");
    run(Command::new("arec-validate").arg("--strict").arg(&document))?;
    let document = std::fs::read_to_string(document)?;
    assert!(
        document.contains(&format!("- Status: {status}\n")),
        "{document}"
    );
    assert!(document.contains(SPOKEN), "{document}");
    Ok(document)
}

/// A picture, with three bytes for each pixel.
pub struct Frame {
    size: Size,
    pixels: Vec<u8>,
}

impl Frame {
    /// Reads the first picture of what `ffmpeg` is given.
    pub fn read(ffmpeg: &mut Command) -> eyre::Result<Self> {
        let picture = run(ffmpeg.args([
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb24",
            "-c:v",
            "png",
            "-f",
            "image2pipe",
            "-",
        ]))?;
        let mut reader = png::Decoder::new(std::io::Cursor::new(picture)).read_info()?;
        let mut pixels = vec![0; reader.output_buffer_size().ok_or_eyre("too large")?];
        let info = reader.next_frame(&mut pixels)?;
        Ok(Self {
            size: Size {
                width: info.width,
                height: info.height,
            },
            pixels,
        })
    }

    fn has_ink(&self, at: Point) -> bool {
        self.around(at, 2).any(is_ink)
    }

    /// Whether the red dot of the recording pill shows right above `bottom`, the middle of the
    /// recorded area's bottom edge.
    pub fn has_pill(&self, bottom: Point) -> bool {
        let Size { width, height } = self.size;
        let rows = place(bottom.y - 0.14, height)..place(bottom.y, height);
        let columns = place(bottom.x - 0.1, width)..place(bottom.x + 0.1, width);
        let (pixels, _) = self.pixels.as_chunks();
        pixels
            .chunks(width as usize)
            .skip(rows.start)
            .take(rows.len())
            .filter_map(|row| row.get(columns.clone()))
            .any(|row| row.iter().copied().any(is_ink))
    }

    /// How many pixels the middle of the ink in and around `bbox` is to the right of and below
    /// `middle`.
    fn ink_beside(&self, middle: Point, [left, top, width, height]: [f64; 4]) -> (f64, f64) {
        /// How far around `bbox` the ink is looked for, which reaches no other drawing.
        const AROUND: f64 = 0.03;
        let (across, down) = (f64::from(self.size.width), f64::from(self.size.height));
        let columns =
            place(left - AROUND, self.size.width)..place(left + width + AROUND, self.size.width);
        let rows =
            place(top - AROUND, self.size.height)..place(top + height + AROUND, self.size.height);
        let (pixels, _) = self.pixels.as_chunks();
        let has_ink = |column: usize, row: usize| {
            let pixel = pixels.get(row * self.size.width as usize + column);
            pixel.is_some_and(|pixel| is_ink(*pixel))
        };
        let inked_columns = || {
            columns
                .clone()
                .filter(|column| rows.clone().any(|row| has_ink(*column, row)))
        };
        let inked_rows = || {
            rows.clone()
                .filter(|row| columns.clone().any(|column| has_ink(column, *row)))
        };
        (
            middle_of(inked_columns()) - middle.x * across,
            middle_of(inked_rows()) - middle.y * down,
        )
    }

    /// Whether the light and the dark squares of the app's window show at `at`, neither dimmed nor
    /// covered.
    fn has_app(&self, at: Point) -> bool {
        let shows = |shade: std::ops::Range<u8>| {
            self.around(at, 10)
                .any(|pixel| pixel.iter().all(|part| shade.contains(part)))
        };
        shows(220..255) && shows(80..125)
    }

    /// The pixels up to `reach` beside the one at `at`, in fractions of the picture.
    fn around(&self, Point { x, y }: Point, reach: usize) -> impl Iterator<Item = [u8; 3]> + '_ {
        let Size { width, height } = self.size;
        let (x, y) = (place(x, width), place(y, height));
        let rows = y.saturating_sub(reach)..=y + reach;
        rows.flat_map(move |y| {
            let start = (y * width as usize + x.saturating_sub(reach)) * 3;
            let row = self.pixels.get(start..start + (2 * reach + 1) * 3);
            let (pixels, _) = row.unwrap_or_default().as_chunks();
            pixels.iter().copied()
        })
    }
}

/// The pixel at a `fraction` of a picture's width or height.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a place in a picture of a few thousand pixels"
)]
fn place(fraction: f64, length: u32) -> usize {
    (fraction * f64::from(length)) as usize
}

/// The middle of the rows or columns from the first to the last of `inked`, or not a number.
fn middle_of(mut inked: impl Iterator<Item = usize>) -> f64 {
    let first = inked.next();
    let last = inked.last().or(first);
    #[expect(
        clippy::cast_precision_loss,
        reason = "a place in a picture of a few thousand pixels"
    )]
    let middle = |first: usize, last: usize| (first + last + 1) as f64 / 2.0;
    first
        .zip(last)
        .map_or(f64::NAN, |(first, last)| middle(first, last))
}

/// Whether a pixel is the ink's saturated red, which the video's compression changes a little.
fn is_ink([red, green, blue]: [u8; 3]) -> bool {
    red > 170 && green < 110 && blue < 140
}

pub fn ffmpeg() -> Command {
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-nostdin", "-v", "error"]);
    ffmpeg
}

/// Runs a program that has to succeed without a complaint, and returns what it wrote.
pub fn run(command: &mut Command) -> eyre::Result<Vec<u8>> {
    let output = command
        .output()
        .wrap_err_with(|| format!("failed to run {command:?}"))?;
    let complaint = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && complaint.is_empty(),
        "{command:?} failed: {complaint}{}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(output.stdout)
}
