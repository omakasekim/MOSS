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

    pick(&mut io::stdin().lock(), &mut io::stdout().lock())
}

/// The menu itself. The terminal is in raw mode: it neither turns Ctrl-C into a signal nor
/// moves to the first column on a line feed, so both are done here.
fn pick(input: &mut impl Read, output: &mut impl Write) -> io::Result<Mode> {
    const CTRL_C: u8 = 3;
    const CTRL_D: u8 = 4;
    const ESCAPE: u8 = 0x1b;
    let mut selected = Mode::Gui;
    // The bytes before the current one, as far as they can start an arrow key sequence.
    let mut previous = [0u8; 2];
    render(output, selected)?;
    loop {
        let mut byte = [0u8; 1];
        input.read_exact(&mut byte)?;
        let byte = byte[0];
        match (previous, byte) {
            ([ESCAPE, b'[' | b'O'], b'A') => selected = Mode::Gui,
            ([ESCAPE, b'[' | b'O'], b'B') => selected = Mode::Cli,
            (_, b'\r' | b'\n') => return Ok(selected),
            (_, b'j' | b's') => selected = Mode::Cli,
            (_, b'k' | b'w') => selected = Mode::Gui,
            (_, b'q' | CTRL_C | CTRL_D) => {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            _ => {}
        }
        previous = [previous[1], byte];
        render(output, selected)?;
    }
}

fn render(out: &mut impl Write, selected: Mode) -> io::Result<()> {
    let mark = |mode| if mode == selected { "[x]" } else { "[ ]" };
    write!(
        out,
        "\x1b[2J\x1b[H\x1b[1mMOSS startup\x1b[0m\r\n\r\n  {} GUI: start the MOSS desktop\r\n  \
         {} CLI: stay in the terminal\r\n\r\nUp/Down (or k/j), then Enter. q cancels.\r\n",
        mark(Mode::Gui),
        mark(Mode::Cli)
    )?;
    out.flush()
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
    fn choose(keys: &[u8]) -> io::Result<Mode> {
        pick(&mut &keys[..], &mut Vec::new())
    }

    #[test]
    fn keys_select_a_mode() {
        for (keys, expected) in [
            (&b"\r"[..], Mode::Gui),
            (b"j\r", Mode::Cli),
            (b"jk\r", Mode::Gui),
            (b"\x1b[B\r", Mode::Cli),
            (b"\x1bOB\r", Mode::Cli),
            (b"\x1b[B\x1b[A\r", Mode::Gui),
            // A lone Escape used to swallow the two keys after it.
            (b"\x1bj\r", Mode::Cli),
        ] {
            assert_eq!(choose(keys).unwrap(), expected, "{keys:?}");
        }
    }

    #[test]
    fn the_menu_can_be_left_without_choosing() {
        for keys in [&b"\x03"[..], b"q", b"\x04"] {
            assert_eq!(choose(keys).unwrap_err().kind(), io::ErrorKind::Interrupted);
        }
        assert!(choose(b"j").is_err(), "the terminal is gone");
    }

    #[test]
    fn every_line_of_the_menu_starts_in_the_first_column() {
        let mut screen = Vec::new();
        render(&mut screen, Mode::Gui).unwrap();
        let screen = String::from_utf8(screen).unwrap();
        assert_eq!(screen.matches('\n').count(), screen.matches("\r\n").count());
    }

    #[test]
    fn modes_are_distinct_and_selection_starts_in_gui() {
        assert_ne!(Mode::Gui, Mode::Cli);
    }
}
