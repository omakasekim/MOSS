//! Keybindings: which keys run which command.

use moss_ipc::Command;
use smithay::input::keyboard::{keysyms, xkb, Keysym, ModifiersState};
use std::collections::BTreeMap;

/// What a key does. The terminal and the launcher are named in the configuration, which can
/// change while the session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Terminal,
    Launcher,
    Command(Command),
}

const DEFAULTS: [(&str, &str); 24] = [
    ("Super+Return", "terminal"),
    ("Super+D", "launcher"),
    ("Super+Q", "kill-active"),
    ("Super+L", "lock"),
    ("Super+F", "toggle-fullscreen"),
    ("Super+M", "toggle-maximized"),
    ("Super+Space", "toggle-floating"),
    ("Super+Tab", "next-layout"),
    ("Super+Left", "focus left"),
    ("Super+Right", "focus right"),
    ("Super+Up", "focus up"),
    ("Super+Down", "focus down"),
    ("Super+Shift+Left", "move left"),
    ("Super+Shift+Right", "move right"),
    ("Super+Shift+Up", "move up"),
    ("Super+Shift+Down", "move down"),
    ("Super+Ctrl+Left", "resize left"),
    ("Super+Ctrl+Right", "resize right"),
    ("Super+Ctrl+Up", "resize up"),
    ("Super+Ctrl+Down", "resize down"),
    ("Super+Shift+R", "reload-config"),
    ("Super+Shift+E", "quit"),
    ("Print", "screenshot"),
    ("Super+Shift+S", "screenshot"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
struct Modifiers {
    logo: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl From<&ModifiersState> for Modifiers {
    fn from(state: &ModifiersState) -> Self {
        Self {
            logo: state.logo,
            ctrl: state.ctrl,
            alt: state.alt,
            shift: state.shift,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Bindings(BTreeMap<(Modifiers, u32), Action>);

impl Bindings {
    /// The default keybindings, with the configured ones over them. The command `none` takes a
    /// default away.
    pub fn new(configured: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut bindings = BTreeMap::new();
        for (keys, command) in DEFAULTS {
            bindings.insert(parse_keys(keys)?, parse_action(command)?);
        }
        for number in 1..=9 {
            let key = |modifiers: &str| parse_keys(&format!("{modifiers}+{number}"));
            let to = |command| Action::Command(command);
            bindings.insert(key("Super")?, to(Command::SwitchWorkspace(number)));
            bindings.insert(key("Super+Shift")?, to(Command::MoveToWorkspace(number)));
        }
        for (keys, command) in configured {
            let named = |error: String| format!("keybinding '{keys}': {error}");
            let keys = parse_keys(keys).map_err(named)?;
            if command.trim() == "none" {
                bindings.remove(&keys);
            } else {
                bindings.insert(keys, parse_action(command).map_err(named)?);
            }
        }
        Ok(Self(bindings))
    }

    /// What a key does. `plain` is the key without Shift and other levels, `latin` the one in
    /// the first Latin layout: with a Korean or Cyrillic layout, Super+Q is still Super+Q.
    pub fn action(
        &self,
        modifiers: &ModifiersState,
        plain: &[Keysym],
        latin: Option<Keysym>,
    ) -> Option<&Action> {
        let modifiers = Modifiers::from(modifiers);
        let mut keys = plain.iter().copied().chain(latin);
        keys.find_map(|key| self.0.get(&(modifiers, lower(key))))
    }
}

/// The console that Ctrl+Alt+F1 and so on switch to. Nothing may take these keys away.
pub fn console(modifiers: &ModifiersState, plain: &[Keysym], modified: Keysym) -> Option<i32> {
    const FIRST: u32 = keysyms::KEY_XF86Switch_VT_1;
    const LAST: u32 = keysyms::KEY_XF86Switch_VT_12;
    if (FIRST..=LAST).contains(&modified.raw()) {
        return Some((modified.raw() - FIRST + 1) as i32);
    }
    let function = plain
        .iter()
        .map(|key| key.raw())
        .find(|key| (keysyms::KEY_F1..=keysyms::KEY_F12).contains(key))?;
    (modifiers.ctrl && modifiers.alt).then(|| (function - keysyms::KEY_F1 + 1) as i32)
}

/// The same key for a capital letter, in the Latin-1 range where keysyms are characters.
fn lower(key: Keysym) -> u32 {
    match key.raw() {
        capital @ (0x41..=0x5a | 0xc0..=0xd6 | 0xd8..=0xde) => capital + 0x20,
        other => other,
    }
}

fn parse_action(text: &str) -> Result<Action, String> {
    let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    match text.trim() {
        "terminal" => Ok(Action::Terminal),
        "launcher" => Ok(Action::Launcher),
        // The rest of the line goes to the shell as it is written, with its spaces.
        text if words.len() > 1 && words[0] == "spawn" => Ok(Action::Command(Command::Spawn(
            text["spawn".len()..].trim_start().to_owned(),
        ))),
        _ => moss_ipc::parse_command(&words).map(Action::Command),
    }
}

fn parse_keys(text: &str) -> Result<(Modifiers, u32), String> {
    let mut modifiers = Modifiers::default();
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        let modifier = match part.to_ascii_lowercase().as_str() {
            "super" | "logo" | "mod4" => &mut modifiers.logo,
            "ctrl" | "control" => &mut modifiers.ctrl,
            "alt" | "mod1" => &mut modifiers.alt,
            "shift" => &mut modifiers.shift,
            _ if key.is_some() => return Err(format!("'{part}' comes after the key")),
            _ => {
                let sym = xkb::keysym_from_name(part, xkb::KEYSYM_CASE_INSENSITIVE);
                if sym.raw() == keysyms::KEY_NoSymbol {
                    return Err(format!("there is no key '{part}'"));
                }
                key = Some(lower(sym));
                continue;
            }
        };
        if key.is_some() || *modifier {
            return Err(format!("'{part}' is out of place"));
        }
        *modifier = true;
    }
    let key = key.ok_or("there is no key, only modifiers")?;
    Ok((modifiers, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use moss_ipc::Direction;

    fn held(logo: bool, ctrl: bool, alt: bool, shift: bool) -> ModifiersState {
        ModifiersState {
            logo,
            ctrl,
            alt,
            shift,
            // Locks do not get in the way.
            caps_lock: true,
            num_lock: true,
            ..ModifiersState::default()
        }
    }

    fn configured(pairs: &[(&str, &str)]) -> Result<Bindings, String> {
        let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        Bindings::new(&pairs.collect())
    }

    #[test]
    fn defaults_can_be_replaced_taken_away_and_added_to() {
        let bindings = configured(&[
            ("super+q", "none"),
            ("Logo+D", "spawn  fuzzel --lines 5"),
            ("Ctrl+Alt+Delete", "quit"),
            (
                "XF86AudioMute",
                "spawn wpctl set-mute @DEFAULT_SINK@ toggle",
            ),
        ])
        .unwrap();
        let find =
            |modifiers: &ModifiersState, key: Keysym| bindings.action(modifiers, &[key], None);
        let logo = held(true, false, false, false);
        assert_eq!(find(&logo, Keysym::q), None);
        assert_eq!(
            find(&logo, Keysym::d),
            Some(&Action::Command(Command::Spawn("fuzzel --lines 5".into())))
        );
        assert_eq!(
            find(&held(false, true, true, false), Keysym::Delete),
            Some(&Action::Command(Command::Quit))
        );
        assert!(find(&held(false, false, false, false), Keysym::XF86_AudioMute).is_some());
        assert_eq!(find(&logo, Keysym::Return), Some(&Action::Terminal));
        let logo_shift = held(true, false, false, true);
        assert_eq!(
            find(&logo_shift, Keysym::Left),
            Some(&Action::Command(Command::MoveWindow(Direction::Left)))
        );
        assert_eq!(
            find(&logo_shift, Keysym::_3),
            Some(&Action::Command(Command::MoveToWorkspace(3)))
        );
        // Another modifier makes it another key.
        assert_eq!(find(&held(true, true, false, false), Keysym::Return), None);
    }

    #[test]
    fn letters_are_found_in_any_layout() {
        let bindings = configured(&[]).unwrap();
        let logo = held(true, false, false, false);
        let hangul = Keysym::from(keysyms::KEY_Hangul_Pieub);
        assert_eq!(bindings.action(&logo, &[hangul], None), None);
        assert_eq!(
            bindings.action(&logo, &[hangul], Some(Keysym::q)),
            Some(&Action::Command(Command::KillActive))
        );
    }

    #[test]
    fn mistakes_name_the_keybinding() {
        for (keys, command, expected) in [
            ("Super+Nokey", "quit", "no key 'Nokey'"),
            ("Super", "quit", "only modifiers"),
            ("Super+A+B", "quit", "'B' comes after"),
            ("A+Super", "quit", "out of place"),
            ("Super+Super+A", "quit", "out of place"),
            ("Super+A", "explode", "unknown command 'explode'"),
            ("Super+A", "spawn", "spawn requires"),
            ("Super+A", "", "missing command"),
        ] {
            let error = configured(&[(keys, command)]).unwrap_err();
            assert!(error.contains(keys) && error.contains(expected), "{error}");
        }
    }

    #[test]
    fn consoles_can_always_be_reached() {
        let none = held(false, false, false, false);
        let both = held(false, true, true, false);
        assert_eq!(console(&none, &[Keysym::F2], Keysym::F2), None);
        assert_eq!(console(&both, &[Keysym::F2], Keysym::F2), Some(2));
        let switch = Keysym::from(keysyms::KEY_XF86Switch_VT_3);
        assert_eq!(console(&both, &[Keysym::F3], switch), Some(3));
    }
}
