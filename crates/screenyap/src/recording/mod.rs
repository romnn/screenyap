//! One recording, from its start to its finished folder.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use color_eyre::eyre;
use futures_util::FutureExt as _;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::arec::{self, ClickMoment, ClickPlace, DrawMoment, Evidence, Source, Still};
use crate::chime::Chimes;
use crate::drawing::{FinishedDrawing, Shape};
use crate::geometry::{Point, Rect};
use crate::keys::RecordingKind;
use crate::platform::{
    Cancellation, Capture, CaptureRequest, CaptureSummary, Click, ClickPosition, Desktop, TakeId,
};
use crate::transcribe::Transcriber;
use crate::video::Frame;
use stills::FRAMES_DIR;

mod document;
mod room;
mod speech_frames;
mod stills;
mod strips;
mod workplace;

pub use document::{finish, recover};
pub use workplace::Workplace;

/// How long the ink takes to reach the capture once the overlay shows it again, which the cut
/// waits out so that the frames after it show the ink: a few frames at 60 per second.
const SHOW_SETTLE: Duration = Duration::from_millis(80);

/// How soon after a pen drawing's last stroke a pen stroke must start to join it, as part of one
/// gesture such as an icon or an arrow.
const GESTURE_PAUSE: Duration = Duration::from_millis(1500);

/// How often a take looks whether the disk has room for more video, a second of which is a few
/// megabytes.
const ROOM_CHECK: Duration = Duration::from_secs(1);

/// How often the disk is made to write out the video, which gets a fragment a second.
const SYNC: Duration = Duration::from_secs(1);

/// A recording folder's name: the local time its take started, to the second.
const FOLDER_NAME: &str = "%Y-%m-%d_%H-%M-%S";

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
    /// The last drawing, which the next pen stroke may still join.
    open: Option<OpenDrawing>,
    /// Whether the user drew outside the recorded area.
    drew_outside: bool,
    clicks: Vec<ClickMoment>,
    /// Marks the stop, if chimes are on.
    chimes: Option<Chimes>,
    /// Whether the overlay shows the recording pill, which the capture records.
    recording_pill: bool,
    /// Whether everything screenyap draws is hidden, which also cuts the stretch out of the
    /// video.
    hidden: bool,
    /// Where in the video each cut is, in order, which bounds the still searches before it.
    cuts: watch::Sender<Vec<Duration>>,
    /// Tells [`keep_on_disk`] that the capture has ended, by being dropped.
    capturing: mpsc::Sender<()>,
    /// What [`keep_on_disk`] says once the capture has ended.
    on_disk: JoinHandle<std::io::Result<()>>,
    /// Where in the video the take ends, once it is stopping.
    end: Option<Duration>,
    /// When to look again whether the disk has room for more video.
    room_checks: tokio::time::Interval,
    /// Whether the disk ran out of room, which ends the take.
    out_of_room: bool,
}

/// What the user should hear of a drawing that was added to a take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    Quietly,
    /// It is the first one that is not part of the take, since it lies outside the recorded area.
    FirstOutside,
}

/// A drawing whose still image may still be searched for and saved.
#[derive(Debug)]
struct PendingDrawing {
    shape: Shape,
    strokes: usize,
    started: Duration,
    finished: Duration,
    bounds: Rect,
    still: JoinHandle<Option<Still>>,
}

/// The last drawing of a take, which a pen stroke may still join, and the search for a frame
/// that shows it: one rectangle, or the pen strokes of one gesture so far.
#[derive(Debug)]
struct OpenDrawing {
    shape: Shape,
    started: Duration,
    finished: Duration,
    /// The bounds as fractions of the frame, so without what lies outside the recording.
    bounds: Rect,
    /// Points along each stroke, in video pixels.
    strokes: Vec<Vec<Point>>,
    /// Finds a frame that shows every stroke, which only closing the drawing saves, so the
    /// search a joining stroke replaces never writes anything.
    frame: JoinHandle<Option<Arc<Frame>>>,
}

impl OpenDrawing {
    /// Whether a drawing of `shape` over `bounds`, started at `started`, continues this one: a
    /// pen stroke begun soon after this pen drawing's last stroke, and near it, with none of the
    /// `cuts` between them.
    ///
    /// Near is within the drawing's larger side of it, measured on the part of the desktop the
    /// video shows, the `source`, so ink beyond a recorded window does not widen the reach.
    /// The strokes of an icon or the lines of a sketch join, while a rectangle, which frames one
    /// target on purpose, never does.
    /// A cut can join two strokes in the video that were drawn a minute and a page apart.
    fn continues(
        &self,
        shape: Shape,
        bounds: &Rect,
        started: Duration,
        cuts: &[Duration],
        source: &Rect,
    ) -> bool {
        let on_desktop = |bounds: &Rect| Rect {
            x: bounds.x * source.width,
            y: bounds.y * source.height,
            width: bounds.width * source.width,
            height: bounds.height * source.height,
        };
        let area = on_desktop(&self.bounds);
        let reach = area.width.max(area.height);
        self.shape == Shape::Pen
            && shape == Shape::Pen
            && started.saturating_sub(self.finished) <= GESTURE_PAUSE
            && !cuts
                .iter()
                .any(|cut| (self.finished..=started).contains(cut))
            && area.grown(reach).touches(&on_desktop(bounds))
    }

    /// Closes the drawing as the take's `number`th: no stroke joins it any more, and the frame
    /// its search finds is saved as its still.
    fn close(self, number: usize, frames_dir: PathBuf) -> PendingDrawing {
        let drawing = stills::Drawing {
            bounds: self.bounds,
            finished: self.finished,
            number,
        };
        let search = self.frame;
        let still = tokio::spawn(async move {
            let frame = search.await.unwrap_or_else(|err| {
                tracing::warn!(?err, "the still image search failed");
                None
            });
            let Some(frame) = frame else {
                tracing::warn!(
                    finished = ?drawing.finished,
                    "no captured frame showed the drawing, so its moment has no still"
                );
                return None;
            };
            stills::save_still(frame, &drawing, frames_dir).await
        });
        PendingDrawing {
            shape: self.shape,
            strokes: self.strokes.len(),
            started: self.started,
            finished: self.finished,
            bounds: self.bounds,
            still,
        }
    }
}

impl ActiveRecording {
    /// Creates a folder for `take` at the `workplace`, starts the capture and shows the overlay;
    /// `None` when the user cancels choosing the window to record, or takes the start back
    /// through `cancellation`.
    ///
    /// With `chimes`, one plays once the take records, with the microphone silenced meanwhile,
    /// and another at the stop, which the stop's cut keeps out.
    ///
    /// # Errors
    ///
    /// Returns an error when the folder cannot be created or the capture or overlay does not
    /// start.
    pub async fn start(
        desktop: &Desktop,
        workplace: &Workplace,
        take: TakeId,
        kind: RecordingKind,
        chimes: Option<Chimes>,
        cancellation: &Cancellation,
    ) -> eyre::Result<Option<Self>> {
        desktop.prepare_take().await?;
        let (region, source) = match kind {
            RecordingKind::Screen => (None, Source::Screen),
            RecordingKind::Window => match desktop.window_to_record(cancellation).await? {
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
        let folder = workplace.create(&local.strftime(FOLDER_NAME).to_string())?;
        let capture = match desktop
            .start_capture(CaptureRequest {
                video: folder.join(arec::VIDEO_FILE),
                region,
                cancellation: cancellation.clone(),
            })
            .await
        {
            Ok(capture) => capture,
            Err(err) => {
                workplace::remove_empty(&folder);
                if cancellation.is_requested() {
                    tracing::info!(?err, "the start was taken back");
                    return Ok(None);
                }
                return Err(err);
            }
        };
        let (capturing, ended) = mpsc::channel();
        let on_disk = tokio::task::spawn_blocking({
            let folder = folder.clone();
            move || keep_on_disk(&folder, &ended)
        });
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
        // Everything runs, so the chime says so, unless the capture has just ended: the daemon
        // then finishes the take and tells the user.
        if let Some(chimes) = &chimes
            && capture.ended().now_or_never().is_none()
        {
            chimes.started(capture.mute());
        }
        tracing::info!(folder = %folder.display(), ?kind, "recording started");
        Ok(Some(Self {
            take,
            folder,
            created: local.timestamp(),
            source,
            capture,
            drawings: Vec::new(),
            open: None,
            drew_outside: false,
            clicks: Vec::new(),
            chimes,
            recording_pill,
            hidden: false,
            cuts: watch::Sender::new(Vec::new()),
            capturing,
            on_disk,
            end: None,
            room_checks: tokio::time::interval(ROOM_CHECK),
            out_of_room: false,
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
    /// drawing of its own or as the next stroke of the drawing before it; one outside the recorded
    /// area is not part of the take.
    pub fn add_drawing(&mut self, drawing: &FinishedDrawing) -> Added {
        let (Some(started), Some(finished)) = (
            self.capture.media_time(drawing.started_at),
            // Stopping finishes the drawing in progress, which is after the take's end.
            self.capture.media_time(drawing.finished_at).or(self.end),
        ) else {
            tracing::debug!("ignored a drawing made before this recording's time zero");
            return Added::Quietly;
        };
        // A gesture whose ink the user removes is over: no later frame shows it whole.
        if drawing.after_removal
            && let Some(open) = self.open.take()
        {
            self.close(open);
        }
        let mapping = self.capture.mapping();
        let Some(bounds) = mapping.normalize_rect(&drawing.bounds) else {
            tracing::warn!("a drawing outside the recorded area is not part of the recording");
            return if std::mem::replace(&mut self.drew_outside, true) {
                Added::Quietly
            } else {
                Added::FirstOutside
            };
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
        let joins = self.open.as_ref().is_some_and(|open| {
            open.continues(
                drawing.shape,
                &bounds,
                started,
                &self.cuts.borrow(),
                &mapping.source,
            )
        });
        let open = match self.open.take() {
            Some(mut open) if joins => {
                // The search for the gesture so far has saved nothing, and nothing will.
                open.frame.abort();
                open.finished = finished;
                open.bounds = open.bounds.union(&bounds);
                open.strokes.push(samples);
                open.frame = self.find_frame(&open.strokes, finished);
                open
            }
            previous => {
                if let Some(previous) = previous {
                    self.close(previous);
                }
                let strokes = vec![samples];
                OpenDrawing {
                    shape: drawing.shape,
                    started,
                    finished,
                    bounds,
                    frame: self.find_frame(&strokes, finished),
                    strokes,
                }
            }
        };
        // Nothing joins a rectangle, so its still need not wait.
        match open.shape {
            Shape::Pen => self.open = Some(open),
            Shape::Rectangle => self.close(open),
        }
        Added::Quietly
    }

    /// Closes `drawing` as the take's next one.
    fn close(&mut self, drawing: OpenDrawing) {
        let number = self.drawings.len() + 1;
        let closed = drawing.close(number, self.folder.join(FRAMES_DIR));
        self.drawings.push(closed);
    }

    /// Starts looking for a frame that shows `strokes`, finished at `finished`.
    fn find_frame(
        &self,
        strokes: &[Vec<Point>],
        finished: Duration,
    ) -> JoinHandle<Option<Arc<Frame>>> {
        tokio::spawn(stills::find_frame(
            self.capture.frames(),
            self.cuts.subscribe(),
            strokes.to_vec(),
            finished,
        ))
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

    /// Resolves when the take ends on its own: the capture ends, such as when the user stops the
    /// sharing from the desktop, or the disk has no room for more video.
    pub async fn ended(&mut self) {
        while !self.out_of_room {
            tokio::select! {
                () = self.capture.ended() => return,
                _ = self.room_checks.tick() => {
                    let waiting = self.capture.waits_for_disk();
                    self.out_of_room = !room::for_video(&self.folder, waiting);
                }
            }
        }
    }

    /// Whether the take ended because the disk has no room for more video.
    pub fn out_of_room(&self) -> bool {
        self.out_of_room
    }

    /// Ends the take's timeline now, so nothing captured from here on reaches the video or the
    /// audio while drawings begun before it still count, and plays the stop chime, which the cut
    /// keeps out of the recording.
    pub fn cut(&mut self) {
        self.end = self.capture.pause();
        if let Some(chimes) = &self.chimes {
            chimes.stopped();
        }
    }

    /// Puts the take away after [`ActiveRecording::cut`]: the overlay goes, and what is left to
    /// save is returned.
    ///
    /// The caller adds every drawing begun before the cut first.
    pub async fn stop(self, desktop: &Desktop) -> SavingRecording {
        let Self {
            folder,
            created,
            source,
            capture,
            mut drawings,
            open,
            clicks,
            recording_pill,
            cuts,
            capturing,
            on_disk,
            out_of_room,
            ..
        } = self;
        // No stroke comes after the stop.
        if let Some(open) = open {
            let number = drawings.len() + 1;
            drawings.push(open.close(number, folder.join(FRAMES_DIR)));
        }
        if let Err(err) = desktop.end_overlay().await {
            tracing::warn!(?err, "failed to remove the drawing overlay");
        }
        SavingRecording {
            folder,
            created,
            source,
            capture,
            drawings,
            clicks,
            recording_pill,
            cuts,
            capturing,
            on_disk,
            out_of_room,
        }
    }
}

/// A take that has ended and whose video is still being finished.
#[derive(Debug)]
pub struct SavingRecording {
    folder: PathBuf,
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
    /// Tells [`keep_on_disk`] that the capture has ended, by being dropped.
    capturing: mpsc::Sender<()>,
    /// What [`keep_on_disk`] says once the capture has ended.
    on_disk: JoinHandle<std::io::Result<()>>,
    out_of_room: bool,
}

impl SavingRecording {
    /// Lets the still searches finish and the video be finalized, however long the machine
    /// takes; nothing here gives up on a timer.
    pub async fn finish(self) -> StoppedRecording {
        let Self {
            folder,
            created,
            source,
            capture,
            drawings,
            clicks,
            recording_pill,
            cuts,
            capturing,
            on_disk,
            out_of_room,
        } = self;
        // The video is finalized while the still searches run, since ending the stream releases
        // the last frames before the cut that the frame rate converter still holds.
        let cut_positions = cuts.borrow().clone();
        let stopped = async move {
            let summary = capture.stop().await;
            // Closing the cuts tells the still searches that the capture is finished.
            // ast-grep-ignore: no-explicit-drop
            drop(cuts);
            // ast-grep-ignore: no-explicit-drop
            drop(capturing);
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
        let (length, capture_failure) = match summary {
            Ok(CaptureSummary { duration }) => (
                Some(duration),
                out_of_room.then(|| "the disk was nearly full".to_owned()),
            ),
            Err(err) => (None, Some(format!("{err:#}"))),
        };
        match &capture_failure {
            None => tracing::info!(
                folder = %folder.display(),
                duration = ?length.unwrap_or_default(),
                drawings = moments.len(),
                stills = moments.iter().filter(|moment| moment.still.is_some()).count(),
                "recording saved; transcribing"
            ),
            Some(reason) => tracing::warn!(
                reason,
                folder = %folder.display(),
                "the capture ended early; delivering what is on disk"
            ),
        }
        StoppedRecording {
            folder,
            created,
            source,
            length,
            capture_failure,
            on_disk,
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
    created: jiff::Timestamp,
    source: Source,
    /// How long the video is, unless the capture failed to finish it.
    length: Option<Duration>,
    /// Why the recording holds less than the user meant it to.
    capture_failure: Option<String>,
    /// Whether the disk has the whole video, once it says so.
    on_disk: JoinHandle<std::io::Result<()>>,
    moments: Vec<DrawMoment>,
    clicks: Vec<ClickMoment>,
    recording_pill: bool,
    cuts: Vec<Duration>,
}

/// A finished recording, wherever it ended up.
#[derive(Debug)]
pub struct Delivered {
    pub folder: PathBuf,
    /// Why the folder is still at the workplace instead of in the user's folder.
    pub not_moved: Option<eyre::Report>,
}

impl StoppedRecording {
    /// Where the take is until it is delivered.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Transcribes the audio, saves each drawing's frame strip meanwhile, writes the AREC
    /// document, and moves the finished folder to `output_dir`.
    ///
    /// A capture that ended with an error still delivers what reached the disk, as a partial
    /// recording that names the error.
    ///
    /// # Errors
    ///
    /// Returns an error when the video cannot be read or the document cannot be written.
    pub async fn deliver(
        self,
        transcriber: &Transcriber,
        output_dir: &Path,
    ) -> eyre::Result<Delivered> {
        let Self {
            folder,
            created,
            source,
            length,
            capture_failure,
            on_disk,
            mut moments,
            clicks,
            recording_pill,
            cuts,
        } = self;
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
            // The document calls the take complete only once the disk has the whole video.
            let on_disk = on_disk.await.unwrap_or_else(|err| Err(err.into()));
            let unwritten = on_disk.err();
            let capture_failure = capture_failure.or_else(|| {
                unwritten.map(|err| format!("the disk failed to write the video: {err}"))
            });
            Evidence::Captured {
                source,
                moments,
                clicks,
                shows_pill: recording_pill,
                capture_failure,
            }
        };
        document::publish(&folder, created, evidence, transcriber).await?;
        Ok(match workplace::deliver(&folder, output_dir).await {
            Ok(folder) => Delivered {
                folder,
                not_moved: None,
            },
            Err(err) => Delivered {
                folder,
                not_moved: Some(err),
            },
        })
    }
}

/// Has the disk write out the video in `folder` every second while a capture writes it, and once
/// more when the capture has ended, which drops the other end of `capturing`.
///
/// The system keeps what was written in memory for a while, which a power cut loses.
/// This has a thread of its own, since a busy disk can take many seconds for one sync.
///
/// # Errors
///
/// Returns the first failure, after which the disk may lack a part of the video.
fn keep_on_disk(folder: &Path, capturing: &mpsc::Receiver<()>) -> std::io::Result<()> {
    let sync = |path: &Path| std::fs::File::open(path)?.sync_all();
    let video = folder.join(arec::VIDEO_FILE);
    // `and` gets what its argument has done already, so a failure keeps nothing later from the disk.
    let mut kept = Ok(());
    // Nobody finds the video again without its name in the folder, and the folder's own above it.
    for dir in folder.ancestors().take(2) {
        kept = kept.and(sync(dir));
    }
    loop {
        let ended = capturing.recv_timeout(SYNC) != Err(mpsc::RecvTimeoutError::Timeout);
        kept = kept.and(sync(&video));
        if ended {
            return kept;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The part of the desktop the video shows in these tests.
    const SOURCE: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 1000.0,
    };

    /// A pen drawing finished at 10 s, along a 100 px line without height at (100, 100).
    fn pen_line() -> OpenDrawing {
        OpenDrawing {
            shape: Shape::Pen,
            started: Duration::from_secs(9),
            finished: Duration::from_secs(10),
            bounds: Rect {
                x: 0.1,
                y: 0.1,
                width: 0.1,
                height: 0.0,
            },
            strokes: Vec::new(),
            frame: tokio::spawn(std::future::ready(None)),
        }
    }

    /// The bounds of a 50 px line without height at (`x`, `y`).
    fn line_at(x: f64, y: f64) -> Rect {
        Rect {
            x: x / 1000.0,
            y: y / 1000.0,
            width: 0.05,
            height: 0.0,
        }
    }

    /// A pen stroke begun within the pause after a pen drawing, within its larger side of it and
    /// with no cut between them, continues it, as the next row of a sketched list does.
    #[tokio::test]
    async fn a_stroke_soon_after_and_near_a_pen_drawing_continues_it() {
        let line = pen_line();
        let soon = Duration::from_millis(11_400);
        let continues = |bounds, started, cuts: &[Duration]| {
            line.continues(Shape::Pen, &bounds, started, cuts, &SOURCE)
        };
        // The next row, 60 px below a line without height
        assert!(continues(line_at(100.0, 160.0), soon, &[]));
        // Touching the edge of its reach
        assert!(continues(line_at(300.0, 100.0), soon, &[]));
        // Too late
        assert!(!continues(
            line_at(100.0, 160.0),
            Duration::from_millis(11_600),
            &[]
        ));
        // Too far
        assert!(!continues(line_at(301.0, 100.0), soon, &[]));
        // Hidden in between, so the strokes may be a minute and a page apart
        assert!(!continues(
            line_at(100.0, 160.0),
            soon,
            &[Duration::from_millis(10_500)]
        ));
    }

    /// A rectangle frames one target on purpose, so it never joins a drawing and none joins it.
    #[tokio::test]
    async fn rectangles_stay_drawings_of_their_own() {
        let soon = Duration::from_millis(10_500);
        let near = line_at(100.0, 120.0);
        assert!(!pen_line().continues(Shape::Rectangle, &near, soon, &[], &SOURCE));
        let rectangle = OpenDrawing {
            shape: Shape::Rectangle,
            ..pen_line()
        };
        assert!(!rectangle.continues(Shape::Pen, &near, soon, &[], &SOURCE));
    }

    /// Delivery hears whether the disk has the whole video once the capture has ended.
    #[test]
    fn a_video_the_disk_did_not_get_is_reported() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let once_ended = || {
            let (_, ended) = mpsc::channel();
            keep_on_disk(folder.path(), &ended)
        };
        assert!(once_ended().is_err());
        std::fs::write(folder.path().join(arec::VIDEO_FILE), "a video")?;
        once_ended()?;
        Ok(())
    }
}
