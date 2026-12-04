//! Linux: an X11 overlay draws, natively or through XWayland, or the optional GNOME Shell
//! extension where GNOME Shell runs it; evdev reads keys, and GStreamer records the ScreenCast
//! portal's stream in a Wayland session and the X server's screen in an X11 session.

mod capture;
mod gnome_shell;
mod input;
mod notify;
mod x11;

use std::sync::atomic::{AtomicBool, Ordering};

use color_eyre::eyre;

pub use capture::Capture;
use capture::Screen;
pub use input::setup;

use crate::drawing::{FinishedDrawing, Tool};
use crate::platform::{CaptureRequest, DesktopEvents, WindowInfo};
use x11::Overlay;

/// The kind of session, which decides where the screen comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Session {
    /// The ScreenCast portal shares the screen, and the overlay draws through XWayland.
    Wayland,
    /// The X server's screen is captured directly, and the overlay draws on it.
    X11,
}

/// The desktop session screenyap runs in.
#[derive(Debug)]
pub struct Desktop {
    session: Session,
    connection: zbus::Connection,
    /// Draws unless the extension does, and owns the clipboard either way.
    overlay: Overlay,
    /// The GNOME Shell extension's interface, on GNOME under Wayland, whether or not GNOME Shell
    /// runs it.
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
        let session = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Session::Wayland
        } else {
            Session::X11
        };
        let connection = zbus::Connection::session().await?;
        let overlay = Overlay::connect(drawings.clone(), session == Session::X11)?;
        // The extension makes up for what Wayland keeps from X11 clients, which an X11 session
        // does not.
        let on_gnome = std::env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|desktops| desktops.split(':').any(|desktop| desktop == "GNOME"));
        let extension = if session == Session::Wayland && on_gnome {
            Some(gnome_shell::Extension::connect(&connection, drawings).await?)
        } else {
            None
        };
        input::spawn(keys)?;
        Ok(Self {
            session,
            connection,
            overlay,
            extension,
            extension_draws: AtomicBool::new(false),
        })
    }

    /// Chooses who draws the next take: the extension when GNOME Shell runs it now, and the
    /// X11 overlay otherwise, so enabling or disabling the extension takes effect at once.
    ///
    /// # Errors
    ///
    /// Returns an error in an X11 session without a compositing manager, where the overlay's
    /// transparent windows would hide the screen.
    pub async fn prepare_take(&self) -> eyre::Result<()> {
        let draws = match &self.extension {
            Some(extension) => extension.is_running().await,
            None => false,
        };
        self.extension_draws.store(draws, Ordering::Release);
        // Checked for each take, since a compositing manager may start after screenyap.
        eyre::ensure!(
            self.session == Session::Wayland || self.overlay.composited().await?,
            "screenyap draws on X11 through a compositing manager, and none is running; turn on \
             the window manager's compositing or start one, such as picom"
        );
        let overlay = if draws {
            "GNOME Shell extension"
        } else {
            "X11"
        };
        tracing::info!(overlay, "this take draws through the {overlay} overlay");
        Ok(())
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

    /// What a window recording records: the focused window where the extension or an X11
    /// session's window manager names it, and otherwise an area the user drags out; `None` when
    /// there is none or the user cancels.
    ///
    /// Wayland keeps the focused window and its position from other clients, so without the
    /// extension the area is chosen by hand.
    pub async fn window_to_record(&self) -> eyre::Result<Option<WindowInfo>> {
        if let Some(extension) = self.drawing_extension() {
            return extension.focused_window().await;
        }
        if self.session == Session::X11
            && let Some(window) = self.overlay.focused_window().await?
        {
            return Ok(Some(window));
        }
        let area = self.overlay.select_area().await?;
        Ok(area.map(|frame| WindowInfo { frame, title: None }))
    }

    /// Starts recording the screen and the microphone.
    pub async fn start_capture(&self, request: CaptureRequest) -> eyre::Result<Capture> {
        match self.session {
            // The extension works in the compositor's logical coordinates, which the portal uses
            // too.
            Session::Wayland if self.drawing_extension().is_some() => {
                Capture::start(request, Screen::Portal { monitors: None }).await
            }
            Session::Wayland => {
                let monitors = self.overlay.monitors().await?;
                Capture::start(
                    request,
                    Screen::Portal {
                        monitors: Some(&monitors),
                    },
                )
                .await
            }
            Session::X11 => {
                let changes = self.overlay.screen_changes();
                let monitors = self.overlay.monitors().await?;
                let pointer = self.overlay.pointer().await?;
                Capture::start(
                    request,
                    Screen::X11 {
                        monitors: &monitors,
                        pointer,
                        changes,
                    },
                )
                .await
            }
        }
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
