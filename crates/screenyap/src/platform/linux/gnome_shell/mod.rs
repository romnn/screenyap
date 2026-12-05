//! The optional GNOME Shell extension, which draws the overlay inside GNOME Shell and names the
//! focused window, and screenyap's side of its D-Bus interface.
//!
//! GNOME Shell loads a newly installed extension only at the next login, so until then, and
//! whenever the user disables it, screenyap draws through XWayland instead.
//! The extension's own code is in `extension/`.

mod install;

use color_eyre::eyre;
use futures_util::StreamExt as _;
use tokio::sync::mpsc;

use crate::clock::MonotonicTime;
use crate::drawing::{FinishedDrawing, INK, Shape, Tool};
use crate::geometry::{Point, Rect};
use crate::platform::WindowInfo;

/// The D-Bus interface version this build drives; matches `PROTOCOL_VERSION` in
/// `extension/service.js`.
const PROTOCOL_VERSION: u32 = 3;

#[zbus::proxy(
    interface = "io.github.romnn.Screenyap.Overlay1",
    default_service = "io.github.romnn.Screenyap.Overlay",
    default_path = "/io/github/romnn/Screenyap/Overlay"
)]
trait Overlay {
    fn begin(&self, style: &str, area: &str) -> zbus::Result<bool>;
    fn hide_pill(&self) -> zbus::Result<()>;
    fn set_hidden(&self, hidden: bool) -> zbus::Result<()>;
    fn end(&self) -> zbus::Result<()>;
    fn set_tool(&self, tool: &str) -> zbus::Result<()>;
    fn focused_window(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn protocol_version(&self) -> zbus::Result<u32>;

    #[zbus(signal)]
    fn drawing_finished(&self, drawing: String) -> zbus::Result<()>;
}

/// A drawing as the extension reports it.
#[derive(serde::Deserialize)]
struct DrawingJson {
    shape: Shape,
    started_us: u64,
    finished_us: u64,
    bounds: Rect,
    samples: Vec<Point>,
}

/// The focused window as the extension reports it.
#[derive(serde::Deserialize)]
struct WindowJson {
    frame: Rect,
    title: Option<String>,
}

/// The connection to the running extension.
#[derive(Debug)]
pub struct Extension {
    overlay: OverlayProxy<'static>,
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
    ) -> eyre::Result<Self> {
        if let Err(err) = install::prepare_for_next_login().await {
            tracing::warn!(?err, "failed to install the GNOME Shell extension");
        }
        // Without a cache every property read asks the extension, so a read tells whether it
        // runs now.
        let overlay = OverlayProxy::builder(connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        let mut signals = overlay.receive_drawing_finished().await?;
        tokio::spawn(async move {
            while let Some(signal) = signals.next().await {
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
        Ok(Self { overlay })
    }

    /// Whether GNOME Shell runs the extension now, in the protocol version this build speaks.
    pub async fn is_running(&self) -> bool {
        match self.overlay.protocol_version().await {
            Ok(PROTOCOL_VERSION) => true,
            Ok(version) => {
                tracing::info!(
                    version,
                    "the running GNOME Shell extension is outdated until the next login"
                );
                false
            }
            Err(err) => {
                tracing::debug!(?err, "the GNOME Shell extension is not running");
                false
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

    /// Hides the drawings and the pill without forgetting them, with the tool put away, or
    /// shows them again.
    pub async fn set_hidden(&self, hidden: bool) -> eyre::Result<()> {
        Ok(self.overlay.set_hidden(hidden).await?)
    }

    pub async fn end_overlay(&self) -> eyre::Result<()> {
        Ok(self.overlay.end().await?)
    }

    pub async fn set_tool(&self, tool: Option<Tool>) -> eyre::Result<()> {
        let name = match tool {
            None => "",
            Some(Tool::Pen) => "pen",
            Some(Tool::Rectangle) => "rectangle",
            Some(Tool::Eraser) => "eraser",
        };
        Ok(self.overlay.set_tool(name).await?)
    }

    pub async fn focused_window(&self) -> eyre::Result<Option<WindowInfo>> {
        let json = self.overlay.focused_window().await?;
        if json.is_empty() {
            return Ok(None);
        }
        let WindowJson { frame, title } = serde_json::from_str(&json)?;
        Ok(Some(WindowInfo { frame, title }))
    }
}

fn parse_drawing(json: &str) -> eyre::Result<FinishedDrawing> {
    let DrawingJson {
        shape,
        started_us,
        finished_us,
        bounds,
        samples,
    } = serde_json::from_str(json)?;
    Ok(FinishedDrawing {
        shape,
        started_at: MonotonicTime::from_nanos(started_us.saturating_mul(1000)),
        finished_at: MonotonicTime::from_nanos(finished_us.saturating_mul(1000)),
        // The extension reports the bare geometry, which has no area for a straight stroke;
        // the visible ink is half the ink's width wider on each side.
        bounds: bounds.grown(INK.width / 2.0),
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_drawing_from_the_extension() {
        let drawing = parse_drawing(
            r#"{"shape":"rectangle","started_us":1000,"finished_us":2500,
                "bounds":{"x":10,"y":20,"width":300,"height":40},
                "samples":[{"x":10,"y":20},{"x":310,"y":60}]}"#,
        )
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
    }
}
