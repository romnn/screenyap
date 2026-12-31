//! How much of the disk a take leaves free, so that its document always fits: without one, the
//! take's drawings and transcript are lost.

use std::path::Path;

use rustix::fs::StatVfs;

/// What everything a take writes leaves free for its document.
const FOR_DOCUMENT: u64 = 256 * 1024 * 1024;

/// What the video leaves free on top of that, for the pictures saved after it has ended.
const FOR_PICTURES: u64 = 256 * 1024 * 1024;

/// The files, inodes, a take leaves free.
const FILES: u64 = 1024;

/// Whether the disk holding `folder` has room for more video than the `waiting` bytes that it still
/// has to take.
pub fn for_video(folder: &Path, waiting: u64) -> bool {
    has(folder, FOR_DOCUMENT + FOR_PICTURES + waiting)
}

/// Whether the disk holding `folder` has room for one more picture.
pub fn for_picture(folder: &Path) -> bool {
    has(folder, FOR_DOCUMENT)
}

/// Whether the disk holding `folder` has more than `bytes` free; one that cannot say is taken to
/// have room, since a take that ends for no reason is worse.
fn has(folder: &Path, bytes: u64) -> bool {
    rustix::fs::statvfs(folder)
        .inspect_err(|err| tracing::debug!(?err, "the disk does not say how full it is"))
        .ok()
        .is_none_or(|disk| leaves(&disk, bytes))
}

/// Whether `disk` has `bytes` and [`FILES`] free.
///
/// Some network file systems report no size at all, and one without a fixed number of files, such
/// as btrfs, reports no files at all.
fn leaves(disk: &StatVfs, bytes: u64) -> bool {
    (disk.f_blocks == 0 || disk.f_bavail.saturating_mul(disk.f_frsize) >= bytes)
        && (disk.f_files == 0 || disk.f_favail >= FILES)
}

#[cfg(test)]
mod tests {
    use color_eyre::eyre;

    use super::*;

    #[test]
    fn a_disk_has_room_unless_it_says_otherwise() -> eyre::Result<()> {
        let real = rustix::fs::statvfs(".")?;
        let disk = |blocks, free, files, free_files| StatVfs {
            f_frsize: 4096,
            f_blocks: blocks,
            f_bavail: free,
            f_files: files,
            f_favail: free_files,
            ..real
        };
        let megabyte = 1024 * 1024;
        // 4 MB are 1024 blocks.
        assert!(leaves(&disk(100_000, 1024, 5000, 5000), 4 * megabyte));
        assert!(!leaves(&disk(100_000, 1023, 5000, 5000), 4 * megabyte));
        assert!(!leaves(&disk(100_000, 50_000, 5000, 100), 4 * megabyte));
        // Neither a size nor a number of files is known.
        assert!(leaves(&disk(0, 0, 0, 0), 4 * megabyte));
        Ok(())
    }
}
