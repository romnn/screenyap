//! Whoever draws in this session, behind one API.

use std::sync::atomic::{AtomicBool, Ordering};

use color_eyre::eyre;

use super::{Region, gnome_shell, wayland, x11};
use crate::drawing::{FinishedDrawing, Tool};

/// The overlay this session has.
#[derive(Debug)]
pub enum Overlays {
    /// An X11 session, whose X server puts the overlay above every window.
    X11(x11::Overlay),
    /// A Wayland session whose compositor offers the layer shell, which puts the overlay above
    /// every window.
    Layers(wayland::Overlay),
    /// Any other Wayland session, which is GNOME's.
    XWayland {
        /// Draws unless the extension does, and lets the user drag out an area and owns the
        /// clipboard either way.
        x11: x11::Overlay,
        /// The GNOME Shell extension's interface, on GNOME, whether or not GNOME Shell runs it.
        extension: Option<gnome_shell::Extension>,
        /// Whether the extension draws the current take, as `Desktop::prepare_take` chose.
        extension_draws: AtomicBool,
    },
}

/// Whoever draws the current take.
pub enum Drawer<'a> {
    X11(&'a x11::Overlay),
    Layers(&'a wayland::Overlay),
    Extension(&'a gnome_shell::Extension),
}

impl Overlays {
    pub fn drawer(&self) -> Drawer<'_> {
        match self {
            Self::X11(x11) => Drawer::X11(x11),
            Self::Layers(overlay) => Drawer::Layers(overlay),
            Self::XWayland {
                x11,
                extension,
                extension_draws,
            } => match extension {
                Some(extension) if extension_draws.load(Ordering::Acquire) => {
                    Drawer::Extension(extension)
                }
                _ => Drawer::X11(x11),
            },
        }
    }

    /// Hands the pointer to the overlay with `tool`, or back to the apps with `None`, and
    /// returns the drawing this finished, if one was in progress.
    ///
    /// The extension reports every drawing through its signal instead, so with it this returns
    /// `None`, and its signal can still be on its way when this returns.
    pub async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        match self.drawer() {
            Drawer::X11(x11) => x11.set_tool(tool).await,
            Drawer::Layers(overlay) => overlay.set_tool(tool).await,
            Drawer::Extension(extension) => extension.set_tool(tool).await.map(|()| None),
        }
    }

    /// Goes on with `tool` in place of the one in use, also in a drag in progress.
    pub async fn grow_tool(&self, tool: Tool) {
        let grown = match self.drawer() {
            Drawer::X11(x11) => x11.grow_tool(tool),
            Drawer::Layers(overlay) => overlay.grow_tool(tool),
            Drawer::Extension(extension) => extension.grow_tool(tool).await,
        };
        if let Err(err) = grown {
            tracing::warn!(?err, "failed to switch the drawing tool");
        }
    }

    /// Lets tool chords reach whoever draws, or puts the tool in use away, with a drag in progress
    /// finished where it is, and returns the drawing that made; the extension's drawings are all
    /// sent by then.
    ///
    /// Only the X11 overlay takes the pointer without having been given a tool, so only it needs
    /// arming.
    pub async fn set_armed(&self, armed: bool) -> eyre::Result<Option<FinishedDrawing>> {
        match self.drawer() {
            Drawer::X11(x11) => x11.set_armed(armed).await,
            _ if armed => Ok(None),
            Drawer::Layers(overlay) => overlay.set_tool(None).await,
            Drawer::Extension(extension) => extension.finish_drawing().await.map(|()| None),
        }
    }

    /// Hides the ink and the recording pill without forgetting them, or shows them again.
    pub async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        match self.drawer() {
            Drawer::X11(x11) => x11.set_hidden(hidden).await,
            Drawer::Layers(overlay) => overlay.set_hidden(hidden).await,
            Drawer::Extension(extension) => extension.set_hidden(hidden).await,
        }
    }

    /// Updates the time on the recording pill; the extension times its own.
    pub fn tick(&self) -> eyre::Result<()> {
        match self.drawer() {
            Drawer::X11(x11) => x11.tick(),
            Drawer::Layers(overlay) => overlay.tick(),
            Drawer::Extension(_) => Ok(()),
        }
    }

    /// Removes the recording pill once the recording stops, and leaves the drawings.
    pub async fn hide_pill(&self) -> eyre::Result<()> {
        match self.drawer() {
            Drawer::X11(x11) => x11.hide_pill(),
            Drawer::Layers(overlay) => overlay.hide_pill(),
            Drawer::Extension(extension) => extension.hide_pill().await,
        }
    }

    /// Removes the overlay and every drawing on it.
    pub async fn end(&self) -> eyre::Result<()> {
        match self.drawer() {
            Drawer::X11(x11) => x11.end(),
            Drawer::Layers(overlay) => overlay.end(),
            Drawer::Extension(extension) => extension.end_overlay().await,
        }
    }

    /// Lets the user drag out an area of the desktop on the dimmed screen; `None` when they
    /// cancel.
    pub async fn select_area(&self) -> eyre::Result<Option<Region>> {
        match self {
            Self::X11(x11) | Self::XWayland { x11, .. } => {
                Ok(x11.select_area().await?.map(Region::OnX))
            }
            Self::Layers(overlay) => Ok(overlay.select_area().await?.map(Region::Logical)),
        }
    }

    /// Ends the selection of an area, if one is going on.
    pub fn cancel_selection(&self) -> eyre::Result<()> {
        match self {
            Self::X11(x11) | Self::XWayland { x11, .. } => x11.cancel_selection(),
            Self::Layers(overlay) => overlay.cancel_selection(),
        }
    }

    /// Resolves when the overlay can no longer draw, with the reason.
    pub async fn stopped(&self) -> String {
        match self {
            Self::X11(x11) | Self::XWayland { x11, .. } => x11.stopped().await,
            Self::Layers(overlay) => overlay.stopped().await,
        }
    }

    /// Puts `text` on the clipboard.
    pub async fn copy(&self, text: &str) -> eyre::Result<()> {
        match self {
            Self::X11(x11) | Self::XWayland { x11, .. } => x11.copy(text).await,
            Self::Layers(_) => wayland::copy(text).await,
        }
    }
}
