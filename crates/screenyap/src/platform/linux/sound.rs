//! Plays a short sound through the default audio output.

use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use parking_lot::Mutex;

use crate::chime::{Chime, Turn};

/// How long the audio output may take to open before the sound is given up.
const OPEN_LIMIT: Duration = Duration::from_secs(1);

/// How long a sound may take beyond its own length before playing it counts as failed.
const SLACK: Duration = Duration::from_secs(2);

/// Whether the sound plays, decided once by whoever comes first: the player, once the output is
/// open, or the caller, once it stops waiting for that.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    Opening,
    Playing,
    Abandoned,
}

/// Plays `chime` and returns once the output has played all of it, or the sound is given up.
///
/// `pulsesink` posts the end of the stream once the sound server has played the last sample;
/// `autoaudiosink` could fall back to a sink that ends at once.
/// A sound that started is always stopped before this returns, and one given up on never starts,
/// so nothing plays once the caller goes on, for example to open the microphone.
/// One whose `turn` has passed by the time the output is open does not sound either.
///
/// # Errors
///
/// Returns an error when there is no audio output, it does not open within a second, or the
/// sound does not finish in time.
pub async fn play(chime: Chime, turn: Turn) -> eyre::Result<()> {
    let wav = chime.wav();
    let gate = Arc::new(Mutex::new(Gate::Opening));
    // Opening, playing and stopping a pipeline can block, so it runs off the async workers.
    let mut player = tokio::task::spawn_blocking({
        let gate = Arc::clone(&gate);
        move || play_blocking(wav, Chime::duration() + SLACK, &gate, &turn)
    });
    if let Ok(played) = tokio::time::timeout(OPEN_LIMIT, &mut player).await {
        return played.wrap_err("the sound's thread failed")?;
    }
    {
        let mut gate = gate.lock();
        if *gate == Gate::Opening {
            *gate = Gate::Abandoned;
            return Err(eyre::eyre!("the audio output did not open in time"));
        }
    }
    // The sound started, so it is waited for until it has played or been stopped.
    player.await.wrap_err("the sound's thread failed")?
}

fn play_blocking(
    wav: Vec<u8>,
    limit: Duration,
    gate: &Mutex<Gate>,
    turn: &Turn,
) -> eyre::Result<()> {
    let pipeline = gst::parse::launch(
        "appsrc name=source ! wavparse ! audioconvert ! audioresample ! pulsesink",
    )
    .wrap_err("failed to build the sound's pipeline")?
    .downcast::<gst::Pipeline>()
    .map_err(|_| eyre::eyre!("the sound's pipeline is not a pipeline"))?;
    let played = play_pipeline(&pipeline, wav, limit, gate, turn);
    if let Err(err) = pipeline.set_state(gst::State::Null) {
        tracing::debug!(?err, "failed to stop the sound's pipeline");
    }
    played
}

fn play_pipeline(
    pipeline: &gst::Pipeline,
    wav: Vec<u8>,
    limit: Duration,
    gate: &Mutex<Gate>,
    turn: &Turn,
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
    // The sink connects to the sound server and opens its stream on the way to paused, which can
    // stall and may finish after `set_state` returns, so playing is claimed only once paused is
    // reached.
    pipeline
        .set_state(gst::State::Paused)
        .wrap_err("failed to open the audio output")?;
    let (opened, reached, _) = pipeline.state(gst::ClockTime::from_nseconds(
        u64::try_from(limit.as_nanos()).unwrap_or(u64::MAX),
    ));
    opened.wrap_err("failed to open the audio output")?;
    eyre::ensure!(
        reached == gst::State::Paused,
        "the audio output did not open"
    );
    {
        let mut gate = gate.lock();
        eyre::ensure!(*gate == Gate::Opening, "the audio output opened too late");
        if !turn.is_current() {
            return Ok(());
        }
        *gate = Gate::Playing;
    }
    pipeline
        .set_state(gst::State::Playing)
        .wrap_err("failed to play the sound")?;
    let bus = pipeline
        .bus()
        .ok_or_eyre("the sound's pipeline has no bus")?;
    let limit = gst::ClockTime::from_nseconds(u64::try_from(limit.as_nanos()).unwrap_or(u64::MAX));
    let message = bus
        .timed_pop_filtered(limit, &[gst::MessageType::Eos, gst::MessageType::Error])
        .ok_or_eyre("the sound did not finish playing in time")?;
    match message.view() {
        gst::MessageView::Error(err) => {
            Err(eyre::eyre!("failed to play the sound: {}", err.error()))
        }
        _ => Ok(()),
    }
}
