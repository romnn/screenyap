//! The daemon: turns keys into recordings and drawings into moments.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::drawing::FinishedDrawing;
use crate::keys::KeyTracker;
use crate::keys::{RecordingKind, Toggle};
use crate::platform::{Click, Desktop, DesktopEvents, TakeId};
use crate::recording::{ActiveRecording, StoppedRecording};
use crate::transcribe::Transcriber;

/// What the daemon needs to run.
#[derive(Debug)]
pub struct Options {
    /// Turns keys into actions; the desktop runs it in its input path.
    pub keys: KeyTracker,
    pub transcriber: Transcriber,
    pub output_dir: PathBuf,
    /// Whether a chime marks a recording's start and stop.
    pub sounds: bool,
}

/// Runs until interrupted, finishing any recording in progress before it returns.
///
/// Recordings are delivered one after another in the order they stopped, so the clipboard ends
/// up with the latest one, while keys keep being handled and a new recording can start.
///
/// # Errors
///
/// Returns an error when the desktop cannot be connected.
pub async fn run(options: Options) -> eyre::Result<()> {
    let Options {
        keys,
        transcriber,
        output_dir,
        sounds,
    } = options;
    let _instance = lock_instance()?;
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
    let mut events = TakeEvents { drawings, clicks };
    let (deliveries, queue) = mpsc::unbounded_channel();
    let delivery = tokio::spawn(deliver_in_order(queue, Arc::clone(&desktop), transcriber));
    let mut recording: Option<ActiveRecording> = None;
    // The take whose video is still being finished, which holds the desktop until it is.
    let mut saving: Option<JoinHandle<()>> = None;
    let mut takes = 0;
    tracing::info!("screenyap is ready");

    let outcome = loop {
        tokio::select! {
            toggle = toggles.recv() => {
                let Some(toggle) = toggle else { break Ok(()) };
                match (toggle, recording.take()) {
                    // Whether the last take is still saving is decided at the press.
                    (Toggle::Recording(_), None) if saving.as_ref().is_some_and(|task| !task.is_finished()) => {
                        report_still_saving(&desktop).await;
                    }
                    (Toggle::Recording(kind), None) => {
                        takes += 1;
                        let take = TakeId(takes);
                        recording = start(&desktop, take, kind, &output_dir, sounds).await;
                    }
                    (Toggle::Recording(_), Some(active)) => {
                        saving = Some(stop(active, &desktop, &mut events, &deliveries).await);
                    }
                    (Toggle::Hidden, Some(mut active)) => {
                        active.toggle_hidden(&desktop).await;
                        recording = Some(active);
                    }
                    // Outside a recording nothing shows, so there is nothing to hide.
                    (Toggle::Hidden, None) => {}
                }
            }
            // A click on an earlier take's indicator, still on its way, stops nothing.
            Some(take) = stops.recv() => {
                match recording.take() {
                    Some(active) if active.take() == take => {
                        tracing::info!("the recording indicator asked to stop the recording");
                        saving = Some(stop(active, &desktop, &mut events, &deliveries).await);
                    }
                    other => recording = other,
                }
            }
            () = saved(&mut saving) => {
                saving = None;
            }
            event = events.recv() => match (event, &mut recording) {
                (Some(TakeEvent::Drawing(drawing)), Some(active)) => active.add_drawing(&drawing),
                (Some(TakeEvent::Click(click)), Some(active)) => active.add_click(&click),
                _ => {}
            },
            () = capture_ended(recording.as_ref()) => {
                if let Some(active) = recording.take() {
                    tracing::warn!("the capture ended on its own; finishing the recording");
                    saving = Some(stop(active, &desktop, &mut events, &deliveries).await);
                }
            }
            reason = desktop.overlay_stopped() => {
                notify(&desktop, "screenyap stopped", &format!("The drawing overlay stopped: {reason}"), None).await;
                break Err(eyre::eyre!("the drawing overlay stopped: {reason}"));
            }
            interrupt = tokio::signal::ctrl_c() => {
                break interrupt.map_err(eyre::Report::from);
            }
        }
    };

    tracing::info!("stopping");
    if let Some(active) = recording.take() {
        saving = Some(stop(active, &desktop, &mut events, &deliveries).await);
    }
    if let Some(task) = saving {
        finish_saving(task).await?;
    }
    drop(deliveries);
    delivery.await?;
    outcome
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

/// Starts take `take` and shows its indicator; `None` when it did not start.
async fn start(
    desktop: &Desktop,
    take: TakeId,
    kind: RecordingKind,
    output_dir: &Path,
    sounds: bool,
) -> Option<ActiveRecording> {
    match ActiveRecording::start(desktop, take, kind, output_dir, sounds).await {
        Ok(started) => {
            if let Some(active) = &started {
                desktop.show_indicator(active.take()).await;
            }
            started
        }
        Err(err) => {
            report_start_failure(desktop, &err).await;
            None
        }
    }
}

/// Waits for the last take to be saved before quitting, unless Ctrl-C is pressed again.
async fn finish_saving(task: JoinHandle<()>) -> eyre::Result<()> {
    tracing::info!("waiting for the last recording to be saved; press Ctrl-C again to quit now");
    tokio::select! {
        saved = task => saved?,
        interrupt = tokio::signal::ctrl_c() => {
            interrupt?;
            tracing::warn!(
                "quitting before the last recording is saved; its video plays up to its last \
                 second, and `screenyap recover` finishes it"
            );
            // A save that never ends would hold the runtime's shutdown too.
            std::process::exit(130);
        }
    }
    Ok(())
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

async fn capture_ended(recording: Option<&ActiveRecording>) {
    match recording {
        Some(active) => active.ended().await,
        None => std::future::pending().await,
    }
}

/// What the desktop reports during a take that the take keeps.
struct TakeEvents {
    drawings: mpsc::UnboundedReceiver<FinishedDrawing>,
    clicks: mpsc::UnboundedReceiver<Click>,
}

/// One thing a take keeps.
enum TakeEvent {
    Drawing(FinishedDrawing),
    Click(Click),
}

impl TakeEvents {
    /// The next drawing or click; `None` once the desktop has gone.
    async fn recv(&mut self) -> Option<TakeEvent> {
        tokio::select! {
            Some(drawing) = self.drawings.recv() => Some(TakeEvent::Drawing(drawing)),
            Some(click) = self.clicks.recv() => Some(TakeEvent::Click(click)),
            else => None,
        }
    }
}

/// Ends a take at once, with every drawing and click from before the stop, and finishes saving
/// it in the background, which then queues it for delivery.
async fn stop(
    mut active: ActiveRecording,
    desktop: &Arc<Desktop>,
    events: &mut TakeEvents,
    deliveries: &mpsc::UnboundedSender<StoppedRecording>,
) -> JoinHandle<()> {
    // The cut and the chime come before anything that waits on the desktop, so the take ends,
    // and says so, at the press.
    active.cut();
    // The indicator goes next, so it never offers to stop a take that is already stopping.
    desktop.hide_indicator().await;
    // Ending the drawing is the desktop's barrier: once it returns, every drawing finished
    // before the stop is queued, and no new one starts.
    if let Err(err) = desktop.end_drawing().await {
        tracing::warn!(?err, "failed to put the drawing tool away");
    }
    while let Ok(drawing) = events.drawings.try_recv() {
        active.add_drawing(&drawing);
    }
    // Clicks reach the daemon as they happen, so every one before the press is queued by now;
    // the take leaves out any after its end.
    while let Ok(click) = events.clicks.try_recv() {
        active.add_click(&click);
    }
    let saving = active.stop(desktop).await;
    let task = tokio::spawn({
        let deliveries = deliveries.clone();
        async move {
            let stopped = saving.finish().await;
            if deliveries.send(stopped).is_err() {
                tracing::error!(
                    "the delivery of recordings stopped; this recording is not transcribed"
                );
            }
        }
    });
    // Keys go on being handled while the desktop shows the notification.
    tokio::spawn({
        let desktop = Arc::clone(desktop);
        async move {
            notify(
                &desktop,
                "Recording stopped",
                "Saving it; the folder goes on the clipboard when it is ready.",
                None,
            )
            .await;
        }
    });
    task
}

/// Transcribes and hands over each stopped recording, in the order they stopped.
async fn deliver_in_order(
    mut queue: mpsc::UnboundedReceiver<StoppedRecording>,
    desktop: Arc<Desktop>,
    transcriber: Transcriber,
) {
    while let Some(stopped) = queue.recv().await {
        match stopped.deliver(&transcriber).await {
            Ok(folder) => hand_over(&desktop, &folder).await,
            Err(err) => {
                tracing::error!(?err, "failed to finish the recording");
                notify(&desktop, "Recording failed", &format!("{err:#}"), None).await;
            }
        }
    }
}

/// Prints the folder, puts it on the clipboard and says where it is.
async fn hand_over(desktop: &Desktop, folder: &Path) {
    let path = folder.display().to_string();
    // The folder's path on stdout lets scripts and tests pick it up.
    println!("{path}");
    let body = match desktop.copy_to_clipboard(&path).await {
        Ok(()) => format!("{path} is on the clipboard."),
        Err(err) => {
            tracing::warn!(?err, "failed to copy the folder to the clipboard");
            format!("Saved to {path}; copying it to the clipboard failed.")
        }
    };
    notify(desktop, "Recording ready", &body, Some(folder)).await;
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
