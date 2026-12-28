//! The drawing overlay on Wayland compositors that offer the layer shell, such as KDE Plasma, Sway
//! and Hyprland: surfaces above every window, which take the pointer only while a tool is active.
//!
//! One thread owns the Wayland connection and all overlay state, and the async API sends it what to
//! do.
//! Positions are the compositor's logical coordinates throughout.

mod monitor;
mod state;

use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use smithay_client_toolkit::compositor::{CompositorState, Region};
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop::channel::{self, Event};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::{GlobalList, registry_queue_init};
use smithay_client_toolkit::reexports::client::protocol::wl_shm::Format;
use smithay_client_toolkit::reexports::client::{Connection, EventQueue, QueueHandle};
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::wlr_layer::LayerShell;
use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::slot::SlotPool;
use tokio::sync::{mpsc, oneshot, watch};
use wl_clipboard_rs::copy::{MimeType, Options, Source};

use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::Rect;
use crate::platform::linux::sketch::{Pill, Sketch};
use monitor::Shell;
use state::{Silent, State};

/// The protocols that let a client without a focused window set the clipboard; `wl-clipboard-rs`
/// uses whichever the compositor has.
const CLIPBOARD_PROTOCOLS: [&str; 2] = [
    "ext_data_control_manager_v1",
    "zwlr_data_control_manager_v1",
];

/// How often the overlay changes the screen while a capture starts, which is about how long a
/// recording of a still screen starts later than of a moving one.
const STIR_INTERVAL: Duration = Duration::from_millis(50);

/// How long the compositor gets to say which monitor is in use.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Something for the overlay's thread to do.
type Command = Box<dyn FnOnce(&mut State) -> eyre::Result<()> + Send>;

/// The drawing overlay; its thread runs until the compositor closes the connection.
pub struct Overlay {
    commands: channel::Sender<Command>,
    /// Why the thread stopped, once it has.
    stopped: watch::Receiver<Option<String>>,
}

impl std::fmt::Debug for Overlay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Overlay").finish_non_exhaustive()
    }
}

impl Overlay {
    /// Connects to the compositor named by `WAYLAND_DISPLAY` and starts the overlay's thread, or
    /// returns `None` when the compositor lacks a protocol the overlay needs.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection fails.
    pub fn connect(drawings: mpsc::UnboundedSender<FinishedDrawing>) -> eyre::Result<Option<Self>> {
        let connection =
            Connection::connect_to_env().wrap_err("could not connect to the Wayland compositor")?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        let shell = match bind_shell(&globals, &handle) {
            Ok(shell) => shell,
            Err(err) => {
                tracing::debug!(?err, "the compositor lacks what the overlay draws with");
                return Ok(None);
            }
        };
        let sets_clipboard = globals.contents().with_list(|list| {
            list.iter()
                .any(|global| CLIPBOARD_PROTOCOLS.contains(&global.interface.as_str()))
        });
        if !sets_clipboard {
            tracing::debug!("the compositor lets only the focused window set the clipboard");
            return Ok(None);
        }
        let mut state = State::new(
            connection.clone(),
            RegistryState::new(&globals),
            OutputState::new(&globals, &handle),
            SeatState::new(&globals, &handle),
            shell,
            drawings,
        );
        // The first names the outputs, and the second says where they are.
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;

        let (commands, receiver) = channel::channel();
        let (stopped_sender, stopped) = watch::channel(None);
        std::thread::Builder::new()
            .name("overlay".to_owned())
            .spawn(move || {
                let Err(err) = run(connection, queue, state, receiver);
                tracing::error!(?err, "the drawing overlay stopped");
                stopped_sender.send_replace(Some(format!("{err:#}")));
            })
            .wrap_err("failed to start the drawing overlay")?;
        Ok(Some(Self { commands, stopped }))
    }

    /// Resolves when the overlay can no longer draw, with the reason.
    pub async fn stopped(&self) -> String {
        let mut stopped = self.stopped.clone();
        match stopped.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => "its thread panicked".to_owned(),
        }
    }

    /// Has the screen change, invisibly, until `starting` a stream of it is over.
    ///
    /// A compositor such as Sway sends its first picture before the recorder's side of the stream
    /// runs, which loses it, and the next one only when something changes, which on a still screen
    /// would be the overlay, once the capture has started.
    pub async fn stir_while<T>(&self, starting: impl Future<Output = T>) -> T {
        tokio::pin!(starting);
        let mut clock = tokio::time::interval(STIR_INTERVAL);
        let started = loop {
            tokio::select! {
                started = &mut starting => break started,
                _ = clock.tick() => self.stir(State::stir),
            }
        };
        self.stir(State::end);
        started
    }

    /// Does `change` to the overlay while a capture starts, which goes on without it.
    fn stir(&self, change: fn(&mut State)) {
        let sent = self.send(move |state| {
            change(state);
            Ok(())
        });
        if let Err(err) = sent {
            tracing::debug!(?err, "the overlay does not change the screen");
        }
    }

    /// Shows the overlay for a recording of `recorded`, with the recording pill at the bottom of
    /// that area; says whether it shows the pill, which an area too small to hold it goes without.
    pub fn begin(&self, recorded: Rect) -> eyre::Result<bool> {
        let pill = Pill::new(recorded, 1.0);
        let shown = pill.is_some();
        self.send(move |state| {
            state.begin(Sketch::new(1.0, pill));
            Ok(())
        })?;
        Ok(shown)
    }

    /// Removes the overlay and every drawing on it.
    pub fn end(&self) -> eyre::Result<()> {
        self.send(|state| {
            state.end();
            Ok(())
        })
    }

    /// Updates the time on the recording pill, repainting it when the shown second changed.
    pub fn tick(&self) -> eyre::Result<()> {
        self.send(|state| {
            state.tick();
            Ok(())
        })
    }

    /// Removes the recording pill once the recording stops, and leaves the drawings.
    pub fn hide_pill(&self) -> eyre::Result<()> {
        self.send(|state| {
            state.hide_pill();
            Ok(())
        })
    }

    /// Hides the ink and the pill without forgetting them, or shows them; returns once the
    /// compositor has it.
    pub async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        self.ask(move |state, done| state.set_hidden(hidden, done))
            .await
    }

    /// Hands the pointer to the overlay with `tool`, or back to the apps with `None`, and returns
    /// the drawing this finished, if one was in progress.
    pub async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        self.ask(move |state, finished| {
            if finished.send(state.set_tool(tool)?).is_err() {
                tracing::debug!("nobody waited for the tool change");
            }
            Ok(())
        })
        .await
    }

    /// Goes on with `tool` in place of the one in use, also in a drag in progress.
    pub fn grow_tool(&self, tool: Tool) -> eyre::Result<()> {
        self.send(move |state| {
            state.grow_tool(tool);
            Ok(())
        })
    }

    /// Lets the user drag out an area of the desktop on the dimmed screen; `None` when they cancel
    /// with a right-click.
    pub async fn select_area(&self) -> eyre::Result<Option<Rect>> {
        self.ask(State::select_area).await
    }

    /// Ends the selection of an area, if one is going on.
    pub fn cancel_selection(&self) -> eyre::Result<()> {
        self.send(|state| {
            state.cancel_selection();
            Ok(())
        })
    }

    /// Every monitor's place on the desktop.
    pub async fn monitors(&self) -> eyre::Result<Vec<Rect>> {
        self.ask(|state, monitors| {
            if monitors.send(state.monitors()).is_err() {
                tracing::debug!("nobody waited for the monitors");
            }
            Ok(())
        })
        .await
    }

    /// The place on the desktop of the monitor the user works on, as the compositor sees it; `None`
    /// when there is only one, or the compositor does not say in time.
    pub async fn monitor_in_use(&self) -> eyre::Result<Option<Rect>> {
        let found = self.ask(|state, answer| {
            state.find_monitor_in_use(answer);
            Ok(())
        });
        if let Ok(monitor) = tokio::time::timeout(PROBE_TIMEOUT, found).await {
            return monitor;
        }
        tracing::debug!("the compositor does not say which monitor is in use");
        self.send(|state| {
            state.end_probe();
            Ok(())
        })?;
        Ok(None)
    }

    /// The place on the desktop of the monitor the compositor calls `name`.
    pub async fn monitor_named(&self, name: &str) -> eyre::Result<Option<Rect>> {
        let name = name.to_owned();
        self.ask(move |state, monitor| {
            if monitor.send(state.monitor_named(&name)).is_err() {
                tracing::debug!("nobody waited for the monitor");
            }
            Ok(())
        })
        .await
    }

    fn send(
        &self,
        command: impl FnOnce(&mut State) -> eyre::Result<()> + Send + 'static,
    ) -> eyre::Result<()> {
        self.commands
            .send(Box::new(command))
            .map_err(|_| eyre::eyre!("the drawing overlay stopped"))
    }

    /// Runs `command` on the overlay's thread and waits for what it answers.
    async fn ask<T: Send + 'static>(
        &self,
        command: impl FnOnce(&mut State, oneshot::Sender<T>) -> eyre::Result<()> + Send + 'static,
    ) -> eyre::Result<T> {
        let (answer, reply) = oneshot::channel();
        self.send(move |state| command(state, answer))?;
        reply.await.wrap_err("the drawing overlay stopped")
    }
}

/// Puts `text` on the clipboard, where it stays until another program takes the clipboard or
/// screenyap ends.
pub async fn copy(text: &str) -> eyre::Result<()> {
    let text = Source::Bytes(text.as_bytes().into());
    tokio::task::spawn_blocking(|| Options::new().copy(text, MimeType::Text)).await??;
    Ok(())
}

/// Binds what surfaces are made of.
fn bind_shell(globals: &GlobalList, queue: &QueueHandle<State>) -> eyre::Result<Shell> {
    let layers = LayerShell::bind(globals, queue)?;
    let compositor = CompositorState::bind(globals, queue)?;
    let shm = Shm::bind(globals, queue)?;
    let viewporter = globals.bind(queue, 1..=1, Silent)?;
    let fractional_scale = globals.bind(queue, 1..=1, Silent).ok();
    let no_input = Region::new(&compositor)?;
    let mut pool = SlotPool::new(4, &shm)?;
    let (blank, pixel) = pool.create_buffer(1, 1, 4, Format::Argb8888)?;
    pixel.fill(0);
    Ok(Shell {
        queue: queue.clone(),
        compositor,
        layers,
        viewporter,
        fractional_scale,
        shm,
        no_input,
        blank,
    })
}

/// Handles the compositor's events and the commands until the connection fails.
fn run(
    connection: Connection,
    queue: EventQueue<State>,
    mut state: State,
    commands: channel::Channel<Command>,
) -> eyre::Result<std::convert::Infallible> {
    let mut events = EventLoop::try_new()?;
    WaylandSource::new(connection, queue)
        .insert(events.handle())
        .map_err(|err| eyre::eyre!("{err}"))?;
    events
        .handle()
        .insert_source(commands, |command, (), state: &mut State| {
            if let Event::Msg(command) = command {
                state.commands.push(command);
            }
        })
        .map_err(|err| eyre::eyre!("{err}"))?;
    loop {
        events.dispatch(None, &mut state)?;
        // The compositor's events that were there too come first, so letting go of a chord does not
        // overtake the press or the motion before it.
        for command in std::mem::take(&mut state.commands) {
            state.follow_pointer();
            if let Err(err) = command(&mut state) {
                tracing::warn!(?err, "the overlay could not do what it was asked");
            }
        }
        state.repaint()?;
    }
}

/// These run in a desktop whose compositor has the layer shell, which CI starts Sway for.
#[cfg(test)]
mod integration_tests {
    use color_eyre::eyre::OptionExt as _;
    use smithay_client_toolkit::reexports::client::globals::GlobalListContents;
    use smithay_client_toolkit::reexports::client::protocol::wl_pointer::ButtonState;
    use smithay_client_toolkit::reexports::client::protocol::wl_registry::{self, WlRegistry};
    use smithay_client_toolkit::reexports::client::{Dispatch, delegate_noop};
    use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
    use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

    use super::*;
    use crate::geometry::Point;

    const PRIMARY_BUTTON: u32 = 0x110;

    /// How long the compositor and the overlay get for what a user does not wait for either.
    const MOMENT: Duration = Duration::from_millis(100);

    /// A user's hand on the mouse.
    struct User {
        connection: Connection,
        pointer: ZwlrVirtualPointerV1,
        /// The only monitor, whose size the pointer's positions are out of.
        monitor: Rect,
    }

    /// Receives what the compositor tells the user's client, which is nothing it needs.
    struct Deaf;

    delegate_noop!(Deaf: ZwlrVirtualPointerManagerV1);
    delegate_noop!(Deaf: ZwlrVirtualPointerV1);

    impl Dispatch<WlRegistry, GlobalListContents> for Deaf {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl User {
        fn new(monitor: Rect) -> eyre::Result<Self> {
            let connection = Connection::connect_to_env()?;
            let (globals, queue) = registry_queue_init::<Deaf>(&connection)?;
            let queue = queue.handle();
            let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&queue, 1..=1, ())?;
            let pointer = pointers.create_virtual_pointer(None, &queue, ());
            Ok(Self {
                connection,
                pointer,
                monitor,
            })
        }

        async fn move_to(&self, x: u32, y: u32) -> eyre::Result<()> {
            let Rect { width, height, .. } = self.monitor;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a monitor's size is a small whole number"
            )]
            let (width, height) = (width as u32, height as u32);
            self.pointer.motion_absolute(0, x, y, width, height);
            self.act().await
        }

        async fn button(&self, state: ButtonState) -> eyre::Result<()> {
            self.pointer.button(0, PRIMARY_BUTTON, state);
            self.act().await
        }

        async fn act(&self) -> eyre::Result<()> {
            self.pointer.frame();
            self.connection.flush()?;
            tokio::time::sleep(MOMENT).await;
            Ok(())
        }

        /// Presses where the pointer is, and releases at (`x`, `y`).
        async fn drag_to(&self, x: u32, y: u32) -> eyre::Result<()> {
            self.button(ButtonState::Pressed).await?;
            self.move_to(x, y).await?;
            self.button(ButtonState::Released).await
        }
    }

    async fn connect() -> eyre::Result<(Overlay, mpsc::UnboundedReceiver<FinishedDrawing>, User)> {
        let (drawings, finished) = mpsc::unbounded_channel();
        let overlay =
            Overlay::connect(drawings)?.ok_or_eyre("the compositor has no layer shell")?;
        let monitors = overlay.monitors().await?;
        let user = User::new(*monitors.first().ok_or_eyre("the desktop has no monitor")?)?;
        Ok((overlay, finished, user))
    }

    /// The pointer lies still from before the chord to the press, which compositors do not notice
    /// a new surface for by themselves.
    #[tokio::test]
    async fn a_press_draws_although_the_pointer_rests() -> eyre::Result<()> {
        let (overlay, mut finished, user) = connect().await?;
        overlay.begin(user.monitor)?;
        for round in 0..5 {
            user.move_to(300, 200 + round * 50).await?;
            assert!(overlay.set_tool(Some(Tool::Pen)).await?.is_none());
            tokio::time::sleep(MOMENT).await;
            user.drag_to(500, 200 + round * 50).await?;

            let drawing = tokio::time::timeout(Duration::from_secs(5), finished.recv())
                .await
                .wrap_err_with(|| format!("drag {round} did not draw"))?
                .ok_or_eyre("the overlay stopped")?;
            let middle = Point {
                x: 400.0,
                y: f64::from(200 + round * 50),
            };
            let around = Rect::spanning(middle, middle).grown(1.0);
            assert!(drawing.bounds.intersect(&around).is_some(), "{drawing:?}");
            assert!(overlay.set_tool(None).await?.is_none());
        }
        overlay.end()
    }

    /// A click chooses nothing, and the drag after it chooses exactly what it spans.
    #[tokio::test]
    async fn an_area_is_what_was_dragged() -> eyre::Result<()> {
        let (overlay, _finished, user) = connect().await?;
        user.move_to(300, 200).await?;
        let choosing = overlay.select_area();
        let dragging = async {
            tokio::time::sleep(MOMENT * 3).await;
            user.drag_to(301, 201).await?;
            user.move_to(300, 200).await?;
            user.drag_to(700, 500).await
        };
        let choosing = tokio::time::timeout(Duration::from_secs(5), choosing);
        let (area, dragged) = tokio::join!(choosing, dragging);
        dragged?;
        assert_eq!(
            area.wrap_err("the drag chose no area")??,
            Some(Rect {
                x: 300.0,
                y: 200.0,
                width: 400.0,
                height: 300.0,
            })
        );
        Ok(())
    }
}
