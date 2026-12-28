//! The mouse in GNOME Shell, through the JavaScript that `--unsafe-mode` lets it run.

use std::time::{Duration, Instant};

use color_eyre::eyre;
use indoc::formatdoc;

use super::super::{Point, Size, at};
use super::Compositor;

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
        shell.eval(
            "const {InputDeviceType, get_default_backend} = imports.gi.Clutter;
            global.testMouse ??= get_default_backend().get_default_seat()
                .create_virtual_device(InputDeviceType.POINTER_DEVICE);
            Main.overview.hide();
            null",
        )?;
        Ok(shell)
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
        let opened = Instant::now();
        while self.eval("global.display.list_all_windows().length")? == "0" {
            assert!(
                opened.elapsed() < Duration::from_secs(30),
                "the app has no window"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        self.eval(
            "global.display.list_all_windows().forEach(window => window.make_fullscreen());
            global.display.unset_input_focus(global.get_current_time());
            null",
        )?;
        Ok(())
    }

    fn share_monitor(&self) -> eyre::Result<()> {
        std::thread::sleep(Duration::from_secs(4));
        eprintln!("{}", self.eval("global.get_window_actors().map(a => a.meta_window).map(w => [w.get_title(), w.get_wm_class(), w.get_frame_rect().x, w.get_frame_rect().y, w.get_frame_rect().width, w.get_frame_rect().height])")?);
        let _ = at(0.0, 0.0);
        eyre::bail!("todo")
    }

    fn monitor(&self) -> eyre::Result<Size> {
        let size = self.eval(
            "const {width, height, geometry_scale} = Main.layoutManager.primaryMonitor;
            [width, height]",
        )?;
        let (width, height) = serde_json::from_str(&size)?;
        Ok(Size { width, height })
    }
}
