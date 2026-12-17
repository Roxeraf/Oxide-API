//! UI preferences that should survive a restart (`settings.toml`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fsutil::{read_limited, write_if_changed};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Id of the selected environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_environment: Option<String>,
    /// Request and response stacked instead of side by side.
    pub stacked_layout: bool,
    /// Theme chosen by the user; `None` follows the OS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemeChoice>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub open_tabs: Vec<SessionTab>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_tab: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub comparison_tabs: Vec<usize>,
    /// Older sessions used the presence of comparison tabs to select the view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison_open: Option<bool>,
    pub sidebar_hidden: bool,
    pub inspector_open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTab {
    pub collection_id: String,
    pub request_id: String,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    Light,
    Dark,
}

impl Settings {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("settings.toml")
    }

    /// Missing or unreadable settings give the defaults.
    pub fn load(dir: &Path) -> Self {
        read_limited(&Self::path(dir), 1024 * 1024)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        write_if_changed(&Self::path(dir), &text).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::load(dir.path()), Settings::default());
        let s = Settings {
            active_environment: Some("abc".into()),
            stacked_layout: true,
            theme: Some(ThemeChoice::Dark),
            open_tabs: vec![SessionTab {
                collection_id: "collection".into(),
                request_id: "request".into(),
                pinned: true,
            }],
            active_tab: Some(0),
            comparison_tabs: vec![0],
            comparison_open: Some(false),
            ..Default::default()
        };
        s.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()), s);
        let text = std::fs::read_to_string(Settings::path(dir.path())).unwrap();
        assert!(text.contains("theme = \"dark\""), "{text}");
        std::fs::write(Settings::path(dir.path()), "not = = toml").unwrap();
        assert_eq!(Settings::load(dir.path()), Settings::default());
    }
}
