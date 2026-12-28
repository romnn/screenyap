//! Where a take's folder is: at screenyap's own workplace while it is made, and in the user's
//! folder once it is finished.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use crate::arec;

use super::room;
use super::stills::FRAMES_DIR;

/// The sole right to finish a recording folder, held by the daemon from a take's start until its
/// folder is finished and moved, or by `recover`.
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

/// The takes at the workplace that nobody is working on: those whose daemon died, that could not be
/// finished, or that could not be moved.
pub fn left_behind() -> Vec<PathBuf> {
    let entries = workplace().and_then(|workplace| Ok(std::fs::read_dir(workplace)?));
    entries
        .inspect_err(|err| tracing::debug!(?err, "no takes were left behind"))
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|folder| Claim::take(folder).is_ok())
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
    let folder = with_free_name(&workplace, name, |folder| std::fs::create_dir(folder))
        .wrap_err_with(|| format!("failed to create a folder in {}", workplace.display()))?;
    let frames = folder.join(FRAMES_DIR);
    std::fs::create_dir(&frames)
        .wrap_err_with(|| format!("failed to create {}", frames.display()))?;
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
    let output_dir = std::path::absolute(output_dir)?;
    create_synced(&output_dir)?;
    match rename(folder, &output_dir, name) {
        Err(err) if err.kind() == ErrorKind::CrossesDevices => {
            Ok(move_to_other_disk(folder, &output_dir, name)?)
        }
        renamed => Ok(renamed?),
    }
}

/// Creates the folder `dir` and every missing one above it, and waits until the disk has them.
fn create_synced(dir: &Path) -> std::io::Result<()> {
    let Some(parent) = dir.parent().filter(|_| !dir.is_dir()) else {
        return Ok(());
    };
    create_synced(parent)?;
    std::fs::create_dir(dir)?;
    sync(parent)
}

/// Moves `folder` into `dir` on the same disk.
fn rename(folder: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    // A rename replaces an empty folder at most, so it never costs another take anything.
    with_free_name(dir, name, |target| std::fs::rename(folder, target))
}

/// Moves `folder` into `dir` on another disk, through a copy under a hidden name.
///
/// The original goes last, once the copy is sure to survive a crash of the system.
fn move_to_other_disk(folder: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    // Readable as any folder the user makes, as the umask allows, not only by the user.
    let copy = tempfile::Builder::new()
        .prefix(".screenyap-")
        .permissions(std::fs::Permissions::from_mode(0o777))
        .tempdir_in(dir)?;
    copy_synced(folder, copy.path())?;
    // From here on, the cleanup of the hidden name finds nothing there.
    let delivered = rename(copy.path(), dir, name)?;
    sync(dir)?;
    if let Err(err) = std::fs::remove_dir_all(folder) {
        tracing::warn!(?err, folder = %folder.display(), "failed to remove the original");
    }
    Ok(delivered)
}

/// Copies what is in the folder `from` into the folder `to`, and waits until the disk has it.
fn copy_synced(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let copy = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir(&copy)?;
            copy_synced(&entry.path(), &copy)?;
        } else {
            std::fs::copy(entry.path(), &copy)?;
            sync(&copy)?;
        }
    }
    sync(to)
}

/// Waits until the disk has a file, or what a folder lists.
fn sync(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// Does `make`, which creates a folder, with the first free path for `name` in the folder `dir`:
/// the name itself, or else with a numbered suffix.
fn with_free_name(
    dir: &Path,
    name: &str,
    make: impl Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    let mut path = dir.join(name);
    let mut attempt = 1_u32;
    loop {
        match make(&path) {
            Ok(()) => return Ok(path),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::AlreadyExists
                        | ErrorKind::DirectoryNotEmpty
                        | ErrorKind::NotADirectory
                ) =>
            {
                attempt += 1;
                path = dir.join(format!("{name}-{attempt}"));
            }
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

    /// Takes with the same name, such as from two computers that share the folder, all stay, also
    /// one that is a link to where it was put away.
    #[test]
    fn a_delivered_take_never_replaces_another() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        let output_dir = dir.path().join("synced").join("recordings");
        let first = move_into(&take(dir.path(), "first")?, &output_dir)?;
        let second = move_into(&take(dir.path(), "second")?, &output_dir)?;
        assert_eq!(first, output_dir.join(NAME));
        assert_eq!(second, output_dir.join(format!("{NAME}-2")));
        assert!(holds(&first, "first")? && holds(&second, "second")?);

        std::os::unix::fs::symlink(&first, output_dir.join(format!("{NAME}-3")))?;
        let third = move_into(&take(dir.path(), "third")?, &output_dir)?;
        assert_eq!(third, output_dir.join(format!("{NAME}-4")));
        assert!(holds(&first, "first")? && holds(&third, "third")?);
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
