//! The optional `config.toml`.
//!
//! Every key is optional, so a missing file and an empty file both give the defaults.

use std::path::{Path, PathBuf};

use crate::keys::{Bindings, BindingsSpec, ChordError};
use crate::platform::KeyboardAccess;

/// The configuration as written in `config.toml`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where recording folders are created; `~` expands to the home directory.
    pub output_dir: Option<PathBuf>,
    /// Whether a chime marks a recording's start and stop; on unless set.
    pub sounds: Option<bool>,
    pub keys: KeysConfig,
    pub transcription: TranscriptionConfig,
    pub linux: LinuxConfig,
}

/// What only Linux reads.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinuxConfig {
    /// How `screenyap setup` grants keyboard access, unless its `--keyboard-access` says.
    pub keyboard_access: KeyboardAccess,
}

/// The shortcuts and key chords, as strings such as `"Ctrl+Super+W"` or `"Alt Alt"`.
#[derive(Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeysConfig {
    pub record_screen: String,
    pub record_window: String,
    /// Hides everything screenyap draws during a recording, and shows it again.
    pub hide: String,
    pub pen: String,
    pub rectangle: String,
    pub eraser: String,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self {
            record_screen: "Alt Alt".to_owned(),
            record_window: "Ctrl+Super+W".to_owned(),
            hide: "Ctrl+Super+H".to_owned(),
            pen: "Ctrl".to_owned(),
            rectangle: "Ctrl+Shift".to_owned(),
            eraser: "Ctrl+Alt".to_owned(),
        }
    }
}

/// Where speech is transcribed.
#[derive(Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TranscriptionConfig {
    /// The base URL of an OpenAI-compatible API, ending in `/v1`.
    pub endpoint: String,
    pub model: String,
    /// The name of an environment variable holding the endpoint's API key, if it needs one.
    pub api_key_env: Option<String>,
    /// The built-in engine's model, used when the endpoint keeps failing.
    pub local_model: String,
    /// The language spoken, as an ISO 639-1 code such as `en`; detected when unset.
    pub language: Option<String>,
    /// Terms the speech uses that a transcriber may not know, such as product names, given as a
    /// hint to write them as listed.
    pub vocabulary: Vec<String>,
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:28282/v1".to_owned(),
            model: "whisper-1".to_owned(),
            api_key_env: None,
            local_model: "whisper-small".to_owned(),
            language: None,
            vocabulary: Vec::new(),
        }
    }
}

/// The configuration could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config file {path}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid key binding in config file {path}")]
    Binding {
        path: PathBuf,
        #[source]
        source: ChordError,
    },
}

/// The default location of `config.toml`, under the platform's configuration directory.
#[must_use]
pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("screenyap").join("config.toml"))
}

impl Config {
    /// Loads `path`, or returns the defaults when the file does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the file exists but cannot be read or parsed, or names an
    /// invalid key binding.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        let config: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })?;
        config.bindings().map_err(|source| ConfigError::Binding {
            path: path.to_owned(),
            source,
        })?;
        Ok(config)
    }

    /// The validated key bindings.
    ///
    /// # Errors
    ///
    /// Returns a [`ChordError`] when a chord is invalid.
    pub fn bindings(&self) -> Result<Bindings, ChordError> {
        Bindings::parse(&BindingsSpec {
            record_screen: &self.keys.record_screen,
            record_window: &self.keys.record_window,
            hide: &self.keys.hide,
            pen: &self.keys.pen,
            rectangle: &self.keys.rectangle,
            eraser: &self.keys.eraser,
        })
    }

    /// Whether a chime marks a recording's start and stop.
    #[must_use]
    pub fn sounds(&self) -> bool {
        self.sounds.unwrap_or(true)
    }

    /// The folder recordings are written to.
    #[must_use]
    pub fn output_dir(&self) -> PathBuf {
        let home = dirs::home_dir().unwrap_or_default();
        match &self.output_dir {
            Some(dir) => match dir.strip_prefix("~") {
                Ok(rest) => home.join(rest),
                Err(_) => dir.clone(),
            },
            None => dirs::video_dir()
                .unwrap_or_else(|| home.join("Videos"))
                .join("screenyap"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_file_keeps_the_other_defaults() {
        let config: Config = toml::from_str(indoc::indoc! {r#"
            [keys]
            pen = "RightCtrl"

            [transcription]
            endpoint = "http://gpu-box:8000/v1"
        "#})
        .unwrap();
        assert_eq!(config.keys.pen, "RightCtrl");
        assert_eq!(config.keys.rectangle, "Ctrl+Shift");
        assert_eq!(config.transcription.endpoint, "http://gpu-box:8000/v1");
        assert_eq!(config.transcription.model, "whisper-1");
    }

    #[test]
    fn keyboard_access_defaults_to_the_udev_rule() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config.linux.keyboard_access, KeyboardAccess::UdevRule);
        let config: Config = toml::from_str(indoc::indoc! {r#"
            [linux]
            keyboard_access = "input-group"
        "#})
        .unwrap();
        assert_eq!(config.linux.keyboard_access, KeyboardAccess::InputGroup);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let result = toml::from_str::<Config>(r#"colour = "red""#);
        assert!(result.is_err());
    }

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let config = Config::load(Path::new("/nonexistent/screenyap/config.toml")).unwrap();
        assert_eq!(config.keys.record_screen, "Alt Alt");
    }
}
