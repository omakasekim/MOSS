//! Application launcher for MOSS: lists the installed desktop entries, narrows them down as
//! asked, and starts one.
//!
//! It works in a terminal. Started without one, as the compositor's launcher keybinding
//! does, it first opens a terminal and runs itself in there.

mod entry;

use entry::Entry;
use std::error::Error;
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const SHOWN: usize = 20;
const USAGE: &str = "Usage: moss-launch [--list]\n\
Pick an installed application and start it. --list prints the names and exits.";

fn main() {
    if let Err(error) = run() {
        eprintln!("moss-launch: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let list = match args[..] {
        [] => false,
        ["--list"] => true,
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => return Err(USAGE.into()),
    };
    if list {
        let mut out = io::stdout().lock();
        for entry in entry::load(&application_dirs()) {
            writeln!(out, "{}", entry.name)?;
        }
        return Ok(());
    }
    if !io::stdin().is_terminal() {
        return open_in_terminal();
    }
    let entries = entry::load(&application_dirs());
    if entries.is_empty() {
        return Err("no applications found in the desktop entry folders".into());
    }
    match choose(&entries, &mut io::stdin().lock(), &mut io::stdout().lock())? {
        Some(entry) => start(entry),
        None => Ok(()),
    }
}

/// The `applications` folders, the user's own first, as the XDG base directories define them.
fn application_dirs() -> Vec<PathBuf> {
    let absolute = |path: &PathBuf| path.is_absolute();
    let own = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(absolute)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    let shared = std::env::var_os("XDG_DATA_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    own.into_iter()
        .chain(std::env::split_paths(&shared).filter(absolute))
        .map(|dir| dir.join("applications"))
        .collect()
}

/// Lets the user narrow the list down with text and pick a number from it. Returns nothing
/// when they leave without a choice.
fn choose<'a>(
    entries: &'a [Entry],
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<Option<&'a Entry>> {
    let mut shown: Vec<&Entry> = entries.iter().collect();
    loop {
        for (i, entry) in shown.iter().take(SHOWN).enumerate() {
            writeln!(output, "{:>3}  {}", i + 1, entry.name)?;
        }
        if shown.len() > SHOWN {
            writeln!(output, "     and {} more", shown.len() - SHOWN)?;
        }
        write!(output, "Text to search, number to start, empty to leave: ")?;
        output.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let wanted = line.trim();
        if wanted.is_empty() {
            return Ok(None);
        }
        if let Ok(number) = wanted.parse::<usize>() {
            // Only what is on the screen can be picked by its number.
            if let Some(entry) = (1..=SHOWN)
                .contains(&number)
                .then(|| shown.get(number - 1))
                .flatten()
            {
                return Ok(Some(entry));
            }
        }
        let wanted = wanted.to_lowercase();
        let matches: Vec<&Entry> = entries
            .iter()
            .filter(|entry| entry.name.to_lowercase().contains(&wanted))
            .collect();
        match matches[..] {
            [] => writeln!(output, "Nothing matches.")?,
            [only] => return Ok(Some(only)),
            _ => shown = matches,
        }
    }
}

fn start(entry: &Entry) -> Result<(), Box<dyn Error>> {
    let mut command = Command::new(&entry.command[0]);
    command.args(&entry.command[1..]);
    if let Some(dir) = &entry.dir {
        command.current_dir(dir);
    }
    let failed = |error: io::Error| format!("could not start {}: {error}", entry.name);
    if entry.terminal {
        // It takes over this terminal. `exec` only returns if it fails.
        return Err(failed(command.exec()).into());
    }
    // A process group and no terminal of its own, so that closing this terminal does not
    // take the application with it.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(failed)?;
    Ok(())
}

fn open_in_terminal() -> Result<(), Box<dyn Error>> {
    // The new terminal must not end up here again, should it have no terminal either.
    const MARKER: &str = "MOSS_LAUNCH_IN_TERMINAL";
    if std::env::var_os(MARKER).is_some() {
        return Err("standard input is not a terminal".into());
    }
    let own_path = std::env::current_exe()?;
    let preferred = std::env::var("TERMINAL").ok();
    let candidates = preferred.as_deref().into_iter();
    for terminal in candidates.chain(["foot", "alacritty", "xterm"]) {
        let error = Command::new(terminal)
            .args(window_options(terminal))
            .arg("-e")
            .arg(&own_path)
            .env(MARKER, "1")
            .exec();
        if error.kind() != io::ErrorKind::NotFound {
            return Err(format!("could not start {terminal}: {error}").into());
        }
    }
    Err("no terminal found (tried $TERMINAL, foot, alacritty, xterm)".into())
}

/// Options that give the window a name of its own, by which MOSS knows to let it float, and a
/// size that fits the list.
fn window_options(terminal: &str) -> &'static [&'static str] {
    let program = terminal.rsplit('/').next().unwrap_or(terminal);
    match program {
        "foot" | "footclient" => &["--app-id=moss-launch", "--window-size-chars=64x24"],
        "alacritty" => &[
            "--class=moss-launch",
            "--option=window.dimensions={columns=64,lines=24}",
        ],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(names: &[&str]) -> Vec<Entry> {
        let entry = |name: &&str| Entry {
            name: name.to_string(),
            command: vec!["true".into()],
            dir: None,
            terminal: false,
        };
        names.iter().map(entry).collect()
    }

    fn pick(names: &[&str], typed: &str) -> Option<String> {
        let entries = entries(names);
        choose(&entries, &mut typed.as_bytes(), &mut Vec::new())
            .unwrap()
            .map(|entry| entry.name.clone())
    }

    #[test]
    fn numbers_text_and_leaving() {
        let names = ["Editor", "Files", "Film Player", "7zip"];
        assert_eq!(pick(&names, "2\n").as_deref(), Some("Files"));
        assert_eq!(pick(&names, "EDIT\n").as_deref(), Some("Editor"));
        // After a search, the numbers are those of the narrowed list.
        assert_eq!(pick(&names, "fil\n2\n").as_deref(), Some("Film Player"));
        // A number that is not in the list is a search.
        assert_eq!(pick(&names, "7\n").as_deref(), Some("7zip"));
        assert_eq!(pick(&names, "nothing\nedit\n").as_deref(), Some("Editor"));
        assert_eq!(pick(&names, "\n"), None);
        assert_eq!(pick(&names, ""), None);
        assert_eq!(pick(&names, "0\n"), None);
    }

    #[test]
    fn only_visible_entries_have_a_number() {
        let names: Vec<String> = (0..30).map(|i| format!("App {i:02}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        assert_eq!(pick(&names, "20\n").as_deref(), Some("App 19"));
        // 25 is not shown, so it is a search with one result.
        assert_eq!(pick(&names, "25\n").as_deref(), Some("App 25"));
    }
}
