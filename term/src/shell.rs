use crate::{MAX_OUT, Result, env_number, flag, number, resolve, slash, string};
use base64::{Engine, engine::general_purpose::STANDARD};
use memchr::{memchr, memmem::Finder};
use rayon::prelude::*;
use regex::Regex;
use serde_json::Value;
#[cfg(windows)]
use serde_json::json;
#[cfg(windows)]
use std::io::BufRead;
use std::{
    collections::{HashMap, VecDeque},
    env,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{self, Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        LazyLock, Mutex, OnceLock, RwLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[path = "direct.rs"]
pub(crate) mod direct;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Bash,
    Pwsh,
    Direct,
}

impl Kind {
    pub fn of(args: &Value) -> Self {
        Self::with_default(args, Self::Bash)
    }

    fn with_default(args: &Value, default: Self) -> Self {
        match args["shell"].as_str() {
            Some("bash") => Self::Bash,
            Some("pwsh") => Self::Pwsh,
            Some("direct") => Self::Direct,
            _ => default,
        }
    }
}

static GIT_ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
    env::var_os("TERM_GIT_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            let git = which::which("git").ok()?;
            let dir = git.parent()?;
            let parent = dir.parent()?;
            if parent.join("usr/bin/bash.exe").is_file() {
                Some(parent.into())
            } else if parent.parent()?.join("usr/bin/bash.exe").is_file() {
                Some(parent.parent()?.into())
            } else {
                None
            }
        })
        .unwrap_or_else(|| PathBuf::from("C:/Program Files/Git"))
});
static BASH: LazyLock<PathBuf> = LazyLock::new(|| {
    env::var_os("TERM_BASH")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                GIT_ROOT.join("usr/bin/bash.exe")
            } else {
                PathBuf::from("bash")
            }
        })
});
static PWSH: LazyLock<PathBuf> = LazyLock::new(|| {
    env::var_os("TERM_PWSH")
        .map(PathBuf::from)
        .or_else(|| which::which("pwsh").ok())
        .or_else(|| which::which("powershell").ok())
        .unwrap_or_else(|| "powershell.exe".into())
});
static PWSH_WORKER: LazyLock<String> = LazyLock::new(|| {
    let bytes: Vec<u8> = include_str!("pwsh_worker.ps1")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    STANDARD.encode(bytes)
});
static BASH_PATH: LazyLock<Option<std::ffi::OsString>> = LazyLock::new(|| {
    let mut dirs = vec![GIT_ROOT.join("usr/bin"), GIT_ROOT.join("mingw64/bin")];
    dirs.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    env::join_paths(dirs).ok()
});
static RTK: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    env::var_os("TERM_RTK")
        .map(PathBuf::from)
        .or_else(|| which::which("rtk").ok())
});
static RTK_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(^|[;&|(]\s*|\s)(git|gh|ls|tree|find|rg|diff|npm|npx|pnpm|bun|bunx|yarn|cargo|pytest|mypy|ruff|tsc|eslint|prettier|jest|vitest|playwright|next|docker|kubectl|go|dotnet|curl|wget|wc|pip|prisma|psql|aws)\b",
).unwrap()
});
static RTK_CACHE: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Windows only permits the handle-list entries to be supplied as inheritable.
// Keep their lifetime disjoint from other child creation in this process.
static SPAWN_LOCK: RwLock<()> = RwLock::new(());

fn spawn(command: &mut Command) -> io::Result<Child> {
    let _lock = SPAWN_LOCK.read().unwrap();
    command.spawn()
}

fn rewrite(command: &str, kind: Kind, raw: bool) -> Option<String> {
    if raw || kind == Kind::Pwsh || command.contains('\n') || !RTK_WORDS.is_match(command) {
        return None;
    }
    if let Some(v) = RTK_CACHE.lock().unwrap().get(command) {
        return (!v.is_empty()).then(|| v.clone());
    }
    let output = RTK.as_ref().and_then(|exe| {
        let mut builder = Command::new(exe);
        let child = spawn(
            hidden(&mut builder)
                .args(["rewrite", command])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
        .ok()?;
        #[cfg(windows)]
        let mut child = child;
        #[cfg(windows)]
        let _job = attach(&mut child).ok()?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        rx.recv_timeout(Duration::from_secs(3)).ok()?.ok()
    });
    let result = output
        .filter(|out| matches!(out.status.code(), Some(0 | 3)))
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|out| out.trim().to_owned())
        .filter(|out| !out.is_empty() && out != command);
    let mut cache = RTK_CACHE.lock().unwrap();
    if cache.len() >= 500 {
        cache.clear();
    }
    cache.insert(command.into(), result.clone().unwrap_or_default());
    result
}

fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command
}

#[cfg(windows)]
type Job = std::os::windows::io::OwnedHandle;

#[cfg(unix)]
#[derive(Clone)]
struct Job(std::sync::Arc<Mutex<Option<libc::pid_t>>>);

#[cfg(unix)]
impl Drop for Job {
    fn drop(&mut self) {
        let mut process = self.0.lock().unwrap();
        if let Some(pid) = process.take() {
            // Each child starts in a fresh process group before it runs.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
}

#[cfg(unix)]
fn new_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(unix)]
fn child_exited(child: &Child, nonblocking: bool) -> io::Result<bool> {
    // Leave the child waitable until its group is closed; reaping first could
    // allow another process to acquire the ID used for group termination.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOWAIT | if nonblocking { libc::WNOHANG } else { 0 };
    loop {
        if unsafe { libc::waitid(libc::P_PID, child.id(), &mut info, flags) } == 0 {
            return Ok(unsafe { info.si_pid() != 0 });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(windows)]
fn new_job() -> io::Result<Job> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Job::from_raw_handle(handle);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

#[cfg(windows)]
fn job_for(child: &Child) -> io::Result<Job> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    let job = new_job()?;
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

fn attach(child: &mut Child) -> io::Result<Job> {
    #[cfg(windows)]
    {
        job_for(child).inspect_err(|_| {
            let _ = child.kill();
            let _ = child.wait();
        })
    }
    #[cfg(unix)]
    {
        Ok(Job(std::sync::Arc::new(Mutex::new(Some(
            child.id() as libc::pid_t
        )))))
    }
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn output_pipe(kind: Kind) -> io::Result<(io::PipeReader, io::PipeWriter)> {
    #[cfg(windows)]
    if kind == Kind::Bash {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Pipes::CreatePipe;
        let mut read = std::ptr::null_mut();
        let mut write = std::ptr::null_mut();
        // The pipe starts non-inheritable; Command redirects only the write
        // handle to its child. Successful calls transfer both handles to Rust.
        if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 65_536) } != 0 {
            let read = unsafe { OwnedHandle::from_raw_handle(read) };
            let write = unsafe { OwnedHandle::from_raw_handle(write) };
            return Ok((read.into(), write.into()));
        }
    }
    let _ = kind;
    io::pipe()
}

// Define the completion function once. The user's eval remains at top level so
// Bash declarations, functions, and working-directory changes persist.
// Only unusual MSYS paths (such as /tmp) need `pwd -W`: its command substitution
// forks, which costs about 40 ms, so it runs once per directory. A PWD inherited
// in Windows form (C:/...) is already native.
const BASH_REPORT: &str = r#"__fastterm_report() {
    local __ft_cwd=$PWD
    if [[ ${OSTYPE-} == msys* || ${OSTYPE-} == cygwin* ]]; then
        case $__ft_cwd in
            /[a-zA-Z] | /[a-zA-Z]/* | //* | [a-zA-Z]:/*) ;;
            *)
                if [[ $__ft_cwd != "${__ft_pwd_key-}" ]]; then
                    __ft_pwd_key=$__ft_cwd
                    __ft_pwd_win=$(builtin pwd -W)
                fi
                __ft_cwd=$__ft_pwd_win ;;
        esac
    fi
    builtin printf '\n%s%s_%s__FT_END\n' "$2" "$1" "$__ft_cwd"
}
"#;

// Bash on Windows waits for pipe input by polling with growing sleeps, so a
// command sent after an idle spell sat unread for 8-11 ms. On a loopback socket
// it wakes at once. Each job arrives as `marker NUL command NUL`; the one-pass
// loop keeps a stray `break` or `continue` in the command away from this loop,
// and the command's stdin is /dev/null instead of the control channel.
const BASH_LOOP: &str = r#"while IFS= builtin read -r -d '' -u "$__ft_fd" __ft_mark && IFS= builtin read -r -d '' -u "$__ft_fd" __ft_cmd; do
    for __ft_once in 1; do builtin eval -- "$__ft_cmd"; done </dev/null
    __fastterm_report "$?" "$__ft_mark"
done"#;
const BASH_PIPE_MODE: &str = "__FASTTERM_PIPE_MODE__";

fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    (0..2u64)
        .map(|i| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u64(i ^ u64::from(process::id()));
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

// Asks Bash to connect back over /dev/tcp and prove the token. Falls back to
// stdin (the returned None) when the socket is off, refused, or not supported.
fn bash_socket(
    input: &mut ChildStdin,
    rx: &mpsc::Receiver<Vec<u8>>,
    pending: &mut Vec<u8>,
) -> Option<TcpStream> {
    if !cfg!(windows) || env::var_os("TERM_BASH_SOCKET").is_some_and(|v| v == "0") {
        return None;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    listener.set_nonblocking(true).ok()?;
    let token = token();
    let script = format!(
        "if {{ exec {{__ft_fd}}<>/dev/tcp/127.0.0.1/{port}; }} 2>/dev/null && builtin printf '%s\\0' {token} >&\"$__ft_fd\"; then\n{BASH_LOOP}\nelse builtin printf '%s\\n' {BASH_PIPE_MODE}; fi\n"
    );
    input.write_all(script.as_bytes()).ok()?;
    let expected = format!("{token}\0");
    let fallback = Finder::new(BASH_PIPE_MODE.as_bytes());
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let mut got = vec![0; expected.len()];
                if stream.set_nonblocking(false).is_ok()
                    && stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .is_ok()
                    && stream.read_exact(&mut got).is_ok()
                    && got == expected.as_bytes()
                    && stream.set_read_timeout(None).is_ok()
                    && stream.set_nodelay(true).is_ok()
                {
                    return Some(stream);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return None,
        }
        loop {
            match rx.try_recv() {
                Ok(chunk) => pending.extend(chunk),
                Err(mpsc::TryRecvError::Empty) => break,
                // Bash already exited; the first command reports it and restarts the shell.
                Err(mpsc::TryRecvError::Disconnected) => return None,
            }
        }
        if let Some(at) = fallback.find(pending) {
            let end = memchr(b'\n', &pending[at..]).map_or(pending.len(), |n| at + n + 1);
            pending.drain(at..end);
            return None;
        }
        thread::sleep(Duration::from_millis(1));
    }
    None
}

fn native_cwd(path: &str) -> PathBuf {
    crate::native_path(path).into_owned().into()
}

pub struct Session {
    child: Child,
    job: Option<Job>,
    input: ChildStdin,
    socket: Option<TcpStream>,
    rx: mpsc::Receiver<Vec<u8>>,
    kind: Kind,
    sequence: u64,
    pending: Vec<u8>,
    pub cwd: Option<PathBuf>,
}

struct Output {
    encoding: Vec<u8>,
    tail: VecDeque<u8>,
    limit: usize,
    seen: usize,
}

impl Output {
    fn new(limit: usize) -> Self {
        Self {
            encoding: Vec::new(),
            tail: VecDeque::new(),
            limit,
            seen: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.seen = self.seen.saturating_add(bytes.len());
        let head = self.limit * 2 / 5;
        let take = head.saturating_sub(self.encoding.len()).min(bytes.len());
        self.encoding.extend_from_slice(&bytes[..take]);
        let bytes = &bytes[take..];
        let tail_limit = self.limit - head;
        if bytes.len() >= tail_limit {
            self.tail.clear();
            self.tail.extend(&bytes[bytes.len() - tail_limit..]);
        } else {
            let trim = (self.tail.len() + bytes.len()).saturating_sub(tail_limit);
            self.tail.drain(..trim);
            self.tail.extend(bytes);
        }
    }

    fn finish(mut self) -> String {
        let omitted = self
            .seen
            .saturating_sub(self.encoding.len() + self.tail.len());
        if omitted > 0 {
            let mut text = String::from_utf8_lossy(&self.encoding).into_owned();
            text.push_str(&format!(
                "\n[term: {omitted} bytes omitted; filter the command to see them]\n"
            ));
            text.push_str(&String::from_utf8_lossy(self.tail.make_contiguous()));
            return text.replace('\r', "");
        }
        self.encoding.extend(self.tail);
        String::from_utf8_lossy(&self.encoding).replace('\r', "")
    }
}

struct RunResult {
    output: String,
    code: Option<i64>,
    timed_out: bool,
    ms: f64,
}

impl Session {
    fn start(kind: Kind, socket: bool) -> Result<Self> {
        let mut command = match kind {
            Kind::Bash => {
                let mut cmd = Command::new(&*BASH);
                cmd.args(["--noprofile", "--norc", "-s"]);
                if cfg!(windows)
                    && let Some(path) = BASH_PATH.as_ref()
                {
                    cmd.env("PATH", path);
                }
                cmd
            }
            Kind::Pwsh => {
                let mut cmd = Command::new(&*PWSH);
                cmd.args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-EncodedCommand",
                    &PWSH_WORKER,
                ])
                .env("TERM", "dumb");
                cmd
            }
            Kind::Direct => unreachable!("direct commands do not start a shell"),
        };
        #[cfg(unix)]
        new_process_group(&mut command);
        let (read, write) = output_pipe(kind).map_err(|e| e.to_string())?;
        let err = write.try_clone().map_err(|e| e.to_string())?;
        let mut child = spawn(
            hidden(&mut command)
                .envs([
                    ("LANG", "C.UTF-8"),
                    ("PYTHONIOENCODING", "utf-8"),
                    ("PYTHONUTF8", "1"),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::from(write))
                .stderr(Stdio::from(err)),
        )
        .map_err(|e| {
            format!(
                "Couldn't start {}: {e}",
                command.get_program().to_string_lossy()
            )
        })?;
        let job = attach(&mut child)
            .map_err(|e| format!("Couldn't isolate the shell process tree: {e}"))?;
        // Drop the command's copy of the write ends before reading the pipe.
        drop(command);
        let mut input = child.stdin.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(16);
        thread::spawn(move || {
            let mut pipe = read;
            let mut buffer = vec![0; if kind == Kind::Bash { 32_768 } else { 8192 }];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) if tx.send(buffer[..n].to_vec()).is_ok() => {}
                    _ => break,
                }
            }
        });
        let mut pending = Vec::new();
        let mut channel = None;
        if kind == Kind::Bash {
            input
                .write_all(BASH_REPORT.as_bytes())
                .map_err(|e| format!("Bash initialization failed: {e}"))?;
            // Only the long-lived primary sits idle between calls; a single-use batch
            // shell runs one command right away, so it skips the socket handshake.
            if socket {
                channel = bash_socket(&mut input, &rx, &mut pending);
            }
        }
        Ok(Self {
            child,
            job: Some(job),
            input,
            socket: channel,
            rx,
            kind,
            sequence: 0,
            pending,
            cwd: None,
        })
    }

    fn alive(&mut self) -> bool {
        #[cfg(windows)]
        return self.child.try_wait().is_ok_and(|status| status.is_none());
        #[cfg(unix)]
        return child_exited(&self.child, true).is_ok_and(|exited| !exited);
    }

    fn run(
        &mut self,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
        limit: usize,
    ) -> Result<RunResult> {
        if command.contains('\0') {
            return Err("The command contains a NUL byte.".into());
        }
        self.sequence += 1;
        let marker = format!("\n__FASTTERM_{}_{}_", self.child.id(), self.sequence);
        let t = Instant::now();
        let line = match self.kind {
            Kind::Bash => {
                let cd = cwd
                    .map(|p| format!("builtin cd -- {} && ", sh_quote(&slash(Path::new(p)))))
                    .unwrap_or_default();
                let body = format!("{cd}builtin eval -- {}", sh_quote(command));
                if body.contains('\0') {
                    return Err("The working directory contains a NUL byte.".into());
                }
                if self.socket.is_some() {
                    format!("{}\0{body}\0", &marker[1..])
                } else {
                    // stdin carries the protocol here, so a command that reads stdin gets /dev/null.
                    format!(
                        "{body} </dev/null; __fastterm_report \"$?\" {}\n",
                        &marker[1..]
                    )
                }
            }
            Kind::Pwsh => {
                let encoded = STANDARD.encode(command.as_bytes());
                let cd = cwd
                    .map(|p| STANDARD.encode(p.as_bytes()))
                    .unwrap_or_default();
                format!("{} {cd} {encoded}\n", &marker[1..])
            }
            Kind::Direct => unreachable!("direct commands do not use a shell session"),
        };
        match self.socket.as_mut() {
            Some(socket) => socket.write_all(line.as_bytes()),
            None => self.input.write_all(line.as_bytes()),
        }
        .map_err(|e| format!("Shell input failed: {e}"))?;
        let prefix = marker.as_bytes();
        let finder = Finder::new(prefix);
        let mut data = std::mem::take(&mut self.pending);
        let mut output = Output::new(limit);
        let mut code = None;
        let mut timed_out = false;
        let mut exited = false;
        loop {
            if let Some(at) = finder.find(&data) {
                output.push(&data[..at]);
                data.drain(..at + prefix.len());
                while memchr(b'\n', &data).is_none() {
                    match self.rx.recv_timeout(timeout.saturating_sub(t.elapsed())) {
                        Ok(chunk) => data.extend(chunk),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            timed_out = true;
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            exited = true;
                            break;
                        }
                    }
                }
                if let Some(end) = memchr(b'\n', &data) {
                    let content = String::from_utf8_lossy(&data[..end]);
                    if let Some((exit, cwd)) = content
                        .trim_end_matches('\r')
                        .strip_suffix("__FT_END")
                        .and_then(|s| s.split_once('_'))
                    {
                        code = exit.parse::<i64>().ok();
                        self.cwd = Some(native_cwd(cwd));
                        self.pending = data.split_off(end + 1);
                        break;
                    }
                    output.push(prefix);
                    output.push(&data[..=end]);
                    data.drain(..=end);
                    continue;
                }
                output.push(&data);
                break;
            }
            let keep = prefix.len().saturating_sub(1);
            if data.len() > keep {
                let cutoff = data.len() - keep;
                output.push(&data[..cutoff]);
                data.drain(..cutoff);
            }
            match self.rx.recv_timeout(timeout.saturating_sub(t.elapsed())) {
                Ok(chunk) => {
                    data.extend(chunk);
                    if t.elapsed() >= timeout {
                        timed_out = true;
                        output.push(&data);
                        break;
                    }
                }
                Err(e) => {
                    timed_out = e == mpsc::RecvTimeoutError::Timeout;
                    exited = !timed_out;
                    output.push(&data);
                    break;
                }
            }
        }
        let mut output = output.finish();
        if exited {
            output.push_str("\n[term: shell exited]");
        }
        if timed_out || exited {
            drop(self.job.take());
            let _ = self.child.kill();
            self.cwd = None;
        }
        Ok(RunResult {
            output,
            code,
            timed_out,
            ms: t.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            drop(job);
        } else {
            let _ = self.child.kill();
        }
        #[cfg(unix)]
        let _ = self.child.wait();
    }
}

// Short commands finish in well under a millisecond, so show hundredths below 10 ms.
fn ms_text(ms: f64) -> String {
    if ms < 10.0 {
        format!("{ms:.2}")
    } else {
        format!("{}", ms.round() as u64)
    }
}

fn formatted(result: RunResult, rtk: bool, timeout_action: &str) -> (String, bool) {
    let text = result.output.trim_end();
    let status = if result.timed_out {
        format!("[timed out; {timeout_action} · {}ms]", ms_text(result.ms))
    } else {
        let code = result
            .code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        format!(
            "[exit {code} · {}ms{}]",
            ms_text(result.ms),
            if rtk { " · rtk" } else { "" }
        )
    };
    (
        if text.is_empty() {
            status
        } else {
            format!("{text}\n{status}")
        },
        result.timed_out || result.code != Some(0),
    )
}

fn timeout(args: &Value) -> Duration {
    Duration::from_millis(number(args, "timeout_ms", 120_000).min(86_400_000) as u64)
}

// Start a primary shell ahead of its first command (the server does this at launch).
pub fn prestart(kind: Kind) -> Option<Session> {
    Session::start(kind, true).ok()
}

pub fn run_primary(
    kind: Kind,
    session: &mut Option<Session>,
    args: &Value,
) -> Result<(String, bool)> {
    let cmd = string(args, "command")?;
    if session.as_mut().is_none_or(|s| !s.alive()) || flag(args, "restart") {
        drop(session.take());
        *session = Some(Session::start(kind, true)?);
    }
    let condensed = rewrite(cmd, kind, flag(args, "raw"));
    let r = session.as_mut().unwrap().run(
        condensed.as_deref().unwrap_or(cmd),
        args["cwd"].as_str(),
        timeout(args),
        MAX_OUT.saturating_sub(100),
    );
    if !r.as_ref().is_ok_and(|r| !r.timed_out && r.code.is_some()) {
        drop(session.take());
    }
    r.map(|result| formatted(result, condensed.is_some(), "shell restarted"))
}

struct Pool {
    clean: Mutex<Vec<Session>>,
    filling: Mutex<()>,
    kind: Kind,
    size: AtomicUsize,
    adaptive: bool,
}

impl Pool {
    fn fill(&'static self) {
        thread::spawn(move || {
            let Ok(_token) = self.filling.try_lock() else {
                return;
            };
            loop {
                if self.clean.lock().unwrap().len() >= self.size.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(session) = Session::start(self.kind, false) else {
                    break;
                };
                self.clean.lock().unwrap().push(session);
            }
        });
    }

    fn take(&'static self) -> Result<Session> {
        let spare = self.clean.lock().unwrap().pop();
        spare.map_or_else(|| Session::start(self.kind, false), Ok)
    }

    fn prepare(&'static self, demand: usize) {
        if self.adaptive {
            self.size.fetch_max(demand.min(12), Ordering::Relaxed);
        }
        if self.size.load(Ordering::Relaxed) > self.clean.lock().unwrap().len() {
            self.fill();
        }
    }
}

fn pool(kind: Kind) -> &'static Pool {
    static BASH_POOL: OnceLock<Pool> = OnceLock::new();
    static PWSH_POOL: OnceLock<Pool> = OnceLock::new();
    let (cell, key, size) = match kind {
        Kind::Bash => (&BASH_POOL, "TERM_SPARES", 2),
        Kind::Pwsh => (&PWSH_POOL, "TERM_PWSH_SPARES", 1),
        Kind::Direct => unreachable!("direct commands do not need a shell pool"),
    };
    cell.get_or_init(|| Pool {
        clean: Mutex::new(Vec::new()),
        filling: Mutex::new(()),
        kind,
        size: AtomicUsize::new(env_number(key, size, 16)),
        adaptive: env::var_os(key).is_none(),
    })
}

pub fn prime_bash_spares() {
    pool(Kind::Bash).prepare(0);
}

fn native_spec<'a>(item: &'a Value, cwd: &Path) -> Result<(PathBuf, Vec<&'a str>)> {
    let args = item["argv"]
        .as_array()
        .ok_or("Provide argv as an array of strings.")?;
    let (program, args) = args
        .split_first()
        .ok_or("argv must include an executable.")?;
    let program = program.as_str().ok_or("argv must contain strings.")?;
    if program.is_empty() || program.contains('\0') {
        return Err("Provide a valid executable name in argv.".into());
    }
    let path = Path::new(program);
    let path = if path.is_absolute() || path.components().count() > 1 {
        let base = resolve(cwd, program);
        if cfg!(windows) && base.extension().is_none() {
            base.with_extension("exe")
        } else {
            base
        }
    } else {
        which::which_in(program, env::var_os("PATH"), cwd)
            .map_err(|_| format!("Executable not found: {program}"))?
    };
    if cfg!(windows)
        && !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return Err("Native argv requires an .exe; use a shell command for scripts.".into());
    }
    if !path.is_file() {
        return Err(format!("Executable not found: {}", slash(&path)));
    }
    let args: Result<Vec<&str>> = args
        .iter()
        .map(|arg| {
            let text = arg.as_str().ok_or("argv must contain strings.")?;
            if text.contains('\0') {
                return Err("NUL in a process argument.".into());
            }
            Ok(text)
        })
        .collect();
    Ok((path, args?))
}

// The parent attaches this worker to a kill-on-close Job before sending input.
// Its executable then inherits that Job before it can launch other processes.
#[cfg(windows)]
pub fn native_worker() -> ! {
    let status = (|| -> Result<ExitStatus> {
        let mut line = String::new();
        io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let args: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        let cwd = Path::new(string(&args, "cwd")?);
        let (program, args) = native_spec(&args, cwd)?;
        hidden(&mut Command::new(program))
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .status()
            .map_err(|e| e.to_string())
    })();
    match status {
        Ok(status) => process::exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("{error}");
            process::exit(127);
        }
    }
}

enum NativeEvent {
    Bytes(Vec<u8>),
    Eof,
    Status(io::Result<ExitStatus>),
}

enum NativeChild {
    #[cfg(windows)]
    Rust(Child),
    #[cfg(windows)]
    Windows(std::os::windows::io::OwnedHandle),
    #[cfg(unix)]
    Unix(Child, Job),
}

impl NativeChild {
    fn wait(self) -> io::Result<ExitStatus> {
        match self {
            #[cfg(windows)]
            Self::Rust(mut child) => child.wait(),
            #[cfg(windows)]
            Self::Windows(child) => crate::native_windows::wait(child),
            #[cfg(unix)]
            Self::Unix(mut child, job) => {
                let exited = child_exited(&child, false);
                drop(job);
                let status = child.wait();
                exited.and(status)
            }
        }
    }
}

#[cfg(windows)]
fn launch_native(
    cwd: &Path,
    program: &Path,
    arguments: &[&str],
) -> Result<(io::PipeReader, Job, NativeChild)> {
    let (read, write) = output_pipe(Kind::Bash).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    if env::var_os("TERM_NATIVE_WORKER").is_none() {
        let launched = new_job().and_then(|job| {
            let _lock = SPAWN_LOCK.write().unwrap();
            crate::native_windows::spawn(program, arguments, cwd, &write, &job)
                .map(|child| (job, child))
        });
        match launched {
            Ok((job, child)) => return Ok((read, job, NativeChild::Windows(child))),
            Err(error) if env::var_os("TERM_NATIVE_REQUIRE_DIRECT").is_some() => {
                return Err(error.to_string());
            }
            Err(_) => {}
        }
    }

    let request = json!({"cwd": cwd, "argv": std::iter::once(slash(program))
        .chain(arguments.iter().map(|arg| (*arg).to_owned())).collect::<Vec<_>>()});
    let err = write.try_clone().map_err(|e| e.to_string())?;
    let mut launcher = Command::new(env::current_exe().map_err(|e| e.to_string())?);
    let mut child = spawn(
        hidden(&mut launcher)
            .arg("--native-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(write))
            .stderr(Stdio::from(err)),
    )
    .map_err(|e| e.to_string())?;
    drop(launcher);
    let job = attach(&mut child).map_err(|e| e.to_string())?;
    {
        let mut input = child.stdin.take().unwrap();
        serde_json::to_writer(&mut input, &request).map_err(|e| e.to_string())?;
        input.write_all(b"\n").map_err(|e| e.to_string())?;
    }
    Ok((read, job, NativeChild::Rust(child)))
}

#[cfg(unix)]
fn launch_native(
    cwd: &Path,
    program: &Path,
    arguments: &[&str],
) -> Result<(io::PipeReader, Job, NativeChild)> {
    let (read, write) = output_pipe(Kind::Bash).map_err(|error| error.to_string())?;
    let err = write.try_clone().map_err(|error| error.to_string())?;
    let mut launcher = Command::new(program);
    new_process_group(&mut launcher);
    let mut child = spawn(
        launcher
            .args(arguments)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(write))
            .stderr(Stdio::from(err)),
    )
    .map_err(|error| error.to_string())?;
    let job = attach(&mut child).map_err(|error| error.to_string())?;
    Ok((read, job.clone(), NativeChild::Unix(child, job)))
}

fn run_native(cwd: &Path, item: &Value, timeout: Duration, limit: usize) -> Result<RunResult> {
    let t = Instant::now();
    let (program, arguments) = native_spec(item, cwd)?;
    let (mut read, job, child) = launch_native(cwd, &program, &arguments)?;
    let mut job = Some(job);
    let (sender, events) = mpsc::sync_channel(16);
    let pipe = sender.clone();
    thread::spawn(move || {
        let mut buffer = [0; 32_768];
        loop {
            match read.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) if pipe.send(NativeEvent::Bytes(buffer[..n].to_vec())).is_err() => return,
                Ok(_) => {}
            }
        }
        let _ = pipe.send(NativeEvent::Eof);
    });
    thread::spawn(move || {
        let _ = sender.send(NativeEvent::Status(child.wait()));
    });
    let mut output = Output::new(limit);
    let mut code = None;
    let mut eof = false;
    let mut timed_out = false;
    loop {
        match events.recv_timeout(timeout.saturating_sub(t.elapsed())) {
            Ok(NativeEvent::Bytes(bytes)) => output.push(&bytes),
            Ok(NativeEvent::Eof) => eof = true,
            Ok(NativeEvent::Status(status)) => {
                code = status
                    .map_err(|e| e.to_string())?
                    .code()
                    .map(i64::from)
                    .or(Some(1));
                drop(job.take());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                timed_out = true;
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if eof && code.is_some() {
            break;
        }
        if t.elapsed() >= timeout {
            timed_out = true;
            break;
        }
    }
    Ok(RunResult {
        output: output.finish(),
        code,
        timed_out,
        ms: t.elapsed().as_secs_f64() * 1000.0,
    })
}

pub fn run_native_primary(root: &Path, args: &Value) -> Result<(String, bool)> {
    if args.get("command").is_some() || args.get("shell").is_some() {
        return Err("Choose either argv or a shell command.".into());
    }
    let cwd = args["cwd"]
        .as_str()
        .map_or_else(|| root.to_path_buf(), |cwd| resolve(root, cwd));
    run_native(&cwd, args, timeout(args), MAX_OUT.saturating_sub(100))
        .map(|result| formatted(result, false, "process tree terminated"))
}

// A background shell command runs in a spare shell that starts in the current directory. The
// persistent shell stays free for other calls, and a timeout only stops this one shell.
pub fn run_isolated(cwd: &Path, args: &Value) -> Result<(String, bool)> {
    let kind = Kind::of(args);
    let cmd = string(args, "command")?;
    let cwd_text = slash(cwd);
    let directory = args["cwd"].as_str().unwrap_or(&cwd_text);
    let condensed = rewrite(cmd, kind, flag(args, "raw"));
    let pool = pool(kind);
    let mut session = pool.take()?;
    pool.prepare(0);
    let result = session.run(
        condensed.as_deref().unwrap_or(cmd),
        Some(directory),
        timeout(args),
        MAX_OUT.saturating_sub(100),
    )?;
    Ok(formatted(
        result,
        condensed.is_some(),
        "background shell stopped",
    ))
}

pub fn run_batch(cwd: &Path, args: &Value) -> Result<(String, bool)> {
    if args.get("argv").is_some() {
        return Err("Use either one argv job or a commands batch.".into());
    }
    let commands = args["commands"].as_array().ok_or("Provide commands.")?;
    let default = Kind::of(args);
    let cwd_text = slash(cwd);
    let base = args["cwd"].as_str().unwrap_or(&cwd_text);
    let per = (*MAX_OUT / commands.len().max(1)).max(128);
    let bash_count = commands
        .iter()
        .filter(|item| {
            item.get("argv").is_none() && Kind::with_default(item, default) == Kind::Bash
        })
        .count();
    let pwsh_count = commands
        .iter()
        .filter(|item| {
            item.get("argv").is_none() && Kind::with_default(item, default) == Kind::Pwsh
        })
        .count();
    let execute = |(i, item): (usize, &Value)| {
        let cmd = item.as_str().or_else(|| item["command"].as_str());
        let label: String = cmd
            .or_else(|| item["argv"].get(0).and_then(Value::as_str))
            .unwrap_or_default()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(100)
            .collect();
        let kind = Kind::with_default(item, default);
        let result = (|| {
            if item.get("argv").is_some() {
                if cmd.is_some() || item.get("shell").is_some() {
                    return Err("Choose either an argv job or a shell command.".into());
                }
                let directory = resolve(cwd, item["cwd"].as_str().unwrap_or(base));
                return run_native(
                    &directory,
                    item,
                    timeout(args),
                    per.saturating_sub(100).max(64),
                )
                .map(|result| formatted(result, false, "process tree terminated"));
            }
            let cmd = cmd.ok_or("Provide a command.")?;
            let directory = item["cwd"].as_str().unwrap_or(base);
            let limit = per.saturating_sub(100).max(64);
            if kind == Kind::Direct {
                return direct::run(cwd, cmd, Some(directory), timeout(args), limit);
            }
            let condensed = rewrite(cmd, kind, flag(args, "raw"));
            let mut session = pool(kind).take()?;
            let result = session.run(
                condensed.as_deref().unwrap_or(cmd),
                Some(directory),
                timeout(args),
                limit,
            )?;
            Ok(formatted(result, condensed.is_some(), "shell restarted"))
        })();
        let (body, error) = result.unwrap_or_else(|e| (format!("term error: {e}"), true));
        (format!("### [{}] {label}\n{body}", i + 1), error)
    };
    let results: Vec<_> = if commands.len() == 1 {
        commands.iter().enumerate().map(execute).collect()
    } else {
        commands.par_iter().enumerate().map(execute).collect()
    };
    if bash_count > 0 {
        pool(Kind::Bash).prepare(bash_count.saturating_mul(2));
    }
    if pwsh_count > 0 {
        pool(Kind::Pwsh).prepare(pwsh_count);
    }
    Ok((
        results
            .iter()
            .map(|r| r.0.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        results.iter().any(|r| r.1),
    ))
}
