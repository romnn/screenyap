//! The main thread, which AppKit needs, and how the daemon's tasks reach it.

use std::future::Future;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
};
use objc2_foundation::NSPoint;
use tokio::sync::oneshot;

/// Runs `future` on `runtime` while AppKit runs on the calling thread, which must be the main
/// thread, and returns the future's result once it finishes.
///
/// # Errors
///
/// Returns the future's error, or an error when this is not the main thread or the future
/// panicked.
pub fn block_on(
    runtime: &tokio::runtime::Runtime,
    future: impl Future<Output = eyre::Result<()>> + Send + 'static,
) -> eyre::Result<()> {
    let main = MainThreadMarker::new().ok_or_eyre("screenyap has to start on the main thread")?;
    let app = NSApplication::sharedApplication(main);
    // An accessory app has no Dock icon or menu bar and never takes focus.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let task = runtime.spawn(future);
    // AppKit's loop stops however the future ends, a panic included.
    let finished = runtime.spawn(async move {
        let joined = task.await;
        DispatchQueue::main().exec_async(stop_app);
        joined
    });
    app.run();
    runtime
        .block_on(finished)
        .wrap_err("the daemon's task could not be joined")?
        .wrap_err("the daemon's task panicked")?
}

/// Stops AppKit's loop, which checks for a stop only after it handles an event, so this posts
/// one.
fn stop_app() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main);
    app.stop(None);
    let wake = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    );
    if let Some(wake) = wake {
        app.postEvent_atStart(&wake, true);
    }
}

/// Runs `work` on the main thread and returns what it returns.
///
/// # Errors
///
/// Returns an error when AppKit's loop has stopped before it ran the work.
pub async fn on_main<T: Send + 'static>(
    work: impl FnOnce(MainThreadMarker) -> T + Send + 'static,
) -> eyre::Result<T> {
    let (answer, reply) = oneshot::channel();
    DispatchQueue::main().exec_async(move || {
        // The main queue runs only on the main thread.
        if let Some(main) = MainThreadMarker::new()
            && answer.send(work(main)).is_err()
        {
            tracing::debug!("nobody waited for the main thread's answer");
        }
    });
    reply
        .await
        .wrap_err("the main thread stopped before it ran the work")
}
