//! Frames read back from a finished recording's video, through GStreamer.

use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;

use crate::video::Frame;

/// How long a wait for the next decoded frame lasts before the bus is checked for an error.
const POLL: gst::ClockTime = gst::ClockTime::from_seconds(1);

/// How long the reader waits without a single new frame or state change before it gives up:
/// a strip is optional, and a stalled decoder must not hold up the take's document.
/// A busy machine that decodes slowly still makes progress, so this never cuts it short.
const STALL: gst::ClockTime = gst::ClockTime::from_seconds(30);

/// A wanted time further than this after the last decoded frame is sought to, not decoded to.
const SEEK_GAP: Duration = Duration::from_secs(2);

/// What `each` makes of the frame of `video` on screen at each of `times`, which are in order,
/// given the time it was wanted for; a time past the end of the video gets no frame.
///
/// Only what `each` returns is kept, so a reader that wants a small part of each frame, or saves
/// each one as it comes, never holds several whole ones.
///
/// Each seek goes to the keyframe before a wanted time and decodes on from there, so every
/// frame keeps its own time; wanted times close together share one decode.
///
/// # Errors
///
/// Returns an error when the video cannot be opened or decoded.
pub fn read_frames<T>(
    video: &Path,
    times: &[Duration],
    each: impl FnMut(Duration, Frame) -> T,
) -> eyre::Result<Vec<T>> {
    if times.is_empty() {
        return Ok(Vec::new());
    }
    gst::init()?;
    let pipeline = gst::parse::launch(
        // Two decoder threads and two waiting frames keep the reading light beside a take that
        // may be recording meanwhile; a full frame is 14 MB.
        "filesrc name=source ! qtdemux ! avdec_h264 name=decoder max-threads=2 ! videoconvert \
         ! video/x-raw,format=BGRx ! appsink name=sink sync=false max-buffers=2",
    )
    .wrap_err("failed to build the pipeline that reads the video's frames")?
    .downcast::<gst::Pipeline>()
    .map_err(|_| eyre::eyre!("the frame reader is not a pipeline"))?;
    let source = pipeline
        .by_name("source")
        .ok_or_eyre("the frame reader has no source")?;
    source.set_property(
        "location",
        video.to_str().ok_or_eyre("the video's path is not UTF-8")?,
    );
    keep_every_frame(&pipeline)?;
    let sink = pipeline
        .by_name("sink")
        .and_then(|sink| sink.downcast::<AppSink>().ok())
        .ok_or_eyre("the frame reader has no sink")?;
    let frames = read(&pipeline, &sink, times, each);
    pipeline
        .set_state(gst::State::Null)
        .wrap_err("failed to stop the frame reader")?;
    frames
}

fn read<T>(
    pipeline: &gst::Pipeline,
    sink: &AppSink,
    times: &[Duration],
    mut each: impl FnMut(Duration, Frame) -> T,
) -> eyre::Result<Vec<T>> {
    pipeline.set_state(gst::State::Paused)?;
    settle(pipeline)?;
    // A frame stands for a wanted time up to half a frame before it.
    let half_frame = Duration::from_secs(1) / (2 * crate::platform::FRAMES_PER_SECOND);
    let mut frames = Vec::new();
    // Where the reader is: the frame on screen, and a frame decoded past a wanted time that the
    // next wanted time may need.
    let mut shown: Option<(gst::Sample, Duration)> = None;
    let mut ahead: Option<(gst::Sample, Duration)> = None;
    for &time in times {
        let decoded = ahead.as_ref().or(shown.as_ref()).map(|(_, at)| *at);
        if decoded.is_none_or(|decoded| time > decoded + SEEK_GAP) {
            let early = time.saturating_sub(half_frame * 2);
            pipeline
                .seek_simple(
                    gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_BEFORE,
                    gst::ClockTime::from_nseconds(u64::try_from(early.as_nanos())?),
                )
                .wrap_err("failed to seek in the video")?;
            settle(pipeline)?;
            pipeline.set_state(gst::State::Playing)?;
            shown = None;
            ahead = None;
        }
        loop {
            let (sample, at) = if let Some(ahead) = ahead.take() {
                ahead
            } else {
                let Some(sample) = next_sample(pipeline, sink)? else {
                    return Ok(frames);
                };
                let Some(at) = sample.buffer().and_then(gst::BufferRef::pts) else {
                    continue;
                };
                (sample, Duration::from_nanos(at.nseconds()))
            };
            if at + half_frame < time {
                shown = Some((sample, at));
                continue;
            }
            // Where the encoder dropped frames, the one before the gap is still on screen at
            // `time`; the one after it waits for the next wanted time.
            if at > time + half_frame
                && let Some((before, before_at)) = shown.take()
            {
                frames.push(each(time, frame(&before, before_at)?));
                shown = Some((before, before_at));
                ahead = Some((sample, at));
            } else {
                frames.push(each(time, frame(&sample, at)?));
                shown = Some((sample, at));
            }
            break;
        }
    }
    Ok(frames)
}

/// Makes the decoder pass on every frame from where a seek lands with the frame's own time.
///
/// A seek into a fragmented MP4 starts its segment at the time asked for rather than at the
/// keyframe before it, and the decoder would cut the frame on screen then down to the segment,
/// stamping it with the seek's time; a frame from before a stretch the encoder dropped would
/// pass for one inside it.
/// The reader skips frames before the times it wants itself, so the segment starts at zero.
fn keep_every_frame(pipeline: &gst::Pipeline) -> eyre::Result<()> {
    let decoder = pipeline
        .by_name("decoder")
        .ok_or_eyre("the frame reader has no decoder")?;
    let input = decoder
        .static_pad("sink")
        .ok_or_eyre("the decoder has no input")?;
    input.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |_, info| {
        let Some(gst::EventView::Segment(event)) = info.event().map(|event| event.view()) else {
            return gst::PadProbeReturn::Ok;
        };
        if let Ok(segment) = event.segment().clone().downcast::<gst::ClockTime>()
            && segment
                .start()
                .is_some_and(|start| start > gst::ClockTime::ZERO)
        {
            let mut unclipped = segment;
            unclipped.set_start(gst::ClockTime::ZERO);
            info.data = Some(gst::PadProbeData::Event(gst::event::Segment::new(
                unclipped.upcast_ref(),
            )));
        }
        gst::PadProbeReturn::Ok
    });
    Ok(())
}

/// Waits for the pipeline to finish changing state, as long as it keeps at it.
fn settle(pipeline: &gst::Pipeline) -> eyre::Result<()> {
    match pipeline.state(STALL) {
        (Ok(gst::StateChangeSuccess::Async), _, _) => {
            eyre::bail!("the frame reader made no progress in {STALL}")
        }
        (Ok(_), _, _) => Ok(()),
        (Err(_), _, _) => Err(bus_error(pipeline)),
    }
}

/// The next decoded frame, or `None` at the end of the video.
fn next_sample(pipeline: &gst::Pipeline, sink: &AppSink) -> eyre::Result<Option<gst::Sample>> {
    let mut waited = gst::ClockTime::ZERO;
    loop {
        eyre::ensure!(
            waited < STALL,
            "the frame reader made no progress in {STALL}"
        );
        waited += POLL;
        if let Some(sample) = sink.try_pull_sample(POLL) {
            return Ok(Some(sample));
        }
        if sink.is_eos() {
            return Ok(None);
        }
        if let Some(message) = pipeline
            .bus()
            .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]))
        {
            return Err(report(Some(&message)));
        }
    }
}

/// The error the pipeline reported, or a general one if it reported none.
fn bus_error(pipeline: &gst::Pipeline) -> eyre::Report {
    let message = pipeline
        .bus()
        .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]));
    report(message.as_ref())
}

/// The error an error `message` carries, or a general one without it.
fn report(message: Option<&gst::Message>) -> eyre::Report {
    if let Some(gst::MessageView::Error(err)) = message.map(|message| message.view()) {
        eyre::eyre!("failed to read the video's frames: {}", err.error())
    } else {
        eyre::eyre!("failed to read the video's frames")
    }
}

/// The decoded `sample` as a frame at `at`.
fn frame(sample: &gst::Sample, at: Duration) -> eyre::Result<Frame> {
    let caps = sample.caps().ok_or_eyre("a decoded frame has no format")?;
    let structure = caps
        .structure(0)
        .ok_or_eyre("a decoded frame has no format")?;
    let width = u32::try_from(structure.get::<i32>("width")?)?;
    let height = u32::try_from(structure.get::<i32>("height")?)?;
    let buffer = sample
        .buffer_owned()
        .ok_or_eyre("a decoded frame has no data")?;
    let pixels = buffer
        .into_mapped_buffer_readable()
        .map_err(|_| eyre::eyre!("a decoded frame cannot be read"))?;
    Ok(Frame {
        at,
        width,
        height,
        // BGRx rows are four-byte aligned already, so GStreamer adds no padding.
        stride: usize::try_from(width)? * 4,
        pixels: Box::new(pixels),
    })
}
