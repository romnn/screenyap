//! The GStreamer pipeline: what it is made of, and the probes and bus watcher that tie it to the
//! capture's timeline.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use futures_util::StreamExt as _;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
use tokio::sync::{oneshot, watch};

use super::crop::{CropPlan, PixelSize};
use crate::geometry::Rect;
use crate::platform::timing::Timing;
use crate::platform::{Cancellation, FRAMES_PER_SECOND};
use crate::video::{Frame, VideoMapping};

/// How long the screen source may go without a new frame before it repeats the last one.
///
/// `videorate` gives each output frame the input frame nearest in time, so after an idle gap it
/// would show new ink up to half the gap early; repeating frames keeps that under half a frame.
const KEEPALIVE_MS: u32 = 1000 / FRAMES_PER_SECOND;

/// How long starting a capture may take.
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// The name of the application message a source posts when its stream ends.
const SOURCE_ENDED: &str = "screenyap-source-ended";

/// How the capture is going.
///
/// The encoder's first frame and a failure meet here, so whether the take started has one answer:
/// until that frame another encoder may write the file instead, and from it on the file is kept.
#[derive(Clone, Debug)]
pub(super) enum Progress {
    /// No frame is encoded yet.
    Starting,
    /// The capture ended before it started, for this reason.
    Rejected(String),
    Running,
    /// A source stopped, or a part failed for this reason; the capture's owner now stops it.
    Ending(Option<String>),
    /// The video is finalized.
    Finished,
    Failed(String),
}

impl Progress {
    /// The encoder put out its first frame.
    fn start(&mut self) -> bool {
        let starts = matches!(self, Self::Starting);
        if starts {
            *self = Self::Running;
        }
        starts
    }

    /// The capture has to end, because of `failure` if there is one; the first one counts.
    fn end(&mut self, failure: Option<String>) -> bool {
        *self = match self {
            Self::Starting => Self::Rejected(failure.unwrap_or_else(|| "it ended".to_owned())),
            Self::Running => Self::Ending(failure),
            Self::Ending(None) if failure.is_some() => Self::Ending(failure),
            _ => return false,
        };
        true
    }

    /// Nothing more reaches the file, because of `failure` unless it is finalized.
    fn finish(&mut self, failure: Option<String>) -> bool {
        let ended = self.end(failure);
        let Self::Ending(failure) = self else {
            return ended;
        };
        *self = failure.take().map_or(Self::Finished, Self::Failed);
        true
    }
}

pub(super) fn shut_down(pipeline: &gst::Pipeline) {
    if let Err(err) = pipeline.set_state(gst::State::Null) {
        tracing::warn!(?err, "failed to stop the capture pipeline");
    }
}

/// The screen source reading PipeWire node `node` through the portal's connection `fd`.
///
/// It copies each frame, so that no other thread holds one of PipeWire's buffers.
/// Without the copy, whichever thread drops a frame last gives its buffer back, which can deadlock
/// with the source and leave a take that neither goes on nor ends.
///
/// It asks for four buffers at least, the most KDE Plasma offers, where its default is eight.
/// If two were enough, Sway would give two instead of sixteen, and a busy machine misses frames.
pub(super) fn screen_source(fd: i32, node: u32) -> String {
    format!(
        "pipewiresrc name=src fd={fd} path={node} do-timestamp=true always-copy=true min-buffers=4 \
         keepalive-time={KEEPALIVE_MS} \
         ! {UPRIGHT}"
    )
}

/// Turns a picture as the user sees it, in 8-bit color.
///
/// The portal of wlroots shares a monitor's picture as it lies in the buffer: that of a rotated
/// monitor with how to turn it, and one rendered in 10-bit color in that format.
/// Other portals share it turned and in 8-bit color, which passes both elements untouched.
///
/// Left to choose, `videoconvert` would keep the 10 bits, in a format that every later step takes
/// far longer for.
const UPRIGHT: &str = "videoconvert n-threads=4 dither=none \
    ! video/x-raw,format={BGRx,RGBx,xRGB,xBGR,BGRA,RGBA,ARGB,ABGR,BGR,RGB} \
    ! videoflip name=turn video-direction=auto";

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

/// The queue the screen's frames wait in for the encoder, named `backlog`: 3 s of video or about
/// 512 MB, whichever comes first.
///
/// The frames wait uncompressed, 15 MB each at 2560×1440, and an encoder that falls behind for
/// good does so on a busy machine, which needs its memory.
///
/// It waits for the encoder until the first frame has left it, which [`shed_oldest_once_started`]
/// then makes it drop its oldest frames when full.
pub(super) const BACKLOG: &str =
    "queue name=backlog max-size-buffers=0 max-size-bytes=536870912 max-size-time=3000000000";

/// The queue the encoded video waits in while the disk keeps a write waiting, named
/// `encoded_video`: 500 MB, which is many minutes of it, or 300,000 frames, which is 83 minutes.
///
/// A disk that never comes back does not fill the memory: once the queue is full, the encoder
/// waits, and the backlog drops its oldest frames.
/// The number counts too, since a frame of a still screen takes far more memory than its few bytes.
const VIDEO_FOR_DISK: &str = "queue name=encoded_video \
     max-size-time=0 max-size-bytes=500000000 max-size-buffers=300000";

/// The queue the encoded sound waits in meanwhile, named `encoded_audio`: 50 MB or 300,000 packets,
/// which is 106 minutes, and as many of silence.
///
/// Once it is full it drops new sound instead of holding back the microphone, whose uncompressed
/// sound would wait then, and [`end_without_sound`] ends the capture.
const SOUND_FOR_DISK: &str = "queue name=encoded_audio leaky=upstream \
     max-size-time=0 max-size-bytes=50000000 max-size-buffers=300000";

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
    // The microphone never waits on the video encoder, which `mp4mux` interleaves it with: a
    // blocked `pulsesrc` overruns and loses speech.
    // Its sound waits after the AAC encoder, at about 10 KB a second, so the queues before that
    // need no bound.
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
         split. ! queue max-size-buffers=2 leaky=downstream \
             ! videoconvert ! video/x-raw,format=BGRx \
             ! appsink name=frames max-buffers=1 drop=true sync=false async=false \
         split.src_1 ! {video_encoder} \
             ! video/x-h264,profile=high ! {VIDEO_FOR_DISK} ! mux. \
         {microphone} ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=1 \
             ! queue name=audio max-size-time=0 max-size-buffers=0 max-size-bytes=0 ! speech. \
         audiotestsrc name=silence is-live=true wave=silence \
             ! audio/x-raw,rate=48000,channels=1 ! speech. \
         audiomixer name=speech latency=3000000000 discont-wait=0 alignment-threshold=0 \
             ! audio/x-raw,rate=48000,channels=1 \
             ! queue name=mixed max-size-time=0 max-size-buffers=0 max-size-bytes=0 \
             ! avenc_aac name=audio_encoder \
             ! {SOUND_FOR_DISK} \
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

/// Keeps the first picture from being turned by a quarter when it already has its monitor's shape.
///
/// Hyprland shares the picture of a turned monitor upright since 0.57, but its portal up to 1.5.0
/// still says to turn it.
///
/// `monitor` is how the monitor stood at the start, so a turn that comes with a later picture is
/// believed: it changes the picture's size, which ends the recording.
fn ignore_wrong_turn(pictures: &gst::Pad, monitor: Rect) {
    let probed = gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER;
    pictures.add_probe(probed, move |pictures, info| {
        if info.buffer().is_some() {
            return gst::PadProbeReturn::Remove;
        }
        let Some(gst::EventView::Tag(tag)) = info.event().map(|event| event.view()) else {
            return gst::PadProbeReturn::Ok;
        };
        let quarter = tag
            .tag()
            .get::<gst::tags::ImageOrientation>()
            .is_some_and(|turn| turn.get().ends_with("90") || turn.get().ends_with("270"));
        let size = pictures.current_caps().and_then(|caps| picture_size(&caps));
        // The shape does not tell for a square monitor, so the portal is believed.
        let same_shape = size.is_some_and(|PixelSize { width, height }| {
            (width > height && monitor.width > monitor.height)
                || (width < height && monitor.width < monitor.height)
        });
        if quarter && same_shape {
            gst::PadProbeReturn::Drop
        } else {
            gst::PadProbeReturn::Ok
        }
    });
}

/// The size of the pictures that `caps` describe.
fn picture_size(caps: &gst::CapsRef) -> Option<PixelSize> {
    let picture = caps.structure(0)?;
    Some(PixelSize {
        width: u32::try_from(picture.get::<i32>("width").ok()?).ok()?,
        height: u32::try_from(picture.get::<i32>("height").ok()?).ok()?,
    })
}

/// Sets the crop and the video size once the picture's pixel size is known, and reports the
/// mapping from desktop coordinates to video pixels through the returned channel.
///
/// The picture's pixels can differ from desktop coordinates, under fractional scaling for one,
/// so the crop can only be computed from the negotiated caps.
///
/// The video keeps the size of the first picture, and an MP4 cannot change it, so the capture ends
/// when a later one has another size, because the monitor was turned or its resolution changed.
pub(super) fn size_from_negotiated_caps(
    pipeline: &gst::Pipeline,
    monitor: Rect,
    region: Rect,
) -> eyre::Result<oneshot::Receiver<VideoMapping>> {
    if let Some(turn) = pipeline.by_name("turn") {
        ignore_wrong_turn(&static_pad(&turn, "sink")?, monitor);
    }
    let crop = element(pipeline, "crop")?;
    let size = element(pipeline, "size")?;
    let pictures = static_pad(&crop, "sink")?;
    // Setting the crop and the size asks every element before them to negotiate again. PipeWire's
    // source does so by leaving the stream and joining it anew, which loses the first picture, the
    // only one of a still screen, and which the portal of wlroots does not survive. Its format does
    // not depend on either, so it does not hear of them.
    pictures.add_probe(gst::PadProbeType::EVENT_UPSTREAM, |_, info| {
        match info.event().map(|event| event.type_()) {
            Some(gst::EventType::Reconfigure) => gst::PadProbeReturn::Drop,
            _ => gst::PadProbeReturn::Ok,
        }
    });
    let (sender, receiver) = oneshot::channel();
    let start = parking_lot::Mutex::new(Start {
        negotiated: None,
        report: Some(sender),
    });
    let probed = gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER;
    pictures.add_probe(probed, move |pictures, info| {
        // PipeWire's source says how to turn a picture only with the first one, after announcing
        // the size it has unturned, so the size is final once that picture is here.
        if info.buffer().is_some() {
            let mut start = start.lock();
            if let Some((_, mapping)) = start.negotiated
                && let Some(report) = start.report.take()
                && report.send(mapping).is_err()
            {
                tracing::debug!("capture start was abandoned");
            }
            return gst::PadProbeReturn::Ok;
        }
        let Some(gst::EventView::Caps(caps)) = info.event().map(|event| event.view()) else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(pixels) = picture_size(caps.caps()) else {
            return gst::PadProbeReturn::Ok;
        };
        let (settled, last) = {
            let start = start.lock();
            (start.report.is_none(), start.negotiated)
        };
        if last.is_some_and(|(last, _)| last == pixels) {
            return gst::PadProbeReturn::Ok;
        }
        if settled {
            tracing::warn!(
                ?pixels,
                "the monitor changed its size; ending the recording"
            );
            pictures.send_event(gst::event::Eos::new());
            return gst::PadProbeReturn::Drop;
        }
        let plan = CropPlan::new(monitor, region, pixels);
        tracing::info!(?pixels, ?plan, "capture negotiated");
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
        start.lock().negotiated = Some((pixels, plan.mapping));
        gst::PadProbeReturn::Ok
    });
    Ok(receiver)
}

/// What the start of a capture has yet to learn of its pictures.
struct Start {
    /// The pictures' size as announced last, and the mapping it leads to.
    negotiated: Option<(PixelSize, VideoMapping)>,
    /// Whom to tell the mapping once the first picture is here.
    report: Option<oneshot::Sender<VideoMapping>>,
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
    let gate = static_pad(&element(pipeline, "rate")?, "sink")?;
    let gate_timing = Arc::clone(timing);
    gate.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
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

/// Keeps each encoder's failure to its own track, which ends with what the encoder has put out.
///
/// The parts before a failed encoder would otherwise fail one after another, down to the source
/// and the other track, and the end that a stop sends would no longer reach the muxer, which
/// finalizes the video only once both tracks have ended.
pub(super) fn contain_failures(pipeline: &gst::Pipeline) -> eyre::Result<()> {
    for (feeder, pad, encoder, output) in [
        ("split", "src_1", "encoder", "encoded_video"),
        ("mixed", "src", "audio_encoder", "encoded_audio"),
    ] {
        let feeder = static_pad(&element(pipeline, feeder)?, pad)?;
        let input = feeder
            .peer()
            .ok_or_else(|| eyre::eyre!("nothing takes what {encoder} is to encode"))?;
        let encoder = element(pipeline, encoder)?;
        let output = static_pad(&element(pipeline, output)?, "sink")?;
        let failed = AtomicBool::new(false);
        let probe = gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM;
        feeder.add_probe(probe, move |_, info| {
            if let Some(buffer) = info.take_buffer() {
                info.flow_res = Ok(gst::FlowSuccess::Ok);
                if failed.load(Ordering::Relaxed) {
                    return gst::PadProbeReturn::Handled;
                }
                match input.chain(buffer) {
                    Ok(_) => {}
                    // The pipeline is shutting down.
                    Err(gst::FlowError::Flushing) => {
                        info.flow_res = Err(gst::FlowError::Flushing);
                    }
                    Err(err) => {
                        failed.store(true, Ordering::Relaxed);
                        gst::element_error!(
                            encoder,
                            gst::StreamError::Encode,
                            ("it took no more ({err:?})")
                        );
                    }
                }
                return gst::PadProbeReturn::Handled;
            }
            if info
                .event()
                .is_none_or(|event| event.type_() != gst::EventType::Eos)
            {
                return gst::PadProbeReturn::Ok;
            }
            if let Some(end) = info.take_event() {
                // This returns once the encoder has put out what it still held.
                input.send_event(end);
                if !output.pad_flags().contains(gst::PadFlags::EOS) {
                    gst::element_error!(encoder, gst::StreamError::Encode, ("it did not end"));
                    output.send_event(gst::event::Eos::new());
                }
            }
            gst::PadProbeReturn::Handled
        });
    }
    Ok(())
}

/// Ends the capture once sound is lost because the disk has taken nothing for too long.
fn end_without_sound(
    pipeline: &gst::Pipeline,
    progress: &watch::Sender<Progress>,
) -> eyre::Result<()> {
    let progress = progress.clone();
    element(pipeline, "encoded_audio")?.connect("overrun", false, move |_| {
        let reason = "the disk took nothing for so long that no more sound fit in memory";
        progress.send_if_modified(|now| now.end(Some(reason.to_owned())));
        None
    });
    Ok(())
}

/// Follows the whole capture on its bus and from the encoder's first frame.
///
/// When a source ends, or one of them or an encoder fails, the capture's owner stops it, which
/// finalizes the video with what was recorded until then; after a failure the finished capture is
/// a failed one, with its reason, so the recording says what is missing.
/// Any other part would hold back the end that finalizes the video, so its failure ends the
/// capture at once, with the video that is on disk.
pub(super) fn watch_progress(pipeline: &gst::Pipeline) -> eyre::Result<watch::Sender<Progress>> {
    let bus = pipeline
        .bus()
        .ok_or_eyre("the capture pipeline has no bus")?;
    let progress = watch::Sender::new(Progress::Starting);
    end_without_sound(pipeline, &progress)?;
    static_pad(&element(pipeline, "encoder")?, "src")?.add_probe(gst::PadProbeType::BUFFER, {
        let progress = progress.clone();
        move |_, _| {
            if progress.send_if_modified(Progress::start) {
                gst::PadProbeReturn::Remove
            } else {
                // The start was rejected, and the file may be another encoder's by now.
                gst::PadProbeReturn::Drop
            }
        }
    });
    tokio::spawn({
        let progress = progress.clone();
        let mut messages = bus.stream();
        async move {
            while let Some(message) = messages.next().await {
                match message.view() {
                    gst::MessageView::Eos(_) => {
                        progress.send_if_modified(|now| now.finish(None));
                    }
                    gst::MessageView::Error(err) => {
                        let from = message
                            .src()
                            .map_or_else(Default::default, gst::Object::name);
                        let reason = Some(format!("{from} failed: {}", err.error()));
                        tracing::warn!(?reason, debug = ?err.debug(), "a part of the capture failed");
                        progress.send_if_modified(|now| match from.as_str() {
                            "src" | "mic" | "encoder" | "audio_encoder" => now.end(reason),
                            _ => now.finish(reason),
                        });
                    }
                    gst::MessageView::Application(application)
                        if application
                            .structure()
                            .is_some_and(|structure| structure.name() == SOURCE_ENDED) =>
                    {
                        progress.send_if_modified(|now| now.end(None));
                    }
                    _ => {}
                }
                if matches!(
                    *progress.borrow(),
                    Progress::Rejected(_) | Progress::Finished | Progress::Failed(_)
                ) {
                    break;
                }
            }
        }
    });
    Ok(progress)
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

/// Waits for the encoder's first frame, so that a take counts as started only once its video is
/// being written, and returns the mapping, which is known before it.
///
/// # Errors
///
/// Returns an error when the capture ended or was taken back before that frame, or the frame did
/// not come in time; another encoder may then write the same file.
pub(super) async fn wait_for_start(
    mapping: oneshot::Receiver<VideoMapping>,
    timing: &Timing,
    progress: &watch::Sender<Progress>,
    cancellation: &Cancellation,
) -> eyre::Result<VideoMapping> {
    let mut changes = progress.subscribe();
    let failure = tokio::select! {
        _ = changes.wait_for(|now| !matches!(now, Progress::Starting)) => None,
        () = tokio::time::sleep(START_TIMEOUT) => Some(if timing.video_started() {
            "the microphone delivered no audio"
        } else {
            "the screen capture delivered no frame"
        }),
        () = cancellation.requested() => Some("it was taken back"),
    };
    if let Some(failure) = failure {
        // The frame may still come first.
        progress.send_if_modified(|now| {
            matches!(now, Progress::Starting) && now.end(Some(failure.to_owned()))
        });
    }
    if let Progress::Rejected(reason) = &*progress.borrow() {
        eyre::bail!("the capture failed to start: {reason}");
    }
    mapping
        .await
        .wrap_err("the capture encoded a frame of unknown size")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use gst::glib;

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
        contain_failures(&pipeline)?;
        // Nothing takes the frames here, which the appsink would otherwise wait for at the end.
        element(&pipeline, "frames")?.set_property("wait-on-eos", false);
        Ok(pipeline)
    }

    /// A microphone that delivers its audio at once, ahead of the clock.
    mod eager {
        use std::sync::LazyLock;

        use gst_audio::gst_base::subclass::prelude::*;
        use gst_audio::subclass::prelude::*;
        use gst_audio::{AudioCapsBuilder, AudioSrc};
        use gstreamer_audio as gst_audio;
        use {gst::LoggableError, gst::glib, gstreamer as gst};

        #[derive(Default)]
        pub struct Microphone;

        #[glib::object_subclass]
        impl ObjectSubclass for Microphone {
            const NAME: &'static str = "ScreenyapEagerMicrophone";
            type Type = super::EagerMicrophone;
            type ParentType = AudioSrc;
        }

        impl ObjectImpl for Microphone {}
        impl GstObjectImpl for Microphone {}
        impl ElementImpl for Microphone {
            fn pad_templates() -> &'static [gst::PadTemplate] {
                static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
                    let caps = AudioCapsBuilder::new_interleaved()
                        .format(gst_audio::AUDIO_FORMAT_S16)
                        .rate(48_000)
                        .channels(1)
                        .build();
                    let template = gst::PadTemplate::new(
                        "src",
                        gst::PadDirection::Src,
                        gst::PadPresence::Always,
                        &caps,
                    );
                    vec![template.unwrap()]
                });
                &TEMPLATES
            }
        }
        impl BaseSrcImpl for Microphone {}
        impl AudioBaseSrcImpl for Microphone {}
        impl AudioSrcImpl for Microphone {
            fn unprepare(&self) -> Result<(), LoggableError> {
                Ok(())
            }

            fn read(
                &self,
                audio: &mut [u8],
            ) -> Result<(u32, Option<gst::ClockTime>), LoggableError> {
                audio.fill(0);
                Ok((u32::try_from(audio.len()).unwrap(), None))
            }
        }
    }

    glib::wrapper! {
        pub struct EagerMicrophone(ObjectSubclass<eager::Microphone>)
            @extends gst_audio::AudioSrc, gst_audio::AudioBaseSrc, gst_audio::gst_base::PushSrc,
                gst_audio::gst_base::BaseSrc, gst::Element, gst::Object;
    }

    /// Audio that is ahead of the clock when a capture starts keeps its time.
    #[test]
    fn the_first_audio_can_be_ahead_of_the_clock() -> eyre::Result<()> {
        gst::init()?;
        let microphone = glib::Object::new::<EagerMicrophone>();
        // The first buffer waits for five of the device's pieces of 10 ms.
        microphone.set_property("blocksize", 5 * 960_u32);
        let audio = gst_app::AppSink::builder().sync(false).build();
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([microphone.upcast_ref(), audio.upcast_ref::<gst::Element>()])?;
        microphone.link(&audio)?;
        // As in a capture the clock is not the microphone's, and as it stands still, the audio is
        // always ahead of it.
        let clock = glib::Object::new::<gst::SystemClock>();
        clock.set_calibration(gst::ClockTime::ZERO, gst::ClockTime::SECOND, 0, 1);
        pipeline.use_clock(Some(&clock));
        pipeline.set_state(gst::State::Playing)?;
        let first = audio.try_pull_sample(gst::ClockTime::from_seconds(10));
        pipeline.set_state(gst::State::Null)?;
        let at = first.and_then(|first| first.buffer()?.pts());
        assert_eq!(at, Some(gst::ClockTime::ZERO));
        Ok(())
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

    /// Makes `encoder` take nothing after its first `buffers`, not even the end, and report that
    /// itself if it `reports`, as not every encoder does.
    fn fail_after(encoder: &gst::Element, buffers: u32, reports: bool) -> eyre::Result<()> {
        let taken = AtomicU32::new(0);
        let failing = encoder.clone();
        let probe = gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM;
        static_pad(encoder, "sink")?.add_probe(probe, move |_, info| {
            if info.buffer().is_none() {
                return if taken.load(Ordering::Relaxed) > buffers {
                    gst::PadProbeReturn::Drop
                } else {
                    gst::PadProbeReturn::Ok
                };
            }
            if taken.fetch_add(1, Ordering::Relaxed) < buffers {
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

    /// A write to the file that hangs, as on a busy disk, does not hold back the encoder, and every
    /// frame it made is in the video once the write is over.
    #[test]
    fn a_write_that_hangs_costs_no_pictures() -> eyre::Result<()> {
        let hang = Hang::start()?;
        // Five seconds of them, which is more than the backlog holds.
        hang.wait_until(|hang| {
            let began = hang.began.get();
            began.is_some_and(|began| hang.encoded.load(Ordering::Relaxed) >= began + 300)
        });
        let (encoded, written) = hang.end()?;
        assert_eq!(written, encoded);
        Ok(())
    }

    /// What waits for a disk that hangs for long stays within its limits, and the video goes on
    /// after it, without the pictures and the sound that found no room; lost sound ends the take.
    #[test]
    fn what_waits_for_the_disk_is_bounded() -> eyre::Result<()> {
        const VIDEO: u32 = 50_000;
        const SOUND: u32 = 10_000;
        let hang = Hang::start()?;
        let progress = watch::Sender::new(Progress::Running);
        end_without_sound(&hang.pipeline, &progress)?;
        let [video, sound] = ["encoded_video", "encoded_audio"].map(|name| hang.element(name));
        for (queue, limit) in [(&video, VIDEO), (&sound, SOUND)] {
            assert!(queue.property::<u32>("max-size-bytes") > limit);
            assert!(queue.property::<u32>("max-size-buffers") > 0);
            queue.set_property("max-size-bytes", limit);
        }

        let backlog = hang.element("backlog");
        let full: u64 = backlog.property("max-size-time");
        hang.wait_until(|_| backlog.property::<u64>("current-level-time") >= full);
        let captured = hang.captured.load(Ordering::Relaxed);
        hang.wait_until(|hang| hang.captured.load(Ordering::Relaxed) >= captured + 60);
        for (queue, limit) in [(&video, VIDEO), (&sound, SOUND)] {
            // It takes what fills it as a whole.
            let bytes: u32 = queue.property("current-level-bytes");
            assert!((limit..limit * 2).contains(&bytes), "{bytes} bytes wait");
        }
        // The microphone goes on, so its uncompressed sound does not wait instead.
        let heard = count(&static_pad(&hang.element("audio_encoder"), "src")?);
        hang.wait_until(|_| heard.load(Ordering::Relaxed) >= 20);
        assert!(matches!(*progress.borrow(), Progress::Ending(Some(_))));

        let captured = Arc::clone(&hang.captured);
        let (encoded, written) = hang.end()?;
        assert_eq!(written, encoded);
        let captured = captured.load(Ordering::Relaxed);
        assert!(written < captured, "{written} of {captured} pictures");
        Ok(())
    }

    /// A capture whose first write to the file after a second of video hangs until [`Hang::end`].
    struct Hang {
        pipeline: gst::Pipeline,
        folder: tempfile::TempDir,
        /// How many frames have come from the screen, and how many from the encoder.
        captured: Arc<AtomicU32>,
        encoded: Arc<AtomicU32>,
        /// How many had come from the encoder when the write began to hang.
        began: Arc<OnceLock<u32>>,
        /// Lets the write go on when it is dropped.
        disk: std::sync::mpsc::Sender<()>,
    }

    impl Hang {
        fn start() -> eyre::Result<Self> {
            gst::init()?;
            let folder = tempfile::tempdir()?;
            let pipeline = test_capture(&folder.path().join("hang.mp4"), &Arc::new(Timing::new()))?;
            let captured = count(&static_pad(&element(&pipeline, "backlog")?, "sink")?);
            let encoded = count(&static_pad(&element(&pipeline, "encoder")?, "src")?);
            let (disk, busy) = std::sync::mpsc::channel::<()>();
            let busy = parking_lot::Mutex::new(busy);
            let began = Arc::new(OnceLock::new());
            static_pad(&element(&pipeline, "file")?, "sink")?.add_probe(
                gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST,
                {
                    let (began, encoded) = (Arc::clone(&began), Arc::clone(&encoded));
                    move |_, _| {
                        let encoded = encoded.load(Ordering::Relaxed);
                        if encoded <= 60 {
                            return gst::PadProbeReturn::Ok;
                        }
                        began.set(encoded).unwrap();
                        // It ends with an error once the disk is no longer busy.
                        busy.lock().recv().unwrap_err();
                        gst::PadProbeReturn::Remove
                    }
                },
            );
            pipeline.set_state(gst::State::Playing)?;
            Ok(Self {
                pipeline,
                folder,
                captured,
                encoded,
                began,
                disk,
            })
        }

        fn element(&self, name: &str) -> gst::Element {
            element(&self.pipeline, name).unwrap()
        }

        fn wait_until(&self, reached: impl Fn(&Self) -> bool) {
            let asked = std::time::Instant::now();
            while !reached(self) {
                assert!(
                    asked.elapsed() < Duration::from_secs(40),
                    "the capture stands still"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// Ends the hang and the capture, and returns how many frames the encoder made and how many
        /// the video has.
        fn end(self) -> eyre::Result<(u32, u32)> {
            let Self {
                pipeline,
                folder,
                encoded,
                disk,
                ..
            } = self;
            // ast-grep-ignore: no-explicit-drop
            drop(disk);
            end_streams(&pipeline)?;
            let ended = pipeline.bus().ok_or_eyre("no bus")?.timed_pop_filtered(
                gst::ClockTime::from_seconds(30),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            );
            pipeline.set_state(gst::State::Null)?;
            assert!(
                matches!(&ended, Some(ended) if ended.type_() == gst::MessageType::Eos),
                "{ended:?}"
            );
            let written = frames_in(&folder.path().join("hang.mp4"))?;
            Ok((encoded.load(Ordering::Relaxed), written))
        }
    }

    /// Counts the buffers that pass `pad`.
    fn count(pad: &gst::Pad) -> Arc<AtomicU32> {
        let passed = Arc::new(AtomicU32::new(0));
        pad.add_probe(gst::PadProbeType::BUFFER, {
            let passed = Arc::clone(&passed);
            move |_, _| {
                passed.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            }
        });
        passed
    }

    /// How many frames the MP4 at `video` holds.
    fn frames_in(video: &Path) -> eyre::Result<u32> {
        let reader = gst::parse::launch(&format!(
            r#"filesrc location="{}" ! qtdemux ! video/x-h264 ! fakesink name=sink"#,
            video.display()
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| eyre::eyre!("not a pipeline"))?;
        let frames = count(&static_pad(&element(&reader, "sink")?, "sink")?);
        reader.set_state(gst::State::Playing)?;
        let ended = reader.bus().ok_or_eyre("no bus")?.timed_pop_filtered(
            gst::ClockTime::from_seconds(30),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        reader.set_state(gst::State::Null)?;
        assert!(
            matches!(&ended, Some(ended) if ended.type_() == gst::MessageType::Eos),
            "{ended:?}"
        );
        Ok(frames.load(Ordering::Relaxed))
    }

    /// What PipeWire's source sends before a picture to say how to turn it.
    fn turned(turn: &str) -> gst::Event {
        let mut tags = gst::TagList::new();
        if let Some(tags) = tags.get_mut() {
            tags.add::<gst::tags::ImageOrientation>(&turn, gst::TagMergeMode::Replace);
        }
        gst::event::Tag::new(tags)
    }

    /// A turned monitor's picture is cropped as the user sees it, whether it still has to be turned,
    /// as in Sway, or lies right and only claims so, as in Hyprland.
    /// The source is not asked to negotiate again, since PipeWire's would leave the stream.
    #[tokio::test]
    async fn a_picture_is_turned_before_it_is_cropped() -> eyre::Result<()> {
        gst::init()?;
        for (width, height) in [(640, 320), (320, 640)] {
            let pipeline = gst::parse::launch(&format!(
                "videotestsrc name=src num-buffers=5 \
                 ! video/x-raw,format=BGRx,width={width},height={height} \
                 ! {UPRIGHT} ! videocrop name=crop ! videoscale \
                 ! capsfilter name=size ! appsink name=out sync=false"
            ))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| eyre::eyre!("not a pipeline"))?;
            let source = static_pad(&element(&pipeline, "src")?, "src")?;
            source.add_probe(gst::PadProbeType::BUFFER, |pad, _| {
                pad.push_event(turned("rotate-90"));
                gst::PadProbeReturn::Remove
            });
            let asked_again = Arc::new(AtomicU32::new(0));
            source.add_probe(gst::PadProbeType::EVENT_UPSTREAM, {
                let asked_again = Arc::clone(&asked_again);
                move |_, info| {
                    if let Some(gst::EventView::Reconfigure(_)) =
                        info.event().map(|event| event.view())
                    {
                        asked_again.fetch_add(1, Ordering::Relaxed);
                    }
                    gst::PadProbeReturn::Ok
                }
            });
            let rect = |x, y, width, height| Rect {
                x,
                y,
                width,
                height,
            };
            let monitor = rect(0.0, 0.0, 160.0, 320.0);
            // As narrow as this, the crop for the picture before it is turned leaves nothing of the
            // turned one.
            let region = rect(70.0, 80.0, 20.0, 200.0);
            let mapping = size_from_negotiated_caps(&pipeline, monitor, region)?;

            pipeline.set_state(gst::State::Playing)?;
            let mapping = mapping.await?;
            assert_eq!(mapping.source, region);
            let sink = element(&pipeline, "out")?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| eyre::eyre!("not an appsink"))?;
            for _ in 0..5 {
                let picture = sink.pull_sample()?;
                let caps = picture.caps().ok_or_else(|| eyre::eyre!("no caps"))?;
                let picture = caps.structure(0).ok_or_else(|| eyre::eyre!("no size"))?;
                assert_eq!(
                    (picture.get("width")?, picture.get("height")?),
                    (40_i32, 400_i32)
                );
            }
            assert_eq!(asked_again.load(Ordering::Relaxed), 0);
            pipeline.set_state(gst::State::Null)?;
        }
        Ok(())
    }

    /// A picture in 10-bit color becomes one in 8-bit color, which every later step is fast with.
    #[test]
    fn a_picture_in_10_bit_color_is_converted_to_8() -> eyre::Result<()> {
        gst::init()?;
        for format in ["BGR10x2_LE", "RGB10x2_LE", "BGR10A2_LE", "RGB10A2_LE"] {
            let pipeline = gst::parse::launch(&format!(
                "videotestsrc num-buffers=1 ! video/x-raw,format={format},width=64,height=36 \
                 ! {UPRIGHT} ! videocrop ! appsink name=out sync=false"
            ))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| eyre::eyre!("not a pipeline"))?;
            let sink = element(&pipeline, "out")?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| eyre::eyre!("not an appsink"))?;
            pipeline.set_state(gst::State::Playing)?;
            let picture = sink.pull_sample()?;
            let caps = picture.caps().ok_or_else(|| eyre::eyre!("no caps"))?;
            let picture = caps.structure(0).ok_or_else(|| eyre::eyre!("no format"))?;
            let converted = picture.get::<&str>("format")?;
            let in_8_bits = ["BGRx", "RGBx", "BGRA", "RGBA"];
            assert!(in_8_bits.contains(&converted), "{format}: {converted}");
            pipeline.set_state(gst::State::Null)?;
        }
        Ok(())
    }

    /// A monitor that is turned or gets another resolution during a take ends the capture, since
    /// a video that changes its size does not play.
    #[test]
    fn a_picture_of_another_size_ends_the_capture() -> eyre::Result<()> {
        gst::init()?;
        // Sway shares the same pixels as before and says how to turn them, others share turned ones,
        // of which Hyprland says so too.
        for (last, turn) in [
            ((36, 64), "rotate-0"),
            ((64, 36), "rotate-90"),
            ((36, 64), "rotate-90"),
        ] {
            let pipeline = gst::parse::launch(&format!(
                "appsrc name=src format=time ! {UPRIGHT} ! videocrop name=crop ! videoscale \
                 ! capsfilter name=size ! appsink name=out sync=false"
            ))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| eyre::eyre!("not a pipeline"))?;
            let source = app_source(&pipeline)?;
            let sink = element(&pipeline, "out")?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| eyre::eyre!("not an appsink"))?;
            let monitor = Rect {
                x: 0.0,
                y: 0.0,
                width: 64.0,
                height: 36.0,
            };
            let _mapping = size_from_negotiated_caps(&pipeline, monitor, monitor)?;
            pipeline.set_state(gst::State::Playing)?;

            for ((width, height), turn) in [
                ((64_u8, 36_u8), "rotate-0"),
                ((64, 36), "rotate-0"),
                (last, turn),
            ] {
                let caps = gst::Caps::builder("video/x-raw")
                    .field("format", "BGRx")
                    .field("width", i32::from(width))
                    .field("height", i32::from(height))
                    .field("framerate", gst::Fraction::new(60, 1))
                    .build();
                source.set_caps(Some(&caps));
                let bytes = usize::from(width) * usize::from(height) * 4;
                source.send_event(turned(turn));
                source.push_buffer(gst::Buffer::from_mut_slice(vec![0_u8; bytes]))?;
            }

            let mut sizes = Vec::new();
            while let Some(picture) = sink.try_pull_sample(gst::ClockTime::from_seconds(5)) {
                let caps = picture.caps().ok_or_else(|| eyre::eyre!("no caps"))?;
                let picture = caps.structure(0).ok_or_else(|| eyre::eyre!("no size"))?;
                sizes.push((picture.get::<i32>("width")?, picture.get::<i32>("height")?));
            }
            assert_eq!(sizes, [(64, 36), (64, 36)]);
            assert!(sink.is_eos());
            pipeline.set_state(gst::State::Null)?;
        }
        Ok(())
    }

    /// An encoder that fails ends only its own track: the file holds every frame that was
    /// encoded, up to the stop when it is the sound that fails, and the take says what failed.
    /// Only a failure before the first encoded frame fails the start.
    #[tokio::test]
    async fn a_failed_encoder_ends_only_its_own_track() -> eyre::Result<()> {
        gst::init()?;
        // The sound comes in hundredths of a second.
        for (part, buffers) in [
            ("encoder", 0),
            ("encoder", 1),
            ("encoder", 90),
            ("audio_encoder", 150),
        ] {
            for reports in [true, false] {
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
                let encoded = count(&static_pad(&element(&pipeline, "encoder")?, "src")?);
                let progress = watch_progress(&pipeline)?;
                let mut changes = progress.subscribe();
                fail_after(&element(&pipeline, part)?, buffers, reports)?;
                pipeline.set_state(gst::State::Playing)?;

                // The start is looked at only after the failure, as on a busy machine.
                changes
                    .wait_for(|now| !matches!(now, Progress::Starting | Progress::Running))
                    .await?;
                let (_kept, cancellation) = Cancellation::new();
                let started = wait_for_start(mapping, &timing, &progress, &cancellation).await;
                assert_eq!(started.is_ok(), buffers > 0, "{started:?}");
                if started.is_err() {
                    pipeline.set_state(gst::State::Null)?;
                    continue;
                }
                if part != "encoder" {
                    // The video goes on until the stop.
                    let so_far = encoded.load(Ordering::Relaxed);
                    tokio::time::timeout(Duration::from_secs(30), async {
                        while encoded.load(Ordering::Relaxed) < so_far + 30 {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await?;
                }
                end_streams(&pipeline)?;
                let ended = tokio::time::timeout(
                    Duration::from_secs(30),
                    changes.wait_for(|now| !matches!(now, Progress::Ending(_))),
                )
                .await??
                .clone();
                pipeline.set_state(gst::State::Null)?;

                let reason = if reports { "out of order" } else { part };
                assert!(
                    matches!(&ended, Progress::Failed(why) if why.contains(reason)),
                    "{ended:?}"
                );
                let encoded = encoded.load(Ordering::Relaxed);
                if part == "encoder" {
                    assert_eq!(encoded, buffers);
                }
                assert_eq!(frames_in(&video)?, encoded, "{part} after {buffers}");
                let played = crate::platform::read_frames(&video, &[Duration::ZERO], |at, _| at)?;
                assert_eq!(played, [Duration::ZERO], "{part} after {buffers}");
            }
        }
        Ok(())
    }

    /// A start that is taken back ends at once, while its capture still waits for a first frame.
    #[tokio::test]
    async fn a_start_taken_back_does_not_wait_for_a_frame() -> eyre::Result<()> {
        let (progress, _) = watch::channel(Progress::Starting);
        let (cancel, cancellation) = Cancellation::new();
        let (_size, mapping) = oneshot::channel();
        cancel.send_replace(true);
        let started = tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_start(mapping, &Timing::new(), &progress, &cancellation),
        )
        .await?;
        assert!(started.is_err());
        assert!(matches!(*progress.borrow(), Progress::Rejected(_)));
        Ok(())
    }

    /// Once a start is rejected, the frames its encoder still puts out stay out of the file, which
    /// the next encoder writes anew.
    #[tokio::test]
    async fn a_rejected_start_writes_no_frame() -> eyre::Result<()> {
        gst::init()?;
        let folder = tempfile::tempdir()?;
        let pipeline = test_capture(&folder.path().join("late.mp4"), &Arc::new(Timing::new()))?;
        let encoded = count(&static_pad(&element(&pipeline, "encoder")?, "src")?);
        let written = count(&static_pad(&element(&pipeline, "encoded_video")?, "sink")?);
        let progress = watch_progress(&pipeline)?;
        progress.send_if_modified(|now| now.end(Some("the microphone failed".to_owned())));
        pipeline.set_state(gst::State::Playing)?;
        tokio::time::timeout(Duration::from_secs(30), async {
            while encoded.load(Ordering::Relaxed) < 10 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        pipeline.set_state(gst::State::Null)?;
        assert_eq!(written.load(Ordering::Relaxed), 0);
        assert!(matches!(*progress.borrow(), Progress::Rejected(_)));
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
