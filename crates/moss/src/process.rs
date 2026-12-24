//! Starting the programs a user asks for.

use std::io;
use std::process::Command;

/// Runs `command` through a login shell.
pub fn spawn_shell(command: &str) -> io::Result<()> {
    spawn(Command::new("/bin/sh").arg("-lc").arg(command))
}

/// Starts a program and collects its exit status in the background. Without that, every
/// program closed during a session would stay in the process table as a zombie.
pub fn spawn(command: &mut Command) -> io::Result<()> {
    let mut child = command.spawn()?;
    std::thread::Builder::new()
        .name("reaper".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

/// Opens the configured terminal, or the first common one that is installed.
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
fn spawn_terminal(configured: &str) {
    let mut candidates = Vec::new();
    if !configured.trim().is_empty() {
        candidates.push(configured.trim());
    }
    for fallback in ["foot", "alacritty", "xterm"] {
        if !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
    }
    for candidate in candidates {
        let mut parts = candidate.split_whitespace();
        let Some(program) = parts.next() else {
            continue;
        };
        match spawn(Command::new(program).args(parts)) {
            Ok(()) => return,
            Err(error) => eprintln!("moss: could not start terminal '{program}': {error}"),
        }
    }
    eprintln!("moss: no terminal found (tried configured terminal, foot, alacritty, xterm)");
}

/// Starts what a session begins with: a terminal and the configured startup commands.
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub fn spawn_startup(config: &crate::config::Config) {
    spawn_terminal(&config.general.terminal);
    for command in &config.startup.commands {
        if let Err(error) = spawn_shell(command) {
            eprintln!("moss: could not start '{command}': {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn finished_programs_do_not_stay_as_zombies() {
        // The program records its own process id, which must disappear once it has ended.
        let path = std::env::temp_dir().join(format!("moss-reap-{}", std::process::id()));
        spawn_shell(&format!("echo $$ > '{}'", path.display())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let pid = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok());
            // SAFETY: signal 0 only asks whether the process exists.
            if pid.is_some_and(|pid| unsafe { libc::kill(pid, 0) } != 0) {
                break;
            }
            assert!(Instant::now() < deadline, "process {pid:?} was not reaped");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_file(path).unwrap();
    }
}
