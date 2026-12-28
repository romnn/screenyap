//! Records whole takes with the real binary, as a user does: with a keyboard, a mouse and a look
//! at the folder afterwards.
//!
//! They run in a desktop of their own, such as the one `scripts/sway-desktop.sh` starts, and need
//! `ffmpeg` and `arec-validate` there.
#![cfg(target_os = "linux")]

mod daemon;
mod sway;
mod take;

mod integration_tests {
    use std::time::Duration;

    use color_eyre::eyre;

    use super::daemon::Daemon;
    use super::sway::{Key, User};
    use super::take::{Drawn, Take};

    /// A stroke from the first point to the second, as fractions of the monitor, whose middle and
    /// corners tell a picture that is turned, mirrored or moved from the right one.
    const PEN: [(f64, f64); 2] = [(0.2, 0.3), (0.5, 0.4)];
    const RECTANGLE: [(f64, f64); 2] = [(0.6, 0.55), (0.9, 0.8)];

    /// How long the desktop goes on after the last drawing, which the video shows too.
    const TAIL: Duration = Duration::from_secs(1);

    #[test]
    fn a_screen_recording_holds_what_was_drawn() -> eyre::Result<()> {
        let mut user = User::sit_down()?;
        let mut daemon = Daemon::start()?;
        user.double_tap(Key::Alt)?;
        daemon.wait_for("recording started")?;

        user.draw(&mut daemon, &[Key::Ctrl], PEN)?;
        // Shift goes first, so the chord is never the pen's.
        user.draw(&mut daemon, &[Key::Shift, Key::Ctrl], RECTANGLE)?;
        user.click((0.4, 0.7))?;
        std::thread::sleep(TAIL);

        user.double_tap(Key::Alt)?;
        let take = Take::open(daemon.delivered()?)?;
        assert_eq!(user.clicks_in_the_app(), 1);
        let drawings = [Drawn::Pen(PEN), Drawn::Rectangle(RECTANGLE)];
        take.shows(User::monitor()?, &drawings)
    }

    #[test]
    fn an_area_recording_holds_the_area_dragged_out() -> eyre::Result<()> {
        // The area is the middle of the monitor, half as wide and half as high.
        const AREA: [(f64, f64); 2] = [(0.25, 0.25), (0.75, 0.75)];
        let in_area = PEN.map(|(x, y)| (0.25 + x / 2.0, 0.25 + y / 2.0));

        let mut user = User::sit_down()?;
        let mut daemon = Daemon::start()?;
        user.press_together(&[Key::Ctrl, Key::Super, Key::W])?;
        daemon.wait_for("the overlay has the pointer")?;
        // A click chooses nothing.
        user.click((0.4, 0.6))?;
        user.drag(AREA)?;
        daemon.wait_for("recording started")?;

        user.draw(&mut daemon, &[Key::Ctrl], in_area)?;
        std::thread::sleep(TAIL);

        user.press_together(&[Key::Ctrl, Key::Super, Key::W])?;
        let take = Take::open(daemon.delivered()?)?;
        let (width, height) = User::monitor()?;
        take.shows((width / 2, height / 2), &[Drawn::Pen(PEN)])
    }
}
