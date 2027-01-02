//! The keyboard on Linux, the app to click in, and the desktops the tests run in.

mod gnome;
mod sway;

use std::fs::File;
use std::process::Command;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode};

use super::daemon::Log;
use super::take::run;
use super::user::{App, Holder, Key};
use super::{Point, Size};

/// What the app writes for each press of a button and its release.
pub const PRESSED: &str = "(left), state: 1 (pressed)";
pub const RELEASED: &str = "(left), state: 0 (released)";

/// Whether a document lists the clicks that reached the apps, which screenyap cannot tell under
/// Wayland.
pub const LISTS_CLICKS: bool = false;

/// Whether the video shows the recording pill.
pub const RECORDS_PILL: bool = true;

/// How long the microphone hears a [`beep`], which `scripts/headless-desktop.sh` makes.
pub const BEEP: Duration = Duration::from_millis(200);

/// The desktop the tests run in, each with a mouse of its own kind.
enum Compositor {
    Sway(sway::Sway),
    Gnome(gnome::Shell),
}

pub struct Desktop {
    keyboard: VirtualDevice,
    compositor: Compositor,
}

impl Desktop {
    pub fn connect() -> eyre::Result<Self> {
        let compositor = match std::env::var("XDG_CURRENT_DESKTOP")?.as_str() {
            "sway" => Compositor::Sway(sway::Sway::connect()?),
            "GNOME" => Compositor::Gnome(gnome::Shell::connect()?),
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
        match &self.compositor {
            Compositor::Sway(sway) => sway.move_to(at),
            Compositor::Gnome(shell) => shell.move_to(at),
        }
    }

    pub fn button(&mut self, down: bool) -> eyre::Result<()> {
        match &self.compositor {
            Compositor::Sway(sway) => sway.button(down),
            Compositor::Gnome(shell) => shell.button(down),
        }
    }

    /// The monitor's width and height in pixels, as the user sees it.
    pub fn monitor(&self) -> eyre::Result<Size> {
        match &self.compositor {
            Compositor::Sway(_) => sway::monitor(),
            Compositor::Gnome(shell) => shell.monitor(),
        }
    }

    /// Waits until the app fills the monitor and has the mouse.
    pub fn wait_for_app(&mut self, app: &mut App) -> eyre::Result<()> {
        match &self.compositor {
            Compositor::Sway(sway) => sway.wait_for_app(&mut app.log),
            Compositor::Gnome(shell) => shell.wait_for_app(app.process.id()),
        }
    }

    /// Waits for nothing, as the video shows the recording pill.
    #[expect(
        clippy::unused_self,
        clippy::unnecessary_wraps,
        reason = "other desktops have to be looked at"
    )]
    pub fn wait_for_pill(&self, _bottom: Point) -> eyre::Result<()> {
        Ok(())
    }

    /// Waits until a recording has started, and answers the desktop's question before.
    pub fn wait_for_recording(&mut self, daemon: &mut Log) -> eyre::Result<()> {
        // Sway's portal shares the only monitor without asking.
        if let Compositor::Gnome(shell) = &self.compositor {
            shell.share_monitor()?;
        }
        daemon.wait_for("recording started")?;
        Ok(())
    }

    /// Waits until `holder` gets the next press, which only the compositor decides.
    pub fn wait_for_mouse(&mut self, holder: Holder, daemon: &mut Log) -> eyre::Result<()> {
        match &self.compositor {
            // Sway tells the overlay when it gives it the pointer and when it takes it away, both
            // in one stream of events, and the overlay writes down each.
            // Each is waited for right after the keys that cause it, and a wait reads on from where
            // the one before ended, so the line it finds is this handover's.
            Compositor::Sway(_) => {
                daemon.wait_for(match holder {
                    Holder::Overlay => "the overlay has the pointer",
                    Holder::App => "the overlay lost the pointer",
                })?;
            }
            // GNOME Shell can be asked, and screenyap's extension in it writes nothing.
            Compositor::Gnome(shell) => shell.wait_for_mouse(holder)?,
        }
        Ok(())
    }
}

/// Makes a short sound that the microphone hears.
pub fn beep() -> eyre::Result<()> {
    run(Command::new("pactl").args(["play-sample", "beep", "microphone"]))?;
    Ok(())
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
