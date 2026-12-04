//! macOS: an `NSPanel` draws, an event tap reads keys, and ScreenCaptureKit records.
//!
//! This backend is not built yet; every method reports that.

use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre;
use tokio::sync::watch;

use crate::clock::MonotonicTime;
use crate::drawing::{FinishedDrawing, Tool};
use crate::platform::{CaptureRequest, CaptureSummary, DesktopEvents, WindowInfo};
use crate::video::Frame;
use crate::video::VideoMapping;

const NOT_BUILT: &str = "screenyap does not support macOS yet";

pub async fn setup() -> eyre::Result<()> {
    eyre::bail!(NOT_BUILT)
}

/// The desktop session screenyap runs in.
#[derive(Debug)]
pub struct Desktop;

impl Desktop {
    pub async fn connect(_events: DesktopEvents) -> eyre::Result<Self> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn prepare_take(&self) -> eyre::Result<()> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn begin_overlay(&self, _capture: &Capture) -> eyre::Result<()> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn end_overlay(&self) -> eyre::Result<()> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn set_tool(&self, _tool: Option<Tool>) -> eyre::Result<Option<FinishedDrawing>> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn window_to_record(&self) -> eyre::Result<Option<WindowInfo>> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn start_capture(&self, _request: CaptureRequest) -> eyre::Result<Capture> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn overlay_stopped(&self) -> String {
        std::future::pending().await
    }

    pub async fn copy_to_clipboard(&self, _text: &str) -> eyre::Result<()> {
        eyre::bail!(NOT_BUILT)
    }

    pub async fn notify(&self, _summary: &str, _body: &str) -> eyre::Result<()> {
        eyre::bail!(NOT_BUILT)
    }
}

/// A running capture.
#[derive(Debug)]
pub struct Capture {
    mapping: VideoMapping,
    frames: watch::Receiver<Option<Arc<Frame>>>,
}

impl Capture {
    #[must_use]
    pub fn mapping(&self) -> VideoMapping {
        self.mapping
    }

    #[must_use]
    pub fn frames(&self) -> watch::Receiver<Option<Arc<Frame>>> {
        self.frames.clone()
    }

    #[must_use]
    pub fn media_time(&self, _at: MonotonicTime) -> Option<Duration> {
        None
    }

    pub async fn ended(&self) {
        std::future::pending().await
    }

    pub async fn stop(self) -> eyre::Result<CaptureSummary> {
        eyre::bail!(NOT_BUILT)
    }
}
