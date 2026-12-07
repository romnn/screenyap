//! Writes a folder's `recording.arec` from its video and what else is known about the take.
//!
//! The video file is the authority on the take's size, frame rate and length, whether the daemon
//! saw the take through or the folder is recovered afterwards, so both go through [`publish`].

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

use super::FOLDER_NAME;
use crate::arec::{self, Evidence, Recording, VideoInfo};
use crate::transcribe::Transcriber;

/// Transcribes the folder's video and writes its `recording.arec`, never replacing one.
///
/// # Errors
///
/// Returns an error when the video cannot be read, or the document cannot be written or already
/// exists.
pub(super) async fn publish(
    folder: &Path,
    created: jiff::Timestamp,
    evidence: Evidence,
    transcriber: &Transcriber,
) -> eyre::Result<()> {
    let video_path = folder.join(arec::VIDEO_FILE);
    let video = tokio::task::spawn_blocking({
        let video_path = video_path.clone();
        move || probe(&video_path)
    })
    .await??;
    let transcript = transcriber.transcribe(&video_path).await;
    let document = Recording {
        created,
        duration: video.duration,
        video: video.info,
        transcript,
        evidence,
    }
    .render();
    write_new(&folder.join(arec::DOCUMENT_FILE), &document)
}

/// Finishes the folder of a take that stopped without a `recording.arec`, from its video alone.
///
/// # Errors
///
/// Returns an error when the folder already has a document, which this never replaces, or when
/// its video cannot be read.
pub async fn recover(folder: &Path, transcriber: &Transcriber) -> eyre::Result<()> {
    let document = folder.join(arec::DOCUMENT_FILE);
    // Checked first so that a finished folder is not transcribed again for nothing.
    if document.exists() {
        eyre::bail!(
            "{} already exists; move it away to recover the folder again",
            document.display()
        );
    }
    let created = started(folder)?;
    publish(folder, created, Evidence::VideoOnly, transcriber).await
}

/// When the take in `folder` started: the time its name gives, or else when the folder was made.
fn started(folder: &Path) -> eyre::Result<jiff::Timestamp> {
    // The name holds the local time to the second, with a suffix when two takes share it.
    let named = folder
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.get(..19))
        .and_then(|name| jiff::civil::DateTime::strptime(FOLDER_NAME, name).ok())
        .and_then(|local| local.to_zoned_datetime(jiff::tz::TimeZone::system()).ok());
    if let Some(local) = named {
        return Ok(local.timestamp());
    }
    let metadata = std::fs::metadata(folder)
        .wrap_err_with(|| format!("failed to read {}", folder.display()))?;
    let made = metadata
        .created()
        .or_else(|_| metadata.modified())
        .wrap_err_with(|| format!("failed to read when {} was made", folder.display()))?;
    jiff::Timestamp::try_from(made).wrap_err("the folder's time is out of range")
}

/// Writes `contents` to `path` all at once, and fails rather than replace an existing file.
fn write_new(path: &Path, contents: &str) -> eyre::Result<()> {
    let partial = path.with_extension(format!("partial-{}", std::process::id()));
    std::fs::write(&partial, contents)
        .wrap_err_with(|| format!("failed to write {}", partial.display()))?;
    // A hard link appears whole and only where nothing is, unlike a rename, which replaces.
    let linked = std::fs::hard_link(&partial, path);
    if let Err(err) = std::fs::remove_file(&partial) {
        tracing::warn!(?err, partial = %partial.display(), "failed to remove a partial document");
    }
    match linked {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            eyre::bail!("{} already exists; it was left as it is", path.display())
        }
        Err(err) => Err(err).wrap_err_with(|| format!("failed to write {}", path.display())),
    }
}

/// What the video file says about the take.
struct VideoFile {
    info: VideoInfo,
    /// Where the longest track ends.
    duration: Duration,
}

/// Reads the video's size from its container, and its length and frame rate from its packets.
///
/// The packets count, not the container's header, because a fragmented MP4 cut off before its
/// end states no length.
fn probe(video: &Path) -> eyre::Result<VideoFile> {
    let file = std::fs::File::open(video)
        .wrap_err_with(|| format!("failed to open {}", video.display()))?;
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    hint.with_extension("mp4");
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .wrap_err_with(|| format!("{} is not a playable video", video.display()))?;
    let (video_track, width, height) = format
        .tracks()
        .iter()
        .find_map(|track| match &track.codec_params {
            Some(CodecParameters::Video(parameters)) => {
                Some((track.id, parameters.width?, parameters.height?))
            }
            _ => None,
        })
        .ok_or_eyre("the recording has no video track with a size")?;
    let time_bases: HashMap<u32, _> = format
        .tracks()
        .iter()
        .filter_map(|track| Some((track.id, track.time_base?)))
        .collect();

    let mut ends = HashMap::new();
    let mut frames = 0_u64;
    while let Some(packet) = format
        .next_packet()
        .wrap_err_with(|| format!("failed to read {}", video.display()))?
    {
        let Some(end) = packet
            .pts
            .checked_add(packet.dur)
            .and_then(|end| time_bases.get(&packet.track_id)?.calc_time(end))
        else {
            continue;
        };
        if packet.track_id == video_track {
            frames += 1;
        }
        let end = Duration::from_secs_f64(end.as_secs_f64().max(0.0));
        let latest = ends.entry(packet.track_id).or_insert(Duration::ZERO);
        *latest = (*latest).max(end);
    }
    let duration = ends.values().copied().max().unwrap_or_default();
    let video_length = ends.get(&video_track).copied().unwrap_or_default();
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a frame count and a frame rate are far inside f64's and u32's exact range"
    )]
    let frames_per_second = if video_length.is_zero() {
        0
    } else {
        (frames as f64 / video_length.as_secs_f64()).round() as u32
    };
    Ok(VideoFile {
        info: VideoInfo {
            width: width.into(),
            height: height.into(),
            frames_per_second,
        },
        duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder's name gives its take's start, with or without the suffix of a second take.
    #[test]
    fn the_take_started_at_the_time_its_folder_is_named_after() -> eyre::Result<()> {
        let parent = std::env::temp_dir().join(format!("screenyap-started-{}", std::process::id()));
        for name in ["2026-12-07_18-24-33", "2026-12-07_18-24-33-2"] {
            let folder = parent.join(name);
            std::fs::create_dir_all(&folder)?;
            let local = started(&folder)?.to_zoned_datetime(jiff::tz::TimeZone::system());
            assert_eq!(
                local.datetime(),
                jiff::civil::datetime(2026, 12, 7, 18, 24, 33, 0)
            );
        }
        std::fs::remove_dir_all(&parent)?;
        Ok(())
    }

    /// The document is written once, and a second write leaves the first one as it was.
    #[test]
    fn a_document_is_never_replaced() -> eyre::Result<()> {
        let folder =
            std::env::temp_dir().join(format!("screenyap-write-new-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let path = folder.join(arec::DOCUMENT_FILE);
        write_new(&path, "first")?;
        assert!(write_new(&path, "second").is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "first");
        // Nothing but the document is left behind.
        assert_eq!(std::fs::read_dir(&folder)?.count(), 1);
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
