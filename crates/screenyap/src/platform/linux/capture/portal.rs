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
use crate::platform::linux::{Output, wayland};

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
    pub(super) monitor: Output,
}

/// A monitor the user shared before, and the token that shares it again without a dialog.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct SharedMonitor {
    /// The monitor's area in the compositor's logical coordinates, when it was shared.
    monitor: Rect,
    /// What told the monitor from the others, if anything did.
    #[serde(default)]
    id: Option<String>,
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

/// Finds what was `shared` of the monitor `id` before, wherever the monitor was then.
///
/// Without an identity now or then, it is the one that was where the monitor is now, which
/// `is_there` says.
pub(super) fn shared_before<'a>(
    shared: &'a [SharedMonitor],
    id: Option<&str>,
    is_there: impl Fn(Rect) -> bool,
) -> Option<&'a SharedMonitor> {
    let by_id = shared
        .iter()
        .find(|known| id.is_some() && known.id.as_deref() == id);
    by_id.or_else(|| {
        shared
            .iter()
            .find(|known| (id.is_none() || known.id.is_none()) && is_there(known.monitor))
    })
}

/// Adds to the `shared` monitors that `monitor` was shared now, with the `token` that shares it
/// again, if the user lets the portal remember it.
///
/// The token `used` for it works only once and is forgotten, and so is what was known of `monitor`.
/// A known monitor without an identity is forgotten when `monitor` overlaps it, since its place is
/// then from before the monitors were rearranged.
fn remember(
    shared: &mut Vec<SharedMonitor>,
    monitor: Output,
    token: Option<&str>,
    used: Option<&str>,
) {
    let Output { place, id } = monitor;
    shared.retain(|known| {
        let another = match &known.id {
            Some(_) => known.id != id,
            None => known.monitor.intersect(&place).is_none(),
        };
        another && Some(known.token.as_str()) != used
    });
    if let Some(token) = token {
        let known = SharedMonitor {
            monitor: place,
            id,
            token: token.to_owned(),
        };
        shared.insert(0, known);
    }
}

/// Which of the `monitors` a stream shows that the portal calls `name` and says is at `place`.
///
/// What the desktop says of the monitor counts, since the portal may round its size differently.
fn shown(name: Option<&str>, place: Option<Rect>, monitors: &[Output]) -> Option<Output> {
    // Hyprland's portal puts every monitor at the desktop's corner, with its size in the picture's
    // pixels, but also names it.
    let named = monitors
        .iter()
        .find(|monitor| name.is_some() && monitor.id.as_deref() == name);
    let corner = |place: Rect| (place.x, place.y);
    let there = monitors
        .iter()
        .find(|monitor| place.map(corner) == Some(corner(monitor.place)));
    let unknown = place.map(|place| Output { place, id: None });
    named.or(there).cloned().or(unknown)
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
/// `monitors` are the desktop's, as far as it tells them apart, which the layer shell's `overlay`
/// is asked for again, since the portal's dialog may have been open for long.
///
/// Every failure after the session exists closes it, so no failed start leaves a screen cast
/// running, and no start that is taken back leaves the portal's dialog open.
pub(super) async fn open_portal_stream(
    again: Option<&SharedMonitor>,
    monitors: &[Output],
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
        shared = share(&portal, &session, token, monitors, overlay) => shared,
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
    monitor: Output,
    remote: OwnedFd,
}

/// Selects a monitor, starts the screen cast and connects to its PipeWire stream.
async fn share(
    portal: &Screencast,
    session: &ashpd::desktop::Session<Screencast>,
    token: Option<&str>,
    monitors: &[Output],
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
    let place = stream.position().zip(stream.size());
    let place = place.map(|((x, y), (width, height))| Rect {
        x: f64::from(x),
        y: f64::from(y),
        width: f64::from(width),
        height: f64::from(height),
    });
    let monitor = match overlay {
        Some(overlay) => shown(stream.mapping_id(), place, &overlay.monitors().await?),
        None => shown(stream.mapping_id(), place, monitors),
    };
    let monitor =
        monitor.ok_or_eyre("the screen cast did not say which part of the desktop it shows")?;
    let mut shared = shared_monitors();
    remember(&mut shared, monitor.clone(), streams.restore_token(), token);
    if streams.restore_token().is_none() {
        tracing::info!(
            monitor = ?monitor.place,
            "the desktop gave no lasting permission for this monitor, so it may ask again next \
             time; the README says how Sway can remember it"
        );
    }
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

    const LEFT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };
    const RIGHT: Rect = Rect { x: 1920.0, ..LEFT };

    fn monitor(place: Rect, id: Option<&str>) -> Output {
        Output {
            place,
            id: id.map(str::to_owned),
        }
    }

    /// The tokens, the last one shared first.
    fn tokens(shared: &[SharedMonitor]) -> Vec<&str> {
        shared.iter().map(|known| known.token.as_str()).collect()
    }

    /// The token that shares the monitor `id`, which is at `place` now.
    fn token_for<'a>(
        shared: &'a [SharedMonitor],
        id: Option<&str>,
        place: Rect,
    ) -> Option<&'a str> {
        shared_before(shared, id, |known| known == place).map(|known| known.token.as_str())
    }

    /// Where nothing tells the monitors apart, each place keeps its newest token, and a token that
    /// was used is gone, also when it shared another monitor than it was saved for.
    #[test]
    fn a_monitor_nothing_names_is_found_by_its_place() {
        let mut shared = Vec::new();
        remember(&mut shared, monitor(LEFT, None), Some("a"), None);
        remember(&mut shared, monitor(RIGHT, None), Some("b"), None);
        remember(&mut shared, monitor(LEFT, None), Some("c"), Some("a"));
        assert_eq!(tokens(&shared), ["c", "b"]);
        assert_eq!(token_for(&shared, None, RIGHT), Some("b"));

        // A wider monitor took the left one's place, so neither old place exists any more.
        let wide = Rect {
            width: 2560.0,
            ..LEFT
        };
        remember(&mut shared, monitor(wide, None), Some("d"), None);
        assert_eq!(tokens(&shared), ["d"]);

        // The token shared another monitor, which the user does not let the portal remember.
        let further = Rect { x: 2560.0, ..LEFT };
        remember(&mut shared, monitor(further, None), None, Some("d"));
        assert_eq!(tokens(&shared), Vec::<&str>::new());
    }

    /// Monitors that are told apart keep their tokens when they swap places, are turned, or leave
    /// their place to another one.
    #[test]
    fn a_monitor_is_found_again_wherever_it_is() {
        let mut shared = Vec::new();
        remember(&mut shared, monitor(LEFT, Some("laptop")), Some("a"), None);
        remember(&mut shared, monitor(RIGHT, Some("desk")), Some("b"), None);
        assert_eq!(token_for(&shared, Some("laptop"), RIGHT), Some("a"));
        assert_eq!(token_for(&shared, Some("desk"), LEFT), Some("b"));

        let turned = Rect {
            width: 1080.0,
            height: 1920.0,
            ..LEFT
        };
        remember(
            &mut shared,
            monitor(turned, Some("desk")),
            Some("c"),
            Some("b"),
        );
        assert_eq!(tokens(&shared), ["c", "a"]);
        assert_eq!(token_for(&shared, Some("beamer"), LEFT), None);

        // One that the desktop cannot identify now takes no token from those it could.
        let wide = Rect {
            width: 3840.0,
            ..LEFT
        };
        remember(&mut shared, monitor(wide, None), Some("d"), Some("c"));
        assert_eq!(tokens(&shared), ["d", "a"]);
    }

    /// A file from a version that saved only places still shares its monitors, which then get
    /// their names.
    #[test]
    fn a_monitor_shared_by_an_older_version_gets_its_name() -> eyre::Result<()> {
        let saved = indoc::indoc! {r#"
            [
                {"monitor": {"x": 0.0, "y": 0.0, "width": 1920.0, "height": 1080.0}, "token": "a"},
                {"monitor": {"x": 1920.0, "y": 0.0, "width": 1920.0, "height": 1080.0}, "token": "b"}
            ]
        "#};
        let mut shared: Vec<SharedMonitor> = serde_json::from_str(saved)?;
        assert_eq!(token_for(&shared, Some("desk"), RIGHT), Some("b"));
        remember(
            &mut shared,
            monitor(RIGHT, Some("desk")),
            Some("c"),
            Some("b"),
        );
        let mut shared: Vec<SharedMonitor> =
            serde_json::from_str(&serde_json::to_string(&shared)?)?;
        assert_eq!(token_for(&shared, Some("desk"), LEFT), Some("c"));

        // The place in the old entry is from before the monitors swapped places.
        remember(
            &mut shared,
            monitor(LEFT, Some("desk")),
            Some("d"),
            Some("c"),
        );
        assert_eq!(tokens(&shared), ["d"]);
        Ok(())
    }

    /// A monitor that took the wanted one's place meanwhile is not the wanted one.
    #[test]
    fn a_monitor_is_told_by_its_identity_before_its_place() {
        let (laptop, desk) = (monitor(LEFT, Some("laptop")), monitor(LEFT, Some("desk")));
        assert!(!laptop.is(&desk, true));
        assert!(laptop.is(&monitor(RIGHT, Some("laptop")), false));
        let nameless = monitor(LEFT, None);
        assert!(laptop.is(&nameless, true) && !nameless.is(&desk, false));
    }

    /// The portal's name for a stream says more than its place, which Hyprland's portal gets wrong.
    #[test]
    fn a_stream_shows_the_monitor_the_portal_names() {
        let monitors = [monitor(LEFT, Some("DP-1")), monitor(RIGHT, Some("DP-2"))];
        let corner = Rect {
            width: 3840.0,
            height: 2160.0,
            ..LEFT
        };
        let [left, right] = &monitors;
        assert_eq!(
            shown(Some("DP-2"), Some(corner), &monitors).as_ref(),
            Some(right)
        );
        let rounded = Rect {
            width: 1921.0,
            ..LEFT
        };
        assert_eq!(shown(None, Some(rounded), &monitors).as_ref(), Some(left));
        assert_eq!(shown(Some("7"), Some(LEFT), &[]), Some(monitor(LEFT, None)));
        assert_eq!(shown(Some("7"), None, &monitors), None);
    }
}
