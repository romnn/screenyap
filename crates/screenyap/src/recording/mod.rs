//! One recording, from its start to its finished folder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::arec::{self, ClickMoment, ClickPlace, DrawMoment, Evidence, Source, Still};
use crate::chime::{self, Chime};
use crate::drawing::{FinishedDrawing, Shape};
use crate::geometry::{Point, Rect};
use crate::keys::RecordingKind;
use crate::platform::{
    Capture, CaptureRequest, CaptureSummary, Click, ClickPosition, Desktop, TakeId,
};
use crate::transcribe::Transcriber;
use stills::FRAMES_DIR;

mod document;
mod speech_frames;
mod stills;
mod strips;

use document::Claim;
pub use document::recover;

/// How long the ink takes to reach the capture once the overlay shows it again, which the cut
/// waits out so that the frames after it show the ink: a few frames at 60 per second.
const SHOW_SETTLE: Duration = Duration::from_millis(80);

/// How soon after a pen drawing's last stroke a pen stroke must start to join it, as part of one
/// gesture such as an icon or an arrow.
const GESTURE_PAUSE: Duration = Duration::from_millis(1500);

/// A recording folder's name: the local time its take started, to the second.
const FOLDER_NAME: &str = "%Y-%m-%d_%H-%M-%S";

/// A recording in progress.
#[derive(Debug)]
pub struct ActiveRecording {
    /// Which take this is, which its indicator's stop click names.
    take: TakeId,
    folder: PathBuf,
    /// Keeps `screenyap recover` out of the folder until the take is delivered.
    claim: Claim,
    created: jiff::Timestamp,
    source: Source,
    capture: Capture,
    drawings: Vec<PendingDrawing>,
    /// How many of `drawings` no later stroke can join, which lets their still searches save.
    closed: watch::Sender<usize>,
    clicks: Vec<ClickMoment>,
    /// Whether a chime marks the stop.
    sounds: bool,
    /// Whether the overlay shows the recording pill, which the capture records.
    recording_pill: bool,
    /// Whether everything screenyap draws is hidden, which also cuts the stretch out of the
    /// video.
    hidden: bool,
    /// Where in the video each cut is, in order, which bounds the still searches before it.
    cuts: watch::Sender<Vec<Duration>>,
}

/// A drawing whose still image may still be searched for: one rectangle, or the pen strokes of
/// one gesture.
#[derive(Debug)]
struct PendingDrawing {
    shape: Shape,
    started: Duration,
    finished: Duration,
    /// The bounds as fractions of the frame.
    bounds: Rect,
    /// The bounds in desktop coordinates, which a stroke joining it must come near.
    area: Rect,
    /// Points along every stroke, in video pixels, which the still must show.
    samples: Vec<Point>,
    strokes: usize,
    /// The drawing's place in the take, counting from one.
    number: usize,
    still: JoinHandle<Option<Still>>,
}

impl PendingDrawing {
    /// Whether a drawing of `shape` over `area`, started at `started`, continues this one: a pen
    /// stroke begun soon after this pen drawing's last stroke, and near it.
    ///
    /// Near is within the drawing's larger side of it, so the strokes of an icon or the lines of
    /// a sketch join, while a rectangle, which frames one target on purpose, never does.
    fn continues(&self, shape: Shape, area: &Rect, started: Duration) -> bool {
        let reach = self.area.width.max(self.area.height);
        self.shape == Shape::Pen
            && shape == Shape::Pen
            && started.saturating_sub(self.finished) <= GESTURE_PAUSE
            && self.area.grown(reach).touches(area)
    }
}

impl ActiveRecording {
    /// Creates the recording's folder for `take`, starts the capture and shows the overlay;
    /// `None` when the user cancels choosing the window to record.
    ///
    /// With `sounds`, the capture plays a chime once the screen to record is settled, while the
    /// microphone is still off, and the stop plays another once it is off again.
    ///
    /// # Errors
    ///
    /// Returns an error when the folder cannot be created or the capture or overlay does not
    /// start.
    pub async fn start(
        desktop: &Desktop,
        take: TakeId,
        kind: RecordingKind,
        output_dir: &Path,
        sounds: bool,
    ) -> eyre::Result<Option<Self>> {
        desktop.prepare_take().await?;
        let (region, source) = match kind {
            RecordingKind::Screen => (None, Source::Screen),
            RecordingKind::Window => match desktop.window_to_record().await? {
                Some(window) => (
                    Some(window.frame),
                    Source::Part {
                        window_title: window.title,
                    },
                ),
                None => return Ok(None),
            },
        };
        let local = jiff::ZonedDateTime::now();
        let folder = create_folder(output_dir, &local.strftime(FOLDER_NAME).to_string())?;
        let capture = match desktop
            .start_capture(CaptureRequest {
                video: folder.join(arec::VIDEO_FILE),
                region,
                chime: sounds,
            })
            .await
        {
            Ok(capture) => capture,
            Err(err) => {
                remove_empty_folder(&folder);
                return Err(err);
            }
        };
        // The capture has created the video, which the claim locks.
        let claim = match Claim::take(&folder) {
            Ok(claim) => claim,
            Err(err) => {
                capture
                    .stop()
                    .await
                    .inspect_err(|err| tracing::warn!(?err, "failed to stop the capture"))?;
                return Err(err);
            }
        };
        let recording_pill = match desktop.begin_overlay(&capture).await {
            Ok(recording_pill) => recording_pill,
            Err(err) => {
                capture
                    .stop()
                    .await
                    .inspect_err(|err| tracing::warn!(?err, "failed to stop the capture"))?;
                return Err(err.wrap_err("failed to show the drawing overlay"));
            }
        };
        tracing::info!(folder = %folder.display(), ?kind, "recording started");
        Ok(Some(Self {
            take,
            folder,
            claim,
            created: local.timestamp(),
            source,
            capture,
            drawings: Vec::new(),
            closed: watch::Sender::new(0),
            clicks: Vec::new(),
            sounds,
            recording_pill,
            hidden: false,
            cuts: watch::Sender::new(Vec::new()),
        }))
    }

    /// Which take this is.
    pub fn take(&self) -> TakeId {
        self.take
    }

    /// Hides everything screenyap draws, the ink and the recording pill, or shows it again.
    ///
    /// The hidden stretch is cut out of the video and the audio. The cut starts once the ink is
    /// gone, so a drawing finished by hiding keeps its moment and a failed hide cuts nothing, and
    /// it ends shortly after the ink is back, once the capture can see it. Recording on while
    /// hidden instead means leaving out the two calls on the capture.
    pub async fn toggle_hidden(&mut self, desktop: &Desktop) {
        let hidden = !self.hidden;
        // The state changes only once the overlay did, so the next press asks for the same.
        if let Err(err) = desktop.set_overlay_hidden(hidden).await {
            tracing::warn!(?err, hidden, "failed to hide or show the overlay");
            let what = if hidden { "hide" } else { "show" };
            let body = format!("The recording goes on as it was: {err:#}");
            if let Err(err) = desktop
                .notify(&format!("Could not {what} the drawings"), &body, None)
                .await
            {
                tracing::debug!(?err, "failed to notify");
            }
            return;
        }
        self.hidden = hidden;
        if hidden {
            if let Some(at) = self.capture.pause() {
                self.cuts.send_modify(|cuts| cuts.push(at));
            }
        } else {
            // The compositor shows the ink again and the capture takes a frame of it first.
            tokio::time::sleep(SHOW_SETTLE).await;
            self.capture.resume();
            // Drawing goes on only now, so no stroke starts inside the cut.
            if let Err(err) = desktop.resume_drawing().await {
                tracing::warn!(?err, "failed to let drawing go on");
            }
        }
    }

    /// Places a finished drawing on the video and starts looking for its still image, as a
    /// moment of its own or as the next stroke of the drawing before it.
    pub fn add_drawing(&mut self, drawing: &FinishedDrawing) {
        let mapping = self.capture.mapping();
        let Some(bounds) = mapping.normalize_rect(&drawing.bounds) else {
            tracing::debug!("ignored a drawing outside the recorded area");
            return;
        };
        let (Some(started), Some(finished)) = (
            self.capture.media_time(drawing.started_at),
            self.capture.media_time(drawing.finished_at),
        ) else {
            tracing::debug!("ignored a drawing made before this recording's time zero");
            return;
        };
        let samples: Vec<Point> = drawing
            .samples
            .iter()
            .map(|&sample| mapping.to_video(sample))
            .collect();
        tracing::info!(
            shape = drawing.shape.as_str(),
            ?finished,
            "drawing finished"
        );
        let search = |drawing| {
            tokio::spawn(stills::find_still(
                self.capture.frames(),
                self.cuts.subscribe(),
                self.closed.subscribe(),
                drawing,
                self.folder.join(FRAMES_DIR),
            ))
        };
        if let Some(gesture) = self
            .drawings
            .last_mut()
            .filter(|last| last.continues(drawing.shape, &drawing.bounds, started))
        {
            // Its search has not saved anything, since the moment is still open.
            gesture.still.abort();
            gesture.finished = finished;
            gesture.bounds = gesture.bounds.union(&bounds);
            gesture.area = gesture.area.union(&drawing.bounds);
            gesture.samples.extend(samples);
            gesture.strokes += 1;
            gesture.still = search(stills::Drawing {
                samples: gesture.samples.clone(),
                bounds: gesture.bounds,
                finished,
                number: gesture.number,
            });
            return;
        }
        // No later stroke can join the drawings so far.
        self.closed.send_replace(self.drawings.len());
        let number = self.drawings.len() + 1;
        let still = search(stills::Drawing {
            samples: samples.clone(),
            bounds,
            finished,
            number,
        });
        self.drawings.push(PendingDrawing {
            shape: drawing.shape,
            started,
            finished,
            bounds,
            area: drawing.bounds,
            samples,
            strokes: 1,
            number,
            still,
        });
    }

    /// Places a click on the video, where it shows: a click from before time zero, inside a cut
    /// or outside the recorded area is left out.
    pub fn add_click(&mut self, click: &Click) {
        let Some(at) = self.capture.media_time(click.at) else {
            return;
        };
        let ClickPosition { point, exact } = click.position;
        let Some(point) = self.capture.mapping().normalize_point(point) else {
            return;
        };
        self.clicks.push(ClickMoment {
            at,
            position: ClickPlace { point, exact },
        });
    }

    /// Resolves when the capture ends on its own, such as when the user stops the sharing from
    /// the desktop.
    pub async fn ended(&self) {
        self.capture.ended().await;
    }

    /// Ends the take's timeline now, so nothing captured from here on reaches the video or the
    /// audio while drawings finished before it still count, and plays the stop chime, which the
    /// cut keeps out of the recording.
    pub fn cut(&self) {
        self.capture.pause();
        if self.sounds {
            tokio::spawn(chime::announce(Chime::Stop));
        }
    }

    /// Puts the take away after [`ActiveRecording::cut`]: the overlay goes, and what is left to
    /// save is returned.
    ///
    /// The caller adds every drawing finished before the cut first.
    pub async fn stop(self, desktop: &Desktop) -> SavingRecording {
        let Self {
            folder,
            claim,
            created,
            source,
            capture,
            drawings,
            closed,
            clicks,
            recording_pill,
            cuts,
            ..
        } = self;
        // No stroke comes after the stop, so every moment's still can be saved.
        drop(closed);
        if let Err(err) = desktop.end_overlay().await {
            tracing::warn!(?err, "failed to remove the drawing overlay");
        }
        SavingRecording {
            folder,
            claim,
            created,
            source,
            capture,
            drawings,
            clicks,
            recording_pill,
            cuts,
        }
    }
}

/// A take that has ended and whose video is still being finished.
#[derive(Debug)]
pub struct SavingRecording {
    folder: PathBuf,
    claim: Claim,
    created: jiff::Timestamp,
    source: Source,
    capture: Capture,
    drawings: Vec<PendingDrawing>,
    clicks: Vec<ClickMoment>,
    recording_pill: bool,
    /// Where hiding cut the video; no cut comes after the stop.
    ///
    /// It closes once the capture is finished, which ends the still searches still waiting for a
    /// frame.
    cuts: watch::Sender<Vec<Duration>>,
}

impl SavingRecording {
    /// Lets the still searches finish and the video be finalized, however long the machine
    /// takes; nothing here gives up on a timer.
    pub async fn finish(self) -> StoppedRecording {
        let Self {
            folder,
            claim,
            created,
            source,
            capture,
            drawings,
            clicks,
            recording_pill,
            cuts,
        } = self;
        // The video is finalized while the still searches run, since ending the stream releases
        // the last frames before the cut that the frame rate converter still holds.
        let cut_positions = cuts.borrow().clone();
        let stopped = async move {
            let summary = capture.stop().await;
            drop(cuts);
            summary
        };
        let stills = async {
            let mut moments = Vec::with_capacity(drawings.len());
            for drawing in drawings {
                let still = drawing.still.await.unwrap_or_else(|err| {
                    tracing::warn!(?err, "the still image search failed");
                    None
                });
                moments.push(DrawMoment {
                    shape: drawing.shape,
                    strokes: drawing.strokes,
                    started: drawing.started,
                    finished: drawing.finished,
                    still,
                    strip: None,
                    bounds: drawing.bounds,
                });
            }
            moments
        };
        let (summary, moments) = tokio::join!(stopped, stills);
        match &summary {
            Ok(CaptureSummary { duration }) => tracing::info!(
                folder = %folder.display(),
                ?duration,
                drawings = moments.len(),
                stills = moments.iter().filter(|moment| moment.still.is_some()).count(),
                "recording saved; transcribing"
            ),
            Err(err) => tracing::warn!(
                ?err,
                folder = %folder.display(),
                "the capture ended with an error; delivering what is on disk"
            ),
        }
        StoppedRecording {
            folder,
            claim,
            created,
            source,
            summary,
            moments,
            clicks,
            recording_pill,
            cuts: cut_positions,
        }
    }
}

/// A recording whose capture has ended, waiting to be transcribed and written.
#[derive(Debug)]
pub struct StoppedRecording {
    folder: PathBuf,
    claim: Claim,
    created: jiff::Timestamp,
    source: Source,
    summary: eyre::Result<CaptureSummary>,
    moments: Vec<DrawMoment>,
    clicks: Vec<ClickMoment>,
    recording_pill: bool,
    cuts: Vec<Duration>,
}

impl StoppedRecording {
    /// Transcribes the audio, saves each drawing's frame strip meanwhile, and writes the AREC
    /// document, and returns the folder.
    ///
    /// A capture that ended with an error still delivers what reached the disk, as a partial
    /// recording that names the error.
    ///
    /// # Errors
    ///
    /// Returns an error when the video cannot be read or the document cannot be written.
    pub async fn deliver(self, transcriber: &Transcriber) -> eyre::Result<PathBuf> {
        let Self {
            folder,
            claim,
            created,
            source,
            summary,
            mut moments,
            clicks,
            recording_pill,
            cuts,
        } = self;
        let length = summary.as_ref().ok().map(|summary| summary.duration);
        let evidence = async {
            let video = folder.join(arec::VIDEO_FILE);
            let frames_dir = folder.join(FRAMES_DIR);
            let drawings: Vec<strips::Drawing> = moments
                .iter()
                .map(|moment| strips::Drawing {
                    started: moment.started,
                    finished: moment.finished,
                    bounds: moment.bounds,
                })
                .collect();
            let strips = tokio::task::spawn_blocking(move || {
                strips::strips(&video, &frames_dir, &drawings, &cuts, length)
            })
            .await;
            match strips {
                Ok(strips) => {
                    for (moment, strip) in moments.iter_mut().zip(strips) {
                        moment.strip = strip;
                    }
                }
                Err(err) => tracing::warn!(?err, "the frame strips failed"),
            }
            Evidence::Captured {
                source,
                moments,
                clicks,
                shows_pill: recording_pill,
                capture_failure: summary.err().map(|err| format!("{err:#}")),
            }
        };
        document::publish(&folder, &claim, created, evidence, transcriber).await?;
        Ok(folder)
    }
}

/// Creates a new folder named `name` in `output_dir`, with a numbered suffix when one exists,
/// and the frames folder inside it.
fn create_folder(output_dir: &Path, name: &str) -> eyre::Result<PathBuf> {
    std::fs::create_dir_all(output_dir)
        .wrap_err_with(|| format!("failed to create {}", output_dir.display()))?;
    for attempt in 1_u32.. {
        let folder = if attempt == 1 {
            output_dir.join(name)
        } else {
            output_dir.join(format!("{name}-{attempt}"))
        };
        match std::fs::create_dir(&folder) {
            Ok(()) => {
                let frames = folder.join(FRAMES_DIR);
                std::fs::create_dir(&frames)
                    .wrap_err_with(|| format!("failed to create {}", frames.display()))?;
                return Ok(folder);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(err).wrap_err_with(|| format!("failed to create {}", folder.display()));
            }
        }
    }
    eyre::bail!("no free folder name for {name} in {}", output_dir.display())
}

/// Removes a folder that a failed start left empty.
fn remove_empty_folder(folder: &Path) {
    for dir in [folder.join(FRAMES_DIR), folder.to_owned()] {
        if let Err(err) = std::fs::remove_dir(&dir) {
            tracing::debug!(?err, dir = %dir.display(), "failed to remove an empty folder");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pen drawing finished at 10 s over a 100 by 20 pixel line at the top left.
    fn pen_line() -> PendingDrawing {
        PendingDrawing {
            shape: Shape::Pen,
            started: Duration::from_secs(9),
            finished: Duration::from_secs(10),
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 0.1,
                height: 0.02,
            },
            area: Rect {
                x: 100.0,
                y: 100.0,
                width: 100.0,
                height: 0.0,
            },
            samples: Vec::new(),
            strokes: 1,
            number: 1,
            still: tokio::spawn(std::future::ready(None)),
        }
    }

    fn area(x: f64, y: f64) -> Rect {
        Rect {
            x,
            y,
            width: 50.0,
            height: 0.0,
        }
    }

    /// A pen stroke begun within the pause after a pen drawing, and within its larger side of
    /// it, continues it, as the next row of a sketched list does.
    #[tokio::test]
    async fn a_stroke_soon_after_and_near_a_pen_drawing_continues_it() {
        let line = pen_line();
        let soon = Duration::from_millis(11_400);
        // The next row, 60 px below a line without height
        assert!(line.continues(Shape::Pen, &area(100.0, 160.0), soon));
        // Touching the reach's edge
        assert!(line.continues(Shape::Pen, &area(300.0, 100.0), soon));
        // Too late
        assert!(!line.continues(
            Shape::Pen,
            &area(100.0, 160.0),
            Duration::from_millis(11_600)
        ));
        // Too far
        assert!(!line.continues(Shape::Pen, &area(301.0, 100.0), soon));
    }

    /// A rectangle frames one target on purpose, so it never joins a drawing and none joins it.
    #[tokio::test]
    async fn rectangles_stay_moments_of_their_own() {
        let line = pen_line();
        let soon = Duration::from_millis(10_500);
        assert!(!line.continues(Shape::Rectangle, &area(100.0, 120.0), soon));
        let rectangle = PendingDrawing {
            shape: Shape::Rectangle,
            ..pen_line()
        };
        assert!(!rectangle.continues(Shape::Pen, &area(100.0, 120.0), soon));
    }
}
