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

use clap::{Parser, Subcommand};
use color_eyre::eyre::{self, OptionExt as _};

use config::Config;
use keys::KeyTracker;
use platform::KeyboardAccess;
use transcribe::Transcriber;

/// Record talk-and-draw design feedback for coding agents.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Options {
    /// The configuration file; defaults to config.toml in screenyap's configuration directory.
    #[arg(long, env = "SCREENYAP_CONFIG")]
    config: Option<PathBuf>,

    /// Without a command, screenyap runs as the daemon.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Lets screenyap read global keys, once per computer: on Linux it installs a udev rule
    /// with sudo, which needs no logout, or adds you to the input group.
    Setup {
        /// How to grant keyboard access on Linux; overrides `keyboard_access` under `[linux]`
        /// in the configuration file.
        #[arg(long, value_enum)]
        keyboard_access: Option<KeyboardAccess>,
    },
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
    let runtime = tokio::runtime::Runtime::new()?;
    if let Some(Command::Setup { keyboard_access }) = options.command {
        let access = keyboard_access.unwrap_or(config.linux.keyboard_access);
        return platform::block_on(&runtime, platform::setup(access));
    }
    let api_key = config
        .transcription
        .api_key_env
        .as_deref()
        .and_then(|name| std::env::var(name).ok());

    let options = daemon::Options {
        keys: KeyTracker::new(config.bindings()?),
        transcriber: Transcriber::new(&config.transcription, api_key)?,
        output_dir: config.output_dir(),
    };
    platform::block_on(&runtime, daemon::run(options))
}
