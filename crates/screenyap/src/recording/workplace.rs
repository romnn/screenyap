//! The folder where takes are made, and how a finished one gets from there to the user's folder.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, symlink};
use std::path::{Path, PathBuf};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};

use crate::arec;

use super::room;
use super::stills::FRAMES_DIR;

/// Where takes are made.
///
/// The user's folder may be synced to other devices, which would pass on every second of a video
/// that is still being written.
/// It is no cache, which a system may empty, since a take left behind there is the user's work.
fn location() -> eyre::Result<PathBuf> {
    // macOS has no directory for state.
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map(|dir| dir.join("screenyap").join("takes"))
        .ok_or_eyre("no home directory to record in")
}

/// Whether `folder`, a resolved path, is one of the takes at the workplace.
pub(super) fn has(folder: &Path) -> bool {
    let Ok(workplace) = location() else {
        return false;
    };
    let Ok(workplace) = workplace.canonicalize() else {
        return false;
    };
    folder.parent() == Some(&workplace)
}

/// The workplace, held by the only process that works on the takes there: the daemon for as long as
/// it runs, or `recover`.
///
/// The system lets go of the lock when the process ends, however it ends.
#[derive(Debug)]
pub struct Workplace {
    dir: PathBuf,
    /// The configuration file this process was started with.
    config: PathBuf,
    #[expect(
        dead_code,
        reason = "held only so that the lock lasts as long as the workplace"
    )]
    lock: File,
}

impl Workplace {
    /// Opens the workplace for this process alone, which was started with the file `config`.
    ///
    /// # Errors
    ///
    /// Returns an error when another process has it, or it cannot be created or locked.
    pub fn open(config: PathBuf) -> eyre::Result<Self> {
        Self::at(location()?, config)
    }

    fn at(dir: PathBuf, config: PathBuf) -> eyre::Result<Self> {
        // The user may have chosen a folder for the recordings that only they can read.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .wrap_err_with(|| format!("failed to create {}", dir.display()))?;
        let path = dir.join("lock");
        // Opened for writing, since an NFS mount locks only such a file.
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .wrap_err_with(|| format!("failed to open {}", path.display()))?;
        match lock.try_lock() {
            Ok(()) => Ok(Self { dir, config, lock }),
            Err(TryLockError::WouldBlock) => eyre::bail!(
                "another screenyap is running, and only one can work on the recordings in {}",
                dir.display()
            ),
            Err(TryLockError::Error(err)) => {
                Err(err).wrap_err_with(|| format!("failed to lock {}", path.display()))
            }
        }
    }

    /// The takes that were left behind: their daemon died, or they could not be finished or moved.
    ///
    /// This is asked before the first take starts, since it finds that one too.
    pub fn left_behind(&self) -> eyre::Result<Vec<PathBuf>> {
        let mut takes = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            // Asked first, since the link to a configuration may lead to a server that is away.
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let folder = entry.path();
            // Without a video, nothing was recorded yet, or the take is delivered already.
            // One that cannot be looked into counts, so that the user hears of it.
            if !matches!(folder.join(arec::VIDEO_FILE).try_exists(), Ok(false)) {
                takes.push(folder);
            }
        }
        takes.sort();
        Ok(takes)
    }

    /// Fails for a take that was made with another configuration, which may name another folder for
    /// recordings and another service to transcribe them.
    pub fn check_config(&self, folder: &Path) -> eyre::Result<()> {
        let config = std::fs::read_link(config_link(folder))
            .wrap_err("nothing says which configuration it was made with")?;
        eyre::ensure!(
            config == self.config,
            "it was made with the configuration {}, and waits until screenyap starts with that one",
            config.display()
        );
        Ok(())
    }

    /// Creates a new folder for a take, named `name` or with a numbered suffix when one exists, and
    /// the frames folder inside it.
    pub(super) fn create(&self, name: &str) -> eyre::Result<PathBuf> {
        eyre::ensure!(
            room::for_video(&self.dir, 0),
            "the disk is nearly full; make room in {}",
            self.dir.display()
        );
        let folder = free_path(&self.dir, name)
            .wrap_err_with(|| format!("failed to find a name in {}", self.dir.display()))?;
        let frames = folder.join(FRAMES_DIR);
        for dir in [&folder, &frames] {
            std::fs::create_dir(dir)
                .wrap_err_with(|| format!("failed to create {}", dir.display()))?;
        }
        symlink(&self.config, config_link(&folder))
            .wrap_err_with(|| format!("failed to link {}", self.config.display()))?;
        Ok(folder)
    }
}

/// The link beside a take's folder at the workplace to the configuration the take was made with.
fn config_link(folder: &Path) -> PathBuf {
    folder.with_extension("config")
}

/// Removes the link of a take that is gone from the workplace.
fn remove_config_link(folder: &Path) {
    if let Err(err) = std::fs::remove_file(config_link(folder)) {
        tracing::debug!(?err, folder = %folder.display(), "failed to remove a take's link");
    }
}

/// Removes a folder that a failed start left empty.
pub(super) fn remove_empty(folder: &Path) {
    for dir in [folder.join(FRAMES_DIR), folder.to_owned()] {
        if let Err(err) = std::fs::remove_dir(&dir) {
            tracing::debug!(?err, dir = %dir.display(), "failed to remove an empty folder");
        }
    }
    remove_config_link(folder);
}

/// Moves a finished take from the workplace to `output_dir`, where it appears in one step, and
/// returns where it is now.
///
/// # Errors
///
/// Returns an error when the take cannot be moved; it is then still whole where it was.
pub(super) async fn deliver(folder: &Path, output_dir: &Path) -> eyre::Result<PathBuf> {
    let (from, to) = (folder.to_owned(), output_dir.to_owned());
    let moved = tokio::task::spawn_blocking(move || move_into(&from, &to)).await?;
    if moved.is_ok() {
        remove_config_link(folder);
    }
    moved.wrap_err_with(|| {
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
    create_synced(&output_dir)?;
    let moved = match rename(folder, &output_dir, name) {
        Err(err) if err.kind() == ErrorKind::CrossesDevices => {
            move_to_other_disk(folder, &output_dir, name)
        }
        renamed => renamed,
    };
    Ok(moved?)
}

/// Creates the folder `dir` and every missing one above it, and waits until the disk has each.
fn create_synced(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let Some(above) = dir.parent() else {
        return Ok(());
    };
    create_synced(above)?;
    let above = File::open(above)?;
    std::fs::create_dir(dir)?;
    above.sync_all()
}

/// Renames `folder`, which is on the same disk as `dir`, to the first free name for `name` there.
///
/// If something else takes that name first, the rename fails, or replaces an empty folder.
fn rename(folder: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let renamed = free_path(dir, name)?;
    std::fs::rename(folder, &renamed)?;
    Ok(renamed)
}

/// Moves `folder` into `dir` on another disk, through a copy under a hidden name.
///
/// The original goes last, once that disk has the copy under its final name.
/// When the system crashes or the disk fails just before, the take is in both places, and the next
/// attempt delivers it a second time.
fn move_to_other_disk(folder: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    // Opened first, so that it is this disk that confirms the final name, also when the disk goes
    // away meanwhile and leaves an empty folder of the same path.
    let output_dir = File::open(dir)?;
    let copy = tempfile::Builder::new()
        .prefix(".screenyap-")
        .permissions(folder.metadata()?.permissions())
        .tempdir_in(dir)?;
    copy_into(folder, copy.path())?;
    let delivered = rename(copy.path(), dir, name)?;
    output_dir.sync_all()?;
    // The video goes first, so that what an interrupted removal leaves is no take any more.
    let removed = std::fs::remove_file(folder.join(arec::VIDEO_FILE))
        .and_then(|()| std::fs::remove_dir_all(folder));
    if let Err(err) = removed {
        tracing::warn!(?err, folder = %folder.display(), "failed to remove the original");
    }
    Ok(delivered)
}

/// Copies what is in the folder `from` into the folder `to`, and waits until the disk has it.
fn copy_into(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let copy = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir(&copy)?;
            copy_into(&entry.path(), &copy)?;
        } else {
            // Synced through the handle that wrote it, which hears of every write that failed.
            let mut original = File::open(entry.path())?;
            let mut written = File::create_new(&copy)?;
            written.set_permissions(original.metadata()?.permissions())?;
            std::io::copy(&mut original, &mut written)?;
            written.sync_all()?;
        }
    }
    File::open(to)?.sync_all()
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
    use std::os::unix::fs::PermissionsExt as _;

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

    /// While the daemon runs, `recover` stays away from its takes.
    #[test]
    fn only_one_process_works_at_the_workplace() -> eyre::Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join("takes");
        {
            let _daemon = Workplace::at(dir.clone(), "config.toml".into())?;
            assert!(Workplace::at(dir.clone(), "config.toml".into()).is_err());
        }
        Workplace::at(dir, "config.toml".into())?;
        Ok(())
    }

    /// A take that recorded for one transcriber and one folder never goes to those of another
    /// configuration by itself.
    #[test]
    fn a_take_belongs_to_the_configuration_it_was_made_with() -> eyre::Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join("takes");
        let take = {
            let private = Workplace::at(dir.clone(), "/home/me/private.toml".into())?;
            let take = private.create(NAME)?;
            std::fs::write(take.join(arec::VIDEO_FILE), "video")?;
            private.check_config(&take)?;
            take
        };
        let usual = Workplace::at(dir, "/home/me/config.toml".into())?;
        assert_eq!(usual.left_behind()?, std::slice::from_ref(&take));
        assert!(usual.check_config(&take).is_err());
        Ok(())
    }

    /// A take never replaces what has its name, be it another take, such as from a second computer
    /// that shares the folder, a file or a link that leads nowhere.
    #[test]
    fn a_delivered_take_replaces_nothing_it_finds() -> eyre::Result<()> {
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
    fn a_file_in_place_of_the_output_folder_leaves_the_take_where_it_was() -> eyre::Result<()> {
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
    fn a_take_is_copied_whole() -> eyre::Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = take(dir.path(), "take")?;
        let output_dir = dir.path().join("recordings");
        std::fs::create_dir(&output_dir)?;
        // Only the user may read the video, and others may see that it is there.
        let mode = |path: &Path| Ok::<_, eyre::Report>(path.metadata()?.permissions().mode());
        let private = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(folder.join("recording.mp4"), private)?;
        let modes = [mode(&folder)?, mode(&folder.join("recording.mp4"))?];
        let delivered = move_to_other_disk(&folder, &output_dir, NAME)?;
        assert_eq!(delivered, output_dir.join(NAME));
        assert_eq!(
            [mode(&delivered)?, mode(&delivered.join("recording.mp4"))?],
            modes
        );
        assert!(holds(&delivered, "take")?);
        assert!(!folder.exists(), "the original is still there");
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
