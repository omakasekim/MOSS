use crate::state::{layout_by_name, MAX_GAP};
use serde::Deserialize;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub colors: Colors,
    pub startup: Startup,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub border_active: String,
    pub border_inactive: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Startup {
    pub commands: Vec<String>,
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
        Self::load_from(&config_paths())
    }

    fn load_from(paths: &[PathBuf]) -> Result<Self, Box<dyn std::error::Error>> {
        let mut merged = toml::Value::Table(toml::map::Map::new());
        for path in paths.iter().filter(|path| path.is_file()) {
            let named = |error: String| format!("{}: {error}", path.display());
            let contents = fs::read_to_string(path).map_err(|e| named(e.to_string()))?;
            // Each file is checked by itself, so that an error names the file it is in.
            let own: Self = toml::from_str(&contents).map_err(|e| named(e.to_string()))?;
            own.validate().map_err(named)?;
            merge(&mut merged, toml::from_str(&contents)?);
        }
        Ok(merged.try_into()?)
    }

    fn validate(&self) -> Result<(), String> {
        let general = &self.general;
        if layout_by_name(&general.layout).is_none() {
            return Err(format!(
                "unknown layout '{}'; use bsp, master-stack, floating, or monocle",
                general.layout
            ));
        }
        if general.inner_gap.max(general.outer_gap) > MAX_GAP {
            return Err(format!("gaps must be at most {MAX_GAP} pixels"));
        }
        Ok(())
    }
}

pub fn config_paths() -> Vec<PathBuf> {
    user_config_paths(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

fn user_config_paths(config_home: Option<OsString>, home: Option<OsString>) -> Vec<PathBuf> {
    let user = config_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home.map(|home| Path::new(&home).join(".config")));
    let mut paths = vec![PathBuf::from("/etc/moss/moss.toml")];
    paths.extend(user.map(|dir| dir.join("moss/moss.toml")));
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
    fn the_template_in_the_repository_is_valid() {
        let template = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/moss.toml");
        let config = Config::load_from(&[template]).unwrap();
        assert_eq!(config.general.layout, "bsp");
    }

    #[test]
    fn mistakes_are_reported_with_their_file_and_user_values_win() {
        let dir = std::env::temp_dir().join(format!("moss-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (system, user) = (dir.join("system.toml"), dir.join("user.toml"));
        let load = || Config::load_from(&[system.clone(), user.clone()]);
        assert_eq!(load().unwrap().general.inner_gap, 5);
        fs::write(&system, "[general]\ninner_gap = 3\nouter_gap = 4\n").unwrap();
        fs::write(&user, "[general]\ninner_gap = 9\n").unwrap();
        let config = load().unwrap();
        assert_eq!((config.general.inner_gap, config.general.outer_gap), (9, 4));
        for (text, expected) in [
            ("[general]\ninner_gpa = 9\n", "inner_gpa"),
            ("[general]\nlayout = 'spiral'\n", "unknown layout 'spiral'"),
            ("[general]\nouter_gap = 5000000\n", "at most"),
            ("[general\n", "TOML"),
        ] {
            fs::write(&user, text).unwrap();
            let error = load().unwrap_err().to_string();
            assert!(error.contains("user.toml"), "{error}");
            assert!(error.contains(expected), "{error}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_user_configuration_follows_xdg_config_home() {
        let user = |config_home: Option<&str>| {
            user_config_paths(config_home.map(Into::into), Some("/home/u".into()))
                .pop()
                .unwrap()
        };
        assert_eq!(user(None), Path::new("/home/u/.config/moss/moss.toml"));
        assert_eq!(user(Some("")), Path::new("/home/u/.config/moss/moss.toml"));
        assert_eq!(user(Some("/cfg")), Path::new("/cfg/moss/moss.toml"));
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
