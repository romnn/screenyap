//! The keyboard and the mouse in Sway, and an app to click in.

use std::fs::File;
use std::process::Command;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode};
use smithay_client_toolkit::reexports::client::globals::{GlobalListContents, registry_queue_init};
use smithay_client_toolkit::reexports::client::protocol::wl_pointer::ButtonState;
use smithay_client_toolkit::reexports::client::protocol::wl_registry::{self, WlRegistry};
use smithay_client_toolkit::reexports::client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
};
use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

use super::daemon::Log;
use super::user::Key;
use super::{Point, Size};

/// What the app writes once the mouse is over its window, and for each press of a button and its
/// release.
pub const READY: &str = ENTERED;
pub const PRESSED: &str = "(left), state: 1 (pressed)";
pub const RELEASED: &str = "(left), state: 0 (released)";
const ENTERED: &str = "wl_pointer] enter:";

/// Whether a document lists the clicks that reached the apps, which nobody can tell under Wayland.
pub const LISTS_CLICKS: bool = false;

const PRIMARY_BUTTON: u32 = 0x110;

pub struct Input {
    keyboard: VirtualDevice,
    connection: Connection,
    pointer: ZwlrVirtualPointerV1,
}

impl Input {
    pub fn connect() -> eyre::Result<Self> {
        let connection = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<Deaf>(&connection)?;
        let queue = queue.handle();
        let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&queue, 1..=1, ())?;
        Ok(Self {
            keyboard: keyboard()?,
            pointer: pointers.create_virtual_pointer(None, &queue, ()),
            connection,
        })
    }

    pub fn key(&mut self, key: Key, down: bool) -> eyre::Result<()> {
        let code = match key {
            Key::Alt => KeyCode::KEY_LEFTALT,
            Key::Ctrl => KeyCode::KEY_LEFTCTRL,
            Key::Shift => KeyCode::KEY_LEFTSHIFT,
            Key::Super => KeyCode::KEY_LEFTMETA,
            Key::W => KeyCode::KEY_W,
        };
        // `emit` ends what it sends with a report, as a keyboard does.
        let event = InputEvent::new(EventType::KEY.0, code.code(), i32::from(down));
        self.keyboard.emit(&[event])?;
        Ok(())
    }

    pub fn move_to(&mut self, Point { x, y }: Point) -> eyre::Result<()> {
        /// What a position is given out of.
        const WHOLE: u32 = 10_000;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a fraction of a small whole number"
        )]
        let part = |fraction: f64| (fraction * f64::from(WHOLE)).round() as u32;
        self.pointer
            .motion_absolute(0, part(x), part(y), WHOLE, WHOLE);
        self.act()
    }

    pub fn button(&mut self, down: bool) -> eyre::Result<()> {
        let state = if down {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        self.pointer.button(0, PRIMARY_BUTTON, state);
        self.act()
    }

    fn act(&mut self) -> eyre::Result<()> {
        self.pointer.frame();
        self.connection.flush()?;
        Ok(())
    }
}

/// `wev`, which without `stdbuf` writes only once its buffer is full.
pub fn app() -> Command {
    let mut app = Command::new("stdbuf");
    app.args(["-oL", "wev"]);
    app
}

/// Waits until the app has the mouse again after a drawing.
pub fn await_pointer_back(app: &mut Log) -> eyre::Result<()> {
    app.wait_for(ENTERED)?;
    Ok(())
}

/// The monitor's width and height in pixels, as the user sees it.
pub fn monitor() -> eyre::Result<Size> {
    #[derive(serde::Deserialize)]
    struct Output {
        scale: f64,
        rect: Rect,
    }
    #[derive(serde::Deserialize)]
    struct Rect {
        width: f64,
        height: f64,
    }

    let outputs = Command::new("swaymsg")
        .args(["-t", "get_outputs"])
        .output()?;
    let [Output { scale, rect }] = serde_json::from_slice(&outputs.stdout)?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a monitor's size is a small whole number"
    )]
    let pixels = |length: f64| (length * scale).round() as u32;
    Ok(Size {
        width: pixels(rect.width),
        height: pixels(rect.height),
    })
}

/// Plugs in a keyboard, and waits until screenyap can read it.
fn keyboard() -> eyre::Result<VirtualDevice> {
    // More than the tests type, as on any keyboard.
    let keys: AttributeSet<KeyCode> = (1..128).map(KeyCode::new).collect();
    let mut keyboard = VirtualDevice::builder()?
        .name("screenyap test keyboard")
        .with_keys(&keys)?
        .build()?;
    let device = keyboard
        .enumerate_dev_nodes_blocking()?
        .next()
        .ok_or_eyre("the keyboard has no device")??;
    let plugged_in = Instant::now();
    while let Err(err) = File::open(&device) {
        assert!(
            plugged_in.elapsed() < Duration::from_secs(5),
            "{} cannot be read: {err}",
            device.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(keyboard)
}

/// Receives what the compositor tells the mouse, which is nothing it needs.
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
