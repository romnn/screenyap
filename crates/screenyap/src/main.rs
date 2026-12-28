//! screenyap records the screen, the microphone and on-screen drawings into one folder a coding
//! agent can read.
//!
//! It runs as a daemon: a key chord starts and stops a recording, holding another chord draws on
//! the screen, and the finished folder's path goes to the clipboard.

mod arec;
mod chime;
mod clock;
mod config;
mod daemon;
mod drawing;
mod geometry;
mod keys;
mod platform;
mod quit;
mod recording;
mod transcribe;
mod video;

cfg_select! {
    feature = "trace" => {
        mod trace;
    }
    _ => {
        mod trace_disabled;
        use trace_disabled as trace;
    }
}

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use color_eyre::eyre::{self, OptionExt as _};
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use config::Config;
use keys::KeyTracker;
use platform::KeyboardAccess;
use quit::QuitRequest;
use transcribe::Transcriber;

/// Record talk-and-draw design feedback for coding agents.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Options {
    /// The configuration file; defaults to config.toml in screenyap's configuration directory.
    #[arg(long, env = "SCREENYAP_CONFIG")]
    config: Option<PathBuf>,

    /// Writes a Perfetto trace of screenyap's spans to this file, for profiling.
    #[cfg_attr(
        feature = "trace",
        arg(long, value_name = "FILE", env = "SCREENYAP_TRACE_OUTPUT")
    )]
    #[cfg_attr(not(feature = "trace"), arg(skip))]
    trace_output: Option<PathBuf>,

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
    /// Finishes a take that did not finish: transcribes its recording.mp4 and writes its
    /// recording.arec, which says what was lost, moves the folder to where finished recordings go,
    /// and prints where it is.
    Recover {
        /// The recording folder, which screenyap names when it starts.
        folder: PathBuf,
    },
}

fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    let options = Options::parse();
    let logs = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("screenyap=info")),
        );
    let (spans, recording) = trace::layer(options.trace_output.as_deref())?;
    tracing_subscriber::registry().with(logs).with(spans).init();

    let outcome = run(options);
    recording.finish()?;
    outcome
}

fn run(options: Options) -> eyre::Result<()> {
    // The configuration says where a recording goes, so finishing one needs the same.
    let recover_command = match &options.config {
        Some(config) => {
            let config = std::path::absolute(config)?;
            format!(r#"screenyap --config "{}" recover"#, config.display())
        }
        None => "screenyap recover".to_owned(),
    };
    let config_path = options
        .config
        .or_else(config::default_path)
        .ok_or_eyre("no configuration directory; pass --config")?;
    let config = Config::load(&config_path)?;
    let keys = &config.keys;
    tracing::info!(
        config = %config_path.display(),
        found = config_path.exists(),
        output_dir = %config.output_dir().display(),
        record_screen = keys.record_screen,
        record_window = keys.record_window,
        hide = keys.hide,
        pen = keys.pen,
        rectangle = keys.rectangle,
        eraser = keys.eraser,
        "read the configuration"
    );
    let runtime = tokio::runtime::Runtime::new()?;
    let api_key = config
        .transcription
        .api_key_env
        .as_deref()
        .and_then(|name| std::env::var(name).ok());
    match options.command {
        Some(Command::Setup { keyboard_access }) => {
            let access = keyboard_access.unwrap_or(config.linux.keyboard_access);
            return platform::block_on(&runtime, platform::setup(access));
        }
        Some(Command::Recover { folder }) => {
            let transcriber = Transcriber::new(&config.transcription, api_key)?;
            let folder = runtime.block_on(recording::recover(
                &folder,
                &transcriber,
                &config.output_dir(),
            ))?;
            // The folder's path on stdout lets scripts pick it up, as the daemon prints it.
            println!("{}", folder.display());
            return Ok(());
        }
        None => {}
    }

    let options = daemon::Options {
        quit: QuitRequest::listen(|| std::process::exit(130))?,
        keys: KeyTracker::new(config.bindings()?),
        transcriber: Transcriber::new(&config.transcription, api_key)?,
        output_dir: config.output_dir(),
        recover_command,
        sounds: config.sounds(),
    };
    platform::block_on(&runtime, daemon::run(options))
}
