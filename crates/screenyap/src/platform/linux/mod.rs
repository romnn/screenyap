//! Linux: an X11 overlay draws, natively or through XWayland, or the optional GNOME Shell
//! extension where GNOME Shell runs it; evdev reads keys, and GStreamer records the ScreenCast
//! portal's stream.

mod capture;
mod gnome_shell;
mod input;
mod notify;
mod x11;

use std::sync::atomic::{AtomicBool, Ordering};

use color_eyre::eyre;

pub use capture::Capture;
pub use input::setup;

use crate::drawing::{FinishedDrawing, Tool};
use crate::platform::{CaptureRequest, DesktopEvents, WindowInfo};
use x11::Overlay;

/// The desktop session screenyap runs in.
#[derive(Debug)]
pub struct Desktop {
    connection: zbus::Connection,
    /// Draws unless the extension does, and owns the clipboard either way.
    overlay: Overlay,
    /// The GNOME Shell extension's interface, on GNOME, whether or not GNOME Shell runs it.
    extension: Option<gnome_shell::Extension>,
    /// Whether the extension draws the current take, as [`Desktop::prepare_take`] chose.
    extension_draws: AtomicBool,
}

impl Desktop {
    /// Connects to the desktop and starts sending its keys and drawings to `events`.
    ///
    /// # Errors
    ///
    /// Returns an error when the session is not supported, there is no X server to draw on, or
    /// no keyboard can be read.
    pub async fn connect(events: DesktopEvents) -> eyre::Result<Self> {
        let DesktopEvents { keys, drawings } = events;
        gstreamer::init()?;
        eyre::ensure!(
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
            "screenyap records Wayland sessions so far; X11 sessions are planned"
        );
        let connection = zbus::Connection::session().await?;
        let overlay = Overlay::connect(drawings.clone())?;
        let on_gnome = std::env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|desktops| desktops.split(':').any(|desktop| desktop == "GNOME"));
        let extension = if on_gnome {
            Some(gnome_shell::Extension::connect(&connection, drawings).await?)
        } else {
            None
        };
        input::spawn(keys)?;
        Ok(Self {
            connection,
            overlay,
            extension,
            extension_draws: AtomicBool::new(false),
        })
    }

    /// Chooses who draws the next take: the extension when GNOME Shell runs it now, and the
    /// X11 overlay otherwise, so enabling or disabling the extension takes effect at once.
    pub async fn prepare_take(&self) {
        let draws = match &self.extension {
            Some(extension) => extension.is_running().await,
            None => false,
        };
        self.extension_draws.store(draws, Ordering::Release);
        let overlay = if draws {
            "GNOME Shell extension"
        } else {
            "X11"
        };
        tracing::info!(overlay, "this take draws through the {overlay} overlay");
    }

    /// The extension, if it draws the current take.
    fn drawing_extension(&self) -> Option<&gnome_shell::Extension> {
        self.extension
            .as_ref()
            .filter(|_| self.extension_draws.load(Ordering::Acquire))
    }

    /// Shows the overlay for a recording.
    pub async fn begin_overlay(&self, capture: &Capture) -> eyre::Result<()> {
        match self.drawing_extension() {
            Some(extension) => extension.begin_overlay().await,
            None => self.overlay.begin(capture.overlay_scale()),
        }
    }

    /// Removes the overlay and every drawing on it.
    pub async fn end_overlay(&self) -> eyre::Result<()> {
        match self.drawing_extension() {
            Some(extension) => extension.end_overlay().await,
            None => self.overlay.end(),
        }
    }

    /// Hands the pointer to the overlay with `tool`, or back to the apps with `None`, and
    /// returns the drawing this finished, if one was in progress.
    ///
    /// The extension reports every drawing through its signal instead, so with it this returns
    /// `None`, and its signal can still be on its way when this returns.
    pub async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        match self.drawing_extension() {
            Some(extension) => extension.set_tool(tool).await.map(|()| None),
            None => self.overlay.set_tool(tool).await,
        }
    }

    /// What a window recording records: the focused window where the extension names it, and
    /// otherwise an area the user drags out; `None` when there is none or the user cancels.
    ///
    /// Wayland keeps the focused window and its position from other clients, so without the
    /// extension the area is chosen by hand.
    pub async fn window_to_record(&self) -> eyre::Result<Option<WindowInfo>> {
        if let Some(extension) = self.drawing_extension() {
            return extension.focused_window().await;
        }
        let area = self.overlay.select_area().await?;
        Ok(area.map(|frame| WindowInfo { frame, title: None }))
    }

    /// Starts recording the screen and the microphone.
    pub async fn start_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        // The extension works in the compositor's logical coordinates, which the portal uses too.
        let monitors = match self.drawing_extension() {
            Some(_) => None,
            None => Some(self.overlay.monitors().await?),
        };
        Capture::start(request, monitors.as_deref()).await
    }

    /// Resolves when the overlay can no longer draw, with the reason.
    pub async fn overlay_stopped(&self) -> String {
        self.overlay.stopped().await
    }

    /// Puts `text` on the clipboard.
    pub async fn copy_to_clipboard(&self, text: &str) -> eyre::Result<()> {
        self.overlay.copy(text).await
    }

    /// Shows a desktop notification.
    pub async fn notify(&self, summary: &str, body: &str) -> eyre::Result<()> {
        notify::send(&self.connection, summary, body).await
    }
}
