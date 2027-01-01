use crate::layout::{layout_by_name, MAX_GAP};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub colors: Colors,
    pub startup: Startup,
    pub input: Input,
    pub cursor: Cursor,
    pub idle: Idle,
    pub security: Security,
    /// Keys and the commands they run, in addition to the defaults.
    pub keybindings: BTreeMap<String, String>,
    pub outputs: Vec<OutputConfig>,
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    pub terminal: String,
    pub launcher: String,
    /// The program that locks the screen. It needs to speak ext-session-lock-v1.
    pub lock_command: String,
    pub cli_shell: String,
    pub backend: String,
    pub launch_mode: LaunchMode,
    pub layout: String,
    pub inner_gap: u32,
    pub outer_gap: u32,
    pub border_width: u32,
    pub focus_follows_mouse: bool,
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
    pub background: Color,
    pub border_active: Color,
    pub border_inactive: Color,
    pub border_urgent: Color,
}

/// A colour, written as `#rrggbb` or `#rrggbbaa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Color([u8; 4]);

impl Color {
    /// Red, green, blue, and alpha from 0 to 1, with the alpha already multiplied in.
    pub fn premultiplied(self) -> [f32; 4] {
        let [r, g, b, a] = self.0.map(|part| f32::from(part) / 255.0);
        [r * a, g * a, b * a, a]
    }
}

impl TryFrom<String> for Color {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let wrong = || format!("'{text}' is not a colour; write #rrggbb or #rrggbbaa");
        let digits = text.strip_prefix('#').ok_or_else(wrong)?;
        let hex = digits.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !hex || !matches!(digits.len(), 6 | 8) {
            return Err(wrong());
        }
        let mut parts = [0xff; 4];
        for (part, pair) in parts.iter_mut().zip(digits.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).map_err(|_| wrong())?;
            *part = u8::from_str_radix(pair, 16).map_err(|_| wrong())?;
        }
        Ok(Self(parts))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Startup {
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Input {
    /// Empty values leave the choice to XKB, which also reads `XKB_DEFAULT_LAYOUT` and so on.
    pub xkb_model: String,
    pub xkb_layout: String,
    pub xkb_variant: String,
    pub xkb_options: String,
    /// Repeated keys per second, and the milliseconds before the first.
    pub repeat_rate: i32,
    pub repeat_delay: i32,
    pub tap_to_click: bool,
    pub natural_scroll: bool,
    pub disable_while_typing: bool,
    pub left_handed: bool,
    /// From -1 to 1.
    pub pointer_speed: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cursor {
    /// Empty uses `XCURSOR_THEME`, then the default theme.
    pub theme: String,
    pub size: u32,
}

/// What happens when nobody uses the computer, in seconds. 0 means never.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Idle {
    pub lock_after: u64,
    pub screens_off_after: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Security {
    /// Lets programs outside a sandbox act as an input method or virtual keyboard. They can
    /// then read every key that is typed, so this is off unless it is needed.
    pub allow_input_methods: bool,
}

/// Settings for the screen with this connector name, such as `DP-1`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub name: String,
    pub enabled: bool,
    /// `WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ`. Empty uses the mode that the screen prefers.
    pub mode: String,
    pub scale: f64,
    /// Without a position, it goes to the right of the others.
    pub position: Option<(i32, i32)>,
    /// `normal`, `90`, `180`, `270`, `flipped`, `flipped-90`, `flipped-180`, `flipped-270`.
    pub transform: String,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            mode: String::new(),
            scale: 1.0,
            position: None,
            transform: "normal".into(),
        }
    }
}

/// A mode as written in the configuration: width, height, and hertz if given.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WantedMode {
    pub width: u16,
    pub height: u16,
    pub hertz: Option<f64>,
}

impl OutputConfig {
    /// The mode that is asked for, if any.
    pub fn wanted_mode(&self) -> Result<Option<WantedMode>, String> {
        if self.mode.is_empty() {
            return Ok(None);
        }
        let wrong = || {
            let mode = &self.mode;
            format!("'{mode}' is not a mode; write WIDTHxHEIGHT or WIDTHxHEIGHT@HZ")
        };
        let (size, hertz) = match self.mode.split_once('@') {
            Some((size, hertz)) => {
                let hertz: f64 = hertz.parse().map_err(|_| wrong())?;
                if !(1.0..=1000.0).contains(&hertz) {
                    return Err(wrong());
                }
                (size, Some(hertz))
            }
            None => (self.mode.as_str(), None),
        };
        let (width, height) = size.split_once('x').ok_or_else(wrong)?;
        Ok(Some(WantedMode {
            width: width.parse().map_err(|_| wrong())?,
            height: height.parse().map_err(|_| wrong())?,
            hertz,
        }))
    }
}

pub const TRANSFORMS: [&str; 8] = [
    "normal",
    "90",
    "180",
    "270",
    "flipped",
    "flipped-90",
    "flipped-180",
    "flipped-270",
];

/// What to do with windows whose application id and title match. `*` stands for any text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub workspace: Option<u8>,
    pub floating: Option<bool>,
    pub fullscreen: Option<bool>,
    /// Leaves the window blank in screenshots.
    pub private: Option<bool>,
}

impl Rule {
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        let fits = |pattern: &Option<String>, text: &str| {
            pattern
                .as_ref()
                .is_none_or(|pattern| fits_pattern(pattern, text))
        };
        fits(&self.app_id, app_id) && fits(&self.title, title)
    }
}

fn fits_pattern(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(start) => rest = &rest[start + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

impl Default for General {
    fn default() -> Self {
        Self {
            terminal: "foot".into(),
            launcher: "moss-launch".into(),
            lock_command: "swaylock -f".into(),
            cli_shell: String::new(),
            backend: "auto".into(),
            launch_mode: LaunchMode::Choose,
            layout: "bsp".into(),
            inner_gap: 5,
            outer_gap: 10,
            border_width: 2,
            focus_follows_mouse: false,
        }
    }
}

impl Default for Colors {
    fn default() -> Self {
        Self {
            background: Color([0x09, 0x0a, 0x0e, 0xff]),
            border_active: Color([0x89, 0xb4, 0xfa, 0xff]),
            border_inactive: Color([0x45, 0x47, 0x5a, 0xff]),
            border_urgent: Color([0xfa, 0xb3, 0x87, 0xff]),
        }
    }
}

impl Default for Input {
    fn default() -> Self {
        Self {
            xkb_model: String::new(),
            xkb_layout: String::new(),
            xkb_variant: String::new(),
            xkb_options: String::new(),
            repeat_rate: 25,
            repeat_delay: 500,
            tap_to_click: true,
            natural_scroll: false,
            disable_while_typing: true,
            left_handed: false,
            pointer_speed: 0.0,
        }
    }
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            theme: String::new(),
            size: 24,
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
        if general.border_width > MAX_BORDER {
            return Err(format!("border_width must be at most {MAX_BORDER} pixels"));
        }
        let input = &self.input;
        if !(0..=1000).contains(&input.repeat_rate) || !(0..=60_000).contains(&input.repeat_delay) {
            return Err("repeat_rate must be 0 to 1000, and repeat_delay 0 to 60000".into());
        }
        if !(-1.0..=1.0).contains(&input.pointer_speed) {
            return Err("pointer_speed must be from -1 to 1".into());
        }
        if !(1..=512).contains(&self.cursor.size) {
            return Err("the cursor size must be from 1 to 512".into());
        }
        for output in &self.outputs {
            let named = |error: String| format!("output '{}': {error}", output.name);
            if output.name.is_empty() {
                return Err("an entry in [[outputs]] has no name".into());
            }
            if !(0.5..=8.0).contains(&output.scale) {
                return Err(named("scale must be from 0.5 to 8".into()));
            }
            if !TRANSFORMS.contains(&output.transform.as_str()) {
                let known = TRANSFORMS.join(", ");
                return Err(named(format!("transform must be one of {known}")));
            }
            let far = |place: i32| place.unsigned_abs() > MAX_POSITION;
            if output.position.is_some_and(|(x, y)| far(x) || far(y)) {
                return Err(named(format!("position must be within {MAX_POSITION}")));
            }
            output.wanted_mode().map_err(named)?;
        }
        for rule in &self.rules {
            if rule.app_id.is_none() && rule.title.is_none() {
                return Err("an entry in [[rules]] has neither app_id nor title".into());
            }
            if rule.workspace.is_some_and(|id| !(1..=9).contains(&id)) {
                return Err("the workspace of a rule must be from 1 to 9".into());
            }
        }
        #[cfg(all(target_os = "linux", feature = "smithay-backend"))]
        crate::bindings::Bindings::new(&self.keybindings)?;
        Ok(())
    }

    /// The settings for an output, which are the defaults if it is not mentioned.
    pub fn output(&self, name: &str) -> OutputConfig {
        let known = self.outputs.iter().find(|output| output.name == name);
        known.cloned().unwrap_or_else(|| OutputConfig {
            name: name.into(),
            ..OutputConfig::default()
        })
    }
}

/// Widest border in pixels.
pub const MAX_BORDER: u32 = 100;
/// How far from the origin an output can be placed.
const MAX_POSITION: u32 = 100_000;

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
            ("[general]\nborder_width = 101\n", "border_width"),
            ("[colors]\nbackground = 'red'\n", "is not a colour"),
            ("[colors]\nbackground = '#12345é'\n", "is not a colour"),
            ("[input]\npointer_speed = 2.0\n", "pointer_speed"),
            ("[[outputs]]\nscale = 2.0\n", "no name"),
            (
                "[[outputs]]\nname = 'DP-1'\nmode = '19x'\n",
                "output 'DP-1'",
            ),
            ("[[outputs]]\nname = 'DP-1'\nscale = 0.0\n", "scale"),
            (
                "[[outputs]]\nname = 'DP-1'\ntransform = '45'\n",
                "transform",
            ),
            ("[[rules]]\nfloating = true\n", "neither"),
            ("[[rules]]\napp_id = 'x'\nworkspace = 10\n", "1 to 9"),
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
        assert_eq!(config.colors.border_active, Colors::default().border_active);
    }

    #[test]
    fn colours_are_premultiplied() {
        let color = |text: &str| Color::try_from(text.to_owned()).map(Color::premultiplied);
        assert_eq!(color("#ff0000"), Ok([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(color("#FFffFF00"), Ok([0.0, 0.0, 0.0, 0.0]));
        for wrong in ["", "#", "ff0000", "#ff00", "#gg0000", "#ff00000", "#+f+f+f"] {
            assert!(color(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn rules_match_whole_names_and_wildcards() {
        for (pattern, text, expected) in [
            ("foot", "foot", true),
            ("foot", "footclient", false),
            ("foot*", "footclient", true),
            ("*", "", true),
            ("*.Signal", "org.signal.Signal", true),
            ("a*a", "a", false),
            ("a*b*c", "a-b-b-c", true),
            ("a*b*c", "a-c", false),
            ("", "x", false),
        ] {
            assert_eq!(fits_pattern(pattern, text), expected, "{pattern} {text}");
        }
    }

    #[test]
    fn modes_are_read() {
        let mode = |mode: &str| {
            OutputConfig {
                mode: mode.into(),
                ..OutputConfig::default()
            }
            .wanted_mode()
        };
        assert_eq!(mode(""), Ok(None));
        let wanted = |width, height, hertz| {
            Ok(Some(WantedMode {
                width,
                height,
                hertz,
            }))
        };
        assert_eq!(mode("1920x1080"), wanted(1920, 1080, None));
        assert_eq!(mode("2560x1440@59.95"), wanted(2560, 1440, Some(59.95)));
        for wrong in ["x", "1920", "1920x", "1920x1080@", "1920x1080@NaN", "-1x5"] {
            assert!(mode(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_template_shows_the_defaults() {
        let template = include_str!("../../../config/moss.toml");
        let parsed: Config = toml::from_str(template).unwrap();
        assert_eq!(format!("{parsed:#?}"), format!("{:#?}", Config::default()));
        // What is commented out as an example has to work as well.
        let is_setting = |line: &str| {
            line.starts_with("[[")
                || (line.starts_with('"') && line.contains("\" = \""))
                || line.split(" = ").next().is_some_and(|key| {
                    key != line && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                })
        };
        let lines = template.lines().map(|line| match line.strip_prefix("# ") {
            Some(example) if is_setting(example) => example,
            _ => line,
        });
        let examples = lines.collect::<Vec<_>>().join("\n");
        let parsed: Config = toml::from_str(&examples).unwrap();
        parsed.validate().unwrap();
        assert_eq!((parsed.outputs.len(), parsed.rules.len()), (1, 2));
        assert_eq!(parsed.keybindings.len(), 3);
    }
}
