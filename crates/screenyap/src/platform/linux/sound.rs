//! Plays a short sound through the default audio output.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::chime::Chime;

/// How long a sound may take beyond its own length before playing it counts as failed.
const SLACK: Duration = Duration::from_secs(2);

/// Plays `chime` and returns once the output has played all of it.
///
/// `pulsesink` posts the end of the stream once the sound server has played the last sample, so
/// the chime has left the speakers when this returns; `autoaudiosink` could fall back to a sink
/// that ends at once.
///
/// # Errors
///
/// Returns an error when there is no audio output or the sound does not finish in time, a
/// stalled sound server included; a sound given up on never plays later.
pub async fn play(chime: Chime) -> eyre::Result<()> {
    let wav = chime.wav();
    let deadline = Instant::now() + Chime::duration() + SLACK;
    let cancelled = Arc::new(AtomicBool::new(false));
    // Building, playing and stopping a pipeline can block, so it runs off the async workers.
    let playing = tokio::task::spawn_blocking({
        let cancelled = Arc::clone(&cancelled);
        move || play_blocking(wav, deadline, &cancelled)
    });
    if let Ok(played) = tokio::time::timeout_at(deadline.into(), playing).await {
        played.wrap_err("the sound's thread failed")?
    } else {
        cancelled.store(true, Ordering::Release);
        Err(eyre::eyre!("the sound did not finish playing in time"))
    }
}

fn play_blocking(wav: Vec<u8>, deadline: Instant, cancelled: &AtomicBool) -> eyre::Result<()> {
    let pipeline = gst::parse::launch(
        "appsrc name=source ! wavparse ! audioconvert ! audioresample ! pulsesink",
    )
    .wrap_err("failed to build the sound's pipeline")?
    .downcast::<gst::Pipeline>()
    .map_err(|_| eyre::eyre!("the sound's pipeline is not a pipeline"))?;
    let played = play_pipeline(&pipeline, wav, deadline, cancelled);
    // Stopping also silences a sound given up on.
    if let Err(err) = pipeline.set_state(gst::State::Null) {
        tracing::debug!(?err, "failed to stop the sound's pipeline");
    }
    played
}

fn play_pipeline(
    pipeline: &gst::Pipeline,
    wav: Vec<u8>,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> eyre::Result<()> {
    let source = pipeline
        .by_name("source")
        .ok_or_eyre("the sound's pipeline has no source")?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| eyre::eyre!("the sound's source is not an appsrc"))?;
    source
        .push_buffer(gst::Buffer::from_slice(wav))
        .wrap_err("failed to queue the sound")?;
    source
        .end_of_stream()
        .wrap_err("failed to end the sound's stream")?;
    // The sink connects to the sound server on the way to paused, which can stall; a caller that
    // gave up meanwhile must not hear the sound once it connects.
    pipeline
        .set_state(gst::State::Paused)
        .wrap_err("failed to open the audio output")?;
    eyre::ensure!(
        !cancelled.load(Ordering::Acquire),
        "the audio output answered too late"
    );
    pipeline
        .set_state(gst::State::Playing)
        .wrap_err("failed to play the sound")?;
    let bus = pipeline
        .bus()
        .ok_or_eyre("the sound's pipeline has no bus")?;
    while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
        let Some(message) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(50),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) else {
            continue;
        };
        return match message.view() {
            gst::MessageView::Error(err) => {
                Err(eyre::eyre!("failed to play the sound: {}", err.error()))
            }
            _ => Ok(()),
        };
    }
    Err(eyre::eyre!("the sound did not finish playing in time"))
}
