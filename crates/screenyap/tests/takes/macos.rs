//! The keyboard and the mouse on macOS, and an app to click in.

use std::process::Command;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGEvent, CGEventFlags,
    CGEventTapLocation, CGEventType, CGMainDisplayID, CGMouseButton,
};

use super::daemon::Log;
use super::take::{Frame, ffmpeg, run};
use super::user::{App, Holder, Key};
use super::{Point, Size, at};

/// What the app writes for each press of a button and its release.
pub const PRESSED: &str = "pressed";
pub const RELEASED: &str = "released";

/// Whether a document lists the clicks that reached the apps.
pub const LISTS_CLICKS: bool = true;

/// Whether the video shows the recording pill, which only the user sees here.
pub const RECORDS_PILL: bool = false;

/// How long the microphone hears a [`beep`]: nothing plays into the one of GitHub's Macs.
pub const BEEP: Duration = Duration::ZERO;

#[expect(
    clippy::unnecessary_wraps,
    reason = "the microphone hears it elsewhere"
)]
pub fn beep() -> eyre::Result<()> {
    Ok(())
}

pub struct Desktop {
    /// The modifiers held down, which every event says.
    held: CGEventFlags,
    /// Where the mouse is, and whether its button is down.
    at: Point,
    pressed: bool,
}

impl Desktop {
    #[expect(clippy::unnecessary_wraps, reason = "connecting can fail elsewhere")]
    pub fn connect() -> eyre::Result<Self> {
        Ok(Self {
            held: CGEventFlags::empty(),
            at: at(0.0, 0.0),
            pressed: false,
        })
    }

    /// Waits until the app is in front and has the mouse.
    pub fn wait_for_app(&mut self, app: &mut App) -> eyre::Result<()> {
        app.log.wait_for("shown")?;
        self.move_to(at(0.5, 0.5))
    }

    /// Waits until a recording has started, before which macOS asks nothing here.
    #[expect(clippy::unused_self, reason = "other desktops ask before")]
    pub fn wait_for_recording(&self, daemon: &mut Log) -> eyre::Result<()> {
        daemon.wait_for("recording started")?;
        Ok(())
    }

    /// Waits until the screen shows the recording pill right above `bottom`.
    #[expect(clippy::unused_self, reason = "the video of other desktops shows it")]
    pub fn wait_for_pill(&self, bottom: Point) -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let screen = folder.path().join("screen.png");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            run(Command::new("screencapture").arg("-x").arg(&screen))?;
            let kept = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/pill");
            std::fs::create_dir_all(&kept)?;
            std::fs::copy(&screen, kept.join(format!("{}.png", std::process::id())))?;
            if Frame::read(ffmpeg().arg("-i").arg(&screen))?.has_pill(bottom) {
                return Ok(());
            }
            assert!(Instant::now() < deadline, "the screen shows no pill");
        }
    }

    /// Waits until `holder` gets the next press, which screenyap's event tap decides alone, before
    /// any app sees the press.
    #[expect(clippy::unused_self, reason = "other desktops are asked")]
    pub fn wait_for_mouse(&self, holder: Holder, daemon: &mut Log) -> eyre::Result<()> {
        match holder {
            Holder::Overlay => {
                daemon.wait_for("the overlay has the pointer")?;
            }
            // The tap reads the release of a chord before any later event, and leaves all of
            // those to the apps.
            Holder::App => {}
        }
        Ok(())
    }

    /// The monitor's width and height in pixels.
    #[expect(clippy::unused_self, reason = "other desktops have to be asked")]
    pub fn monitor(&self) -> eyre::Result<Size> {
        let mode =
            CGDisplayCopyDisplayMode(CGMainDisplayID()).ok_or_eyre("the display has no mode")?;
        Ok(Size {
            width: CGDisplayMode::pixel_width(Some(&mode)).try_into()?,
            height: CGDisplayMode::pixel_height(Some(&mode)).try_into()?,
        })
    }

    pub fn key(&mut self, key: Key, down: bool) -> eyre::Result<()> {
        // A keyboard's own events also say which side a modifier is on, in the lowest bits.
        let (code, flags) = match key {
            Key::Alt => (0x3A, CGEventFlags::MaskAlternate.0 | 0x20),
            Key::Ctrl => (0x3B, CGEventFlags::MaskControl.0 | 0x01),
            Key::Shift => (0x38, CGEventFlags::MaskShift.0 | 0x02),
            Key::Super => (0x37, CGEventFlags::MaskCommand.0 | 0x08),
            Key::W => (0x0D, 0),
        };
        self.held = CGEventFlags(if down {
            self.held.0 | flags
        } else {
            self.held.0 & !flags
        });
        let event = CGEvent::new_keyboard_event(None, code, down).ok_or_eyre("no key event")?;
        self.post(&event);
        Ok(())
    }

    pub fn move_to(&mut self, at: Point) -> eyre::Result<()> {
        self.at = at;
        self.mouse(if self.pressed {
            CGEventType::LeftMouseDragged
        } else {
            CGEventType::MouseMoved
        })
    }

    pub fn button(&mut self, down: bool) -> eyre::Result<()> {
        self.pressed = down;
        self.mouse(if down {
            CGEventType::LeftMouseDown
        } else {
            CGEventType::LeftMouseUp
        })
    }

    fn mouse(&self, kind: CGEventType) -> eyre::Result<()> {
        let screen = CGDisplayBounds(CGMainDisplayID()).size;
        let place = CGPoint::new(self.at.x * screen.width, self.at.y * screen.height);
        let event = CGEvent::new_mouse_event(None, kind, place, CGMouseButton::Left)
            .ok_or_eyre("no mouse event")?;
        self.post(&event);
        Ok(())
    }

    fn post(&self, event: &CGEvent) {
        CGEvent::set_flags(Some(event), self.held);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
    }
}

pub fn app() -> Command {
    let mut app = Command::new("swift");
    app.arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/takes/window.swift"
    ));
    app
}
