//! The mouse in GNOME Shell, through the JavaScript that `--unsafe-mode` lets it run.

use std::time::{Duration, Instant};

use color_eyre::eyre;
use indoc::{formatdoc, indoc};
use tokio::runtime::Runtime;

use super::super::daemon::{Log, PATIENCE};
use super::super::{Point, Size, at};
use super::Compositor;

/// The windows of the app and of the portal's dialog, by their class.
const APP: &str = "wev";
const DIALOG: &str = "xdg-desktop-portal-gnome";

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
        // The first move of a new mouse loses one of its coordinates.
        shell.move_to(at(0.9, 0.9))?;
        Ok(shell)
    }

    /// The class of the window that would get the next press, if a window would.
    fn next_press(&self) -> eyre::Result<Option<String>> {
        let class = self.eval(indoc! {"
            const [x, y] = global.get_pointer();
            let actor = global.stage.get_actor_at_pos(imports.gi.Clutter.PickMode.REACTIVE, x, y);
            while (actor && !actor.meta_window)
                actor = actor.get_parent();
            actor?.meta_window.get_wm_class() ?? null
        "})?;
        Ok(serde_json::from_str(&class)?)
    }

    fn wait_for_press_on(&self, class: &str) -> eyre::Result<()> {
        wait_until(|| Ok(self.next_press()?.as_deref() == Some(class)))
    }

    /// Moves the mouse to the button that shares the monitor, if the portal's dialog is open.
    fn point_at_share_button(&self) -> eyre::Result<()> {
        /// The button's middle, from the dialog's right and top edge.
        const INSET: (u32, u32) = (46, 23);
        let (right, top) = INSET;
        let button = self.eval(&formatdoc! {"
            const dialog = global.display.list_all_windows()
                .find(window => window.get_wm_class() === '{DIALOG}');
            const frame = dialog?.get_frame_rect();
            frame ? {{
                x: (frame.x + frame.width - {right}) / global.stage.width,
                y: (frame.y + {top}) / global.stage.height,
            }} : null
        "})?;
        match serde_json::from_str(&button)? {
            Some(button) => self.move_to(button),
            None => Ok(()),
        }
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
        assert!(ran, "GNOME Shell failed to run {script}: {value}");
        Ok(value)
    }
}

impl Compositor for Shell {
    fn move_to(&self, Point { x, y }: Point) -> eyre::Result<()> {
        self.eval(&formatdoc! {"
            global.testMouse.notify_absolute_motion(
                global.get_current_time() * 1000, {x} * global.stage.width, {y} * global.stage.height);
            null
        "})?;
        Ok(())
    }

    fn button(&self, down: bool) -> eyre::Result<()> {
        let state = u8::from(down);
        self.eval(&format!(
            "global.testMouse.notify_button(global.get_current_time() * 1000, 1, {state}); null"
        ))?;
        Ok(())
    }

    fn monitor(&self) -> eyre::Result<Size> {
        let size = self.eval(indoc! {"
            const {width, height} = Main.layoutManager.primaryMonitor;
            ({width, height})
        "})?;
        Ok(serde_json::from_str(&size)?)
    }

    fn wait_for_app(&self, app: &mut Log) -> eyre::Result<()> {
        // From here on, the window of an app that was closed before is gone.
        app.wait_for("xdg_surface] configure")?;
        let window = formatdoc! {"
            global.get_window_actors()
                .find(actor => actor.mapped && actor.meta_window.get_wm_class() === '{APP}')
                ?.meta_window
        "};
        // GNOME starts with its overview, which has the mouse and closes with an animation.
        wait_until(|| {
            self.eval("Main.overview.hide(); null")?;
            self.eval(&format!("{window}?.make_fullscreen(); null"))?;
            let ready = format!("({window}?.is_fullscreen() ?? false) && !Main.overview.visible");
            Ok(self.eval(&ready)? == "true")
        })?;
        // The window key would record a window that has the focus, instead of asking for an area.
        self.eval("global.display.unset_input_focus(global.get_current_time()); null")?;
        self.move_to(at(0.5, 0.5))?;
        self.wait_for_press_on(APP)
    }

    /// Shares the monitor in the portal's dialog, where the only one is chosen already.
    fn wait_for_recording(&self, daemon: &mut Log) -> eyre::Result<()> {
        wait_until(|| {
            self.point_at_share_button()?;
            Ok(self.next_press()?.as_deref() == Some(DIALOG))
        })?;
        self.button(true)?;
        self.button(false)?;
        self.wait_for_press_on(APP)?;
        daemon.wait_for("recording started")?;
        Ok(())
    }

    fn wait_for_overlay(&self, _daemon: &mut Log) -> eyre::Result<()> {
        wait_until(|| Ok(self.next_press()?.as_deref() != Some(APP)))
    }

    fn wait_for_drawing(&self, daemon: &mut Log, _app: &mut Log) -> eyre::Result<()> {
        daemon.wait_for("drawing finished")?;
        self.wait_for_press_on(APP)
    }
}

/// Asks again and again until something is so.
fn wait_until(is_so: impl Fn() -> eyre::Result<bool>) -> eyre::Result<()> {
    let asked = Instant::now();
    while !is_so()? {
        assert!(asked.elapsed() < PATIENCE, "GNOME Shell never got there");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
