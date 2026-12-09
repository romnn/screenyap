//! The overlay's thread: what the pointer does on the catch window in each mode, and the
//! commands that switch modes.

use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use tokio::sync::{mpsc, oneshot, watch};
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::Command;
use super::desktop;
use super::ink;
use super::pill::Pill;
use super::setup::{OVERHANG, Setup, overhung};
use crate::clock::MonotonicTime;
use crate::drawing::stroke::Stroke;
use crate::drawing::{FinishedDrawing, Shape, Tool};
use crate::geometry::{Point, Rect};
use crate::platform::{Click, ClickPosition};

/// How long after connecting the overlay maps no 32-bit window.
///
/// Connecting starts XWayland when it is not running yet, and XWayland 24.1 crashes when a
/// 32-bit window is mapped within about 0.3 seconds of its start.
const SETTLE_TIME: Duration = Duration::from_secs(1);

/// The screen dims to this premultiplied ARGB color while an area is dragged out.
const DIM: u32 = 0x5000_0000;

/// An area dragged smaller than this many pixels on a side counts as a click, which the
/// selection ignores.
const MIN_AREA_SIDE: f64 = 8.0;

const PRIMARY_BUTTON: u8 = 1;

const SECONDARY_BUTTON: u8 = 3;

/// What the pointer does on the catch window.
pub(super) enum Mode {
    /// No recording and no area being chosen.
    Hidden,
    /// A recording, with the ink window shown.
    Drawing {
        tool: Option<Tool>,
        drag: Option<Drag>,
    },
    /// An area is being dragged out on the dimmed screen.
    Selecting {
        area: oneshot::Sender<Option<Rect>>,
        from: Option<Point>,
        to: Point,
    },
}

/// A press of the primary button that has not been released yet.
pub(super) enum Drag {
    Ink(Stroke),
    Erase { last: Point },
}

pub(super) struct State {
    pub(super) connection: Arc<RustConnection>,
    pub(super) setup: Setup,
    commands: std_mpsc::Receiver<Command>,
    drawings: mpsc::UnboundedSender<FinishedDrawing>,
    /// Every press of a pointer button that reaches an app during a recording, in an X11
    /// session.
    clicks: mpsc::UnboundedSender<Click>,
    /// Counts the times the screen stopped being recordable as it was: its monitors changed, or
    /// the compositing manager went away.
    screen: watch::Sender<u64>,
    ready_at: Instant,
    pub(super) mode: Mode,
    pub(super) strokes: Vec<Stroke>,
    pub(super) scale: f64,
    /// Areas of the ink window to repaint once the queued events are handled.
    pub(super) damage: Vec<Rect>,
    pub(super) clipboard: Option<Vec<u8>>,
    /// The recording pill, while a recording shows one.
    pub(super) pill: Option<Pill>,
}

impl State {
    pub(super) fn new(
        connection: Arc<RustConnection>,
        setup: Setup,
        commands: std_mpsc::Receiver<Command>,
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
        clicks: mpsc::UnboundedSender<Click>,
        screen: watch::Sender<u64>,
    ) -> Self {
        Self {
            connection,
            setup,
            commands,
            drawings,
            clicks,
            screen,
            ready_at: Instant::now() + SETTLE_TIME,
            mode: Mode::Hidden,
            strokes: Vec::new(),
            scale: 1.0,
            damage: Vec::new(),
            clipboard: None,
            pill: None,
        }
    }

    /// Handles events and commands until the X connection fails.
    pub(super) fn run(mut self) -> eyre::Result<std::convert::Infallible> {
        loop {
            let event = self.connection.wait_for_event()?;
            let batch = tracing::debug_span!("x11_batch", events = tracing::field::Empty).entered();
            self.handle(event)?;
            // Motion arrives faster than it is worth painting, so the queue is drained first.
            let mut events = 1_u32;
            while let Some(event) = self.connection.poll_for_event()? {
                self.handle(event)?;
                events += 1;
            }
            batch.record("events", events);
            self.repaint()?;
            self.connection.flush()?;
        }
    }

    fn handle(&mut self, event: Event) -> eyre::Result<()> {
        let windows = self.setup.windows;
        match event {
            Event::ClientMessage(message) if message.type_ == self.setup.atoms.wake => {
                while let Ok(command) = self.commands.try_recv() {
                    self.command(command)?;
                }
            }
            Event::ButtonPress(press) if press.event == windows.catch => {
                self.press(press.detail, root_point(press.root_x, press.root_y))?;
            }
            Event::MotionNotify(motion) if motion.event == windows.catch => {
                self.motion(root_point(motion.root_x, motion.root_y))?;
            }
            Event::ButtonRelease(release) if release.event == windows.catch => {
                self.release(release.detail, root_point(release.root_x, release.root_y))?;
            }
            Event::Expose(expose) if expose.window == windows.ink => {
                self.damage.push(Rect {
                    x: f64::from(expose.x) - f64::from(OVERHANG),
                    y: f64::from(expose.y) - f64::from(OVERHANG),
                    width: f64::from(expose.width),
                    height: f64::from(expose.height),
                });
            }
            Event::Expose(expose) if expose.window == windows.catch => self.draw_outline()?,
            Event::EnterNotify(enter) if enter.event == windows.catch => {
                tracing::debug!("the overlay has the pointer");
            }
            Event::SelectionRequest(request) => self.serve_selection(&request)?,
            Event::SelectionClear(clear) if clear.selection == self.setup.atoms.clipboard => {
                self.clipboard = None;
            }
            Event::ConfigureNotify(configure) if configure.window == self.setup.root => {
                self.setup.size = (configure.width, configure.height);
                let size = ConfigureWindowAux::new()
                    .width(u32::from(overhung(configure.width)))
                    .height(u32::from(overhung(configure.height)));
                self.connection.configure_window(windows.ink, &size)?;
                self.connection.configure_window(windows.catch, &size)?;
                self.screen_changed();
            }
            Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => self.screen_changed(),
            Event::XfixesSelectionNotify(notify)
                if notify.selection == self.setup.atoms.compositing_manager
                    && notify.owner == x11rb::NONE =>
            {
                self.compositor_lost()?;
            }
            // Requests to windows that went away, such as a clipboard requestor, fail harmlessly.
            Event::XinputRawButtonPress(press) => self.report_click(press.detail),
            Event::Error(err) => tracing::debug!(?err, "X request failed"),
            _ => {}
        }
        Ok(())
    }

    #[tracing::instrument(level = "debug", skip_all, name = "x11_command")]
    fn command(&mut self, command: Command) -> eyre::Result<()> {
        let windows = self.setup.windows;
        match command {
            Command::Begin { scale, pill } => {
                if !self.blended()? {
                    // The capture of this take ends on the change, and the take with it.
                    tracing::warn!("no compositing manager runs; the overlay stays hidden");
                    self.screen_changed();
                    return Ok(());
                }
                self.settle();
                self.scale = scale;
                self.strokes.clear();
                self.mode = Mode::Drawing {
                    tool: None,
                    drag: None,
                };
                self.pill = pill;
                self.damage.extend(self.pill.as_ref().map(Pill::bounds));
                self.connection.map_window(windows.ink)?;
                self.raise(windows.ink)?;
            }
            Command::End => {
                self.strokes.clear();
                self.damage.clear();
                self.pill = None;
                self.mode = Mode::Hidden;
                self.connection.unmap_window(windows.catch)?;
                self.connection.unmap_window(windows.ink)?;
            }
            Command::Tick => {
                if let Some(changed) = self.pill.as_mut().and_then(Pill::tick) {
                    self.damage.push(changed);
                }
            }
            Command::SetHidden { hidden, done } => {
                self.set_hidden(hidden)?;
                if done.send(()).is_err() {
                    tracing::debug!("nobody waited for the overlay to hide or show");
                }
            }
            Command::HidePill => {
                self.damage
                    .extend(self.pill.take().as_ref().map(Pill::bounds));
            }
            Command::SetTool { tool, finished } => {
                let drawing = self.set_tool(tool)?;
                if finished.send(drawing).is_err() {
                    tracing::debug!("nobody waited for the tool change");
                }
            }
            Command::SelectArea { area } => {
                if !matches!(self.mode, Mode::Hidden) || !self.blended()? {
                    if area.send(None).is_err() {
                        tracing::debug!("nobody waited for the area");
                    }
                    return Ok(());
                }
                self.settle();
                self.connection.change_window_attributes(
                    windows.catch,
                    &ChangeWindowAttributesAux::new().background_pixel(DIM),
                )?;
                self.connection.map_window(windows.catch)?;
                self.raise(windows.catch)?;
                self.connection.flush()?;
                self.mode = Mode::Selecting {
                    area,
                    from: None,
                    to: Point { x: 0.0, y: 0.0 },
                };
            }
            Command::Copy { text, owned } => {
                self.clipboard = Some(text.into_bytes());
                let clipboard = self.setup.atoms.clipboard;
                self.connection
                    .set_selection_owner(windows.control, clipboard, CURRENT_TIME)?;
                let owner = self
                    .connection
                    .get_selection_owner(clipboard)?
                    .reply()?
                    .owner;
                if owned.send(owner == windows.control).is_err() {
                    tracing::debug!("nobody waited for the clipboard");
                }
            }
            Command::Query(ask) => ask(&self.connection, &self.setup),
        }
        Ok(())
    }

    fn set_tool(&mut self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        let catch = self.setup.windows.catch;
        let finished = self.finish_drag();
        let Mode::Drawing { tool: active, .. } = &mut self.mode else {
            return Ok(None);
        };
        let was_active = active.is_some();
        *active = tool;
        match (was_active, tool.is_some()) {
            // The flush sends the map at once, rather than at the end of the batch, because a
            // click right after the chord goes to whatever is mapped when Mutter sees it.
            (false, true) => {
                self.settle();
                self.connection.map_window(catch)?;
                self.raise(catch)?;
                self.connection.flush()?;
                tracing::debug!(?tool, "the overlay takes the pointer");
            }
            (true, false) => {
                self.connection.unmap_window(catch)?;
                self.connection.flush()?;
            }
            _ => {}
        }
        Ok(finished)
    }

    fn press(&mut self, button: u8, point: Point) -> eyre::Result<()> {
        match &mut self.mode {
            Mode::Drawing {
                tool: Some(tool),
                drag,
            } if button == PRIMARY_BUTTON => {
                let (tool, now) = (*tool, monotonic_now());
                *drag = Some(match tool {
                    Tool::Pen => Drag::Ink(Stroke::new(Shape::Pen, point, now)),
                    Tool::Rectangle => Drag::Ink(Stroke::new(Shape::Rectangle, point, now)),
                    Tool::Eraser => Drag::Erase { last: point },
                });
                if tool == Tool::Eraser {
                    self.erase(point, point);
                } else {
                    self.damage
                        .push(Rect::spanning(point, point).grown(ink::reach(self.scale)));
                }
            }
            Mode::Drawing {
                tool: Some(_),
                drag,
            } if button == SECONDARY_BUTTON => {
                *drag = None;
                self.strokes.clear();
                self.damage.clear();
                // The window's transparent background replaces everything, without a repaint.
                self.connection
                    .clear_area(false, self.setup.windows.ink, 0, 0, 0, 0)?;
                // Clearing took the pill with the drawings.
                self.damage.extend(self.pill.as_ref().map(Pill::bounds));
            }
            Mode::Selecting { from, to, .. } if button == PRIMARY_BUTTON => {
                *from = Some(point);
                *to = point;
            }
            Mode::Selecting { .. } if button == SECONDARY_BUTTON => self.finish_selection(None)?,
            _ => {}
        }
        Ok(())
    }

    fn motion(&mut self, point: Point) -> eyre::Result<()> {
        match &mut self.mode {
            Mode::Drawing {
                drag: Some(Drag::Ink(stroke)),
                ..
            } => {
                let reach = ink::reach(self.scale);
                self.damage.extend(
                    stroke
                        .extend(point)
                        .into_iter()
                        .map(|changed| changed.grown(reach)),
                );
            }
            Mode::Drawing {
                drag: Some(Drag::Erase { last }),
                ..
            } => {
                let from = std::mem::replace(last, point);
                self.erase(from, point);
            }
            Mode::Selecting {
                from: Some(_), to, ..
            } => {
                let previous = std::mem::replace(to, point);
                self.clear_outline(previous)?;
                self.draw_outline()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn release(&mut self, button: u8, point: Point) -> eyre::Result<()> {
        if button != PRIMARY_BUTTON {
            return Ok(());
        }
        match &self.mode {
            Mode::Drawing { .. } => {
                if let Some(drawing) = self.finish_drag()
                    && self.drawings.send(drawing).is_err()
                {
                    tracing::debug!("a drawing finished after the daemon stopped");
                }
            }
            Mode::Selecting {
                from: Some(from), ..
            } => {
                let area = Rect::spanning(*from, point);
                if area.width >= MIN_AREA_SIDE && area.height >= MIN_AREA_SIDE {
                    self.finish_selection(Some(area))?;
                } else {
                    // A click is not an area: the selection waits for a drag, and only a
                    // right-click cancels it.
                    self.restart_selection()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Forgets the start of a selection's drag, with its outline, so the next press starts
    /// another.
    fn restart_selection(&mut self) -> eyre::Result<()> {
        let Mode::Selecting { to, .. } = &self.mode else {
            return Ok(());
        };
        self.clear_outline(*to)?;
        if let Mode::Selecting { from, .. } = &mut self.mode {
            *from = None;
        }
        Ok(())
    }

    /// Ends the drag in progress and returns the drawing it made, if one was meant.
    fn finish_drag(&mut self) -> Option<FinishedDrawing> {
        let Mode::Drawing { drag, .. } = &mut self.mode else {
            return None;
        };
        let Drag::Ink(stroke) = drag.take()? else {
            return None;
        };
        if stroke.is_accidental(self.scale) {
            self.damage
                .push(stroke.bounds().grown(ink::reach(self.scale)));
            return None;
        }
        let drawing = stroke.finish(monotonic_now(), self.scale);
        self.strokes.push(stroke);
        Some(drawing)
    }

    /// Removes every drawing the eraser touches on its way from `from` to `to`.
    fn erase(&mut self, from: Point, to: Point) {
        let (scale, reach) = (self.scale, ink::reach(self.scale));
        let damage = &mut self.damage;
        self.strokes.retain(|stroke| {
            let touched = stroke.touched_by(from, to, scale);
            if touched {
                damage.push(stroke.bounds().grown(reach));
            }
            !touched
        });
    }

    fn finish_selection(&mut self, area: Option<Rect>) -> eyre::Result<()> {
        let catch = self.setup.windows.catch;
        if let Mode::Selecting { area: reply, .. } = std::mem::replace(&mut self.mode, Mode::Hidden)
            && reply.send(area).is_err()
        {
            tracing::debug!("nobody waited for the area");
        }
        self.connection.unmap_window(catch)?;
        self.connection.change_window_attributes(
            catch,
            &ChangeWindowAttributesAux::new().background_pixel(0),
        )?;
        Ok(())
    }

    /// Whether the overlay's transparent windows would be blended over the screen if mapped now.
    fn blended(&self) -> eyre::Result<bool> {
        Ok(!self.setup.needs_compositing_manager
            || desktop::composited(&self.connection, &self.setup)?)
    }

    fn screen_changed(&self) {
        self.screen.send_modify(|changes| *changes += 1);
    }

    /// Hides the overlay at once when the compositing manager stops, since its transparent
    /// windows would turn the screen black: an area selection is cancelled, a drawing in
    /// progress is finished, and a capture of the screen ends.
    fn compositor_lost(&mut self) -> eyre::Result<()> {
        tracing::warn!("the compositing manager stopped; hiding the overlay");
        match &self.mode {
            Mode::Selecting { .. } => self.finish_selection(None)?,
            Mode::Drawing { .. } => {
                if let Some(drawing) = self.finish_drag()
                    && self.drawings.send(drawing).is_err()
                {
                    tracing::debug!("a drawing finished after the daemon stopped");
                }
                self.mode = Mode::Hidden;
                self.connection.unmap_window(self.setup.windows.catch)?;
                self.connection.unmap_window(self.setup.windows.ink)?;
            }
            Mode::Hidden => {}
        }
        self.screen_changed();
        Ok(())
    }

    fn raise(&self, window: Window) -> eyre::Result<()> {
        self.connection.configure_window(
            window,
            &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
        )?;
        Ok(())
    }

    /// Hides a take's ink window, drawings and pill included, without forgetting them, or shows
    /// it; once this returns the X server has it, painted when shown.
    fn set_hidden(&mut self, hidden: bool) -> eyre::Result<()> {
        // The pill's clock stands still while hidden, as the cut video does.
        if let Some(pill) = &mut self.pill {
            pill.set_paused(hidden);
        }
        if !matches!(self.mode, Mode::Drawing { .. }) {
            return Ok(());
        }
        let ink = self.setup.windows.ink;
        if hidden {
            self.connection.unmap_window(ink)?;
        } else {
            self.connection.map_window(ink)?;
            self.raise(ink)?;
            // Painted at once rather than at its expose, so the ink is back when this returns.
            let (width, height) = self.setup.size;
            self.damage.push(Rect {
                x: 0.0,
                y: 0.0,
                width: f64::from(width),
                height: f64::from(height),
            });
            self.repaint()?;
        }
        self.connection.sync()?;
        Ok(())
    }

    /// Waits out [`SETTLE_TIME`] before the first window is mapped.
    fn settle(&self) {
        if let Some(remaining) = self.ready_at.checked_duration_since(Instant::now()) {
            std::thread::sleep(remaining);
        }
    }
}

impl State {
    /// Reports a press of pointer button `button` as a click, where the pointer is just after
    /// it, when it goes to an app during a recording: no tool's chord holds the pointer for the
    /// ink then. Buttons 4 to 7 are a wheel's steps, no clicks.
    fn report_click(&self, button: u32) {
        if !(1..=3).contains(&button) || !matches!(self.mode, Mode::Drawing { tool: None, .. }) {
            return;
        }
        let at = monotonic_now();
        match desktop::pointer(&self.connection, &self.setup) {
            Ok(point) => {
                let position = ClickPosition {
                    point,
                    exact: false,
                };
                if self.clicks.send(Click { at, position }).is_err() {
                    tracing::debug!("the daemon stopped listening for clicks");
                }
            }
            Err(err) => tracing::debug!(?err, "failed to read where the pointer is"),
        }
    }
}

fn root_point(x: i16, y: i16) -> Point {
    Point {
        x: f64::from(x),
        y: f64::from(y),
    }
}

/// Now on `CLOCK_MONOTONIC`, the clock the capture pipeline runs on.
fn monotonic_now() -> MonotonicTime {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanos = u64::try_from(now.tv_nsec).unwrap_or(0);
    MonotonicTime::from_nanos(seconds.saturating_mul(1_000_000_000).saturating_add(nanos))
}
