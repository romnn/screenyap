//! What the X server says about the desktop: its monitors, the pointer, the focused window, and
//! whether a compositing manager runs.

use x11rb::NONE;
use x11rb::errors::ReplyError;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState, Window};
use x11rb::rust_connection::RustConnection;

use super::setup::Setup;
use crate::geometry::{Point, Rect};
use crate::platform::{Region, WindowInfo};

/// The monitors' areas in X screen pixels.
pub(super) fn monitors(
    connection: &RustConnection,
    setup: &Setup,
) -> Result<Vec<Rect>, ReplyError> {
    let reply = connection.randr_get_monitors(setup.root, true)?.reply()?;
    Ok(reply
        .monitors
        .iter()
        .map(|monitor| Rect {
            x: f64::from(monitor.x),
            y: f64::from(monitor.y),
            width: f64::from(monitor.width),
            height: f64::from(monitor.height),
        })
        .collect())
}

/// Where the pointer is, in X screen pixels.
pub(super) fn pointer(connection: &RustConnection, setup: &Setup) -> Result<Point, ReplyError> {
    let reply = connection.query_pointer(setup.root)?.reply()?;
    Ok(Point {
        x: f64::from(reply.root_x),
        y: f64::from(reply.root_y),
    })
}

/// How many X screen pixels the desktop draws one logical pixel with, such as 2 on a high-density
/// screen: the text resolution it tells every X client, over the 96 dots per inch of scale one.
pub(super) fn scale(connection: &RustConnection, _: &Setup) -> Result<f64, ReplyError> {
    let resources = x11rb::resource_manager::new_from_default(connection)?;
    let dpi = resources.get_value::<f64>("Xft.dpi", "").ok().flatten();
    Ok(dpi.map_or(1.0, |dpi| (dpi / 96.0).max(1.0)))
}

/// Whether a compositing manager runs, which blends the overlay's transparent windows.
///
/// Under XWayland the Wayland compositor blends them whatever this says.
pub(super) fn composited(connection: &RustConnection, setup: &Setup) -> Result<bool, ReplyError> {
    let owner = connection
        .get_selection_owner(setup.atoms.compositing_manager)?
        .reply()?
        .owner;
    Ok(owner != NONE)
}

/// The window the window manager says has focus, with its frame, or `None` when it names none
/// or the window it names is gone.
pub(super) fn focused_window(
    connection: &RustConnection,
    setup: &Setup,
) -> Result<Option<WindowInfo>, ReplyError> {
    match describe_focused_window(connection, setup) {
        // The window manager may still name a window that closed a moment ago.
        Err(ReplyError::X11Error(err)) => {
            tracing::debug!(?err, "the focused window is gone");
            Ok(None)
        }
        described => described,
    }
}

fn describe_focused_window(
    connection: &RustConnection,
    setup: &Setup,
) -> Result<Option<WindowInfo>, ReplyError> {
    let atoms = &setup.atoms;
    let active = connection
        .get_property(
            false,
            setup.root,
            atoms.net_active_window,
            AtomEnum::WINDOW,
            0,
            1,
        )?
        .reply()?;
    let Some(window) = active
        .value32()
        .and_then(|mut windows| windows.next())
        .filter(|window| *window != NONE)
    else {
        return Ok(None);
    };
    // A minimized window may still be named for a moment after it is gone from the screen.
    if connection.get_window_attributes(window)?.reply()?.map_state != MapState::VIEWABLE {
        return Ok(None);
    }
    let geometry = connection.get_geometry(window)?.reply()?;
    let origin = connection
        .translate_coordinates(window, setup.root, 0, 0)?
        .reply()?;
    // The frame the window manager draws around the window: left, right, top and bottom.
    let extents = connection
        .get_property(
            false,
            window,
            atoms.net_frame_extents,
            AtomEnum::CARDINAL,
            0,
            4,
        )?
        .reply()?;
    let [left, right, top, bottom] = extents
        .value32()
        .and_then(|values| <[u32; 4]>::try_from(values.collect::<Vec<_>>()).ok())
        .unwrap_or_default()
        .map(f64::from);
    let frame = Rect {
        x: f64::from(origin.dst_x) - left,
        y: f64::from(origin.dst_y) - top,
        width: f64::from(geometry.width) + left + right,
        height: f64::from(geometry.height) + top + bottom,
    };
    Ok(Some(WindowInfo {
        frame: Region::OnX(frame),
        title: title(connection, setup, window)?,
    }))
}

/// The window's title: `_NET_WM_NAME` in UTF-8, or else `WM_NAME` in Latin-1.
fn title(
    connection: &RustConnection,
    setup: &Setup,
    window: Window,
) -> Result<Option<String>, ReplyError> {
    let name = connection
        .get_property(
            false,
            window,
            setup.atoms.net_wm_name,
            setup.atoms.utf8_string,
            0,
            1024,
        )?
        .reply()?;
    if !name.value.is_empty() {
        return Ok(Some(String::from_utf8_lossy(&name.value).into_owned()));
    }
    let name = connection
        .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 1024)?
        .reply()?;
    Ok((!name.value.is_empty()).then(|| name.value.iter().copied().map(char::from).collect()))
}
