//! The screenyap under test, with a folder, a configuration and a transcriber of its own.

use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use indoc::formatdoc;

/// What the transcriber hears in every recording.
pub const SPOKEN: &str = "this button is too small";

/// Long enough for a loaded machine, since nothing here should ever take it.
const PATIENCE: Duration = Duration::from_secs(30);

/// A running daemon, which is killed when this is dropped.
pub struct Daemon {
    process: Child,
    log: Receiver<String>,
    folders: Receiver<String>,
    home: tempfile::TempDir,
}

impl Daemon {
    pub fn start() -> eyre::Result<Self> {
        let home = tempfile::tempdir()?;
        let config = home.path().join("config.toml");
        std::fs::write(
            &config,
            formatdoc! {r#"
                output_dir = "{recordings}"
                sounds = false

                [transcription]
                endpoint = "http://127.0.0.1:{port}/v1"
            "#, recordings = home.path().join("recordings").display(), port = transcriber()?},
        )?;
        let mut process = Command::new(env!("CARGO_BIN_EXE_screenyap"))
            .arg("--config")
            .arg(config)
            .env("RUST_LOG", "screenyap=debug")
            .env("NO_COLOR", "1")
            // Otherwise a take restores the monitor that an earlier one shared.
            .env("XDG_STATE_HOME", home.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let log = lines(process.stderr.take());
        let folders = lines(process.stdout.take());
        let mut daemon = Self {
            process,
            log,
            folders,
            home,
        };
        daemon.wait_for("screenyap is ready")?;
        Ok(daemon)
    }

    /// Waits until the log says `what`, in a line that no earlier wait has passed.
    pub fn wait_for(&mut self, what: &str) -> eyre::Result<()> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .log
                .recv_timeout(left)
                .wrap_err_with(|| format!("screenyap never said {what:?}"))?;
            if line.contains(what) {
                return Ok(());
            }
        }
    }

    /// The folder of the take that was just stopped, once it is finished.
    pub fn delivered(&self) -> eyre::Result<PathBuf> {
        let folder = self
            .folders
            .recv_timeout(PATIENCE)
            .wrap_err("screenyap delivered no recording")?;
        assert!(folder.starts_with(&self.home.path().display().to_string()));
        Ok(folder.into())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Err(err) = self.process.kill().and_then(|()| self.process.wait()) {
            eprintln!("failed to end screenyap: {err}");
        }
    }
}

/// The lines of `stream` as they come, which also go to the test's own output.
pub fn lines(stream: Option<impl Read + Send + 'static>) -> Receiver<String> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for line in stream
            .into_iter()
            .flat_map(|stream| BufReader::new(stream).lines())
        {
            let Ok(line) = line else { return };
            eprintln!("{line}");
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    receiver
}

/// Starts a transcription endpoint that hears [`SPOKEN`] in everything, and returns its port.
fn transcriber() -> eyre::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let body = format!(
        r#"{{"text":"{SPOKEN}","segments":[{{"start":0.0,"end":1.0,"text":"{SPOKEN}"}}]}}"#
    );
    let answer = format!(
        // ast-grep-ignore: rust-multiline-string-needs-indoc
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    std::thread::spawn(move || {
        for connection in listener.incoming() {
            let answered = connection.and_then(|mut connection| {
                read_request(&mut connection)?;
                connection.write_all(answer.as_bytes())
            });
            if let Err(err) = answered {
                eprintln!("the transcriber failed: {err}");
            }
        }
    });
    Ok(port)
}

/// Reads one request with its body, which its sender finishes before it reads an answer.
fn read_request(connection: &mut impl Read) -> std::io::Result<()> {
    let mut connection = BufReader::new(connection);
    let mut length = 0;
    loop {
        let mut header = String::new();
        connection.read_line(&mut header)?;
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().map_err(std::io::Error::other)?;
        }
        if header.trim().is_empty() {
            break;
        }
    }
    std::io::copy(&mut connection.take(length), &mut std::io::sink())?;
    Ok(())
}
