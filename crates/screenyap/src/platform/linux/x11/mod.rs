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
mod paint;
mod setup;
mod state;

use std::sync::Arc;
use std::sync::mpsc as std_mpsc;

use color_eyre::eyre::{self, WrapErr as _};
use tokio::sync::{mpsc, oneshot, watch};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{Atom, ClientMessageEvent, ConnectionExt as _, EventMask, Window};
use x11rb::rust_connection::RustConnection;

use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::Rect;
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
    /// Shows the ink window for a recording, with `scale` overlay pixels per logical pixel.
    Begin { scale: f64 },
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
    /// Lists the monitors' areas.
    Monitors {
        monitors: oneshot::Sender<Vec<Rect>>,
    },
}

impl Overlay {
    /// Connects to the X server named by `DISPLAY` and starts the overlay's thread.
    ///
    /// # Errors
    ///
    /// Returns an error when there is no X server or it has no 32-bit visual for transparent
    /// windows.
    pub fn connect(drawings: mpsc::UnboundedSender<FinishedDrawing>) -> eyre::Result<Self> {
        let (connection, screen) = x11rb::connect(None).wrap_err(
            "screenyap draws through X11, which Wayland desktops provide as XWayland, and could not \
             connect to it; is DISPLAY set?",
        )?;
        let connection = Arc::new(connection);
        let setup = Setup::create(&connection, screen)?;
        let (commands, receiver) = std_mpsc::channel();
        let (stopped_sender, stopped) = watch::channel(None);
        let overlay = Self {
            connection: Arc::clone(&connection),
            control: setup.windows.control,
            wake: setup.atoms.wake,
            commands,
            stopped,
        };
        let state = State::new(connection, setup, receiver, drawings);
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

    /// Shows the overlay for a recording, with `scale` overlay pixels per logical pixel.
    pub fn begin(&self, scale: f64) -> eyre::Result<()> {
        self.send(Command::Begin { scale })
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

    /// The monitors' areas in overlay coordinates.
    pub async fn monitors(&self) -> eyre::Result<Vec<Rect>> {
        let (monitors, reply) = oneshot::channel();
        self.send(Command::Monitors { monitors })?;
        reply
            .await
            .wrap_err("the drawing overlay could not list the monitors")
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
