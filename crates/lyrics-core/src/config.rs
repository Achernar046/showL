use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Positive shows lyrics sooner.
    pub offset_ms: i64,
    pub visible: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { offset_ms: 0, visible: true }
    }
}

impl Config {
    /// A missing or broken file gives the defaults.
    pub fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bad_files() {
        let dir = std::env::temp_dir().join(format!("lyrics-config-{}", std::process::id()));
        let path = dir.join("config.json");
        assert_eq!(Config::load(&path), Config::default());
        let config = Config { offset_ms: -300, visible: false };
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path), config);
        fs::write(&path, r#"{"offset_ms":100}"#).unwrap();
        assert_eq!(Config::load(&path), Config { offset_ms: 100, visible: true });
        fs::write(&path, "not json").unwrap();
        assert_eq!(Config::load(&path), Config::default());
        fs::remove_dir_all(dir).unwrap();
    }
}
