//! Finishes the folder of a take that did not finish, from its video alone.

use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

use crate::arec::{self, Recording, Source, VideoInfo};
use crate::platform::FRAMES_PER_SECOND;
use crate::transcribe::Transcriber;

/// What the video file says about itself.
#[derive(Debug, PartialEq)]
struct VideoFile {
    width: u32,
    height: u32,
    /// The length of the longest track.
    duration: Duration,
}

/// Transcribes the video in `folder` and writes its `recording.arec`, for a take that stopped
/// without one; returns the folder.
///
/// The document is Partial: the drawings and what was recorded lived only in the daemon.
///
/// # Errors
///
/// Returns an error when the folder already has a document, which this never replaces, or when
/// its video cannot be read.
pub async fn recover(folder: &Path, transcriber: &Transcriber) -> eyre::Result<PathBuf> {
    let document_path = folder.join(arec::DOCUMENT_FILE);
    if document_path.exists() {
        eyre::bail!(
            "{} already exists; move it away to recover the folder again",
            document_path.display()
        );
    }
    let video_path = folder.join(arec::VIDEO_FILE);
    let video = tokio::task::spawn_blocking({
        let video_path = video_path.clone();
        move || probe(&video_path)
    })
    .await??;
    let created = created(folder, &video_path)?;
    let transcript = transcriber.transcribe(&video_path).await;
    let document = Recording {
        created,
        duration: video.duration,
        video: VideoInfo {
            width: video.width,
            height: video.height,
            frames_per_second: FRAMES_PER_SECOND,
        },
        source: Source::Unknown,
        transcript,
        moments: Vec::new(),
        // Whether the pill shows is not known, and the note about it is harmless where it does
        // not.
        shows_pill: true,
    }
    .render();
    std::fs::write(&document_path, document)
        .wrap_err_with(|| format!("failed to write {}", document_path.display()))?;
    Ok(folder.to_owned())
}

/// When the take started: the folder was created then, and the video right after it.
fn created(folder: &Path, video: &Path) -> eyre::Result<jiff::Timestamp> {
    let born = std::fs::metadata(folder)
        .and_then(|metadata| metadata.created())
        .or_else(|_| std::fs::metadata(video).and_then(|metadata| metadata.modified()))
        .wrap_err_with(|| format!("failed to read when {} was made", folder.display()))?;
    jiff::Timestamp::try_from(born).wrap_err("the folder's time is out of range")
}

/// Reads the video's size and length from its container.
fn probe(video: &Path) -> eyre::Result<VideoFile> {
    let file = std::fs::File::open(video)
        .wrap_err_with(|| format!("failed to open {}", video.display()))?;
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    hint.with_extension("mp4");
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .wrap_err_with(|| format!("{} is not a playable video", video.display()))?;
    let (width, height) = format
        .tracks()
        .iter()
        .find_map(|track| match &track.codec_params {
            Some(CodecParameters::Video(video)) => Some((video.width?, video.height?)),
            _ => None,
        })
        .ok_or_eyre("the recording has no video track with a size")?;
    let duration = format
        .tracks()
        .iter()
        .filter_map(|track| {
            let time = track.time_base?.calc_duration(track.duration?)?;
            Some(Duration::from_secs_f64(time.as_secs_f64().max(0.0)))
        })
        .max()
        .ok_or_eyre("the recording's tracks have no length")?;
    Ok(VideoFile {
        width: width.into(),
        height: height.into(),
        duration,
    })
}
