//! Frames read back from a finished recording's video, through GStreamer.

use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;

use crate::video::{Frame, VideoSize};

/// How long a wait for the next decoded frame lasts before the bus is checked for an error.
const POLL: gst::ClockTime = gst::ClockTime::from_seconds(1);

/// How long the reader waits without a single new frame or state change before it gives up:
/// a strip is optional, and a stalled decoder must not hold up the take's document.
/// A busy machine that decodes slowly still makes progress, so this never cuts it short.
const STALL: gst::ClockTime = gst::ClockTime::from_seconds(30);

/// A wanted time further than this after the last decoded frame is sought to, not decoded to.
const SEEK_GAP: Duration = Duration::from_secs(2);

/// The frames of `video` at `times`, which are in order, each scaled so its long edge is at
/// most `long_edge`; a time past the end of the video gets no frame.
///
/// Each seek goes to the keyframe before a wanted time and decodes on from there, so every
/// frame keeps its own time; wanted times close together share one decode.
///
/// # Errors
///
/// Returns an error when the video cannot be opened or decoded.
pub fn read_frames(video: &Path, times: &[Duration], long_edge: u32) -> eyre::Result<Vec<Frame>> {
    if times.is_empty() {
        return Ok(Vec::new());
    }
    gst::init()?;
    let pipeline = gst::parse::launch(
        // Two decoder threads and two waiting frames keep the reading light beside a take that
        // may be recording meanwhile; a full frame is 14 MB.
        "filesrc name=source ! qtdemux ! avdec_h264 max-threads=2 ! videoconvert \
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
    let sink = pipeline
        .by_name("sink")
        .and_then(|sink| sink.downcast::<AppSink>().ok())
        .ok_or_eyre("the frame reader has no sink")?;
    let frames = read(&pipeline, &sink, times, long_edge);
    pipeline
        .set_state(gst::State::Null)
        .wrap_err("failed to stop the frame reader")?;
    frames
}

fn read(
    pipeline: &gst::Pipeline,
    sink: &AppSink,
    times: &[Duration],
    long_edge: u32,
) -> eyre::Result<Vec<Frame>> {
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
            let (sample, at) = match ahead.take() {
                Some(ahead) => ahead,
                None => {
                    let Some(sample) = next_sample(pipeline, sink)? else {
                        return Ok(frames);
                    };
                    let Some(at) = sample.buffer().and_then(gst::BufferRef::pts) else {
                        continue;
                    };
                    (sample, Duration::from_nanos(at.nseconds()))
                }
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
                frames.push(shrink(&frame(&before, before_at)?, long_edge));
                shown = Some((before, before_at));
                ahead = Some((sample, at));
            } else {
                frames.push(shrink(&frame(&sample, at)?, long_edge));
                shown = Some((sample, at));
            }
            break;
        }
    }
    Ok(frames)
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

/// `frame` scaled down so its long edge is at most `long_edge`, each pixel the average of the
/// pixels it covers.
fn shrink(frame: &Frame, long_edge: u32) -> Frame {
    let size = VideoSize::fit(frame.width, frame.height, long_edge);
    let (width, height) = (size.width.min(frame.width), size.height.min(frame.height));
    let mut pixels = Vec::new();
    for y in 0..height {
        let rows = span(y, height, frame.height);
        for x in 0..width {
            let columns = span(x, width, frame.width);
            let (mut blue, mut green, mut red, mut count) = (0_u32, 0_u32, 0_u32, 0_u32);
            for row in rows.clone() {
                for column in columns.clone() {
                    if let Some(color) = frame.pixel(column, row) {
                        blue += u32::from(color.blue);
                        green += u32::from(color.green);
                        red += u32::from(color.red);
                        count += 1;
                    }
                }
            }
            let average =
                |total: u32| u8::try_from(total.checked_div(count).unwrap_or(0)).unwrap_or(u8::MAX);
            pixels.extend([average(blue), average(green), average(red), 0]);
        }
    }
    Frame {
        at: frame.at,
        width,
        height,
        stride: usize::try_from(width).unwrap_or(0) * 4,
        pixels: Box::new(pixels),
    }
}

/// The source pixels that pixel `index` of `scaled` covers, out of `original`.
fn span(index: u32, scaled: u32, original: u32) -> Range<u32> {
    let start = u64::from(index) * u64::from(original) / u64::from(scaled);
    let end = (u64::from(index) + 1) * u64::from(original) / u64::from(scaled);
    let start = u32::try_from(start).unwrap_or(original);
    let end = u32::try_from(end).unwrap_or(original).max(start + 1);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame shrunk to half its size averages each two-by-two block.
    #[test]
    fn shrinking_averages_the_pixels_each_one_covers() {
        let mut pixels = vec![0_u8; 4 * 4 * 2];
        // The top-left block is half white, the top-right black.
        pixels[0..4].copy_from_slice(&[200, 200, 200, 0]);
        pixels[16..20].copy_from_slice(&[200, 200, 200, 0]);
        let frame = Frame {
            at: Duration::ZERO,
            width: 4,
            height: 2,
            stride: 16,
            pixels: Box::new(pixels),
        };
        let small = shrink(&frame, 2);
        assert_eq!((small.width, small.height), (2, 2));
        assert_eq!(small.pixel(0, 0).map(|color| color.red), Some(100));
        assert_eq!(small.pixel(1, 0).map(|color| color.red), Some(0));
    }
}
