//! The drawing overlay: two override-redirect windows on the X server, which is XWayland under
//! a Wayland compositor.
//!
//! The ink window shows the drawings for a whole recording and never takes input, because its
//! input region is empty.
//! The catch window is transparent and mapped only while a tool is active: a newly mapped
//! window under the pointer gets the next press at once, even without pointer motion, and
//! unmapping it returns the pointer to the app below just as fast.
//! Keyboard focus never moves, so every key still reaches the focused app.
//!
//! One thread owns the X connection's events and all overlay state.
//! The async API sends it commands and wakes it with a client message to its control window,
//! which also owns the clipboard selection.

mod clipboard;
mod desktop;
mod ink;
mod paint;
mod pill;
mod setup;
mod state;

use std::sync::Arc;
use std::sync::mpsc as std_mpsc;

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::{mpsc, oneshot, watch};
use x11rb::connection::Connection as _;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{Atom, ClientMessageEvent, ConnectionExt as _, EventMask, Window};
use x11rb::rust_connection::RustConnection;

use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::{Point, Rect};
use crate::platform::{Click, WindowInfo};
use pill::Pill;
use setup::Setup;
use state::State;

/// The drawing overlay; its thread runs until the X connection ends.
pub struct Overlay {
    /// Used only to wake the thread, which owns everything else on the connection.
    connection: Arc<RustConnection>,
    control: Window,
    wake: Atom,
    commands: std_mpsc::Sender<Command>,
    /// Why the thread stopped, once it has.
    stopped: watch::Receiver<Option<String>>,
    /// Counts the times the screen stopped being recordable as it was.
    screen: watch::Receiver<u64>,
}

impl std::fmt::Debug for Overlay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Overlay")
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

/// What the overlay thread is asked to do.
enum Command {
    /// Shows the ink window for a recording, with `scale` overlay pixels per logical pixel, and
    /// `pill` if the recorded area holds one.
    Begin { scale: f64, pill: Option<Pill> },
    /// Updates the time on the recording pill.
    Tick,
    /// Removes the recording pill and leaves the drawings.
    HidePill,
    /// Hides the ink window, drawings and pill included, without forgetting them, or shows it;
    /// `done` is answered once the X server has it, painted when shown.
    SetHidden {
        hidden: bool,
        done: oneshot::Sender<()>,
    },
    /// Hides the ink window and forgets every drawing.
    End,
    /// Activates `tool`, or returns the pointer to the apps with `None`.
    SetTool {
        tool: Option<Tool>,
        /// The drawing a tool change finished, which no pointer event reports.
        finished: oneshot::Sender<Option<FinishedDrawing>>,
    },
    /// Lets the user drag out an area of the screen.
    SelectArea { area: oneshot::Sender<Option<Rect>> },
    /// Takes the clipboard and offers `text` on it, and says whether it owns the clipboard now.
    Copy {
        text: String,
        owned: oneshot::Sender<bool>,
    },
    /// Runs a query on the thread that owns the connection.
    Query(Query),
}

/// A question about the desktop that the overlay's thread answers, as it owns the connection.
type Query = Box<dyn FnOnce(&RustConnection, &Setup) + Send>;

impl Overlay {
    /// Connects to the X server named by `DISPLAY` and starts the overlay's thread.
    ///
    /// # Errors
    ///
    /// Returns an error when there is no X server or it has no 32-bit visual for transparent
    /// windows.
    /// `needs_compositing_manager` is true for an X11 session, whose X server blends the
    /// overlay's transparent windows only through one, and false under XWayland, where the
    /// Wayland compositor blends them.
    pub fn connect(
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
        clicks: mpsc::UnboundedSender<Click>,
        needs_compositing_manager: bool,
    ) -> eyre::Result<Self> {
        let (connection, screen) = x11rb::connect(None).wrap_err(
            "screenyap draws through X11, which Wayland desktops provide as XWayland, and could not \
             connect to it; is DISPLAY set?",
        )?;
        let connection = Arc::new(connection);
        let setup = Setup::create(&connection, screen, needs_compositing_manager)?;
        let (commands, receiver) = std_mpsc::channel();
        let (stopped_sender, stopped) = watch::channel(None);
        let (screen_sender, screen) = watch::channel(0);
        let overlay = Self {
            connection: Arc::clone(&connection),
            control: setup.windows.control,
            wake: setup.atoms.wake,
            commands,
            stopped,
            screen,
        };
        let state = State::new(connection, setup, receiver, drawings, clicks, screen_sender);
        std::thread::Builder::new()
            .name("overlay".to_owned())
            .spawn(move || {
                let Err(err) = state.run();
                tracing::error!(?err, "the drawing overlay stopped");
                stopped_sender.send_replace(Some(format!("{err:#}")));
            })
            .wrap_err("failed to start the drawing overlay")?;
        Ok(overlay)
    }

    /// Resolves when the overlay can no longer draw, with the reason; its X connection, and
    /// every window on it, are gone by then.
    pub async fn stopped(&self) -> String {
        let mut stopped = self.stopped.clone();
        match stopped.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => "its thread ended unexpectedly".to_owned(),
        }
    }

    /// Shows the overlay for a recording of `recorded`, in the overlay's pixels, with `scale`
    /// overlay pixels per logical pixel, and the recording pill at the bottom of that area; says
    /// whether it shows the pill, which an area too small to hold it goes without.
    pub fn begin(&self, scale: f64, recorded: Rect) -> eyre::Result<bool> {
        let pill = Pill::new(recorded, scale);
        let shown = pill.is_some();
        self.send(Command::Begin { scale, pill })?;
        Ok(shown)
    }

    /// Updates the time on the recording pill, repainting it when the shown second changed.
    pub fn tick(&self) -> eyre::Result<()> {
        self.send(Command::Tick)
    }

    /// Removes the recording pill once the recording stops, and leaves the drawings.
    pub fn hide_pill(&self) -> eyre::Result<()> {
        self.send(Command::HidePill)
    }

    /// Hides the drawings and the pill without forgetting them, or shows them again.
    pub async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        let (done, reply) = oneshot::channel();
        self.send(Command::SetHidden { hidden, done })?;
        reply.await.wrap_err("the drawing overlay stopped")
    }

    /// Removes the overlay and every drawing on it.
    pub fn end(&self) -> eyre::Result<()> {
        self.send(Command::End)
    }

    /// Hands the pointer to the overlay with `tool`, or back to the apps with `None`, and
    /// returns the drawing this finished, if one was in progress.
    pub async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        let (finished, reply) = oneshot::channel();
        self.send(Command::SetTool { tool, finished })?;
        reply.await.wrap_err("the drawing overlay stopped")
    }

    /// Lets the user drag out an area of the screen; `None` when they cancel.
    pub async fn select_area(&self) -> eyre::Result<Option<Rect>> {
        let (area, reply) = oneshot::channel();
        self.send(Command::SelectArea { area })?;
        reply.await.wrap_err("the drawing overlay stopped")
    }

    /// Puts `text` on the clipboard, which XWayland shares with Wayland apps.
    ///
    /// # Errors
    ///
    /// Returns an error when another client took the clipboard at the same moment.
    pub async fn copy(&self, text: &str) -> eyre::Result<()> {
        let (owned, reply) = oneshot::channel();
        self.send(Command::Copy {
            text: text.to_owned(),
            owned,
        })?;
        eyre::ensure!(
            reply.await.wrap_err("the drawing overlay stopped")?,
            "another client owns the clipboard"
        );
        Ok(())
    }

    /// Changes each time the screen stops being recordable as it was: its monitors changed, or
    /// the compositing manager went away and the overlay hid.
    pub fn screen_changes(&self) -> watch::Receiver<u64> {
        let mut changes = self.screen.clone();
        changes.mark_unchanged();
        changes
    }

    /// The monitors' areas in overlay coordinates.
    pub async fn monitors(&self) -> eyre::Result<Vec<Rect>> {
        self.query(desktop::monitors)
            .await
            .wrap_err("failed to list the monitors")
    }

    /// Where the pointer is, in overlay coordinates.
    pub async fn pointer(&self) -> eyre::Result<Point> {
        self.query(desktop::pointer)
            .await
            .wrap_err("failed to find the pointer")
    }

    /// Whether a compositing manager runs, which the overlay needs on an X11 session.
    pub async fn composited(&self) -> eyre::Result<bool> {
        self.query(desktop::composited)
            .await
            .wrap_err("failed to look for a compositing manager")
    }

    /// The window the window manager says has focus, or `None` when it names none.
    ///
    /// Only an X11 session's window manager knows; under XWayland it knows X11 windows only.
    pub async fn focused_window(&self) -> eyre::Result<Option<WindowInfo>> {
        self.query(desktop::focused_window)
            .await
            .wrap_err("failed to find the focused window")
    }

    /// Runs `ask` on the overlay's thread and returns its answer.
    async fn query<T: Send + 'static>(
        &self,
        ask: fn(&RustConnection, &Setup) -> Result<T, ReplyError>,
    ) -> eyre::Result<T> {
        let (answer, reply) = oneshot::channel();
        self.send(Command::Query(Box::new(move |connection, setup| {
            if answer.send(ask(connection, setup)).is_err() {
                tracing::debug!("nobody waited for the answer");
            }
        })))?;
        Ok(reply.await.wrap_err("the drawing overlay stopped")??)
    }

    fn send(&self, command: Command) -> eyre::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| eyre::eyre!("the drawing overlay stopped"))?;
        let wake = ClientMessageEvent::new(32, self.control, self.wake, [0_u32; 5]);
        // An empty event mask delivers the message to the window's creator, the overlay thread.
        self.connection
            .send_event(false, self.control, EventMask::NO_EVENT, wake)?;
        self.connection.flush()?;
        Ok(())
    }
}
