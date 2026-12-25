//! The signals that ask screenyap to quit, heard for as long as the daemon runs.

use color_eyre::eyre;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

/// Tells when screenyap was asked to quit.
#[derive(Clone, Debug)]
pub struct QuitSignals(watch::Receiver<Asked>);

/// How screenyap was asked to quit so far.
#[derive(Debug, Default)]
struct Asked {
    /// How often Ctrl-C was pressed or the process was told to terminate.
    times: u32,
    /// Whether the terminal was closed, which can send its signal several times: a shell passes
    /// it on, and the kernel sends it again when the shell ends.
    terminal_closed: bool,
}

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
        let (sender, asked) = watch::channel(Asked::default());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = interrupt.recv() => sender.send_modify(|asked| asked.times += 1),
                    _ = terminate.recv() => sender.send_modify(|asked| asked.times += 1),
                    () = async {
                        match &mut hangup {
                            Some(hangup) => {
                                hangup.recv().await;
                            }
                            None => std::future::pending().await,
                        }
                    } => sender.send_modify(|asked| asked.terminal_closed = true),
                }
            }
        });
        Ok(Self(asked))
    }

    /// Resolves once screenyap is asked to quit, also when it was before this was called.
    pub async fn requested(&self) {
        self.wait_for(|asked| asked.times > 0 || asked.terminal_closed)
            .await;
    }

    /// Resolves once screenyap is asked a second time, by someone who does not want to wait.
    pub async fn insisted(&self) {
        self.wait_for(|asked| asked.times > 1).await;
    }

    async fn wait_for(&self, met: impl FnMut(&Asked) -> bool) {
        let mut asked = self.0.clone();
        if asked.wait_for(met).await.is_err() {
            // The task that listens is gone with the runtime.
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

    /// Any signal asks screenyap to quit, and only a second Ctrl-C or `kill` insists: a closed
    /// terminal can send its signal twice.
    #[tokio::test]
    async fn only_a_second_ctrl_c_or_kill_insists() -> eyre::Result<()> {
        let quit = QuitSignals::listen()?;
        for (sent, name) in (1..).zip(["HUP", "HUP", "INT", "TERM"]) {
            let kill = tokio::process::Command::new("kill")
                .args(["-s", name, &std::process::id().to_string()])
                .status()
                .await?;
            assert!(kill.success());
            quit.requested().await;
            let insisted =
                tokio::time::timeout(std::time::Duration::from_millis(300), quit.insisted()).await;
            assert_eq!(insisted.is_ok(), sent == 4, "after {name}, signal {sent}");
        }
        Ok(())
    }
}
