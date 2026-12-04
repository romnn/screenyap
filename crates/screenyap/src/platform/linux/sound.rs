//! Plays a short sound through the default audio output.

use std::time::Duration;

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
/// Returns an error when there is no audio output or the sound does not finish in time; the
/// sound is stopped either way.
pub async fn play(chime: Chime) -> eyre::Result<()> {
    let wav = chime.wav();
    // Building, playing and stopping a pipeline can block, so it runs off the async workers.
    tokio::task::spawn_blocking(move || play_blocking(wav, Chime::duration() + SLACK))
        .await
        .wrap_err("the sound's thread failed")?
}

fn play_blocking(wav: Vec<u8>, limit: Duration) -> eyre::Result<()> {
    let pipeline = gst::parse::launch(
        "appsrc name=source ! wavparse ! audioconvert ! audioresample ! pulsesink",
    )
    .wrap_err("failed to build the sound's pipeline")?
    .downcast::<gst::Pipeline>()
    .map_err(|_| eyre::eyre!("the sound's pipeline is not a pipeline"))?;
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
    let bus = pipeline
        .bus()
        .ok_or_eyre("the sound's pipeline has no bus")?;
    let played = pipeline
        .set_state(gst::State::Playing)
        .wrap_err("failed to play the sound")
        .and_then(|_| {
            let message = bus
                .timed_pop_filtered(
                    gst::ClockTime::from_nseconds(
                        u64::try_from(limit.as_nanos()).unwrap_or(u64::MAX),
                    ),
                    &[gst::MessageType::Eos, gst::MessageType::Error],
                )
                .ok_or_eyre("the sound did not finish playing in time")?;
            match message.view() {
                gst::MessageView::Error(err) => {
                    Err(eyre::eyre!("failed to play the sound: {}", err.error()))
                }
                _ => Ok(()),
            }
        });
    // Stopping also silences a sound that did not finish in time.
    if let Err(err) = pipeline.set_state(gst::State::Null) {
        tracing::debug!(?err, "failed to stop the sound's pipeline");
    }
    played
}
