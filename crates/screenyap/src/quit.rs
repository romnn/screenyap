//! The signals that ask screenyap to quit, heard for as long as the daemon runs.

use color_eyre::eyre;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

/// Counts the signals that asked screenyap to quit.
#[derive(Clone, Debug)]
pub struct QuitSignals(watch::Receiver<u32>);

impl QuitSignals {
    /// Listens for Ctrl-C, for `kill` and a service manager's stop, and for a closed terminal,
    /// none of which ends the process by itself from now on.
    ///
    /// # Errors
    ///
    /// Returns an error when a signal cannot be listened for.
    pub fn listen() -> eyre::Result<Self> {
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        // `nohup` has a program ignore a closed terminal, and listening would undo that.
        let mut hangup = if ignores_hangup()? {
            None
        } else {
            Some(signal(SignalKind::hangup())?)
        };
        let (asked, signals) = watch::channel(0);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = interrupt.recv() => {}
                    _ = terminate.recv() => {}
                    () = async {
                        match &mut hangup {
                            Some(hangup) => {
                                hangup.recv().await;
                            }
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                asked.send_modify(|count| *count += 1);
            }
        });
        Ok(Self(signals))
    }

    /// Resolves once `count` signals have asked, also when they did so before this was called.
    pub async fn arrived(&self, count: u32) {
        let mut signals = self.0.clone();
        if signals.wait_for(|asked| *asked >= count).await.is_err() {
            // The task that counts them is gone with the runtime.
            std::future::pending::<()>().await;
        }
    }
}

/// Whether this process was started to ignore a closed terminal.
#[expect(
    unsafe_code,
    reason = "only libc tells how a signal is handled, through an FFI call"
)]
fn ignores_hangup() -> eyre::Result<bool> {
    let mut action = std::mem::MaybeUninit::<libc::sigaction>::uninit();
    // SAFETY: without a new action the call only writes the current one to `action`.
    let read = unsafe { libc::sigaction(libc::SIGHUP, std::ptr::null(), action.as_mut_ptr()) };
    if read != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: the call succeeded, so it has written `action`.
    let action = unsafe { action.assume_init() };
    Ok(action.sa_sigaction == libc::SIG_IGN)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every signal counts, whichever it is and whether or not anything waits for it.
    #[tokio::test]
    async fn every_signal_counts() -> eyre::Result<()> {
        let quit = QuitSignals::listen()?;
        for (count, name) in (1..).zip(["HUP", "INT", "TERM", "INT"]) {
            let sent = tokio::process::Command::new("kill")
                .args(["-s", name, &std::process::id().to_string()])
                .status()
                .await?;
            assert!(sent.success());
            quit.arrived(count).await;
        }
        quit.arrived(1).await;
        Ok(())
    }
}
