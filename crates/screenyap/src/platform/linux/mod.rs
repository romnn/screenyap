//! Linux: an X11 overlay draws, natively or through XWayland, or the optional GNOME Shell
//! extension where GNOME Shell runs it; evdev reads keys, and GStreamer records the ScreenCast
//! portal's stream in a Wayland session and the X server's screen in an X11 session.

mod capture;
mod frames;
mod gnome_shell;
mod input;
mod notify;
mod sound;
mod x11;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use color_eyre::eyre;
use tokio::sync::{mpsc, oneshot};

pub use capture::Capture;
use capture::Screen;
pub use frames::read_frames;
pub use input::setup;
pub use sound::play;

use crate::clock::MonotonicTime;
use crate::drawing::{FinishedDrawing, Tool};
use crate::keys::{Action, KeyTracker};
use crate::platform::{CaptureRequest, Click, ClickPosition, DesktopEvents, TakeId, WindowInfo};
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
    /// Whether the X server sees the pointer everywhere, as in an X11 session; under XWayland
    /// it sees the pointer only over X11 windows.
    x11_sees_pointer: bool,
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

    /// Hides the ink and the recording pill without forgetting them, or shows them again.
    async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        match self.drawing_extension() {
            Some(extension) => extension.set_hidden(hidden).await,
            None => self.x11.set_hidden(hidden).await,
        }
    }

    /// Where the pointer is now, from the extension drawing the take or an X11 session's X
    /// server, which a click just pressed is near; `None` where neither can say.
    async fn pointer(&self) -> Option<ClickPosition> {
        let point = if let Some(extension) = self.drawing_extension() {
            extension.pointer().await
        } else if self.x11_sees_pointer {
            self.x11.pointer().await.map(Some)
        } else {
            Ok(None)
        };
        match point {
            Ok(point) => point.map(|point| ClickPosition {
                point,
                exact: false,
            }),
            Err(err) => {
                tracing::debug!(?err, "failed to read where the pointer is");
                None
            }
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
    mut keys: mpsc::UnboundedReceiver<input::Input>,
    mut requests: mpsc::UnboundedReceiver<Drawing>,
    overlays: Arc<Overlays>,
    events: DesktopEvents,
) {
    let mut armed = false;
    // Whether the take hides everything the overlay draws, which also keeps tool chords from it.
    let mut hidden = false;
    // The tool whose chord is held, armed or not, so arming applies a chord held through the
    // start.
    let mut held = HeldTool::default();
    // Whether the armed take shows the recording pill.
    let mut pill = false;
    // Turns the X11 overlay's pill over while it shows; the extension times its own.
    let mut pill_clock: Option<tokio::time::Interval> = None;
    loop {
        // Input waiting is handled before a request, so the presses before a disarm are clicks of
        // the take it ends.
        let delivered = tokio::select! {
            biased;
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
            input = keys.recv() => match input {
                None => return,
                // A press with a tool's chord held draws, and the hidden stretch is cut out.
                Some(input::Input::Press { at, kernel }) => {
                    !armed || hidden || held.at(kernel).is_some()
                        || report_click(&overlays, &events.clicks, at).await
                }
                Some(input::Input::Key { event, at, kernel }) => {
                let mut delivered = true;
                for action in tracker.handle(event, at) {
                    delivered &= match action {
                        Action::Toggle(toggle) => events.toggles.send(toggle).is_ok(),
                        Action::SetTool(tool) => {
                            held.set(tool, kernel);
                            !armed || hidden || switch_tool(&overlays, tool, &events.drawings).await
                        }
                    };
                }
                delivered
                }
            },
            request = requests.recv() => match request {
                Some(Drawing::Arm { done, pill: shows_pill }) => {
                    armed = true;
                    hidden = false;
                    pill = shows_pill;
                    let x11_pill = pill && overlays.drawing_extension().is_none();
                    pill_clock = x11_pill.then(pill_ticks);
                    let delivered = take_held(&overlays, held.now(), &events.drawings).await;
                    if done.send(()).is_err() {
                        tracing::debug!("nobody waited for the drawing to start");
                    }
                    delivered
                }
                Some(Drawing::Disarm { done }) => {
                    armed = false;
                    pill_clock = None;
                    // The pointer goes back to the apps first, then the pill goes.
                    let delivered = switch_tool(&overlays, None, &events.drawings).await;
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
                        delivered = switch_tool(&overlays, None, &events.drawings).await;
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
                    let delivered =
                        !armed || take_held(&overlays, held.now(), &events.drawings).await;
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

/// The clock the X11 overlay's pill turns over by: a few ticks a second, so the time turns over
/// close to each whole second.
fn pill_ticks() -> tokio::time::Interval {
    let mut clock = tokio::time::interval(PILL_TICK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    clock
}

/// The tool whose chord is held, and the one held before it changed.
///
/// Each input device is read on its own, so a press can be read after a chord change it came
/// before; it is judged by the chord held when it happened, by the kernel's clock.
#[derive(Debug, Default)]
struct HeldTool {
    now: Option<Tool>,
    /// When the tool last changed, and the one held before.
    changed: Option<(SystemTime, Option<Tool>)>,
}

impl HeldTool {
    fn now(&self) -> Option<Tool> {
        self.now
    }

    /// The tool held when the kernel saw an event at `kernel`.
    fn at(&self, kernel: SystemTime) -> Option<Tool> {
        match self.changed {
            Some((when, before)) if kernel < when => before,
            _ => self.now,
        }
    }

    /// Holds `tool` from the event at `kernel` on.
    fn set(&mut self, tool: Option<Tool>, kernel: SystemTime) {
        if tool != self.now {
            self.changed = Some((kernel, self.now));
            self.now = tool;
        }
    }
}

/// Sends a press that reached the apps as a click, where the pointer is now; a press whose
/// place no one can say is left out. False once the daemon is gone.
async fn report_click(
    overlays: &Overlays,
    clicks: &mpsc::UnboundedSender<Click>,
    at: MonotonicTime,
) -> bool {
    match overlays.pointer().await {
        Some(position) => clicks.send(Click { at, position }).is_ok(),
        None => true,
    }
}

/// Hands the tool of a chord held now, if any, to whoever draws; false once the daemon is gone.
async fn take_held(
    overlays: &Overlays,
    held: Option<Tool>,
    drawings: &mpsc::UnboundedSender<FinishedDrawing>,
) -> bool {
    match held {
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
    match overlays.set_tool(tool).await {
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
        gstreamer::init()?;
        let session = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Session::Wayland
        } else {
            Session::X11
        };
        tracing::info!(?session, "connecting to the desktop");
        let connection = zbus::Connection::session().await?;
        let notifier = notify::Notifier::start(&connection).await?;
        let overlay = Overlay::connect(drawings.clone(), session == Session::X11)?;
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
            x11_sees_pointer: session == Session::X11,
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
                "screenyap's GNOME Shell extension is not running",
                "Log out and back in, or turn it on in Extensions.",
            ),
            gnome_shell::Unavailable::Outdated => (
                "screenyap's GNOME Shell extension is outdated",
                "Log out and back in to load its update.",
            ),
        };
        tracing::warn!(
            ?why,
            "this take draws through XWayland, which cannot draw over Wayland windows; {fix}"
        );
        if self.told_no_extension.load(Ordering::Acquire) {
            return;
        }
        let body = format!(
            "Drawing works only over X11 windows, not over Wayland ones such as most browsers. \
             {fix}"
        );
        match self.notify(summary, &body, None).await {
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
    pub async fn window_to_record(&self) -> eyre::Result<Option<WindowInfo>> {
        if let Some(extension) = self.overlays.drawing_extension() {
            return extension.focused_window().await;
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
        let area = self.overlays.x11.select_area().await?;
        Ok(area.map(|frame| WindowInfo { frame, title: None }))
    }

    /// Starts recording the screen and the microphone.
    pub async fn start_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        match self.session {
            // The extension works in the compositor's logical coordinates, which the portal uses
            // too.
            Session::Wayland if self.overlays.drawing_extension().is_some() => {
                Capture::start(request, Screen::Portal { monitors: None }).await
            }
            Session::Wayland => {
                let monitors = self.overlays.x11.monitors().await?;
                Capture::start(
                    request,
                    Screen::Portal {
                        monitors: Some(&monitors),
                    },
                )
                .await
            }
            Session::X11 => {
                let changes = self.overlays.x11.screen_changes();
                let monitors = self.overlays.x11.monitors().await?;
                let pointer = self.overlays.x11.pointer().await?;
                Capture::start(
                    request,
                    Screen::X11 {
                        monitors: &monitors,
                        pointer,
                        changes,
                    },
                )
                .await
            }
        }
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

/// Now on `CLOCK_MONOTONIC`, the clock the capture pipeline runs on.
fn monotonic_now() -> MonotonicTime {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanos = u64::try_from(now.tv_nsec).unwrap_or(0);
    MonotonicTime::from_nanos(seconds.saturating_mul(1_000_000_000).saturating_add(nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A press read after a chord change it came before is judged by the chord held then, and
    /// one after the change by the chord held now.
    #[test]
    fn a_press_is_judged_by_the_chord_held_when_it_happened() {
        let at = |millis| SystemTime::UNIX_EPOCH + Duration::from_millis(millis);
        let mut held = HeldTool::default();
        held.set(Some(Tool::Pen), at(100));
        held.set(None, at(500));
        assert_eq!(held.at(at(400)), Some(Tool::Pen));
        assert_eq!(held.at(at(600)), None);
        assert_eq!(held.now(), None);
        // A change to the same tool keeps the last real change.
        held.set(None, at(700));
        assert_eq!(held.at(at(400)), Some(Tool::Pen));
    }
}
