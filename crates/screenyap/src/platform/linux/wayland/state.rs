//! The overlay's thread: what the pointer does on the outputs in each mode, and what the
//! compositor says about them.

use color_eyre::eyre;
use parking_lot::Mutex;
use smithay_client_toolkit::compositor::CompositorHandler;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::protocol::wl_callback::{self, WlCallback};
use smithay_client_toolkit::reexports::client::protocol::wl_output::{self, WlOutput};
use smithay_client_toolkit::reexports::client::protocol::wl_pointer::WlPointer;
use smithay_client_toolkit::reexports::client::protocol::wl_seat::WlSeat;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{
    CursorIcon, PointerData, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface as _;
use smithay_client_toolkit::shell::wlr_layer::{
    LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use tokio::sync::{mpsc, oneshot};

use super::Command;
use super::monitor::{Cover, Monitor, Picture, Shell};
use crate::drawing::{FinishedDrawing, Tool};
use crate::geometry::{Point, Rect};
use crate::platform::linux::Output;
use crate::platform::linux::clock::monotonic_now;
use crate::platform::linux::sketch::{MIN_AREA_SIDE, Sketch};

/// The codes of the pointer's buttons, from Linux's `input-event-codes.h`.
const PRIMARY_BUTTON: u32 = 0x110;
const SECONDARY_BUTTON: u32 = 0x111;

/// What the overlay does now.
enum Mode {
    /// Nothing, without any surface.
    Hidden,
    /// A recording is starting, and the surfaces show nothing yet.
    Starting,
    /// A recording.
    Drawing {
        sketch: Sketch,
        /// The tool that has the pointer.
        tool: Option<Tool>,
        /// Whether the take is hidden.
        hidden: bool,
    },
    /// An area is being dragged out on the dimmed screen, as a rectangle.
    Selecting {
        sketch: Sketch,
        area: oneshot::Sender<Option<Rect>>,
    },
}

impl Mode {
    /// What shows now, if anything does.
    fn picture(&self) -> Option<Picture<'_>> {
        match self {
            Mode::Hidden | Mode::Starting | Mode::Drawing { hidden: true, .. } => None,
            Mode::Drawing { sketch, .. } => Some(Picture {
                sketch,
                dimmed: false,
            }),
            Mode::Selecting { sketch, .. } => Some(Picture {
                sketch,
                dimmed: true,
            }),
        }
    }

    /// Has everything that shows on `monitor` painted again.
    fn damage_shown(&self, monitor: &mut Monitor) {
        if let Some(picture) = self.picture() {
            monitor.damage_shown(&picture);
        }
    }
}

/// The search for the monitor in use, which only the compositor knows: it puts an empty surface
/// there, and then says which monitor the surface is on.
struct Probe {
    surface: Cover,
    /// Whoever waits for the monitor.
    answer: oneshot::Sender<Option<Output>>,
}

/// All overlay state, owned by its thread.
pub(super) struct State {
    pub(super) connection: Connection,
    pub(super) registry: RegistryState,
    pub(super) outputs: OutputState,
    pub(super) seats: SeatState,
    pub(super) shell: Shell,
    pointer: Option<ThemedPointer>,
    /// The monitors with the overlay's surfaces, none while it is hidden.
    monitors: Vec<Monitor>,
    mode: Mode,
    probe: Option<Probe>,
    /// Where the pointer has gone since the drag in progress was last taken along.
    moved: Vec<Point>,
    drawings: mpsc::UnboundedSender<FinishedDrawing>,
    /// What the daemon asked for since the compositor's events were last handled.
    pub(super) commands: Vec<Command>,
}

impl State {
    pub(super) fn new(
        connection: Connection,
        registry: RegistryState,
        outputs: OutputState,
        seats: SeatState,
        shell: Shell,
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
    ) -> Self {
        Self {
            connection,
            registry,
            outputs,
            seats,
            shell,
            pointer: None,
            monitors: Vec::new(),
            mode: Mode::Hidden,
            probe: None,
            moved: Vec::new(),
            drawings,
            commands: Vec::new(),
        }
    }

    /// Every monitor of the desktop.
    pub(super) fn monitors(&self) -> Vec<Output> {
        self.outputs
            .outputs()
            .filter_map(|output| self.monitor(&output))
            .collect()
    }

    /// Finds which monitor is in use, and answers with it.
    pub(super) fn find_monitor_in_use(&mut self, answer: oneshot::Sender<Option<Output>>) {
        let mut outputs = self.outputs.outputs();
        let (first, second) = (outputs.next(), outputs.next());
        // Also one whose place is not known yet, as when it was just plugged in, can be in use.
        if second.is_some() {
            let surface = Cover::new(&self.shell, None);
            self.probe = Some(Probe { surface, answer });
        } else if answer
            .send(first.and_then(|only| self.monitor(&only)))
            .is_err()
        {
            tracing::debug!("nobody waited for the monitor in use");
        }
    }

    /// Gives up finding the monitor in use.
    pub(super) fn end_probe(&mut self) {
        self.probe = None;
    }

    /// The monitor `output` shows, told from the others by the name the compositor gives it.
    fn monitor(&self, output: &WlOutput) -> Option<Output> {
        Some(Output {
            place: self.place(output)?,
            id: self.outputs.info(output)?.name,
        })
    }

    fn place(&self, output: &WlOutput) -> Option<Rect> {
        let info = self.outputs.info(output)?;
        let ((x, y), (width, height)) = (info.logical_position?, info.logical_size?);
        Some(Rect {
            x: f64::from(x),
            y: f64::from(y),
            width: f64::from(width),
            height: f64::from(height),
        })
    }

    /// Buffer pixels per logical pixel on `output`, as a whole number.
    fn scale(&self, output: &WlOutput) -> f64 {
        self.outputs
            .info(output)
            .map_or(1.0, |info| f64::from(info.scale_factor))
    }

    /// Changes something invisible on every monitor, so the compositor has a new picture of them.
    pub(super) fn stir(&mut self) {
        match self.mode {
            Mode::Hidden => {
                self.mode = Mode::Starting;
                self.show();
            }
            Mode::Starting => {
                for monitor in &self.monitors {
                    monitor.blank(&self.shell);
                }
            }
            Mode::Drawing { .. } | Mode::Selecting { .. } => {}
        }
    }

    /// Shows the overlay for a take, which starts with `sketch`.
    pub(super) fn begin(&mut self, sketch: Sketch) {
        self.mode = Mode::Drawing {
            sketch,
            tool: None,
            hidden: false,
        };
        self.show();
    }

    /// Removes the overlay and forgets every drawing.
    pub(super) fn end(&mut self) {
        self.mode = Mode::Hidden;
        self.monitors.clear();
    }

    /// Creates the surface of every monitor that has none.
    fn show(&mut self) {
        let outputs: Vec<WlOutput> = self.outputs.outputs().collect();
        for output in outputs {
            self.add_output(output);
        }
    }

    fn add_output(&mut self, output: WlOutput) {
        if matches!(self.mode, Mode::Hidden)
            || self.monitors.iter().any(|shown| shown.output == output)
        {
            return;
        }
        let Some(bounds) = self.place(&output) else {
            tracing::warn!("an output does not say where it is, so nothing can be drawn on it");
            return;
        };
        let scale = self.scale(&output);
        let mut monitor = Monitor::new(&self.shell, output, bounds, scale);
        monitor.take_pointer(&self.shell, self.takes_pointer());
        self.monitors.push(monitor);
    }

    /// Forgets the monitors that are gone.
    fn keep_monitors(&mut self, is_there: impl FnMut(&Monitor) -> bool) {
        self.monitors.retain(is_there);
        // The release of a drag that began on one of them never comes.
        self.end_drag();
    }

    /// Whether the pointer belongs to the overlay now.
    fn takes_pointer(&self) -> bool {
        match &self.mode {
            Mode::Hidden | Mode::Starting => false,
            Mode::Drawing { tool, .. } => tool.is_some(),
            Mode::Selecting { .. } => true,
        }
    }

    /// Hands the pointer to the overlay with `tool`, or back to the apps with `None`, and returns
    /// the drawing this finished.
    pub(super) fn set_tool(&mut self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        let Mode::Drawing {
            sketch,
            tool: active,
            ..
        } = &mut self.mode
        else {
            return Ok(None);
        };
        let finished = sketch.finish(monotonic_now());
        *active = tool;
        self.pass_pointer()?;
        Ok(finished)
    }

    /// Has the overlay take the pointer while a tool is in use, and the apps otherwise.
    fn pass_pointer(&mut self) -> eyre::Result<()> {
        let takes = self.takes_pointer();
        for monitor in &mut self.monitors {
            monitor.take_pointer(&self.shell, takes);
        }
        // Sent at once rather than after the painting, because a press right after the chord goes
        // to whatever the compositor has under the pointer then.
        self.connection.flush()?;
        Ok(())
    }

    /// Goes on with `tool` in place of the one in use, also in a drag in progress.
    pub(super) fn grow_tool(&mut self, tool: Tool) {
        if let Mode::Drawing {
            sketch,
            tool: active,
            ..
        } = &mut self.mode
        {
            *active = Some(tool);
            sketch.grow(tool);
        }
    }

    /// Updates the time on the recording pill.
    pub(super) fn tick(&mut self) {
        if let Mode::Drawing { sketch, .. } = &mut self.mode {
            sketch.tick();
        }
    }

    /// Removes the recording pill and leaves the drawings.
    pub(super) fn hide_pill(&mut self) {
        if let Mode::Drawing { sketch, .. } = &mut self.mode {
            sketch.hide_pill();
        }
    }

    /// Hides everything without forgetting it, or shows it; `done` is answered once the compositor
    /// has it.
    pub(super) fn set_hidden(&mut self, hide: bool, done: oneshot::Sender<()>) -> eyre::Result<()> {
        if let Mode::Drawing { sketch, hidden, .. } = &mut self.mode {
            *hidden = hide;
            // The pill's clock stands still while hidden, as the cut video does.
            sketch.set_paused(hide);
            let picture = Picture {
                sketch,
                dimmed: false,
            };
            for monitor in &mut self.monitors {
                if hide {
                    monitor.blank(&self.shell);
                } else {
                    monitor.damage_shown(&picture);
                    monitor.shown();
                }
            }
            self.repaint()?;
        }
        self.once_applied(move || {
            if done.send(()).is_err() {
                tracing::debug!("nobody waited for the overlay to hide or show");
            }
        });
        Ok(())
    }

    /// Lets the user drag out an area of the desktop, which `area` is answered with.
    pub(super) fn select_area(&mut self, area: oneshot::Sender<Option<Rect>>) -> eyre::Result<()> {
        if !matches!(self.mode, Mode::Hidden) {
            if area.send(None).is_err() {
                tracing::debug!("nobody waited for the area");
            }
            return Ok(());
        }
        self.mode = Mode::Selecting {
            sketch: Sketch::new(1.0, None),
            area,
        };
        self.show();
        self.pass_pointer()
    }

    /// Ends the selection of an area, if one is going on.
    pub(super) fn cancel_selection(&mut self) {
        if matches!(self.mode, Mode::Selecting { .. }) {
            self.finish_selection(None);
        }
    }

    fn finish_selection(&mut self, chosen: Option<Rect>) {
        if let Mode::Selecting { area, .. } = std::mem::replace(&mut self.mode, Mode::Hidden) {
            self.end();
            // Whoever waits for the area finds the screen as it was before.
            self.once_applied(move || {
                if area.send(chosen).is_err() {
                    tracing::debug!("nobody waited for the area");
                }
            });
        }
    }

    /// Runs `then` once the compositor has everything asked of it so far.
    fn once_applied(&self, then: impl FnOnce() + Send + 'static) {
        let then = Applied(Mutex::new(Some(Box::new(then))));
        self.connection.display().sync(&self.shell.queue, then);
    }

    /// Takes the drag in progress along where the pointer went, which anything else that happens
    /// comes after.
    pub(super) fn follow_pointer(&mut self) {
        let moved = std::mem::take(&mut self.moved);
        if let Mode::Drawing { sketch, .. } | Mode::Selecting { sketch, .. } = &mut self.mode {
            sketch.follow(&moved);
        }
    }

    /// Paints what changed on every monitor.
    #[tracing::instrument(level = "debug", skip_all, name = "wayland_repaint")]
    pub(super) fn repaint(&mut self) -> eyre::Result<()> {
        // Motion arrives faster than pictures are shown, and each step painted alone costs as much
        // as all of them together.
        if !self
            .monitors
            .iter()
            .any(|monitor| monitor.has_yet_to_show(&self.moved))
        {
            self.follow_pointer();
        }
        if let Mode::Drawing { sketch, .. } | Mode::Selecting { sketch, .. } = &mut self.mode {
            for damaged in sketch.take_damage() {
                for monitor in &mut self.monitors {
                    monitor.damage(damaged);
                }
            }
        }
        if let Some(picture) = self.mode.picture() {
            for monitor in &mut self.monitors {
                monitor.repaint(&self.shell, &picture)?;
            }
        }
        Ok(())
    }

    fn press(&mut self, button: u32, at: Point) {
        match &mut self.mode {
            Mode::Drawing {
                sketch,
                tool: Some(tool),
                ..
            } => match button {
                PRIMARY_BUTTON => sketch.press(*tool, at, monotonic_now()),
                SECONDARY_BUTTON => {
                    sketch.clear();
                    for monitor in &mut self.monitors {
                        monitor.clear(&self.shell);
                    }
                }
                _ => {}
            },
            Mode::Selecting { sketch, .. } => match button {
                PRIMARY_BUTTON => sketch.press(Tool::Rectangle, at, monotonic_now()),
                SECONDARY_BUTTON => self.finish_selection(None),
                _ => {}
            },
            _ => {}
        }
    }

    /// Ends the drag in progress: a drawing goes to the daemon, and an area to whoever asked.
    fn end_drag(&mut self) {
        self.follow_pointer();
        match &mut self.mode {
            Mode::Drawing { sketch, .. } => {
                if let Some(drawing) = sketch.finish(monotonic_now())
                    && self.drawings.send(drawing).is_err()
                {
                    tracing::debug!("a drawing finished after the daemon stopped");
                }
            }
            Mode::Selecting { sketch, .. } => {
                // A click is not an area: the selection waits for a drag, and only a right-click
                // cancels it.
                if let Some(area) = sketch.discard()
                    && area.width >= MIN_AREA_SIDE
                    && area.height >= MIN_AREA_SIDE
                {
                    self.finish_selection(Some(area));
                }
            }
            Mode::Hidden | Mode::Starting => {}
        }
    }
}

impl PointerHandler for State {
    fn pointer_frame(
        &mut self,
        connection: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            // A drag's events stay with the monitor it began on, also beyond its edges.
            let Some(monitor) = self
                .monitors
                .iter()
                .find(|monitor| monitor.is_ink(&event.surface))
            else {
                continue;
            };
            let (x, y) = event.position;
            let at = Point {
                x: monitor.bounds.x + x,
                y: monitor.bounds.y + y,
            };
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    tracing::debug!("the overlay has the pointer");
                    if let Some(pointer) = &self.pointer
                        && let Err(err) = pointer.set_cursor(connection, CursorIcon::Crosshair)
                    {
                        tracing::debug!(?err, "failed to show the crosshair");
                    }
                }
                PointerEventKind::Motion { .. } => self.moved.push(at),
                PointerEventKind::Press { button, .. } => {
                    self.follow_pointer();
                    self.press(button, at);
                }
                PointerEventKind::Release {
                    button: PRIMARY_BUTTON,
                    ..
                } => self.end_drag(),
                PointerEventKind::Leave { .. } => tracing::debug!("the overlay lost the pointer"),
                PointerEventKind::Release { .. } | PointerEventKind::Axis { .. } => {}
            }
        }
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability != Capability::Pointer || self.pointer.is_some() {
            return;
        }
        let cursor = self.shell.compositor.create_surface(queue);
        match self.seats.get_pointer_with_theme::<_, ()>(
            queue,
            &seat,
            self.shell.shm.wl_shm(),
            cursor,
            ThemeSpec::default(),
        ) {
            Ok(pointer) => self.pointer = Some(pointer),
            Err(err) => tracing::warn!(?err, "the overlay does not get the pointer"),
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        let is_its_seat = |pointer: &ThemedPointer| {
            let data = pointer.pointer().data::<PointerData<()>>();
            data.is_some_and(|data| *data.seat() == seat)
        };
        if capability == Capability::Pointer && self.pointer.as_ref().is_some_and(is_its_seat) {
            self.pointer = None;
            // Its release never comes.
            self.end_drag();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.add_output(output);
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        let scale = self.scale(&output);
        if let Some(bounds) = self.place(&output)
            && let Some(shown) = self
                .monitors
                .iter_mut()
                .find(|shown| shown.output == output)
            && shown.place(&self.shell, bounds, scale)
        {
            self.mode.damage_shown(shown);
        }
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.keep_monitors(|shown| shown.output != output);
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.keep_monitors(|monitor| !monitor.is_ink(layer.wl_surface()));
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let surface = layer.wl_surface();
        let (width, height) = configure.new_size;
        let (Ok(width @ 1..), Ok(height @ 1..)) = (i32::try_from(width), i32::try_from(height))
        else {
            return;
        };
        if let Some(probe) = &self.probe
            && probe.surface.is(surface)
        {
            probe.surface.configure(&self.shell, (width, height));
        }
        for monitor in &mut self.monitors {
            if monitor.configure(&self.shell, surface, (width, height)) {
                self.mode.damage_shown(monitor);
            }
        }
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, _: u32) {
        for monitor in &mut self.monitors {
            if monitor.is_ink(surface) {
                monitor.shown();
            }
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        output: &WlOutput,
    ) {
        let Some(probe) = self.probe.take_if(|probe| probe.surface.is(surface)) else {
            return;
        };
        if probe.answer.send(self.monitor(output)).is_err() {
            tracing::debug!("nobody waited for the monitor in use");
        }
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shell.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }

    registry_handlers![OutputState, SeatState];
}

/// The data of an object that sends no events, or none the overlay needs.
pub(super) struct Silent;

impl<I: Proxy> smithay_client_toolkit::dispatch2::Dispatch2<I, State> for Silent {
    fn event(&self, _: &mut State, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<State>) {}
}

/// Tells the scale of the output that shows this surface.
pub(super) struct ScaleOf(pub(super) WlSurface);

impl smithay_client_toolkit::dispatch2::Dispatch2<WpFractionalScaleV1, State> for ScaleOf {
    fn event(
        &self,
        state: &mut State,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let Self(surface) = self;
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            for monitor in &mut state.monitors {
                if monitor.is_ink(surface) {
                    monitor.set_scale(&state.shell, f64::from(scale) / 120.0);
                    state.mode.damage_shown(monitor);
                }
            }
        }
    }
}

/// What to do once the compositor has everything asked of it before.
struct Applied(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl smithay_client_toolkit::dispatch2::Dispatch2<WlCallback, State> for Applied {
    fn event(
        &self,
        _: &mut State,
        _: &WlCallback,
        _: wl_callback::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let Self(then) = self;
        if let Some(then) = then.lock().take() {
            then();
        }
    }
}

delegate_registry!(State);
delegate_dispatch2!(State);
