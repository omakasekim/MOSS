use moss_ipc::{
    parse_command, read_frame, socket_path, write_frame, Command, EventKind, Query, Reply, Request,
    RequestFrame, ResponseFrame, COMMAND_HELP, PROTOCOL_VERSION,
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
    if cmd == "subscribe" {
        if let Some(extra) = words.get(2) {
            return Err(format!("unexpected argument '{extra}' after '{cmd}'"));
        }
        let events = match words.get(1) {
            None => ALL_EVENTS.map(|(_, kind)| kind).to_vec(),
            Some(names) => names
                .split(',')
                .map(parse_event)
                .collect::<Result<Vec<_>, _>>()?,
        };
        return Ok(Request::Subscribe { events });
    }
    let query = match cmd.as_str() {
        "workspaces" => Some(Query::GetWorkspaces),
        "windows" => Some(Query::GetWindows),
        "active-window" => Some(Query::GetActiveWindow),
        "outputs" => Some(Query::GetOutputs),
        "version" => Some(Query::GetVersion),
        "privacy-status" => Some(Query::GetPrivacyStatus),
        _ => None,
    };
    if let Some(query) = query {
        return match words.get(1) {
            Some(extra) => Err(format!("unexpected argument '{extra}' after '{cmd}'")),
            None => Ok(Request::Query(query)),
        };
    }
    let command = parse_command(words).map_err(|error| format!("{error}\n{}", usage()))?;
    Ok(Request::Command(match command {
        // The compositor runs in another folder, so it is told the whole path.
        Command::Screenshot { path: Some(path) } => Command::Screenshot {
            path: Some(absolute(&path)?),
        },
        command => command,
    }))
}

fn absolute(path: &str) -> Result<String, String> {
    std::path::absolute(path)
        .map_err(|error| format!("{path}: {error}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("{path}: the folder's name is not valid UTF-8"))
}

const ALL_EVENTS: [(&str, EventKind); 8] = [
    ("workspace-changed", EventKind::WorkspaceChanged),
    ("window-focused", EventKind::WindowFocused),
    ("window-opened", EventKind::WindowOpened),
    ("window-closed", EventKind::WindowClosed),
    ("config-reloaded", EventKind::ConfigReloaded),
    ("window-urgent", EventKind::WindowUrgent),
    ("outputs-changed", EventKind::OutputsChanged),
    ("lock-changed", EventKind::LockChanged),
];

fn parse_event(value: &str) -> Result<EventKind, String> {
    let wanted = value.to_ascii_lowercase().replace('_', "-");
    ALL_EVENTS
        .iter()
        .find(|(name, _)| *name == wanted)
        .map(|(_, kind)| kind.clone())
        .ok_or_else(|| {
            let names = ALL_EVENTS.map(|(name, _)| name).join(", ");
            format!("unknown event '{value}'; use {names}")
        })
}

fn usage() -> String {
    format!(
        "Usage: mossctl [--socket PATH] [--json] COMMAND\n\
Commands:\n\
{COMMAND_HELP}\n\
  workspaces | windows | active-window | outputs | version\n\
  privacy status                       Show sanitized coarse privacy state\n\
  subscribe [EVENT,...]                Stream compositor events\n\
Global options: --json, --socket PATH"
    )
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
    use moss_ipc::{Direction, Layout};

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
    fn events_are_known_by_name() {
        let Request::Subscribe { events } = parse_request(&words("subscribe")).unwrap() else {
            panic!("expected a subscription");
        };
        assert_eq!(events.len(), ALL_EVENTS.len());
        assert_eq!(
            parse_request(&words("subscribe lock-changed,window_urgent")).unwrap(),
            Request::Subscribe {
                events: vec![EventKind::LockChanged, EventKind::WindowUrgent]
            }
        );
        assert!(parse_request(&words("subscribe everything")).is_err());
        assert!(parse_request(&words("subscribe lock-changed extra")).is_err());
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
        assert_eq!(
            parse_request(&words("screenshot /tmp/x/a.png")).unwrap(),
            Request::Command(Command::Screenshot {
                path: Some("/tmp/x/a.png".into())
            })
        );
        let Request::Command(Command::Screenshot { path: Some(path) }) =
            parse_request(&words("screenshot a.png")).unwrap()
        else {
            panic!("expected a screenshot with a path");
        };
        assert!(path.starts_with('/') && path.ends_with("/a.png"), "{path}");
        let options = parse_options(&words("--json --socket /tmp/moss.sock quit")).unwrap();
        assert!(options.json);
        assert_eq!(options.socket.unwrap(), PathBuf::from("/tmp/moss.sock"));
        assert_eq!(options.request, Request::Command(Command::Quit));
    }
}
