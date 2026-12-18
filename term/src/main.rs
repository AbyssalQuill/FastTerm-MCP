mod cache;
mod fastboot;
mod files;
#[cfg(windows)]
mod native_windows;
mod rtk;
mod search;
mod shell;

use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    env,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
type ToolResult = Result<(String, bool)>;
type Request = (Reply, Value);

static MAX_OUT: LazyLock<usize> =
    LazyLock::new(|| env_number("TERM_MAX_OUT", 30_000, 10_000_000).max(256));
static TOOLS_JSON: LazyLock<Box<RawValue>> = LazyLock::new(|| {
    let json = serde_json::to_string(&json!({"tools": tool_list()})).unwrap();
    RawValue::from_string(json).unwrap()
});
static OUT: LazyLock<Mutex<(io::Stdout, Vec<u8>)>> =
    LazyLock::new(|| Mutex::new((io::stdout(), Vec::with_capacity(16_384))));
static IO_POOL: LazyLock<IoPool> = LazyLock::new(IoPool::new);
static JOBS: LazyLock<Mutex<Jobs>> = LazyLock::new(|| Mutex::new(Jobs::default()));
static JOB_DONE: Condvar = Condvar::new();
static SPARES_PRIMED: AtomicBool = AtomicBool::new(false);

const BACKGROUND_TIMEOUT_MS: u64 = 3_600_000;
const MAX_WAIT_MS: usize = 100_000;

/// Bounded dynamic thread pool dedicated to blocking I/O and subprocess waits,
/// physically isolated from Rayon's ComputePool so slow commands never starve search or direct ops.
struct IoPool {
    state: Mutex<IoPoolState>,
    wake: Condvar,
    max_threads: usize,
    max_queue: usize,
}

struct IoPoolState {
    queue: VecDeque<Box<dyn FnOnce() + Send + 'static>>,
    threads: usize,
    idle: usize,
}

impl IoPool {
    fn new() -> Self {
        let cores = thread::available_parallelism().map_or(4, |n| n.get());
        Self {
            state: Mutex::new(IoPoolState {
                queue: VecDeque::with_capacity(64),
                threads: 0,
                idle: 0,
            }),
            wake: Condvar::new(),
            max_threads: (cores * 4).clamp(16, 64),
            max_queue: 512,
        }
    }

    fn spawn<F: FnOnce() + Send + 'static>(&'static self, job: F) -> std::result::Result<(), F> {
        let mut state = self.state.lock().unwrap();
        if state.queue.len() >= self.max_queue {
            return Err(job);
        }
        state.queue.push_back(Box::new(job));
        if state.idle > 0 {
            self.wake.notify_one();
            return Ok(());
        }
        if state.threads < self.max_threads {
            state.threads += 1;
            drop(state);
            thread::Builder::new()
                .name("ft-io".into())
                .spawn(move || self.worker_loop())
                .ok();
            return Ok(());
        }
        self.wake.notify_one();
        Ok(())
    }

    fn worker_loop(&'static self) {
        let idle_ttl = Duration::from_secs(60);
        loop {
            let task = {
                let mut state = self.state.lock().unwrap();
                loop {
                    if let Some(job) = state.queue.pop_front() {
                        break Some(job);
                    }
                    state.idle += 1;
                    let (guard, timeout) = self.wake.wait_timeout(state, idle_ttl).unwrap();
                    state = guard;
                    state.idle = state.idle.saturating_sub(1);
                    if let Some(job) = state.queue.pop_front() {
                        break Some(job);
                    }
                    if timeout.timed_out() {
                        state.threads = state.threads.saturating_sub(1);
                        break None;
                    }
                }
            };
            match task {
                Some(job) => job(),
                None => return,
            }
        }
    }
}

pub(crate) fn spawn_io<F: FnOnce() + Send + 'static>(job: F) -> std::result::Result<(), F> {
    IO_POOL.spawn(job)
}

/// Deadlock-free bounded work-stealing batch execution on IoPool (never touches Rayon ComputePool).
pub(crate) fn run_io_batch<T, R, F>(items: &[T], max_workers: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send + 'static,
    F: Fn(usize, &T) -> R + Sync,
{
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 || max_workers <= 1 {
        return items.iter().enumerate().map(|(i, item)| f(i, item)).collect();
    }
    let workers = n.min(max_workers);
    let next = Arc::new(AtomicUsize::new(0));
    let slots: Arc<Vec<Mutex<Option<R>>>> =
        Arc::new((0..n).map(|_| Mutex::new(None)).collect());
    let done = Arc::new((Mutex::new(0usize), Condvar::new()));

    // Safety: we wait until all spawned helpers finish (tracked by `done`) before returning,
    // so references to `items` and `f` remain valid for the entire lifetime of every helper.
    let items_ptr = items.as_ptr() as usize;
    let f_ptr = (&f as *const F) as usize;
    let mut spawned = 0usize;
    for _ in 1..workers {
        let next = next.clone();
        let slots = slots.clone();
        let done = done.clone();
        if IO_POOL.spawn(move || {
            let items = unsafe { std::slice::from_raw_parts(items_ptr as *const T, n) };
            let f = unsafe { &*(f_ptr as *const F) };
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let r = f(i, &items[i]);
                *slots[i].lock().unwrap() = Some(r);
            }
            let (lock, cv) = &*done;
            let mut finished = lock.lock().unwrap();
            *finished += 1;
            cv.notify_one();
        }).is_ok() {
            spawned += 1;
        }
    }
    // Current thread always participates so execution is deadlock-free even if IoPool is saturated.
    loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i >= n {
            break;
        }
        let r = f(i, &items[i]);
        *slots[i].lock().unwrap() = Some(r);
    }
    if spawned > 0 {
        let (lock, cv) = &*done;
        let mut finished = lock.lock().unwrap();
        while *finished < spawned {
            finished = cv.wait(finished).unwrap();
        }
    }
    slots
        .iter()
        .map(|slot| slot.lock().unwrap().take().unwrap())
        .collect()
}

fn ensure_spares_primed() {
    if !SPARES_PRIMED.swap(true, Ordering::AcqRel) {
        shell::prime_all_spares();
    }
}

struct JobEntry {
    result: Option<ToolResult>,
    cancel: Arc<shell::CancelHandle>,
}

#[derive(Default)]
struct Jobs {
    next: u64,
    entries: BTreeMap<u64, JobEntry>,
}

impl Jobs {
    fn enqueue(&mut self) -> Result<(u64, Arc<shell::CancelHandle>)> {
        if self
            .entries
            .values()
            .filter(|entry| entry.result.is_none())
            .count()
            >= 64
        {
            return Err("Too many pending background jobs.".into());
        }
        if self.entries.len() >= 128
            && let Some(done) = self
                .entries
                .iter()
                .find_map(|(&id, entry)| entry.result.is_some().then_some(id))
        {
            self.entries.remove(&done);
        }
        self.next += 1;
        let cancel = shell::CancelHandle::new();
        self.entries.insert(
            self.next,
            JobEntry {
                result: None,
                cancel: cancel.clone(),
            },
        );
        Ok((self.next, cancel))
    }

    fn poll(&self, id: u64) -> ToolResult {
        match self.entries.get(&id) {
            Some(JobEntry {
                result: Some(result),
                ..
            }) => result.clone(),
            Some(JobEntry { result: None, .. }) => Ok((format!("[job {id} · pending]"), false)),
            None => Err(format!("Unknown or expired job: {id}")),
        }
    }

    fn cancel(&mut self, id: u64) -> ToolResult {
        let Some(entry) = self.entries.get_mut(&id) else {
            return Err(format!("Unknown or expired job: {id}"));
        };
        if entry.result.is_some() {
            return Ok((format!("[job {id} · already finished]"), false));
        }
        entry.cancel.cancel();
        entry.result = Some(Ok((format!("[job {id} · cancelled]"), true)));
        JOB_DONE.notify_all();
        Ok((format!("[job {id} · cancelled]"), false))
    }
}

fn cancel_job(id: Value, args: &Value) {
    let Some(job) = args["cancel_job_id"].as_u64().filter(|&job| job > 0) else {
        send_tool(id, Err("Provide a positive integer cancel_job_id.".into()));
        return;
    };
    let result = JOBS.lock().unwrap().cancel(job);
    send_tool(id, result);
}

fn poll_job(id: Value, args: &Value) {
    let Some(job) = args["job_id"].as_u64().filter(|&job| job > 0) else {
        send_tool(id, Err("Provide a positive integer job_id.".into()));
        return;
    };
    let wait = Duration::from_millis(number(args, "wait_ms", 0).min(MAX_WAIT_MS) as u64);
    if wait.is_zero() {
        let result = JOBS.lock().unwrap().poll(job);
        send_tool(id, result);
        return;
    }
    let wait_reply = Arc::new(Mutex::new(Some(id)));
    let reply_bg = wait_reply.clone();
    if spawn_io(move || {
        let deadline = Instant::now() + wait;
        let mut jobs = JOBS.lock().unwrap();
        while matches!(
            jobs.entries.get(&job),
            Some(JobEntry { result: None, .. })
        ) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            jobs = JOB_DONE.wait_timeout(jobs, left).unwrap().0;
        }
        let result = jobs.poll(job);
        drop(jobs);
        if let Some(id) = reply_bg.lock().unwrap().take() {
            send_tool(id, result);
        }
    })
    .is_err()
        && let Some(id) = wait_reply.lock().unwrap().take()
    {
        send_tool(id, Err("I/O worker pool queue is full.".into()));
    }
}

enum Reply {
    Now(Value),
    Job(u64),
    Warmup,
}

impl Reply {
    fn finish(self, result: ToolResult) {
        match self {
            Self::Now(id) => send_tool(id, result),
            Self::Job(id) => {
                if let Some(entry) = JOBS.lock().unwrap().entries.get_mut(&id)
                    && entry.result.is_none()
                {
                    entry.result = Some(result);
                }
                JOB_DONE.notify_all();
            }
            Self::Warmup => {}
        }
    }
}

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
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

fn native_path(path: &str) -> std::borrow::Cow<'_, str> {
    let p = path.as_bytes();
    if cfg!(windows)
        && p.first() == Some(&b'/')
        && p.get(1).is_some_and(u8::is_ascii_alphabetic)
        && (p.len() == 2 || p[2] == b'/')
    {
        let rest = path.get(3..).unwrap_or("");
        return format!("{}:/{rest}", p[1].to_ascii_uppercase() as char).into();
    }
    path.into()
}

fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let path = cwd.join(native_path(path).as_ref());
    std::path::absolute(&path).unwrap_or(path)
}

fn clip<'a>(body: &'a str, max: usize) -> Cow<'a, str> {
    if body.len() <= max {
        return Cow::Borrowed(body);
    }
    let mut head = max * 2 / 5;
    let mut tail = body.len() - (max - head);
    while !body.is_char_boundary(head) {
        head -= 1;
    }
    while !body.is_char_boundary(tail) {
        tail += 1;
    }
    Cow::Owned(format!(
        "{}\n[term: {} bytes omitted; filter the command to see them]\n{}",
        &body[..head],
        tail - head,
        &body[tail..]
    ))
}

#[derive(Serialize)]
struct RpcOk<'a, T: Serialize> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: T,
}

#[derive(Serialize)]
struct RpcErr<'a, T: Serialize> {
    jsonrpc: &'static str,
    id: &'a Value,
    error: T,
}

#[derive(Serialize)]
struct RpcErrorObj<'a> {
    code: i32,
    message: &'a str,
}

#[derive(Serialize)]
struct EmptyObj {}

#[derive(Serialize)]
struct InitCapabilities {
    tools: EmptyObj,
}

#[derive(Serialize)]
struct ServerInfo {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct InitResult<'a> {
    #[serde(rename = "protocolVersion")]
    protocol_version: &'a str,
    capabilities: InitCapabilities,
    #[serde(rename = "serverInfo")]
    server_info: ServerInfo,
}

#[derive(Serialize)]
struct TextContent<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

#[derive(Serialize)]
struct ToolCallResult<'a> {
    content: [TextContent<'a>; 1],
    #[serde(rename = "isError")]
    is_error: bool,
}

fn write_json_line<T: Serialize>(value: &T) {
    let mut guard = OUT.lock().unwrap();
    let (stdout, buf) = &mut *guard;
    buf.clear();
    if serde_json::to_writer(&mut *buf, value).is_ok() {
        buf.push(b'\n');
        let _ = stdout.write_all(buf);
        // Prevent a single giant response from pinning megabytes forever
        if buf.capacity() > 256 * 1024 {
            buf.shrink_to(16_384);
        }
    }
}

fn send_ok<T: Serialize>(id: &Value, result: T) {
    write_json_line(&RpcOk {
        jsonrpc: "2.0",
        id,
        result,
    });
}

fn send_err(id: &Value, code: i32, message: &str) {
    write_json_line(&RpcErr {
        jsonrpc: "2.0",
        id,
        error: RpcErrorObj { code, message },
    });
}

fn send_tool(id: Value, result: Result<(String, bool)>) {
    let (text, is_error) = result.unwrap_or_else(|e| (format!("term error: {e}"), true));
    let clipped = clip(&text, *MAX_OUT);
    send_ok(
        &id,
        ToolCallResult {
            content: [TextContent {
                kind: "text",
                text: &clipped,
            }],
            is_error,
        },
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
    let read_only = json!({"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false});
    json!([
        {"name":"grep","title":"Search files (ripgrep)","description":"Search for text with ripgrep syntax, ignore rules, and batched queries. Defaults to matching paths.",
         "inputSchema":{"type":"object","properties":grep},"annotations":read_only,"_meta":{"anthropic/alwaysLoad":true}},
        {"name":"glob","title":"Find files by glob","description":"Find files by glob with ignore rules, pagination, and batched queries.",
         "inputSchema":{"type":"object","properties":glob},"annotations":read_only,"_meta":{"anthropic/alwaysLoad":true}},
        {"name":"run","title":"Run shell commands","description":"Run persistent Bash or PowerShell commands, or use shell:direct for shell-free ls, la, ll, pwd, cat, head, tail, echo, wc, which, sha256sum, true, and false. Batch independent jobs with commands (set chain:true to run sequentially and stop on first failure); argv starts an executable without a shell. background:true returns a job ID at once and runs the job in its own shell (it starts in the current directory and leaves the persistent shell free; default timeout 1 h); fetch the result with job_id (adding wait_ms to wait), or cancel with cancel_job_id. Set raw to bypass RTK.",
         "inputSchema":{"type":"object","properties":{
            "command":{"type":"string"}, "commands":{"type":"array","items":{"anyOf":[{"type":"string"},
                {"type":"object","properties":{"command":{"type":"string"},"cwd":{"type":"string"},
                "shell":{"type":"string","enum":["bash","pwsh","direct"]}},"required":["command"]},
                {"type":"object","properties":{"argv":{"type":"array","items":{"type":"string"},"minItems":1},
                "cwd":{"type":"string"}},"required":["argv"]}]}},
            "chain":{"type":"boolean","description":"With commands: run sequentially in order and stop on the first non-zero exit code."},
            "shell":{"type":"string","enum":["bash","pwsh","direct"]},"cwd":{"type":"string"},
            "argv":{"type":"array","items":{"type":"string"},"minItems":1},
            "timeout_ms":{"type":"number"},"raw":{"type":"boolean"},"restart":{"type":"boolean"},
            "background":{"type":"boolean","description":"Return a job ID immediately and run the job in its own shell; it does not block or change the persistent shell."},
            "job_id":{"type":"integer","minimum":1,"description":"Fetch a background job's status or its completed result."},
            "cancel_job_id":{"type":"integer","minimum":1,"description":"Cancel a pending background job and terminate its process tree."},
            "wait_ms":{"type":"integer","minimum":0,"maximum":100000,"description":"With job_id: wait up to this long for the job to finish before replying."}
         }},"annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true},"_meta":{"anthropic/alwaysLoad":true}},
        {"name":"outline","title":"File symbol outline","description":"List source symbols or document headings with line numbers.",
         "inputSchema":{"type":"object","properties":{"paths":{"type":"array","items":{"type":"string"},"description":"Absolute file paths."},
             "max_symbols":{"type":"number","description":"Per file, default 200."}},"required":["paths"]},"annotations":read_only,
         "_meta":{"anthropic/searchHint":"file outline symbols functions classes line numbers structure"}},
        {"name":"tree","title":"Directory overview","description":"Show a compact directory overview grouped by file counts and extensions, ignoring .git and node_modules.",
         "inputSchema":{"type":"object","properties":{"path":{"type":"string","description":"Absolute directory path."},"depth":{"type":"number","description":"Folder depth to expand, default 3."},
             "max_lines":{"type":"number","description":"Default 200."}},"required":["path"]},"annotations":read_only,
         "_meta":{"anthropic/searchHint":"directory tree project structure overview folders file counts"}}
    ])
}

fn primary(kind: shell::Kind, cwd: Arc<Mutex<PathBuf>>, initial: PathBuf) -> mpsc::Sender<Request> {
    let (tx, rx) = mpsc::channel::<Request>();
    thread::spawn(move || {
        let mut session = None;
        for (reply, args) in rx {
            if matches!(reply, Reply::Warmup) {
                if session.is_none() {
                    session = shell::prestart(kind);
                    if kind == shell::Kind::Pwsh && session.is_some() {
                        let _ = shell::run_primary(
                            kind,
                            &mut session,
                            &json!({"command": "'warm'", "raw": true}),
                        );
                    }
                }
                ensure_spares_primed();
                continue;
            }
            let result = shell::run_primary(kind, &mut session, &args);
            if kind == shell::Kind::Bash {
                *cwd.lock().unwrap() = session
                    .as_ref()
                    .and_then(|s| s.cwd.clone())
                    .unwrap_or_else(|| initial.clone());
            }
            reply.finish(result);
            ensure_spares_primed();
        }
    });
    tx
}

fn main() -> io::Result<()> {
    let raw_args: Vec<String> = env::args().collect();
    if raw_args.get(1).is_some_and(|arg| arg == "--fastboot") {
        fastboot::run(&raw_args[2..]);
    }
    #[cfg(windows)]
    if raw_args.get(1).is_some_and(|arg| arg == "--native-worker") {
        shell::native_worker();
    }
    let initial = env::current_dir()?;
    let cwd = Arc::new(Mutex::new(initial.clone()));
    let bash = primary(shell::Kind::Bash, cwd.clone(), initial.clone());
    let pwsh = primary(shell::Kind::Pwsh, cwd.clone(), initial);
    let mut warmed = false;

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::with_capacity(4096);

    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let mut request: Value = match serde_json::from_str(trimmed) {
            Ok(request) => request,
            Err(_) => {
                if !trimmed.trim().is_empty() {
                    send_err(&Value::Null, -32700, "Parse error");
                }
                continue;
            }
        };
        if request.get("method").and_then(Value::as_str) == Some("notifications/initialized") {
            if !warmed {
                warmed = true;
                let b = bash.clone();
                let p = pwsh.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(80));
                    let _ = b.send((Reply::Warmup, Value::Null));
                    let _ = p.send((Reply::Warmup, Value::Null));
                });
            }
            continue;
        }
        let Some(id) = request.get_mut("id").map(Value::take) else {
            continue;
        };
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match method {
            "initialize" => {
                let version = match request["params"]["protocolVersion"].as_str() {
                    Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => v,
                    _ => "2025-11-25",
                };
                send_ok(
                    &id,
                    InitResult {
                        protocol_version: version,
                        capabilities: InitCapabilities { tools: EmptyObj {} },
                        server_info: ServerInfo {
                            name: "fastterm",
                            version: env!("CARGO_PKG_VERSION"),
                        },
                    },
                );
            }
            "ping" => send_ok(&id, EmptyObj {}),
            "tools/list" => send_ok(&id, &*TOOLS_JSON),
            "tools/call" => {
                let name = request["params"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let mut args = request
                    .get_mut("params")
                    .and_then(|p| p.get_mut("arguments"))
                    .map(Value::take)
                    .unwrap_or_else(|| json!({}));
                let parallel = args["commands"].as_array().is_some_and(|a| !a.is_empty());
                if name == "run" && args.get("cancel_job_id").is_some() {
                    cancel_job(id, &args);
                    continue;
                }
                if name == "run" && args.get("job_id").is_some() {
                    poll_job(id, &args);
                    continue;
                }
                let background = name == "run" && flag(&args, "background");
                if background && let Some(map) = args.as_object_mut() {
                    map.entry("timeout_ms")
                        .or_insert_with(|| json!(BACKGROUND_TIMEOUT_MS));
                }
                let kind = shell::Kind::of(&args);
                let native = args.get("argv").is_some();
                // Channel 0 (inline fast-path): pure in-memory direct commands & warm tree/glob snapshots
                // execute on the reader thread with zero thread hop and zero queue wait (< 20 us).
                if name == "tree" {
                    let root = cwd.lock().unwrap().clone();
                    if let Some(result) = files::try_tree_fast(&root, &args) {
                        send_tool(id, result.map(|v| (v, false)));
                        continue;
                    }
                }
                if name == "glob" {
                    let root = cwd.lock().unwrap().clone();
                    if let Some(result) = search::try_glob_fast(&root, &args) {
                        send_tool(id, result.map(|v| (v, false)));
                        continue;
                    }
                }
                if name == "run"
                    && !parallel
                    && !native
                    && !background
                    && kind == shell::Kind::Direct
                    && shell::direct::is_inline_fast(&args)
                {
                    let root = cwd.lock().unwrap().clone();
                    let result = shell::direct::primary(&root, &args);
                    send_tool(id, result);
                    continue;
                }
                let (reply, cancel) = if background {
                    let job = JOBS.lock().unwrap().enqueue();
                    match job {
                        Ok((job, cancel)) => {
                            send_tool(id, Ok((format!("[job {job} · queued]"), false)));
                            (Reply::Job(job), Some(cancel))
                        }
                        Err(error) => {
                            send_tool(id, Err(error));
                            continue;
                        }
                    }
                } else {
                    (Reply::Now(id), None)
                };
                // Channel 1: dedicated stateful primary Bash / Pwsh threads.
                if name == "run"
                    && !parallel
                    && !native
                    && !background
                    && kind != shell::Kind::Direct
                {
                    let tx = match kind {
                        shell::Kind::Bash => &bash,
                        shell::Kind::Pwsh => &pwsh,
                        shell::Kind::Direct => unreachable!(),
                    };
                    if let Err(e) = tx.send((reply, args)) {
                        e.0.0.finish(Err("The shell worker stopped.".into()));
                    }
                    continue;
                }
                let root = cwd.lock().unwrap().clone();
                let is_io_bound = background
                    || native
                    || (name == "run" && (parallel || kind != shell::Kind::Direct));
                let reply_slot = Arc::new(Mutex::new(Some(reply)));
                let reply_run = reply_slot.clone();
                let work = move || {
                    let cancel_ref = cancel.as_deref();
                    let result = match name.as_str() {
                        "run" if parallel => shell::run_batch(&root, &args, cancel_ref),
                        "run" if native => shell::run_native_primary(&root, &args, cancel_ref),
                        "run" if kind == shell::Kind::Direct => {
                            shell::direct::primary(&root, &args)
                        }
                        "run" => shell::run_isolated(&root, &args, cancel_ref),
                        "grep" | "glob" => search::query(&root, &name, &args).map(|v| (v, false)),
                        "tree" => files::tree(&root, &args).map(|v| (v, false)),
                        "outline" => files::outline(&root, &args).map(|v| (v, false)),
                        _ => Err(format!("Unknown tool: {name}")),
                    };
                    if let Some(reply) = reply_run.lock().unwrap().take() {
                        reply.finish(result);
                    }
                    ensure_spares_primed();
                };
                if is_io_bound {
                    // Channel 2: bounded IoPool, physically isolated from Rayon ComputePool.
                    if spawn_io(work).is_err()
                        && let Some(reply) = reply_slot.lock().unwrap().take()
                    {
                        reply.finish(Err("I/O worker pool queue is full.".into()));
                    }
                } else {
                    // Channel 3: dedicated ComputePool (Rayon) for grep/glob/tree/outline/direct-fs.
                    rayon::spawn(work);
                }
            }
            _ => send_err(&id, -32601, "Method not found"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_the_five_documented_tools() {
        let tools = tool_list();
        let names: Vec<&str> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["grep", "glob", "run", "outline", "tree"]);
    }

    #[test]
    fn every_tool_declares_title_schema_and_annotations() {
        for tool in tool_list().as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            assert!(tool["title"].is_string(), "{name}: missing title");
            assert!(tool["description"].is_string(), "{name}: missing description");
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}: inputSchema");
            let notes = &tool["annotations"];
            for hint in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
                assert!(notes[hint].is_boolean(), "{name}: missing {hint}");
            }
        }
    }

    #[test]
    fn required_fields_exist_in_properties() {
        for tool in tool_list().as_array().unwrap() {
            let schema = &tool["inputSchema"];
            for field in schema["required"].as_array().into_iter().flatten() {
                let field = field.as_str().unwrap();
                assert!(schema["properties"].get(field).is_some(), "{}: {field}", tool["name"]);
            }
        }
    }

    #[test]
    fn only_run_is_marked_destructive() {
        for tool in tool_list().as_array().unwrap() {
            let run = tool["name"] == "run";
            assert_eq!(tool["annotations"]["destructiveHint"], run, "{}", tool["name"]);
            assert_eq!(tool["annotations"]["readOnlyHint"], !run, "{}", tool["name"]);
        }
    }
}
