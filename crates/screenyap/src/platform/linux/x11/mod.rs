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

mod chords;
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
use crate::keys::Bindings;
use crate::platform::WindowInfo;
use chords::Chords;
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
    /// `pill` if the recorded area holds one; `shown` is answered once the X server has it and
    /// gives the overlay the presses made with a chord, or with false without a compositor.
    Begin {
        scale: f64,
        pill: Option<Pill>,
        shown: oneshot::Sender<bool>,
    },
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
    /// `x11_session` holds the configured chords in an X11 session, whose X server hands the
    /// overlay every press made with them and blends its transparent windows only through a
    /// compositing manager; it is `None` under XWayland, where the Wayland compositor does both.
    ///
    /// # Errors
    ///
    /// Returns an error when there is no X server or it has no 32-bit visual for transparent
    /// windows.
    pub fn connect(
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
        x11_session: Option<&Bindings>,
    ) -> eyre::Result<Self> {
        let (connection, screen) = x11rb::connect(None).wrap_err(
            "screenyap draws through X11, which Wayland desktops provide as XWayland, and could not \
             connect to it; is DISPLAY set?",
        )?;
        let connection = Arc::new(connection);
        let setup = Setup::create(&connection, screen, x11_session.is_some())?;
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
        let state = State::new(
            connection,
            setup,
            x11_session.map_or_else(Chords::none, Chords::new),
            receiver,
            drawings,
            screen_sender,
        );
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
    ///
    /// Drawing works once this returns.
    ///
    /// # Errors
    ///
    /// Returns an error when the overlay cannot show.
    pub async fn begin(&self, scale: f64, recorded: Rect) -> eyre::Result<bool> {
        let pill = Pill::new(recorded, scale);
        let has_pill = pill.is_some();
        let (shown, reply) = oneshot::channel();
        self.send(Command::Begin { scale, pill, shown })?;
        let shown = reply.await.wrap_err("the drawing overlay stopped")?;
        eyre::ensure!(
            shown,
            "no compositing manager runs, which the drawings need"
        );
        Ok(has_pill)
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

    /// How many of the overlay's pixels make one logical pixel in an X11 session.
    pub async fn scale(&self) -> eyre::Result<f64> {
        self.query(desktop::scale)
            .await
            .wrap_err("failed to find the desktop's scale")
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

#[cfg(test)]
mod integration_tests {
    use std::time::{Duration, Instant};

    use x11rb::protocol::xproto::{
        BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ImageFormat, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
        MOTION_NOTIFY_EVENT,
    };
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::wrapper::ConnectionExt as _;

    use super::*;
    use crate::keys::BindingsSpec;

    fn bindings() -> eyre::Result<Bindings> {
        Ok(Bindings::parse(&BindingsSpec {
            record_screen: "Alt Alt",
            record_window: "Ctrl+Super+W",
            hide: "Ctrl+Super+H",
            pen: "Ctrl",
            rectangle: "Ctrl+Shift",
            eraser: "Ctrl+Alt",
        })?)
    }

    /// Every stroke becomes a drawing, although its press comes right after the pen's key and
    /// screenyap hears of the key only later, as on a busy machine.
    #[tokio::test]
    async fn quick_strokes_all_become_drawings() -> eyre::Result<()> {
        const STROKES: i16 = 30;
        /// The left Ctrl key, on every keyboard map an X server starts with.
        const LEFT_CTRL: u8 = 37;

        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = Overlay::connect(sender, Some(&bindings()?))?;
        let (pointer, number) = x11rb::connect(None)?;
        let root = pointer.setup().roots[number].root;
        let recorded = overlay.monitors().await?[0];
        overlay.begin(2.0, recorded).await?;
        let send = |kind: u8, button: u8, x: i16, y: i16| -> eyre::Result<()> {
            pointer.xtest_fake_input(kind, button, 0, root, x, y, 0)?;
            pointer.sync()?;
            Ok(())
        };
        // Where each stroke starts, apart from every other.
        let start = |stroke: i16| (400 + (stroke % 10) * 120, 200 + (stroke / 10) * 200);
        let mut waits = Vec::new();
        for stroke in 0..STROKES {
            let (x, y) = start(stroke);
            send(MOTION_NOTIFY_EVENT, 0, x, y)?;
            send(KEY_PRESS_EVENT, LEFT_CTRL, 0, 0)?;
            send(BUTTON_PRESS_EVENT, 1, x, y)?;
            for step in 1..=10 {
                send(MOTION_NOTIFY_EVENT, 0, x + step * 10, y + step * 10)?;
                tokio::time::sleep(Duration::from_millis(8)).await;
                if step == 6 {
                    overlay.set_tool(Some(Tool::Pen)).await?;
                }
            }
            // The ink reaches the end of the stroke.
            let asked = Instant::now();
            let (end_x, end_y) = (x + 98, y + 98);
            while asked.elapsed() < Duration::from_secs(2) {
                let seen = pointer
                    .get_image(ImageFormat::Z_PIXMAP, root, end_x, end_y, 1, 1, u32::MAX)?
                    .reply()?;
                if seen.data.get(2).is_some_and(|red| *red > 128) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            waits.push(asked.elapsed());
            send(BUTTON_RELEASE_EVENT, 1, x + 100, y + 100)?;
            send(KEY_RELEASE_EVENT, LEFT_CTRL, 0, 0)?;
            overlay.set_tool(None).await?;
        }
        waits.sort_unstable();
        let mut missing: Vec<i16> = (0..STROKES).collect();
        while let Ok(Some(drawing)) =
            tokio::time::timeout(Duration::from_secs(2), drawings.recv()).await
        {
            missing.retain(|stroke| {
                let (x, y) = start(*stroke);
                let (left, top) = (drawing.bounds.x, drawing.bounds.y);
                (left - f64::from(x)).abs() > 20.0 || (top - f64::from(y)).abs() > 20.0
            });
        }
        let report = format!(
            "strokes that became no drawing: {missing:?} of {STROKES}; ink shows after {:?}, at \
             worst {:?}",
            waits[waits.len() / 2],
            waits[waits.len() - 1]
        );
        eprintln!("{report}");
        assert!(missing.is_empty(), "{report}");
        Ok(())
    }

    /// Ink keeps up with a mouse that reports a thousand motions a second, for a pen stroke and a
    /// large rectangle: once the mouse stops, the ink is where it stopped.
    #[tokio::test]
    async fn ink_keeps_up_with_a_fast_mouse() -> eyre::Result<()> {
        const MOTIONS: i16 = 1_000;

        let (sender, _drawings) = mpsc::unbounded_channel();
        let overlay = Overlay::connect(sender, Some(&bindings()?))?;
        let (pointer, number) = x11rb::connect(None)?;
        let screen = &pointer.setup().roots[number];
        let root = screen.root;
        let (width, height) = (screen.width_in_pixels, screen.height_in_pixels);
        overlay.begin(2.0, overlay.monitors().await?[0]).await?;
        let send = |kind: u8, button: u8, x: i16, y: i16| -> eyre::Result<()> {
            pointer.xtest_fake_input(kind, button, 0, root, x, y, 0)?;
            pointer.flush()?;
            Ok(())
        };
        let mut behind = Vec::new();
        for tool in [Tool::Pen, Tool::Rectangle] {
            send(MOTION_NOTIFY_EVENT, 0, 50, 50)?;
            overlay.set_tool(Some(tool)).await?;
            tokio::time::sleep(Duration::from_millis(300)).await;
            send(BUTTON_PRESS_EVENT, 1, 50, 50)?;
            let started = Instant::now();
            #[expect(clippy::cast_possible_truncation, reason = "inside the screen")]
            let place = |size: u16, share: f64| (f64::from(size) * share) as i16;
            // Back and forth over most of the screen.
            let at = |step: i16| {
                let share = (f64::from(step) / 90.0).sin().mul_add(0.4, 0.5);
                (place(width, share), place(height, share))
            };
            for step in 1..=MOTIONS {
                let (x, y) = at(step);
                send(MOTION_NOTIFY_EVENT, 0, x, y)?;
                let due = started + Duration::from_millis(u64::from(step.unsigned_abs()));
                tokio::time::sleep_until(due.into()).await;
            }
            // The mouse stops where no ink is yet, at the time its motions were due to end: the X
            // server falling behind on them is lag too.
            let stopped = started + Duration::from_millis(u64::from(MOTIONS.unsigned_abs()));
            let (x, y) = (place(width, 0.9), place(height, 0.2));
            send(MOTION_NOTIFY_EVENT, 0, x, y)?;
            while stopped.elapsed() < Duration::from_secs(20) {
                let seen = pointer
                    .get_image(ImageFormat::Z_PIXMAP, root, x, y, 1, 1, u32::MAX)?
                    .reply()?;
                if seen.data.get(2).is_some_and(|red| *red > 128) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            behind.push((tool, stopped.elapsed()));
            eprintln!(
                "{tool:?}: the ink arrived {:?} after the mouse stopped",
                stopped.elapsed()
            );
            send(BUTTON_RELEASE_EVENT, 1, x, y)?;
            overlay.set_tool(None).await?;
            // A right-click with a tool clears the drawings.
            overlay.set_tool(Some(Tool::Pen)).await?;
            tokio::time::sleep(Duration::from_millis(300)).await;
            send(BUTTON_PRESS_EVENT, 3, x, y)?;
            send(BUTTON_RELEASE_EVENT, 3, x, y)?;
            overlay.set_tool(None).await?;
        }
        assert!(
            behind
                .iter()
                .all(|(_, wait)| *wait < Duration::from_millis(500)),
            "{behind:?}"
        );
        Ok(())
    }
}
