use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use lens_hub::discovery::DEFAULT_HUB_PORT;
use lens_hub::mcp::{McpCliOptions, run_stdio_server};
use lens_hub::{HubClient, HubConfig, HubError, HubServer};
use lenscore::MessageRole;
use serde::Serialize;

#[derive(Default)]
struct ConnectionArgs {
    url: Option<String>,
    token: Option<String>,
    dir: Option<PathBuf>,
}

impl ConnectionArgs {
    fn from_env_defaults() -> Self {
        Self {
            url: std::env::var("LENS_HUB_URL").ok().filter(|s| !s.is_empty()),
            token: std::env::var("LENS_HUB_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            dir: None,
        }
    }

    fn build_client(&self) -> Result<HubClient, HubError> {
        match (&self.url, &self.token) {
            (Some(url), Some(token)) => Ok(HubClient::new(url.clone(), token.clone())),
            _ => {
                let mut desc = lens_hub::discover_hub(self.dir.as_deref())?;
                if let Some(url) = &self.url {
                    let token = self.token.clone().unwrap_or(desc.token);
                    return Ok(HubClient::new(url.clone(), token));
                }
                if let Some(token) = &self.token {
                    desc.token = token.clone();
                }
                Ok(HubClient::from_descriptor(&desc))
            }
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SelectedOutput {
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_target: Option<lenscore::TargetDescriptor>,
    picker_enabled: bool,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    match dispatch(&args[0], &args[1..]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let payload = serde_json::json!({
                "error": err.to_string(),
                "code": err.error_code(),
            });
            let _ = writeln!(io::stderr(), "{payload}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cmd: &str, args: &[String]) -> Result<(), HubError> {
    match cmd {
        "hub" => cmd_hub(args),
        "sessions" => cmd_sessions(args),
        "selected" => cmd_selected(args),
        "picker" => cmd_picker(args),
        "pending" => cmd_pending(args),
        "watch" => cmd_watch(args),
        "ack" => cmd_ack(args),
        "resolve" => cmd_resolve(args),
        "dismiss" => cmd_dismiss(args),
        "reply" => cmd_reply(args),
        "mcp" => cmd_mcp(args),
        other => Err(HubError::BadRequest(format!(
            "unknown subcommand '{other}' (run `lens --help`)"
        ))),
    }
}

fn cmd_hub(args: &[String]) -> Result<(), HubError> {
    let mut port = DEFAULT_HUB_PORT;
    let mut dir: Option<PathBuf> = None;
    let mut token: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                let val = next_arg(args, &mut i, "--port")?;
                port = val
                    .parse::<u16>()
                    .map_err(|_| HubError::BadRequest(format!("invalid --port '{val}'")))?;
            }
            "--dir" => {
                dir = Some(PathBuf::from(next_arg(args, &mut i, "--dir")?));
            }
            "--token" => {
                token = Some(next_arg(args, &mut i, "--token")?);
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens hub`"
                )));
            }
        }
        i += 1;
    }

    let config = HubConfig {
        port,
        dir,
        token,
        ..HubConfig::default()
    };
    let server = HubServer::start(config)?;
    print_json(server.descriptor())?;
    let _ = io::stdout().flush();

    // Block indefinitely until terminated by OS signal (SIGINT/SIGTERM).
    loop {
        std::thread::park();
    }
}

fn cmd_sessions(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut i = 0;
    while i < args.len() {
        if !parse_conn_flag(args, &mut i, &mut conn)? {
            return Err(HubError::BadRequest(format!(
                "unexpected argument '{}' for `lens sessions`",
                args[i]
            )));
        }
        i += 1;
    }

    let client = conn.build_client()?;
    let sessions = client.list_sessions()?;
    print_json(&sessions)
}

fn cmd_selected(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut session: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--session" => {
                session = Some(next_arg(args, &mut i, "--session")?);
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens selected`"
                )));
            }
        }
        i += 1;
    }

    let client = conn.build_client()?;
    let session_id = resolve_session_id(&client, session.as_deref())?;
    let detail = client.get_session(&session_id)?;
    print_json(&SelectedOutput {
        session_id: detail.session.id,
        selected_target: detail.selected_target,
        picker_enabled: detail.picker_enabled,
    })
}

fn cmd_picker(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut session: Option<String> = None;
    let mut mode: Option<bool> = None;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--session" => {
                session = Some(next_arg(args, &mut i, "--session")?);
            }
            "on" | "true" => mode = Some(true),
            "off" | "false" => mode = Some(false),
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens picker <on|off>`"
                )));
            }
        }
        i += 1;
    }

    let enabled = mode.ok_or_else(|| {
        HubError::BadRequest("missing mode for `lens picker <on|off>`".to_string())
    })?;
    let client = conn.build_client()?;
    let session_id = resolve_session_id(&client, session.as_deref())?;
    let resp = client.set_picker(&session_id, enabled)?;
    print_json(&resp)
}

fn cmd_pending(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut session: Option<String> = None;
    let mut include_acknowledged = false;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--session" => {
                session = Some(next_arg(args, &mut i, "--session")?);
            }
            "--include-acknowledged" => {
                include_acknowledged = true;
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens pending`"
                )));
            }
        }
        i += 1;
    }

    let client = conn.build_client()?;
    let pending = client.list_pending(session.as_deref(), include_acknowledged)?;
    print_json(&pending)
}

fn cmd_watch(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut session: Option<String> = None;
    let mut since: u64 = 0;
    let mut timeout_secs: f64 = 30.0;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--session" => {
                session = Some(next_arg(args, &mut i, "--session")?);
            }
            "--since" => {
                let val = next_arg(args, &mut i, "--since")?;
                since = val
                    .parse::<u64>()
                    .map_err(|_| HubError::BadRequest(format!("invalid --since '{val}'")))?;
            }
            "--timeout" => {
                let val = next_arg(args, &mut i, "--timeout")?;
                timeout_secs = val
                    .parse::<f64>()
                    .map_err(|_| HubError::BadRequest(format!("invalid --timeout '{val}'")))?;
                if !timeout_secs.is_finite() || timeout_secs < 0.0 {
                    return Err(HubError::BadRequest(
                        "--timeout must be a non-negative finite number".to_string(),
                    ));
                }
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens watch`"
                )));
            }
        }
        i += 1;
    }

    let client = conn.build_client()?;
    let resp = client.watch(
        since,
        session.as_deref(),
        Duration::from_secs_f64(timeout_secs),
    )?;
    print_json(&resp)
}

fn cmd_ack(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut id: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        if id.is_none() && !args[i].starts_with('-') {
            id = Some(args[i].clone());
        } else {
            return Err(HubError::BadRequest(format!(
                "unexpected argument '{}' for `lens ack <ID>`",
                args[i]
            )));
        }
        i += 1;
    }

    let id = id.ok_or_else(|| HubError::BadRequest("missing annotation <ID>".to_string()))?;
    let client = conn.build_client()?;
    let updated = client.ack_annotation(&id)?;
    print_json(&updated)
}

fn cmd_resolve(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut id: Option<String> = None;
    let mut note: Option<String> = None;
    let mut role = MessageRole::Agent;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--note" => {
                note = Some(next_arg(args, &mut i, "--note")?);
            }
            "--role" => {
                role = parse_role(&next_arg(args, &mut i, "--role")?)?;
            }
            other if id.is_none() && !other.starts_with('-') => {
                id = Some(other.to_string());
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens resolve <ID>`"
                )));
            }
        }
        i += 1;
    }

    let id = id.ok_or_else(|| HubError::BadRequest("missing annotation <ID>".to_string()))?;
    let client = conn.build_client()?;
    let updated = client.resolve_annotation(&id, note.as_deref(), role)?;
    print_json(&updated)
}

fn cmd_dismiss(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut id: Option<String> = None;
    let mut note: Option<String> = None;
    let mut role = MessageRole::Agent;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--note" => {
                note = Some(next_arg(args, &mut i, "--note")?);
            }
            "--role" => {
                role = parse_role(&next_arg(args, &mut i, "--role")?)?;
            }
            other if id.is_none() && !other.starts_with('-') => {
                id = Some(other.to_string());
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens dismiss <ID>`"
                )));
            }
        }
        i += 1;
    }

    let id = id.ok_or_else(|| HubError::BadRequest("missing annotation <ID>".to_string()))?;
    let client = conn.build_client()?;
    let updated = client.dismiss_annotation(&id, note.as_deref(), role)?;
    print_json(&updated)
}

fn cmd_reply(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut positional: Vec<String> = Vec::new();
    let mut role = MessageRole::Agent;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--role" => {
                role = parse_role(&next_arg(args, &mut i, "--role")?)?;
            }
            other if !other.starts_with('-') => {
                positional.push(other.to_string());
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens reply <ID> <TEXT>`"
                )));
            }
        }
        i += 1;
    }

    if positional.len() < 2 {
        return Err(HubError::BadRequest(
            "usage: lens reply <ID> <TEXT> [--role <agent|human>]".to_string(),
        ));
    }
    let id = &positional[0];
    let text = positional[1..].join(" ");
    let client = conn.build_client()?;
    let msg = client.reply_annotation(id, role, text)?;
    print_json(&msg)
}

fn cmd_mcp(args: &[String]) -> Result<(), HubError> {
    let mut conn = ConnectionArgs::from_env_defaults();
    let mut auto_hub = false;
    let mut port: Option<u16> = None;

    let mut i = 0;
    while i < args.len() {
        if parse_conn_flag(args, &mut i, &mut conn)? {
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--auto-hub" => {
                auto_hub = true;
            }
            "--port" => {
                let val = next_arg(args, &mut i, "--port")?;
                port = Some(
                    val.parse::<u16>()
                        .map_err(|_| HubError::BadRequest(format!("invalid --port '{val}'")))?,
                );
            }
            other => {
                return Err(HubError::BadRequest(format!(
                    "unexpected argument '{other}' for `lens mcp`"
                )));
            }
        }
        i += 1;
    }

    let opts = McpCliOptions {
        url: conn.url,
        token: conn.token,
        dir: conn.dir,
        auto_hub,
        port,
    };
    run_stdio_server(&opts)
}

fn parse_conn_flag(
    args: &[String],
    i: &mut usize,
    conn: &mut ConnectionArgs,
) -> Result<bool, HubError> {
    match args[*i].as_str() {
        "--url" | "--hub-url" => {
            let flag = args[*i].clone();
            conn.url = Some(next_arg(args, i, &flag)?);
            Ok(true)
        }
        "--token" => {
            conn.token = Some(next_arg(args, i, "--token")?);
            Ok(true)
        }
        "--dir" => {
            conn.dir = Some(PathBuf::from(next_arg(args, i, "--dir")?));
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn next_arg(args: &[String], i: &mut usize, flag: &str) -> Result<String, HubError> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| HubError::BadRequest(format!("missing value for {flag}")))
}

fn parse_role(raw: &str) -> Result<MessageRole, HubError> {
    match raw.to_ascii_lowercase().as_str() {
        "agent" => Ok(MessageRole::Agent),
        "human" => Ok(MessageRole::Human),
        other => Err(HubError::BadRequest(format!(
            "invalid role '{other}' (expected 'agent' or 'human')"
        ))),
    }
}

fn resolve_session_id(client: &HubClient, explicit: Option<&str>) -> Result<String, HubError> {
    if let Some(id) = explicit {
        return Ok(id.to_string());
    }
    let sessions = client.list_sessions()?;
    sessions
        .into_iter()
        .max_by_key(|s| (s.updated_at_ms, s.created_at_ms))
        .map(|s| s.id)
        .ok_or_else(|| HubError::NotFound("no active sessions registered with Hub".to_string()))
}

fn print_json<T: Serialize>(value: &T) -> Result<(), HubError> {
    let encoded = serde_json::to_string(value)?;
    println!("{encoded}");
    Ok(())
}

fn print_usage() {
    println!(
        "lens — SpanLane Lens Hub & CLI\n\
         \n\
         USAGE:\n\
         \tlens hub [--port <PORT>] [--dir <DIR>] [--token <TOK>]\n\
         \tlens sessions [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens selected [--session <ID>] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens picker <on|off> [--session <ID>] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens pending [--session <ID>] [--include-acknowledged] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens watch [--session <ID>] [--since <SEQ>] [--timeout <SECS>] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens ack <ID> [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens resolve <ID> [--note <TEXT>] [--role <agent|human>] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens dismiss <ID> [--note <TEXT>] [--role <agent|human>] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens reply <ID> <TEXT> [--role <agent|human>] [--url <URL>] [--token <TOK>] [--dir <DIR>]\n\
         \tlens mcp [--url <URL>] [--token <TOK>] [--dir <DIR>] [--auto-hub] [--port <PORT>]"
    );
}
