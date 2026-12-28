//! What the disk has of a folder.

use std::ffi::c_int;
use std::fs::File;
use std::os::fd::AsRawFd as _;
use std::path::Path;

/// Has the drive write out its own buffers too.
const SYNC_VOLUME_FULLSYNC: c_int = 0x01;

/// Returns once everything is written, not once it is scheduled.
const SYNC_VOLUME_WAIT: c_int = 0x02;

#[expect(
    unsafe_code,
    reason = "the libc crate does not declare this function of macOS, which takes two integers \
              and so has nothing a caller could get wrong"
)]
unsafe extern "C" {
    /// Writes out the volume that the open file `fd` is on, and returns 0 or the error's number.
    safe fn fsync_volume_np(fd: c_int, flags: c_int) -> c_int;
}

/// Waits until the disk that holds `folder` has everything written to it so far, whatever file or
/// folder it belongs to.
///
/// # Errors
///
/// Returns an error when the folder cannot be opened or the disk fails to write.
pub fn sync_disk(folder: &Path) -> std::io::Result<()> {
    let folder = File::open(folder)?;
    match fsync_volume_np(folder.as_raw_fd(), SYNC_VOLUME_FULLSYNC | SYNC_VOLUME_WAIT) {
        0 => Ok(()),
        error => Err(std::io::Error::from_raw_os_error(error)),
    }
}
