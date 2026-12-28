//! What a finished recording folder holds, checked without any of screenyap's own code.

use std::path::PathBuf;
use std::process::Command;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use super::daemon::SPOKEN;

/// How long before and after a drawing the video is looked at.
///
/// A desktop without a GPU shows a drawing some time after it was made, and the tests record for
/// longer than this after the last one.
const AROUND_MS: u64 = 500;

/// A drawing the user made between two points, as fractions of what was recorded.
pub enum Drawn {
    Pen([(f64, f64); 2]),
    Rectangle([(f64, f64); 2]),
}

/// A drawing in the document.
#[derive(Debug, serde::Deserialize)]
struct Moment {
    source: String,
    tool: String,
    started_ms: u64,
    t_ms: u64,
    /// The left and top edge, the width and the height, as fractions of the frame.
    bbox: [f64; 4],
    frame_url: String,
    crop_url: String,
}

/// A finished recording folder.
pub struct Take {
    folder: PathBuf,
    moments: Vec<Moment>,
}

impl Take {
    /// Opens a folder whose document has to be valid and complete, and whose video has to decode
    /// to its end.
    pub fn open(folder: PathBuf) -> eyre::Result<Self> {
        let document = folder.join("recording.arec");
        run(Command::new("arec-validate").arg("--strict").arg(&document))?;
        let document = std::fs::read_to_string(document)?;
        assert!(document.contains("- Status: Complete\n"), "{document}");
        assert!(document.contains(SPOKEN), "{document}");
        let (_, moments) = document
            .split_once("```json\n")
            .ok_or_eyre("the document lists no moments")?;
        let (moments, _) = moments
            .split_once("```")
            .ok_or_eyre("the list of moments does not end")?;
        let video = folder.join("recording.mp4");
        run(ffmpeg()
            .args(["-xerror", "-i"])
            .arg(video)
            .args(["-f", "null", "-"]))?;
        Ok(Self {
            moments: serde_json::from_str(moments)?,
            folder,
        })
    }

    /// The video has this size, and shows each of these drawings where and when it was made, and
    /// the document lists them and no others.
    pub fn shows(&self, size: (u32, u32), drawings: &[Drawn]) -> eyre::Result<()> {
        assert_eq!(self.moments.len(), drawings.len(), "{:?}", self.moments);
        for (moment, drawn) in self.moments.iter().zip(drawings) {
            let (tool, [from, to]) = match drawn {
                Drawn::Pen(ends) => ("pen", ends),
                Drawn::Rectangle(corners) => ("rectangle", corners),
            };
            assert_eq!(
                (moment.source.as_str(), moment.tool.as_str()),
                ("draw", tool)
            );
            let [left, top, width, height] = moment.bbox;
            for (found, made) in [
                (left, from.0),
                (top, from.1),
                (left + width, to.0),
                (top + height, to.1),
            ] {
                // The bounds reach half the ink's width beyond where the mouse went.
                assert!(
                    (found - made).abs() < 0.015,
                    "{moment:?} is not at {from:?}, {to:?}"
                );
            }
            for picture in [&moment.frame_url, &moment.crop_url] {
                assert!(self.folder.join(picture).is_file(), "{picture} is missing");
            }

            let middle = (f64::midpoint(from.0, to.0), f64::midpoint(from.1, to.1));
            let (inked, clear) = match drawn {
                Drawn::Pen(_) => (vec![middle], vec![(to.0, from.1), (from.0, to.1)]),
                Drawn::Rectangle(_) => (
                    vec![
                        (middle.0, from.1),
                        (middle.0, to.1),
                        (from.0, middle.1),
                        (to.0, middle.1),
                    ],
                    vec![middle],
                ),
            };
            let before = self.frame(moment.started_ms.saturating_sub(AROUND_MS))?;
            let after = self.frame(moment.t_ms + AROUND_MS)?;
            assert_eq!(after.size, size);
            for at in inked {
                assert!(!before.has_ink(at), "{at:?} had ink before {moment:?}");
                assert!(after.has_ink(at), "{at:?} has no ink after {moment:?}");
            }
            for at in clear {
                assert!(!after.has_ink(at), "{at:?} has ink after {moment:?}");
            }
        }
        Ok(())
    }

    /// The video's frame at `ms`.
    fn frame(&self, ms: u64) -> eyre::Result<Frame> {
        let picture = run(ffmpeg()
            .args(["-ss", &format!("{ms}ms"), "-i"])
            .arg(self.folder.join("recording.mp4"))
            .args([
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
        Frame::decode(&picture).wrap_err_with(|| format!("the video has no frame at {ms} ms"))
    }
}

/// A frame of the video, with three bytes for each pixel.
struct Frame {
    size: (u32, u32),
    pixels: Vec<u8>,
}

impl Frame {
    fn decode(picture: &[u8]) -> eyre::Result<Self> {
        let mut reader = png::Decoder::new(std::io::Cursor::new(picture)).read_info()?;
        let mut pixels = vec![0; reader.output_buffer_size().ok_or_eyre("too large")?];
        let info = reader.next_frame(&mut pixels)?;
        Ok(Self {
            size: (info.width, info.height),
            pixels,
        })
    }

    /// Whether a pixel at `at`, or up to two beside it, has the color of the ink.
    ///
    /// The color is a saturated red that nothing else on the test's desktop has, and the video's
    /// compression changes it a little.
    fn has_ink(&self, (x, y): (f64, f64)) -> bool {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a place in a picture of a few thousand pixels"
        )]
        let place = |fraction: f64, length: u32| (fraction * f64::from(length)) as usize;
        let (width, height) = self.size;
        let (x, y) = (place(x, width), place(y, height));
        (y.saturating_sub(2)..=y + 2).any(|y| {
            (x.saturating_sub(2)..=x + 2).any(|x| {
                let start = (y * width as usize + x) * 3;
                matches!(
                    self.pixels.get(start..start + 3),
                    Some([red, green, blue]) if *red > 170 && *green < 110 && *blue < 140
                )
            })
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
    eyre::ensure!(
        output.status.success() && complaint.is_empty(),
        "{command:?} failed: {complaint}{}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(output.stdout)
}
