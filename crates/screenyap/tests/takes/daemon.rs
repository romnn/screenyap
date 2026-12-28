//! The screenyap under test, with a folder, a configuration and a transcriber of its own.

use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use indoc::formatdoc;

/// What the transcriber answers, whatever it hears.
pub const SPOKEN: &str = "this button is too small";

/// Long enough for a loaded machine, since nothing here should ever take it.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// What a program writes, line by line, which goes to the test's own output too.
pub struct Log {
    lines: Receiver<String>,
    read: Vec<String>,
}

impl Log {
    /// Follows `stream`, which the program was started with.
    pub fn follow(stream: Option<impl Read + Send + 'static>) -> eyre::Result<Self> {
        let stream = BufReader::new(stream.ok_or_eyre("the program's output is not piped")?);
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in stream.lines().map_while(Result::ok) {
                eprintln!("{line}");
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            lines,
            read: Vec::new(),
        })
    }

    /// Waits for a line with `what`, after the one that the last wait ended with.
    pub fn wait_for(&mut self, what: &str) -> eyre::Result<String> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .wrap_err_with(|| format!("nobody ever wrote {what:?}"))?;
            self.read.push(line.clone());
            if line.contains(what) {
                return Ok(line);
            }
        }
    }

    /// How many of the lines so far have `what`.
    pub fn count(&mut self, what: &str) -> usize {
        self.read.extend(self.lines.try_iter());
        self.read.iter().filter(|line| line.contains(what)).count()
    }
}

/// A running daemon, which is killed when this is dropped.
pub struct Daemon {
    process: Child,
    pub log: Log,
    folders: Log,
    home: tempfile::TempDir,
}

impl Daemon {
    pub fn start() -> eyre::Result<Self> {
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.toml"),
            formatdoc! {r#"
                output_dir = "{recordings}"
                sounds = false

                [transcription]
                endpoint = "http://127.0.0.1:{port}/v1"
            "#, recordings = home.path().join("recordings").display(), port = transcriber()?},
        )?;
        let mut process = screenyap(home.path())
            .env("RUST_LOG", "screenyap=debug")
            .env("NO_COLOR", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut daemon = Self {
            log: Log::follow(process.stderr.take())?,
            folders: Log::follow(process.stdout.take())?,
            process,
            home,
        };
        daemon.log.wait_for("screenyap is ready")?;
        Ok(daemon)
    }

    /// Kills screenyap in the middle of a take, and returns the take's folder once `screenyap
    /// recover` has finished it.
    pub fn killed_and_recovered(&mut self) -> eyre::Result<PathBuf> {
        self.process.kill()?;
        self.process.wait()?;
        let recordings = self.home.path().join("recordings");
        assert!(
            !recordings.exists(),
            "the user's folder shows a take that is not finished"
        );
        let mut lines = self.log.read.iter();
        let (_, folder) = lines
            .find(|line| line.contains("recording started"))
            .and_then(|line| line.split_once("folder="))
            .ok_or_eyre("the log does not say where the take is")?;
        let (folder, _) = folder
            .split_once(" kind=")
            .ok_or_eyre("the folder does not end")?;
        let recovered = screenyap(self.home.path())
            .arg("recover")
            .arg(folder)
            .stderr(Stdio::inherit())
            .output()?;
        assert!(
            recovered.status.success(),
            "screenyap recover failed: {}",
            recovered.status
        );
        let moved = PathBuf::from(String::from_utf8(recovered.stdout)?.trim_end());
        assert_eq!(moved.parent(), Some(recordings.as_path()));
        Ok(moved)
    }

    /// The folder of the take that was just stopped, once it is finished.
    pub fn delivered(&mut self) -> eyre::Result<PathBuf> {
        let recordings = self.home.path().join("recordings").display().to_string();
        let folder = self.folders.wait_for(&recordings)?;
        Ok(folder.into())
    }
}

/// screenyap with the configuration in `home`, where it also keeps its own files, such as the takes
/// it makes and which monitor was shared.
fn screenyap(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_screenyap"));
    command
        .arg("--config")
        .arg(home.join("config.toml"))
        .env("HOME", home)
        .env("XDG_STATE_HOME", home)
        .env("XDG_DATA_HOME", home);
    command
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Err(err) = self.process.kill().and_then(|()| self.process.wait()) {
            eprintln!("failed to end screenyap: {err}");
        }
    }
}

/// Starts a transcription endpoint that answers every request with [`SPOKEN`], and returns its port.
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
    // When this fails, the document lacks the sentence.
    std::thread::spawn(move || -> std::io::Result<()> {
        loop {
            let (mut connection, _) = listener.accept()?;
            read_request(&mut connection)?;
            connection.write_all(answer.as_bytes())?;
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
