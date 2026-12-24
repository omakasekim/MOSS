use moss_ipc::{
    read_frame, socket_path, write_frame, Command, Direction, EventKind, Layout, Query, Reply,
    Request, RequestFrame, ResponseFrame, PROTOCOL_VERSION,
};
use std::env;
use std::error::Error;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

struct Options {
    socket: Option<PathBuf>,
    json: bool,
    request: Request,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut i = 0;
    let mut socket = None;
    let mut json = false;
    let mut rest = Vec::new();
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--socket" => {
                let value = args.get(i + 1).ok_or("--socket requires a path")?;
                socket = Some(PathBuf::from(value));
                i += 2;
            }
            arg if arg.starts_with("--socket=") => {
                let value = &arg[9..];
                if value.is_empty() {
                    return Err("--socket requires a path".into());
                }
                socket = Some(PathBuf::from(value));
                i += 1;
            }
            _ => {
                rest.extend_from_slice(&args[i..]);
                break;
            }
        }
    }
    let request = parse_request(&rest)?;
    Ok(Options {
        socket,
        json,
        request,
    })
}

fn parse_request(words: &[String]) -> Result<Request, String> {
    let cmd = words.first().ok_or_else(usage)?;
    if cmd == "privacy" {
        if words.len() == 2 && words[1] == "status" {
            return Ok(Request::Query(Query::GetPrivacyStatus));
        }
        return Err(format!("use `mossctl privacy status`\n{}", usage()));
    }
    let arg = |index: usize, name: &str| -> Result<&str, String> {
        words
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| format!("missing {name}\n{}", usage()))
    };
    let direction = |value: &str| match value.to_ascii_lowercase().as_str() {
        "left" | "l" => Ok(Direction::Left),
        "right" | "r" => Ok(Direction::Right),
        "up" | "u" => Ok(Direction::Up),
        "down" | "d" => Ok(Direction::Down),
        _ => Err(format!(
            "invalid direction '{value}'; use left, right, up, or down"
        )),
    };
    let operands = match cmd.as_str() {
        "spawn" => usize::MAX,
        "gaps" => 2,
        "focus" | "move" | "workspace" | "move-to-workspace" | "layout" | "subscribe" => 1,
        _ => 0,
    };
    if let Some(extra) = words.get(operands.saturating_add(1)) {
        return Err(format!("unexpected argument '{extra}' after '{cmd}'"));
    }
    let command = match cmd.as_str() {
        "focus" => Command::FocusDirection(direction(arg(1, "direction")?)?),
        "move" => Command::MoveWindow(direction(arg(1, "direction")?)?),
        "workspace" => Command::SwitchWorkspace(workspace(arg(1, "workspace")?)?),
        "move-to-workspace" => Command::MoveToWorkspace(workspace(arg(1, "workspace")?)?),
        "toggle-floating" => Command::ToggleFloating,
        "gaps" => Command::SetGaps {
            inner: number(arg(1, "inner gap")?, "inner gap")?,
            outer: number(arg(2, "outer gap")?, "outer gap")?,
        },
        "layout" => Command::SetLayout(match arg(1, "layout")?.to_ascii_lowercase().as_str() {
            "bsp" | "dwindle" => Layout::Bsp,
            "master-stack" | "master_stack" => Layout::MasterStack,
            "floating" => Layout::Floating,
            "monocle" => Layout::Monocle,
            value => {
                return Err(format!(
                    "unknown layout '{value}'; use bsp, master-stack, floating, or monocle"
                ))
            }
        }),
        "spawn" => {
            if words.len() < 2 {
                return Err(format!("spawn requires a command\n{}", usage()));
            }
            Command::Spawn(words[1..].join(" "))
        }
        "kill-active" => Command::KillActive,
        "reload-config" => Command::ReloadConfig,
        "quit" => Command::Quit,
        "workspaces" => return Ok(Request::Query(Query::GetWorkspaces)),
        "windows" => return Ok(Request::Query(Query::GetWindows)),
        "active-window" => return Ok(Request::Query(Query::GetActiveWindow)),
        "outputs" => return Ok(Request::Query(Query::GetOutputs)),
        "version" => return Ok(Request::Query(Query::GetVersion)),
        "privacy-status" => return Ok(Request::Query(Query::GetPrivacyStatus)),
        "subscribe" => {
            let events = if words.len() < 2 {
                vec![
                    EventKind::WorkspaceChanged,
                    EventKind::WindowFocused,
                    EventKind::WindowOpened,
                    EventKind::WindowClosed,
                    EventKind::ConfigReloaded,
                ]
            } else {
                words[1]
                    .split(',')
                    .map(parse_event)
                    .collect::<Result<Vec<_>, _>>()?
            };
            return Ok(Request::Subscribe { events });
        }
        _ => return Err(format!("unknown command '{cmd}'\n{}", usage())),
    };
    Ok(Request::Command(command))
}

fn parse_event(value: &str) -> Result<EventKind, String> {
    match value.to_ascii_lowercase().as_str() {
        "workspace-changed" | "workspace_changed" => Ok(EventKind::WorkspaceChanged),
        "window-focused" | "window_focused" => Ok(EventKind::WindowFocused),
        "window-opened" | "window_opened" => Ok(EventKind::WindowOpened),
        "window-closed" | "window_closed" => Ok(EventKind::WindowClosed),
        "config-reloaded" | "config_reloaded" => Ok(EventKind::ConfigReloaded),
        _ => Err(format!("unknown event '{value}'")),
    }
}

fn number(value: &str, name: &str) -> Result<u32, String> {
    value
        .parse()
        .map_err(|_| format!("{name} must be an unsigned integer"))
}

fn workspace(value: &str) -> Result<u8, String> {
    let n: u8 = value
        .parse()
        .map_err(|_| "workspace must be a number from 1 to 9".to_string())?;
    if !(1..=9).contains(&n) {
        return Err("workspace must be a number from 1 to 9".into());
    }
    Ok(n)
}

fn usage() -> String {
    "Usage: mossctl [--socket PATH] [--json] COMMAND\n\
Commands:\n\
  focus DIR | move DIR                 Focus/move window (left/right/up/down)\n\
  workspace N | move-to-workspace N    Switch/move window to workspace 1..9\n\
  toggle-floating | layout MODE        MODE: bsp, master-stack, floating, monocle\n\
  gaps INNER OUTER                     Gaps between and around windows, in pixels\n\
  spawn COMMAND...                     Run a command line in the compositor's session\n\
  kill-active | reload-config | quit\n\
  workspaces | windows | active-window | outputs | version\n\
  privacy status                        Show sanitized coarse privacy state\n\
  subscribe [EVENT,...]                Stream compositor events\n\
Global options: --json, --socket PATH"
        .into()
}

fn main() {
    if let Err(error) = run() {
        let io_error = error.downcast_ref::<std::io::Error>();
        if io_error.is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) {
            // The reader of the output has seen enough, like `head` in a pipeline.
            return;
        }
        eprintln!("mossctl: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(
        args.first().map(String::as_str),
        Some("help" | "--help" | "-h")
    ) {
        println!("{}", usage());
        return Ok(());
    }
    let options = parse_options(&args)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let path = options.socket.unwrap_or_else(socket_path);
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    write_frame(&mut stream, &RequestFrame::new(1, options.request.clone()))
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let response: ResponseFrame =
        read_frame(&mut reader)?.ok_or("compositor closed the socket without a response")?;
    validate_response(&response, 1)?;
    print_reply(&response, options.json)?;

    if matches!(options.request, Request::Subscribe { .. }) {
        loop {
            let next: Option<ResponseFrame> = read_frame(&mut reader)?;
            let Some(frame) = next else {
                break;
            };
            validate_response(&frame, 1)?;
            print_reply(&frame, options.json)?;
        }
    }
    Ok(())
}

fn validate_response(response: &ResponseFrame, expected_id: u64) -> Result<(), Box<dyn Error>> {
    if response.version != PROTOCOL_VERSION {
        return Err(format!(
            "protocol version mismatch: server {}, client {}",
            response.version, PROTOCOL_VERSION
        )
        .into());
    }
    if response.id != expected_id {
        return Err(format!(
            "response id mismatch: expected {expected_id}, got {}",
            response.id
        )
        .into());
    }
    Ok(())
}

fn print_reply(response: &ResponseFrame, json: bool) -> Result<(), Box<dyn Error>> {
    let text = match &response.reply {
        Reply::Error { code, message } => return Err(format!("{code}: {message}").into()),
        reply if json => serde_json::to_string(reply)?,
        Reply::Ok => "ok".to_owned(),
        Reply::Data(data) => serde_json::to_string_pretty(data)?,
        Reply::Event(event) => serde_json::to_string(event)?,
    };
    let mut stdout = std::io::stdout();
    writeln!(stdout, "{text}")?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(input: &str) -> Vec<String> {
        input.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn parses_all_query_and_control_shapes() {
        assert_eq!(
            parse_request(&words("privacy status")).unwrap(),
            Request::Query(Query::GetPrivacyStatus)
        );
        assert_eq!(
            parse_request(&words("focus left")).unwrap(),
            Request::Command(Command::FocusDirection(Direction::Left))
        );
        assert_eq!(
            parse_request(&words("workspace 9")).unwrap(),
            Request::Command(Command::SwitchWorkspace(9))
        );
        assert_eq!(
            parse_request(&words("gaps 3 8")).unwrap(),
            Request::Command(Command::SetGaps { inner: 3, outer: 8 })
        );
        assert_eq!(
            parse_request(&words("layout master-stack")).unwrap(),
            Request::Command(Command::SetLayout(Layout::MasterStack))
        );
        assert_eq!(
            parse_request(&words("version")).unwrap(),
            Request::Query(Query::GetVersion)
        );
    }

    #[test]
    fn rejects_bad_arguments_and_parses_global_options() {
        assert!(parse_request(&words("workspace 0")).is_err());
        assert!(parse_request(&words("focus diagonal")).is_err());
        assert!(parse_request(&words("gaps x 2")).is_err());
        // `quit` used to run whatever came after it.
        for extra in [
            "quit --help",
            "workspace 1 2",
            "gaps 1 2 3",
            "windows --json",
        ] {
            assert!(parse_request(&words(extra)).is_err(), "{extra}");
        }
        assert_eq!(
            parse_request(&words("spawn foot -e top")).unwrap(),
            Request::Command(Command::Spawn("foot -e top".into()))
        );
        let options = parse_options(&words("--json --socket /tmp/moss.sock quit")).unwrap();
        assert!(options.json);
        assert_eq!(options.socket.unwrap(), PathBuf::from("/tmp/moss.sock"));
        assert_eq!(options.request, Request::Command(Command::Quit));
    }
}
