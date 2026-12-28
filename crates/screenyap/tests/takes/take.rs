//! What a finished recording folder holds, checked without any of screenyap's own code.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use super::daemon::SPOKEN;
use super::{Point, Size, at};

const VIDEO: &str = "recording.mp4";

/// How long before a drawing begins the video is looked at.
const BEFORE_MS: u64 = 100;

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

    /// Points it goes through, and points beside those that it leaves free.
    fn points(&self) -> (Vec<Point>, Vec<Point>) {
        let (_, [from, to]) = self.tool();
        let middle = at(f64::midpoint(from.x, to.x), f64::midpoint(from.y, to.y));
        match self {
            Self::Pen(_) => (vec![middle], vec![at(to.x, from.y), at(from.x, to.y)]),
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
                for point in &inked {
                    assert!(
                        frame.has_ink(*point),
                        "no ink at {point:?} in the {name}: {moment:?}"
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
/// `ffmpeg` succeeds when most of the video decodes, and may complain about the packet that was
/// being written.
fn last_frame(folder: &Path) -> eyre::Result<(u64, Frame)> {
    const EACH_FRAME: [&str; 6] = [
        "-map",
        "0:v",
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000",
    ];
    let picture = folder.join("last.bmp");
    let decoded = ffmpeg()
        .arg("-i")
        .arg(folder.join(VIDEO))
        // A line for each frame, with its time after the second comma.
        .args(EACH_FRAME)
        .args(["-f", "framecrc", "-"])
        // Each frame replaces the picture of the one before.
        .args(EACH_FRAME)
        .args(["-update", "1"])
        .arg(&picture)
        .output()?;
    assert!(
        decoded.status.success(),
        "the video does not decode: {}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let frames = String::from_utf8(decoded.stdout)?;
    let last = frames.lines().last().ok_or_eyre("the video has no frame")?;
    let time = last.split(',').nth(2).ok_or_eyre("the frame has no time")?;
    let frame = Frame::read(ffmpeg().arg("-i").arg(picture))?;
    Ok((time.trim().parse()?, frame))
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
struct Frame {
    size: Size,
    pixels: Vec<u8>,
}

impl Frame {
    /// Reads the first picture of what `ffmpeg` is given.
    fn read(ffmpeg: &mut Command) -> eyre::Result<Self> {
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

    /// Whether the ink's saturated red shows at `at`, which the video's compression changes a
    /// little.
    fn has_ink(&self, at: Point) -> bool {
        self.around(at, 2)
            .any(|[red, green, blue]| red > 170 && green < 110 && blue < 140)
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
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a place in a picture of a few thousand pixels"
        )]
        let place = |fraction: f64, length: u32| (fraction * f64::from(length)) as usize;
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

fn ffmpeg() -> Command {
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-nostdin", "-v", "error"]);
    ffmpeg
}

/// Runs a program that has to succeed without a complaint, and returns what it wrote.
fn run(command: &mut Command) -> eyre::Result<Vec<u8>> {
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
