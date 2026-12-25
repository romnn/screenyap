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
mod clicks;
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
pub use clicks::{Clicks, record_clicks};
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
    /// Lets tool chords draw, or gives the pointer back to the apps and answers with the drawing
    /// this finished; answered once the X server has it.
    SetArmed {
        armed: bool,
        finished: oneshot::Sender<Option<FinishedDrawing>>,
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
    /// Goes on with `tool` in place of the active one, also in a drag in progress.
    GrowTool { tool: Tool },
    /// Lets the user drag out an area of the screen.
    SelectArea { area: oneshot::Sender<Option<Rect>> },
    /// Ends the selection of an area, if one is going on.
    CancelSelection,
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
    pub fn begin(&self, scale: f64, recorded: Rect) -> eyre::Result<bool> {
        let pill = Pill::new(recorded, scale);
        let shown = pill.is_some();
        self.send(Command::Begin { scale, pill })?;
        Ok(shown)
    }

    /// Lets tool chords draw on the shown overlay, or gives the pointer back to the apps and
    /// returns the drawing this finished, if one was in progress.
    pub async fn set_armed(&self, armed: bool) -> eyre::Result<Option<FinishedDrawing>> {
        let (finished, reply) = oneshot::channel();
        self.send(Command::SetArmed { armed, finished })?;
        reply.await.wrap_err("the drawing overlay stopped")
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

    /// Goes on with `tool` in place of the active one, also in a drag in progress.
    pub fn grow_tool(&self, tool: Tool) -> eyre::Result<()> {
        self.send(Command::GrowTool { tool })
    }

    /// Lets the user drag out an area of the screen; `None` when they cancel.
    pub async fn select_area(&self) -> eyre::Result<Option<Rect>> {
        let (area, reply) = oneshot::channel();
        self.send(Command::SelectArea { area })?;
        reply.await.wrap_err("the drawing overlay stopped")
    }

    /// Ends a selection [`Overlay::select_area`] waits for, as when the user cancels it.
    pub fn cancel_selection(&self) -> eyre::Result<()> {
        self.send(Command::CancelSelection)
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

    use x11rb::protocol::Event;
    use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
    use x11rb::protocol::xproto::{Allow, ButtonIndex, CreateWindowAux, ModMask, WindowClass};
    use x11rb::protocol::xproto::{
        BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, GrabMode, GrabStatus, ImageFormat,
        KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
    };
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::wrapper::ConnectionExt as _;

    use super::*;
    use crate::drawing::Shape;
    use crate::keys::BindingsSpec;

    /// Keys on every keyboard map an X server starts with.
    const LEFT_CTRL: u8 = 37;
    const LEFT_SHIFT: u8 = 50;
    const LEFT_ALT: u8 = 64;
    const LEFT_SUPER: u8 = 133;

    /// The user's mouse and keyboard, which the X server sees at once.
    struct User {
        connection: RustConnection,
        root: Window,
    }

    impl User {
        fn new() -> eyre::Result<Self> {
            let (connection, number) = x11rb::connect(None)?;
            let screen = &connection.setup().roots[number];
            let root = screen.root;
            Ok(Self { connection, root })
        }

        fn input(&self, kind: u8, detail: u8, x: i16, y: i16) -> eyre::Result<()> {
            self.connection
                .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)?;
            self.connection.sync()?;
            Ok(())
        }

        fn move_to(&self, (x, y): (i16, i16)) -> eyre::Result<()> {
            self.input(MOTION_NOTIFY_EVENT, 0, x, y)
        }

        fn button(&self, kind: u8) -> eyre::Result<()> {
            self.input(kind, 1, 0, 0)
        }

        fn keys(&self, kind: u8, keys: &[u8]) -> eyre::Result<()> {
            keys.iter().try_for_each(|key| self.input(kind, *key, 0, 0))
        }

        /// Whether the screen comes to show ink at a point, or none, within five seconds.
        async fn sees_ink_at(&self, x: i16, y: i16, wanted: bool) -> eyre::Result<bool> {
            let asked = Instant::now();
            while asked.elapsed() < Duration::from_secs(5) {
                let seen = self
                    .connection
                    .get_image(ImageFormat::Z_PIXMAP, self.root, x, y, 1, 1, u32::MAX)?
                    .reply()?;
                let ink = matches!(
                    seen.data.as_slice(),
                    [_, green, red, ..] if *red > 128 && *green < 128
                );
                if ink == wanted {
                    return Ok(true);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(false)
        }

        /// Whether another program could take the pointer now.
        fn pointer_is_free(&self) -> eyre::Result<bool> {
            let grab = self
                .connection
                .grab_pointer(
                    false,
                    self.root,
                    EventMask::NO_EVENT,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    x11rb::CURRENT_TIME,
                )?
                .reply()?;
            self.connection.ungrab_pointer(x11rb::CURRENT_TIME)?;
            self.connection.sync()?;
            Ok(grab.status == GrabStatus::SUCCESS)
        }
    }

    /// The keys of `tool`'s chord in [`armed`]'s configuration.
    fn chord(tool: Tool) -> &'static [u8] {
        match tool {
            Tool::Rectangle => &[LEFT_CTRL, LEFT_SHIFT],
            Tool::Eraser => &[LEFT_CTRL, LEFT_ALT],
            Tool::Pen => &[LEFT_CTRL],
        }
    }

    /// An overlay shown for a take of the whole screen that tool chords draw on.
    async fn armed(drawings: mpsc::UnboundedSender<FinishedDrawing>) -> eyre::Result<Overlay> {
        armed_with("Ctrl", "Ctrl+Shift", drawings).await
    }

    /// As [`armed`], with these chords for the pen and the rectangle.
    async fn armed_with(
        pen: &str,
        rectangle: &str,
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
    ) -> eyre::Result<Overlay> {
        let bindings = Bindings::parse(&BindingsSpec {
            record_screen: "Alt Alt",
            record_window: "Ctrl+Super+W",
            hide: "Ctrl+Super+H",
            pen,
            rectangle,
            eraser: "Ctrl+Alt",
        })?;
        let overlay = Overlay::connect(drawings, Some(&bindings))?;
        overlay.begin(2.0, overlay.monitors().await?[0])?;
        assert!(overlay.set_armed(true).await?.is_none());
        Ok(overlay)
    }

    /// An app with one window, 200 pixels wide and high, that is told of its presses.
    fn app(x: i16, y: i16, by_xinput: bool) -> eyre::Result<RustConnection> {
        let (connection, number) = x11rb::connect(None)?;
        let root = connection.setup().roots[number].root;
        let window = connection.generate_id()?;
        let attributes = CreateWindowAux::new()
            .override_redirect(1)
            .event_mask(if by_xinput {
                EventMask::NO_EVENT
            } else {
                EventMask::BUTTON_PRESS
            });
        connection.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            x,
            y,
            200,
            200,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &attributes,
        )?;
        if by_xinput {
            connection.xinput_xi_query_version(2, 2)?.reply()?;
            connection.xinput_xi_select_events(
                window,
                &[xinput::EventMask {
                    deviceid: xinput::Device::ALL_MASTER.into(),
                    mask: vec![XIEventMask::BUTTON_PRESS],
                }],
            )?;
        }
        connection.map_window(window)?;
        connection.sync()?;
        Ok(connection)
    }

    /// A window manager that takes every drag with Super, as to move the window under it, and
    /// holds a press of the middle button until it lets the app have it.
    fn window_manager() -> eyre::Result<RustConnection> {
        let (connection, number) = x11rb::connect(None)?;
        let root = connection.setup().roots[number].root;
        for (button, modifiers, pointer) in [
            (ButtonIndex::M1, ModMask::M4, GrabMode::ASYNC),
            (ButtonIndex::M2, ModMask::default(), GrabMode::SYNC),
        ] {
            connection
                .grab_button(
                    false,
                    root,
                    EventMask::BUTTON_PRESS,
                    pointer,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    button,
                    modifiers,
                )?
                .check()?;
        }
        Ok(connection)
    }

    /// The presses `app` was told of, with the button and the place of each in its window.
    fn presses(app: &RustConnection) -> eyre::Result<Vec<(u32, i16, i16)>> {
        app.sync()?;
        let mut presses = Vec::new();
        while let Some(event) = app.poll_for_event()? {
            match event {
                Event::ButtonPress(press) => {
                    presses.push((press.detail.into(), press.event_x, press.event_y));
                }
                Event::XinputButtonPress(press) => presses.push((
                    press.detail,
                    rounded(f64::from(press.event_x) / 65536.0),
                    rounded(f64::from(press.event_y) / 65536.0),
                )),
                _ => {}
            }
        }
        Ok(presses)
    }

    /// A press that reaches an app is a click where it was made, whichever way the app is told of
    /// it and also after the window manager had it first; one that draws, one only the window
    /// manager gets, one on the empty desktop and a wheel's step are none.
    #[tokio::test]
    async fn only_presses_that_reach_an_app_are_clicks() -> eyre::Result<()> {
        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = armed(sender).await?;
        let window_manager = window_manager()?;
        let core = app(100, 100, false)?;
        let modern = app(500, 100, true)?;
        let (sender, mut clicks) = mpsc::unbounded_channel();
        // One process holds all of these connections, so this names those that are not apps.
        let not_apps = [&*overlay.connection, &window_manager]
            .map(|connection| connection.setup().resource_id_base)
            .to_vec();
        let recorded = clicks::record_except(move |_, _| Ok(not_apps), sender)?;

        let user = User::new()?;
        let press = |button, at| {
            user.move_to(at)?;
            user.input(BUTTON_PRESS_EVENT, button, 0, 0)?;
            user.input(BUTTON_RELEASE_EVENT, button, 0, 0)
        };
        // The recording begins on a thread of its own, so the first clicks may come too early.
        let begun = Instant::now();
        while clicks.is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(5), "no click came");
            press(1, (101, 101))?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        presses(&core)?;

        let asked = state::monotonic_now();
        press(1, (110, 120))?;
        press(3, (530, 140))?;
        press(4, (111, 121))?;
        press(1, (1200, 900))?;
        for held in [LEFT_CTRL, LEFT_SUPER] {
            user.input(KEY_PRESS_EVENT, held, 0, 0)?;
            press(1, (150, 150))?;
            user.input(KEY_RELEASE_EVENT, held, 0, 0)?;
        }
        // The window manager holds this one, as to raise the window, before the app gets it.
        press(2, (150, 160))?;
        window_manager.allow_events(Allow::REPLAY_POINTER, x11rb::CURRENT_TIME)?;
        window_manager.sync()?;
        assert_eq!(presses(&core)?, [(1, 10, 20), (4, 11, 21), (2, 50, 60)]);
        assert_eq!(presses(&modern)?, [(3, 30, 40)]);
        // The press with the pen's chord drew, which is known once the overlay is disarmed.
        assert!(overlay.set_armed(false).await?.is_none());
        assert!(drawings.try_recv().is_ok());

        let mut places = Vec::new();
        while places.len() < 3 {
            let click = tokio::time::timeout(Duration::from_secs(5), clicks.recv())
                .await?
                .ok_or_else(|| eyre::eyre!("the clicks ended"))?;
            let Point { x, y } = click.position.point;
            if (rounded(x), rounded(y)) == (101, 101) {
                continue;
            }
            // The X server reads a clock that ticks once a millisecond, in whole milliseconds.
            assert!(click.at.as_nanos() + 2_000_000 >= asked.as_nanos());
            assert!(click.at <= state::monotonic_now());
            places.push((rounded(x), rounded(y)));
        }
        assert_eq!(places, [(110, 120), (530, 140), (150, 160)]);

        // Nothing is left to come, and the recording ends with its thread.
        drop(recorded);
        let rest = tokio::time::timeout(Duration::from_secs(5), clicks.recv()).await?;
        assert_eq!(rest, None);
        Ok(())
    }

    /// One connection of a process leads to all of them, and to no other program's.
    #[test]
    fn a_connection_leads_to_all_of_its_process() -> eyre::Result<()> {
        let (connection, screen) = x11rb::connect(None)?;
        let (other, _) = x11rb::connect(None)?;
        let [own, other] = [&connection, &other].map(|client| client.setup().resource_id_base);
        // The compositing manager is another program that runs here.
        let selection = connection
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?
            .reply()?
            .atom;
        let window = connection.get_selection_owner(selection)?.reply()?.owner;
        let compositing_manager = window & !connection.setup().resource_id_mask;

        let found = clicks::connections_of_processes(&connection, [own, compositing_manager])?;
        for client in [own, other, compositing_manager] {
            assert!(found.contains(&client), "{client:x} is not in {found:x?}");
        }
        // The X server is a client of itself, in a process of its own.
        assert!(!found.contains(&0), "{found:x?}");
        Ok(())
    }

    /// Every drag becomes the one drawing its chord asks for, from its press to its release,
    /// although screenyap hears of each key only in the middle of the drag, as on a busy machine.
    #[tokio::test]
    async fn drags_draw_what_their_chord_asks_for_however_late_the_keys_are() -> eyre::Result<()> {
        const DRAGS: i16 = 30;
        const LENGTH: i16 = 100;

        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = armed(sender).await?;
        let user = User::new()?;
        let mut expected = Vec::new();
        for drag in 0..DRAGS {
            let (x, y) = (400 + (drag % 10) * 120, 200 + (drag / 10) * 200);
            let (tool, shape) = if drag % 2 == 0 {
                (Tool::Pen, Shape::Pen)
            } else {
                (Tool::Rectangle, Shape::Rectangle)
            };
            expected.push((shape, x, y));
            user.move_to((x, y))?;
            user.keys(KEY_PRESS_EVENT, chord(tool))?;
            user.button(BUTTON_PRESS_EVENT)?;
            for step in 1..=10 {
                user.move_to((x + step * LENGTH / 10, y + step * LENGTH / 10))?;
                tokio::time::sleep(Duration::from_millis(8)).await;
                // Ctrl goes down first, so that is what screenyap hears of first.
                match step {
                    4 => assert!(overlay.set_tool(Some(Tool::Pen)).await?.is_none()),
                    5 => overlay.grow_tool(Tool::Eraser)?,
                    6 => assert!(overlay.set_tool(Some(tool)).await?.is_none()),
                    _ => {}
                }
            }
            user.button(BUTTON_RELEASE_EVENT)?;
            user.keys(KEY_RELEASE_EVENT, chord(tool))?;
            overlay.set_tool(None).await?;
        }
        for (_, x, y) in &expected {
            assert!(user.sees_ink_at(x + LENGTH, y + LENGTH, true).await?);
        }
        // Answered after every event before it, so each drawing has been sent.
        assert!(overlay.set_armed(false).await?.is_none());
        let mut drawn = Vec::new();
        while let Ok(drawing) = drawings.try_recv() {
            let bounds = drawing.bounds;
            // The bounds include half the ink's width on every side.
            let ink = (bounds.width - f64::from(LENGTH)) / 2.0;
            drawn.push((
                drawing.shape,
                rounded(bounds.x + ink),
                rounded(bounds.y + ink),
            ));
            assert!((0.0..20.0).contains(&ink), "{bounds:?} is not a whole drag");
        }
        assert_eq!(drawn, expected);
        Ok(())
    }

    #[expect(clippy::cast_possible_truncation, reason = "a place on the screen")]
    fn rounded(at: f64) -> i16 {
        at.round() as i16
    }

    /// Shift pressed after the drag began makes it the rectangle from its start, moved after it or
    /// not, takes the pen's ink away, and lets the rectangle end where Shift goes before the mouse.
    #[tokio::test]
    async fn a_late_shift_makes_the_drag_a_rectangle() -> eyre::Result<()> {
        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = armed(sender).await?;
        let user = User::new()?;
        for (y, moves_after) in [(200, true), (500, false)] {
            user.move_to((300, y))?;
            user.keys(KEY_PRESS_EVENT, &[LEFT_CTRL])?;
            user.button(BUTTON_PRESS_EVENT)?;
            user.move_to((310, y + 90))?;
            if !moves_after {
                user.move_to((500, y + 100))?;
            }
            assert!(user.sees_ink_at(310, y + 80, true).await?);
            user.keys(KEY_PRESS_EVENT, &[LEFT_SHIFT])?;
            if moves_after {
                user.move_to((400, y + 40))?;
                user.move_to((500, y + 100))?;
                user.keys(KEY_RELEASE_EVENT, &[LEFT_SHIFT])?;
                user.move_to((600, y + 200))?;
            }
            user.button(BUTTON_RELEASE_EVENT)?;
            user.keys(KEY_RELEASE_EVENT, &[LEFT_SHIFT, LEFT_CTRL])?;
            assert!(user.sees_ink_at(310, y + 80, false).await?);
        }
        assert!(overlay.set_armed(false).await?.is_none());
        for y in [200.0, 500.0] {
            let drawing = drawings.try_recv()?;
            assert_eq!(drawing.shape, Shape::Rectangle);
            let (center, ink) = (drawing.bounds.center(), drawing.bounds.width - 200.0);
            assert!((0.0..20.0).contains(&ink), "{:?}", drawing.bounds);
            assert!((center.x - 400.0).abs() < 1.0 && (center.y - (y + 50.0)).abs() < 1.0);
        }
        assert!(drawings.try_recv().is_err());
        Ok(())
    }

    /// With the chords the other way round, a late Shift shows the pen's whole path, also where it
    /// led outside the rectangle.
    #[tokio::test]
    async fn a_late_shift_can_make_the_rectangle_a_stroke() -> eyre::Result<()> {
        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = armed_with("Ctrl+Shift", "Ctrl", sender).await?;
        let user = User::new()?;
        user.move_to((400, 300))?;
        user.keys(KEY_PRESS_EVENT, &[LEFT_CTRL])?;
        user.button(BUTTON_PRESS_EVENT)?;
        user.move_to((200, 300))?;
        user.move_to((600, 500))?;
        // The rectangle is on the screen before Shift changes it.
        assert!(user.sees_ink_at(600, 400, true).await?);
        user.keys(KEY_PRESS_EVENT, &[LEFT_SHIFT])?;
        user.button(BUTTON_RELEASE_EVENT)?;
        user.keys(KEY_RELEASE_EVENT, &[LEFT_SHIFT, LEFT_CTRL])?;
        assert!(user.sees_ink_at(220, 300, true).await?);
        assert!(user.sees_ink_at(600, 400, false).await?);
        assert!(overlay.set_armed(false).await?.is_none());
        assert_eq!(drawings.try_recv()?.shape, Shape::Pen);
        Ok(())
    }

    /// Disarming in the middle of a drag finishes its drawing and leaves the pointer and the next
    /// press to the apps.
    #[tokio::test]
    async fn disarming_gives_the_pointer_back() -> eyre::Result<()> {
        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = armed(sender).await?;
        let user = User::new()?;
        user.move_to((300, 300))?;
        user.keys(KEY_PRESS_EVENT, chord(Tool::Pen))?;
        user.button(BUTTON_PRESS_EVENT)?;
        user.move_to((400, 400))?;
        assert!(!user.pointer_is_free()?);

        let finished = overlay.set_armed(false).await?;
        let free = user.pointer_is_free()?;
        user.button(BUTTON_RELEASE_EVENT)?;
        user.button(BUTTON_PRESS_EVENT)?;
        let free_after_press = user.pointer_is_free()?;
        user.button(BUTTON_RELEASE_EVENT)?;
        user.keys(KEY_RELEASE_EVENT, chord(Tool::Pen))?;
        assert!(finished.is_some_and(|drawing| drawing.shape == Shape::Pen));
        assert!(free && free_after_press);

        assert!(overlay.set_armed(false).await?.is_none());
        assert!(drawings.try_recv().is_err());
        Ok(())
    }

    /// A drawing says whether ink was cleared or erased since the one before it, which an eraser
    /// that touched nothing does not count as.
    #[tokio::test]
    async fn a_drawing_tells_of_ink_removed_before_it() -> eyre::Result<()> {
        let (sender, mut drawings) = mpsc::unbounded_channel();
        let overlay = armed(sender).await?;
        let user = User::new()?;
        let drag = |tool: Tool, y: i16| {
            user.move_to((300, y))?;
            user.keys(KEY_PRESS_EVENT, chord(tool))?;
            user.button(BUTTON_PRESS_EVENT)?;
            user.move_to((500, y))?;
            user.button(BUTTON_RELEASE_EVENT)?;
            user.keys(KEY_RELEASE_EVENT, chord(tool))
        };
        drag(Tool::Pen, 200)?;
        drag(Tool::Pen, 300)?;
        // Along the second stroke.
        drag(Tool::Eraser, 300)?;
        drag(Tool::Pen, 400)?;
        // Where nothing is drawn.
        drag(Tool::Eraser, 700)?;
        drag(Tool::Pen, 500)?;
        // A right-click with a chord held clears everything.
        user.keys(KEY_PRESS_EVENT, chord(Tool::Pen))?;
        user.input(BUTTON_PRESS_EVENT, 3, 0, 0)?;
        user.input(BUTTON_RELEASE_EVENT, 3, 0, 0)?;
        user.keys(KEY_RELEASE_EVENT, chord(Tool::Pen))?;
        drag(Tool::Pen, 600)?;

        assert!(overlay.set_armed(false).await?.is_none());
        let told: Vec<bool> = std::iter::from_fn(|| drawings.try_recv().ok())
            .map(|drawing| drawing.after_removal)
            .collect();
        assert_eq!(told, [false, false, true, false, true]);
        Ok(())
    }

    /// An area selection that is taken back in the middle of its drag answers with no area and
    /// leaves the pointer to the apps.
    #[tokio::test]
    async fn an_area_selection_can_be_taken_back() -> eyre::Result<()> {
        let (sender, _drawings) = mpsc::unbounded_channel();
        let overlay = Overlay::connect(sender, None)?;
        let user = User::new()?;
        user.move_to((300, 300))?;
        let (area, ()) = tokio::try_join!(overlay.select_area(), async {
            // The press reaches the overlay once the dimmed screen shows.
            user.button(BUTTON_PRESS_EVENT)?;
            while user.pointer_is_free()? {
                user.button(BUTTON_RELEASE_EVENT)?;
                tokio::time::sleep(Duration::from_millis(20)).await;
                user.button(BUTTON_PRESS_EVENT)?;
            }
            user.move_to((400, 400))?;
            overlay.cancel_selection()
        })?;
        assert_eq!(area, None);
        assert!(user.pointer_is_free()?);
        user.button(BUTTON_RELEASE_EVENT)?;
        Ok(())
    }
}
