//! The optional GNOME Shell extension, which draws the overlay inside GNOME Shell and names the
//! focused window, and screenyap's side of its D-Bus interface.
//!
//! GNOME Shell loads a newly installed extension only at the next login, so until then, and
//! whenever the user disables it, screenyap draws through XWayland instead.
//! The extension's own code is in `extension/`.

mod install;
mod mutter;

use color_eyre::eyre::{self, WrapErr as _};
use futures_util::StreamExt as _;
use tokio::sync::{mpsc, oneshot};

use crate::clock::MonotonicTime;
use crate::drawing::{FinishedDrawing, INK, Shape, Tool};
use crate::geometry::{Point, Rect};
use crate::platform::linux::Output;
use crate::platform::{Region, TakeId, WindowInfo};

/// The oldest version of the extension's interface, `PROTOCOL_VERSION` in
/// `extension/service.js`, that can draw a take: later versions only added methods.
///
/// Until the next login loads the update, an extension at 2 therefore draws, and only the hide key
/// fails; without the other methods a take does without what they add.
const OLDEST_DRAWING_VERSION: u32 = 2;

/// Why the extension cannot draw a take.
#[derive(Debug)]
pub enum Unavailable {
    /// GNOME Shell does not run it now: it was installed after the login, or it is disabled.
    NotRunning,
    /// The extension does not support this version of GNOME.
    Unsupported { gnome: String },
    /// GNOME Shell runs a copy too old to draw until the next login loads the update.
    Outdated,
}

#[zbus::proxy(
    interface = "io.github.romnn.Screenyap.Overlay1",
    default_service = "io.github.romnn.Screenyap.Overlay",
    default_path = "/io/github/romnn/Screenyap/Overlay"
)]
trait Overlay {
    fn begin(&self, style: &str, area: &str) -> zbus::Result<bool>;
    fn hide_pill(&self) -> zbus::Result<()>;
    fn set_hidden(&self, hidden: bool) -> zbus::Result<()>;
    fn show_indicator(&self, take: u64) -> zbus::Result<()>;
    fn hide_indicator(&self) -> zbus::Result<()>;
    fn end(&self) -> zbus::Result<()>;
    fn set_tool(&self, tool: &str) -> zbus::Result<()>;
    fn grow_tool(&self, tool: &str) -> zbus::Result<()>;
    fn finish_drawing(&self) -> zbus::Result<()>;
    fn focused_window(&self) -> zbus::Result<String>;
    fn desktop(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn protocol_version(&self) -> zbus::Result<u32>;

    #[zbus(signal)]
    fn drawing_finished(&self, drawing: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn stop_requested(&self, take: u64) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.gnome.Shell",
    default_service = "org.gnome.Shell",
    default_path = "/org/gnome/Shell"
)]
trait Shell {
    #[zbus(property)]
    fn shell_version(&self) -> zbus::Result<String>;
}

/// What the extension calls `tool`.
fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Pen => "pen",
        Tool::Rectangle => "rectangle",
        Tool::Eraser => "eraser",
    }
}

/// Whether a call failed because the running extension's interface lacks the method, as an
/// older copy of it does.
fn is_unknown_method(err: &zbus::Error) -> bool {
    matches!(err, zbus::Error::FDO(err) if matches!(**err, zbus::fdo::Error::UnknownMethod(_)))
}

/// A drawing as the extension reports it.
#[derive(serde::Deserialize)]
struct DrawingJson {
    shape: Shape,
    started_us: u64,
    finished_us: u64,
    bounds: Rect,
    samples: Vec<Point>,
    /// An extension from before a screenyap update, which runs until the next login, may not
    /// say it.
    #[serde(default)]
    after_removal: bool,
}

/// The focused window as the extension reports it.
#[derive(serde::Deserialize)]
struct WindowJson {
    frame: Rect,
    title: Option<String>,
}

/// The desktop as the extension reports it, in the compositor's logical coordinates.
#[derive(serde::Deserialize)]
struct DesktopJson {
    monitors: Vec<Rect>,
    pointer: Point,
}

/// GNOME's monitors, and where the pointer is among them, in logical coordinates.
#[derive(Debug)]
pub struct Desktop {
    pub monitors: Vec<Output>,
    pub pointer: Point,
}

/// The connection to the running extension.
#[derive(Debug)]
pub struct Extension {
    overlay: OverlayProxy<'static>,
    /// The version of GNOME, if the extension does not support it.
    unsupported: Option<String>,
    /// Barriers to answer once every drawing that has arrived is sent.
    barriers: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

impl Extension {
    /// Connects to the extension's D-Bus interface, whether or not GNOME Shell runs the
    /// extension now, and forwards its drawings to `drawings`.
    ///
    /// The installed copy is brought up to date first, for GNOME Shell to load at its next
    /// login.
    ///
    /// # Errors
    ///
    /// Returns an error when the interface's proxy or its signal cannot be set up.
    pub async fn connect(
        connection: &zbus::Connection,
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
        stops: mpsc::UnboundedSender<TakeId>,
    ) -> eyre::Result<Self> {
        if let Err(err) = install::prepare_for_next_login().await {
            tracing::warn!(?err, "failed to install the GNOME Shell extension");
        }
        let unsupported = unsupported_version(connection)
            .await
            .inspect_err(|err| tracing::debug!(?err, "failed to find GNOME's version"))
            .unwrap_or_default();
        // Without a cache every property read asks the extension, so a read tells whether it
        // runs now.
        let overlay = OverlayProxy::builder(connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        let mut signals = overlay.receive_drawing_finished().await?;
        let (barriers, mut reached) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
        tokio::spawn(async move {
            loop {
                // D-Bus keeps the order of the extension's signals and replies, so with the
                // drawings looked at first, a barrier set after a reply is behind every drawing
                // from before it.
                let signal = tokio::select! {
                    biased;
                    Some(signal) = signals.next() => signal,
                    Some(reached) = reached.recv() => {
                        if reached.send(()).is_err() {
                            tracing::debug!("nobody waited for the drawings to arrive");
                        }
                        continue;
                    }
                    else => break,
                };
                let drawing = signal
                    .args()
                    .map_err(eyre::Report::from)
                    .and_then(|args| parse_drawing(&args.drawing));
                match drawing {
                    Ok(drawing) => {
                        if drawings.send(drawing).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(?err, "ignored a malformed drawing from the extension");
                    }
                }
            }
        });
        let mut stop_requests = overlay.receive_stop_requested().await?;
        tokio::spawn(async move {
            while let Some(signal) = stop_requests.next().await {
                match signal.args() {
                    Ok(args) => {
                        if stops.send(TakeId(args.take)).is_err() {
                            break;
                        }
                    }
                    Err(err) => tracing::warn!(?err, "ignored a malformed stop request"),
                }
            }
        });
        Ok(Self {
            overlay,
            unsupported,
            barriers,
        })
    }

    /// Whether GNOME Shell runs the extension now in a protocol version that can draw a take.
    ///
    /// # Errors
    ///
    /// Returns why it cannot when it does not run or runs a copy too old to draw.
    pub async fn can_draw(&self) -> Result<(), Unavailable> {
        match self.overlay.protocol_version().await {
            Ok(version) if version >= OLDEST_DRAWING_VERSION => Ok(()),
            Ok(version) => {
                tracing::debug!(
                    version,
                    "the running GNOME Shell extension is too old to draw"
                );
                Err(Unavailable::Outdated)
            }
            Err(err) => {
                tracing::debug!(?err, "the GNOME Shell extension is not running");
                Err(match &self.unsupported {
                    Some(gnome) => Unavailable::Unsupported {
                        gnome: gnome.clone(),
                    },
                    None => Unavailable::NotRunning,
                })
            }
        }
    }

    /// Shows the overlay, and the recording pill at the bottom of `recorded`, in stage
    /// coordinates; says whether the pill shows, which an area too small to hold it goes without.
    pub async fn begin_overlay(&self, recorded: Rect) -> eyre::Result<bool> {
        let style = serde_json::json!({
            "color": [INK.color.red, INK.color.green, INK.color.blue],
            "width": INK.width,
        });
        let area = serde_json::json!({
            "x": recorded.x,
            "y": recorded.y,
            "width": recorded.width,
            "height": recorded.height,
        });
        Ok(self
            .overlay
            .begin(&style.to_string(), &area.to_string())
            .await?)
    }

    /// Removes the recording pill once the recording stops, and leaves the drawings.
    pub async fn hide_pill(&self) -> eyre::Result<()> {
        Ok(self.overlay.hide_pill().await?)
    }

    /// Hides the drawings and the pill without forgetting them, or shows them again.
    pub async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        match self.overlay.set_hidden(hidden).await {
            Err(err) if is_unknown_method(&err) => eyre::bail!(
                "the GNOME Shell extension running now is too old to hide the drawings; log out \
                 and back in to load its update"
            ),
            hidden => Ok(hidden?),
        }
    }

    /// Shows the recording icon in the top bar for `take`; an extension older than protocol 4
    /// has none, and the take goes without it.
    pub async fn show_indicator(&self, take: TakeId) {
        match self.overlay.show_indicator(take.0).await {
            Ok(()) => {}
            Err(err) if is_unknown_method(&err) => tracing::debug!(
                "the GNOME Shell extension running now shows no recording icon before the next login"
            ),
            Err(err) => tracing::warn!(?err, "failed to show the recording icon"),
        }
    }

    /// Removes the recording icon from the top bar.
    pub async fn hide_indicator(&self) {
        match self.overlay.hide_indicator().await {
            Ok(()) => {}
            Err(err) if is_unknown_method(&err) => {}
            Err(err) => tracing::warn!(?err, "failed to remove the recording icon"),
        }
    }

    pub async fn end_overlay(&self) -> eyre::Result<()> {
        Ok(self.overlay.end().await?)
    }

    pub async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<()> {
        Ok(self.overlay.set_tool(tool.map_or("", tool_name)).await?)
    }

    /// Goes on with `tool` in place of the one in use, also in a drag in progress; an extension
    /// older than protocol 5 uses it from the next drag on.
    pub async fn grow_tool(&self, tool: Tool) -> eyre::Result<()> {
        match self.overlay.grow_tool(tool_name(tool)).await {
            Err(err) if is_unknown_method(&err) => self.set_tool(Some(tool)).await,
            grown => Ok(grown?),
        }
    }

    /// Puts the tool away, with a drag in progress finished where it is, and returns once every
    /// drawing finished until then is sent; with an extension older than protocol 6 the drag goes
    /// on until its button is released.
    pub async fn finish_drawing(&self) -> eyre::Result<()> {
        match self.overlay.finish_drawing().await {
            Err(err) if is_unknown_method(&err) => self.set_tool(None).await?,
            finished => finished?,
        }
        let (reached, sent) = oneshot::channel();
        self.barriers
            .send(reached)
            .map_err(|_| eyre::eyre!("the extension's drawings are no longer received"))?;
        sent.await
            .wrap_err("the extension's drawings are no longer received")
    }

    pub async fn focused_window(&self) -> eyre::Result<Option<WindowInfo>> {
        let json = self.overlay.focused_window().await?;
        if json.is_empty() {
            return Ok(None);
        }
        let WindowJson { frame, title } = serde_json::from_str(&json)?;
        Ok(Some(WindowInfo {
            frame: Region::Logical(frame),
            title,
        }))
    }

    /// The monitors and the pointer; `None` from an extension older than protocol 6, which does
    /// not say.
    pub async fn desktop(&self) -> eyre::Result<Option<Desktop>> {
        let json = match self.overlay.desktop().await {
            Ok(json) => json,
            Err(err) if is_unknown_method(&err) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let DesktopJson { monitors, pointer } = serde_json::from_str(&json)?;
        // Without it, GNOME asks again to share a monitor once the monitors were rearranged.
        let identified = mutter::monitors(self.overlay.inner().connection())
            .await
            .inspect_err(|err| tracing::warn!(?err, "nothing tells the monitors apart"))
            .unwrap_or_default();
        let monitors = monitors.into_iter().map(|place| Output {
            place,
            id: identified
                .iter()
                .find(|monitor| (monitor.corner.x, monitor.corner.y) == (place.x, place.y))
                .map(|monitor| monitor.id.clone()),
        });
        Ok(Some(Desktop {
            monitors: monitors.collect(),
            pointer,
        }))
    }
}

/// The version of GNOME, if the extension does not support it.
async fn unsupported_version(connection: &zbus::Connection) -> eyre::Result<Option<String>> {
    let shell = ShellProxy::builder(connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let gnome = shell.shell_version().await?;
    Ok((!install::supports(&gnome)?).then_some(gnome))
}

fn parse_drawing(json: &str) -> eyre::Result<FinishedDrawing> {
    let DrawingJson {
        shape,
        started_us,
        finished_us,
        bounds,
        samples,
        after_removal,
    } = serde_json::from_str(json)?;
    Ok(FinishedDrawing {
        shape,
        started_at: MonotonicTime::from_nanos(started_us.saturating_mul(1000)),
        finished_at: MonotonicTime::from_nanos(finished_us.saturating_mul(1000)),
        // The extension reports the bare geometry, which has no area for a straight stroke;
        // the visible ink is half the ink's width wider on each side.
        bounds: bounds.grown(INK.width / 2.0),
        samples,
        after_removal,
    })
}

#[cfg(test)]
mod tests {
    /// The reply GNOME Shell sends for `SetHidden` from an extension older than protocol 3.
    #[test]
    fn an_older_extensions_missing_method_is_recognized() -> eyre::Result<()> {
        let call = zbus::Message::method_call("/io/github/romnn/Screenyap/Overlay", "SetHidden")
            .interface("io.github.romnn.Screenyap.Overlay1")
            .build(&(true,))?;
        let reply =
            zbus::Message::error(&call.header(), "org.freedesktop.DBus.Error.UnknownMethod")
                .build(&("No such method “SetHidden”",))?;
        assert!(is_unknown_method(&zbus::Error::from(reply)));
        Ok(())
    }

    use super::*;

    #[test]
    fn parses_a_drawing_from_the_extension() {
        let drawing = parse_drawing(indoc::indoc! {r#"
            {"shape":"rectangle","started_us":1000,"finished_us":2500,
             "bounds":{"x":10,"y":20,"width":300,"height":40},
             "samples":[{"x":10,"y":20},{"x":310,"y":60}]}
        "#})
        .unwrap();
        assert_eq!(drawing.shape, Shape::Rectangle);
        // The bounds are the visible ink, the ink's width around the geometry.
        assert_eq!(
            drawing.bounds,
            Rect {
                x: 7.5,
                y: 17.5,
                width: 305.0,
                height: 45.0
            }
        );
        assert_eq!(drawing.finished_at, MonotonicTime::from_nanos(2_500_000));
        assert_eq!(drawing.samples.len(), 2);
        // An older extension does not say whether ink was removed.
        assert!(!drawing.after_removal);
    }
}
