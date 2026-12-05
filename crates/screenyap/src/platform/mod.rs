//! Everything that differs per platform, behind one API.
//!
//! Each platform module provides a [`Desktop`], which owns the overlay, the global keys, the
//! clipboard and notifications, a [`Capture`] of one recording, [`setup`], which grants
//! screenyap what it needs to read global keys, and [`play`], which plays a chime.
//! They have the same signatures on every platform.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::drawing::FinishedDrawing;
use crate::geometry::Rect;
use crate::keys::RecordingKind;

mod placement;
mod timing;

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

pub use imp::{Capture, Desktop, block_on, play, setup};

/// The frame rate of every recording.
pub const FRAMES_PER_SECOND: u32 = 60;

/// The longest edge of the recorded video in pixels; larger captures are scaled down.
pub const MAX_LONG_EDGE: u32 = 2560;

/// How [`setup`] lets screenyap read the keyboards on Linux.
///
/// macOS has one way, the Accessibility permission, and ignores this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum KeyboardAccess {
    /// A udev rule that gives keyboards to whoever is logged in at the computer, at once.
    #[default]
    UdevRule,
    /// Membership in the `input` group, which covers every input device and every session,
    /// SSH included, from the next login.
    InputGroup,
}

/// Where the desktop sends what the user does.
///
/// The desktop runs the key tracker in its own input path, so the tool in use changes in the
/// order the keys and the pointer arrive, and reports only what the daemon acts on.
/// Neither channel is bounded, so a busy daemon never stalls the input path or the overlay.
#[derive(Debug)]
pub struct DesktopEvents {
    /// A recording or hiding chord went down, in the order the keys were pressed.
    pub toggles: mpsc::UnboundedSender<Toggle>,
    /// Every drawing the overlay finishes, in order.
    ///
    /// [`Desktop::end_drawing`] is a barrier: when it returns, every drawing finished before it
    /// has been sent here.
    pub drawings: mpsc::UnboundedSender<FinishedDrawing>,
}

/// What a chord asks the daemon to toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    /// Start a recording of this kind, or stop the running one.
    Recording(RecordingKind),
    /// Hide everything screenyap draws during the recording, or show it again.
    Hidden,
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
    /// Whether the start chime plays once the screen to record is settled, just before the
    /// capture starts and the microphone opens.
    pub chime: bool,
}

/// A finished capture.
#[derive(Clone, Copy, Debug)]
pub struct CaptureSummary {
    pub duration: Duration,
}
