//! The signals that ask screenyap to quit.

use color_eyre::eyre;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

/// Tells when screenyap is asked to quit.
#[derive(Clone, Debug)]
pub struct QuitRequest(watch::Receiver<bool>);

impl QuitRequest {
    /// Listens for Ctrl-C, for `kill` and a service manager's stop, and for a closed terminal, as
    /// long as the process lives; none of them ends it by itself from now on.
    ///
    /// The second Ctrl-C or `kill` calls `insisted`, on a thread of its own, so nothing that hangs
    /// can hold it up.
    /// A closed terminal does not count: a shell passes its signal on and the kernel sends it
    /// again when the shell ends, and a logout sends it together with SIGTERM.
    ///
    /// # Errors
    ///
    /// Returns an error when a signal cannot be listened for.
    pub fn listen(insisted: impl Fn() + Send + 'static) -> eyre::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()?;
        let entered = runtime.enter();
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        // `nohup` has a program ignore a closed terminal, and listening would undo that.
        let mut hangup = if ignores_hangup()? {
            None
        } else {
            Some(signal(SignalKind::hangup())?)
        };
        // ast-grep-ignore: no-explicit-drop
        drop(entered);

        let (request, requested) = watch::channel(false);
        let listen = async move {
            let mut asked = 0;
            loop {
                tokio::select! {
                    _ = interrupt.recv() => asked += 1,
                    _ = terminate.recv() => asked += 1,
                    _ = async {
                        match &mut hangup {
                            Some(hangup) => hangup.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                if asked > 1 {
                    insisted();
                }
                request.send_replace(true);
            }
        };
        std::thread::Builder::new()
            .name("quit signals".to_owned())
            .spawn(move || runtime.block_on(listen))?;
        Ok(Self(requested))
    }

    /// Whether screenyap was asked to quit.
    pub fn is_requested(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once screenyap is asked to quit, also when it was before this was called.
    pub async fn requested(&self) {
        let mut requested = self.0.clone();
        if requested.wait_for(|requested| *requested).await.is_err() {
            // The thread that listens never ends.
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
    use std::time::Duration;

    use super::*;

    /// Any signal asks screenyap to quit, and only a second Ctrl-C or `kill` insists, whatever a
    /// closed terminal sends before or between them.
    #[tokio::test]
    async fn only_a_second_ctrl_c_or_kill_insists() -> eyre::Result<()> {
        let (insist, insisted) = std::sync::mpsc::channel();
        let quit = QuitRequest::listen(move || {
            insist.send(()).ok();
        })?;
        for (name, insists) in [
            ("HUP", false),
            ("INT", false),
            ("HUP", false),
            ("TERM", true),
        ] {
            let kill = tokio::process::Command::new("kill")
                .args(["-s", name, &std::process::id().to_string()])
                .status()
                .await?;
            assert!(kill.success());
            quit.requested().await;
            // The test's thread waits, as one that hangs would: the listener has its own.
            let seen = insisted.recv_timeout(Duration::from_millis(500)).is_ok();
            assert_eq!(seen, insists, "after {name}");
        }
        Ok(())
    }
}
