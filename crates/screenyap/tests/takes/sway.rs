//! The user's keyboard and mouse in Sway, and the app they click in.

use std::fs::File;
use std::process::{Child, Command, Stdio};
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

use super::daemon::{Daemon, Log};
use super::{Point, Size, at};

const PRIMARY_BUTTON: u32 = 0x110;

/// What the app writes when the mouse comes to it, and for each press of a button and its release.
const ENTERED: &str = "wl_pointer] enter:";
const PRESSED: &str = "(left), state: 1 (pressed)";
const RELEASED: &str = "(left), state: 0 (released)";

/// How long a user takes from one movement of the mouse to the next.
const BEAT: Duration = Duration::from_millis(20);

/// The keys the recording and drawing chords are made of.
#[derive(Clone, Copy)]
pub enum Key {
    Alt,
    Ctrl,
    Shift,
    Super,
    W,
}

impl Key {
    fn code(self) -> KeyCode {
        match self {
            Self::Alt => KeyCode::KEY_LEFTALT,
            Self::Ctrl => KeyCode::KEY_LEFTCTRL,
            Self::Shift => KeyCode::KEY_LEFTSHIFT,
            Self::Super => KeyCode::KEY_LEFTMETA,
            Self::W => KeyCode::KEY_W,
        }
    }
}

/// A user at the desktop, with an app that fills the only monitor.
///
/// Positions are fractions of the monitor, from its top left corner as the user sees it.
pub struct User {
    keyboard: VirtualDevice,
    connection: Connection,
    pointer: ZwlrVirtualPointerV1,
    app: App,
}

impl User {
    /// Connects the mouse, opens the app and plugs in the keyboard.
    pub fn sit_down() -> eyre::Result<Self> {
        assert!(
            std::env::var("SCREENYAP_TEST_KEYBOARD").is_ok_and(|may_type| may_type == "1"),
            "every program on this machine that reads keyboards, in any desktop, gets what this \
             types; set SCREENYAP_TEST_KEYBOARD=1 only where nobody works"
        );
        let connection = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<Deaf>(&connection)?;
        let queue = queue.handle();
        let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&queue, 1..=1, ())?;
        let pointer = pointers.create_virtual_pointer(None, &queue, ());
        let mut user = Self {
            keyboard: keyboard()?,
            connection,
            pointer,
            app: App::open()?,
        };
        user.move_to(at(0.5, 0.5))?;
        user.app.log.wait_for(ENTERED)?;
        Ok(user)
    }

    pub fn double_tap(&mut self, key: Key) -> eyre::Result<()> {
        self.press_together(&[key])?;
        self.press_together(&[key])
    }

    pub fn press_together(&mut self, keys: &[Key]) -> eyre::Result<()> {
        self.hold(keys)?;
        self.let_go(keys)
    }

    /// Draws from the first point to the second while holding `chord`.
    pub fn draw(
        &mut self,
        daemon: &mut Daemon,
        chord: &[Key],
        [from, to]: [Point; 2],
    ) -> eyre::Result<()> {
        // The mouse lies still from before the chord to the press.
        self.move_to(from)?;
        self.hold(chord)?;
        daemon.log.wait_for("the overlay has the pointer")?;
        self.drag([from, to])?;
        self.let_go(chord)?;
        daemon.log.wait_for("drawing finished")?;
        self.app.log.wait_for(ENTERED)?;
        Ok(())
    }

    /// Drags from the first point, where the mouse is, to the second.
    pub fn drag(&mut self, [from, to]: [Point; 2]) -> eyre::Result<()> {
        const STEPS: u32 = 20;
        self.button(ButtonState::Pressed)?;
        for step in 1..=STEPS {
            let done = f64::from(step) / f64::from(STEPS);
            self.move_to(at(
                from.x + (to.x - from.x) * done,
                from.y + (to.y - from.y) * done,
            ))?;
        }
        self.button(ButtonState::Released)
    }

    /// Clicks in the app.
    pub fn click(&mut self, at: Point) -> eyre::Result<()> {
        self.move_to(at)?;
        self.button(ButtonState::Pressed)?;
        self.button(ButtonState::Released)?;
        self.app.log.wait_for(RELEASED)?;
        Ok(())
    }

    /// How many clicks the app got since it was opened.
    pub fn clicks_in_the_app(&mut self) -> usize {
        self.app.log.count(PRESSED)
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

    fn hold(&mut self, keys: &[Key]) -> eyre::Result<()> {
        keys.iter().try_for_each(|key| self.key(*key, 1))
    }

    fn let_go(&mut self, keys: &[Key]) -> eyre::Result<()> {
        keys.iter().rev().try_for_each(|key| self.key(*key, 0))
    }

    fn key(&mut self, key: Key, value: i32) -> eyre::Result<()> {
        // `emit` ends what it sends with a report, as a keyboard does.
        self.keyboard
            .emit(&[InputEvent::new(EventType::KEY.0, key.code().0, value)])?;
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

    fn button(&mut self, state: ButtonState) -> eyre::Result<()> {
        self.pointer.button(0, PRIMARY_BUTTON, state);
        self.act()
    }

    fn act(&mut self) -> eyre::Result<()> {
        self.pointer.frame();
        self.connection.flush()?;
        std::thread::sleep(BEAT);
        Ok(())
    }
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
        std::thread::sleep(BEAT);
    }
    Ok(keyboard)
}

/// `wev`, whose window has a pattern of light and dark squares, and which writes every event it
/// gets.
struct App {
    process: Child,
    log: Log,
}

impl App {
    fn open() -> eyre::Result<Self> {
        // Without `stdbuf` it writes only once its buffer is full.
        let mut process = Command::new("stdbuf")
            .args(["-oL", "wev"])
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            log: Log::follow(process.stdout.take())?,
            process,
        })
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Err(err) = self.process.kill().and_then(|()| self.process.wait()) {
            eprintln!("failed to close the app: {err}");
        }
    }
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
