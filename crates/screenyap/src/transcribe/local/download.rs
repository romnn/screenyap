//! Models the built-in engine downloads once, from a pinned address, and checks against a pinned
//! checksum before each use.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

/// How long connecting may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the download may go without receiving anything; a slow download that keeps
/// arriving is never cut short.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A model file at a pinned address.
pub struct Pinned {
    pub url: &'static str,
    /// Where the file goes, relative to the models folder.
    pub path: &'static str,
    /// The SHA-256 of the file, in lowercase hex.
    pub sha256: &'static str,
    /// The file's size, past which a download is stopped.
    pub bytes: u64,
}

/// The file `pinned` names in `models`, downloaded and checked the first time it is needed.
///
/// # Errors
///
/// Returns an error when the file is missing and cannot be downloaded, or does not match its
/// checksum.
pub async fn fetch(models: &Path, pinned: &Pinned) -> eyre::Result<PathBuf> {
    let path = models.join(pinned.path);
    let checked = tokio::task::spawn_blocking({
        let path = path.clone();
        move || checksum(&path)
    })
    .await?;
    match checked {
        Ok(digest) if digest == pinned.sha256 => return Ok(path),
        Ok(_) => tracing::warn!(path = %path.display(), "a downloaded model is damaged"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(?err, path = %path.display(), "failed to read a downloaded model");
        }
    }
    tracing::info!(url = pinned.url, "downloading a model once");
    let folder = path.parent().unwrap_or(models);
    tokio::fs::create_dir_all(folder).await?;
    // Written beside the model under a name of this process's own and renamed, so the model
    // file is always whole, even while another recovery downloads it too.
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let partial = folder.join(format!("{file_name}.{}.partial", std::process::id()));
    let downloaded = download(pinned, &partial).await;
    if let Err(err) = downloaded {
        tokio::fs::remove_file(&partial)
            .await
            .inspect_err(|remove_err| {
                tracing::warn!(?remove_err, "failed to remove a partial download");
            })
            .ok();
        return Err(err);
    }
    tokio::fs::rename(&partial, &path)
        .await
        .wrap_err_with(|| format!("failed to move the model to {}", path.display()))?;
    Ok(path)
}

/// Downloads `pinned` to `partial`, checking its checksum as it arrives.
async fn download(pinned: &Pinned, partial: &Path) -> eyre::Result<()> {
    let http = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(STALL_TIMEOUT)
        .build()?;
    let failed = || format!("failed to download {}", pinned.url);
    let mut response = http
        .get(pinned.url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .wrap_err_with(failed)?;
    let mut file = tokio::fs::File::create(partial)
        .await
        .wrap_err_with(|| format!("failed to create {}", partial.display()))?;
    let mut hasher = Sha256::new();
    let mut received = 0_u64;
    while let Some(chunk) = response.chunk().await.wrap_err_with(failed)? {
        received += u64::try_from(chunk.len())?;
        eyre::ensure!(
            received <= pinned.bytes,
            "{} is larger than its {} bytes",
            pinned.url,
            pinned.bytes
        );
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .wrap_err_with(|| format!("failed to write {}", partial.display()))?;
    }
    // A write tokio still has under way reports its error only to a flush.
    file.flush().await?;
    file.sync_all().await?;
    let digest = hex::encode(hasher.finalize());
    eyre::ensure!(
        digest == pinned.sha256,
        "{} has the checksum {digest}, not {}",
        pinned.url,
        pinned.sha256
    );
    Ok(())
}

/// The SHA-256 of the file at `path`, in lowercase hex.
fn checksum(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        let Some(bytes) = buffer.get(..read).filter(|bytes| !bytes.is_empty()) else {
            return Ok(hex::encode(hasher.finalize()));
        };
        hasher.update(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A checksum takes the lowercase hex form the pinned checksums are written in.
    #[test]
    fn a_checksum_is_the_sha256_in_lowercase_hex() -> eyre::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), "abc")?;
        assert_eq!(
            checksum(file.path())?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        Ok(())
    }
}
