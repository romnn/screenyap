//! Where a take's folder is: at screenyap's own workplace while it is made, and in the user's
//! folder once it is finished.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use crate::arec;
use crate::platform;

use super::room;
use super::stills::FRAMES_DIR;

/// The sole right to finish a recording folder, held until the folder is finished and moved: by
/// the daemon, from a take's start or from when it finds the take left behind, or by `recover`.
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

/// Where takes are made.
///
/// The user's folder may be synced to other devices, which would pass on every second of a video
/// that is still being written.
/// It is no cache, which a system may empty, since a take left behind there is the user's work.
fn workplace() -> eyre::Result<PathBuf> {
    // macOS has no directory for state.
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map(|dir| dir.join("screenyap").join("takes"))
        .ok_or_eyre("no home directory to record in")
}

/// Whether `folder`, a resolved path, is at the workplace.
pub(super) fn is_at_workplace(folder: &Path) -> bool {
    let workplace = workplace().and_then(|workplace| Ok(workplace.canonicalize()?));
    workplace.is_ok_and(|workplace| folder.parent() == Some(&workplace))
}

/// A take at the workplace that nobody was working on: its daemon died, or it could not be
/// finished or moved.
///
/// It holds the claim, so nobody else finishes the take meanwhile.
#[derive(Debug)]
pub struct LeftBehind {
    pub(super) folder: PathBuf,
    pub(super) claim: Claim,
}

impl LeftBehind {
    /// Where the take is.
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

/// The takes that were left behind.
///
/// This is asked before the first take starts, since a take that is starting has a video before it
/// has a claim, and would be taken for one of them.
pub fn left_behind() -> Vec<LeftBehind> {
    let entries = workplace().and_then(|workplace| Ok(std::fs::read_dir(workplace)?));
    entries
        .inspect_err(|err| tracing::debug!(?err, "no takes were left behind"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let folder = entry.ok()?.path();
            let claim = Claim::take(&folder).ok()?;
            Some(LeftBehind { folder, claim })
        })
        .collect()
}

/// Creates a new folder for a take at the workplace, named `name` or with a numbered suffix when
/// one exists, and the frames folder inside it.
pub(super) fn create(name: &str) -> eyre::Result<PathBuf> {
    let workplace = workplace()?;
    std::fs::create_dir_all(&workplace)
        .wrap_err_with(|| format!("failed to create {}", workplace.display()))?;
    eyre::ensure!(
        room::for_video(&workplace),
        "the disk is nearly full; make room in {}",
        workplace.display()
    );
    let folder = free_path(&workplace, name)
        .wrap_err_with(|| format!("failed to find a name in {}", workplace.display()))?;
    let frames = folder.join(FRAMES_DIR);
    for dir in [&folder, &frames] {
        std::fs::create_dir(dir).wrap_err_with(|| format!("failed to create {}", dir.display()))?;
    }
    Ok(folder)
}

/// Removes a folder that a failed start left empty.
pub(super) fn remove_empty(folder: &Path) {
    for dir in [folder.join(FRAMES_DIR), folder.to_owned()] {
        if let Err(err) = std::fs::remove_dir(&dir) {
            tracing::debug!(?err, dir = %dir.display(), "failed to remove an empty folder");
        }
    }
}

/// Moves a finished take from the workplace to `output_dir`, where it appears in one step, and
/// returns where it is now.
///
/// # Errors
///
/// Returns an error when the take cannot be moved; it is then still whole where it was.
pub(super) async fn deliver(
    folder: &Path,
    _claim: &Claim,
    output_dir: &Path,
) -> eyre::Result<PathBuf> {
    let (from, to) = (folder.to_owned(), output_dir.to_owned());
    tokio::task::spawn_blocking(move || move_into(&from, &to))
        .await?
        .wrap_err_with(|| {
            format!(
                "the finished recording could not be moved to {}",
                output_dir.display()
            )
        })
}

fn move_into(folder: &Path, output_dir: &Path) -> eyre::Result<PathBuf> {
    let name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_eyre("the folder has no name")?;
    // The user gets the path that this returns, which has to lead to the folder from anywhere.
    let output_dir = std::path::absolute(output_dir)?;
    std::fs::create_dir_all(&output_dir)?;
    match rename(folder, &output_dir, name) {
        Err(err) if err.kind() == ErrorKind::CrossesDevices => {
            Ok(move_to_other_disk(folder, &output_dir, name)?)
        }
        renamed => Ok(renamed?),
    }
}

/// Renames `folder`, which is on the same disk as `dir`, to the first free name for `name` there.
///
/// A name that is taken after it was found free costs nobody anything: the rename replaces an
/// empty folder at most, and fails otherwise.
fn rename(folder: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let renamed = free_path(dir, name)?;
    std::fs::rename(folder, &renamed)?;
    Ok(renamed)
}

/// Moves `folder` into `dir` on another disk, through a copy under a hidden name.
///
/// The original goes last, once the copy is sure to survive a crash of the system.
/// That is asked of the whole disk, not of the folders known to be new, so it holds whatever else
/// on the way to the copy the disk did not have yet, such as a new `dir`.
///
/// A crash before the original is gone can leave the take in both places, and the next attempt
/// then delivers it a second time.
fn move_to_other_disk(folder: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    // Readable as any folder the user makes, as the umask allows, not only by the user.
    let copy = tempfile::Builder::new()
        .prefix(".screenyap-")
        .permissions(std::fs::Permissions::from_mode(0o777))
        .tempdir_in(dir)?;
    copy_into(folder, copy.path())?;
    // The disk has the whole copy before the copy has its name.
    platform::sync_disk(copy.path())?;
    // From here on, the cleanup of the hidden name finds nothing there.
    let delivered = rename(copy.path(), dir, name)?;
    platform::sync_disk(&delivered)?;
    if let Err(err) = std::fs::remove_dir_all(folder) {
        tracing::warn!(?err, folder = %folder.display(), "failed to remove the original");
    }
    Ok(delivered)
}

/// Copies what is in the folder `from` into the folder `to`, and fails when the disk could not
/// write one of the files.
fn copy_into(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let copy = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir(&copy)?;
            copy_into(&entry.path(), &copy)?;
        } else {
            std::fs::copy(entry.path(), &copy)?;
            // A write that fails later, as on a network disk that is full, is reported here.
            // The wait for the whole disk reports none before Linux 5.8.
            File::open(&copy)?.sync_all()?;
        }
    }
    Ok(())
}

/// The first path in the folder `dir` that nothing has, be it a folder, a file or a link that
/// leads nowhere: `name` itself, or else with a numbered suffix.
///
/// # Errors
///
/// Returns an error when `dir` cannot be looked into, such as when it is no folder.
fn free_path(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let mut path = dir.join(name);
    let mut attempt = 1_u32;
    // This ends, since every round finds one more of the names in `dir`.
    loop {
        match path.symlink_metadata() {
            Ok(_) => {
                attempt += 1;
                path = dir.join(format!("{name}-{attempt}"));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(path),
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "2026-12-07_18-24-33";

    /// A finished take in `dir` whose files hold `text`.
    fn take(dir: &Path, text: &str) -> eyre::Result<PathBuf> {
        let folder = dir.join("takes").join(NAME);
        std::fs::create_dir_all(folder.join(FRAMES_DIR))?;
        std::fs::write(folder.join("recording.mp4"), text)?;
        std::fs::write(folder.join(FRAMES_DIR).join("1.jpg"), text)?;
        Ok(folder)
    }

    /// Whether `folder` holds the whole [`take`] with `text`.
    fn holds(folder: &Path, text: &str) -> eyre::Result<bool> {
        Ok(
            std::fs::read_to_string(folder.join("recording.mp4"))? == text
                && std::fs::read_to_string(folder.join(FRAMES_DIR).join("1.jpg"))? == text,
        )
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

    /// A take never replaces what has its name, be it another take, such as from a second computer
    /// that shares the folder, a file or a link that leads nowhere.
    #[test]
    fn a_delivered_take_never_replaces_anything() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        let output_dir = dir.path().join("synced").join("recordings");
        let first = move_into(&take(dir.path(), "first")?, &output_dir)?;
        let file = output_dir.join(format!("{NAME}-2"));
        let link = output_dir.join(format!("{NAME}-3"));
        std::fs::write(&file, "a file")?;
        std::os::unix::fs::symlink("nowhere", &link)?;

        let second = move_into(&take(dir.path(), "second")?, &output_dir)?;
        assert_eq!(first, output_dir.join(NAME));
        assert_eq!(second, output_dir.join(format!("{NAME}-4")));
        assert!(holds(&first, "first")? && holds(&second, "second")?);
        assert_eq!(std::fs::read_to_string(&file)?, "a file");
        assert!(link.symlink_metadata()?.is_symlink());
        Ok(())
    }

    /// A take that cannot be moved stays whole, and looking for a free name where there is no
    /// folder ends with an error rather than never.
    #[test]
    fn a_take_stays_when_the_recordings_folder_is_none() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = take(dir.path(), "take")?;
        let output_dir = dir.path().join("recordings");
        std::fs::write(&output_dir, "a file")?;
        assert!(move_into(&folder, &output_dir).is_err());
        assert!(free_path(&output_dir, NAME).is_err());
        assert!(holds(&folder, "take")?);
        Ok(())
    }

    #[test]
    fn a_take_moves_to_another_disk_as_a_whole() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = take(dir.path(), "take")?;
        let output_dir = dir.path().join("recordings");
        std::fs::create_dir(&output_dir)?;
        let delivered = move_to_other_disk(&folder, &output_dir, NAME)?;
        assert_eq!(delivered, output_dir.join(NAME));
        assert!(holds(&delivered, "take")?);
        assert!(!folder.exists(), "the original is still there");
        // Others may read it wherever they may read a folder the user made.
        let mode = |path: &Path| Ok::<_, eyre::Report>(path.metadata()?.permissions().mode());
        assert_eq!(mode(&delivered)?, mode(&output_dir)?);
        Ok(())
    }

    /// A copy that fails, as on a full disk, leaves the take where it was and nothing else.
    #[test]
    fn a_take_that_cannot_be_copied_stays_whole() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = take(dir.path(), "take")?;
        std::os::unix::fs::symlink("nowhere", folder.join("unreadable"))?;
        let output_dir = dir.path().join("recordings");
        std::fs::create_dir(&output_dir)?;
        assert!(move_to_other_disk(&folder, &output_dir, NAME).is_err());
        assert!(holds(&folder, "take")?);
        assert_eq!(std::fs::read_dir(&output_dir)?.count(), 0);
        Ok(())
    }
}
