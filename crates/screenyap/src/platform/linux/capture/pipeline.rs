//! The GStreamer pipeline: what it is made of, and the probes and bus watcher that tie it to the
//! capture's timeline.

use std::path::Path;
use std::sync::Arc;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use futures_util::StreamExt as _;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tokio::sync::{oneshot, watch};

use super::crop::{CropPlan, PixelSize};
use crate::geometry::Rect;
use crate::platform::FRAMES_PER_SECOND;
use crate::platform::timing::Timing;
use crate::video::{Frame, VideoMapping};

/// How long the screen source may go without a new frame before it repeats the last one.
///
/// `videorate` gives each output frame the input frame nearest in time, so after an idle gap it
/// would show new ink up to half the gap early; repeating frames keeps that under half a frame.
const KEEPALIVE_MS: u32 = 1000 / FRAMES_PER_SECOND;

/// How `x264enc` encodes the video: constant quality, with a keyframe every 10 seconds.
///
/// In this mode `bitrate` also caps the rate (2 Mbit/s by default), which smears text into blocks
/// as soon as the screen moves, so the cap sits far above what a screen needs.
/// Quantizer 20 keeps text sharp (about 45 dB PSNR against the captured frames).
/// The stills come from the frames before encoding, so the keyframe interval only affects seeking,
/// and a long one keeps a still screen from costing a full frame every interval.
const ENCODER: &str = "x264enc name=encoder tune=zerolatency speed-preset=veryfast pass=qual \
                       quantizer=20 bitrate=100000";

/// Seconds between keyframes.
const KEYFRAME_SECONDS: u32 = 10;

/// The name of the application message a source posts when its stream ends.
const SOURCE_ENDED: &str = "screenyap-source-ended";

/// How the capture is going, as its bus reports it.
#[derive(Clone, Debug)]
pub(super) enum Progress {
    Running,
    /// A source stopped on its own; the video is being finalized.
    SourceEnded,
    /// The video is finalized.
    Finished,
    Failed(String),
}

pub(super) fn shut_down(pipeline: &gst::Pipeline) {
    if let Err(err) = pipeline.set_state(gst::State::Null) {
        tracing::warn!(?err, "failed to stop the capture pipeline");
    }
}

/// The screen source reading PipeWire node `node` through the portal's connection `fd`.
/// The element that reads the portal's screen cast, and where it comes from.
pub(super) const PORTAL_SOURCE: (&str, &str) = (
    "pipewiresrc",
    "the GStreamer PipeWire plugin (gstreamer1.0-pipewire)",
);

/// The element that reads an X server's screen, and where it comes from.
pub(super) const X11_SOURCE: (&str, &str) = (
    "ximagesrc",
    "the GStreamer good plugins (gstreamer1.0-plugins-good)",
);

pub(super) fn screen_source(fd: i32, node: u32) -> String {
    format!(
        "pipewiresrc name=src fd={fd} path={node} do-timestamp=true keepalive-time={KEEPALIVE_MS}"
    )
}

/// Reads `area` of the X server's screen at the recording's frame rate.
pub(super) fn x11_source(area: Rect) -> String {
    let [left, top, right, bottom] = x11_crop(area);
    format!(
        "ximagesrc name=src startx={left} starty={top} endx={right} endy={bottom} \
         show-pointer=true do-timestamp=true ! video/x-raw,framerate={FRAMES_PER_SECOND}/1"
    )
}

/// `ximagesrc`'s `startx`, `starty`, `endx` and `endy` for `area`: its corner is the last pixel
/// inside the area.
fn x11_crop(area: Rect) -> [u32; 4] {
    [
        whole_pixels(area.x),
        whole_pixels(area.y),
        whole_pixels(area.x + area.width).saturating_sub(1),
        whole_pixels(area.y + area.height).saturating_sub(1),
    ]
}

/// What ends an X11 capture: the area its source was asked to read, and the counter of screen
/// changes taken before the screen was measured.
#[derive(Debug)]
pub(super) struct ScreenGuard {
    pub(super) area: Rect,
    pub(super) changes: watch::Receiver<u64>,
}

/// A task that ends the screen source when `changes` changes; it stops when dropped.
#[derive(Debug)]
pub(super) struct Watch(tokio::task::AbortHandle);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Ends the screen source, and with it the capture, once `changes` has changed since it was
/// taken, which may already be the case when the capture has just started.
///
/// `ximagesrc` keeps reading the same coordinates when the X screen changes under it, and falls
/// back to the whole screen when they leave it, so it would record something else.
/// Frames read after the change is known, or while the source's crop differs from the one it
/// was asked for, which is how its fallback shows before the change is known, are dropped until
/// the end of stream arrives.
/// The source may already have fallen back while the pipeline was built, so the comparison is
/// with the area asked for, not with what the source reports at the start.
pub(super) fn end_on_change(pipeline: &gst::Pipeline, guard: ScreenGuard) -> eyre::Result<Watch> {
    let ScreenGuard { area, mut changes } = guard;
    let source = element(pipeline, "src")?;
    let crop = move |source: &gst::Element| {
        ["startx", "starty", "endx", "endy"].map(|corner| source.property::<u32>(corner))
    };
    let requested = x11_crop(area);
    let seen = changes.clone();
    let reading = source.clone();
    static_pad(&source, "src")?.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        if seen.has_changed().unwrap_or(false) || crop(&reading) != requested {
            gst::PadProbeReturn::Drop
        } else {
            gst::PadProbeReturn::Ok
        }
    });
    let task = tokio::spawn(async move {
        if changes.has_changed().unwrap_or(false) || changes.changed().await.is_ok() {
            tracing::warn!("the X screen changed under the recording; ending it");
            if !source.send_event(gst::event::Eos::new()) {
                tracing::debug!("the screen source did not take the end of stream");
            }
        }
    });
    Ok(Watch(task.abort_handle()))
}

/// An X screen coordinate as the whole pixel it is.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "X screen coordinates are whole pixels from 0 to 65535, which the clamp keeps"
)]
fn whole_pixels(coordinate: f64) -> u32 {
    coordinate.round().clamp(0.0, f64::from(u16::MAX)) as u32
}

/// The whole pipeline, from `source` to the MP4 at `video`.
pub(super) fn description(source: &str, video: &Path) -> String {
    let audio_encoder = if gst::ElementFactory::find("avenc_aac").is_some() {
        "avenc_aac"
    } else {
        "voaacenc"
    };
    let video = video.display().to_string().replace('"', "\\\"");
    let keyframe_interval = FRAMES_PER_SECOND * KEYFRAME_SECONDS;
    format!(
        "{source} \
         ! videocrop name=crop \
         ! videoscale n-threads=4 ! capsfilter name=size \
         ! videorate ! video/x-raw,framerate={FRAMES_PER_SECOND}/1 \
         ! tee name=split \
         split. ! queue max-size-buffers=2 leaky=downstream \
             ! videoconvert ! video/x-raw,format=BGRx \
             ! appsink name=frames max-buffers=1 drop=true sync=false \
         split. ! queue max-size-buffers=0 max-size-bytes=0 max-size-time=3000000000 \
             ! videoconvert n-threads=4 ! video/x-raw,format=I420 \
             ! {ENCODER} key-int-max={keyframe_interval} \
             ! video/x-h264,profile=high ! h264parse ! queue ! mux. \
         pulsesrc name=mic do-timestamp=true ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=1 \
             ! queue name=audio max-size-time=3000000000 max-size-buffers=0 max-size-bytes=0 \
             ! {audio_encoder} name=audio_encoder ! queue ! mux. \
         mp4mux name=mux ! filesink location=\"{video}\""
    )
}

fn element(pipeline: &gst::Pipeline, name: &str) -> eyre::Result<gst::Element> {
    pipeline
        .by_name(name)
        .ok_or_else(|| eyre::eyre!("the capture pipeline has no {name} element"))
}

fn static_pad(element: &gst::Element, name: &str) -> eyre::Result<gst::Pad> {
    element
        .static_pad(name)
        .ok_or_else(|| eyre::eyre!("{} has no {name} pad", element.name()))
}

/// Sets the crop and the video size once the source's pixel size is known, and reports the
/// mapping from desktop coordinates to video pixels through the returned channel.
///
/// The stream's pixels can differ from desktop coordinates, under fractional scaling for one,
/// so the crop can only be computed from the negotiated caps.
pub(super) fn size_from_negotiated_caps(
    pipeline: &gst::Pipeline,
    monitor: Rect,
    region: Rect,
) -> eyre::Result<oneshot::Receiver<VideoMapping>> {
    let crop = element(pipeline, "crop")?;
    let size = element(pipeline, "size")?;
    let source_pad = static_pad(&element(pipeline, "src")?, "src")?;
    let (sender, receiver) = oneshot::channel();
    // Probes run as `Fn`, so the one-shot sender is taken out from behind a lock.
    let sender = parking_lot::Mutex::new(Some(sender));
    source_pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        let Some(gst::EventView::Caps(caps)) = info.event().map(|event| event.view()) else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(structure) = caps.caps().structure(0) else {
            return gst::PadProbeReturn::Ok;
        };
        let (Ok(width), Ok(height)) = (
            structure.get::<i32>("width"),
            structure.get::<i32>("height"),
        ) else {
            return gst::PadProbeReturn::Ok;
        };
        let pixels = PixelSize {
            width: u32::try_from(width).unwrap_or(0),
            height: u32::try_from(height).unwrap_or(0),
        };
        let plan = CropPlan::new(monitor, region, pixels);
        crop.set_property("left", plan.left);
        crop.set_property("right", plan.right);
        crop.set_property("top", plan.top);
        crop.set_property("bottom", plan.bottom);
        let video = plan.mapping.video;
        size.set_property(
            "caps",
            gst::Caps::builder("video/x-raw")
                .field("width", i32::try_from(video.width).unwrap_or(i32::MAX))
                .field("height", i32::try_from(video.height).unwrap_or(i32::MAX))
                .build(),
        );
        if let Some(sender) = sender.lock().take() {
            tracing::info!(?pixels, ?plan, "capture negotiated");
            if sender.send(plan.mapping).is_err() {
                tracing::debug!("capture start was abandoned");
            }
        }
        gst::PadProbeReturn::Ok
    });
    Ok(receiver)
}

/// Drops each track's buffers from before time zero, as [`Timing`] decides.
pub(super) fn start_tracks_together(
    pipeline: &gst::Pipeline,
    timing: &Arc<Timing>,
) -> eyre::Result<()> {
    for (encoder, is_video) in [("encoder", true), ("audio_encoder", false)] {
        let pad = static_pad(&element(pipeline, encoder)?, "sink")?;
        let timing = Arc::clone(timing);
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            let Some(running) = info
                .buffer()
                .and_then(|buffer| buffer.pts())
                .map(gst::ClockTime::nseconds)
            else {
                return gst::PadProbeReturn::Drop;
            };
            let kept = if is_video {
                timing.admit_video(running)
            } else {
                timing.admit_audio(running)
            };
            if kept {
                gst::PadProbeReturn::Ok
            } else {
                gst::PadProbeReturn::Drop
            }
        });
    }
    Ok(())
}

/// Posts a message when the screen or the microphone ends its stream on its own.
///
/// A source's end of stream reaches only its own branch, and the muxer finalizes the file only
/// once every branch has ended, so the bus watcher then ends the others.
pub(super) fn report_sources_ending(pipeline: &gst::Pipeline) -> eyre::Result<()> {
    for name in ["src", "mic"] {
        let source = element(pipeline, name)?;
        let pad = static_pad(&source, "src")?;
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
            if let Some(gst::EventView::Eos(_)) = info.event().map(|event| event.view()) {
                let message =
                    gst::message::Application::builder(gst::Structure::new_empty(SOURCE_ENDED))
                        .src(&source)
                        .build();
                if let Err(err) = source.post_message(message) {
                    tracing::debug!(?err, "failed to report a source ending");
                }
            }
            gst::PadProbeReturn::Ok
        });
    }
    Ok(())
}

/// Reads the bus for the whole capture and reports its progress.
///
/// A source that stops, by ending its stream or failing, ends the whole pipeline so the video is
/// finalized with what was recorded; any other error fails the capture.
pub(super) fn watch_bus(pipeline: &gst::Pipeline) -> eyre::Result<watch::Receiver<Progress>> {
    let bus = pipeline
        .bus()
        .ok_or_eyre("the capture pipeline has no bus")?;
    let (progress, receiver) = watch::channel(Progress::Running);
    let pipeline = pipeline.downgrade();
    let mut messages = bus.stream();
    tokio::spawn(async move {
        while let Some(message) = messages.next().await {
            let from_source = message
                .src()
                .is_some_and(|source| source.name() == "src" || source.name() == "mic");
            let next = match message.view() {
                gst::MessageView::Eos(_) => Progress::Finished,
                gst::MessageView::Error(err) if !from_source => {
                    Progress::Failed(format!("{} ({:?})", err.error(), err.debug()))
                }
                gst::MessageView::Error(err) => {
                    tracing::warn!(error = %err.error(), "a capture source failed; finishing the video");
                    Progress::SourceEnded
                }
                gst::MessageView::Application(application)
                    if application
                        .structure()
                        .is_some_and(|structure| structure.name() == SOURCE_ENDED) =>
                {
                    Progress::SourceEnded
                }
                _ => continue,
            };
            if matches!(next, Progress::SourceEnded) {
                if !matches!(*progress.borrow(), Progress::Running) {
                    continue;
                }
                if let Some(pipeline) = pipeline.upgrade() {
                    pipeline.send_event(gst::event::Eos::new());
                }
            }
            let done = matches!(next, Progress::Finished | Progress::Failed(_));
            progress.send_replace(next);
            if done {
                break;
            }
        }
    });
    Ok(receiver)
}

/// Publishes every scaled frame for the still-image search.
///
/// The buffer is shared, not copied, so frames nobody looks at cost nothing.
pub(super) fn forward_frames(
    pipeline: &gst::Pipeline,
    timing: &Arc<Timing>,
) -> eyre::Result<watch::Receiver<Option<Arc<Frame>>>> {
    let sink = element(pipeline, "frames")?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| eyre::eyre!("the frames element is not an appsink"))?;
    let (sender, receiver) = watch::channel(None);
    let timing = Arc::clone(timing);
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if let Some(frame) = frame_from_sample(&sample, &timing) {
                    sender.send_replace(Some(Arc::new(frame)));
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(receiver)
}

fn frame_from_sample(sample: &gst::Sample, timing: &Timing) -> Option<Frame> {
    let structure = sample.caps()?.structure(0)?;
    let width = u32::try_from(structure.get::<i32>("width").ok()?).ok()?;
    let height = u32::try_from(structure.get::<i32>("height").ok()?).ok()?;
    let buffer = sample.buffer_owned()?;
    let at = timing.position(buffer.pts()?.nseconds())?;
    let pixels = buffer.into_mapped_buffer_readable().ok()?;
    Some(Frame {
        at,
        width,
        height,
        // BGRx rows are packed, four bytes per pixel.
        stride: usize::try_from(width).ok()? * 4,
        pixels: Box::new(pixels),
    })
}

/// Waits for the caps to fix the mapping and for the tracks to fix time zero, failing when the
/// capture ends first.
pub(super) async fn wait_for_start(
    mapping: oneshot::Receiver<VideoMapping>,
    timing: &Timing,
    mut progress: watch::Receiver<Progress>,
) -> eyre::Result<VideoMapping> {
    let mut started = timing.started();
    let ready = async {
        let mapping = mapping
            .await
            .wrap_err("the capture stopped before its first frame")?;
        started
            .wait_for(|started| *started)
            .await
            .wrap_err("the capture stopped before it started")?;
        eyre::Ok(mapping)
    };
    tokio::select! {
        mapping = ready => mapping,
        progress = progress.wait_for(|progress| !matches!(progress, Progress::Running)) => {
            match progress.as_deref() {
                Ok(Progress::Failed(err)) => eyre::bail!("the capture failed to start: {err}"),
                _ => eyre::bail!("the capture ended before it started"),
            }
        }
    }
}

/// Fails early, with the package to install, when a GStreamer element is missing.
pub(super) fn check_elements(source: (&str, &str)) -> eyre::Result<()> {
    let required = [
        source,
        (
            "pulsesrc",
            "the GStreamer good plugins (gstreamer1.0-plugins-good)",
        ),
        (
            "x264enc",
            "the GStreamer ugly plugins (gstreamer1.0-plugins-ugly)",
        ),
        (
            "mp4mux",
            "the GStreamer good plugins (gstreamer1.0-plugins-good)",
        ),
        (
            "videocrop",
            "the GStreamer good plugins (gstreamer1.0-plugins-good)",
        ),
    ];
    for (name, package) in required {
        eyre::ensure!(
            gst::ElementFactory::find(name).is_some(),
            "the GStreamer element {name} is missing; install {package}"
        );
    }
    eyre::ensure!(
        gst::ElementFactory::find("avenc_aac").is_some()
            || gst::ElementFactory::find("voaacenc").is_some(),
        "no GStreamer AAC encoder is installed; install gstreamer1.0-libav"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The encoder runs at constant quality with its rate cap lifted and a keyframe every
    /// 10 seconds; the default 2 Mbit/s cap is what turned moving text into blocks.
    #[test]
    fn the_encoder_keeps_quality_without_the_default_rate_cap() {
        // Choosing the audio encoder looks GStreamer's plugins up, which needs it initialized.
        gst::init().unwrap();
        let pipeline = description("videotestsrc", Path::new("/tmp/out.mp4"));
        assert!(
            pipeline.contains(
                "x264enc name=encoder tune=zerolatency speed-preset=veryfast pass=qual \
                 quantizer=20 bitrate=100000 key-int-max=600"
            ),
            "{pipeline}"
        );
    }
}
