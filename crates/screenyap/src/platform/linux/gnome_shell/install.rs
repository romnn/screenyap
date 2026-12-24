//! Installing the embedded extension for GNOME Shell to load at the next login.

use std::path::PathBuf;

use color_eyre::eyre::{self, WrapErr as _};
use gstreamer::glib::{self, prelude::ToVariant as _};

/// The extension's identity, which names its directory and its entry in GNOME's settings.
const EXTENSION_UUID: &str = "screenyap@romnn.github.io";

/// What GNOME Shell reads about the extension before it loads it.
const METADATA: &str = include_str!("extension/metadata.json");

/// The extension's files, embedded so the binary installs exactly the version it drives.
const EXTENSION_FILES: &[(&str, &str)] = &[
    ("metadata.json", METADATA),
    ("extension.js", include_str!("extension/extension.js")),
    ("service.js", include_str!("extension/service.js")),
    ("overlay.js", include_str!("extension/overlay.js")),
    ("stroke.js", include_str!("extension/stroke.js")),
    ("pill.js", include_str!("extension/pill.js")),
    ("indicator.js", include_str!("extension/indicator.js")),
];

fn extension_dir() -> eyre::Result<PathBuf> {
    let data = dirs::data_dir().ok_or_else(|| eyre::eyre!("no user data directory"))?;
    Ok(data
        .join("gnome-shell")
        .join("extensions")
        .join(EXTENSION_UUID))
}

/// Whether the extension supports this version of GNOME, such as `46.0`; GNOME Shell loads it only
/// then.
pub(super) fn supports(gnome: &str) -> eyre::Result<bool> {
    #[derive(serde::Deserialize)]
    struct Metadata {
        /// Major versions of GNOME.
        #[serde(rename = "shell-version")]
        supported: Vec<String>,
    }

    let Metadata { supported } = serde_json::from_str(METADATA)?;
    let major = gnome.split('.').next();
    Ok(supported
        .iter()
        .any(|version| Some(version.as_str()) == major))
}

/// Gets the extension ready for GNOME Shell's next login: a missing one is installed and
/// enabled, and an outdated one is updated, while one the user disabled stays disabled.
pub(super) async fn prepare_for_next_login() -> eyre::Result<()> {
    let installed = extension_dir()?.join("metadata.json").exists();
    if !installed {
        write_files()?;
        enable().await?;
        tracing::info!("installed the GNOME Shell extension; it draws from the next login on");
    } else if !is_current()? {
        write_files()?;
    }
    Ok(())
}

/// Whether the installed files are the embedded ones.
fn is_current() -> eyre::Result<bool> {
    let dir = extension_dir()?;
    Ok(EXTENSION_FILES.iter().all(|(name, contents)| {
        std::fs::read_to_string(dir.join(name)).is_ok_and(|installed| installed == *contents)
    }))
}

/// Writes the embedded extension into the user's extension directory.
pub(super) fn write_files() -> eyre::Result<()> {
    let dir = extension_dir()?;
    std::fs::create_dir_all(&dir)
        .wrap_err_with(|| format!("failed to create {}", dir.display()))?;
    for (name, contents) in EXTENSION_FILES {
        let path = dir.join(name);
        std::fs::write(&path, contents)
            .wrap_err_with(|| format!("failed to write {}", path.display()))?;
    }
    tracing::info!(dir = %dir.display(), "installed the screenyap GNOME Shell extension");
    Ok(())
}

/// Adds the extension to GNOME's enabled extensions, so GNOME Shell starts it at the next login.
async fn enable() -> eyre::Result<()> {
    let output = tokio::process::Command::new("gsettings")
        .args(["get", "org.gnome.shell", "enabled-extensions"])
        .output()
        .await
        .wrap_err("failed to run gsettings")?;
    eyre::ensure!(
        output.status.success(),
        "gsettings could not read the enabled extensions"
    );
    let current = String::from_utf8_lossy(&output.stdout);
    let Some(enabled) = with_extension_enabled(&current)? else {
        return Ok(());
    };
    let status = tokio::process::Command::new("gsettings")
        .args(["set", "org.gnome.shell", "enabled-extensions", &enabled])
        .status()
        .await
        .wrap_err("failed to run gsettings")?;
    eyre::ensure!(status.success(), "gsettings could not enable the extension");
    Ok(())
}

/// The `enabled-extensions` value with screenyap's extension added, in GVariant text form, or
/// `None` if it is already there.
fn with_extension_enabled(current: &str) -> eyre::Result<Option<String>> {
    let current = glib::Variant::parse(Some(glib::VariantTy::STRING_ARRAY), current.trim())
        .wrap_err("gsettings gave an unreadable list of enabled extensions")?;
    let mut uuids: Vec<String> = current
        .get()
        .ok_or_else(|| eyre::eyre!("the enabled extensions are not a list of strings"))?;
    if uuids.iter().any(|uuid| uuid == EXTENSION_UUID) {
        return Ok(None);
    }
    uuids.push(EXTENSION_UUID.to_owned());
    Ok(Some(uuids.to_variant().print(false).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_metadata_names_the_supported_versions_of_gnome() -> eyre::Result<()> {
        assert!(supports("46.0")?);
        assert!(!supports("42.9")?);
        Ok(())
    }

    #[test]
    fn adds_the_extension_to_gsettings_lists() -> eyre::Result<()> {
        assert_eq!(
            with_extension_enabled("@as []\n")?.as_deref(),
            Some("['screenyap@romnn.github.io']")
        );
        assert_eq!(
            with_extension_enabled("['ding@rastersoft.com', 'ubuntu-dock@ubuntu.com']\n")?
                .as_deref(),
            Some("['ding@rastersoft.com', 'ubuntu-dock@ubuntu.com', 'screenyap@romnn.github.io']")
        );
        assert_eq!(
            with_extension_enabled("['screenyap@romnn.github.io']")?,
            None
        );
        Ok(())
    }
}
