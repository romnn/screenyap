//! Screen and microphone capture into an MP4 with GStreamer.
//!
//! Under Wayland the screen comes from the ScreenCast portal as a PipeWire stream, and in an X11
//! session from the X server itself.
//! The pipeline crops to the requested region, scales to the video size, encodes H.264 at a
//! constant frame rate, and muxes it with the microphone as AAC.
//! A tee hands the scaled frames to the still-image search before encoding.
//!
//! The pipeline runs on the system monotonic clock, which overlay events use too, so an event's
//! running time is its clock time minus the pipeline's base time.
//! Time zero of the file is the first microphone buffer once the screen has delivered a frame:
//! audio is kept from that buffer on and video from the first frame at or after it.
//! The audio track therefore starts exactly at zero, and every time in the folder is a position
//! in the MP4, the transcript's included.
//!
//! One task reads the pipeline's bus for the whole capture.
//! A source that stops on its own, such as the screen when the user ends the sharing from the
//! desktop's indicator, ends the capture with a finalized video.

mod crop;
mod pipeline;
mod portal;
mod timing;

use std::os::fd::AsRawFd as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use tokio::sync::watch;

use crate::clock::MonotonicTime;
use crate::geometry::{Point, Rect};
use crate::platform::{CaptureRequest, CaptureSummary};
use crate::video::{Frame, VideoMapping};
use pipeline::Progress;
use portal::PortalSession;
use timing::Timing;

/// How long the pipeline may take to deliver its first frame.
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// How long finalizing the MP4 may take after the end of the stream is sent.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// A running capture; [`Capture::stop`] finalizes the video.
#[derive(Debug)]
pub struct Capture {
    pipeline: gst::Pipeline,
    mapping: VideoMapping,
    /// Overlay pixels per logical pixel on the recorded monitor.
    overlay_scale: f64,
    timing: Arc<Timing>,
    progress: watch::Receiver<Progress>,
    frames: watch::Receiver<Option<Arc<Frame>>>,
    portal: Option<PortalSession>,
    /// Ends the source when the X screen changes under an X11 capture; stopped with the capture.
    #[expect(
        dead_code,
        reason = "held only so that dropping the capture stops the task that watches the screen"
    )]
    screen_watch: Option<pipeline::Watch>,
}

/// Where a capture's screen comes from.
#[derive(Debug)]
pub enum Screen<'a> {
    /// The ScreenCast portal shares a monitor, which the user picks unless the portal remembers.
    ///
    /// `monitors` are the overlay's monitor areas; the one the portal shares is found among
    /// them, so the request's region and the drawings use overlay coordinates throughout.
    /// `None` means the overlay uses the compositor's logical coordinates, as the portal does.
    Portal { monitors: Option<&'a [Rect]> },
    /// The X server's screen, in which the overlay's coordinates are the screen's pixels.
    ///
    /// The capture ends when `changes` changes, since the area it reads may then show
    /// something else.
    X11 {
        monitors: &'a [Rect],
        pointer: Point,
        changes: watch::Receiver<u64>,
    },
}

impl Capture {
    /// Starts recording one monitor of `screen`, and the microphone.
    ///
    /// # Errors
    ///
    /// Returns an error when the user cancels the portal dialog, a GStreamer element is missing,
    /// or the pipeline does not deliver a first frame.
    pub async fn start(request: CaptureRequest, screen: Screen<'_>) -> eyre::Result<Self> {
        match screen {
            Screen::Portal { monitors } => Self::start_portal(request, monitors).await,
            Screen::X11 {
                monitors,
                pointer,
                changes,
            } => Self::start_x11(request, monitors, pointer, changes).await,
        }
    }

    /// Asks the portal for a monitor, then starts recording it.
    async fn start_portal(
        request: CaptureRequest,
        monitors: Option<&[Rect]>,
    ) -> eyre::Result<Self> {
        pipeline::check_elements(pipeline::PORTAL_SOURCE)?;
        let mut stream = portal::open_portal_stream(true).await?;
        let mut placed = place(&stream, monitors, request.region);
        if placed.is_err() && stream.restored {
            // The area is on another monitor than the one shared last time, so the portal asks
            // which monitor to share.
            portal::close_portal(stream.session).await;
            stream = portal::open_portal_stream(false).await?;
            placed = place(&stream, monitors, request.region);
        }
        let Placement { monitor, region } = match placed {
            Ok(placement) => placement,
            Err(err) => {
                portal::close_portal(stream.session).await;
                return Err(err);
            }
        };
        let source = pipeline::screen_source(stream.session.remote.as_raw_fd(), stream.node);
        let mut capture = match Self::launch(&source, &request.video, monitor, region, None).await {
            Ok(capture) => capture,
            Err(err) => {
                portal::close_portal(stream.session).await;
                return Err(err);
            }
        };
        capture.overlay_scale = monitor.width / stream.monitor.width;
        capture.portal = Some(stream.session);
        Ok(capture)
    }

    /// Records a part of one monitor of the X server's screen: the area to record cut to the
    /// monitor holding most of it, or for the whole screen the monitor under the pointer.
    async fn start_x11(
        request: CaptureRequest,
        monitors: &[Rect],
        pointer: Point,
        changes: watch::Receiver<u64>,
    ) -> eyre::Result<Self> {
        pipeline::check_elements(pipeline::X11_SOURCE)?;
        let Placement { region, .. } = place_on_x11(monitors, pointer, request.region)?;
        // The source reads only the region, so nothing needs cropping afterwards.
        let source = pipeline::x11_source(region);
        let guard = pipeline::ScreenGuard {
            area: region,
            changes,
        };
        Self::launch(&source, &request.video, region, region, Some(guard)).await
    }

    /// Builds and starts the pipeline from `source`; with `guard`, the source ends when the X
    /// screen changes, guarded from before the first frame on.
    async fn launch(
        source: &str,
        video: &Path,
        monitor: Rect,
        region: Rect,
        guard: Option<pipeline::ScreenGuard>,
    ) -> eyre::Result<Self> {
        let description = pipeline::description(source, video);
        tracing::debug!(%description, "starting capture pipeline");
        let pipeline = gst::parse::launch(&description)
            .wrap_err("failed to build the capture pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| eyre::eyre!("the capture pipeline is not a pipeline"))?;
        // The system clock is CLOCK_MONOTONIC, the clock overlay events are stamped with.
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));

        let timing = Arc::new(Timing::new());
        let mapping = pipeline::size_from_negotiated_caps(&pipeline, monitor, region)?;
        pipeline::start_tracks_together(&pipeline, &timing)?;
        pipeline::report_sources_ending(&pipeline)?;
        let frames = pipeline::forward_frames(&pipeline, &timing)?;
        let progress = pipeline::watch_bus(&pipeline)?;
        let screen_watch = guard
            .map(|guard| pipeline::end_on_change(&pipeline, guard))
            .transpose()?;

        if let Err(err) = pipeline.set_state(gst::State::Playing) {
            pipeline::shut_down(&pipeline);
            return Err(err).wrap_err("failed to start the capture pipeline");
        }

        let started = tokio::time::timeout(
            START_TIMEOUT,
            pipeline::wait_for_start(mapping, &timing, progress.clone()),
        )
        .await;
        let mapping = match started {
            Ok(Ok(mapping)) => mapping,
            Ok(Err(err)) => {
                pipeline::shut_down(&pipeline);
                return Err(err);
            }
            Err(_) => {
                pipeline::shut_down(&pipeline);
                if timing.video_started() {
                    eyre::bail!("the microphone delivered no audio");
                }
                eyre::bail!("the screen capture delivered no frame");
            }
        };
        Ok(Self {
            pipeline,
            mapping,
            overlay_scale: 1.0,
            timing,
            progress,
            frames,
            portal: None,
            screen_watch,
        })
    }

    /// How desktop coordinates map onto the video.
    #[must_use]
    pub fn mapping(&self) -> VideoMapping {
        self.mapping
    }

    /// Overlay pixels per logical pixel on the recorded monitor, which sizes the ink.
    #[must_use]
    pub fn overlay_scale(&self) -> f64 {
        self.overlay_scale
    }

    /// The scaled frames, newest first, for finding still images.
    #[must_use]
    pub fn frames(&self) -> watch::Receiver<Option<Arc<Frame>>> {
        self.frames.clone()
    }

    /// The position in the video of a monotonic clock instant, or `None` for an instant before
    /// time zero.
    #[must_use]
    pub fn media_time(&self, at: MonotonicTime) -> Option<Duration> {
        // A live pipeline sets its base time when it reaches PLAYING, which may happen after
        // `set_state` returns, so it is read here rather than cached at start.
        let base_time = self.pipeline.base_time()?.nseconds();
        self.timing.position_at(at, base_time)
    }

    /// Resolves when the capture ends on its own, because a source stopped or failed.
    pub async fn ended(&self) {
        let mut progress = self.progress.clone();
        if progress
            .wait_for(|progress| !matches!(progress, Progress::Running))
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    }

    /// Ends the stream, waits for the MP4 to be finalized, and closes the portal session.
    ///
    /// # Errors
    ///
    /// Returns an error when the pipeline failed or does not finalize the file in time.
    pub async fn stop(self) -> eyre::Result<CaptureSummary> {
        let Self {
            pipeline,
            timing,
            mut progress,
            portal,
            ..
        } = self;
        if !pipeline.send_event(gst::event::Eos::new()) {
            tracing::debug!("the pipeline was already ending");
        }
        let finished = tokio::time::timeout(
            STOP_TIMEOUT,
            progress
                .wait_for(|progress| matches!(progress, Progress::Finished | Progress::Failed(_))),
        )
        .await
        .map(|progress| progress.map(|progress| progress.clone()));
        pipeline::shut_down(&pipeline);
        if let Some(portal) = portal {
            portal::close_portal(portal).await;
        }
        match finished {
            Ok(Ok(Progress::Finished)) => {}
            Ok(Ok(Progress::Failed(err))) => eyre::bail!("the capture failed: {err}"),
            Ok(_) => eyre::bail!("the capture pipeline went away before finalizing the video"),
            Err(_) => eyre::bail!("the video was not finalized within {STOP_TIMEOUT:?}"),
        }
        Ok(CaptureSummary {
            duration: timing.duration(),
        })
    }
}

/// Where a recording lies: the shared monitor and the part of it to record, both in overlay
/// coordinates.
struct Placement {
    monitor: Rect,
    region: Rect,
}

/// Places the requested `region` on the shared monitor; a recording covers one monitor.
fn place(
    stream: &portal::PortalStream,
    monitors: Option<&[Rect]>,
    region: Option<Rect>,
) -> eyre::Result<Placement> {
    let monitor = match monitors {
        Some(monitors) => crop::matching_monitor(stream.monitor, monitors).ok_or_else(|| {
            eyre::eyre!(
                "the shared monitor at {:?} is not among the X screen's monitors {monitors:?}",
                stream.monitor
            )
        })?,
        None => stream.monitor,
    };
    let region = match region {
        Some(region) => region.intersect(&monitor).ok_or_else(|| {
            eyre::eyre!("the area to record is not on the monitor chosen to share")
        })?,
        None => monitor,
    };
    Ok(Placement { monitor, region })
}

/// Places a recording on one of the X screen's `monitors`: the one holding the most of `region`,
/// or for the whole screen the one under the pointer; a recording covers one monitor.
fn place_on_x11(
    monitors: &[Rect],
    pointer: Point,
    region: Option<Rect>,
) -> eyre::Result<Placement> {
    let overlap = |monitor: &Rect| {
        region
            .and_then(|region| region.intersect(monitor))
            .map_or(0.0, |shared| shared.width * shared.height)
    };
    let monitor = match region {
        Some(_) => monitors
            .iter()
            .max_by(|a, b| overlap(a).total_cmp(&overlap(b)))
            .filter(|monitor| overlap(monitor) > 0.0)
            .ok_or_else(|| eyre::eyre!("the area to record is on no monitor"))?,
        None => monitors
            .iter()
            .find(|monitor| monitor.contains(pointer))
            .or_else(|| monitors.first())
            .ok_or_else(|| eyre::eyre!("the X screen has no monitors"))?,
    };
    let region = region
        .and_then(|region| region.intersect(monitor))
        .unwrap_or(*monitor);
    // `ximagesrc` reads a last column or row of 0 as the far edge of the screen.
    eyre::ensure!(
        region.width >= 2.0 && region.height >= 2.0,
        "the area to record is less than two pixels wide or high on its monitor"
    );
    Ok(Placement {
        monitor: *monitor,
        region,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };
    const RIGHT: Rect = Rect {
        x: 1920.0,
        y: 0.0,
        width: 2560.0,
        height: 1440.0,
    };

    #[test]
    fn a_screen_recording_takes_the_monitor_under_the_pointer() -> eyre::Result<()> {
        let placement = place_on_x11(&[LEFT, RIGHT], Point { x: 2000.0, y: 10.0 }, None)?;
        assert_eq!((placement.monitor, placement.region), (RIGHT, RIGHT));
        Ok(())
    }

    #[test]
    fn an_area_across_monitors_is_cut_to_the_one_holding_most_of_it() -> eyre::Result<()> {
        // 120 pixels of the area are on the left monitor and 400 on the right one.
        let area = Rect {
            x: 1800.0,
            y: 100.0,
            width: 520.0,
            height: 300.0,
        };
        let placement = place_on_x11(&[LEFT, RIGHT], Point { x: 0.0, y: 0.0 }, Some(area))?;
        assert_eq!(placement.monitor, RIGHT);
        assert_eq!(
            placement.region,
            Rect {
                x: 1920.0,
                y: 100.0,
                width: 400.0,
                height: 300.0
            }
        );
        Ok(())
    }

    #[test]
    fn a_window_clipped_to_a_pixel_cannot_be_recorded() {
        // A window almost entirely left of the screen keeps one column on it.
        let window = Rect {
            x: -799.0,
            y: 100.0,
            width: 800.0,
            height: 500.0,
        };
        assert!(place_on_x11(&[LEFT, RIGHT], Point { x: 0.0, y: 0.0 }, Some(window)).is_err());
    }

    #[test]
    fn an_area_on_no_monitor_cannot_be_recorded() {
        let area = Rect {
            x: 5000.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        assert!(place_on_x11(&[LEFT, RIGHT], Point { x: 0.0, y: 0.0 }, Some(area)).is_err());
    }
}
