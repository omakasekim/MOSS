//! Desktop entry files, as far as starting applications needs them.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Far larger than any real desktop entry.
const MAX_FILE_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Program and arguments, never empty.
    pub command: Vec<String>,
    pub dir: Option<PathBuf>,
    /// Whether the program needs a terminal to run in.
    pub terminal: bool,
}

/// The visible applications of all folders by name. An entry in an earlier folder replaces
/// one with the same file name in a later folder, which is also how a user hides one.
pub fn load(dirs: &[PathBuf]) -> Vec<Entry> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in dirs {
        collect(dir, "", 0, &mut files);
    }
    let mut entries: Vec<Entry> = files
        .values()
        .filter(|path| fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES))
        .filter_map(|path| parse(&fs::read_to_string(path).ok()?, &desktop))
        .collect();
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries
}

/// Finds desktop files. Folders become part of the id: `kde/x.desktop` is `kde-x.desktop`.
fn collect(dir: &Path, prefix: &str, depth: u32, files: &mut BTreeMap<String, PathBuf>) {
    let Ok(listing) = fs::read_dir(dir) else {
        return;
    };
    for item in listing.flatten() {
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        let path = item.path();
        let id = format!("{prefix}{name}");
        if name.ends_with(".desktop") {
            files.entry(id).or_insert(path);
        } else if depth < 4 && path.is_dir() {
            collect(&path, &format!("{id}-"), depth + 1, files);
        }
    }
}

/// Reads one file. Returns nothing for entries that are hidden, not applications, broken, meant
/// for other desktops than these, or whose program is not installed.
fn parse(text: &str, desktop: &str) -> Option<Entry> {
    let mut values = BTreeMap::new();
    let mut in_group = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
        } else if in_group && !line.starts_with('#') {
            if let Some((key, value)) = line.split_once('=') {
                values.entry(key.trim_end()).or_insert(value.trim_start());
            }
        }
    }
    let is_true = |key: &str| values.get(key) == Some(&"true");
    if values.get("Type") != Some(&"Application") || is_true("NoDisplay") || is_true("Hidden") {
        return None;
    }
    let names_this_desktop = |key: &str| {
        let listed = values.get(key)?.split(';').filter(|name| !name.is_empty());
        let ours: Vec<&str> = desktop.split(':').collect();
        Some(listed.into_iter().any(|name| ours.contains(&name)))
    };
    if names_this_desktop("OnlyShowIn") == Some(false)
        || names_this_desktop("NotShowIn") == Some(true)
    {
        return None;
    }
    let text_value = |key: &str| Some(unescape(values.get(key)?)).filter(|v| !v.is_empty());
    // The name is printed on a terminal, where control characters would be commands.
    let name = text_value("Name")?.replace(char::is_control, " ");
    let command = split_exec(&unescape(values.get("Exec")?), &name)?;
    if let Some(program) = text_value("TryExec") {
        if !is_installed(&program) {
            return None;
        }
    }
    Some(Entry {
        name,
        command,
        dir: text_value("Path").map(PathBuf::from),
        terminal: is_true("Terminal"),
    })
}

fn is_installed(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            // Not an escape of this level: it belongs to the quoting rules of `Exec`.
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

/// Splits an `Exec` value into arguments. No shell is involved. Field codes for files are
/// left out, since nothing is being opened.
fn split_exec(exec: &str, name: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                current.get_or_insert_default();
            }
            '\\' if quoted => current.get_or_insert_default().push(chars.next()?),
            c if c.is_whitespace() && !quoted => args.extend(current.take()),
            '%' if !quoted => match chars.next()? {
                '%' => current.get_or_insert_default().push('%'),
                'c' => current.get_or_insert_default().push_str(name),
                _ => {}
            },
            c => current.get_or_insert_default().push(c),
        }
    }
    args.extend(current);
    let usable = !quoted && args.first().is_some_and(|program| !program.is_empty());
    usable.then_some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exec(value: &str) -> Option<Vec<String>> {
        split_exec(&unescape(value), "My App")
    }

    #[test]
    fn exec_lines_are_split_without_a_shell() {
        let args = |expected: &[&str]| Some(expected.iter().map(|a| a.to_string()).collect());
        assert_eq!(exec("firefox %u"), args(&["firefox"]));
        assert_eq!(
            exec("app --name %c 100%%"),
            args(&["app", "--name", "My App", "100%"])
        );
        assert_eq!(
            exec(r#""/opt/My App/run" --x="a b" ;rm"#),
            args(&["/opt/My App/run", "--x=a b", ";rm"])
        );
        // Within quotes, a backslash is escaped once for the file and once for the quoting.
        assert_eq!(
            exec(r#"sh -c "echo \\$HOME""#),
            args(&["sh", "-c", "echo $HOME"])
        );
        assert_eq!(exec(r#"app """#), args(&["app", ""]));
        for broken in ["", "  ", "%f", r#""open"#, "app %", r#""" x"#] {
            assert_eq!(exec(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn only_visible_applications_are_listed() {
        let entry = |extra: &str| {
            let text = format!(
                "# comment\n[Desktop Entry]\nType=Application\nName=App\nExec=app\n{extra}\n\
                 [Desktop Action new]\nName=Other\nExec=other\n"
            );
            parse(&text, "MOSS:wlroots")
        };
        let plain = entry("").unwrap();
        assert_eq!(
            (plain.name.as_str(), &plain.command[..]),
            ("App", &["app".to_string()][..])
        );
        assert!(!plain.terminal);
        assert!(entry("Terminal=true").unwrap().terminal);
        assert_eq!(entry("Path=/srv").unwrap().dir, Some("/srv".into()));
        assert!(entry("TryExec=sh").is_some());
        for shown in [
            "OnlyShowIn=GNOME;MOSS;",
            "NotShowIn=KDE;GNOME",
            "NotShowIn=",
        ] {
            assert!(entry(shown).is_some(), "{shown}");
        }
        for hidden in [
            "NoDisplay=true",
            "Hidden=true",
            "TryExec=/no/such/program",
            "OnlyShowIn=GNOME;KDE;",
            "OnlyShowIn=",
            "NotShowIn=KDE;MOSS",
        ] {
            assert_eq!(entry(hidden), None, "{hidden}");
        }
        assert_eq!(
            parse("[Desktop Entry]\nType=Link\nName=A\nExec=a\n", ""),
            None
        );
        assert_eq!(parse("no entry at all", ""), None);
        let hostile = "[Desktop Entry]\nType=Application\nName=A\u{1b}[2J\nExec=a\n";
        assert_eq!(parse(hostile, "").unwrap().name, "A [2J");
    }

    #[test]
    fn the_users_folder_comes_first() {
        let root = std::env::temp_dir().join(format!("moss-launch-{}", std::process::id()));
        let (own, shared) = (root.join("own"), root.join("shared"));
        fs::create_dir_all(own.join("kde")).unwrap();
        fs::create_dir_all(&shared).unwrap();
        let write = |path: PathBuf, name: &str, extra: &str| {
            let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=a\n{extra}");
            fs::write(path, text).unwrap();
        };
        write(shared.join("a.desktop"), "Shared A", "");
        write(shared.join("b.desktop"), "Shared B", "");
        write(shared.join("kde-c.desktop"), "Shared C", "");
        write(shared.join("notes.txt"), "Not an entry", "");
        write(own.join("a.desktop"), "own A", "");
        write(own.join("b.desktop"), "Own B", "Hidden=true\n");
        write(own.join("kde/c.desktop"), "Own C", "");
        // A loop of links must end.
        std::os::unix::fs::symlink(&own, own.join("loop")).unwrap();
        let dirs = [root.join("missing"), own, shared];
        let mut names: Vec<String> = load(&dirs).into_iter().map(|e| e.name).collect();
        names.dedup();
        assert_eq!(names, ["own A", "Own C"]);
        fs::remove_dir_all(root).unwrap();
    }
}
