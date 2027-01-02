//! macOS: an event tap reads keys and routes the pointer, an `NSPanel` draws, and
//! ScreenCaptureKit records into an `AVAssetWriter`.

mod app;
mod capture;
mod clock;
mod displays;
mod frames;
mod indicator;
mod input;
mod overlay;
mod pill;
mod setup;
mod sound;
mod system;
mod window;

pub use app::block_on;
pub use capture::{Capture, Muted};
pub use frames::read_frames;
pub use setup::setup;
pub use sound::play;

use std::sync::Arc;

use color_eyre::eyre;
use objc2_core_graphics::CGEvent;
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};

use crate::drawing::FinishedDrawing;
use crate::geometry::Point;
use crate::keys::KeyTracker;
use crate::platform::{Cancellation, CaptureRequest, DesktopEvents, TakeId, WindowInfo};

/// An area to record, in global coordinates.
pub type Region = crate::geometry::Rect;
use input::Routing;

/// The desktop session screenyap runs in.
#[derive(Debug)]
pub struct Desktop {
    /// Where the event tap sends the pointer, shared with the tap's thread.
    routing: Arc<Mutex<Routing>>,
    drawings: mpsc::UnboundedSender<FinishedDrawing>,
    /// Where a click on the recording icon asks to stop its take.
    stops: mpsc::UnboundedSender<TakeId>,
}

impl Desktop {
    /// Starts the event tap, which turns keys into recording toggles and tool changes with
    /// `tracker` and sends toggles and drawings to `events`.
    ///
    /// # Errors
    ///
    /// Returns an error when macOS refuses the event tap, until Accessibility is allowed.
    pub fn connect(
        tracker: KeyTracker,
        events: DesktopEvents,
    ) -> impl Future<Output = eyre::Result<Self>> {
        let routing = Arc::new(Mutex::new(Routing::default()));
        let DesktopEvents {
            toggles,
            drawings,
            stops,
            clicks,
        } = events;
        let connected =
            input::spawn(tracker, Arc::clone(&routing), toggles, clicks).map(|()| Self {
                routing,
                drawings,
                stops,
            });
        std::future::ready(connected)
    }

    /// Nothing differs between takes on macOS.
    #[expect(
        clippy::unused_self,
        reason = "the platform API is a method everywhere; Linux checks its session per take"
    )]
    pub fn prepare_take(&self) -> impl Future<Output = eyre::Result<()>> {
        std::future::ready(Ok(()))
    }

    /// Shows the overlay over the recorded display and arms drawing, and says whether the capture
    /// records a recording pill, which it leaves out on macOS.
    ///
    /// # Errors
    ///
    /// Returns an error when AppKit's loop has stopped.
    pub async fn begin_overlay(&self, capture: &Capture) -> eyre::Result<bool> {
        let (display, drawings) = (capture.display(), self.drawings.clone());
        let routing = Arc::clone(&self.routing);
        let time = capture.time();
        // Presses go to the panel only once it is on screen; a chord held since before applies
        // at the next press.
        let shown = app::on_main(move |main| {
            let shown = overlay::begin(main, display, drawings);
            if shown {
                routing.lock().arm(display.bounds);
                pill::show(time);
            }
            shown
        })
        .await?;
        eyre::ensure!(shown, "the overlay could not be shown");
        Ok(false)
    }

    /// Shows the recording icon for `take` in the menu bar; a click on it sends `take` to
    /// [`DesktopEvents::stops`].
    pub async fn show_indicator(&self, take: TakeId) {
        let stops = self.stops.clone();
        if let Err(err) = app::on_main(move |main| indicator::show(main, take, stops)).await {
            tracing::warn!(?err, "failed to show the recording icon");
        }
    }

    /// Removes the recording icon, if one shows.
    pub async fn hide_indicator(&self) {
        if let Err(err) = app::on_main(|_| indicator::hide()).await {
            tracing::warn!(?err, "failed to remove the recording icon");
        }
    }

    /// Removes the overlay and every drawing on it.
    ///
    /// # Errors
    ///
    /// Returns an error when AppKit's loop has stopped.
    pub async fn end_overlay(&self) -> eyre::Result<()> {
        app::on_main(|_| overlay::end()).await
    }

    /// Hides everything the overlay draws during a take, with a stroke in progress finished and
    /// tool chords ignored, or shows it again.
    ///
    /// # Errors
    ///
    /// Returns an error when AppKit's loop has stopped.
    pub async fn set_overlay_hidden(&self, hidden: bool) -> eyre::Result<()> {
        let routing = Arc::clone(&self.routing);
        app::on_main(move |_| {
            if hidden {
                routing.lock().disarm();
            }
            // Showing leaves drawing disarmed until `resume_drawing`.
            overlay::set_hidden(hidden);
            pill::set_hidden(hidden);
        })
        .await
    }

    /// Lets tool chords reach the overlay again after [`Desktop::set_overlay_hidden`] showed
    /// it; called once the recording goes on.
    ///
    /// # Errors
    ///
    /// Returns an error when AppKit's loop has stopped.
    pub async fn resume_drawing(&self) -> eyre::Result<()> {
        let routing = Arc::clone(&self.routing);
        app::on_main(move |_| {
            if let Some(display) = overlay::shown_display() {
                routing.lock().arm(display);
            }
        })
        .await
    }

    /// Disarms drawing for this take, finishes a stroke in progress and removes the recording pill.
    ///
    /// It is the barrier a stop waits for: once it returns, every drawing finished before it has
    /// been sent, because the overlay handles pointer events in order on the main thread.
    ///
    /// # Errors
    ///
    /// Returns an error when AppKit's loop has stopped.
    pub async fn end_drawing(&self) -> eyre::Result<()> {
        self.routing.lock().disarm();
        app::on_main(|_| pill::end()).await
    }

    /// What a window recording records: the frontmost app's focused window, or else an area the
    /// user drags out; `None` when the user cancels.
    ///
    /// # Errors
    ///
    /// Returns an error when AppKit's loop has stopped.
    pub async fn window_to_record(
        &self,
        cancellation: &Cancellation,
    ) -> eyre::Result<Option<WindowInfo>> {
        let focused = tokio::task::spawn_blocking(|| {
            window::frontmost_app().and_then(window::focused_window)
        })
        .await?;
        if focused.is_some() {
            return Ok(focused);
        }
        let display = displays::at(pointer());
        let (reply, mut area) = oneshot::channel();
        let routing = Arc::clone(&self.routing);
        // The selection takes presses only once its panel is on screen, so a cancel cannot
        // arrive before the panel it ends.
        let shown = app::on_main(move |main| {
            let shown = overlay::select(main, display, reply);
            if shown {
                routing.lock().select(display.bounds);
                tracing::debug!("the overlay has the pointer");
            }
            shown
        })
        .await?;
        eyre::ensure!(shown, "the area selection could not be shown");
        let area = tokio::select! {
            area = &mut area => area.ok().flatten(),
            () = cancellation.requested() => {
                self.routing.lock().cancel_selection();
                // The overlay answers once its panel is gone, or never when AppKit has stopped.
                area.await.ok();
                None
            }
        };
        Ok(area.map(|frame| WindowInfo { frame, title: None }))
    }

    /// Starts recording what `request` asks for.
    ///
    /// # Errors
    ///
    /// Returns an error when macOS refuses the capture or it delivers nothing.
    pub async fn start_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        let started = Capture::start(request, pointer()).await;
        if started.is_err() {
            app::on_main(|_| pill::end()).await?;
        }
        started
    }

    /// Never returns: the overlay on macOS needs nothing that can go away.
    pub async fn overlay_stopped(&self) -> String {
        std::future::pending().await
    }

    /// Puts `text` on the clipboard.
    ///
    /// # Errors
    ///
    /// Returns an error when the pasteboard refuses the text.
    pub async fn copy_to_clipboard(&self, text: &str) -> eyre::Result<()> {
        system::copy_to_clipboard(text).await
    }

    /// Shows a notification.
    ///
    /// # Errors
    ///
    /// Returns an error when `osascript` fails.
    pub async fn notify(
        &self,
        summary: &str,
        body: &str,
        _folder: Option<&std::path::Path>,
    ) -> eyre::Result<()> {
        // A notification shown through osascript cannot react to a click.
        system::notify(summary, body).await
    }
}

/// Where the pointer is, in global coordinates.
fn pointer() -> Point {
    let location = CGEvent::location(CGEvent::new(None).as_deref());
    Point {
        x: location.x,
        y: location.y,
    }
}
