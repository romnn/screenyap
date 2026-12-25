//! The clicks of a take in an X11 session: the presses that the X server delivers to apps, which
//! its RECORD extension reports.
//!
//! Whom a press was delivered to tells a click from a press that draws or that moves a window.
//! RECORD cuts an `XInput` event, which most apps get their presses as, before the position, so
//! that comes from the device's own press, which has the same time.
//!
//! This has a connection and a thread of its own, so it holds up neither drawing nor a stop, and a
//! take goes on without clicks when it fails.

use std::sync::Arc;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use rustix::net::{Shutdown, shutdown};
use tokio::sync::{mpsc, oneshot};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::{ParseError, ReplyError};
use x11rb::protocol::record::{self, CS, ConnectionExt as _, Range, Range8};
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xinput;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, ButtonPressEvent, ConnectionExt as _, GE_GENERIC_EVENT, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::x11_utils::TryParse as _;

use crate::clock::MonotonicTime;
use crate::geometry::Point;
use crate::platform::linux::clock::monotonic_now;
use crate::platform::{Click, ClickPosition};

/// Reports a take's clicks until it is dropped.
#[derive(Debug)]
pub struct Clicks {
    /// The connection that the clicks come in on, once its thread has opened it.
    connection: oneshot::Receiver<Arc<RustConnection>>,
}

impl Drop for Clicks {
    /// Ends the connection, and with it the thread, without waiting for the X server, which then
    /// frees what the connection asked for.
    fn drop(&mut self) {
        // A thread that opens its connection only after this finds nobody to give it to and ends.
        self.connection.close();
        if let Ok(connection) = self.connection.try_recv()
            && let Err(err) = shutdown(connection.stream(), Shutdown::Both)
        {
            tracing::debug!(?err, "failed to stop recording clicks");
        }
    }
}

/// Sends every press that reaches an app to `clicks` until the returned [`Clicks`] is dropped.
pub fn record_clicks(clicks: mpsc::UnboundedSender<Click>) -> eyre::Result<Clicks> {
    record_except(screenyap_and_window_manager, clicks)
}

/// As [`record_clicks`], where `not_apps` finds the connections whose presses are no clicks, each
/// by its first resource id, as RECORD names whom it delivers to.
pub(super) fn record_except(
    not_apps: impl FnOnce(&RustConnection, Window) -> eyre::Result<Vec<u32>> + Send + 'static,
    clicks: mpsc::UnboundedSender<Click>,
) -> eyre::Result<Clicks> {
    let (opened, connection) = oneshot::channel();
    std::thread::Builder::new()
        .name("clicks".to_owned())
        .spawn(move || {
            let recorder = match Recorder::connect(not_apps) {
                Ok(recorder) => recorder,
                Err(err) => {
                    tracing::warn!(?err, "this recording logs no clicks");
                    return;
                }
            };
            if opened.send(Arc::clone(&recorder.connection)).is_err() {
                return;
            }
            match recorder.run(&clicks) {
                // The end of the take ends the connection.
                Ok(()) | Err(ReplyError::ConnectionError(_)) => {}
                Err(err) => tracing::warn!(?err, "the rest of this recording logs no clicks"),
            }
        })
        .wrap_err("failed to start recording clicks")?;
    Ok(Clicks { connection })
}

struct Recorder {
    connection: Arc<RustConnection>,
    context: record::Context,
    root: Window,
    /// The major opcode that marks `XInput`'s events.
    xinput: Option<u8>,
    not_apps: Vec<u32>,
}

/// A press as one client got it.
struct Delivered {
    time: u32,
    button: u32,
    root: Window,
}

impl Recorder {
    fn connect(
        not_apps: impl FnOnce(&RustConnection, Window) -> eyre::Result<Vec<u32>>,
    ) -> eyre::Result<Self> {
        let (connection, screen) = x11rb::connect(None)?;
        let setup = connection.setup();
        let root = setup
            .roots
            .get(screen)
            .ok_or_eyre("the X server has no such screen")?
            .root;
        let xinput = connection
            .extension_information(xinput::X11_EXTENSION_NAME)?
            .map(|extension| extension.major_opcode);
        let not_apps = not_apps(&connection, root)
            .wrap_err("cannot tell the window manager's presses from the apps'")?;
        let context = connection.generate_id()?;
        connection
            .record_create_context(
                context,
                0,
                &[CS::ALL_CLIENTS.into()],
                &[Range {
                    device_events: Range8 {
                        first: BUTTON_PRESS_EVENT,
                        last: BUTTON_PRESS_EVENT,
                    },
                    // Asked for in a range of their own, XInput's events are not reported.
                    delivered_events: Range8 {
                        first: BUTTON_PRESS_EVENT,
                        last: GE_GENERIC_EVENT,
                    },
                    ..Range::default()
                }],
            )?
            .check()
            .wrap_err("the X server records no presses")?;
        Ok(Self {
            connection: Arc::new(connection),
            context,
            root,
            xinput,
            not_apps,
        })
    }

    /// Reads presses until the connection ends.
    fn run(&self, clicks: &mpsc::UnboundedSender<Click>) -> Result<(), ReplyError> {
        // The presses made that no app has got, oldest first.
        let mut made: Vec<ButtonPressEvent> = Vec::new();
        for reply in self.connection.record_enable_context(self.context)? {
            let reply = reply?;
            let (events, _) = reply.data.as_chunks::<32>();
            for event in events {
                // What a device did names no client.
                if reply.xid_base == 0 {
                    let (press, _) = ButtonPressEvent::try_parse(event)?;
                    made.push(press);
                    continue;
                }
                if self.not_apps.contains(&reply.xid_base) {
                    continue;
                }
                let Some(delivered) = self.delivered(event)? else {
                    continue;
                };
                // The X server turns the steps of a wheel into presses of buttons 4 to 7.
                if delivered.root != self.root || (4..=7).contains(&delivered.button) {
                    continue;
                }
                // The newest of its time, as a press is reported right before its delivery.
                // Taking it makes a press that several apps get one click.
                let Some(index) = made.iter().rposition(|press| press.time == delivered.time)
                else {
                    continue;
                };
                let press = made.remove(index);
                made.drain(..index);
                let click = Click {
                    at: instant(press.time),
                    position: ClickPosition {
                        point: Point {
                            x: f64::from(press.root_x),
                            y: f64::from(press.root_y),
                        },
                        exact: true,
                    },
                };
                if clicks.send(click).is_err() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The press among the events delivered to a client.
    ///
    /// Every other event, which includes the keys that apps get through `XInput`, is dropped here
    /// with only its kind read.
    fn delivered(&self, event: &[u8; 32]) -> Result<Option<Delivered>, ParseError> {
        match event[0] {
            BUTTON_PRESS_EVENT => {
                let (press, _) = ButtonPressEvent::try_parse(event)?;
                Ok(Some(Delivered {
                    time: press.time,
                    button: press.detail.into(),
                    root: press.root,
                }))
            }
            GE_GENERIC_EVENT if Some(event[1]) == self.xinput => {
                let (kind, rest) = u16::try_parse(&event[8..])?;
                if kind != xinput::BUTTON_PRESS_EVENT {
                    return Ok(None);
                }
                let (_device, rest) = u16::try_parse(rest)?;
                let (time, rest) = u32::try_parse(rest)?;
                let (button, rest) = u32::try_parse(rest)?;
                let (root, _) = u32::try_parse(rest)?;
                Ok(Some(Delivered { time, button, root }))
            }
            _ => Ok(None),
        }
    }
}

/// Every connection of screenyap, whose presses draw, and of the window manager.
fn screenyap_and_window_manager(
    connection: &RustConnection,
    root: Window,
) -> eyre::Result<Vec<u32>> {
    let setup = connection.setup();
    let manager = window_manager(connection, root)? & !setup.resource_id_mask;
    connections_of_processes(connection, [setup.resource_id_base, manager])
}

/// Every connection of the processes that the `known` ones belong to.
///
/// A window manager can get presses on another connection than the one it says it runs by.
pub(super) fn connections_of_processes(
    connection: &RustConnection,
    known: [u32; 2],
) -> eyre::Result<Vec<u32>> {
    let every_client = ClientIdSpec {
        client: x11rb::NONE,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let clients = connection
        .res_query_client_ids(&[every_client])?
        .reply()?
        .ids;
    let processes: Vec<_> = clients
        .iter()
        .filter(|client| known.contains(&client.spec.client))
        .map(|client| &client.value)
        .collect();
    eyre::ensure!(
        processes.len() == known.len(),
        "the X server does not name the process of every client"
    );
    Ok(clients
        .iter()
        .filter(|client| processes.contains(&&client.value))
        .map(|client| client.spec.client)
        .collect())
}

/// The window by which the window manager says it runs, which names itself.
fn window_manager(connection: &RustConnection, root: Window) -> eyre::Result<Window> {
    let check = connection
        .intern_atom(false, b"_NET_SUPPORTING_WM_CHECK")?
        .reply()?
        .atom;
    let named_by = |window| {
        connection
            .get_property(false, window, check, AtomEnum::WINDOW, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut windows| windows.next())
            .ok_or_eyre("the window manager does not name itself")
    };
    let manager = named_by(root)?;
    // The name of one that is gone may stay on the root window.
    eyre::ensure!(
        named_by(manager)? == manager,
        "the window manager is not the one that is named"
    );
    Ok(manager)
}

/// The instant of the X server's `time`, the monotonic clock's milliseconds cut to 32 bits.
fn instant(time: u32) -> MonotonicTime {
    let millis = monotonic_now().as_nanos() / 1_000_000;
    #[expect(clippy::cast_possible_truncation, reason = "the X server cuts it so")]
    let ago = (millis as u32).wrapping_sub(time);
    MonotonicTime::from_nanos(millis.saturating_sub(u64::from(ago)) * 1_000_000)
}
