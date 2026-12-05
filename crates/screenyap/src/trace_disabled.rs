//! The stand-in for `--trace-output` in a build without the `trace` feature, which never asks for
//! a trace.

use std::path::Path;

use color_eyre::eyre;
use tracing_subscriber::layer::Identity;

/// The trace being written, which is none in this build.
pub struct Recording;

#[expect(
    clippy::unnecessary_wraps,
    reason = "it matches the `trace` build's signature"
)]
pub fn layer(_path: Option<&Path>) -> eyre::Result<(Option<Identity>, Recording)> {
    Ok((None, Recording))
}

impl Recording {
    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "it matches the `trace` build's signature"
    )]
    pub fn finish(self) -> eyre::Result<()> {
        Ok(())
    }
}
