//! Records whole takes with the real binary, as a user does: with a keyboard, a mouse and a look
//! at the folder afterwards.
//!
//! They run in the desktops that `scripts/headless-desktop.sh` starts, or on macOS, and need
//! `ffmpeg` and `arec-validate` there.

mod daemon;
mod take;
mod user;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux as platform;
    }
    target_os = "macos" => {
        mod macos;
        use macos as platform;
    }
}

/// A place as fractions of the monitor, or of what is recorded, from the top left corner as the
/// user sees it.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
struct Point {
    x: f64,
    y: f64,
}

const fn at(x: f64, y: f64) -> Point {
    Point { x, y }
}

/// A size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
struct Size {
    width: u32,
    height: u32,
}

mod integration_tests {
    use std::time::{Duration, Instant};

    use color_eyre::eyre;

    use super::daemon::Daemon;
    use super::take::{Drawn, Take, holds_until_cut_off};
    use super::user::{Key, User};
    use super::{Point, Size, at, platform};

    /// Where the drawings are, from one corner to the opposite one.
    ///
    /// None is where it would be in a picture that is turned or mirrored.
    const PEN: [Point; 2] = [at(0.2, 0.3), at(0.5, 0.4)];
    const RECTANGLES: [[Point; 2]; 2] =
        [[at(0.6, 0.55), at(0.8, 0.75)], [at(0.2, 0.6), at(0.4, 0.8)]];

    const CLICK: Point = at(0.5, 0.1);

    /// How long the user waits after the last drawing, so that a slow desktop has shown it.
    const PAUSE: Duration = Duration::from_secs(1);

    const RECORD_WINDOW: [Key; 3] = [Key::Ctrl, Key::Super, Key::W];

    #[test]
    fn a_screen_recording_holds_what_was_drawn() -> eyre::Result<()> {
        let mut user = User::sit_down()?;
        let mut daemon = Daemon::start()?;
        user.double_tap(Key::Alt)?;
        user.wait_for_recording(&mut daemon)?;
        user.wait_for_pill(at(0.5, 1.0))?;

        user.draw(&mut daemon, &[Key::Ctrl], PEN)?;
        for rectangle in RECTANGLES {
            // Shift goes first, so the chord is never the pen's.
            user.draw(&mut daemon, &[Key::Shift, Key::Ctrl], rectangle)?;
        }
        user.click(CLICK)?;
        std::thread::sleep(PAUSE);

        user.double_tap(Key::Alt)?;
        let take = Take::open(daemon.delivered()?)?;
        assert_eq!(user.clicks_in_the_app(), 1);
        let [first, second] = RECTANGLES.map(Drawn::Rectangle);
        take.shows(user.monitor()?, &[Drawn::Pen(PEN), first, second])?;
        let listed: &[Point] = if platform::LISTS_CLICKS {
            &[CLICK]
        } else {
            &[]
        };
        take.lists_clicks(listed);
        Ok(())
    }

    #[test]
    fn a_recording_cut_off_in_the_middle_keeps_what_was_recorded() -> eyre::Result<()> {
        /// What may be missing at the end: a fragment, and on Linux the 3 s that wait for the
        /// microphone (ADR 38).
        const LOST: Duration = Duration::from_secs(5);

        let mut user = User::sit_down()?;
        let mut daemon = Daemon::start()?;
        user.double_tap(Key::Alt)?;
        user.wait_for_recording(&mut daemon)?;
        let started = Instant::now();
        user.draw(&mut daemon, &[Key::Ctrl], PEN)?;
        std::thread::sleep(LOST + PAUSE);
        let recorded = started.elapsed();
        let folder = daemon.killed_and_started_again()?;
        holds_until_cut_off(&folder, recorded.saturating_sub(LOST), &Drawn::Pen(PEN))
    }

    #[test]
    fn an_area_recording_holds_the_area_dragged_out() -> eyre::Result<()> {
        // Half as wide and half as high as the monitor, and not in its middle.
        const AREA: [Point; 2] = [at(0.125, 0.25), at(0.625, 0.75)];
        // Far enough from the edges that the picture around it has it in its middle.
        const RECTANGLE: [Point; 2] = [at(0.4, 0.55), at(0.6, 0.75)];
        let [corner, _] = AREA;
        let on_the_monitor =
            |in_area: Point| at(corner.x + in_area.x / 2.0, corner.y + in_area.y / 2.0);

        let mut user = User::sit_down()?;
        let mut daemon = Daemon::start()?;
        user.move_to(corner)?;
        user.press_together(&RECORD_WINDOW)?;
        user.wait_for_overlay(&mut daemon)?;
        // A click with an unsteady hand chooses nothing.
        user.drag([corner, at(corner.x + 0.002, corner.y + 0.002)])?;
        user.move_to(corner)?;
        user.drag(AREA)?;
        user.wait_for_recording(&mut daemon)?;
        user.wait_for_pill(on_the_monitor(at(0.5, 1.0)))?;

        user.draw(&mut daemon, &[Key::Ctrl], PEN.map(on_the_monitor))?;
        let chord = [Key::Shift, Key::Ctrl];
        user.draw(&mut daemon, &chord, RECTANGLE.map(on_the_monitor))?;
        std::thread::sleep(PAUSE);

        user.press_together(&RECORD_WINDOW)?;
        let take = Take::open(daemon.delivered()?)?;
        assert_eq!(user.clicks_in_the_app(), 0);
        take.lists_clicks(&[]);
        let Size { width, height } = user.monitor()?;
        let half = Size {
            width: width / 2,
            height: height / 2,
        };
        take.shows(half, &[Drawn::Pen(PEN), Drawn::Rectangle(RECTANGLE)])
    }
}
