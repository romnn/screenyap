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
use crate::platform::linux::wayland;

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
}

/// A monitor the user shared before, and the token that shares it again without a dialog.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct SharedMonitor {
    /// The monitor's area in the compositor's logical coordinates.
    pub(super) monitor: Rect,
    token: String,
}

/// The monitors the user shared before, the last one first.
pub(super) fn shared_monitors() -> Vec<SharedMonitor> {
    let saved = shared_monitors_path().and_then(|path| std::fs::read_to_string(path).ok());
    saved
        .and_then(|saved| {
            serde_json::from_str(&saved)
                .inspect_err(|err| tracing::debug!(?err, "the shared monitors are unreadable"))
                .ok()
        })
        .unwrap_or_default()
}

/// Adds to the `shared` monitors that `monitor` was shared now, with the `token` that shares it
/// again, if the user lets the portal remember it.
///
/// The token `used` for it works only once and is forgotten, and so is every monitor that `monitor`
/// overlaps, which is from before the monitors were rearranged.
fn remember(
    shared: &mut Vec<SharedMonitor>,
    monitor: Rect,
    token: Option<&str>,
    used: Option<&str>,
) {
    shared.retain(|known| {
        known.monitor.intersect(&monitor).is_none() && Some(known.token.as_str()) != used
    });
    if let Some(token) = token {
        let token = token.to_owned();
        shared.insert(0, SharedMonitor { monitor, token });
    }
}

fn save_shared_monitors(shared: &[SharedMonitor]) -> eyre::Result<()> {
    let Some(path) = shared_monitors_path() else {
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .wrap_err_with(|| format!("failed to create {}", dir.display()))?;
    }
    std::fs::write(&path, serde_json::to_string(shared)?)
        .wrap_err_with(|| format!("failed to write {}", path.display()))
}

pub(super) async fn close_portal(portal: PortalSession) {
    if let Err(err) = portal.session.close().await {
        tracing::debug!(?err, "failed to close the screen cast session");
    }
}

/// The file of the monitors shared before.
fn shared_monitors_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(dirs::cache_dir)
        .map(|dir| dir.join("screenyap").join("portal-restore-token"))
}

/// Asks the portal to share one monitor: the one shared before that `again` names, without a
/// dialog if the portal still allows it, or else one the user picks.
///
/// `overlay` is the layer shell's, where it draws, which knows the monitors by name.
///
/// Every failure after the session exists closes it, so no failed start leaves a screen cast
/// running, and no start that is taken back leaves the portal's dialog open.
pub(super) async fn open_portal_stream(
    again: Option<&SharedMonitor>,
    overlay: Option<&wayland::Overlay>,
    cancellation: &Cancellation,
) -> eyre::Result<PortalStream> {
    let token = again.map(|shared| shared.token.as_str());
    let portal = Screencast::new()
        .await
        .wrap_err("the ScreenCast portal is not available")?;
    let session = portal
        .create_session(CreateSessionOptions::default())
        .await
        .wrap_err("failed to open a screen cast session")?;
    let shared = tokio::select! {
        shared = share(&portal, &session, token, overlay) => shared,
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
    overlay: Option<&wayland::Overlay>,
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

    let stream = streams
        .streams()
        .first()
        .ok_or_eyre("the screen cast has no stream")?;
    // Hyprland's portal puts every monitor at the desktop's corner, with its size in the picture's
    // pixels, but also names it.
    let named = match (overlay, stream.mapping_id()) {
        (Some(overlay), Some(name)) => overlay.monitor_named(name).await?,
        _ => None,
    };
    let monitor = match (named, stream.position(), stream.size()) {
        (Some(monitor), ..) => monitor,
        (None, Some((x, y)), Some((width, height))) => Rect {
            x: f64::from(x),
            y: f64::from(y),
            width: f64::from(width),
            height: f64::from(height),
        },
        _ => eyre::bail!("the screen cast did not say which part of the desktop it shows"),
    };
    let mut shared = shared_monitors();
    remember(&mut shared, monitor, streams.restore_token(), token);
    // Without it, the next recording of this monitor only shows the portal's dialog again.
    if let Err(err) = save_shared_monitors(&shared) {
        tracing::warn!(?err, "failed to save which monitor was shared");
    }
    let remote = portal
        .open_pipe_wire_remote(session, OpenPipeWireRemoteOptions::default())
        .await
        .wrap_err("failed to connect to the screen cast's PipeWire stream")?;
    Ok(Shared {
        node: stream.pipe_wire_node_id(),
        monitor,
        remote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each monitor keeps its newest token, the last one shared comes first, and a token that was
    /// used is gone, also when it shared another monitor than it was saved for.
    #[test]
    fn each_shared_monitor_keeps_its_newest_token() {
        let monitor = |x| Rect {
            x,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        };
        let (left, right) = (monitor(0.0), monitor(1920.0));
        let mut shared = Vec::new();
        remember(&mut shared, left, Some("a"), None);
        remember(&mut shared, right, Some("b"), None);
        remember(&mut shared, left, Some("c"), Some("a"));
        let known = |shared: &[SharedMonitor]| {
            let known = shared
                .iter()
                .map(|known| (known.monitor, known.token.clone()));
            known.collect::<Vec<_>>()
        };
        assert_eq!(
            known(&shared),
            [(left, "c".to_owned()), (right, "b".to_owned())]
        );

        // A wider monitor took the left one's place, so neither old place exists any more.
        let wide = Rect {
            width: 2560.0,
            ..left
        };
        remember(&mut shared, wide, Some("d"), None);
        assert_eq!(known(&shared), [(wide, "d".to_owned())]);

        // The token shared another monitor, which the user does not let the portal remember.
        remember(&mut shared, monitor(2560.0), None, Some("d"));
        assert_eq!(known(&shared), []);
    }
}
