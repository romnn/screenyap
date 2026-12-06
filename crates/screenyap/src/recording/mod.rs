//! One recording, from its start to its finished folder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::arec::{self, DrawMoment, Recording, Source, Still, VideoInfo};
use crate::chime::{self, Chime};
use crate::drawing::{FinishedDrawing, Shape};
use crate::geometry::{Point, Rect};
use crate::keys::RecordingKind;
use crate::platform::{
    Capture, CaptureRequest, CaptureSummary, Desktop, FRAMES_PER_SECOND, TakeId,
};
use crate::transcribe::Transcriber;
use crate::video::VideoSize;
use stills::FRAMES_DIR;

mod stills;

/// How long the ink takes to reach the capture once the overlay shows it again, which the cut
/// waits out so that the frames after it show the ink: a few frames at 60 per second.
const SHOW_SETTLE: Duration = Duration::from_millis(80);

/// A recording in progress.
#[derive(Debug)]
pub struct ActiveRecording {
    /// Which take this is, which its indicator's stop click names.
    take: TakeId,
    folder: PathBuf,
    created: jiff::Timestamp,
    source: Source,
    capture: Capture,
    drawings: Vec<PendingDrawing>,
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

/// A drawing whose still image may still be searched for.
#[derive(Debug)]
struct PendingDrawing {
    shape: Shape,
    started: Duration,
    finished: Duration,
    bounds: Rect,
    still: JoinHandle<Option<Still>>,
}

impl ActiveRecording {
    /// Creates the recording's folder, starts the capture, shows the overlay and the indicator
    /// for `take`; `None` when the user cancels choosing the window to record.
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
        let folder = create_folder(output_dir, &local.strftime("%Y-%m-%d_%H-%M-%S").to_string())?;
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
        desktop.show_indicator(take).await;
        Ok(Some(Self {
            take,
            folder,
            created: local.timestamp(),
            source,
            capture,
            drawings: Vec::new(),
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

    /// Places a finished drawing on the video and starts looking for its still image.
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
        let still = tokio::spawn(stills::find_still(
            self.capture.frames(),
            self.cuts.subscribe(),
            samples,
            finished,
            self.folder.join(FRAMES_DIR),
        ));
        tracing::info!(
            shape = drawing.shape.as_str(),
            ?finished,
            "drawing finished"
        );
        self.drawings.push(PendingDrawing {
            shape: drawing.shape,
            started,
            finished,
            bounds,
            still,
        });
    }

    /// Resolves when the capture ends on its own, such as when the user stops the sharing from
    /// the desktop.
    pub async fn ended(&self) {
        self.capture.ended().await;
    }

    /// Ends the recording: lets the still searches finish while the capture still runs,
    /// finalizes the video and removes the overlay.
    ///
    /// The caller adds every drawing finished before the stop first.
    pub async fn stop(self, desktop: &Desktop) -> StoppedRecording {
        // The indicator goes first, so it cannot offer to stop a take that is already stopping.
        desktop.hide_indicator().await;
        let Self {
            folder,
            created,
            source,
            capture,
            drawings,
            sounds,
            recording_pill,
            ..
        } = self;
        // Each search gives up STILL_TIMEOUT after its drawing, so this wait is bounded, and the
        // last drawing's frame is recorded before the capture stops.
        let mut moments = Vec::with_capacity(drawings.len());
        for drawing in drawings {
            let still = drawing.still.await.unwrap_or_else(|err| {
                tracing::warn!(?err, "the still image search failed");
                None
            });
            moments.push(DrawMoment {
                shape: drawing.shape,
                started: drawing.started,
                finished: drawing.finished,
                still,
                bounds: drawing.bounds,
            });
        }
        let video = capture.mapping().video;
        let summary = capture.stop().await;
        if let Ok(CaptureSummary { duration }) = &summary {
            tracing::info!(
                folder = %folder.display(),
                ?duration,
                drawings = moments.len(),
                stills = moments.iter().filter(|moment| moment.still.is_some()).count(),
                "recording stopped; transcribing"
            );
        }
        // The capture has stopped, so the chime plays while the microphone is off.
        if sounds {
            chime::announce(Chime::Stop).await;
        }
        if let Err(err) = desktop.end_overlay().await {
            tracing::warn!(?err, "failed to remove the drawing overlay");
        }
        StoppedRecording {
            folder,
            created,
            source,
            video,
            summary,
            moments,
            recording_pill,
        }
    }
}

/// A recording whose capture has ended, waiting to be transcribed and written.
#[derive(Debug)]
pub struct StoppedRecording {
    folder: PathBuf,
    created: jiff::Timestamp,
    source: Source,
    video: VideoSize,
    summary: eyre::Result<CaptureSummary>,
    moments: Vec<DrawMoment>,
    recording_pill: bool,
}

impl StoppedRecording {
    /// Transcribes the audio and writes the AREC document, and returns the folder.
    ///
    /// # Errors
    ///
    /// Returns an error when the video was not finalized or the document cannot be written.
    pub async fn deliver(self, transcriber: &Transcriber) -> eyre::Result<PathBuf> {
        let Self {
            folder,
            created,
            source,
            video,
            summary,
            moments,
            recording_pill,
        } = self;
        let summary =
            summary.wrap_err_with(|| format!("the video in {} is not usable", folder.display()))?;
        let transcript = transcriber.transcribe(&folder.join(arec::VIDEO_FILE)).await;
        let document = Recording {
            created,
            duration: summary.duration,
            video: VideoInfo {
                width: video.width,
                height: video.height,
                frames_per_second: FRAMES_PER_SECOND,
            },
            source,
            transcript,
            moments,
            shows_pill: recording_pill,
        }
        .render();
        let path = folder.join(arec::DOCUMENT_FILE);
        std::fs::write(&path, document)
            .wrap_err_with(|| format!("failed to write {}", path.display()))?;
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
