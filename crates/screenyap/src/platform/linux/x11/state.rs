//! The overlay's thread: what the pointer does on the catch window in each mode, and the
//! commands that switch modes.

use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use tokio::sync::{mpsc, oneshot, watch};
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, KeyButMask, StackMode,
    Window,
};
use x11rb::protocol::{ErrorKind, Event};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::Command;
use super::chords::{self, Chords};
use super::desktop;
use super::setup::{OVERHANG, Setup, overhung};
use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::{Point, Rect};
use crate::platform::linux::clock::monotonic_now;
use crate::platform::linux::sketch::{MIN_AREA_SIDE, Sketch};

/// How long after connecting the overlay maps no 32-bit window.
///
/// Connecting starts XWayland when it is not running yet, and XWayland 24.1 crashes when a
/// 32-bit window is mapped within about 0.3 seconds of its start.
const SETTLE_TIME: Duration = Duration::from_secs(1);

/// The screen dims to this premultiplied ARGB color while an area is dragged out.
const DIM: u32 = 0x5000_0000;

/// How long after a painting the next one begins at the earliest.
///
/// The X server does not say when the screen shows a picture, and this is about as often as fast
/// screens do; a mouse reports up to 1000 motions a second, which gather meanwhile.
const PAINT_INTERVAL: Duration = Duration::from_millis(8);

const PRIMARY_BUTTON: u8 = 1;

const SECONDARY_BUTTON: u8 = 3;

/// What the pointer does on the catch window.
pub(super) enum Mode {
    /// No recording and no area being chosen.
    Hidden,
    /// A recording, with the ink window shown.
    Drawing {
        /// Whether presses may draw; not while the take is hidden or stopping.
        armed: bool,
        /// The tool whose keys are down, as far as screenyap has heard of them.
        tool: Option<Tool>,
        /// The modifiers the X server gave the press in progress to the overlay for.
        ///
        /// The modifiers in the drag's own events then say when its chord is released, since what
        /// screenyap hears of the keys can be older than the press.
        chord: Option<u16>,
        sketch: Sketch,
    },
    /// An area is being dragged out on the dimmed screen.
    Selecting {
        area: oneshot::Sender<Option<Rect>>,
        from: Option<Point>,
        to: Point,
    },
}

pub(super) struct State {
    pub(super) connection: Arc<RustConnection>,
    pub(super) setup: Setup,
    commands: std_mpsc::Receiver<Command>,
    drawings: mpsc::UnboundedSender<FinishedDrawing>,
    /// Counts the times the screen stopped being recordable as it was: its monitors changed, or
    /// the compositing manager went away.
    screen: watch::Sender<u64>,
    ready_at: Instant,
    chords: Chords,
    pub(super) mode: Mode,
    /// Where the pointer went since the last repaint.
    ///
    /// A mouse reports up to a thousand motions a second, more than can each be painted: handled
    /// one by one they pile up behind the painting, and the ink falls further behind for as long
    /// as the mouse moves.
    moved: Vec<Point>,
    pub(super) clipboard: Option<Vec<u8>>,
}

impl State {
    pub(super) fn new(
        connection: Arc<RustConnection>,
        setup: Setup,
        chords: Chords,
        commands: std_mpsc::Receiver<Command>,
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
        screen: watch::Sender<u64>,
    ) -> Self {
        Self {
            connection,
            setup,
            commands,
            drawings,
            screen,
            ready_at: Instant::now() + SETTLE_TIME,
            chords,
            mode: Mode::Hidden,
            moved: Vec::new(),
            clipboard: None,
        }
    }

    /// Handles events and commands until the X connection fails, and paints at most once every
    /// [`PAINT_INTERVAL`].
    pub(super) fn run(mut self) -> eyre::Result<std::convert::Infallible> {
        let mut next_painting = Instant::now();
        loop {
            // Sending can read events as well, so it comes before looking for them.
            self.connection.flush()?;
            if let Some(event) = self.connection.poll_for_event()? {
                self.handle(event)?;
                continue;
            }
            let now = Instant::now();
            if !self.has_yet_to_paint() {
                let event = self.connection.wait_for_event()?;
                self.handle(event)?;
            } else if now < next_painting {
                self.wait_for_events(next_painting - now)?;
            } else {
                self.follow_pointer()?;
                self.repaint()?;
                next_painting = now + PAINT_INTERVAL;
            }
        }
    }

    /// Whether a drag went on or something else changed since the last painting.
    fn has_yet_to_paint(&self) -> bool {
        !self.moved.is_empty()
            || matches!(&self.mode, Mode::Drawing { sketch, .. } if sketch.is_damaged())
    }

    /// Waits until the X server has sent something, for `at_most` that long.
    ///
    /// Another thread's sending can read that something first, which this does not notice, so it is
    /// only for short waits.
    fn wait_for_events(&self, at_most: Duration) -> eyre::Result<()> {
        let at_most = Timespec::try_from(at_most)?;
        let mut stream = [PollFd::new(self.connection.stream(), PollFlags::IN)];
        match poll(&mut stream, Some(&at_most)) {
            Ok(_) | Err(Errno::INTR) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn handle(&mut self, event: Event) -> eyre::Result<()> {
        // Anything else happens where the pointer has got to.
        if !matches!(event, Event::MotionNotify(_)) {
            self.follow_pointer()?;
        }
        let windows = self.setup.windows;
        match event {
            Event::ClientMessage(message) if message.type_ == self.setup.atoms.wake => {
                // Each command has its own message, so it takes its place among the pointer's
                // events.
                if let Ok(command) = self.commands.try_recv() {
                    self.command(command)?;
                }
            }
            Event::ButtonPress(press) if press.event == self.setup.root => {
                if let Some(tool) = self.chords.tool(press.state)
                    && matches!(self.mode, Mode::Drawing { armed: true, .. })
                {
                    let point = root_point(press.root_x, press.root_y);
                    let grabbed = Some((chords::held(press.state), tool));
                    self.press(press.detail, grabbed, point)?;
                }
            }
            Event::ButtonPress(press) if press.event == windows.catch => {
                self.press(press.detail, None, root_point(press.root_x, press.root_y))?;
            }
            Event::MotionNotify(motion)
                if [windows.catch, self.setup.root].contains(&motion.event) =>
            {
                self.follow_chord(motion.state)?;
                self.moved.push(root_point(motion.root_x, motion.root_y));
            }
            Event::ButtonRelease(release)
                if [windows.catch, self.setup.root].contains(&release.event) =>
            {
                self.follow_chord(release.state)?;
                self.release(release.detail, root_point(release.root_x, release.root_y))?;
            }
            Event::Expose(expose) if expose.window == windows.ink => {
                let exposed = Rect {
                    x: f64::from(expose.x) - f64::from(OVERHANG),
                    y: f64::from(expose.y) - f64::from(OVERHANG),
                    width: f64::from(expose.width),
                    height: f64::from(expose.height),
                };
                // The X server has already cleared it to the window's transparent background, so
                // only what is drawn there is sent: the whole of a large screen is 85 MB, and a
                // tool chord pressed meanwhile waits behind it and loses its first stroke.
                if let Mode::Drawing { sketch, .. } = &mut self.mode {
                    sketch.repaint(exposed);
                }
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
            Event::Error(err) if err.error_kind == ErrorKind::Access => tracing::warn!(
                "another program takes the clicks made with a tool's keys, so they do not draw"
            ),
            Event::Error(err) => tracing::debug!(?err, "X request failed"),
            _ => {}
        }
        Ok(())
    }

    #[tracing::instrument(level = "debug", skip_all, name = "x11_command")]
    fn command(&mut self, command: Command) -> eyre::Result<()> {
        let windows = self.setup.windows;
        match command {
            Command::Begin(sketch) => self.begin(sketch)?,
            Command::End => {
                self.disarm()?;
                self.mode = Mode::Hidden;
                self.connection.unmap_window(windows.ink)?;
            }
            Command::SetArmed { armed, finished } => {
                let drawing = if armed {
                    self.arm()?;
                    None
                } else {
                    self.disarm()?
                };
                self.connection.sync()?;
                if finished.send(drawing).is_err() {
                    tracing::debug!("nobody waited for the overlay to be armed or disarmed");
                }
            }
            Command::Tick => {
                if let Mode::Drawing { sketch, .. } = &mut self.mode {
                    sketch.tick();
                }
            }
            Command::SetHidden { hidden, done } => {
                self.set_hidden(hidden)?;
                if done.send(()).is_err() {
                    tracing::debug!("nobody waited for the overlay to hide or show");
                }
            }
            Command::HidePill => {
                if let Mode::Drawing { sketch, .. } = &mut self.mode {
                    sketch.hide_pill();
                }
            }
            Command::SetTool { tool, finished } => {
                let drawing = self.set_tool(tool)?;
                if finished.send(drawing).is_err() {
                    tracing::debug!("nobody waited for the tool change");
                }
            }
            Command::GrowTool { tool } => self.grow_tool(tool),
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
            Command::CancelSelection => {
                if matches!(self.mode, Mode::Selecting { .. }) {
                    self.finish_selection(None)?;
                }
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

    /// Shows the ink window for a take, which starts with `sketch`.
    fn begin(&mut self, sketch: Sketch) -> eyre::Result<()> {
        let windows = self.setup.windows;
        if !self.blended()? {
            // The capture of this take ends on the change, and the take with it.
            tracing::warn!("no compositing manager runs; the overlay stays hidden");
            self.screen_changed();
            return Ok(());
        }
        self.settle();
        self.mode = Mode::Drawing {
            armed: false,
            tool: None,
            chord: None,
            sketch,
        };
        self.connection.map_window(windows.ink)?;
        self.raise(windows.ink)?;
        Ok(())
    }

    /// Goes on with `tool` in place of the active one, and with it a drag the window caught; one
    /// the X server gave the overlay follows its own events.
    fn grow_tool(&mut self, tool: Tool) {
        let Mode::Drawing {
            tool: active,
            chord,
            sketch,
            ..
        } = &mut self.mode
        else {
            return;
        };
        *active = Some(tool);
        if chord.is_none() {
            sketch.grow(tool);
        }
    }

    /// Has a drag the X server gave the overlay follow the modifiers in its events: added ones
    /// that make another tool's chord make it that tool's, and any other change ends it.
    fn follow_chord(&mut self, state: KeyButMask) -> eyre::Result<()> {
        let Mode::Drawing {
            chord: Some(chord), ..
        } = self.mode
        else {
            return Ok(());
        };
        let held = chords::held(state);
        if held == chord {
            return Ok(());
        }
        // The change came after the motions before it.
        self.follow_pointer()?;
        match (self.chords.tool(state), &mut self.mode) {
            (
                Some(tool),
                Mode::Drawing {
                    chord: grown,
                    sketch,
                    ..
                },
            ) if held & chord == chord => {
                *grown = Some(held);
                sketch.grow(tool);
            }
            _ => self.end_drag(),
        }
        Ok(())
    }

    /// Lets presses made with a tool's chord draw.
    fn arm(&mut self) -> eyre::Result<()> {
        if let Mode::Drawing { armed, .. } = &mut self.mode {
            *armed = true;
            self.chords
                .claim(&self.connection, self.setup.root, self.setup.crosshair)?;
        }
        Ok(())
    }

    /// Gives the pointer back to the apps, whatever it was doing, and returns the drawing this
    /// finished.
    fn disarm(&mut self) -> eyre::Result<Option<FinishedDrawing>> {
        let finished = self.finish_drag();
        if let Mode::Drawing { armed, tool, .. } = &mut self.mode {
            *armed = false;
            *tool = None;
        }
        self.chords.release(&self.connection, self.setup.root)?;
        // A press the X server already gave the overlay holds the pointer until its release.
        self.connection.ungrab_pointer(CURRENT_TIME)?;
        self.connection.unmap_window(self.setup.windows.catch)?;
        Ok(finished)
    }

    fn set_tool(&mut self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        let catch = self.setup.windows.catch;
        let finished = match &self.mode {
            // The drag's own events say when its chord is released.
            Mode::Drawing { chord: Some(_), .. } => None,
            _ => self.finish_drag(),
        };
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

    fn press(
        &mut self,
        button: u8,
        grabbed: Option<(u16, Tool)>,
        point: Point,
    ) -> eyre::Result<()> {
        match &mut self.mode {
            Mode::Drawing {
                tool,
                chord,
                sketch,
                ..
            } => {
                let (held, tool) = match grabbed {
                    Some((held, tool)) => (Some(held), Some(tool)),
                    None => (None, *tool),
                };
                let Some(tool) = tool else { return Ok(()) };
                if button == PRIMARY_BUTTON {
                    *chord = held;
                    sketch.press(tool, point, monotonic_now());
                } else if button == SECONDARY_BUTTON {
                    *chord = None;
                    sketch.clear();
                    // The window's transparent background replaces everything, without a repaint.
                    self.connection
                        .clear_area(false, self.setup.windows.ink, 0, 0, 0, 0)?;
                }
            }
            Mode::Selecting { from, to, .. } if button == PRIMARY_BUTTON => {
                *from = Some(point);
                *to = point;
            }
            Mode::Selecting { .. } if button == SECONDARY_BUTTON => {
                self.finish_selection(None)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Takes a drag along where the pointer went.
    fn follow_pointer(&mut self) -> eyre::Result<()> {
        let moved = std::mem::take(&mut self.moved);
        let Some(&end) = moved.last() else {
            return Ok(());
        };
        match &mut self.mode {
            Mode::Drawing { sketch, .. } => sketch.follow(&moved),
            Mode::Selecting {
                from: Some(_), to, ..
            } => {
                let previous = std::mem::replace(to, end);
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
            Mode::Drawing { .. } => self.end_drag(),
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

    /// Finishes the drag in progress and sends its drawing to the daemon.
    fn end_drag(&mut self) {
        if let Some(drawing) = self.finish_drag()
            && self.drawings.send(drawing).is_err()
        {
            tracing::debug!("a drawing finished after the daemon stopped");
        }
    }

    /// Ends the drag in progress and returns the drawing it made, if one was meant.
    fn finish_drag(&mut self) -> Option<FinishedDrawing> {
        let Mode::Drawing { chord, sketch, .. } = &mut self.mode else {
            return None;
        };
        *chord = None;
        sketch.finish(monotonic_now())
    }

    fn finish_selection(&mut self, area: Option<Rect>) -> eyre::Result<()> {
        let catch = self.setup.windows.catch;
        self.connection.unmap_window(catch)?;
        self.connection.change_window_attributes(
            catch,
            &ChangeWindowAttributesAux::new().background_pixel(0),
        )?;
        // Whoever waits for the area finds the screen as it was before.
        self.connection.sync()?;
        if let Mode::Selecting { area: reply, .. } = std::mem::replace(&mut self.mode, Mode::Hidden)
            && reply.send(area).is_err()
        {
            tracing::debug!("nobody waited for the area");
        }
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
                self.end_drag();
                self.disarm()?;
                self.mode = Mode::Hidden;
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
        let Mode::Drawing { sketch, .. } = &mut self.mode else {
            return Ok(());
        };
        // The pill's clock stands still while hidden, as the cut video does.
        sketch.set_paused(hidden);
        let ink = self.setup.windows.ink;
        if hidden {
            self.connection.unmap_window(ink)?;
        } else {
            // Painted at once rather than at its expose, so the ink is back when this returns.
            sketch.repaint(self.setup.screen());
            self.connection.map_window(ink)?;
            self.raise(ink)?;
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

fn root_point(x: i16, y: i16) -> Point {
    Point {
        x: f64::from(x),
        y: f64::from(y),
    }
}
