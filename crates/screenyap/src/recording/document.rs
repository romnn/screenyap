//! Writes a folder's `recording.arec` from its video and what else is known about the take.
//!
//! The video file is the authority on the take's size and length, whether the daemon saw the
//! take through or the folder is recovered afterwards, so both go through [`publish`].

use std::fs::{File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

use super::{FOLDER_NAME, FRAMES_DIR, speech_frames};

use crate::arec::{self, Evidence, Recording, VideoInfo};
use crate::platform::FRAMES_PER_SECOND;
use crate::transcribe::{Transcriber, TranscriptOutcome};

/// The sole right to finish a recording folder, held by the daemon from a take's start until its
/// document is written, or by `recover`.
///
/// It is a lock on the folder's video, which the system lets go of when the process ends, so a
/// folder whose daemon crashed can be recovered.
#[derive(Debug)]
pub(super) struct Claim {
    #[expect(
        dead_code,
        reason = "held only so that the lock on the video lasts as long as the claim"
    )]
    video: File,
}

impl Claim {
    /// Takes the claim on `folder`, whose video exists.
    ///
    /// # Errors
    ///
    /// Returns an error when another process holds it or the video cannot be opened.
    pub(super) fn take(folder: &Path) -> eyre::Result<Self> {
        let path = folder.join(arec::VIDEO_FILE);
        // Opened for writing, without changing it, since an NFS mount locks only such a file.
        let video = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .wrap_err_with(|| format!("failed to open {}", path.display()))?;
        match video.try_lock() {
            Ok(()) => Ok(Self { video }),
            Err(TryLockError::WouldBlock) => eyre::bail!(
                "screenyap is still finishing {}; wait until it says the recording is ready",
                folder.display()
            ),
            Err(TryLockError::Error(err)) => {
                Err(err).wrap_err_with(|| format!("failed to lock {}", folder.display()))
            }
        }
    }
}

/// Transcribes the folder's video and writes its `recording.arec`, never replacing one.
///
/// # Errors
///
/// Returns an error when the video cannot be read, or the document cannot be written or already
/// exists.
pub(super) async fn publish(
    folder: &Path,
    _claim: &Claim,
    created: jiff::Timestamp,
    evidence: impl Future<Output = Evidence>,
    transcriber: &Transcriber,
) -> eyre::Result<()> {
    let video_path = folder.join(arec::VIDEO_FILE);
    let video = tokio::task::spawn_blocking({
        let video_path = video_path.clone();
        move || probe(&video_path)
    })
    .await??;
    let (transcript, evidence) = tokio::join!(transcriber.transcribe(&video_path), evidence);
    let speech_frames = match &transcript {
        TranscriptOutcome::Transcribed(transcript) => {
            let moments = match &evidence {
                Evidence::Captured { moments, .. } => moments.as_slice(),
                Evidence::VideoOnly => &[],
            };
            let wanted = speech_frames::uncovered(&transcript.segments, moments);
            let frames_dir = folder.join(FRAMES_DIR);
            if wanted.is_empty() {
                Vec::new()
            } else {
                tokio::task::spawn_blocking(move || {
                    if let Err(err) = std::fs::create_dir_all(&frames_dir) {
                        tracing::warn!(?err, "failed to create the frames folder");
                    }
                    speech_frames::save(&video_path, &frames_dir, &wanted)
                })
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(?err, "the frames of the speech failed");
                    Vec::new()
                })
            }
        }
        TranscriptOutcome::Failed { .. } => Vec::new(),
    };
    let document = Recording {
        created,
        duration: video.duration,
        video: VideoInfo {
            width: video.width,
            height: video.height,
            frames_per_second: FRAMES_PER_SECOND,
        },
        transcript,
        evidence,
        speech_frames,
    }
    .render();
    write_new(folder, &document)
}

/// Finishes the folder of a take that stopped without a `recording.arec`, from its video alone.
///
/// # Errors
///
/// Returns an error when the daemon is still finishing the folder, the folder already has a
/// document, which this never replaces, or its video cannot be read.
pub async fn recover(folder: &Path, transcriber: &Transcriber) -> eyre::Result<()> {
    let claim = Claim::take(folder)?;
    let document = folder.join(arec::DOCUMENT_FILE);
    // Checked first so that a finished folder is not transcribed again for nothing.
    if document.exists() {
        eyre::bail!(
            "{} already exists; move it away to recover the folder again",
            document.display()
        );
    }
    let created = started(folder)?;
    publish(
        folder,
        &claim,
        created,
        std::future::ready(Evidence::VideoOnly),
        transcriber,
    )
    .await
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

/// Writes `contents` as the `recording.arec` of `folder`, whole or not at all, and fails rather
/// than replace one.
///
/// The document is written to a new file of this attempt's own beside it, synced, and only then
/// moved into place by a rename that refuses an existing name, or a link where the filesystem
/// refuses that rename, so a crash or a full disk leaves no document for `recover` to refuse.
fn write_new(folder: &Path, contents: &str) -> eyre::Result<()> {
    let path = folder.join(arec::DOCUMENT_FILE);
    let failed = || format!("failed to write {}", path.display());
    // Readable as any file the user writes, as the umask allows, not only by the user.
    let mut partial = tempfile::Builder::new()
        .prefix(".recording.arec.")
        .suffix(".partial")
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(folder)
        .wrap_err_with(failed)?;
    partial
        .write_all(contents.as_bytes())
        .and_then(|()| partial.as_file().sync_all())
        .wrap_err_with(failed)?;
    // Some drivers refuse the exclusive rename with an error `tempfile` passes on rather than
    // falling back, so a link, which refuses an existing name too, gets its turn as well.
    let published = match partial.persist_noclobber(&path) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => Err(err.error),
        Err(err) => std::fs::hard_link(err.file.path(), &path),
    };
    match published {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            eyre::bail!("{} already exists; it was left as it is", path.display())
        }
        Err(err) => Err(err).wrap_err_with(failed),
    }
}

/// Where the last whole packet of any track ends.
fn last_packet_end(format: &mut dyn FormatReader) -> Duration {
    let time_bases: Vec<_> = format
        .tracks()
        .iter()
        .map(|track| (track.id, track.time_base))
        .collect();
    let mut end = Duration::ZERO;
    // A packet cut off by the end of the file ends the scan with what came before it.
    while let Ok(Some(packet)) = format.next_packet() {
        let packet_end = time_bases
            .iter()
            .find(|(id, _)| *id == packet.track_id)
            .and_then(|(_, base)| base.as_ref())
            .zip(packet.pts.checked_add(packet.dur))
            .and_then(|(base, ts)| base.calc_time(ts));
        if let Some(packet_end) = packet_end {
            end = end.max(Duration::from_secs_f64(packet_end.as_secs_f64().max(0.0)));
        }
    }
    end
}

/// Whether an MP4 file, or a movie in the format it is based on, has fragments after its header.
///
/// The header then states no length for all of them: on Linux, whose files stay in fragments, none
/// that symphonia reads, and in a file cut off on macOS that of what came before them.
fn has_fragments(video: &mut (impl Read + Seek)) -> bool {
    let mut start = 0;
    while let Some((name, next)) = part(video, start) {
        if name == *b"moof" {
            return true;
        }
        start = next;
    }
    false
}

/// The name of the part of the file at `start`, and where the next one starts; `None` for the last
/// part, and for what a cut or damaged file ends with.
fn part(video: &mut (impl Read + Seek), start: u64) -> Option<([u8; 4], u64)> {
    let (mut length, mut name) = ([0; 4], [0; 4]);
    video.seek(SeekFrom::Start(start)).ok()?;
    video.read_exact(&mut length).ok()?;
    video.read_exact(&mut name).ok()?;
    let length = match u32::from_be_bytes(length) {
        // The length needs more room, and follows the name.
        1 => {
            let mut length = [0; 8];
            video.read_exact(&mut length).ok()?;
            u64::from_be_bytes(length)
        }
        length => length.into(),
    };
    // A length counts the bytes read here; the last part may give none.
    (length >= 8).then_some((name, start.checked_add(length)?))
}

/// What the video file says about the take.
struct VideoFile {
    width: u32,
    height: u32,
    duration: Duration,
}

/// Reads the video's size and length.
///
/// The length is the one the file's header states or, when it states none or fragments follow it,
/// where the packets that can be read end.
fn probe(video: &Path) -> eyre::Result<VideoFile> {
    let failed = || format!("failed to read {}", video.display());
    let mut file = File::open(video).wrap_err_with(failed)?;
    let in_fragments = has_fragments(&mut file);
    file.rewind().wrap_err_with(failed)?;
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
    let (width, height) = format
        .tracks()
        .iter()
        .find_map(|track| match &track.codec_params {
            Some(CodecParameters::Video(parameters)) => {
                Some((parameters.width?, parameters.height?))
            }
            _ => None,
        })
        .ok_or_eyre("the recording has no video track with a size")?;
    let stated = format
        .media_info()
        .time_base
        // An unknown length is all ones, or zero.
        .zip(
            format
                .media_info()
                .duration
                .filter(|duration| ![0, u64::MAX].contains(&duration.get())),
        )
        .and_then(|(base, duration)| base.calc_duration(duration))
        .map(|time| Duration::from_secs_f64(time.as_secs_f64()));
    let duration = match stated {
        Some(stated) if !in_fragments => stated,
        _ => last_packet_end(format.as_mut()),
    };
    Ok(VideoFile {
        width: width.into(),
        height: height.into(),
        duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::audio::Speech;

    /// A video cut off inside its last fragment, as a crash leaves one, is as long as the
    /// packets that can be read reach.
    #[test]
    fn a_video_cut_off_mid_fragment_lasts_as_far_as_it_can_be_read() -> eyre::Result<()> {
        let fixture = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/recording/fixtures/three-seconds.mp4"),
        )?;
        // Byte 20,000 is inside the third and last fragment, which starts at 2 s, and inside its
        // packet shown at 2.583 s, where the whole packets before it end.
        let cut = tempfile::Builder::new().suffix(".mp4").tempfile()?;
        std::fs::write(
            cut.path(),
            fixture.get(..20_000).ok_or_eyre("the fixture is short")?,
        )?;
        let length = probe(cut.path())?.duration;
        // At least the whole fragments, and nothing of the cut-off packet or beyond.
        assert!(
            length >= Duration::from_secs(2) && length <= Duration::from_secs_f64(31.0 / 12.0),
            "the cut-off video is {length:?} long"
        );
        Ok(())
    }

    /// The header of this movie, whose `AVAssetWriter` was killed, states 1.097 s, and its packets
    /// reach 5.014 s.
    #[test]
    fn a_movie_cut_off_on_macos_lasts_to_its_last_fragment() -> eyre::Result<()> {
        let video = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/recording/fixtures/killed-on-macos.mp4");
        let length = probe(&video)?.duration;
        assert!(
            length.abs_diff(Duration::from_millis(5014)) < Duration::from_millis(20),
            "the cut-off movie is {length:?} long"
        );
        let speech: usize = crate::transcribe::audio::decode(&video)?
            .iter()
            .map(|speech| speech.samples.len())
            .sum();
        assert!(Speech::duration_of(speech) >= Duration::from_secs(5));
        Ok(())
    }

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

    /// While the daemon holds a folder, `recover` cannot take it.
    #[test]
    fn a_claimed_folder_cannot_be_claimed_again() -> eyre::Result<()> {
        let folder = std::env::temp_dir().join(format!("screenyap-claim-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join(arec::VIDEO_FILE), "")?;
        {
            let _held = Claim::take(&folder)?;
            assert!(Claim::take(&folder).is_err());
        }
        Claim::take(&folder)?;
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }

    /// A `recording.arec` that is a link, even one pointing nowhere, is left as it is.
    #[test]
    fn a_dangling_link_is_not_replaced() -> eyre::Result<()> {
        let folder =
            std::env::temp_dir().join(format!("screenyap-write-link-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let path = folder.join(arec::DOCUMENT_FILE);
        std::os::unix::fs::symlink(folder.join("nowhere"), &path)?;
        assert!(write_new(&folder, "document").is_err());
        assert!(std::fs::symlink_metadata(&path)?.file_type().is_symlink());
        assert!(!folder.join("nowhere").exists());
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }

    /// The document is written once, and a second write leaves the first one as it was.
    #[test]
    fn a_document_is_never_replaced() -> eyre::Result<()> {
        let folder =
            std::env::temp_dir().join(format!("screenyap-write-new-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        write_new(&folder, "first")?;
        assert!(write_new(&folder, "second").is_err());
        let path = folder.join(arec::DOCUMENT_FILE);
        assert_eq!(std::fs::read_to_string(&path)?, "first");
        // Nothing but the document is left behind.
        assert_eq!(std::fs::read_dir(&folder)?.count(), 1);
        // It may be read by whom the umask allows, like any file the user writes.
        let plain = folder.join("plain");
        std::fs::write(&plain, "")?;
        let mode = |path: &Path| std::fs::metadata(path).map(|data| data.permissions().mode());
        assert_eq!(mode(&path)?, mode(&plain)?);
        std::fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
