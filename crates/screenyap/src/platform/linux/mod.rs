//! Linux: the compositor's layer shell, the X server or the optional GNOME Shell extension puts the
//! overlay above every window; evdev reads keys, and GStreamer records the ScreenCast portal's
//! stream in a Wayland session and the X server's screen in an X11 session.

mod capture;
mod clock;
mod frames;
mod gnome_shell;
mod input;
mod notify;
mod overlays;
mod sketch;
mod sound;
mod wayland;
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
use overlays::{Drawer, Overlays};
pub use sound::play;

use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::{Point, Rect};
use crate::keys::{Action, KeyTracker};
use crate::platform::placement::place_on_monitors;
use crate::platform::{Cancellation, CaptureRequest, Click, DesktopEvents, TakeId, WindowInfo};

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
    /// In the compositor's logical coordinates, which overlays draw in unless they are the X server's.
    Logical(Rect),
    /// In the X screen's pixels, which the X11 overlay draws in, and which it lets the user drag an
    /// area out in even when the GNOME Shell extension draws the take.
    OnX(Rect),
}

impl Region {
    fn rect(self) -> Rect {
        match self {
            Region::Logical(rect) | Region::OnX(rect) => rect,
        }
    }
}

/// The desktop session screenyap runs in.
#[derive(Debug)]
pub struct Desktop {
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

/// How long the notification service and GNOME Shell get to answer a call.
///
/// Without a limit one that hangs would hold up a stop, and every later recording's document.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// How often the recording pill checks whether its time turned over.
const PILL_TICK: Duration = Duration::from_millis(250);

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
    // Turns the pill over while it shows, unless the extension does, which times its own.
    let mut pill_clock: Option<tokio::time::Interval> = None;
    loop {
        let delivered = tokio::select! {
            _ = async {
                match pill_clock.as_mut() {
                    Some(clock) => clock.tick().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Err(err) = overlays.tick() {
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
                    let times_itself = matches!(overlays.drawer(), Drawer::Extension(_));
                    pill_clock = (pill && !times_itself).then(start_pill_clock);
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
        let connection = zbus::connection::Builder::session()
            .method_timeout(ANSWER_LIMIT)
            .build()
            .await?;
        let notifier = notify::Notifier::start(&connection).await?;
        let overlays = if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            // Only in an X11 session does the X server hand over the presses made with a chord.
            Overlays::X11(x11::Overlay::connect(drawings, Some(&tracker.bindings))?)
        } else if let Some(overlay) = wayland::Overlay::connect(drawings.clone())? {
            Overlays::Layers(overlay)
        } else {
            let on_gnome = std::env::var("XDG_CURRENT_DESKTOP")
                .is_ok_and(|desktops| desktops.split(':').any(|desktop| desktop == "GNOME"));
            Overlays::XWayland {
                x11: x11::Overlay::connect(drawings.clone(), None)?,
                extension: if on_gnome {
                    let stops = events.stops.clone();
                    Some(gnome_shell::Extension::connect(&connection, drawings, stops).await?)
                } else {
                    None
                },
                extension_draws: AtomicBool::new(false),
            }
        };
        let overlays = Arc::new(overlays);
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
            notifier,
            overlays,
            drawing,
            told_no_extension: AtomicBool::new(false),
            clicks,
        })
    }

    /// Chooses who draws the next take, where there is a choice: the extension when GNOME Shell runs
    /// it now, and the X11 overlay otherwise, so enabling or disabling the extension takes effect
    /// at once.
    ///
    /// # Errors
    ///
    /// Returns an error in an X11 session without a compositing manager, where the overlay's
    /// transparent windows would hide the screen.
    pub async fn prepare_take(&self) -> eyre::Result<()> {
        match &*self.overlays {
            // Checked for each take, since a compositing manager may start after screenyap.
            Overlays::X11(x11) => eyre::ensure!(
                x11.composited().await?,
                "screenyap draws on X11 through a compositing manager, and none is running; turn \
                 on the window manager's compositing or start one, such as picom"
            ),
            Overlays::Layers(_) => {}
            Overlays::XWayland {
                extension,
                extension_draws,
                ..
            } => {
                let draws = match extension {
                    Some(extension) => match extension.can_draw().await {
                        Ok(()) => true,
                        Err(why) => {
                            self.tell_no_extension(why).await;
                            false
                        }
                    },
                    None => false,
                };
                extension_draws.store(draws, Ordering::Release);
            }
        }
        let overlay = match self.overlays.drawer() {
            Drawer::X11(_) => "X11",
            Drawer::Layers(_) => "layer shell",
            Drawer::Extension(_) => "GNOME Shell extension",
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
        let recorded = capture.mapping().source;
        let pill = match self.overlays.drawer() {
            Drawer::X11(x11) => x11.begin(capture.overlay_scale(), recorded)?,
            Drawer::Layers(overlay) => overlay.begin(recorded)?,
            Drawer::Extension(extension) => extension.begin_overlay(recorded).await?,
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
        if let Drawer::Extension(extension) = self.overlays.drawer() {
            extension.show_indicator(take).await;
        }
    }

    /// Removes the recording icon, if one shows.
    pub async fn hide_indicator(&self) {
        if let Drawer::Extension(extension) = self.overlays.drawer() {
            extension.hide_indicator().await;
        }
    }

    /// Removes the overlay and every drawing on it.
    pub async fn end_overlay(&self) -> eyre::Result<()> {
        self.overlays.end().await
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
    /// been sent, and tool chords no longer reach the overlay.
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
        let focused = match &*self.overlays {
            Overlays::X11(x11) => x11.focused_window().await?,
            Overlays::Layers(_) => None,
            Overlays::XWayland { .. } => match self.overlays.drawer() {
                Drawer::Extension(extension) => extension.focused_window().await?,
                _ => None,
            },
        };
        if focused.is_some() {
            return Ok(focused);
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
        let choosing = self.overlays.select_area();
        tokio::pin!(choosing);
        let area = tokio::select! {
            // The selection begins before it can be cancelled.
            biased;
            area = &mut choosing => area?,
            () = cancellation.requested() => {
                self.overlays.cancel_selection()?;
                // The overlay answers once the screen is as it was before.
                choosing.await?;
                None
            }
        };
        Ok(area.map(|frame| WindowInfo { frame, title: None }))
    }

    /// Starts recording the screen and the microphone.
    pub async fn start_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        match &*self.overlays {
            Overlays::Layers(_) | Overlays::XWayland { .. } => {
                self.start_portal_capture(request).await
            }
            Overlays::X11(x11) => {
                let changes = x11.screen_changes();
                let monitors = x11.monitors().await?;
                let pointer = x11.pointer().await?;
                let scale = x11.scale().await?;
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
    /// requested region, or for the whole screen of the one in use, as far as the desktop says which
    /// that is.
    async fn start_portal_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        let region = request.region.map(Region::rect);
        let (x_monitors, monitors, wanted) = match (&*self.overlays, self.overlays.drawer()) {
            (Overlays::Layers(overlay), _) => {
                let monitors = overlay.monitors().await?;
                let wanted = match region {
                    Some(region) => {
                        let place = monitor_of(region, &places(&monitors))?;
                        Some(identified(place, &monitors, |there| there == place))
                    }
                    None => overlay.monitor_in_use().await?,
                };
                (None, monitors, wanted)
            }
            (_, Drawer::Extension(extension))
                if !matches!(request.region, Some(Region::OnX(_))) =>
            {
                match extension.desktop().await? {
                    Some(gnome_shell::Desktop { monitors, pointer }) => {
                        let place = place_on_monitors(&places(&monitors), pointer, region)?.monitor;
                        let wanted = identified(place, &monitors, |there| there == place);
                        (None, monitors, Some(wanted))
                    }
                    None => (None, Vec::new(), None),
                }
            }
            (Overlays::X11(x11) | Overlays::XWayland { x11, .. }, drawer) => {
                let x_monitors = x11.monitors().await?;
                // For the whole screen nobody says which monitor is in use.
                let wanted = region
                    .map(|region| monitor_of(region, &x_monitors))
                    .transpose()?;
                let desktop = match drawer {
                    Drawer::Extension(extension) => extension.desktop().await?,
                    _ => None,
                };
                let monitors = desktop.map(|desktop| desktop.monitors).unwrap_or_default();
                let wanted = wanted.map(|place| {
                    let on_x = |there| capture::matching_monitor(there, &x_monitors);
                    identified(place, &monitors, |there| on_x(there) == Some(place))
                });
                (Some(x_monitors), monitors, wanted)
            }
        };
        let screen = Screen::Portal {
            x_monitors: x_monitors.as_deref(),
            monitors: &monitors,
            wanted,
            draws_logical: !matches!(self.overlays.drawer(), Drawer::X11(_)),
            overlay: match &*self.overlays {
                Overlays::Layers(overlay) => Some(overlay),
                _ => None,
            },
        };
        Capture::start(request, screen).await
    }

    /// Resolves when the overlay can no longer draw, with the reason.
    pub async fn overlay_stopped(&self) -> String {
        self.overlays.stopped().await
    }

    /// Puts `text` on the clipboard.
    pub async fn copy_to_clipboard(&self, text: &str) -> eyre::Result<()> {
        self.overlays.copy(text).await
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

/// A monitor of a Wayland desktop.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// Where it is, in the compositor's logical coordinates.
    pub place: Rect,
    /// What tells it from the others wherever it is, if the desktop says so.
    pub id: Option<String>,
}

impl Output {
    /// Whether this is the same monitor as `other`: their identities say so also when the monitors
    /// are rearranged meanwhile, and without both, whether they are at the `same_place`.
    fn is(&self, other: &Self, same_place: bool) -> bool {
        match (&self.id, &other.id) {
            (Some(id), Some(other)) => id == other,
            _ => same_place,
        }
    }
}

/// The monitor at `place`, with the identity of the one of the `monitors` that `is_there`.
fn identified(place: Rect, monitors: &[Output], is_there: impl Fn(Rect) -> bool) -> Output {
    let there = monitors.iter().find(|monitor| is_there(monitor.place));
    Output {
        place,
        id: there.and_then(|monitor| monitor.id.clone()),
    }
}

/// Where each of the `monitors` is.
fn places(monitors: &[Output]) -> Vec<Rect> {
    monitors.iter().map(|monitor| monitor.place).collect()
}

/// The one of the `monitors` that holds the most of `region`.
fn monitor_of(region: Rect, monitors: &[Rect]) -> eyre::Result<Rect> {
    // The pointer decides only for the whole screen.
    let pointer = Point { x: 0.0, y: 0.0 };
    Ok(place_on_monitors(monitors, pointer, Some(region))?.monitor)
}
