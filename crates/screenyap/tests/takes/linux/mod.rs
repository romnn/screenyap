//! The keyboard on Linux, and the app to click in.

mod gnome;
mod sway;

use std::fs::File;
use std::process::Command;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode};

use super::daemon::Log;
use super::user::Key;
use super::{Point, Size};

/// What the app writes for each press of a button and its release.
pub const PRESSED: &str = "(left), state: 1 (pressed)";
pub const RELEASED: &str = "(left), state: 0 (released)";

/// Whether a document lists the clicks that reached the apps, which screenyap cannot tell under
/// Wayland.
pub const LISTS_CLICKS: bool = false;

/// What each desktop does in its own way.
trait Compositor {
    fn move_to(&self, at: Point) -> eyre::Result<()>;

    fn button(&self, down: bool) -> eyre::Result<()>;

    /// The monitor's width and height in pixels, as the user sees it.
    fn monitor(&self) -> eyre::Result<Size>;

    /// Waits until the app fills the monitor and has the mouse.
    fn wait_for_app(&self, app: &mut Log) -> eyre::Result<()>;

    /// Waits until a recording has started, and answers the desktop's questions before.
    fn wait_for_recording(&self, daemon: &mut Log) -> eyre::Result<()>;

    /// Waits until the overlay gets the next press.
    fn wait_for_overlay(&self, daemon: &mut Log) -> eyre::Result<()>;

    /// Waits until a drawing is finished and the app gets the next press.
    fn wait_for_drawing(&self, daemon: &mut Log, app: &mut Log) -> eyre::Result<()>;
}

pub struct Desktop {
    keyboard: VirtualDevice,
    compositor: Box<dyn Compositor>,
}

impl Desktop {
    pub fn connect() -> eyre::Result<Self> {
        let compositor: Box<dyn Compositor> = match std::env::var("XDG_CURRENT_DESKTOP")?.as_str() {
            "sway" => Box::new(sway::Sway::connect()?),
            "GNOME" => Box::new(gnome::Shell::connect()?),
            other => eyre::bail!("the tests know no mouse for {other}"),
        };
        Ok(Self {
            keyboard: keyboard()?,
            compositor,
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

    pub fn move_to(&mut self, at: Point) -> eyre::Result<()> {
        self.compositor.move_to(at)
    }

    pub fn button(&mut self, down: bool) -> eyre::Result<()> {
        self.compositor.button(down)
    }

    pub fn monitor(&self) -> eyre::Result<Size> {
        self.compositor.monitor()
    }

    pub fn wait_for_app(&mut self, app: &mut Log) -> eyre::Result<()> {
        self.compositor.wait_for_app(app)
    }

    pub fn wait_for_recording(&mut self, daemon: &mut Log) -> eyre::Result<()> {
        self.compositor.wait_for_recording(daemon)
    }

    pub fn wait_for_overlay(&mut self, daemon: &mut Log) -> eyre::Result<()> {
        self.compositor.wait_for_overlay(daemon)
    }

    pub fn wait_for_drawing(&mut self, daemon: &mut Log, app: &mut Log) -> eyre::Result<()> {
        self.compositor.wait_for_drawing(daemon, app)
    }
}

/// `wev`, which without `stdbuf` writes only once its buffer is full.
pub fn app() -> Command {
    let mut app = Command::new("stdbuf");
    app.args(["-oL", "wev"]);
    app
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
