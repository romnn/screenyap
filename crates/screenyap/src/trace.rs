//! `--trace-output`: a Perfetto trace of screenyap's spans, for profiling.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Mutex;

use color_eyre::eyre::{self, WrapErr as _};
use tracing::Subscriber;
use tracing_perfetto::{FinishHandle, PerfettoLayer};
use tracing_subscriber::Layer;
use tracing_subscriber::registry::LookupSpan;

/// The trace being written; [`Recording::finish`] writes its end.
pub struct Recording(Option<FinishHandle>);

/// The layer that writes screenyap's spans to `path`, when a trace is asked for.
///
/// # Errors
///
/// Returns an error when the trace file cannot be created.
pub fn layer<S>(path: Option<&Path>) -> eyre::Result<(Option<impl Layer<S>>, Recording)>
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    let Some(path) = path else {
        return Ok((None, Recording(None)));
    };
    // A new file only, so a launch that fails, such as a second daemon, never empties a trace
    // another run is writing.
    let file = File::create_new(path)
        .wrap_err_with(|| format!("failed to create the trace {}", path.display()))?;
    let layer = PerfettoLayer::new(Mutex::new(BufWriter::new(file))).with_debug_annotations(true);
    let finish = layer.finish_handle();
    // Only screenyap's own spans; GStreamer's and the HTTP client's would swamp the trace.
    let layer = layer.with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
        metadata.target().starts_with("screenyap")
    }));
    Ok((Some(layer), Recording(Some(finish))))
}

impl Recording {
    /// Writes the end of the trace, which the global subscriber never drops.
    ///
    /// # Errors
    ///
    /// Returns an error when the trace file cannot be written.
    pub fn finish(self) -> eyre::Result<()> {
        if let Some(finish) = self.0 {
            finish
                .finish()
                .wrap_err("failed to write the trace's end")?;
        }
        Ok(())
    }
}
