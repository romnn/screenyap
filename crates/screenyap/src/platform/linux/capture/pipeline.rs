//! The GStreamer pipeline: what it is made of, and the probes and bus watcher that tie it to the
//! capture's timeline.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use futures_util::StreamExt as _;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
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

/// The name of the application message a source posts when its stream ends.
const SOURCE_ENDED: &str = "screenyap-source-ended";

/// How the capture is going, as its bus reports it.
#[derive(Clone, Debug)]
pub(super) enum Progress {
    Running,
    /// A source stopped on its own or a part of the capture failed; the capture ends.
    Ending,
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
pub(super) fn screen_source(fd: i32, node: u32) -> String {
    format!(
        "pipewiresrc name=src fd={fd} path={node} do-timestamp=true keepalive-time={KEEPALIVE_MS}"
    )
}

/// The H.264 encoders a capture can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Encoder {
    /// NVIDIA's hardware encoder, which takes almost no CPU, so other load rarely holds it back.
    Nvenc,
    /// `x264enc`, on the CPU.
    X264,
}

impl Encoder {
    /// The encoders to try for a capture, in order: NVIDIA's where the machine has one, then
    /// `x264enc`.
    pub(super) fn candidates() -> Vec<Self> {
        let nvenc = gst::ElementFactory::make("nvautogpuh264enc")
            .build()
            .is_ok();
        [Self::Nvenc, Self::X264]
            .into_iter()
            .filter(|encoder| *encoder == Self::X264 || nvenc)
            .collect()
    }

    /// The pipeline from raw frames to the encoder, which is named `encoder`.
    fn description(self) -> &'static str {
        match self {
            // Constant quality without a rate cap, as with `x264enc`, from `NV12` that
            // `videoconvert` makes: given `BGRx` it converts the colors itself, worse.
            // A keyframe every 10 seconds, as `x264enc` sets by default.
            Self::Nvenc => {
                "videoconvert n-threads=4 ! video/x-raw,format=NV12 \
                 ! nvautogpuh264enc name=encoder preset=p4 tune=low-latency gop-size=600 \
                     rc-mode=constqp qp-const-i=20 qp-const-p=20"
            }
            // Constant quality, quantizer 20, which keeps text sharp.
            // In that mode `x264enc` also caps the rate at its `bitrate`, 2 Mbit/s unless set,
            // which turns moving text into blocks, so `vbv-buf-capacity=0` switches the cap off.
            // Its default keyframe interval, 10 seconds at 60 frames per second, keeps a still
            // screen cheap.
            // Four threads: with `zerolatency`, the default wakes about two dozen slice threads
            // every frame at 2560×1440, which on a 48-core machine took 2.7 times the CPU of
            // four threads and encoded slower, starving XWayland and the compositor that draw
            // the ink.
            Self::X264 => {
                "videoconvert n-threads=4 ! video/x-raw,format=I420 \
                 ! x264enc name=encoder tune=zerolatency speed-preset=veryfast pass=qual \
                     quantizer=20 threads=4 vbv-buf-capacity=0"
            }
        }
    }
}

/// The queue the screen's frames wait in for the encoder, named `backlog`: 3 s of video.
///
/// It waits for the encoder until the first frame has left it, which [`shed_oldest_once_started`]
/// then makes it drop its oldest frames when full.
pub(super) const BACKLOG: &str =
    "queue name=backlog max-size-buffers=0 max-size-bytes=0 max-size-time=3000000000";

/// Makes the backlog drop its oldest frames when full, once its first frame has left it.
///
/// A dropped frame leaves the one before it on screen longer, at the right time, and the newest
/// frames are always kept, so the video runs up to the stop however far behind the encoder is.
/// The first frame is never dropped, since `mp4mux` starts the video at it: until it has left,
/// an encoder that is still starting holds back the screen instead.
pub(super) fn shed_oldest_once_started(backlog: &gst::Element) -> eyre::Result<()> {
    let queue = backlog.clone();
    static_pad(backlog, "src")?.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        queue.set_property_from_str("leaky", "downstream");
        gst::PadProbeReturn::Remove
    });
    Ok(())
}

/// The microphone: the source the capture reads it from, named `mic`.
pub(super) const MICROPHONE: &str = "pulsesrc name=mic do-timestamp=true";

/// The whole pipeline, from the screen's `source` and the `microphone` to the MP4 at `video`.
pub(super) fn description(
    source: &str,
    microphone: &str,
    video: &Path,
    encoder: Encoder,
) -> String {
    let video = video.display().to_string().replace('"', r#"\""#);
    let video_encoder = encoder.description();
    // The microphone's queues are unbounded, so the microphone never waits on the video encoder,
    // which `mp4mux` interleaves it with: a blocked `pulsesrc` overruns and loses speech.
    // The backlog waits after the AAC encoder, at about 10 KB a second.
    // The microphone is mixed over a live silent source, so the audio track goes on when the
    // microphone stops delivering without ending, and `mp4mux`, which interleaves the tracks by
    // time, keeps writing the video's fragments instead of waiting for audio that does not come.
    // The mixer waits up to 3 s for the microphone's audio, which `pulsesrc` stamps with the time
    // it was captured, so only audio whose thread was starved for longer is lost, and while the
    // microphone stalls the video reaches the disk 3 s late.
    // It places every buffer at its own time rather than smoothing over a jump, so the cuts and
    // time zero see the microphone's own times.
    // The screen's frames wait for the encoder in the backlog, so a slow encoder never blocks
    // the screen source, which would capture nothing while `videorate` filled the stall with the
    // nearest frame.
    // Frames from before time zero are dropped as they enter it, so a stalled encoder never
    // fills it with them, and the video starts with the audio: `mp4mux` starts each track at its
    // first frame.
    // The stills are taken after that queue, so a still is always a frame the video has.
    // `mp4mux` appends a fragment every second and `filesink` hands each one to the system as it
    // comes, so a file cut off at any point, by a crash or a stop that never finishes, plays up to
    // its last fragment.
    // The sinks are not `async`: such a sink holds back the whole pipeline until it has data, and
    // a failure meanwhile would leave it, and what it was given, held back for good.
    // At the end of the stream `mp4mux` rewrites the header in place to state the length, at the
    // same size and in one write, so it never reaches the fragments.
    format!(
        "{source} \
         ! videocrop name=crop \
         ! videoscale n-threads=4 ! capsfilter name=size \
         ! videorate name=rate ! video/x-raw,framerate={FRAMES_PER_SECOND}/1 \
         ! {BACKLOG} \
         ! tee name=split \
         split. ! queue name=stills max-size-buffers=2 leaky=downstream \
             ! videoconvert ! video/x-raw,format=BGRx \
             ! appsink name=frames max-buffers=1 drop=true sync=false async=false \
         split. ! {video_encoder} \
             ! video/x-h264,profile=high ! queue name=encoded_video ! mux. \
         {microphone} ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=1 \
             ! queue name=audio max-size-time=0 max-size-buffers=0 max-size-bytes=0 ! speech. \
         audiotestsrc name=silence is-live=true wave=silence \
             ! audio/x-raw,rate=48000,channels=1 ! speech. \
         audiomixer name=speech latency=3000000000 discont-wait=0 alignment-threshold=0 \
             ! audio/x-raw,rate=48000,channels=1 \
             ! queue name=mixed max-size-time=0 max-size-buffers=0 max-size-bytes=0 \
             ! avenc_aac name=audio_encoder \
             ! queue name=encoded_audio max-size-time=0 max-size-buffers=0 max-size-bytes=0 \
             ! mux. \
         mp4mux name=mux fragment-duration=1000 \
         ! filesink name=file async=false buffer-mode=unbuffered location=\"{video}\""
    )
}

/// The source an X11 capture's frames are pushed into.
pub(super) fn app_source(pipeline: &gst::Pipeline) -> eyre::Result<gst_app::AppSrc> {
    element(pipeline, "src")?
        .downcast()
        .map_err(|_| eyre::eyre!("the capture's source is not an appsrc"))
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

/// Drops each track's buffers from before time zero and inside a cut, as [`Timing`] decides,
/// and moves every later buffer back by the time cut before it, so the encoders see one
/// unbroken timeline.
///
/// Video is cut where the screen's frames enter the frame rate converter, before it can repeat
/// a frame from inside a cut after it, so the stills and the encoder get the same frames on the
/// cut timeline. Audio keeps every sample outside a cut, joining what a cut inside one buffer
/// leaves on either side.
///
/// The probes report a buffer they leave out as `Handled`: the bindings free it themselves, and
/// `Drop` would make GStreamer free it again and log a critical error for each one.
pub(super) fn start_tracks_together(
    pipeline: &gst::Pipeline,
    timing: &Arc<Timing>,
) -> eyre::Result<()> {
    let rate = element(pipeline, "rate")?;
    let gate = static_pad(&rate, "sink")?;
    let after_rate = static_pad(&rate, "src")?;
    let gate_timing = Arc::clone(timing);
    gate.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        // `videorate` can go on taking frames that the encoder behind it refuses, and the take
        // would go on without a video; the source ends once it is told.
        if let Err(refused @ (gst::FlowError::Error | gst::FlowError::NotNegotiated)) =
            after_rate.last_flow_result()
        {
            info.flow_res = Err(refused);
            return gst::PadProbeReturn::Handled;
        }
        let Some(running) = info
            .buffer()
            .and_then(|buffer| buffer.pts())
            .map(gst::ClockTime::nseconds)
        else {
            return gst::PadProbeReturn::Handled;
        };
        let Some(unpaused) = gate_timing.unpaused(running) else {
            return gst::PadProbeReturn::Handled;
        };
        if unpaused != running
            && let Some(buffer) = info.buffer_mut()
        {
            buffer
                .make_mut()
                .set_pts(gst::ClockTime::from_nseconds(unpaused));
        }
        gst::PadProbeReturn::Ok
    });
    let backlog = element(pipeline, "backlog")?;
    shed_oldest_once_started(&backlog)?;
    let video_timing = Arc::clone(timing);
    static_pad(&backlog, "sink")?.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let admitted = info
            .buffer()
            .and_then(|buffer| buffer.pts())
            .is_some_and(|unpaused| video_timing.admit_video(unpaused.nseconds()));
        if admitted {
            gst::PadProbeReturn::Ok
        } else {
            gst::PadProbeReturn::Handled
        }
    });
    // Time zero is the microphone's first audio after the screen started, not the mixer's, which
    // may come out late with silence stamped from before the microphone started.
    let heard = Arc::clone(timing);
    static_pad(&element(pipeline, "mic")?, "src")?.add_probe(
        gst::PadProbeType::BUFFER,
        move |_, info| match info.buffer().and_then(|buffer| buffer.pts()) {
            Some(running) if heard.admit_audio(running.nseconds()) => gst::PadProbeReturn::Remove,
            _ => gst::PadProbeReturn::Ok,
        },
    );
    let microphone = static_pad(&element(pipeline, "audio_encoder")?, "sink")?;
    let audio_timing = Arc::clone(timing);
    let layout = OnceLock::new();
    microphone.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let Some(layout) = layout.get().or_else(|| {
            let caps = pad.current_caps()?;
            let info = gst_audio::AudioInfo::from_caps(&caps).ok()?;
            layout.set(info).ok();
            layout.get()
        }) else {
            return gst::PadProbeReturn::Handled;
        };
        if let Some(buffer) = info.buffer_mut() {
            silence_muted(buffer, layout, &audio_timing);
        }
        match cut_audio(info.buffer(), layout, &audio_timing) {
            Cut::Keep => gst::PadProbeReturn::Ok,
            Cut::Drop => gst::PadProbeReturn::Handled,
            Cut::Replace(kept) => {
                info.data = Some(gst::PadProbeData::Buffer(kept));
                gst::PadProbeReturn::Ok
            }
        }
    });
    Ok(())
}

/// Silences the samples of `buffer` from while the microphone is muted.
fn silence_muted(buffer: &mut gst::Buffer, layout: &gst_audio::AudioInfo, timing: &Timing) {
    let Some(running) = buffer.pts().map(gst::ClockTime::nseconds) else {
        return;
    };
    let rate = u64::from(layout.rate());
    let frame = usize::try_from(layout.bpf()).unwrap_or(0);
    if rate == 0 || frame == 0 {
        return;
    }
    let samples = u64::try_from(buffer.size() / frame).unwrap_or(u64::MAX);
    let until = running + samples * 1_000_000_000 / rate;
    let Some((from, until)) = timing.muted(running, until) else {
        return;
    };
    // The first sample at or after `time`, as for the cuts.
    let byte_at = |time: u64| {
        let sample = (u128::from(time - running) * u128::from(rate)).div_ceil(1_000_000_000);
        usize::try_from(sample)
            .unwrap_or(usize::MAX)
            .saturating_mul(frame)
    };
    let (first, last) = (byte_at(from), byte_at(until));
    // Zero is silence in every sample format the encoder takes.
    if let Ok(mut bytes) = buffer.make_mut().map_writable()
        && let Some(muted) = bytes.get_mut(first..last)
    {
        muted.fill(0);
    }
}

/// What becomes of an audio buffer at the cuts.
enum Cut {
    Keep,
    Drop,
    /// The samples outside the cuts, joined, on the cut timeline.
    Replace(gst::Buffer),
}

/// Keeps the samples of `buffer` from time zero on and outside the cuts, on the cut timeline.
fn cut_audio(buffer: Option<&gst::Buffer>, layout: &gst_audio::AudioInfo, timing: &Timing) -> Cut {
    let Some(buffer) = buffer else {
        return Cut::Drop;
    };
    let Some(running) = buffer.pts().map(gst::ClockTime::nseconds) else {
        return Cut::Drop;
    };
    let Some(origin) = timing.origin() else {
        return Cut::Drop;
    };
    let rate = u64::from(layout.rate());
    let frame = usize::try_from(layout.bpf()).unwrap_or(0);
    if rate == 0 || frame == 0 {
        return Cut::Drop;
    }
    let samples = buffer.size() / frame;
    // Sample `index` plays at `running + index / rate`; it is kept when that time is outside
    // every cut, so a kept stretch starts at the first sample at or after its start.
    let at = |index: u64| running + index * 1_000_000_000 / rate;
    let first_at =
        |time: u64| (u128::from(time - running) * u128::from(rate)).div_ceil(1_000_000_000);
    let until = at(u64::try_from(samples).unwrap_or(u64::MAX));
    let ranges: Vec<(usize, usize)> = timing
        .kept(running.max(origin), until)
        .into_iter()
        .filter_map(|(start, end)| {
            let first = usize::try_from(first_at(start)).ok()?;
            let last = usize::try_from(first_at(end)).ok()?.min(samples);
            (first < last).then_some((first, last))
        })
        .collect();
    let Some(&(first, _)) = ranges.first() else {
        return Cut::Drop;
    };
    let Some(unpaused) = timing.unpaused(at(u64::try_from(first).unwrap_or(0))) else {
        return Cut::Drop;
    };
    let kept: usize = ranges.iter().map(|(first, last)| last - first).sum();
    if ranges == [(0, samples)] {
        if unpaused == running {
            return Cut::Keep;
        }
        let mut copy = buffer.copy();
        copy.make_mut()
            .set_pts(gst::ClockTime::from_nseconds(unpaused));
        return Cut::Replace(copy);
    }
    let Ok(map) = buffer.map_readable() else {
        return Cut::Drop;
    };
    let mut bytes = Vec::with_capacity(kept * frame);
    for &(first, last) in &ranges {
        let Some(samples) = map.get(first * frame..last * frame) else {
            return Cut::Drop;
        };
        bytes.extend_from_slice(samples);
    }
    let mut joined = gst::Buffer::from_mut_slice(bytes);
    let joined_mut = joined.make_mut();
    joined_mut.set_pts(gst::ClockTime::from_nseconds(unpaused));
    joined_mut.set_duration(gst::ClockTime::from_nseconds(
        u64::try_from(kept).unwrap_or(u64::MAX) * 1_000_000_000 / rate,
    ));
    Cut::Replace(joined)
}

/// Posts a message when the screen or the microphone ends its stream on its own.
///
/// A source's end of stream reaches only its own branch, and the muxer finalizes the file only
/// once every branch has ended, so the capture's owner then stops it, which ends the others.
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

/// Ends the track of the part that failed right before the muxer, behind what the encoder has put
/// out, since the end that a stop sends no longer gets past that part.
///
/// The other track takes the stop's end as always: cut short before its first data, it would leave
/// the file with a track that no player understands.
fn end_failed_track(pipeline: &gst::Pipeline, failed: &str) -> eyre::Result<()> {
    // An element that fails says so itself, or the queue that feeds it does.
    let queues: &[&str] = match failed {
        // The backlog feeds the stills too.
        "encoder" | "backlog" => &["encoded_video", "stills"],
        "audio_encoder" | "mixed" => &["encoded_audio"],
        _ => &["encoded_audio", "encoded_video", "stills"],
    };
    for queue in queues {
        static_pad(&element(pipeline, queue)?, "sink")?.send_event(gst::event::Eos::new());
    }
    Ok(())
}

/// Reads the bus for the whole capture and reports its progress.
///
/// When a source ends or a part of the capture fails, the capture's owner stops it, which
/// finalizes the video with what was recorded until then; after a failure the finished capture is
/// a failed one, with its reason, so the recording says what is missing.
/// It fails at once when the part that writes the file does, and before the encoder has put out
/// a frame, when there is no video to keep and another encoder may write the file instead.
pub(super) fn watch_bus(
    pipeline: &gst::Pipeline,
    encoded: watch::Receiver<bool>,
) -> eyre::Result<watch::Receiver<Progress>> {
    let bus = pipeline
        .bus()
        .ok_or_eyre("the capture pipeline has no bus")?;
    let (progress, receiver) = watch::channel(Progress::Running);
    let mut messages = bus.stream();
    let pipeline = pipeline.downgrade();
    tokio::spawn(async move {
        let mut failure = None;
        while let Some(message) = messages.next().await {
            let next = match message.view() {
                gst::MessageView::Eos(_) => match failure.take() {
                    Some(reason) => Progress::Failed(reason),
                    None => Progress::Finished,
                },
                gst::MessageView::Error(err) => {
                    let from = message
                        .src()
                        .map_or_else(Default::default, gst::Object::name);
                    let reason = format!("{from} failed: {}", err.error());
                    tracing::warn!(%reason, debug = ?err.debug(), "a part of the capture failed");
                    match from.as_str() {
                        "mux" | "file" => Progress::Failed(reason),
                        _ if !*encoded.borrow() => Progress::Failed(reason),
                        // A source ends its own stream, behind what it has delivered.
                        "src" | "mic" => {
                            failure.get_or_insert(reason);
                            Progress::Ending
                        }
                        _ => {
                            if let Some(pipeline) = pipeline.upgrade() {
                                // Its queue may be full, and then takes the end only with time.
                                tokio::task::spawn_blocking(move || {
                                    if let Err(err) = end_failed_track(&pipeline, &from) {
                                        tracing::error!(?err, "failed to end the failed track");
                                    }
                                });
                            }
                            failure.get_or_insert(reason);
                            Progress::Ending
                        }
                    }
                }
                gst::MessageView::Application(application)
                    if application
                        .structure()
                        .is_some_and(|structure| structure.name() == SOURCE_ENDED) =>
                {
                    Progress::Ending
                }
                _ => continue,
            };
            // Only the first sign of the capture ending counts; the stop's own end of stream
            // reaches the sources too.
            if matches!(next, Progress::Ending) && !matches!(*progress.borrow(), Progress::Running)
            {
                continue;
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

/// Ends every stream but the microphone's own source, so the muxer finalizes the file; returns
/// whether every part took the end.
///
/// A stalled `pulsesrc` holds its streaming lock while it waits for audio, so an end of stream
/// sent to it, as one sent to the whole pipeline is, would wait as long as the stall lasts.
/// The microphone's queue takes the end instead, behind the audio already waiting there; what
/// the microphone delivers after it comes after the stop and is left out.
pub(super) fn end_streams(pipeline: &gst::Pipeline) -> eyre::Result<bool> {
    let screen = element(pipeline, "src")?.send_event(gst::event::Eos::new());
    let silence = element(pipeline, "silence")?.send_event(gst::event::Eos::new());
    let microphone =
        static_pad(&element(pipeline, "audio")?, "sink")?.send_event(gst::event::Eos::new());
    Ok(screen && silence && microphone)
}

/// Whether the encoder has put out its first frame, so a take counts as started only once its
/// video is being written, and an encoder that cannot work here fails the start.
pub(super) fn first_encoded(pipeline: &gst::Pipeline) -> eyre::Result<watch::Receiver<bool>> {
    let output = static_pad(&element(pipeline, "encoder")?, "src")?;
    let (sender, receiver) = watch::channel(false);
    output.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        sender.send_replace(true);
        gst::PadProbeReturn::Remove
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
    // The gate before the frame rate converter already put the frame on the cut timeline.
    let at = timing.file_position(buffer.pts()?.nseconds())?;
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
    mut encoded: watch::Receiver<bool>,
    timing: &Timing,
    mut progress: watch::Receiver<Progress>,
) -> eyre::Result<VideoMapping> {
    let mut started = timing.started();
    let committed = encoded.clone();
    let ready = async {
        let mapping = mapping
            .await
            .wrap_err("the capture stopped before its first frame")?;
        started
            .wait_for(|started| *started)
            .await
            .wrap_err("the capture stopped before it started")?;
        encoded
            .wait_for(|encoded| *encoded)
            .await
            .wrap_err("the capture stopped before it encoded a frame")?;
        eyre::Ok(mapping)
    };
    tokio::pin!(ready);
    let ended = tokio::select! {
        biased;
        mapping = &mut ready => return mapping,
        ended = async {
            progress
                .wait_for(|progress| !matches!(progress, Progress::Running))
                .await
                .map(|progress| progress.clone())
        } => ended,
    };
    // From the first encoded frame on the take is kept however it goes on, so it did start; a
    // frame is only encoded once everything else has started.
    if *committed.borrow() {
        return ready.await;
    }
    match ended {
        Ok(Progress::Failed(err)) => eyre::bail!("the capture failed to start: {err}"),
        _ => eyre::bail!("the capture ended before it started"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::video::VideoSize;

    /// The GStreamer built into the binary has every element of a capture in either session, and
    /// the plugin for NVIDIA's encoder, whose element exists only where there is such a GPU.
    #[test]
    fn every_element_of_a_capture_is_built_in() -> eyre::Result<()> {
        gst::init()?;
        let size = VideoSize {
            width: 2,
            height: 2,
        };
        for source in [screen_source(-1, 0), super::super::x11::source(size)] {
            let video = Path::new("/dev/null");
            gst::parse::launch(&description(&source, MICROPHONE, video, Encoder::X264))?;
        }
        assert!(gst::Registry::get().find_plugin("nvcodec").is_some());
        Ok(())
    }

    /// Each encoder this machine has turns frames into High profile H.264 that the MP4 holds and
    /// the frame reader decodes, at their times.
    #[test]
    fn every_encoder_here_writes_a_video_the_reader_decodes() -> eyre::Result<()> {
        gst::init()?;
        let folder = std::env::temp_dir().join(format!("screenyap-encoder-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        for encoder in Encoder::candidates() {
            let video = folder.join(format!("{encoder:?}.mp4"));
            let pipeline = gst::parse::launch(&format!(
                "videotestsrc num-buffers=120 pattern=ball \
                 ! video/x-raw,width=640,height=360,framerate={FRAMES_PER_SECOND}/1 \
                 ! {encoder} ! video/x-h264,profile=high \
                 ! mp4mux fragment-duration=1000 ! filesink location=\"{path}\"",
                encoder = encoder.description(),
                path = video.display(),
            ))?;
            pipeline.set_state(gst::State::Playing)?;
            let bus = pipeline.bus().ok_or_eyre("the pipeline has no bus")?;
            let ended = bus.timed_pop_filtered(
                gst::ClockTime::from_seconds(60),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            );
            pipeline.set_state(gst::State::Null)?;
            assert!(
                ended.is_some_and(|message| matches!(message.view(), gst::MessageView::Eos(_))),
                "{encoder:?} did not finish"
            );

            let wanted = [Duration::from_millis(500), Duration::from_millis(1_500)];
            let frames = crate::platform::read_frames(&video, &wanted, |_, frame| frame)?;
            let at: Vec<Duration> = frames.iter().map(|frame| frame.at).collect();
            assert_eq!(at, wanted, "{encoder:?}");
        }
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }

    /// The capture's pipeline over a live test screen and microphone, writing to `video` on
    /// `timing`'s timeline.
    fn test_capture(video: &Path, timing: &Arc<Timing>) -> eyre::Result<gst::Pipeline> {
        let pipeline = gst::parse::launch(&description(
            "videotestsrc name=src is-live=true ! video/x-raw,width=320,height=180",
            "audiotestsrc name=mic is-live=true",
            video,
            Encoder::X264,
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| eyre::eyre!("not a pipeline"))?;
        start_tracks_together(&pipeline, timing)?;
        // Nothing takes the frames here, which the appsink would otherwise wait for at the end.
        element(&pipeline, "frames")?.set_property("wait-on-eos", false);
        Ok(pipeline)
    }

    /// Set in the child process that [`a_capture_killed_mid_take_leaves_a_video_that_plays`]
    /// kills, to the video it records.
    const KILLED_CAPTURE: &str = "SCREENYAP_TEST_KILLED_CAPTURE";

    /// A capture whose process is killed mid-take, as a crash ends it, leaves a video that plays
    /// with the microphone's audio beside it, up to its last whole fragment.
    #[test]
    fn a_capture_killed_mid_take_leaves_a_video_that_plays() -> eyre::Result<()> {
        use std::os::unix::process::ExitStatusExt as _;

        /// The signal number of `SIGKILL` on Linux.
        const SIGKILL: i32 = 9;

        gst::init()?;
        // The child: record until killed.
        if let Some(video) = std::env::var_os(KILLED_CAPTURE) {
            let pipeline = test_capture(Path::new(&video), &Arc::new(Timing::new()))?;
            pipeline.set_state(gst::State::Playing)?;
            loop {
                std::thread::park();
            }
        }

        let folder = tempfile::tempdir()?;
        let video = folder.path().join("killed.mp4");
        // This test, run again in a child process, records the video, so the kill ends the
        // process that writes it and leaves the file as a crash would.
        let (_, module) = module_path!()
            .split_once("::")
            .ok_or_eyre("the module path has no crate")?;
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                &format!("{module}::a_capture_killed_mid_take_leaves_a_video_that_plays"),
                "--exact",
            ])
            .env(KILLED_CAPTURE, &video)
            .stdout(std::process::Stdio::null())
            .spawn()?;
        // `mp4mux` writes a `moof` box for each track every second, so six of them on disk mean
        // about three seconds were recorded.
        let moof_boxes = |video: &Path| {
            std::fs::read(video).map_or(0, |bytes| {
                bytes.windows(4).filter(|window| *window == b"moof").count()
            })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while moof_boxes(&video) < 6
            && std::time::Instant::now() < deadline
            && child.try_wait()?.is_none()
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        // A child that already ended is not killed, and its status says how it ended instead.
        let _ignored = child.kill();
        let status = child.wait()?;
        assert_eq!(status.signal(), Some(SIGKILL), "the capture ended {status}");
        assert!(
            moof_boxes(&video) >= 6,
            "the capture did not write three fragments"
        );

        // The first two seconds play, although the header still states no length and the file
        // may end inside a fragment.
        let wanted = [Duration::from_millis(500), Duration::from_millis(1_500)];
        // Each frame keeps its own time, which the start of the take places off the wanted ones.
        let played = crate::platform::read_frames(&video, &wanted, |_, frame| frame.at)?;
        assert_eq!(played.len(), wanted.len(), "only {played:?} play");
        // The microphone's tone is in them too, not only the silence it is mixed over, as the
        // transcription reads it.
        let pieces = crate::transcribe::audio::decode(&video)?;
        let sample_at = |at: Duration| {
            usize::try_from(
                at.as_micros() * u128::from(crate::transcribe::audio::SAMPLE_RATE) / 1_000_000,
            )
            .ok()
        };
        let tone = pieces
            .iter()
            .find_map(|piece| {
                let from = sample_at(wanted[0].checked_sub(piece.offset)?)?;
                let to = sample_at(wanted[1].checked_sub(piece.offset)?)?;
                piece.samples.get(from..to)
            })
            .ok_or_eyre("the audio does not cover the first two seconds")?;
        // Every tenth of a second carries it, so a microphone that drops out cannot hide behind
        // a moment of tone.
        let tenth = sample_at(Duration::from_millis(100)).ok_or_eyre("no sample rate")?;
        let levels: Vec<f64> = tone
            .chunks(tenth)
            .map(|chunk| {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "a tenth of a second of samples is far below f64's exact integers"
                )]
                let count = chunk.len() as f64;
                (chunk
                    .iter()
                    .map(|sample| f64::from(sample * sample))
                    .sum::<f64>()
                    / count)
                    .sqrt()
            })
            .collect();
        assert!(
            levels.iter().all(|level| *level > 0.1),
            "the microphone's tone is at {levels:?}"
        );
        Ok(())
    }

    /// A microphone whose thread is stuck, as a stalled `pulsesrc` is in its read, does not hold
    /// back the video: its fragments keep reaching the disk, the stop finishes, and the video
    /// runs through the stall.
    #[test]
    fn a_stalled_microphone_does_not_hold_back_the_video() -> eyre::Result<()> {
        gst::init()?;
        let folder = std::env::temp_dir().join(format!("screenyap-stall-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let video = folder.join("stalled.mp4");
        let pipeline = test_capture(&video, &Arc::new(Timing::new()))?;
        // From 2 s on, the microphone's thread waits until the test lets it go.
        let stall = Arc::new((parking_lot::Mutex::new(true), parking_lot::Condvar::new()));
        let held = Arc::clone(&stall);
        static_pad(&element(&pipeline, "mic")?, "src")?.add_probe(
            gst::PadProbeType::BUFFER,
            move |_, info| {
                if info
                    .buffer()
                    .and_then(|buffer| buffer.pts())
                    .is_some_and(|pts| pts.seconds() >= 2)
                {
                    let (stalled, release) = &*held;
                    let mut stalled = stalled.lock();
                    while *stalled {
                        release.wait(&mut stalled);
                    }
                }
                gst::PadProbeReturn::Ok
            },
        );
        pipeline.set_state(gst::State::Playing)?;
        // The mixer fills the stall with silence 3 s late, so the file grows again from 5 s on.
        std::thread::sleep(Duration::from_millis(5_500));
        let during = std::fs::metadata(&video)?.len();
        std::thread::sleep(Duration::from_millis(2_500));
        let later = std::fs::metadata(&video)?.len();
        // What reached the disk during the stall plays before the stop finalizes anything.
        let snapshot = folder.join("snapshot.mp4");
        std::fs::copy(&video, &snapshot)?;
        end_streams(&pipeline)?;
        let bus = pipeline.bus().ok_or_eyre("the pipeline has no bus")?;
        let ended = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(30),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let (stalled, release) = &*stall;
        *stalled.lock() = false;
        release.notify_all();
        pipeline.set_state(gst::State::Null)?;
        assert!(later > during, "the file stopped growing at {during} bytes");
        assert!(
            ended.is_some_and(|message| matches!(message.view(), gst::MessageView::Eos(_))),
            "the capture did not finish"
        );
        // The stall began at 2 s, and the mixer fills it 3 s late, a fragment at a time.
        let during_stall = [Duration::from_millis(3_500)];
        let written = crate::platform::read_frames(&snapshot, &during_stall, |_, frame| frame.at)?;
        assert_eq!(
            written.len(),
            1,
            "no video from the stall reached the disk before the stop"
        );
        let wanted = [Duration::from_secs(7)];
        let late = crate::platform::read_frames(&video, &wanted, |_, frame| frame.at)?;
        assert_eq!(late.len(), 1, "the video ends before the stall did");
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }

    /// The muted stretch begins and ends at the first sample at or after its times, as a cut does.
    #[test]
    fn a_muted_stretch_ends_on_whole_samples() -> eyre::Result<()> {
        gst::init()?;
        let layout =
            gst_audio::AudioInfo::builder(gst_audio::AudioFormat::S16le, 48_000, 1).build()?;
        let timing = Timing::new();
        // Samples are 20.8 µs apart, so these fall after the second and after the fourth.
        timing.mute(1_000_030_000);
        timing.unmute(1_000_070_000);
        let mut buffer = gst::Buffer::from_mut_slice(vec![1_u8; 12]);
        buffer
            .make_mut()
            .set_pts(gst::ClockTime::from_nseconds(1_000_000_000));
        silence_muted(&mut buffer, &layout, &timing);
        let bytes = buffer.map_readable()?;
        assert_eq!(bytes.as_slice(), [1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1]);
        Ok(())
    }

    /// Makes `encoder` refuse everything after its first `buffers`, and report that itself if it
    /// `reports`, as some encoders leave that to the element that feeds them.
    fn fail_after(encoder: &gst::Element, buffers: i32, reports: bool) -> eyre::Result<()> {
        let left = AtomicI32::new(buffers);
        let failing = encoder.clone();
        static_pad(encoder, "sink")?.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if left.fetch_sub(1, Ordering::Relaxed) > 0 {
                return gst::PadProbeReturn::Ok;
            }
            if reports {
                gst::element_error!(failing, gst::StreamError::Encode, ("out of order"));
            }
            info.flow_res = Err(gst::FlowError::Error);
            gst::PadProbeReturn::Handled
        });
        Ok(())
    }

    /// A capture whose sound fails keeps the video recorded until the stop that follows.
    #[tokio::test]
    async fn a_failed_audio_encoder_leaves_the_video() -> eyre::Result<()> {
        gst::init()?;
        for reports in [true, false] {
            let folder = tempfile::tempdir()?;
            let video = folder.path().join("failed.mp4");
            let pipeline = test_capture(&video, &Arc::new(Timing::new()))?;
            let mut progress = watch_bus(&pipeline, first_encoded(&pipeline)?)?;
            // The sound comes in hundredths of a second.
            fail_after(&element(&pipeline, "audio_encoder")?, 150, reports)?;
            pipeline.set_state(gst::State::Playing)?;
            progress
                .wait_for(|progress| !matches!(progress, Progress::Running))
                .await?;
            end_streams(&pipeline)?;
            let ended = tokio::time::timeout(
                Duration::from_secs(30),
                progress.wait_for(|progress| matches!(progress, Progress::Failed(_))),
            )
            .await??
            .clone();
            pipeline.set_state(gst::State::Null)?;
            assert!(
                matches!(&ended, Progress::Failed(why) if why.contains("failed")),
                "{ended:?}"
            );
            let times = [Duration::ZERO, Duration::from_secs(1)];
            let played = crate::platform::read_frames(&video, &times, |at, _| at)?;
            assert_eq!(played, times, "reported: {reports}");
        }
        Ok(())
    }

    /// A capture whose encoder fails, even right after its first frame, has started and keeps
    /// every frame encoded until then; one whose encoder never puts out a frame does not start.
    #[tokio::test]
    async fn a_failed_encoder_leaves_every_frame_it_encoded() -> eyre::Result<()> {
        gst::init()?;
        for (frames, reports) in [(0, true), (1, true), (90, true), (90, false)] {
            let folder = tempfile::tempdir()?;
            let video = folder.path().join("failed.mp4");
            let timing = Arc::new(Timing::new());
            let pipeline = test_capture(&video, &timing)?;
            let area = Rect {
                x: 0.0,
                y: 0.0,
                width: 320.0,
                height: 180.0,
            };
            let mapping = size_from_negotiated_caps(&pipeline, area, area)?;
            let encoded = first_encoded(&pipeline)?;
            let mut progress = watch_bus(&pipeline, encoded.clone())?;
            fail_after(&element(&pipeline, "encoder")?, frames, reports)?;
            pipeline.set_state(gst::State::Playing)?;
            let started = wait_for_start(mapping, encoded, &timing, progress.clone()).await;
            assert_eq!(started.is_ok(), frames > 0, "{started:?}");
            if frames > 0 {
                progress
                    .wait_for(|progress| !matches!(progress, Progress::Running))
                    .await?;
                end_streams(&pipeline)?;
            }
            let ended = tokio::time::timeout(
                Duration::from_secs(30),
                progress.wait_for(|progress| matches!(progress, Progress::Failed(_))),
            )
            .await??
            .clone();
            pipeline.set_state(gst::State::Null)?;
            let reason = if reports { "out of order" } else { "failed" };
            assert!(
                matches!(&ended, Progress::Failed(why) if why.contains(reason)),
                "{ended:?}"
            );
            let Some(last) = u32::try_from(frames)?.checked_sub(1) else {
                continue;
            };
            // The reader finds no frame for a time past the last one's.
            let frame = Duration::from_secs(1) / FRAMES_PER_SECOND;
            let times = [frame * last, frame * (last + 2)];
            let played = crate::platform::read_frames(&video, &times, |at, _| at)?;
            assert_eq!(
                played,
                [frame * last],
                "{frames} frames, reported: {reports}"
            );
        }
        Ok(())
    }

    /// While the microphone is muted, as for the start chime, the take is silent, and nothing in
    /// it moves: what is heard before and after stays at its own time.
    #[test]
    fn a_muted_microphone_is_silent_and_moves_nothing() -> eyre::Result<()> {
        gst::init()?;
        let folder = tempfile::tempdir()?;
        let video = folder.path().join("muted.mp4");
        let timing = Arc::new(Timing::new());
        let pipeline = test_capture(&video, &timing)?;
        let running = || {
            pipeline
                .current_running_time()
                .map(gst::ClockTime::nseconds)
                .ok_or_eyre("the pipeline is not running")
        };
        let position = |running| {
            timing
                .position(running)
                .ok_or_eyre("the capture never started")
        };
        pipeline.set_state(gst::State::Playing)?;
        std::thread::sleep(Duration::from_secs(1));
        let from = running()?;
        timing.mute(from);
        std::thread::sleep(Duration::from_secs(1));
        let until = running()?;
        timing.unmute(until);
        std::thread::sleep(Duration::from_secs(1));
        let (from, until, stopped) = (position(from)?, position(until)?, position(running()?)?);
        end_streams(&pipeline)?;
        let bus = pipeline.bus().ok_or_eyre("the pipeline has no bus")?;
        let ended = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(30),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipeline.set_state(gst::State::Null)?;
        assert!(
            ended.is_some_and(|message| matches!(message.view(), gst::MessageView::Eos(_))),
            "the capture did not finish"
        );

        // The loudest sample in a stretch of the take, which has all of its samples.
        let pieces = crate::transcribe::audio::decode(&video)?;
        let loudest = |start: Duration, end: Duration| {
            let rate = f64::from(crate::transcribe::audio::SAMPLE_RATE);
            let (count, loudest) = pieces
                .iter()
                .flat_map(|piece| {
                    piece.samples.iter().enumerate().filter(move |(index, _)| {
                        #[expect(clippy::cast_precision_loss, reason = "a few seconds of samples")]
                        let at = piece.offset.as_secs_f64() + *index as f64 / rate;
                        (start.as_secs_f64()..end.as_secs_f64()).contains(&at)
                    })
                })
                .fold((0_u32, 0.0_f32), |(count, loudest), (_, sample)| {
                    (count + 1, loudest.max(sample.abs()))
                });
            let expected = end.saturating_sub(start).as_secs_f64() * rate;
            assert!(
                (f64::from(count) - expected).abs() < rate * 0.01,
                "{count} of {expected} samples from {start:?} to {end:?}"
            );
            loudest
        };
        // The encoder's own delay and the resampling blur each edge by a few milliseconds.
        let edge = Duration::from_millis(60);
        let before = loudest(from.saturating_sub(edge * 3), from.saturating_sub(edge));
        let during = loudest(from + edge, until.saturating_sub(edge));
        let after = loudest(until + edge, until + edge * 3);
        assert!(
            before > 0.1 && during < 0.01 && after > 0.1,
            "loudest before {before}, during {during} and after {after}"
        );
        // The video runs through it, up to the stop.
        let wanted = [
            from,
            until,
            stopped.saturating_sub(Duration::from_millis(200)),
        ];
        let played = crate::platform::read_frames(&video, &wanted, |_, frame| frame.at)?;
        assert_eq!(played.len(), wanted.len(), "only {played:?} play");
        assert!(
            played
                .iter()
                .zip(&wanted)
                .all(|(played, wanted)| played.abs_diff(*wanted) < Duration::from_millis(100)),
            "{played:?} play for {wanted:?}"
        );
        Ok(())
    }

    /// An encoder far behind the screen still gets the first frame and the newest ones, so the
    /// video runs from time zero up to the stop, even when the encoder takes its time to start.
    #[test]
    fn a_slow_encoder_gets_the_first_and_the_newest_frames() -> eyre::Result<()> {
        gst::init()?;
        let pipeline = gst::parse::launch(&format!(
            "videotestsrc num-buffers=600 ! video/x-raw,width=64,height=36,framerate=60/1 \
             ! {BACKLOG} ! identity name=encoder sleep-time=2000 \
             ! appsink name=frames sync=false"
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| eyre::eyre!("not a pipeline"))?;
        shed_oldest_once_started(&element(&pipeline, "backlog")?)?;
        // The encoder starts slowly: the backlog is full before it takes the first frame, which
        // waits behind the segment the encoder is still taking.
        static_pad(&element(&pipeline, "encoder")?, "sink")?.add_probe(
            gst::PadProbeType::EVENT_DOWNSTREAM,
            |_, info| {
                if matches!(
                    info.event().map(|event| event.view()),
                    Some(gst::EventView::Segment(_))
                ) {
                    std::thread::sleep(Duration::from_millis(300));
                }
                gst::PadProbeReturn::Ok
            },
        );
        let frames = element(&pipeline, "frames")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| eyre::eyre!("not an appsink"))?;
        pipeline.set_state(gst::State::Playing)?;
        let mut times = Vec::new();
        while let Ok(sample) = frames.pull_sample() {
            times.extend(sample.buffer().and_then(gst::BufferRef::pts));
        }
        pipeline.set_state(gst::State::Null)?;
        let first = times.first().ok_or_eyre("no frame reached the encoder")?;
        let last = times.last().ok_or_eyre("no frame reached the encoder")?;
        assert_eq!((first.mseconds(), last.mseconds()), (0, 9_983));
        Ok(())
    }
}
