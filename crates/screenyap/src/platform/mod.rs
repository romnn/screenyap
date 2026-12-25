//! Everything that differs per platform, behind one API.
//!
//! Each platform module provides a [`Desktop`], which owns the overlay, the global keys, the
//! clipboard and notifications, a [`Capture`] of one recording, [`setup`], which grants
//! screenyap what it needs to read global keys, and [`play`], which plays a chime.
//! They have the same signatures on every platform.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::clock::MonotonicTime;
use crate::drawing::FinishedDrawing;
use crate::geometry::{Point, Rect};
use crate::keys::Toggle;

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

pub use imp::{Capture, Desktop, Muted, block_on, play, read_frames, setup};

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
    /// A click on the recording indicator asked to stop the take it was shown for.
    pub stops: mpsc::UnboundedSender<TakeId>,
    /// Every press of a pointer button that reached the apps, in order; presses that draw are
    /// not clicks.
    pub clicks: mpsc::UnboundedSender<Click>,
}

/// A press of a pointer button that reached the apps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    pub at: MonotonicTime,
    /// Where the pointer was, in logical desktop coordinates.
    pub position: ClickPosition,
}

/// Where a click was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickPosition {
    pub point: Point,
    /// Whether the point is the press's own, rather than the pointer's, read just after it.
    pub exact: bool,
}

/// Names one recording, so a click on its indicator can never stop a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TakeId(pub u64);

/// The window, or the area standing in for it, that a window recording records.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    /// The area in desktop coordinates.
    pub frame: Rect,
    /// The window's title, where the desktop names the window.
    pub title: Option<String>,
}

/// Whether the user has taken back a take that is starting, which ends its waits for the user and
/// for the capture.
#[derive(Clone, Debug)]
pub struct Cancellation(watch::Receiver<bool>);

impl Cancellation {
    /// A cancellation, and the sender that requests it by sending `true`.
    #[must_use]
    pub fn new() -> (watch::Sender<bool>, Self) {
        let (request, requested) = watch::channel(false);
        (request, Self(requested))
    }

    /// Whether it is requested now.
    #[must_use]
    pub fn is_requested(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once it is requested.
    pub async fn requested(&self) {
        let mut requested = self.0.clone();
        if requested.wait_for(|requested| *requested).await.is_err() {
            // Nobody is left to request it.
            std::future::pending::<()>().await;
        }
    }
}

/// What a capture records and where it writes.
#[derive(Clone, Debug)]
pub struct CaptureRequest {
    /// The file the video is written to.
    pub video: PathBuf,
    /// The part of the desktop to record, in desktop coordinates; the whole monitor if `None`.
    pub region: Option<Rect>,
    /// Ends a start that is taken back, as one that failed.
    pub cancellation: Cancellation,
}

/// A finished capture.
#[derive(Clone, Copy, Debug)]
pub struct CaptureSummary {
    pub duration: Duration,
}
