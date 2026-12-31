//! Screen and microphone capture into an MP4 with GStreamer.
//!
//! Under Wayland the screen comes from the ScreenCast portal as a PipeWire stream, and in an X11
//! session from the X server itself.
//! The pipeline crops to the requested region, scales to the video size, encodes H.264 at a
//! constant frame rate, less the frames dropped while the encoder falls behind, and muxes it with
//! the microphone as AAC.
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
mod x11;

use std::os::fd::AsRawFd as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use tokio::sync::watch;

use super::Output;
use super::wayland;
use super::x11::Clicks;
use crate::clock::MonotonicTime;
use crate::geometry::{Point, Rect};
use crate::platform::placement::{Placement, place_on_monitors};
use crate::platform::timing::Timing;
use crate::platform::{CaptureRequest, CaptureSummary, Region};
use crate::video::{Frame, VideoMapping};
pub(super) use crop::matching_monitor;
use pipeline::Progress;
use portal::PortalSession;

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
    /// Reports the take's clicks in an X11 session.
    pub(super) clicks: Option<Clicks>,
}

/// Where a capture's screen comes from.
#[derive(Debug)]
pub enum Screen<'a> {
    /// The ScreenCast portal shares a monitor, which the user picks unless the portal remembers.
    Portal {
        /// The X screen's monitors, when the request's region is in its pixels or the X11 overlay
        /// draws; the one the portal shares is found among them.
        /// `None` means that everything is in the compositor's logical coordinates, as the portal
        /// is.
        x_monitors: Option<&'a [Rect]>,
        /// The desktop's monitors, as far as it tells them apart.
        monitors: &'a [Output],
        /// The monitor to record, in the same coordinates, or `None` when the desktop does not say
        /// where the pointer is, which records the monitor shared last.
        wanted: Option<Output>,
        /// Whether whoever draws the take uses the compositor's logical coordinates.
        draws_logical: bool,
        /// The layer shell's overlay, where it draws, which knows the monitors and has a still
        /// screen change while its stream starts.
        overlay: Option<&'a wayland::Overlay>,
    },
    /// The X server's screen, in which the overlay's coordinates are the screen's pixels.
    ///
    /// The capture ends when `changes` changes, since the area it reads may then show
    /// something else.
    X11 {
        monitors: &'a [Rect],
        pointer: Point,
        /// Screen pixels per logical pixel.
        scale: f64,
        changes: watch::Receiver<u64>,
    },
}

/// The pipeline's running time now.
fn running_now(pipeline: &gst::Pipeline) -> Option<u64> {
    let now = pipeline.clock()?.time().nseconds();
    now.checked_sub(pipeline.base_time()?.nseconds())
}

/// A capture's microphone, silenced until this is dropped.
#[derive(Debug)]
pub struct Muted {
    pipeline: gst::Pipeline,
    timing: Arc<Timing>,
}

impl Drop for Muted {
    fn drop(&mut self) {
        // A pipeline that has stopped has nothing more to hear.
        if let Some(running) = running_now(&self.pipeline) {
            self.timing.unmute(running);
        }
    }
}

impl Capture {
    /// Starts recording one monitor of `screen`, and the microphone.
    ///
    /// # Errors
    ///
    /// Returns an error when the user cancels the portal dialog, or the pipeline does not deliver
    /// a first frame.
    pub async fn start(request: CaptureRequest, screen: Screen<'_>) -> eyre::Result<Self> {
        match screen {
            Screen::Portal {
                x_monitors,
                monitors,
                wanted,
                draws_logical,
                overlay,
            } => {
                Self::start_portal(
                    request,
                    x_monitors,
                    monitors,
                    wanted,
                    draws_logical,
                    overlay,
                )
                .await
            }
            Screen::X11 {
                monitors,
                pointer,
                scale,
                changes,
            } => {
                let mut capture = Self::start_x11(request, monitors, pointer, changes).await?;
                capture.overlay_scale = scale;
                Ok(capture)
            }
        }
    }

    /// Asks the portal for a monitor, then starts recording it.
    async fn start_portal(
        request: CaptureRequest,
        x_monitors: Option<&[Rect]>,
        monitors: &[Output],
        wanted: Option<Output>,
        draws_logical: bool,
        overlay: Option<&wayland::Overlay>,
    ) -> eyre::Result<Self> {
        let region = request.region.map(Region::rect);
        // Where a monitor in the portal's coordinates is in those of the request.
        let find = |shared: Rect| match x_monitors {
            Some(monitors) => crop::matching_monitor(shared, monitors),
            None => Some(shared),
        };
        let known = portal::shared_monitors();
        let again = match &wanted {
            Some(wanted) => portal::shared_before(&known, wanted.id.as_deref(), |place| {
                find(place) == Some(wanted.place)
            }),
            None => known.first(),
        };
        let mut stream =
            portal::open_portal_stream(again, monitors, overlay, &request.cancellation).await?;
        let there = find(stream.monitor.place);
        let right = match &wanted {
            Some(wanted) => stream.monitor.is(wanted, there == Some(wanted.place)),
            None => place(stream.monitor.place, there, region).is_ok(),
        };
        if again.is_some() && !right {
            // The token shared another monitor, as KDE's does once the monitors have swapped
            // places, or the portal no longer honours it and the user picked another one, so the
            // portal asks again.
            portal::close_portal(stream.session).await;
            stream =
                portal::open_portal_stream(None, monitors, overlay, &request.cancellation).await?;
        }
        // For the whole screen, whichever monitor the user picked is the right one.
        let shared = stream.monitor.place;
        let Placement { monitor, region } = match place(shared, find(shared), region) {
            Ok(placement) if draws_logical => crop::in_logical(placement, shared),
            Ok(placement) => placement,
            Err(err) => {
                portal::close_portal(stream.session).await;
                return Err(err);
            }
        };
        let source = pipeline::screen_source(stream.session.remote.as_raw_fd(), stream.node);
        let launching = Self::launch(&source, &request, monitor, region, None);
        let launched = match overlay {
            Some(overlay) => overlay.stir_while(launching).await,
            None => launching.await,
        };
        let mut capture = match launched {
            Ok(capture) => capture,
            Err(err) => {
                portal::close_portal(stream.session).await;
                return Err(err);
            }
        };
        capture.overlay_scale = monitor.width / shared.width;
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
        let Placement { region, .. } =
            place_on_monitors(monitors, pointer, request.region.map(Region::rect))?;
        let screen = x11::Screen {
            area: region,
            changes,
        };
        // The source's frames show the region alone, so nothing is cropped afterwards.
        Self::launch(&screen.source(), &request, region, region, Some(&screen)).await
    }

    /// Builds and starts the pipeline from `source`, which reads `screen` in an X11 session.
    ///
    /// Each encoder in [`pipeline::Encoder::candidates`] is tried in turn until a capture starts,
    /// so a GPU that cannot encode this take, for want of a free session or for its size, leaves
    /// it to `x264enc`.
    async fn launch(
        source: &str,
        request: &CaptureRequest,
        monitor: Rect,
        region: Rect,
        screen: Option<&x11::Screen>,
    ) -> eyre::Result<Self> {
        let mut encoders = pipeline::Encoder::candidates().into_iter().peekable();
        while let Some(encoder) = encoders.next() {
            let started = Self::start_with(source, request, monitor, region, screen, encoder).await;
            match started {
                Ok(capture) => {
                    tracing::info!(?encoder, "capture started");
                    return Ok(capture);
                }
                // A start fails only before the first encoded frame, so the next attempt, which
                // writes the same file anew, replaces no video.
                Err(err) if encoders.peek().is_some() && !request.cancellation.is_requested() => {
                    tracing::warn!(
                        ?err,
                        ?encoder,
                        "the capture failed to start; trying the next encoder"
                    );
                }
                Err(err) => {
                    remove_empty_video(&request.video);
                    return Err(err);
                }
            }
        }
        eyre::bail!("no video encoder is installed")
    }

    /// Builds and starts the pipeline from `source` with `encoder`.
    async fn start_with(
        source: &str,
        request: &CaptureRequest,
        monitor: Rect,
        region: Rect,
        screen: Option<&x11::Screen>,
        encoder: pipeline::Encoder,
    ) -> eyre::Result<Self> {
        let description =
            pipeline::description(source, pipeline::MICROPHONE, &request.video, encoder);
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
        pipeline::contain_failures(&pipeline)?;
        let progress = pipeline::watch_progress(&pipeline)?;
        let reader = screen
            .map(|screen| {
                let source = pipeline::app_source(&pipeline)?;
                eyre::Ok((x11::Reader::open(screen.clone())?, source))
            })
            .transpose()?;

        if let Err(err) = pipeline.set_state(gst::State::Playing) {
            pipeline::shut_down(&pipeline);
            return Err(err).wrap_err("failed to start the capture pipeline");
        }
        if let Some((reader, source)) = reader
            && let Err(err) = reader.start(source, Arc::clone(&timing))
        {
            pipeline::shut_down(&pipeline);
            return Err(err);
        }

        let started =
            pipeline::wait_for_start(mapping, &timing, &progress, &request.cancellation).await;
        let mapping = match started {
            Ok(mapping) => mapping,
            Err(err) => {
                pipeline::shut_down(&pipeline);
                return Err(err);
            }
        };
        Ok(Self {
            pipeline,
            mapping,
            overlay_scale: 1.0,
            timing,
            progress: progress.subscribe(),
            frames,
            portal: None,
            clicks: None,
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

    /// Cuts everything from now on out of the video and the audio until [`Capture::resume`],
    /// and returns where the cut is in the video; `None` before time zero.
    pub fn pause(&self) -> Option<Duration> {
        let running = running_now(&self.pipeline)?;
        let at = self.timing.position(running);
        self.timing.pause(running);
        at
    }

    /// Ends the cut [`Capture::pause`] began.
    pub fn resume(&self) {
        if let Some(running) = running_now(&self.pipeline) {
            self.timing.resume(running);
        }
    }

    /// Silences the microphone, moving nothing in time, until the returned [`Muted`] is dropped.
    pub fn mute(&self) -> Muted {
        if let Some(running) = running_now(&self.pipeline) {
            self.timing.mute(running);
        }
        Muted {
            pipeline: self.pipeline.clone(),
            timing: Arc::clone(&self.timing),
        }
    }

    /// How many bytes of the video and its sound wait in memory for the disk.
    #[must_use]
    pub fn waits_for_disk(&self) -> u64 {
        ["encoded_video", "encoded_audio"]
            .iter()
            .filter_map(|queue| self.pipeline.by_name(queue))
            .map(|queue| u64::from(queue.property::<u32>("current-level-bytes")))
            .sum()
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
    /// The wait has no deadline: a busy machine finishes the file however long that takes, and
    /// shutting the pipeline down early would discard what its queues still hold.
    ///
    /// # Errors
    ///
    /// Returns an error when the pipeline failed.
    pub async fn stop(mut self) -> eyre::Result<CaptureSummary> {
        // The take has its clicks by now, however long the video still takes.
        self.clicks = None;
        let Self {
            pipeline,
            timing,
            mut progress,
            portal,
            ..
        } = self;
        // Sending the event can block while the sources are busy, so it runs off the runtime.
        let sent = tokio::task::spawn_blocking({
            let pipeline = pipeline.clone();
            move || pipeline::end_streams(&pipeline)
        })
        .await;
        if !matches!(sent, Ok(Ok(true))) {
            tracing::debug!(?sent, "the pipeline was already ending");
        }
        let finished = progress
            .wait_for(|progress| matches!(progress, Progress::Finished | Progress::Failed(_)))
            .await
            .map(|progress| progress.clone());
        pipeline::shut_down(&pipeline);
        if let Some(portal) = portal {
            portal::close_portal(portal).await;
        }
        match finished {
            Ok(Progress::Finished) => {}
            Ok(Progress::Failed(err)) => eyre::bail!("the capture failed: {err}"),
            _ => eyre::bail!("the capture pipeline went away before finalizing the video"),
        }
        Ok(CaptureSummary {
            duration: timing.duration(),
        })
    }
}

/// Removes the file of a capture that did not start, which GStreamer creates before it can fail.
///
/// A take has started once its first frame is encoded, so nothing in it was recorded.
fn remove_empty_video(video: &Path) {
    match std::fs::remove_file(video) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => tracing::warn!(?err, "failed to remove the video of a failed capture"),
    }
}

/// Places the requested `region` on the `shared` monitor, which was `found` in the region's
/// coordinates; a recording covers one monitor.
fn place(shared: Rect, found: Option<Rect>, region: Option<Rect>) -> eyre::Result<Placement> {
    let monitor = found.ok_or_else(|| {
        eyre::eyre!("the shared monitor at {shared:?} is not among the X screen's monitors")
    })?;
    let region = match region {
        Some(region) => region.intersect(&monitor).ok_or_else(|| {
            eyre::eyre!("the area to record is not on the monitor chosen to share")
        })?,
        None => monitor,
    };
    Ok(Placement { monitor, region })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Cancellation;

    /// A capture that does not start leaves no file behind, whatever stopped it: here the screen
    /// ends before its first frame, or there is no sound server.
    #[tokio::test]
    async fn a_failed_start_leaves_no_video() -> eyre::Result<()> {
        gst::init()?;
        let folder = tempfile::tempdir()?;
        let (_kept, cancellation) = Cancellation::new();
        let request = CaptureRequest {
            video: folder.path().join("recording.mp4"),
            region: None,
            cancellation,
        };
        let area = Rect {
            x: 0.0,
            y: 0.0,
            width: 2.0,
            height: 2.0,
        };
        let source = "videotestsrc name=src num-buffers=0";
        let started = Capture::launch(source, &request, area, area, None).await;
        assert!(started.is_err());
        assert!(!request.video.exists());
        Ok(())
    }
}
