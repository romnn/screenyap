//! The mouse in Sway, through the compositor's virtual pointers.

use std::process::Command;

use color_eyre::eyre;
use smithay_client_toolkit::reexports::client::globals::{GlobalListContents, registry_queue_init};
use smithay_client_toolkit::reexports::client::protocol::wl_pointer::ButtonState;
use smithay_client_toolkit::reexports::client::protocol::wl_registry::{self, WlRegistry};
use smithay_client_toolkit::reexports::client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
};
use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use smithay_client_toolkit::reexports::protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

use super::super::daemon::Log;
use super::super::{Point, Size, at};
use super::Compositor;

const PRIMARY_BUTTON: u32 = 0x110;

/// What the app writes when the mouse comes to it.
const ENTERED: &str = "wl_pointer] enter:";

pub struct Sway {
    connection: Connection,
    pointer: ZwlrVirtualPointerV1,
}

impl Sway {
    pub fn connect() -> eyre::Result<Self> {
        let connection = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<Deaf>(&connection)?;
        let queue = queue.handle();
        let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&queue, 1..=1, ())?;
        Ok(Self {
            pointer: pointers.create_virtual_pointer(None, &queue, ()),
            connection,
        })
    }

    fn act(&self) -> eyre::Result<()> {
        self.pointer.frame();
        self.connection.flush()?;
        Ok(())
    }
}

impl Compositor for Sway {
    fn move_to(&self, Point { x, y }: Point) -> eyre::Result<()> {
        /// What a position is given out of.
        const WHOLE: u32 = 10_000;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a fraction of a small whole number"
        )]
        let part = |fraction: f64| (fraction * f64::from(WHOLE)).round() as u32;
        self.pointer
            .motion_absolute(0, part(x), part(y), WHOLE, WHOLE);
        self.act()
    }

    fn button(&self, down: bool) -> eyre::Result<()> {
        let state = if down {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        self.pointer.button(0, PRIMARY_BUTTON, state);
        self.act()
    }

    fn monitor(&self) -> eyre::Result<Size> {
        #[derive(serde::Deserialize)]
        struct Output {
            scale: f64,
            rect: Rect,
        }
        #[derive(serde::Deserialize)]
        struct Rect {
            width: f64,
            height: f64,
        }

        let outputs = Command::new("swaymsg")
            .args(["-t", "get_outputs"])
            .output()?;
        let [Output { scale, rect }] = serde_json::from_slice(&outputs.stdout)?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a monitor's size is a small whole number"
        )]
        let pixels = |length: f64| (length * scale).round() as u32;
        Ok(Size {
            width: pixels(rect.width),
            height: pixels(rect.height),
        })
    }

    /// Sway gives its only window the whole monitor.
    fn wait_for_app(&self, app: &mut Log) -> eyre::Result<()> {
        self.move_to(at(0.5, 0.5))?;
        app.wait_for(ENTERED)?;
        Ok(())
    }

    /// The portal shares the only monitor without asking.
    fn wait_for_recording(&self, daemon: &mut Log) -> eyre::Result<()> {
        daemon.wait_for("recording started")?;
        Ok(())
    }

    fn wait_for_overlay(&self, daemon: &mut Log) -> eyre::Result<()> {
        daemon.wait_for("the overlay has the pointer")?;
        Ok(())
    }

    fn wait_for_drawing(&self, daemon: &mut Log, app: &mut Log) -> eyre::Result<()> {
        daemon.wait_for("drawing finished")?;
        app.wait_for(ENTERED)?;
        Ok(())
    }
}

/// Receives what the compositor tells the mouse, which is nothing it needs.
struct Deaf;

delegate_noop!(Deaf: ZwlrVirtualPointerManagerV1);
delegate_noop!(Deaf: ZwlrVirtualPointerV1);

impl Dispatch<WlRegistry, GlobalListContents> for Deaf {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
