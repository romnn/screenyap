//! screenyap records the screen, the microphone and on-screen drawings into one folder a coding
//! agent can read.
//!
//! It runs as a daemon: a key chord starts and stops a recording, holding another chord draws on
//! the screen, and the finished folder's path goes to the clipboard.

mod arec;
mod clock;
mod config;
mod daemon;
mod drawing;
mod geometry;
mod keys;
mod platform;
mod recording;
mod transcribe;
mod video;

use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::{self, OptionExt as _};

use config::Config;
use keys::KeyTracker;
use transcribe::Transcriber;

/// Record talk-and-draw design feedback for coding agents.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Options {
    /// The configuration file; defaults to config.toml in screenyap's configuration directory.
    #[arg(long, env = "SCREENYAP_CONFIG")]
    config: Option<PathBuf>,
}

fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("screenyap=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let options = Options::parse();
    let config_path = options
        .config
        .or_else(config::default_path)
        .ok_or_eyre("no configuration directory; pass --config")?;
    let config = Config::load(&config_path)?;
    let api_key = config
        .transcription
        .api_key_env
        .as_deref()
        .and_then(|name| std::env::var(name).ok());

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(daemon::run(daemon::Options {
        keys: KeyTracker::new(config.bindings()?),
        transcriber: Transcriber::new(&config.transcription, api_key)?,
        output_dir: config.output_dir(),
    }))
}
