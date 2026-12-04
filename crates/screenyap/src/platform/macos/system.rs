//! The clipboard and notifications.

use std::process::Stdio;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use objc2_app_kit::{NSPasteboard, NSPasteboardType, NSPasteboardTypeString};
use objc2_foundation::NSString;

use super::app::on_main;

/// How long a notification may take to show before screenyap gives up on it.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// Puts `text` on the general pasteboard.
///
/// # Errors
///
/// Returns an error when the pasteboard refuses the text or AppKit's loop has stopped.
pub async fn copy_to_clipboard(text: &str) -> eyre::Result<()> {
    let text = text.to_owned();
    let copied = on_main(move |_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        pasteboard.setString_forType(&NSString::from_str(&text), string_type())
    })
    .await?;
    eyre::ensure!(copied, "the pasteboard refused the text");
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "AppKit's pasteboard type constants are extern statics, which Rust reads only unsafely"
)]
fn string_type() -> &'static NSPasteboardType {
    // SAFETY: AppKit sets this constant when it loads and never changes it.
    unsafe { NSPasteboardTypeString }
}

/// Shows a notification through `osascript`, since a command-line tool has no app bundle for
/// the user notification framework.
///
/// # Errors
///
/// Returns an error when `osascript` fails or takes too long.
pub async fn notify(summary: &str, body: &str) -> eyre::Result<()> {
    // The text arrives as arguments of a fixed script, so nothing in it runs as AppleScript.
    let shown = tokio::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            summary,
            body,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    let status = tokio::time::timeout(NOTIFY_TIMEOUT, shown)
        .await
        .wrap_err("osascript took too long to show the notification")?
        .wrap_err("failed to run osascript")?;
    eyre::ensure!(status.success(), "osascript failed with {status}");
    Ok(())
}
