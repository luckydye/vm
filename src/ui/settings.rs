//! The appearance chosen for `vm ui`, kept in `ui.json` in the vm home.

use crate::instance;
use gpui::WindowAppearance;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

/// The text sizes to choose from, in pixels.
pub const TEXT_SIZES: [u8; 5] = [12, 13, 14, 15, 16];

/// Whether the window follows the host's light or dark appearance or keeps one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::System, Mode::Light, Mode::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Mode::System => "System",
            Mode::Light => "Light",
            Mode::Dark => "Dark",
        }
    }

    /// The appearance to show while the host's is `host`.
    pub fn appearance(self, host: WindowAppearance) -> WindowAppearance {
        match self {
            Mode::System => host,
            Mode::Light => WindowAppearance::Light,
            Mode::Dark => WindowAppearance::Dark,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub mode: Mode,
    /// The font family of the window; `None` for the system's.
    pub ui_font: Option<String>,
    /// The font family of terminals; `None` for the default monospace font.
    pub terminal_font: Option<String>,
    /// The size of body text in pixels, one of [`TEXT_SIZES`]. Everything
    /// else in the window scales with it.
    pub text_size: u8,
    /// Whether the error notice's button posts a report to the endpoint this
    /// build was made with. Reports always go to `errors.log` in the vm home.
    pub send_error_reports: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { mode: Mode::System, ui_font: None, terminal_font: None, text_size: 13, send_error_reports: true }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        instance::home().join("ui.json")
    }

    /// The saved settings, or the defaults when none were saved yet.
    pub fn load() -> Result<Self, String> {
        let path = Self::path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
        };
        let settings: Self =
            serde_json::from_slice(&bytes).map_err(|error| format!("invalid settings in {}: {error}", path.display()))?;
        if !TEXT_SIZES.contains(&settings.text_size) {
            return Err(format!(
                "invalid settings in {}: text_size must be one of {TEXT_SIZES:?}",
                path.display()
            ));
        }
        Ok(settings)
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        let json = serde_json::to_vec_pretty(self).expect("settings serialize");
        fs::create_dir_all(instance::home())
            .and_then(|()| fs::write(&path, json))
            .map_err(|error| format!("failed to save {}: {error}", path.display()))
    }
}
