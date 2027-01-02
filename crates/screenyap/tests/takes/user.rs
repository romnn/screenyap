//! A user at the desktop: what they do with the keyboard and the mouse, and the app they click in.

use std::process::{Child, Stdio};
use std::time::Duration;

use color_eyre::eyre;

use super::daemon::{Daemon, Log};
use super::platform::{self, Desktop};
use super::{Point, Size, at};

/// How long a user takes from one movement of the mouse to the next.
const BEAT: Duration = Duration::from_millis(20);

/// The keys the recording and drawing chords are made of, each on the left if there are two.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Alt,
    Ctrl,
    Shift,
    Super,
    W,
}

/// Who gets the next press of the mouse.
#[derive(Clone, Copy, Debug)]
pub enum Holder {
    /// The app the user clicks in.
    App,
    /// screenyap's overlay, on which the user draws and drags out an area.
    Overlay,
}

/// A user at the desktop, with an app that fills the only monitor.
///
/// Positions are fractions of the monitor, from its top left corner as the user sees it.
pub struct User {
    desktop: Desktop,
    app: App,
}

impl User {
    /// Connects the mouse and the keyboard, and opens the app.
    pub fn sit_down() -> eyre::Result<Self> {
        assert!(
            std::env::var("SCREENYAP_TEST_KEYBOARD").is_ok_and(|may_type| may_type == "1"),
            "every program on this machine that reads keyboards, in any desktop, gets what this \
             types; set SCREENYAP_TEST_KEYBOARD=1 only where nobody works"
        );
        let mut user = Self {
            desktop: Desktop::connect()?,
            app: App::open()?,
        };
        user.desktop.wait_for_app(&mut user.app)?;
        Ok(user)
    }

    /// The monitor's width and height in pixels, as the user sees it.
    pub fn monitor(&self) -> eyre::Result<Size> {
        self.desktop.monitor()
    }

    /// Waits until a recording has started, and answers the desktop's questions before.
    pub fn wait_for_recording(&mut self, daemon: &mut Daemon) -> eyre::Result<()> {
        self.desktop.wait_for_recording(&mut daemon.log)
    }

    /// Waits until the user sees the recording pill right above `bottom`, the middle of the recorded
    /// area's bottom edge.
    pub fn wait_for_pill(&self, bottom: Point) -> eyre::Result<()> {
        self.desktop.wait_for_pill(bottom)
    }

    /// Waits until the overlay gets the next press.
    pub fn wait_for_overlay(&mut self, daemon: &mut Daemon) -> eyre::Result<()> {
        self.desktop
            .wait_for_mouse(Holder::Overlay, &mut daemon.log)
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
        self.wait_for_overlay(daemon)?;
        self.drag([from, to])?;
        // The drawing ends with the drag, so screenyap says so before it says anything about the
        // chord's release.
        daemon.log.wait_for("drawing finished")?;
        self.let_go(chord)?;
        self.desktop.wait_for_mouse(Holder::App, &mut daemon.log)
    }

    /// Drags from the first point, where the mouse is, to the second, with a beep at the start.
    pub fn drag(&mut self, [from, to]: [Point; 2]) -> eyre::Result<()> {
        const STEPS: u32 = 20;
        platform::beep()?;
        self.button(true)?;
        for step in 1..=STEPS {
            let done = f64::from(step) / f64::from(STEPS);
            self.move_to(at(
                from.x + (to.x - from.x) * done,
                from.y + (to.y - from.y) * done,
            ))?;
        }
        self.button(false)
    }

    /// Clicks in the app.
    pub fn click(&mut self, at: Point) -> eyre::Result<()> {
        self.move_to(at)?;
        self.button(true)?;
        self.button(false)?;
        self.app.log.wait_for(platform::RELEASED)?;
        Ok(())
    }

    /// How many clicks the app got since it was opened.
    pub fn clicks_in_the_app(&mut self) -> usize {
        self.app.log.count(platform::PRESSED)
    }

    pub fn move_to(&mut self, at: Point) -> eyre::Result<()> {
        self.desktop.move_to(at)?;
        std::thread::sleep(BEAT);
        Ok(())
    }

    fn button(&mut self, down: bool) -> eyre::Result<()> {
        self.desktop.button(down)?;
        std::thread::sleep(BEAT);
        Ok(())
    }

    fn hold(&mut self, keys: &[Key]) -> eyre::Result<()> {
        keys.iter().try_for_each(|key| self.desktop.key(*key, true))
    }

    fn let_go(&mut self, keys: &[Key]) -> eyre::Result<()> {
        keys.iter()
            .rev()
            .try_for_each(|key| self.desktop.key(*key, false))
    }
}

/// A window with a pattern of light and dark squares, whose program writes what the mouse does to
/// it.
pub struct App {
    pub process: Child,
    pub log: Log,
}

impl App {
    fn open() -> eyre::Result<Self> {
        let mut process = platform::app().stdout(Stdio::piped()).spawn()?;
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
