use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub colors: Colors,
    pub startup: Startup,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct General {
    pub terminal: String,
    pub launcher: String,
    pub cli_shell: String,
    pub backend: String,
    pub launch_mode: LaunchMode,
    pub layout: String,
    pub inner_gap: u32,
    pub outer_gap: u32,
    pub border_width: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchMode {
    Choose,
    Gui,
    Cli,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Colors {
    pub border_active: String,
    pub border_inactive: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Startup {
    pub commands: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: General::default(),
            colors: Colors::default(),
            startup: Startup::default(),
        }
    }
}
impl Default for General {
    fn default() -> Self {
        Self {
            terminal: "foot".into(),
            launcher: "moss-launch".into(),
            cli_shell: String::new(),
            backend: "nested".into(),
            launch_mode: LaunchMode::Choose,
            layout: "bsp".into(),
            inner_gap: 5,
            outer_gap: 10,
            border_width: 2,
        }
    }
}
impl Default for Colors {
    fn default() -> Self {
        Self {
            border_active: "#89b4fa".into(),
            border_inactive: "#45475a".into(),
        }
    }
}

impl Config {
    /// Loads system configuration and overlays user values recursively.
    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let mut merged = toml::Value::Table(toml::map::Map::new());
        let mut loaded = false;
        for path in config_paths() {
            if path.is_file() {
                let contents = fs::read_to_string(&path)?;
                let value: toml::Value = toml::from_str(&contents)?;
                merge(&mut merged, value);
                loaded = true;
            }
        }
        if !loaded {
            return Ok(Self::default());
        }
        Ok(merged.try_into()?)
    }
}

pub fn config_paths() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from("/etc/moss/moss.toml")];
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(Path::new(&home).join(".config/moss/moss.toml"));
    }
    paths
}

fn merge(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(&key) {
                    Some(current) => merge(current, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_choose_startup_mode_and_layout_values() {
        let config = Config::default();
        assert_eq!(config.general.launch_mode, LaunchMode::Choose);
        assert_eq!(config.general.terminal, "foot");
        assert_eq!(config.general.inner_gap, 5);
    }

    #[test]
    fn parses_partial_config_with_defaults() {
        let config: Config =
            toml::from_str("[general]\nlaunch_mode = 'gui'\ninner_gap = 9\n").unwrap();
        assert_eq!(config.general.launch_mode, LaunchMode::Gui);
        assert_eq!(config.general.inner_gap, 9);
        assert_eq!(config.general.outer_gap, 10);
        assert_eq!(config.colors.border_active, "#89b4fa");
    }
}
