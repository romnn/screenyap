//! The mouse in GNOME Shell, through the JavaScript that `--unsafe-mode` lets it run.

use std::time::{Duration, Instant};

use color_eyre::eyre;
use indoc::formatdoc;

use super::super::daemon::{Log, PATIENCE};
use super::super::{Point, Size, at};
use super::{Compositor, ENTERED, LEFT};

pub struct Shell {
    runtime: tokio::runtime::Runtime,
    bus: zbus::Connection,
}

impl Shell {
    pub fn connect() -> eyre::Result<Self> {
        let runtime = tokio::runtime::Runtime::new()?;
        let shell = Self {
            bus: runtime.block_on(zbus::Connection::session())?,
            runtime,
        };
        // The first move of a new mouse loses one of its coordinates.
        shell.eval(
            "const {InputDeviceType, get_default_backend} = imports.gi.Clutter;
            global.testMouse ??= get_default_backend().get_default_seat()
                .create_virtual_device(InputDeviceType.POINTER_DEVICE);
            null",
        )?;
        shell.move_to(at(0.9, 0.9))?;
        Ok(shell)
    }

    /// Where the button is that shares the monitor, once the portal's dialog is open.
    fn share_button(&self) -> eyre::Result<Point> {
        let button = self.wait_for(
            "const dialog = global.display.list_all_windows()
                .find(window => window.get_wm_class() === 'xdg-desktop-portal-gnome');
            const {x, y, width} = dialog?.get_frame_rect() ?? {};
            width ? {
                x: (x + width - 46) / global.stage.width,
                y: (y + 23) / global.stage.height,
            } : null",
        )?;
        Ok(serde_json::from_str(&button)?)
    }

    /// Runs `script` until it finds something.
    fn wait_for(&self, script: &str) -> eyre::Result<String> {
        let asked = Instant::now();
        loop {
            let found = self.eval(script)?;
            if found != "null" {
                return Ok(found);
            }
            assert!(
                asked.elapsed() < PATIENCE,
                "GNOME Shell never finds {script}"
            );
            std::thread::sleep(Duration::from_millis(100));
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

    /// The window keeps no focus, since the window key would record it instead of an area.
    fn fill_monitor(&self) -> eyre::Result<()> {
        self.wait_for("global.display.list_all_windows().length || null")?;
        // GNOME starts with its overview, which has the mouse and closes with an animation.
        self.wait_for("Main.overview.hide(); Main.overview.visible ? null : true")?;
        self.eval(
            "global.display.list_all_windows().forEach(window => window.make_fullscreen());
            global.display.unset_input_focus(global.get_current_time());
            null",
        )?;
        Ok(())
    }

    /// Presses the button in the dialog's top right corner, since the only monitor is chosen already.
    fn share_monitor(&self, app: &mut Log) -> eyre::Result<()> {
        // Until the dialog shows, a press there would be the app's.
        self.move_to(self.share_button()?)?;
        app.wait_for(LEFT)?;
        self.move_to(self.share_button()?)?;
        self.button(true)?;
        self.button(false)?;
        app.wait_for(ENTERED)?;
        Ok(())
    }

    fn monitor(&self) -> eyre::Result<Size> {
        let size = self.eval(
            "const {width, height} = Main.layoutManager.primaryMonitor;
            [width, height]",
        )?;
        let (width, height) = serde_json::from_str(&size)?;
        Ok(Size { width, height })
    }
}
