//! Plays a short sound through the default audio output.

use std::cell::RefCell;
use std::time::Duration;

use color_eyre::eyre;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{
    AnyThread as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_app_kit::{NSSound, NSSoundDelegate};
use objc2_foundation::NSData;
use tokio::sync::oneshot;

use super::app;
use crate::chime::{Chime, Turn};

/// How long a sound may take beyond its own length before playing it counts as failed.
const SLACK: Duration = Duration::from_secs(2);

thread_local! {
    /// The sound playing now and its delegate, which `NSSound` holds only weakly; the sound stops
    /// if it is released. Only the main thread touches it.
    static PLAYING: RefCell<Option<(Retained<NSSound>, Retained<SoundEnd>)>> =
        const { RefCell::new(None) };
}

/// Plays `chime` and returns once `NSSound` reports that it has finished, or at once when its
/// `turn` has passed.
///
/// Only one may play at a time, which the slot for it relies on.
///
/// # Errors
///
/// Returns an error when macOS cannot play the sound or it does not finish in time; the sound is
/// stopped either way.
pub async fn play(chime: Chime, turn: Turn) -> eyre::Result<()> {
    let wav = chime.wav();
    let (done, finished) = oneshot::channel();
    let started = app::on_main(move |main| {
        let data = NSData::with_bytes(&wav);
        let Some(sound) = NSSound::initWithData(NSSound::alloc(), &data) else {
            return Some(false);
        };
        let end = SoundEnd::new(main, done);
        sound.setDelegate(Some(ProtocolObject::from_ref(&*end)));
        // Checked last, since a stop can come while the sound is prepared.
        if !turn.is_current() {
            return None;
        }
        let playing = sound.play();
        if playing {
            PLAYING.with(|slot| *slot.borrow_mut() = Some((sound, end)));
        }
        Some(playing)
    })
    .await?;
    let Some(started) = started else {
        return Ok(());
    };
    eyre::ensure!(started, "macOS could not play the sound");
    let ended = tokio::time::timeout(Chime::duration() + SLACK, finished).await;
    // Released on the main thread, which also silences a sound that never reported its end.
    app::on_main(|_| {
        PLAYING.with(|slot| {
            if let Some((sound, _)) = slot.borrow_mut().take() {
                sound.stop();
            }
        });
    })
    .await?;
    match ended {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(eyre::eyre!("the sound was interrupted")),
        Ok(Err(_)) => Err(eyre::eyre!("the sound ended without reporting it")),
        Err(_) => Err(eyre::eyre!("the sound did not finish playing in time")),
    }
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `SoundEnd` does not implement
    // `Drop`.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "ScreenyapSoundEnd"]
    #[ivars = RefCell<Option<oneshot::Sender<bool>>>]
    struct SoundEnd;

    // SAFETY: `NSObjectProtocol` has no safety requirements.
    unsafe impl NSObjectProtocol for SoundEnd {}

    // SAFETY: the method's signature matches the protocol's.
    unsafe impl NSSoundDelegate for SoundEnd {
        #[unsafe(method(sound:didFinishPlaying:))]
        fn did_finish(&self, _sound: &NSSound, finished: bool) {
            if let Some(done) = self.ivars().borrow_mut().take()
                && done.send(finished).is_err()
            {
                tracing::debug!("nobody waited for the sound to finish");
            }
        }
    }
);

impl SoundEnd {
    fn new(main: MainThreadMarker, done: oneshot::Sender<bool>) -> Retained<Self> {
        let this = Self::alloc(main).set_ivars(RefCell::new(Some(done)));
        // SAFETY: `NSObject`'s `init` is the designated initializer.
        #[expect(
            unsafe_code,
            reason = "calling a superclass initializer is a raw message send"
        )]
        unsafe {
            msg_send![super(this), init]
        }
    }
}
