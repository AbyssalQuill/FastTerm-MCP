//! Native Rust fastboot: instant-connect stdio MCP proxy (replaces Bun `fastboot.ts`).
//!
//! Usage: fastterm-rust --fastboot --name <id> [--cache-dir <dir>] -- <command> [args...]
//!
//! Spawns the real backend asynchronously on a worker thread so cached `initialize` and
//! `tools/list` handshakes return immediately without waiting for `CreateProcessW` on Python/Node.

use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    env, fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
struct ProxyState {
    cache: Option<CacheData>,
    ready: bool,
    client_init: Option<Value>,
    client_init_id: Option<Value>,
    served_from_cache: bool,
    client_initialized_seen: bool,
    queue: VecDeque<Value>,
    pending: HashSet<String>,
    /// Backend messages queued before the async backend spawn finishes.
    pre_spawn_backend_msgs: VecDeque<Value>,
    backend_dead: bool,
}

#[derive(Clone)]
struct CacheData {
    init_result: Value,
    tools: Vec<Value>,
}

impl CacheData {
    fn load(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let val: Value = serde_json::from_str(&text).ok()?;
        let init_result = val.get("initResult")?.clone();
        if init_result.is_null() {
            return None;
        }
        let tools = val
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Some(Self { init_result, tools })
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let doc = json!({
            "initResult": self.init_result,
            "tools": self.tools,
            "savedAt": format!("{secs}"),
        });
        let data = serde_json::to_vec(&doc).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &data)?;
        if fs::rename(&tmp, path).is_err() {
            fs::write(path, &data)?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }
}

fn default_cache_dir() -> PathBuf {
    if let Ok(exe) = env::current_exe()
        && let Some(bin_dir) = exe.parent()
    {
        if let Some(term_dir) = bin_dir.parent()
            && let Some(root_dir) = term_dir.parent()
        {
            let fb_dir = root_dir.join("fastboot");
            if fb_dir.is_dir() {
                return fb_dir.join("cache");
            }
        }
        return bin_dir.join("fastboot-cache");
    }
    env::temp_dir().join("fastterm-fastboot-cache")
}

fn id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

fn write_line(out: &Mutex<impl Write>, msg: &Value) {
    if let Ok(mut guard) = out.lock()
        && let Ok(mut bytes) = serde_json::to_vec(msg)
    {
        bytes.push(b'\n');
        let _ = guard.write_all(&bytes);
        let _ = guard.flush();
    }
}

struct BackendHandle {
    #[cfg(windows)]
    proc: crate::native_windows::NativeProcess,
    #[cfg(windows)]
    _job: crate::shell::Job,
    #[cfg(unix)]
    child: process::Child,
}

impl BackendHandle {
    fn wait(self) -> i32 {
        #[cfg(windows)]
        {
            self.proc.wait().ok().and_then(|s| s.code()).unwrap_or(1)
        }
        #[cfg(unix)]
        {
            let mut child = self.child;
            child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
        }
    }
}

fn spawn_backend(
    cmd: &str,
    cmd_args: &[String],
) -> io::Result<(io::PipeWriter, io::PipeReader, BackendHandle)> {
    let (in_read, in_write) = io::pipe()?;
    let (out_read, out_write) = io::pipe()?;

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let resolved = {
            let p = Path::new(cmd);
            if p.is_absolute() || p.components().count() > 1 {
                p.to_path_buf()
            } else {
                which::which(cmd).unwrap_or_else(|_| p.to_path_buf())
            }
        };
        let is_batch = resolved
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("cmd") || s.eq_ignore_ascii_case("bat"));

        let (program, full_args): (PathBuf, Vec<String>) = if is_batch {
            let comspec = env::var_os("COMSPEC")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
            let mut a = Vec::with_capacity(cmd_args.len() + 3);
            a.push("/d".into());
            a.push("/c".into());
            a.push(resolved.to_string_lossy().into_owned());
            a.extend(cmd_args.iter().cloned());
            (comspec, a)
        } else {
            (resolved, cmd_args.to_vec())
        };
        let arg_refs: Vec<&str> = full_args.iter().map(String::as_str).collect();
        let job = crate::shell::new_job()?;
        let stderr_raw = io::stderr().as_raw_handle();
        let proc = crate::native_windows::spawn_ex(
            &program,
            &arg_refs,
            None,
            crate::native_windows::StdHandle::Handle(&in_read),
            crate::native_windows::StdHandle::Handle(&out_write),
            Some(crate::native_windows::StdHandle::Raw(stderr_raw)),
            &[],
            Some(&job),
        )?;
        drop(in_read);
        drop(out_write);
        Ok((in_write, out_read, BackendHandle { proc, _job: job }))
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let child = process::Command::new(cmd)
            .args(cmd_args)
            .process_group(0)
            .stdin(process::Stdio::from(in_read))
            .stdout(process::Stdio::from(out_write))
            .stderr(process::Stdio::inherit())
            .spawn()?;
        Ok((in_write, out_read, BackendHandle { child }))
    }
}

pub fn run(args: &[String]) -> ! {
    let Some(sep) = args.iter().position(|a| a == "--") else {
        eprintln!(
            "usage: fastterm --fastboot --name <id> [--cache-dir <dir>] -- <command> [args...]"
        );
        process::exit(2);
    };
    let opts = &args[..sep];
    let rest = &args[sep + 1..];
    if rest.is_empty() {
        eprintln!(
            "usage: fastterm --fastboot --name <id> [--cache-dir <dir>] -- <command> [args...]"
        );
        process::exit(2);
    }
    let mut name = "server".to_owned();
    let mut cache_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < opts.len() {
        match opts[i].as_str() {
            "--name" if i + 1 < opts.len() => {
                name = opts[i + 1].clone();
                i += 2;
            }
            "--cache-dir" if i + 1 < opts.len() => {
                cache_dir = Some(PathBuf::from(&opts[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let cache_file = cache_dir
        .unwrap_or_else(default_cache_dir)
        .join(format!("{name}.json"));
    let initial_cache = CacheData::load(&cache_file);

    let to_client = Arc::new(Mutex::new(io::stdout()));
    let to_backend: Arc<Mutex<Option<io::PipeWriter>>> = Arc::new(Mutex::new(None));
    let state = Arc::new(Mutex::new(ProxyState {
        cache: initial_cache,
        ..ProxyState::default()
    }));
    let exit_notify = Arc::new((Mutex::new(false), Condvar::new()));
    #[cfg(unix)]
    let backend_pid = Arc::new(std::sync::atomic::AtomicU32::new(0));

    let send_backend =
        |tb: &Mutex<Option<io::PipeWriter>>, st: &Mutex<ProxyState>, msg: Value| {
            let mut guard = tb.lock().unwrap();
            if let Some(ref mut w) = *guard {
                if let Ok(mut bytes) = serde_json::to_vec(&msg) {
                    bytes.push(b'\n');
                    let _ = w.write_all(&bytes);
                    let _ = w.flush();
                }
            } else {
                let mut s = st.lock().unwrap();
                if !s.backend_dead {
                    s.pre_spawn_backend_msgs.push_back(msg);
                }
            }
        };

    // Spawn backend asynchronously so cached `initialize` + `tools/list` never wait on CreateProcessW!
    let b_state = state.clone();
    let b_client = to_client.clone();
    let b_backend = to_backend.clone();
    let b_exit = exit_notify.clone();
    #[cfg(unix)]
    let b_pid = backend_pid.clone();
    let b_name = name.clone();
    let b_cache_file = cache_file.clone();
    let cmd = rest[0].clone();
    let cmd_args = rest[1..].to_vec();

    thread::spawn(move || {
        let (mut backend_in, backend_out, backend_handle) = match spawn_backend(&cmd, &cmd_args) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[fastboot:{b_name}] failed to spawn backend {cmd}: {e}");
                let (init_id, queued) = {
                    let mut st = b_state.lock().unwrap();
                    st.backend_dead = true;
                    (
                        st.client_init_id.take(),
                        st.queue.drain(..).collect::<Vec<_>>(),
                    )
                };
                let err_msg = format!("{b_name} failed to start: {e}");
                if let Some(id) = init_id {
                    write_line(
                        &b_client,
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":err_msg}}),
                    );
                }
                for q in queued {
                    if let Some(id) = q.get("id")
                        && q.get("method").is_some()
                    {
                        write_line(
                            &b_client,
                            &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":err_msg}}),
                        );
                    }
                }
                let (lock, cv) = &*b_exit;
                *lock.lock().unwrap() = true;
                cv.notify_all();
                process::exit(1);
            }
        };
        #[cfg(unix)]
        b_pid.store(backend_handle.child.id(), std::sync::atomic::Ordering::Release);

        // Install backend stdin and flush any messages that arrived during spawn.
        {
            let mut tb_guard = b_backend.lock().unwrap();
            let pre: Vec<Value> = {
                let mut st = b_state.lock().unwrap();
                if st.backend_dead {
                    Vec::new()
                } else {
                    st.pre_spawn_backend_msgs.drain(..).collect()
                }
            };
            for msg in pre {
                if let Ok(mut bytes) = serde_json::to_vec(&msg) {
                    bytes.push(b'\n');
                    let _ = backend_in.write_all(&bytes);
                }
            }
            let _ = backend_in.flush();
            if !b_state.lock().unwrap().backend_dead {
                *tb_guard = Some(backend_in);
            }
        }

        let mut reader = BufReader::new(backend_out);
        let mut line = String::with_capacity(4096);
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(m) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if m.get("id").and_then(Value::as_str) == Some("fb-init") {
                if let Some(err) = m.get("error") {
                    eprintln!("[fastboot:{b_name}] backend initialize failed: {err}");
                    let init_id = b_state.lock().unwrap().client_init_id.take();
                    if let Some(id) = init_id {
                        write_line(&b_client, &json!({"jsonrpc":"2.0","id":id,"error":err}));
                    }
                    continue;
                }
                let result = m.get("result").cloned().unwrap_or(Value::Null);
                let (init_id, queued) = {
                    let mut st = b_state.lock().unwrap();
                    st.ready = true;
                    let existing_tools = st
                        .cache
                        .as_ref()
                        .map(|c| c.tools.clone())
                        .unwrap_or_default();
                    st.cache = Some(CacheData {
                        init_result: result.clone(),
                        tools: existing_tools,
                    });
                    let init_id = st.client_init_id.take();
                    let queued: Vec<Value> = st.queue.drain(..).collect();
                    for q in &queued {
                        if let Some(id) = q.get("id")
                            && q.get("method").is_some()
                        {
                            st.pending.insert(id_key(id));
                        }
                    }
                    (init_id, queued)
                };
                if let Some(id) = init_id {
                    write_line(&b_client, &json!({"jsonrpc":"2.0","id":id,"result":result}));
                }
                send_backend(
                    &b_backend,
                    &b_state,
                    json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                );
                for q in queued {
                    send_backend(&b_backend, &b_state, q);
                }
                send_backend(
                    &b_backend,
                    &b_state,
                    json!({"jsonrpc":"2.0","id":"fb-tools","method":"tools/list","params":{}}),
                );
                continue;
            }
            if m.get("id").and_then(Value::as_str) == Some("fb-tools") {
                if let Some(fresh) = m
                    .get("result")
                    .and_then(|r| r.get("tools"))
                    .and_then(Value::as_array)
                    .cloned()
                {
                    let (notify_changed, to_save) = {
                        let mut st = b_state.lock().unwrap();
                        let old_tools = st
                            .cache
                            .as_ref()
                            .map(|c| c.tools.as_slice())
                            .unwrap_or(&[]);
                        let changed = old_tools != fresh.as_slice();
                        let init_result = st
                            .cache
                            .as_ref()
                            .map(|c| c.init_result.clone())
                            .unwrap_or(Value::Null);
                        let updated = CacheData {
                            init_result,
                            tools: fresh,
                        };
                        st.cache = Some(updated.clone());
                        (
                            changed && st.served_from_cache && st.client_initialized_seen,
                            updated,
                        )
                    };
                    if let Err(e) = to_save.save(&b_cache_file) {
                        eprintln!("[fastboot:{b_name}] cache write failed: {e}");
                    }
                    if notify_changed {
                        write_line(
                            &b_client,
                            &json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}),
                        );
                    }
                }
                continue;
            }
            if let Some(id) = m.get("id")
                && m.get("method").is_none()
            {
                b_state.lock().unwrap().pending.remove(&id_key(id));
            }
            write_line(&b_client, &m);
        }

        let code = backend_handle.wait();
        #[cfg(unix)]
        b_pid.store(0, std::sync::atomic::Ordering::Release);
        let shutting_down = b_state.lock().unwrap().backend_dead;
        if !shutting_down {
            eprintln!("[fastboot:{b_name}] backend exited with {code}");
            let (pending_ids, queued) = {
                let mut st = b_state.lock().unwrap();
                st.backend_dead = true;
                (
                    std::mem::take(&mut st.pending),
                    st.queue.drain(..).collect::<Vec<_>>(),
                )
            };
            let err_msg = format!("{b_name} backend exited ({code})");
            for raw_id in pending_ids {
                if let Ok(id) = serde_json::from_str::<Value>(&raw_id) {
                    write_line(
                        &b_client,
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":err_msg}}),
                    );
                }
            }
            for q in queued {
                if let Some(id) = q.get("id")
                    && q.get("method").is_some()
                {
                    write_line(
                        &b_client,
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":err_msg}}),
                    );
                }
            }
            let (lock, cv) = &*b_exit;
            *lock.lock().unwrap() = true;
            cv.notify_all();
            process::exit(code);
        } else {
            let (lock, cv) = &*b_exit;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    });

    // Main thread: read client stdin JSON-RPC stream immediately (never blocked on backend spawn!)
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::with_capacity(4096);
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(m) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = m.get("method").and_then(Value::as_str).unwrap_or("");
        let id = m.get("id").cloned();

        if method == "initialize" {
            let params = m.get("params").cloned().unwrap_or_else(|| json!({}));
            let cached_init = {
                let mut st = state.lock().unwrap();
                st.client_init = Some(params.clone());
                if let Some(res) = st.cache.as_ref().map(|c| c.init_result.clone()) {
                    st.served_from_cache = true;
                    Some(res)
                } else {
                    st.client_init_id = id.clone();
                    None
                }
            };
            // Answer client from cache FIRST (< 0.1 ms), then queue/send backend init!
            if let (Some(id), Some(result)) = (id, cached_init) {
                write_line(&to_client, &json!({"jsonrpc":"2.0","id":id,"result":result}));
            }
            send_backend(
                &to_backend,
                &state,
                json!({"jsonrpc":"2.0","id":"fb-init","method":"initialize","params":params}),
            );
            continue;
        }

        if method == "server/discover" {
            let pre_init = state.lock().unwrap().client_init.is_none();
            if pre_init {
                if let Some(id) = id {
                    write_line(
                        &to_client,
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found: server/discover"}}),
                    );
                }
                continue;
            }
        }

        if method == "notifications/initialized" {
            state.lock().unwrap().client_initialized_seen = true;
            continue;
        }

        let mut forward_now = false;
        let mut quick_reply: Option<Value> = None;
        {
            let mut st = state.lock().unwrap();
            if !st.ready {
                if method == "ping" {
                    if let Some(id) = id {
                        quick_reply = Some(json!({"jsonrpc":"2.0","id":id,"result":{}}));
                    }
                } else if method == "tools/list"
                    && let Some(tools) = st
                        .cache
                        .as_ref()
                        .filter(|c| !c.tools.is_empty())
                        .map(|c| c.tools.clone())
                {
                    st.served_from_cache = true;
                    if let Some(id) = id {
                        quick_reply =
                            Some(json!({"jsonrpc":"2.0","id":id,"result":{"tools":tools}}));
                    }
                } else {
                    st.queue.push_back(m.clone());
                }
            } else {
                if let Some(ref id) = id
                    && m.get("method").is_some()
                {
                    st.pending.insert(id_key(id));
                }
                forward_now = true;
            }
        }
        if let Some(reply) = quick_reply {
            write_line(&to_client, &reply);
        } else if forward_now {
            send_backend(&to_backend, &state, m);
        }
    }

    // Client disconnected: close backend stdin, wait briefly via condvar, then exit (Job kills tree).
    state.lock().unwrap().backend_dead = true;
    drop(to_backend.lock().unwrap().take());
    let (lock, cv) = &*exit_notify;
    let exited = lock.lock().unwrap();
    if !*exited {
        let (_guard, _) = cv.wait_timeout(exited, Duration::from_millis(500)).unwrap();
        #[cfg(unix)]
        if !*_guard {
            let pid = backend_pid.load(std::sync::atomic::Ordering::Acquire);
            if pid > 0 {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
        }
    }
    process::exit(0);
}
