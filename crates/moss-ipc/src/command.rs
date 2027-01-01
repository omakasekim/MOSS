//! The written form of commands, shared by `mossctl` and the keybindings in the
//! configuration, so that whatever can be typed can also be bound to a key.

use crate::{Command, Direction, Layout};

/// The commands and their operands, for help texts.
pub const COMMAND_HELP: &str = "\
  focus DIR | move DIR                 Focus/move window (left/right/up/down)\n\
  focus-window ID                      Focus a window by its id\n\
  resize DIR [PIXELS]                  Wider (right), narrower (left), taller (down), shorter (up)\n\
  workspace N | move-to-workspace N    Switch/move window to workspace 1..9\n\
  focus-output DIR | move-to-output DIR\n\
  toggle-floating | toggle-fullscreen | toggle-maximized\n\
  layout MODE | next-layout            MODE: bsp, master-stack, floating, monocle\n\
  gaps INNER OUTER                     Gaps between and around windows, in pixels\n\
  spawn COMMAND...                     Run a command line in the compositor's session\n\
  screenshot [FILE]                    Save the focused output as a PNG file\n\
  clear-clipboard                      Forget what was copied or selected\n\
  lock                                 Start the configured screen locker\n\
  outputs-power on|off                 Switch all screens on or off\n\
  kill-active | reload-config | quit";

/// Pixels that `resize` uses when it is given none.
pub const DEFAULT_RESIZE: u32 = 40;

/// Reads a command from its words. The error says what is wrong, without a usage text.
pub fn parse_command(words: &[String]) -> Result<Command, String> {
    let name = words.first().ok_or("missing command")?.as_str();
    let arg = |index: usize, what: &str| -> Result<&str, String> {
        words
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| format!("missing {what}"))
    };
    let operands = match name {
        "spawn" => usize::MAX,
        "gaps" | "resize" => 2,
        "focus" | "move" | "focus-window" | "workspace" | "move-to-workspace" | "focus-output"
        | "move-to-output" | "layout" | "outputs-power" | "screenshot" => 1,
        _ => 0,
    };
    if let Some(extra) = words.get(operands.saturating_add(1)) {
        return Err(format!("unexpected argument '{extra}' after '{name}'"));
    }
    Ok(match name {
        "focus" => Command::FocusDirection(direction(arg(1, "direction")?)?),
        "move" => Command::MoveWindow(direction(arg(1, "direction")?)?),
        "focus-window" => Command::FocusWindow(arg(1, "window id")?.to_owned()),
        "resize" => Command::Resize {
            direction: direction(arg(1, "direction")?)?,
            pixels: match words.get(2) {
                Some(pixels) => number(pixels, "pixels")?,
                None => DEFAULT_RESIZE,
            },
        },
        "workspace" => Command::SwitchWorkspace(workspace(arg(1, "workspace")?)?),
        "move-to-workspace" => Command::MoveToWorkspace(workspace(arg(1, "workspace")?)?),
        "focus-output" => Command::FocusOutput(direction(arg(1, "direction")?)?),
        "move-to-output" => Command::MoveToOutput(direction(arg(1, "direction")?)?),
        "toggle-floating" => Command::ToggleFloating,
        "toggle-fullscreen" => Command::ToggleFullscreen,
        "toggle-maximized" => Command::ToggleMaximized,
        "gaps" => Command::SetGaps {
            inner: number(arg(1, "inner gap")?, "inner gap")?,
            outer: number(arg(2, "outer gap")?, "outer gap")?,
        },
        "layout" => Command::SetLayout(layout(arg(1, "layout")?)?),
        "next-layout" => Command::NextLayout,
        "spawn" if words.len() < 2 => return Err("spawn requires a command".into()),
        "spawn" => Command::Spawn(words[1..].join(" ")),
        "screenshot" => Command::Screenshot {
            path: words.get(1).cloned(),
        },
        "clear-clipboard" => Command::ClearClipboard,
        "lock" => Command::Lock,
        "outputs-power" => Command::SetOutputsPower(match arg(1, "on or off")? {
            "on" => true,
            "off" => false,
            other => return Err(format!("invalid power state '{other}'; use on or off")),
        }),
        "kill-active" => Command::KillActive,
        "reload-config" => Command::ReloadConfig,
        "quit" => Command::Quit,
        _ => return Err(format!("unknown command '{name}'")),
    })
}

fn direction(value: &str) -> Result<Direction, String> {
    match value.to_ascii_lowercase().as_str() {
        "left" | "l" => Ok(Direction::Left),
        "right" | "r" => Ok(Direction::Right),
        "up" | "u" => Ok(Direction::Up),
        "down" | "d" => Ok(Direction::Down),
        _ => Err(format!(
            "invalid direction '{value}'; use left, right, up, or down"
        )),
    }
}

fn layout(value: &str) -> Result<Layout, String> {
    match value.to_ascii_lowercase().as_str() {
        "bsp" | "dwindle" => Ok(Layout::Bsp),
        "master-stack" | "master_stack" => Ok(Layout::MasterStack),
        "floating" => Ok(Layout::Floating),
        "monocle" => Ok(Layout::Monocle),
        _ => Err(format!(
            "unknown layout '{value}'; use bsp, master-stack, floating, or monocle"
        )),
    }
}

fn number(value: &str, name: &str) -> Result<u32, String> {
    value
        .parse()
        .map_err(|_| format!("{name} must be an unsigned integer"))
}

fn workspace(value: &str) -> Result<u8, String> {
    value
        .parse()
        .ok()
        .filter(|n| (1..=9).contains(n))
        .ok_or_else(|| "workspace must be a number from 1 to 9".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Command, String> {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        parse_command(&words)
    }

    #[test]
    fn every_command_has_a_written_form() {
        for (line, expected) in [
            ("focus left", Command::FocusDirection(Direction::Left)),
            ("move d", Command::MoveWindow(Direction::Down)),
            ("focus-window 12", Command::FocusWindow("12".into())),
            (
                "resize right",
                Command::Resize {
                    direction: Direction::Right,
                    pixels: DEFAULT_RESIZE,
                },
            ),
            (
                "resize up 7",
                Command::Resize {
                    direction: Direction::Up,
                    pixels: 7,
                },
            ),
            ("workspace 9", Command::SwitchWorkspace(9)),
            ("move-to-workspace 1", Command::MoveToWorkspace(1)),
            ("focus-output right", Command::FocusOutput(Direction::Right)),
            (
                "move-to-output left",
                Command::MoveToOutput(Direction::Left),
            ),
            ("toggle-floating", Command::ToggleFloating),
            ("toggle-fullscreen", Command::ToggleFullscreen),
            ("toggle-maximized", Command::ToggleMaximized),
            ("gaps 3 8", Command::SetGaps { inner: 3, outer: 8 }),
            ("layout dwindle", Command::SetLayout(Layout::Bsp)),
            ("next-layout", Command::NextLayout),
            ("spawn foot -e top", Command::Spawn("foot -e top".into())),
            ("screenshot", Command::Screenshot { path: None }),
            (
                "screenshot /tmp/a.png",
                Command::Screenshot {
                    path: Some("/tmp/a.png".into()),
                },
            ),
            ("clear-clipboard", Command::ClearClipboard),
            ("lock", Command::Lock),
            ("outputs-power off", Command::SetOutputsPower(false)),
            ("kill-active", Command::KillActive),
            ("reload-config", Command::ReloadConfig),
            ("quit", Command::Quit),
        ] {
            assert_eq!(parse(line), Ok(expected), "{line}");
            let name = line.split(' ').next().unwrap();
            assert!(COMMAND_HELP.contains(name), "{name} is not in the help");
        }
    }

    #[test]
    fn mistakes_are_refused() {
        for line in [
            "",
            "no-such-command",
            "focus",
            "focus diagonal",
            "workspace 0",
            "workspace 10",
            "gaps x 2",
            "gaps 1",
            "resize right -5",
            "layout spiral",
            "outputs-power maybe",
            "spawn",
            "quit now",
            "workspace 1 2",
            "screenshot a b",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}
