//! `screenyap setup`: asks macOS for the three permissions screenyap needs.
//!
//! macOS grants them to the app that launches screenyap, such as the terminal, so setup runs
//! in the same place the daemon will.

use color_eyre::eyre::{self, OptionExt as _};
use indoc::printdoc;
use objc2::runtime::Bool;
use objc2_application_services::{AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFBoolean, CFDictionary};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::platform::KeyboardAccess;

/// The Info.plist macOS reads from the binary: it names screenyap, and says why it records the
/// microphone, without which macOS ends the process when it asks for the microphone.
#[expect(
    unsafe_code,
    reason = "placing data in a named Mach-O section is an unsafe attribute"
)]
#[used]
#[unsafe(link_section = "__TEXT,__info_plist")]
static INFO_PLIST: [u8; include_bytes!("Info.plist").len()] = *include_bytes!("Info.plist");

/// Asks for Accessibility, Screen Recording and the microphone, and says what is still missing.
///
/// `keyboard_access` chooses between Linux's two ways; macOS has only Accessibility.
///
/// # Errors
///
/// Returns an error when a permission is still missing, so a script sees that setup is not
/// done.
pub async fn setup(_keyboard_access: KeyboardAccess) -> eyre::Result<()> {
    printdoc! {"
        screenyap needs three permissions, which macOS grants to the app that starts it:

          Accessibility        to see the recording keys and draw with the pointer
          Screen Recording     to record the screen
          Microphone           to record what you say

        macOS asks for each one now; a permission it already refused is changed in System
        Settings > Privacy & Security.
        Screen Recording takes effect once the app that starts screenyap restarts.

    "};
    // Each request shows its prompt without waiting for it, so the answers are read at the end.
    request_accessibility();
    request_screen_recording();
    let microphone = microphone().await?;
    let mut missing = Vec::new();
    if !accessibility_allowed() {
        missing.push("Accessibility");
    }
    if !CGPreflightScreenCaptureAccess() {
        missing.push("Screen & System Audio Recording");
    }
    if !microphone {
        missing.push("Microphone");
    }
    if missing.is_empty() {
        println!("screenyap has every permission it needs.");
        return Ok(());
    }
    eyre::bail!(
        "screenyap still needs {}; allow it under System Settings > Privacy & Security, then \
         run `screenyap setup` again",
        missing.join(", ")
    )
}

/// Shows macOS's Accessibility prompt when screenyap is not allowed yet.
#[expect(
    unsafe_code,
    reason = "the prompt option is an extern static, and the check takes a raw options dictionary"
)]
fn request_accessibility() {
    // SAFETY: HIServices sets this constant when it loads and never changes it.
    let prompt = unsafe { kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::from_slices(&[prompt], &[CFBoolean::new(true)]);
    // SAFETY: the options dictionary maps the prompt option to a boolean, as documented.
    let allowed = unsafe { AXIsProcessTrustedWithOptions(Some(options.as_ref())) };
    tracing::debug!(allowed, "asked for Accessibility");
}

/// Whether Accessibility is allowed now.
#[expect(
    unsafe_code,
    reason = "the trust check is an FFI call Rust declares unsafe"
)]
fn accessibility_allowed() -> bool {
    // SAFETY: no options means a plain check without a prompt.
    unsafe { AXIsProcessTrustedWithOptions(None) }
}

/// Asks for Screen Recording when screenyap is not allowed yet.
fn request_screen_recording() {
    if !CGPreflightScreenCaptureAccess() {
        let allowed = CGRequestScreenCaptureAccess();
        tracing::debug!(allowed, "asked for Screen Recording");
    }
}

/// Whether the microphone is allowed, asking for it the first time.
///
/// # Errors
///
/// Returns an error when macOS never answers the request.
#[expect(
    unsafe_code,
    reason = "AVFoundation's authorization calls and its media type are FFI that Rust declares \
              unsafe"
)]
async fn microphone() -> eyre::Result<bool> {
    // SAFETY: AVFoundation sets this constant when it loads and never changes it.
    let audio = unsafe { AVMediaTypeAudio }.ok_or_eyre("AVFoundation has no audio media type")?;
    // SAFETY: the media type is one AVFoundation defines.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => return Ok(true),
        AVAuthorizationStatus::NotDetermined => {}
        _ => return Ok(false),
    }
    let reply = request_microphone(audio);
    reply
        .await
        .map_err(|_| eyre::eyre!("macOS never answered the request for the microphone"))
}

/// Asks for the microphone; the handler, which may not cross threads, lives only for the call.
#[expect(
    unsafe_code,
    reason = "requesting access is an FFI call objc2 marks unsafe"
)]
fn request_microphone(audio: &objc2_foundation::NSString) -> oneshot::Receiver<bool> {
    let (answer, reply) = oneshot::channel();
    let answer = Mutex::new(Some(answer));
    let handler = block2::RcBlock::new(move |granted: Bool| {
        if let Some(answer) = answer.lock().take()
            && answer.send(granted.as_bool()).is_err()
        {
            tracing::debug!("nobody waited for the microphone");
        }
    });
    // SAFETY: AVFoundation copies the handler and calls it once.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &handler) };
    reply
}
