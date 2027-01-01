mod backend;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod bindings;
mod config;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod cursor;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod grabs;
mod handlers;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod input;
pub mod ipc_server;
mod layout;
mod privacy;
mod process;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod render;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod screenshot;
pub mod startup;
pub mod state;

use config::{Config, LaunchMode};
use startup::Mode;
use std::error::Error;
use std::process::Command;

fn main() {
    if let Err(error) = run() {
        eprintln!("moss: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(explicit) = parse_args(&args)? else {
        println!("Usage: moss [--mode=gui|cli]\n\nWithout --mode, the configured launch_mode is used (choose shows the interactive picker).\nCLI mode starts a shell; GUI mode starts the Smithay backend.");
        return Ok(());
    };
    let config = Config::load()?;
    let mode = match explicit {
        Some(mode) => mode,
        None => match config.general.launch_mode {
            LaunchMode::Gui => Mode::Gui,
            LaunchMode::Cli => Mode::Cli,
            LaunchMode::Choose => startup::choose_mode()?,
        },
    };
    match mode {
        Mode::Gui => backend::run_gui(&config),
        Mode::Cli => run_cli(&config.general.cli_shell),
    }
}

/// The mode asked for, if any. `None` instead of a result asks for the help text.
fn parse_args(args: &[String]) -> Result<Option<Option<Mode>>, String> {
    let mut mode = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = match arg.as_str() {
            "--help" | "-h" => return Ok(None),
            "--mode" => args.next().map(String::as_str).unwrap_or_default(),
            other => other
                .strip_prefix("--mode=")
                .ok_or_else(|| format!("unknown argument '{other}'; see moss --help"))?,
        };
        mode = Some(match value {
            "gui" => Mode::Gui,
            "cli" => Mode::Cli,
            other => {
                return Err(format!(
                    "unknown mode '{other}'; use --mode=gui or --mode=cli"
                ))
            }
        });
    }
    Ok(Some(mode))
}

fn run_cli(configured_shell: &str) -> Result<(), Box<dyn Error>> {
    let shell = if configured_shell.is_empty() {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
    } else {
        configured_shell.to_owned()
    };
    let status = Command::new(&shell)
        .status()
        .map_err(|e| format!("could not start CLI shell '{shell}': {e}"))?;
    if !status.success() {
        return Err(format!("CLI shell exited with {status}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_checked() {
        let parse =
            |args: &[&str]| parse_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert_eq!(parse(&[]), Ok(Some(None)));
        assert_eq!(parse(&["--mode=cli"]), Ok(Some(Some(Mode::Cli))));
        assert_eq!(parse(&["--mode", "gui"]), Ok(Some(Some(Mode::Gui))));
        assert_eq!(parse(&["-h"]), Ok(None));
        // These used to be ignored, so the picker came up instead.
        for bad in [&["--mod=gui"][..], &["gui"], &["--mode"], &["--mode=x"]] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
