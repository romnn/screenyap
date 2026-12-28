//! What the disk has of a folder.

use std::fs::File;
use std::path::Path;

/// Waits until the disk that holds `folder` has everything written to it so far, whatever file or
/// folder it belongs to.
///
/// # Errors
///
/// Returns an error when the folder cannot be opened or the disk fails to write.
pub fn sync_disk(folder: &Path) -> std::io::Result<()> {
    Ok(rustix::fs::syncfs(File::open(folder)?)?)
}
