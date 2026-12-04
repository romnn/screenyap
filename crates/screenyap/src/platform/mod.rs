//! Everything that differs per platform, behind one API.
//!
//! Each platform module provides a [`Desktop`], which owns the overlay, the global keys, the
//! clipboard and notifications, a [`Capture`] of one recording, and [`setup`], which grants
//! screenyap what it needs to read global keys.
//! They have the same signatures on every platform.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::drawing::FinishedDrawing;
use crate::geometry::Rect;
use crate::keys::KeyEvent;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux as imp;
    }
    target_os = "macos" => {
        mod macos;
        use macos as imp;
    }
}

pub use imp::{Capture, Desktop, setup};

/// The frame rate of every recording.
pub const FRAMES_PER_SECOND: u32 = 60;

/// The longest edge of the recorded video in pixels; larger captures are scaled down.
pub const MAX_LONG_EDGE: u32 = 2560;

/// Where the desktop sends what it observes.
///
/// Keys and drawings come from different sources with no order between them, so each has its
/// own channel.
/// Neither is bounded, so a busy daemon never stalls a keyboard or the overlay.
#[derive(Debug)]
pub struct DesktopEvents {
    /// Every key edge of every keyboard, in order.
    pub keys: mpsc::UnboundedSender<KeyEvent>,
    /// Every drawing the overlay finishes, in order.
    ///
    /// [`Desktop::set_tool`] with `None` is a barrier: when it returns, every drawing finished
    /// before it has been sent here or is in its return value.
    pub drawings: mpsc::UnboundedSender<FinishedDrawing>,
}

/// The window, or the area standing in for it, that a window recording records.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    /// The area in desktop coordinates.
    pub frame: Rect,
    /// The window's title, where the desktop names the window.
    pub title: Option<String>,
}

/// What a capture records and where it writes.
#[derive(Clone, Debug)]
pub struct CaptureRequest {
    /// The file the video is written to.
    pub video: PathBuf,
    /// The part of the desktop to record, in desktop coordinates; the whole monitor if `None`.
    pub region: Option<Rect>,
}

/// A finished capture.
#[derive(Clone, Copy, Debug)]
pub struct CaptureSummary {
    pub duration: Duration,
}
