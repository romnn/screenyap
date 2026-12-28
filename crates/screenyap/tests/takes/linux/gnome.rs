//! The mouse in GNOME Shell, and who gets its presses, through the JavaScript that `--unsafe-mode`
//! lets it run.
//!
//! GNOME Shell alone decides who gets a press, and runs a script between two events, so what a
//! script finds is so when it answers.

use std::time::{Duration, Instant};

use color_eyre::eyre;
use indoc::{formatdoc, indoc};
use tokio::runtime::Runtime;

use super::super::daemon::PATIENCE;
use super::super::user::Holder;
use super::super::{Point, Size};

/// The windows of the app and of the portal's dialog, by their class.
const APP: &str = "wev";
const DIALOG: &str = "xdg-desktop-portal-gnome";

/// Finds who gets the next press: `pressed` is its window, if it is one, and `overlay` whether it
/// is screenyap's overlay.
///
/// An actor that has grabbed the mouse gets the press wherever the pointer is.
/// Otherwise the actor under the pointer gets it, but only once GNOME Shell has found it there,
/// which it does for a new actor only when the mouse moves or the windows change.
/// screenyap draws in an actor of its extension, which is the only one to grab the mouse while the
/// overview is closed, and lets an area be dragged out on the only window without a class.
///
/// An actor that keeps its grab but takes no presses loses them for everybody until GNOME Shell
/// frees the grab, some seconds later, so that is an error at once and nothing to wait out.
const HOLDER: &str = indoc! {"
    const grab = global.stage.get_grab_actor();
    if (grab && !grab.reactive)
        throw new Error('an actor that takes no presses keeps the mouse');
    const under = global.stage.get_actor_at_pos(
        imports.gi.Clutter.PickMode.REACTIVE, ...global.get_pointer().slice(0, 2));
    let actor = grab ?? (under?.has_pointer ? under : null);
    while (actor && !actor.meta_window)
        actor = actor.get_parent();
    const pressed = actor?.meta_window;
    const overlay = Boolean(grab) || pressed?.get_wm_class() === null;
"};

pub struct Shell {
    runtime: Runtime,
    bus: zbus::Connection,
}

impl Shell {
    pub fn connect() -> eyre::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let bus = runtime.block_on(
            zbus::connection::Builder::session()
                .method_timeout(PATIENCE)
                .build(),
        )?;
        let shell = Self { runtime, bus };
        shell.eval(indoc! {"
            const {InputDeviceType, get_default_backend} = imports.gi.Clutter;
            global.testMouse ??= get_default_backend().get_default_seat()
                .create_virtual_device(InputDeviceType.POINTER_DEVICE);
            null
        "})?;
        Ok(shell)
    }

    pub fn move_to(&self, Point { x, y }: Point) -> eyre::Result<()> {
        self.eval(&formatdoc! {"
            global.testMouse.notify_absolute_motion(
                global.get_current_time() * 1000, {x} * global.stage.width, {y} * global.stage.height);
            null
        "})?;
        Ok(())
    }

    pub fn button(&self, down: bool) -> eyre::Result<()> {
        let state = u8::from(down);
        self.eval(&format!(
            "global.testMouse.notify_button(global.get_current_time() * 1000, 1, {state}); null"
        ))?;
        Ok(())
    }

    /// The monitor's width and height in pixels.
    pub fn monitor(&self) -> eyre::Result<Size> {
        let size = self.eval(indoc! {"
            const {width, height} = Main.layoutManager.primaryMonitor;
            ({width, height})
        "})?;
        Ok(serde_json::from_str(&size)?)
    }

    /// Waits until the window of the app, the process `pid`, fills the monitor and has the mouse,
    /// and no window has the focus.
    ///
    /// The app of an earlier test has the same class, and its window may not be gone yet.
    /// GNOME starts with its overview, which has the mouse, and gives a new window the focus.
    /// The window key would record a window that has the focus, instead of asking for an area.
    pub fn wait_for_app(&self, pid: u32) -> eyre::Result<()> {
        // All of it is so at once before anything is pressed, and whatever is not so yet is asked
        // for again, also the first move of a new mouse, which loses one of its coordinates.
        self.wait_until(
            "the app fills the monitor and has the mouse, and no window the focus",
            &formatdoc! {"
                {HOLDER}
                const app = global.display.list_all_windows().find(window => window.get_pid() === {pid});
                const middle = {{x: Math.floor(global.stage.width / 2), y: Math.floor(global.stage.height / 2)}};
                const [x, y] = global.get_pointer();
                const ready = app !== undefined && pressed === app && app.is_fullscreen()
                    && !Main.overview.visible && !global.display.focus_window
                    && x === middle.x && y === middle.y;
                if (!ready) {{
                    const now = global.get_current_time();
                    Main.overview.hide();
                    app?.make_fullscreen();
                    global.display.unset_input_focus(now);
                    global.testMouse.notify_absolute_motion(now * 1000, middle.x, middle.y);
                }}
                ready
            "},
        )
    }

    /// Shares the monitor in the dialog that the portal opens before a recording, where the only
    /// monitor is chosen already, and waits until the dialog has left the mouse to the app.
    pub fn share_monitor(&self) -> eyre::Result<()> {
        /// The middle of the button that shares, from the dialog's right and top edge.
        const FROM_RIGHT: u32 = 46;
        const FROM_TOP: u32 = 23;
        self.wait_until(
            "the portal's dialog gets a press on its button",
            &formatdoc! {"
                {HOLDER}
                const dialog = global.display.list_all_windows()
                    .find(window => window.get_wm_class() === '{DIALOG}');
                const frame = dialog?.get_frame_rect();
                const button = frame && {{x: frame.x + frame.width - {FROM_RIGHT}, y: frame.y + {FROM_TOP}}};
                const [x, y] = global.get_pointer();
                const ready = dialog !== undefined && pressed === dialog
                    && x === button.x && y === button.y;
                if (dialog && !ready)
                    global.testMouse.notify_absolute_motion(
                        global.get_current_time() * 1000, button.x, button.y);
                ready
            "},
        )?;
        self.button(true)?;
        self.button(false)?;
        self.wait_for_mouse(Holder::App)
    }

    /// Waits until GNOME Shell gives the next press to `holder`.
    pub fn wait_for_mouse(&self, holder: Holder) -> eyre::Result<()> {
        match holder {
            Holder::App => self.wait_until(
                "the app gets the next press",
                &format!("{HOLDER}pressed?.get_wm_class() === '{APP}'"),
            ),
            Holder::Overlay => self.wait_until(
                "screenyap's overlay gets the next press",
                &format!("{HOLDER}overlay"),
            ),
        }
    }

    /// Asks GNOME Shell again and again until `script` is true, which `waiting_for` puts in words.
    fn wait_until(&self, waiting_for: &str, script: &str) -> eyre::Result<()> {
        let asked = Instant::now();
        while self.eval(script)? != "true" {
            assert!(
                asked.elapsed() < PATIENCE,
                "GNOME Shell never said that {waiting_for}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// Runs `script` in GNOME Shell, and returns its last value as JSON.
    fn eval(&self, script: &str) -> eyre::Result<String> {
        const SHELL: &str = "org.gnome.Shell";
        let reply = self.runtime.block_on(self.bus.call_method(
            Some(SHELL),
            "/org/gnome/Shell",
            Some(SHELL),
            "Eval",
            &script,
        ))?;
        let (ran, value): (bool, String) = reply.body().deserialize()?;
        assert!(ran, "GNOME Shell says {value}, to {script}");
        Ok(value)
    }
}
