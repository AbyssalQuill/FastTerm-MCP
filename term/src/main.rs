mod cache;
mod files;
#[cfg(windows)]
mod native_windows;
mod search;
mod shell;

use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, mpsc},
    thread,
    time::Duration,
};

type Result<T> = std::result::Result<T, String>;
type Request = (Value, Value);

static MAX_OUT: LazyLock<usize> =
    LazyLock::new(|| env_number("TERM_MAX_OUT", 30_000, 10_000_000).max(256));
static TOOLS: LazyLock<Value> = LazyLock::new(tool_list);

fn env_number(name: &str, default: usize, max: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
        .min(max)
}

fn string<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| format!("Provide a string for {key}."))
}

fn number(args: &Value, key: &str, default: usize) -> usize {
    args[key]
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .unwrap_or(default)
}

fn flag(args: &Value, key: &str) -> bool {
    args[key].as_bool().unwrap_or(false)
}

fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn resolve(cwd: &Path, path: &str) -> PathBuf {
    std::path::absolute(cwd.join(path)).unwrap_or_else(|_| cwd.join(path))
}

fn clip(body: &str, max: usize) -> String {
    if body.len() <= max {
        return body.to_owned();
    }
    let mut head = max * 2 / 5;
    let mut tail = body.len() - (max - head);
    while !body.is_char_boundary(head) {
        head -= 1;
    }
    while !body.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[term: {} bytes omitted; filter the command to see them]\n{}",
        &body[..head],
        tail - head,
        &body[tail..]
    )
}

fn send(id: Value, message: Value, error: bool) {
    let mut out = io::stdout().lock();
    let response = if error {
        json!({"jsonrpc": "2.0", "id": id, "error": message})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "result": message})
    };
    let _ = serde_json::to_writer(&mut out, &response);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn send_tool(id: Value, result: Result<(String, bool)>) {
    let (text, is_error) = result.unwrap_or_else(|e| (format!("term error: {e}"), true));
    send(
        id,
        json!({
            "content": [{"type": "text", "text": clip(&text, *MAX_OUT)}],
            "isError": is_error,
        }),
        false,
    );
}

fn tool_list() -> Value {
    let mut grep = json!({
        "pattern": {"type":"string","description":"Regex (ripgrep syntax)."},
        "path": {"type":"string","description":"File or folder; defaults to the Bash working directory."},
        "glob": {"type":"string","description":"File glob, e.g. *.{ts,tsx}."},
        "type": {"type":"string","description":"ripgrep file type, e.g. py, ts or rust."},
        "output_mode": {"type":"string","enum":["files_with_matches","content","count"]},
        "-i": {"type":"boolean"}, "-n": {"type":"boolean"},
        "-A": {"type":"number"}, "-B": {"type":"number"}, "-C": {"type":"number"},
        "multiline": {"type":"boolean"}, "head_limit": {"type":"number"},
        "offset": {"type":"number"}
    });
    grep["queries"] = json!({"type":"array","items":{"type":"object","properties":grep}});
    let mut glob = json!({
        "pattern":{"type":"string","description":"Use **/*.ext to recurse; *.ext searches this directory."},
        "path":{"type":"string"}, "no_ignore":{"type":"boolean"},
        "limit":{"type":"number"}, "offset":{"type":"number"}
    });
    glob["queries"] = json!({"type":"array","items":{"type":"object","properties":glob}});
    let read_only = json!({"readOnlyHint":true,"openWorldHint":false});
    json!([
        {"name":"grep","description":"Search for text with ripgrep syntax, ignore rules, and batched queries. Defaults to matching paths.",
         "inputSchema":{"type":"object","properties":grep},"annotations":read_only,"_meta":{"anthropic/alwaysLoad":true}},
        {"name":"glob","description":"Find files by glob with ignore rules, pagination, and batched queries.",
         "inputSchema":{"type":"object","properties":glob},"annotations":read_only,"_meta":{"anthropic/alwaysLoad":true}},
        {"name":"run","description":"Execute commands in persistent Git Bash or PowerShell. Use commands for parallel isolated jobs, or use argv for a native Windows executable without shell parsing. Set raw to bypass RTK.",
         "inputSchema":{"type":"object","properties":{
            "command":{"type":"string"}, "commands":{"type":"array","items":{"anyOf":[{"type":"string"},
                {"type":"object","properties":{"command":{"type":"string"},"cwd":{"type":"string"},
                "shell":{"type":"string","enum":["bash","pwsh"]}},"required":["command"]},
                {"type":"object","properties":{"argv":{"type":"array","items":{"type":"string"},"minItems":1},
                "cwd":{"type":"string"}},"required":["argv"]}]}},
            "shell":{"type":"string","enum":["bash","pwsh"]},"cwd":{"type":"string"},
            "timeout_ms":{"type":"number"},"raw":{"type":"boolean"},"restart":{"type":"boolean"}
         }},"annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":true},"_meta":{"anthropic/alwaysLoad":true}},
        {"name":"outline","description":"List source symbols or document headings with line numbers.",
         "inputSchema":{"type":"object","properties":{"paths":{"type":"array","items":{"type":"string"}},
             "max_symbols":{"type":"number"}},"required":["paths"]},"annotations":read_only,
         "_meta":{"anthropic/searchHint":"file outline symbols functions classes line numbers structure"}},
        {"name":"tree","description":"Show a compact directory overview grouped by file counts and extensions, ignoring .git and node_modules.",
         "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"depth":{"type":"number"},
             "max_lines":{"type":"number"}},"required":["path"]},"annotations":read_only,
         "_meta":{"anthropic/searchHint":"directory tree project structure overview folders file counts"}}
    ])
}

fn primary(kind: shell::Kind, cwd: Arc<Mutex<PathBuf>>, initial: PathBuf) -> mpsc::Sender<Request> {
    let (tx, rx) = mpsc::channel::<Request>();
    thread::spawn(move || {
        // Start the shell before the first call, but only after the client's other MCP
        // servers have had a moment to connect: starting shells at once slowed them all.
        // PowerShell also compiles its command path on first use, so it runs one no-op.
        let first = match rx.recv_timeout(Duration::from_millis(2500)) {
            Ok(request) => Some(request),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let mut session = None;
        if first.is_none() {
            session = shell::prestart(kind);
            if kind == shell::Kind::Pwsh && session.is_some() {
                let _ = shell::run_primary(
                    kind,
                    &mut session,
                    &json!({"command": "'warm'", "raw": true}),
                );
            }
        }
        let mut primed = false;
        for (id, args) in first.into_iter().chain(rx) {
            let result = shell::run_primary(kind, &mut session, &args);
            if kind == shell::Kind::Bash {
                *cwd.lock().unwrap() = session
                    .as_ref()
                    .and_then(|s| s.cwd.clone())
                    .unwrap_or_else(|| initial.clone());
            }
            send_tool(id, result);
            if !primed && kind == shell::Kind::Bash {
                primed = true;
                shell::prime_bash_spares();
            }
        }
    });
    tx
}

fn main() -> io::Result<()> {
    if env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--native-worker")
    {
        shell::native_worker();
    }
    let initial = env::current_dir()?;
    let cwd = Arc::new(Mutex::new(initial.clone()));
    let bash = primary(shell::Kind::Bash, cwd.clone(), initial.clone());
    let pwsh = primary(shell::Kind::Pwsh, cwd.clone(), initial);
    for line in io::stdin().lock().lines() {
        let line = line?;
        let request: Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(_) => {
                if !line.trim().is_empty() {
                    send(
                        Value::Null,
                        json!({"code":-32700,"message":"Parse error"}),
                        true,
                    );
                }
                continue;
            }
        };
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        let params = &request["params"];
        match request["method"].as_str() {
            Some("initialize") => {
                let version = match params["protocolVersion"].as_str() {
                    Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => v,
                    _ => "2025-11-25",
                };
                send(
                    id,
                    json!({"protocolVersion":version,"capabilities":{"tools":{}},
                    "serverInfo":{"name":"fastterm","version":env!("CARGO_PKG_VERSION")}}),
                    false,
                );
            }
            Some("ping") => send(id, json!({}), false),
            Some("tools/list") => send(id, json!({"tools":&*TOOLS}), false),
            Some("tools/call") => {
                let name = params["name"].as_str().unwrap_or_default().to_owned();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let parallel = args["commands"].as_array().is_some_and(|a| !a.is_empty());
                if name == "run" && !parallel {
                    let tx = if shell::Kind::of(&args) == shell::Kind::Pwsh {
                        &pwsh
                    } else {
                        &bash
                    };
                    if let Err(e) = tx.send((id, args)) {
                        send_tool(e.0.0, Err("The shell worker stopped.".into()));
                    }
                    continue;
                }
                let root = cwd.lock().unwrap().clone();
                thread::spawn(move || {
                    let result = match name.as_str() {
                        "run" => shell::run_batch(&root, &args),
                        "grep" | "glob" => search::query(&root, &name, &args).map(|v| (v, false)),
                        "tree" => files::tree(&root, &args).map(|v| (v, false)),
                        "outline" => files::outline(&root, &args).map(|v| (v, false)),
                        _ => Err(format!("Unknown tool: {name}")),
                    };
                    send_tool(id, result);
                });
            }
            _ => send(
                id,
                json!({"code":-32601,"message":"Method not found"}),
                true,
            ),
        }
    }
    Ok(())
}
