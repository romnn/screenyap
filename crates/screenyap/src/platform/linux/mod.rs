//! Linux: an X11 overlay draws, natively or through XWayland, or the optional GNOME Shell
//! extension where GNOME Shell runs it; evdev reads keys, and GStreamer records the ScreenCast
//! portal's stream in a Wayland session and the X server's screen in an X11 session.

mod capture;
mod frames;
mod gnome_shell;
mod input;
mod notify;
mod sketch;
mod sound;
mod x11;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use color_eyre::eyre;
use tokio::sync::{mpsc, oneshot};

use capture::Screen;
pub use capture::{Capture, Muted};
pub use frames::read_frames;
pub use input::setup;
pub use sound::play;

use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::{Point, Rect};
use crate::keys::{Action, KeyTracker};
use crate::platform::placement::place_on_monitors;
use crate::platform::{Cancellation, CaptureRequest, Click, DesktopEvents, TakeId, WindowInfo};
use x11::Overlay;

/// Runs `future` on `runtime` to its end.
///
/// # Errors
///
/// Returns the future's error.
pub fn block_on(
    runtime: &tokio::runtime::Runtime,
    future: impl Future<Output = eyre::Result<()>> + Send + 'static,
) -> eyre::Result<()> {
    runtime.block_on(future)
}

/// An area to record, in the coordinates it was found in.
#[derive(Clone, Copy, Debug)]
pub enum Region {
    /// In the compositor's logical coordinates, which the GNOME Shell extension draws in.
    Logical(Rect),
    /// In the X screen's pixels, which the X11 overlay draws in, and on which the user drags an
    /// area out whoever draws the take.
    OnX(Rect),
}

impl Region {
    fn rect(self) -> Rect {
        match self {
            Region::Logical(rect) | Region::OnX(rect) => rect,
        }
    }
}

/// The kind of session, which decides where the screen comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Session {
    /// The ScreenCast portal shares the screen, and the overlay draws through XWayland.
    Wayland,
    /// The X server's screen is captured directly, and the overlay draws on it.
    X11,
}

/// The desktop session screenyap runs in.
#[derive(Debug)]
pub struct Desktop {
    session: Session,
    /// Shows notifications and opens a recording's folder when its notification is clicked.
    notifier: notify::Notifier,
    /// Shared with the task that routes keys, which changes the tool.
    overlays: Arc<Overlays>,
    /// Arms and disarms drawing for a take, through the task that routes keys.
    drawing: mpsc::UnboundedSender<Drawing>,
    /// Whether the user was told that takes draw without the GNOME Shell extension, which is
    /// said once per daemon.
    told_no_extension: AtomicBool,
    clicks: mpsc::UnboundedSender<Click>,
}

/// How often the recording pill checks whether its time turned over.
const PILL_TICK: Duration = Duration::from_millis(250);

/// Whoever draws: the X11 overlay, or the GNOME Shell extension for a take it draws.
#[derive(Debug)]
struct Overlays {
    /// Draws unless the extension does, and owns the clipboard either way.
    x11: Overlay,
    /// The GNOME Shell extension's interface, on GNOME under Wayland, whether or not GNOME Shell
    /// runs it.
    extension: Option<gnome_shell::Extension>,
    /// Whether the extension draws the current take, as [`Desktop::prepare_take`] chose.
    extension_draws: AtomicBool,
}

impl Overlays {
    /// The extension, if it draws the current take.
    fn drawing_extension(&self) -> Option<&gnome_shell::Extension> {
        self.extension
            .as_ref()
            .filter(|_| self.extension_draws.load(Ordering::Acquire))
    }

    /// Hands the pointer to the overlay with `tool`, or back to the apps with `None`, and
    /// returns the drawing this finished, if one was in progress.
    ///
    /// The extension reports every drawing through its signal instead, so with it this returns
    /// `None`, and its signal can still be on its way when this returns.
    async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        match self.drawing_extension() {
            Some(extension) => extension.set_tool(tool).await.map(|()| None),
            None => self.x11.set_tool(tool).await,
        }
    }

    /// Goes on with `tool` in place of the one in use, also in a drag in progress.
    async fn grow_tool(&self, tool: Tool) {
        let grown = match self.drawing_extension() {
            Some(extension) => extension.grow_tool(tool).await,
            None => self.x11.grow_tool(tool),
        };
        if let Err(err) = grown {
            tracing::warn!(?err, "failed to switch the drawing tool");
        }
    }

    /// Lets tool chords reach whoever draws, or puts the tool in use away and returns the drawing
    /// this finished, as [`Overlays::set_tool`] does.
    ///
    /// The extension takes the pointer only while it has a tool, so it needs no arming.
    async fn set_armed(&self, armed: bool) -> eyre::Result<Option<FinishedDrawing>> {
        match self.drawing_extension() {
            Some(_) if armed => Ok(None),
            Some(extension) => extension.set_tool(None).await.map(|()| None),
            None => self.x11.set_armed(armed).await,
        }
    }

    /// Hides the ink and the recording pill without forgetting them, or shows them again.
    async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        match self.drawing_extension() {
            Some(extension) => extension.set_hidden(hidden).await,
            None => self.x11.set_hidden(hidden).await,
        }
    }

    /// Removes the recording pill once the recording stops, and leaves the drawings.
    async fn hide_pill(&self) -> eyre::Result<()> {
        match self.drawing_extension() {
            Some(extension) => extension.hide_pill().await,
            None => self.x11.hide_pill(),
        }
    }
}

/// What the daemon asks of the task that routes keys.
#[derive(Debug)]
enum Drawing {
    /// The overlay shows for a take: tool chords hand it the pointer, starting with one held now,
    /// and `done` is answered once that one has; with `pill`, the overlay shows the recording
    /// pill until the take disarms.
    Arm {
        done: oneshot::Sender<()>,
        pill: bool,
    },
    /// The take is stopping: tool chords no longer reach the overlay, the tool in use is put
    /// away, and `done` is answered once the drawing that finished, if any, has been sent.
    Disarm { done: oneshot::Sender<()> },
    /// The overlay hides everything it draws, with the tool in use put away and tool chords
    /// ignored, or shows it again with the tools still put away; `done` is answered with
    /// whether it did.
    Hide {
        hidden: bool,
        done: oneshot::Sender<eyre::Result<()>>,
    },
    /// Tool chords reach the shown overlay again, starting with one held now.
    Resume { done: oneshot::Sender<()> },
}

/// Turns key events into recording toggles for the daemon and, while a take is armed, tool
/// changes for whoever draws, until the keyboards or the daemon go away.
///
/// Arming, tool changes and disarming all pass through this one task, so they apply in order.
async fn route_keys(
    mut tracker: KeyTracker,
    mut keys: mpsc::UnboundedReceiver<input::TimedKeyEvent>,
    mut requests: mpsc::UnboundedReceiver<Drawing>,
    overlays: Arc<Overlays>,
    events: DesktopEvents,
) {
    let mut armed = false;
    // Whether the take hides everything the overlay draws, which also keeps tool chords from it.
    let mut hidden = false;
    // The tool whose chord is held, armed or not, so arming applies a chord held through the
    // start.
    let mut held = None;
    // Whether the armed take shows the recording pill.
    let mut pill = false;
    // Turns the X11 overlay's pill over while it shows; the extension times its own.
    let mut pill_clock: Option<tokio::time::Interval> = None;
    loop {
        let delivered = tokio::select! {
            _ = async {
                match pill_clock.as_mut() {
                    Some(clock) => clock.tick().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Err(err) = overlays.x11.tick() {
                    tracing::debug!(?err, "failed to update the recording pill");
                }
                true
            }
            key = keys.recv() => {
                let Some(key) = key else { return };
                let mut delivered = true;
                for action in tracker.handle(key.event, key.at) {
                    delivered &= match action {
                        Action::Toggle(toggle) => events.toggles.send(toggle).is_ok(),
                        Action::GrowTool(tool) => {
                            held = Some(tool);
                            if armed && !hidden {
                                overlays.grow_tool(tool).await;
                            }
                            true
                        }
                        Action::SetTool(tool) => {
                            held = tool;
                            !armed || hidden || switch_tool(&overlays, tool, &events.drawings).await
                        }
                    };
                }
                delivered
            }
            request = requests.recv() => match request {
                Some(Drawing::Arm { done, pill: shows_pill }) => {
                    armed = true;
                    hidden = false;
                    pill = shows_pill;
                    let x11_pill = pill && overlays.drawing_extension().is_none();
                    pill_clock = x11_pill.then(start_pill_clock);
                    let delivered = arm(&overlays, held, &events.drawings).await;
                    if done.send(()).is_err() {
                        tracing::debug!("nobody waited for the drawing to start");
                    }
                    delivered
                }
                Some(Drawing::Disarm { done }) => {
                    armed = false;
                    pill_clock = None;
                    // The pointer goes back to the apps first, then the pill goes.
                    let delivered = deliver(overlays.set_armed(false).await, &events.drawings);
                    if std::mem::take(&mut pill)
                        && let Err(err) = overlays.hide_pill().await
                    {
                        tracing::debug!(?err, "failed to hide the recording pill");
                    }
                    if done.send(()).is_err() {
                        tracing::debug!("nobody waited for the drawing to end");
                    }
                    delivered
                }
                Some(Drawing::Hide { hidden: hide, done }) => {
                    // The pointer goes back to the apps, with a drawing in progress finished,
                    // before the ink hides.
                    let mut delivered = true;
                    if armed && hide {
                        delivered = deliver(overlays.set_armed(false).await, &events.drawings);
                    }
                    let applied = overlays.set_hidden(hide).await;
                    // Showing leaves the tools put away until `Resume`, once the recording
                    // goes on, so no drawing starts inside the cut.
                    if applied.is_ok() && hide {
                        hidden = true;
                    }
                    if done.send(applied).is_err() {
                        tracing::debug!("nobody waited for the overlay to hide or show");
                    }
                    delivered
                }
                Some(Drawing::Resume { done }) => {
                    hidden = false;
                    // A chord held through the show takes the pointer again.
                    let delivered = !armed || arm(&overlays, held, &events.drawings).await;
                    if done.send(()).is_err() {
                        tracing::debug!("nobody waited for drawing to resume");
                    }
                    delivered
                }
                None => return,
            },
        };
        if !delivered {
            return;
        }
    }
}

/// A few ticks a second, so the pill's time turns over close to each whole second.
fn start_pill_clock() -> tokio::time::Interval {
    let mut clock = tokio::time::interval(PILL_TICK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    clock
}

/// Lets tool chords reach whoever draws, starting with one held now; false once the daemon is
/// gone.
async fn arm(
    overlays: &Overlays,
    held: Option<Tool>,
    drawings: &mpsc::UnboundedSender<FinishedDrawing>,
) -> bool {
    deliver(overlays.set_armed(true).await, drawings)
        && match held {
            Some(tool) => switch_tool(overlays, Some(tool), drawings).await,
            None => true,
        }
}

/// Hands `tool` to whoever draws and sends the drawing this finished; false once the daemon is
/// gone.
#[tracing::instrument(level = "debug", skip_all, fields(?tool))]
async fn switch_tool(
    overlays: &Overlays,
    tool: Option<Tool>,
    drawings: &mpsc::UnboundedSender<FinishedDrawing>,
) -> bool {
    deliver(overlays.set_tool(tool).await, drawings)
}

/// Sends the drawing a change of the tools finished; false once the daemon is gone.
fn deliver(
    changed: eyre::Result<Option<FinishedDrawing>>,
    drawings: &mpsc::UnboundedSender<FinishedDrawing>,
) -> bool {
    match changed {
        Ok(Some(drawing)) => drawings.send(drawing).is_ok(),
        Ok(None) => true,
        Err(err) => {
            tracing::warn!(?err, "failed to switch the drawing tool");
            true
        }
    }
}

impl Desktop {
    /// Connects to the desktop, and starts turning keys into recording toggles and tool changes
    /// with `tracker` and sending them and the drawings to `events`.
    ///
    /// # Errors
    ///
    /// Returns an error when the session is not supported, there is no X server to draw on, or
    /// no keyboard can be read.
    pub async fn connect(tracker: KeyTracker, events: DesktopEvents) -> eyre::Result<Self> {
        let drawings = events.drawings.clone();
        let clicks = events.clicks.clone();
        gstreamer::init()?;
        let session = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Session::Wayland
        } else {
            Session::X11
        };
        tracing::info!(?session, "connecting to the desktop");
        let connection = zbus::Connection::session().await?;
        let notifier = notify::Notifier::start(&connection).await?;
        let overlay = Overlay::connect(
            drawings.clone(),
            // Under Wayland an X client gets no press meant for a Wayland window.
            (session == Session::X11).then_some(&tracker.bindings),
        )?;
        // The extension makes up for what Wayland keeps from X11 clients, which an X11 session
        // does not.
        let on_gnome = std::env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|desktops| desktops.split(':').any(|desktop| desktop == "GNOME"));
        let extension = if session == Session::Wayland && on_gnome {
            Some(
                gnome_shell::Extension::connect(&connection, drawings, events.stops.clone())
                    .await?,
            )
        } else {
            None
        };
        let overlays = Arc::new(Overlays {
            x11: overlay,
            extension,
            extension_draws: AtomicBool::new(false),
        });
        let (keys, key_events) = mpsc::unbounded_channel();
        input::spawn(keys)?;
        let (drawing, requests) = mpsc::unbounded_channel();
        tokio::spawn(route_keys(
            tracker,
            key_events,
            requests,
            Arc::clone(&overlays),
            events,
        ));
        Ok(Self {
            session,
            notifier,
            overlays,
            drawing,
            told_no_extension: AtomicBool::new(false),
            clicks,
        })
    }

    /// Chooses who draws the next take: the extension when GNOME Shell runs it now, and the
    /// X11 overlay otherwise, so enabling or disabling the extension takes effect at once.
    ///
    /// # Errors
    ///
    /// Returns an error in an X11 session without a compositing manager, where the overlay's
    /// transparent windows would hide the screen.
    pub async fn prepare_take(&self) -> eyre::Result<()> {
        let draws = match &self.overlays.extension {
            Some(extension) => match extension.can_draw().await {
                Ok(()) => true,
                Err(why) => {
                    self.tell_no_extension(why).await;
                    false
                }
            },
            None => false,
        };
        self.overlays
            .extension_draws
            .store(draws, Ordering::Release);
        // Checked for each take, since a compositing manager may start after screenyap.
        eyre::ensure!(
            self.session == Session::Wayland || self.overlays.x11.composited().await?,
            "screenyap draws on X11 through a compositing manager, and none is running; turn on \
             the window manager's compositing or start one, such as picom"
        );
        let overlay = if draws {
            "GNOME Shell extension"
        } else {
            "X11"
        };
        tracing::info!(overlay, "this take draws through the {overlay} overlay");
        Ok(())
    }

    /// Says, in the log and once per daemon in a notification, that this GNOME session's takes
    /// draw through XWayland, which cannot draw over native Wayland windows.
    async fn tell_no_extension(&self, why: gnome_shell::Unavailable) {
        let (summary, fix) = match why {
            gnome_shell::Unavailable::NotRunning => (
                "screenyap's GNOME Shell extension is not running".to_owned(),
                "Log out and back in, or turn it on in Extensions.",
            ),
            gnome_shell::Unavailable::Unsupported { gnome } => (
                format!("screenyap's GNOME Shell extension does not support GNOME {gnome}"),
                "Log in to an X11 session, if there is one, to draw over every window.",
            ),
            gnome_shell::Unavailable::Outdated => (
                "screenyap's GNOME Shell extension is outdated".to_owned(),
                "Log out and back in to load its update.",
            ),
        };
        tracing::warn!(
            "{summary}, so this take draws through XWayland, which cannot draw over Wayland \
             windows; {fix}"
        );
        if self.told_no_extension.load(Ordering::Acquire) {
            return;
        }
        let body = format!(
            "Drawing works only over X11 windows, not over Wayland ones such as most browsers. \
             {fix}"
        );
        match self.notify(&summary, &body, None).await {
            Ok(()) => self.told_no_extension.store(true, Ordering::Release),
            Err(err) => tracing::debug!(?err, "failed to say that the extension does not draw"),
        }
    }

    /// Shows the overlay for a recording, and says whether it shows the recording pill, which
    /// the capture then records.
    pub async fn begin_overlay(&self, capture: &Capture) -> eyre::Result<bool> {
        let pill = match self.overlays.drawing_extension() {
            Some(extension) => extension.begin_overlay(capture.mapping().source).await?,
            None => self
                .overlays
                .x11
                .begin(capture.overlay_scale(), capture.mapping().source)?,
        };
        let (done, armed) = oneshot::channel();
        self.drawing
            .send(Drawing::Arm { done, pill })
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))?;
        armed
            .await
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))?;
        Ok(pill)
    }

    /// Shows the recording icon for `take` in the top bar, which only the GNOME Shell extension
    /// draws; a click on it sends `take` to [`DesktopEvents::stops`].
    pub async fn show_indicator(&self, take: TakeId) {
        if let Some(extension) = self.overlays.drawing_extension() {
            extension.show_indicator(take).await;
        }
    }

    /// Removes the recording icon, if one shows.
    pub async fn hide_indicator(&self) {
        if let Some(extension) = self.overlays.drawing_extension() {
            extension.hide_indicator().await;
        }
    }

    /// Removes the overlay and every drawing on it.
    pub async fn end_overlay(&self) -> eyre::Result<()> {
        match self.overlays.drawing_extension() {
            Some(extension) => extension.end_overlay().await,
            None => self.overlays.x11.end(),
        }
    }

    /// Hides everything the overlay draws during a take, with the tool in use put away and tool
    /// chords ignored, or shows it again.
    ///
    /// # Errors
    ///
    /// Returns an error when the task that routes keys has stopped or the overlay could not
    /// hide or show.
    pub async fn set_overlay_hidden(&self, hidden: bool) -> eyre::Result<()> {
        let (done, applied) = oneshot::channel();
        self.drawing
            .send(Drawing::Hide { hidden, done })
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))?;
        applied
            .await
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))?
    }

    /// Lets tool chords reach the overlay again after [`Desktop::set_overlay_hidden`] showed it,
    /// starting with one held now; called once the recording goes on.
    ///
    /// # Errors
    ///
    /// Returns an error when the task that routes keys has stopped.
    pub async fn resume_drawing(&self) -> eyre::Result<()> {
        let (done, resumed) = oneshot::channel();
        self.drawing
            .send(Drawing::Resume { done })
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))?;
        resumed
            .await
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))
    }

    /// Puts the drawing tool away for good in this take and sends the drawing this finished.
    ///
    /// It is the barrier a stop waits for: once it returns, every drawing finished before it has
    /// been sent, apart from the extension's signals still on their way, and tool chords no
    /// longer reach the overlay.
    ///
    /// # Errors
    ///
    /// Returns an error when the task that routes keys has stopped.
    pub async fn end_drawing(&self) -> eyre::Result<()> {
        let (done, ended) = oneshot::channel();
        self.drawing
            .send(Drawing::Disarm { done })
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))?;
        ended
            .await
            .map_err(|_| eyre::eyre!("the task that routes keys stopped"))
    }

    /// What a window recording records: the focused window where the extension or an X11
    /// session's window manager names it, and otherwise an area the user drags out; `None` when
    /// there is none or the user cancels.
    ///
    /// Wayland keeps the focused window and its position from other clients, so without the
    /// extension the area is chosen by hand.
    pub async fn window_to_record(
        &self,
        cancellation: &Cancellation,
    ) -> eyre::Result<Option<WindowInfo>> {
        if let Some(extension) = self.overlays.drawing_extension()
            && let Some(window) = extension.focused_window().await?
        {
            return Ok(Some(window));
        }
        if self.session == Session::X11
            && let Some(window) = self.overlays.x11.focused_window().await?
        {
            return Ok(Some(window));
        }
        // The dimmed screen alone does not say that it waits for a drag.
        if let Err(err) = self
            .notify(
                "Drag out the area to record",
                "Right-click to cancel.",
                None,
            )
            .await
        {
            tracing::debug!(?err, "failed to say how to choose the area");
        }
        let choosing = self.overlays.x11.select_area();
        tokio::pin!(choosing);
        let area = tokio::select! {
            // The selection begins before it can be cancelled.
            biased;
            area = &mut choosing => area?,
            () = cancellation.requested() => {
                self.overlays.x11.cancel_selection()?;
                // The overlay answers once the screen is as it was before.
                choosing.await?;
                None
            }
        };
        Ok(area.map(|area| WindowInfo {
            frame: Region::OnX(area),
            title: None,
        }))
    }

    /// Starts recording the screen and the microphone.
    pub async fn start_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        match self.session {
            Session::Wayland => self.start_portal_capture(request).await,
            Session::X11 => {
                let changes = self.overlays.x11.screen_changes();
                let monitors = self.overlays.x11.monitors().await?;
                let pointer = self.overlays.x11.pointer().await?;
                let scale = self.overlays.x11.scale().await?;
                // Under Wayland nothing tells which presses reach the apps.
                let clicks = x11::record_clicks(self.clicks.clone())
                    .inspect_err(|err| tracing::warn!(?err, "this recording logs no clicks"))
                    .ok();
                let mut capture = Capture::start(
                    request,
                    Screen::X11 {
                        monitors: &monitors,
                        pointer,
                        scale,
                        changes,
                    },
                )
                .await?;
                capture.clicks = clicks;
                Ok(capture)
            }
        }
    }

    /// Starts recording through the ScreenCast portal, of the monitor that holds the most of the
    /// requested region, or for the whole screen of the one the pointer is on, as far as the
    /// desktop says where that is.
    async fn start_portal_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        let extension = self.overlays.drawing_extension();
        let (x_monitors, desktop) = match (extension, request.region) {
            (Some(extension), None | Some(Region::Logical(_))) => {
                (None, extension.desktop().await?)
            }
            _ => (Some(self.overlays.x11.monitors().await?), None),
        };
        let region = request.region.map(Region::rect);
        let wanted = match (&x_monitors, desktop) {
            (None, Some(desktop)) => Some(place_on_monitors(
                &desktop.monitors,
                desktop.pointer,
                region,
            )?),
            // An X client under Wayland does not know where the pointer is, which places only a
            // recording of the whole screen.
            (Some(monitors), _) if region.is_some() => {
                let nowhere = Point { x: 0.0, y: 0.0 };
                Some(place_on_monitors(monitors, nowhere, region)?)
            }
            _ => None,
        };
        let screen = Screen::Portal {
            monitors: x_monitors.as_deref(),
            wanted: wanted.map(|placement| placement.monitor),
            draws_logical: extension.is_some(),
        };
        Capture::start(request, screen).await
    }

    /// Resolves when the overlay can no longer draw, with the reason.
    pub async fn overlay_stopped(&self) -> String {
        self.overlays.x11.stopped().await
    }

    /// Puts `text` on the clipboard.
    pub async fn copy_to_clipboard(&self, text: &str) -> eyre::Result<()> {
        self.overlays.x11.copy(text).await
    }

    /// Shows a desktop notification, which opens `folder` when it is clicked.
    pub async fn notify(
        &self,
        summary: &str,
        body: &str,
        folder: Option<&std::path::Path>,
    ) -> eyre::Result<()> {
        self.notifier.send(summary, body, folder).await
    }
}
