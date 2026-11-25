mod backend;
mod config;
mod handlers;
pub mod ipc_server;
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
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("Usage: moss [--mode=gui|cli]\n\nWithout --mode, the configured launch_mode is used (choose shows the interactive picker).\nCLI mode starts a shell; GUI mode starts the Smithay backend.");
        return Ok(());
    }
    let config = Config::load()?;
    let explicit = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--mode=").map(str::to_owned));
    let mode = match explicit.as_deref() {
        Some("gui") => Mode::Gui,
        Some("cli") => Mode::Cli,
        Some(other) => {
            return Err(format!("unknown mode '{other}'; use --mode=gui or --mode=cli").into())
        }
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
