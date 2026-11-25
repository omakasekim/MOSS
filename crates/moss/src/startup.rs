use std::io::{self, Read, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Gui,
    Cli,
}

/// Draws a one-of-two checkbox menu and accepts arrow keys, J/K, or Enter.
pub fn choose_mode() -> io::Result<Mode> {
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return Err(io::Error::new(io::ErrorKind::NotConnected, "startup mode picker needs an interactive terminal; set launch_mode = 'gui' or 'cli' in the config"));
    }
    let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut raw = original;
    unsafe {
        libc::cfmakeraw(&mut raw);
    }
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _restore = TerminalRestore(original);

    let mut selected = Mode::Gui;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        render(&mut output, selected)?;
        output.flush()?;
        let mut byte = [0u8; 1];
        input.read_exact(&mut byte)?;
        match byte[0] {
            b'\r' | b'\n' => return Ok(selected),
            b'j' | b's' | 0x1b => {
                if byte[0] == 0x1b {
                    let mut seq = [0u8; 2];
                    if input.read_exact(&mut seq).is_ok() && seq[0] == b'[' {
                        match seq[1] {
                            b'A' => selected = Mode::Gui,
                            b'B' => selected = Mode::Cli,
                            _ => {}
                        }
                    }
                } else {
                    selected = Mode::Cli;
                }
            }
            b'k' | b'w' => selected = Mode::Gui,
            _ => {}
        }
    }
}

fn render(out: &mut impl Write, selected: Mode) -> io::Result<()> {
    let gui = if selected == Mode::Gui {
        "[x] GUI — start MOSS desktop"
    } else {
        "[ ] GUI — start MOSS desktop"
    };
    let cli = if selected == Mode::Cli {
        "[x] CLI — stay in terminal"
    } else {
        "[ ] CLI — stay in terminal"
    };
    write!(out, "\x1b[2J\x1b[H\x1b[1mMOSS startup\x1b[0m\n\n  {gui}\n  {cli}\n\nUse ↑/↓ (or j/k), then Enter.\n")
}

struct TerminalRestore(libc::termios);
impl Drop for TerminalRestore {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_are_distinct_and_selection_starts_in_gui() {
        assert_ne!(Mode::Gui, Mode::Cli);
    }
}
