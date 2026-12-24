//! The ScreenCast portal: the user's consent to record a monitor, and its PipeWire stream.

use std::os::fd::OwnedFd;
use std::path::PathBuf;

use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode};
use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use crate::geometry::Rect;
use crate::platform::Cancellation;

/// The portal session and the PipeWire connection it opened, kept until the video is final.
#[derive(Debug)]
pub(super) struct PortalSession {
    pub(super) session: ashpd::desktop::Session<Screencast>,
    /// The PipeWire connection the pipeline reads through; it stays open until the pipeline
    /// has stopped.
    pub(super) remote: OwnedFd,
}

/// A monitor stream the portal granted.
pub(super) struct PortalStream {
    pub(super) session: PortalSession,
    pub(super) node: u32,
    /// The monitor's area in the compositor's logical coordinates.
    pub(super) monitor: Rect,
    /// Whether the monitor shared last time was shared again, without asking.
    pub(super) restored: bool,
}

pub(super) async fn close_portal(portal: PortalSession) {
    if let Err(err) = portal.session.close().await {
        tracing::debug!(?err, "failed to close the screen cast session");
    }
}

/// The restore token's file, which lets the portal skip its dialog after the first recording.
fn restore_token_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(dirs::cache_dir)
        .map(|dir| dir.join("screenyap").join("portal-restore-token"))
}

/// Asks the portal to share one monitor; with `restore`, the monitor shared last time is shared
/// again without a dialog, if the portal still allows it.
///
/// Every failure after the session exists closes it, so no failed start leaves a screen cast
/// running, and no start that is taken back leaves the portal's dialog open.
pub(super) async fn open_portal_stream(
    restore: bool,
    cancellation: &Cancellation,
) -> eyre::Result<PortalStream> {
    let token_path = restore_token_path();
    let token = token_path
        .as_ref()
        .filter(|_| restore)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty());

    let portal = Screencast::new()
        .await
        .wrap_err("the ScreenCast portal is not available")?;
    let session = portal
        .create_session(CreateSessionOptions::default())
        .await
        .wrap_err("failed to open a screen cast session")?;
    let shared = tokio::select! {
        shared = share(&portal, &session, token.as_deref(), token_path.as_deref()) => shared,
        () = cancellation.requested() => Err(eyre::eyre!("the start was taken back")),
    };
    match shared {
        Ok(Shared {
            node,
            monitor,
            remote,
        }) => Ok(PortalStream {
            session: PortalSession { session, remote },
            node,
            monitor,
            restored: token.is_some(),
        }),
        Err(err) => {
            if let Err(close) = session.close().await {
                tracing::debug!(err = ?close, "failed to close the screen cast session");
            }
            Err(err)
        }
    }
}

/// What a started screen cast shares.
struct Shared {
    node: u32,
    monitor: Rect,
    remote: OwnedFd,
}

/// Selects a monitor, starts the screen cast and connects to its PipeWire stream.
async fn share(
    portal: &Screencast,
    session: &ashpd::desktop::Session<Screencast>,
    token: Option<&str>,
    token_path: Option<&std::path::Path>,
) -> eyre::Result<Shared> {
    portal
        .select_sources(
            session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR)
                .set_multiple(false)
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token),
        )
        .await
        .wrap_err("failed to select the monitor to record")?
        .response()
        .wrap_err("failed to select the monitor to record")?;
    let streams = portal
        .start(session, None, StartCastOptions::default())
        .await
        .wrap_err("the screen cast did not start")?
        .response()
        .wrap_err("the screen cast was cancelled or refused")?;

    // A restore token works once, so the new one replaces it for the next recording; without it
    // the next recording only shows the portal's dialog again.
    if let (Some(path), Some(token)) = (token_path, streams.restore_token())
        && let Err(err) = save_restore_token(path, token)
    {
        tracing::warn!(?err, "failed to save the screen cast's restore token");
    }

    let stream = streams
        .streams()
        .first()
        .ok_or_eyre("the screen cast has no stream")?;
    let (Some((x, y)), Some((width, height))) = (stream.position(), stream.size()) else {
        eyre::bail!("the screen cast did not say which part of the desktop it shows");
    };
    let remote = portal
        .open_pipe_wire_remote(session, OpenPipeWireRemoteOptions::default())
        .await
        .wrap_err("failed to connect to the screen cast's PipeWire stream")?;
    Ok(Shared {
        node: stream.pipe_wire_node_id(),
        monitor: Rect {
            x: f64::from(x),
            y: f64::from(y),
            width: f64::from(width),
            height: f64::from(height),
        },
        remote,
    })
}

fn save_restore_token(path: &std::path::Path, token: &str) -> eyre::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .wrap_err_with(|| format!("failed to create {}", dir.display()))?;
    }
    std::fs::write(path, token).wrap_err_with(|| format!("failed to write {}", path.display()))
}
