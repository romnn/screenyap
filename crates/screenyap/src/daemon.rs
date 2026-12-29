//! The daemon: turns keys into recordings and drawings into moments.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::chime::Chimes;
use crate::drawing::FinishedDrawing;
use crate::keys::KeyTracker;
use crate::keys::{RecordingKind, Toggle};
use crate::platform::{Cancellation, Click, Desktop, DesktopEvents, TakeId};
use crate::quit::QuitRequest;
use crate::recording::{self, ActiveRecording, Added, Delivered, StoppedRecording, Workplace};
use crate::transcribe::Transcriber;

/// What the daemon needs to run.
#[derive(Debug)]
pub struct Options {
    pub quit: QuitRequest,
    /// Turns keys into actions; the desktop runs it in its input path.
    pub keys: KeyTracker,
    pub transcriber: Transcriber,
    pub output_dir: PathBuf,
    /// The file all of this comes from.
    pub config: PathBuf,
    /// Whether a chime marks a recording's start and stop.
    pub sounds: bool,
}

/// The take the daemon is busy with, but for one that is only being saved.
#[derive(Default)]
enum Current {
    #[default]
    Nothing,
    Starting(Starting),
    Recording(Box<ActiveRecording>),
}

/// What became of the current take on its own.
enum Change {
    /// The start is over.
    Started {
        /// The take, unless the start failed or was taken back in time.
        recording: Option<Box<ActiveRecording>>,
        /// Whether the user took the start back, in time or not.
        taken_back: bool,
    },
    /// The capture ended.
    Ended,
}

impl Current {
    /// Resolves when the current take changes on its own.
    async fn changed(&mut self) -> Change {
        match self {
            Self::Nothing => std::future::pending().await,
            Self::Starting(starting) => Change::Started {
                recording: starting.finished().await,
                taken_back: *starting.cancel.borrow(),
            },
            Self::Recording(active) => {
                active.ended().await;
                Change::Ended
            }
        }
    }
}

/// A take that is starting, beside the daemon's loop, which goes on answering keys.
struct Starting {
    task: JoinHandle<Option<Box<ActiveRecording>>>,
    cancel: watch::Sender<bool>,
}

impl Starting {
    /// Has the start end as soon as it can.
    fn take_back(&self) {
        self.cancel.send_replace(true);
    }

    /// The started take; one can still come out of a start that was taken back too late.
    async fn finished(&mut self) -> Option<Box<ActiveRecording>> {
        (&mut self.task).await.unwrap_or_else(|err| {
            tracing::error!(?err, "starting the recording stopped unexpectedly");
            None
        })
    }
}

/// What the desktop reports during a take that the take keeps.
struct TakeEvents {
    drawings: mpsc::UnboundedReceiver<FinishedDrawing>,
    clicks: mpsc::UnboundedReceiver<Click>,
}

/// What the daemon works with, and the takes it is busy with.
struct Daemon {
    desktop: Arc<Desktop>,
    workplace: Arc<Workplace>,
    chimes: Option<Chimes>,
    events: TakeEvents,
    /// Stopped recordings, to be delivered in this order.
    deliveries: mpsc::UnboundedSender<StoppedRecording>,
    current: Current,
    /// The take whose video is still being finished, which holds the desktop until it is.
    saving: Option<JoinHandle<()>>,
    /// How many takes there were.
    takes: u64,
}

/// Runs until it is asked to quit, finishing any recording in progress before it returns.
///
/// Recordings are delivered one after another in the order they stopped, so the clipboard ends
/// up with the latest one, while keys keep being handled and a new recording can start.
///
/// # Errors
///
/// Returns an error when the desktop cannot be connected.
pub async fn run(options: Options) -> eyre::Result<()> {
    let Options {
        quit,
        keys,
        transcriber,
        output_dir,
        config,
        sounds,
    } = options;
    let _instance = lock_instance()?;
    let workplace = Arc::new(Workplace::open(config)?);
    let (toggle_sender, mut toggles) = mpsc::unbounded_channel();
    let (drawing_sender, drawings) = mpsc::unbounded_channel();
    let (stop_sender, mut stops) = mpsc::unbounded_channel();
    let (click_sender, clicks) = mpsc::unbounded_channel();
    let desktop = Arc::new(
        Desktop::connect(
            keys,
            DesktopEvents {
                toggles: toggle_sender,
                drawings: drawing_sender,
                stops: stop_sender,
                clicks: click_sender,
            },
        )
        .await?,
    );
    let (deliveries, queue) = mpsc::unbounded_channel();
    let delivery = tokio::spawn(deliver_in_order(
        // Listed here, before a take of this run can start.
        workplace.left_behind()?,
        Arc::clone(&workplace),
        quit.clone(),
        queue,
        Arc::clone(&desktop),
        transcriber,
        output_dir,
    ));
    let mut daemon = Daemon {
        desktop: Arc::clone(&desktop),
        workplace: Arc::clone(&workplace),
        chimes: sounds.then(Chimes::new),
        events: TakeEvents { drawings, clicks },
        deliveries,
        current: Current::Nothing,
        saving: None,
        takes: 0,
    };
    tracing::info!("screenyap is ready");

    let outcome = loop {
        // What the desktop reports of a take while it starts waits until the take runs.
        let starting = matches!(daemon.current, Current::Starting(_));
        tokio::select! {
            // What the user asked for comes first, so a key pressed while a take starts still
            // applies to that take when the start is over by now.
            biased;
            () = quit.requested() => break Ok(()),
            toggle = toggles.recv() => {
                let Some(toggle) = toggle else { break Ok(()) };
                daemon.toggle(toggle).await;
            }
            Some(take) = stops.recv(), if !starting => daemon.stop_take(take).await,
            Some(drawing) = daemon.events.drawings.recv(), if !starting => {
                if let Current::Recording(active) = &mut daemon.current
                    && active.add_drawing(&drawing) == Added::FirstOutside
                {
                    report_outside(&daemon.desktop);
                }
            }
            Some(click) = daemon.events.clicks.recv(), if !starting => {
                if let Current::Recording(active) = &mut daemon.current {
                    active.add_click(&click);
                }
            }
            () = saved(&mut daemon.saving) => {
                daemon.saving = None;
            }
            change = daemon.current.changed() => daemon.changed(change).await,
            reason = desktop.overlay_stopped() => {
                notify(&desktop, "screenyap stopped", &format!("The drawing overlay stopped: {reason}"), None).await;
                break Err(eyre::eyre!("the drawing overlay stopped: {reason}"));
            }
        }
    };

    tracing::info!(
        "finishing up; press Ctrl-C again to quit at once, and screenyap then finishes an \
         unfinished recording when it starts again"
    );
    // This closes the queue, so the delivery task ends once it has delivered what is in it.
    daemon.finish().await;
    delivery.await?;
    outcome
}

impl Daemon {
    /// Does what a recording key or the hiding key asks for.
    async fn toggle(&mut self, toggle: Toggle) {
        match (toggle, std::mem::take(&mut self.current)) {
            // Whether the last take is still saving is decided at the press.
            (Toggle::Recording(_), Current::Nothing)
                if self.saving.as_ref().is_some_and(|task| !task.is_finished()) =>
            {
                report_still_saving(&self.desktop).await;
            }
            (Toggle::Recording(kind), Current::Nothing) => self.start(kind),
            (Toggle::Recording(_), Current::Starting(starting)) => {
                starting.take_back();
                self.current = Current::Starting(starting);
            }
            (Toggle::Recording(_), Current::Recording(active)) => self.stop(active).await,
            (Toggle::Hidden, Current::Recording(mut active)) => {
                active.toggle_hidden(&self.desktop).await;
                self.current = Current::Recording(active);
            }
            // Outside a recording nothing shows, so there is nothing to hide.
            (Toggle::Hidden, other) => self.current = other,
        }
    }

    /// Starts a take in the background, and tells the user if it does not start.
    fn start(&mut self, kind: RecordingKind) {
        self.takes += 1;
        let take = TakeId(self.takes);
        let (cancel, cancellation) = Cancellation::new();
        let desktop = Arc::clone(&self.desktop);
        let (workplace, chimes) = (Arc::clone(&self.workplace), self.chimes.clone());
        let task = tokio::spawn(async move {
            let started =
                ActiveRecording::start(&desktop, &workplace, take, kind, chimes, &cancellation)
                    .await;
            started
                .map(|active| active.map(Box::new))
                .unwrap_or_else(|err| {
                    // The next press starts a new take, also while the desktop shows this.
                    tokio::spawn(async move { report_start_failure(&desktop, &err).await });
                    None
                })
        });
        self.current = Current::Starting(Starting { task, cancel });
    }

    /// Goes on after the current take changed on its own.
    async fn changed(&mut self, change: Change) {
        match (change, std::mem::take(&mut self.current)) {
            (
                Change::Started {
                    recording: Some(active),
                    taken_back,
                },
                _,
            ) => {
                if taken_back {
                    self.stop(active).await;
                } else {
                    self.desktop.show_indicator(active.take()).await;
                    self.current = Current::Recording(active);
                }
            }
            (Change::Ended, Current::Recording(active)) => {
                tracing::warn!(
                    out_of_room = active.out_of_room(),
                    "the recording ended on its own; finishing it"
                );
                self.stop(active).await;
            }
            _ => {}
        }
    }

    /// Ends the current take if it is `take`: a click on an earlier take's indicator, still on
    /// its way, stops nothing.
    async fn stop_take(&mut self, take: TakeId) {
        match std::mem::take(&mut self.current) {
            Current::Recording(active) if active.take() == take => {
                tracing::info!("the recording indicator asked to stop the recording");
                self.stop(active).await;
            }
            other => self.current = other,
        }
    }

    /// Ends `active` with every drawing and click from before the stop, and finishes saving it in
    /// the background, which then queues it for delivery.
    async fn stop(&mut self, mut active: Box<ActiveRecording>) {
        // The cut and the chime come before anything that waits on the desktop, so the take ends,
        // and says so, at the press.
        active.cut();
        // The indicator goes next, so it never offers to stop a take that is already stopping.
        self.desktop.hide_indicator().await;
        // Ending the drawing is the desktop's barrier: once it returns, every drawing finished
        // before the stop is queued, and no new one starts.
        if let Err(err) = self.desktop.end_drawing().await {
            tracing::warn!(?err, "failed to put the drawing tool away");
        }
        while let Ok(drawing) = self.events.drawings.try_recv() {
            if active.add_drawing(&drawing) == Added::FirstOutside {
                report_outside(&self.desktop);
            }
        }
        // Clicks reach the daemon as they happen, so every one before the press is queued by now;
        // only those are taken, so clicks that keep coming never hold up the stop, and the take
        // leaves out any after its end.
        for _ in 0..self.events.clicks.len() {
            let Ok(click) = self.events.clicks.try_recv() else {
                break;
            };
            active.add_click(&click);
        }
        let why = if active.out_of_room() {
            "The disk is nearly full. "
        } else {
            ""
        };
        let saving = active.stop(&self.desktop).await;
        let deliveries = self.deliveries.clone();
        self.saving = Some(tokio::spawn(async move {
            let stopped = saving.finish().await;
            if deliveries.send(stopped).is_err() {
                tracing::error!(
                    "the delivery of recordings stopped; this recording is not transcribed"
                );
            }
        }));
        // Keys go on being handled while the desktop shows the notification.
        let desktop = Arc::clone(&self.desktop);
        tokio::spawn(async move {
            let body =
                format!("{why}Saving it; the folder goes on the clipboard when it is ready.");
            notify(&desktop, "Recording stopped", &body, None).await;
        });
    }

    /// Ends the current take, or takes its start back, and waits until it is saved.
    async fn finish(mut self) {
        let unfinished = match std::mem::take(&mut self.current) {
            Current::Nothing => None,
            Current::Starting(mut starting) => {
                starting.take_back();
                starting.finished().await
            }
            Current::Recording(active) => Some(active),
        };
        if let Some(active) = unfinished {
            self.stop(active).await;
        }
        if self.saving.is_some() {
            saved(&mut self.saving).await;
        }
    }
}

/// Takes the lock that keeps a second daemon from answering the same keys.
///
/// The lock lasts as long as the returned file is open.
fn lock_instance() -> eyre::Result<std::fs::File> {
    let dir = dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .ok_or_else(|| eyre::eyre!("no runtime or cache directory for the instance lock"))?;
    std::fs::create_dir_all(&dir)
        .wrap_err_with(|| format!("failed to create {}", dir.display()))?;
    let path = dir.join("screenyap.lock");
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .wrap_err_with(|| format!("failed to open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => eyre::bail!("screenyap is already running"),
        Err(std::fs::TryLockError::Error(err)) => {
            Err(err).wrap_err_with(|| format!("failed to lock {}", path.display()))
        }
    }
}

/// Resolves when the take being saved is saved.
async fn saved(saving: &mut Option<JoinHandle<()>>) {
    match saving {
        Some(task) => {
            if let Err(err) = task.await {
                tracing::error!(?err, "saving the recording stopped unexpectedly");
            }
        }
        None => std::future::pending().await,
    }
}

/// What the user is told about a take that stays at the workplace for now.
const TRIES_AGAIN: &str = "screenyap tries again when it starts.";

/// Finishes the takes that earlier runs left behind, then transcribes and hands over each stopped
/// recording, in the order they stopped.
///
async fn deliver_in_order(
    left_behind: Vec<PathBuf>,
    workplace: Arc<Workplace>,
    quit: QuitRequest,
    mut queue: mpsc::UnboundedReceiver<StoppedRecording>,
    desktop: Arc<Desktop>,
    transcriber: Transcriber,
    output_dir: PathBuf,
) {
    for take in left_behind {
        // Whoever quits screenyap waits for its own takes only; the rest has its next start.
        if quit.is_requested() {
            break;
        }
        let finished = match workplace.check_config(&take) {
            Ok(()) => recording::finish(&take, &transcriber, &output_dir).await,
            Err(err) => Err(err),
        };
        report_left_behind(&desktop, &take, finished).await;
    }
    while let Some(stopped) = queue.recv().await {
        let folder = stopped.folder().to_owned();
        match stopped.deliver(&transcriber, &output_dir).await {
            Ok(delivered) => hand_over(&desktop, delivered).await,
            Err(err) => {
                tracing::error!(?err, folder = %folder.display(), "failed to finish the recording");
                let body = format!(
                    "{err:#}. What was recorded is in {}. {TRIES_AGAIN}",
                    folder.display()
                );
                notify(&desktop, "Recording failed", &body, Some(&folder)).await;
            }
        }
    }
}

/// Says where a take that an earlier run left behind is now, or that it is still in `left` and why.
///
/// The clipboard keeps what it has, since the user did not just make this recording.
async fn report_left_behind(desktop: &Desktop, left: &Path, finished: eyre::Result<PathBuf>) {
    match finished {
        Ok(folder) => {
            tracing::info!(folder = %folder.display(), "finished an earlier recording");
            let body = format!("It is in {}.", folder.display());
            notify(
                desktop,
                "An earlier recording is ready",
                &body,
                Some(&folder),
            )
            .await;
        }
        Err(err) => {
            tracing::warn!(?err, folder = %left.display(), "failed to finish an earlier recording");
            let body = format!("It is still in {}, because {err:#}.", left.display());
            let summary = "An earlier recording is not finished";
            notify(desktop, summary, &body, Some(left)).await;
        }
    }
}

/// Prints the folder, puts it on the clipboard and says where it is.
async fn hand_over(desktop: &Desktop, delivered: Delivered) {
    let Delivered { folder, not_moved } = delivered;
    let path = folder.display().to_string();
    // The folder's path on stdout lets scripts and tests pick it up; a closed terminal has none.
    if let Err(err) = writeln!(std::io::stdout(), "{path}") {
        tracing::debug!(?err, "failed to print the folder");
    }
    let body = match desktop.copy_to_clipboard(&path).await {
        Ok(()) => format!("{path} is on the clipboard."),
        Err(err) => {
            tracing::warn!(?err, "failed to copy the folder to the clipboard");
            format!("Saved to {path}; copying it to the clipboard failed.")
        }
    };
    let body = match not_moved {
        None => body,
        Some(err) => {
            tracing::warn!(?err, "failed to move the recording");
            format!("{body} But {err:#}. {TRIES_AGAIN}")
        }
    };
    notify(desktop, "Recording ready", &body, Some(&folder)).await;
    tracing::info!(folder = %path, "recording ready");
}

/// Says why a press started no recording while the last one is still being saved.
async fn report_still_saving(desktop: &Desktop) {
    notify(
        desktop,
        "Still saving the last recording",
        "A new recording can start once it is saved.",
        None,
    )
    .await;
}

/// Says that what the user drew is not in the recording, while the take goes on.
fn report_outside(desktop: &Arc<Desktop>) {
    let desktop = Arc::clone(desktop);
    tokio::spawn(async move {
        notify(
            &desktop,
            "Your drawing is not in the recording",
            "The recording shows another part of the desktop.",
            None,
        )
        .await;
    });
}

async fn report_start_failure(desktop: &Desktop, err: &eyre::Report) {
    tracing::error!(?err, "failed to start recording");
    notify(
        desktop,
        "Could not start recording",
        &format!("{err:#}"),
        None,
    )
    .await;
}

/// Shows a notification, which opens `folder` when it is clicked where the desktop allows.
async fn notify(desktop: &Desktop, summary: &str, body: &str, folder: Option<&Path>) {
    if let Err(err) = desktop.notify(summary, body, folder).await {
        tracing::debug!(?err, "failed to notify");
    }
}
