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
    collections::HashSet,
    env,
    ffi::OsStr,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{self, ExitStatus},
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::process::{Child, ChildStdin, Command, Stdio};
#[cfg(windows)]
use std::process::{Command, Stdio};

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
    let mut ssd_dirs = Vec::new();
    let mut hdd_dirs = Vec::new();
    let mut seen = HashSet::new();

    let raw_path = env::var_os("PATH").unwrap_or_default();
    let candidates = [GIT_ROOT.join("usr/bin"), GIT_ROOT.join("mingw64/bin")]
        .into_iter()
        .chain(env::split_paths(&raw_path));

    for dir in candidates {
        let s = dir.to_string_lossy();
        let trimmed = s.trim().trim_end_matches(['\\', '/']);
        if trimmed.is_empty() || (trimmed.len() == 2 && trimmed.as_bytes()[1] == b':') {
            continue;
        }
        let key = if cfg!(windows) {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_owned()
        };
        if !seen.insert(key.clone()) || !dir.is_dir() {
            continue;
        }
        if cfg!(windows) && (key.starts_with("d:") || key.starts_with("e:")) {
            hdd_dirs.push(dir);
        } else {
            ssd_dirs.push(dir);
        }
    }
    ssd_dirs.extend(hdd_dirs);
    env::join_paths(ssd_dirs).ok()
});
static RTK_ENABLED: LazyLock<bool> = LazyLock::new(|| {
    let enabled_by_env = env::var_os("TERM_RTK").is_none_or(|v| v != "0" && v != "false");
    let has_rtk = env::var_os("TERM_RTK")
        .filter(|v| v != "1" && v != "0" && v != "true" && v != "false")
        .map(PathBuf::from)
        .or_else(|| which::which("rtk").ok())
        .is_some();
    enabled_by_env && has_rtk
});

static PWSH_STATEFUL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\$(env|global|script|PSDefaultParameterValues|ErrorActionPreference|ProgressPreference|OutputEncoding|PSStyle)\b|\b(global|script|env|variable|function|alias):|\b(Set-Location|Push-Location|Pop-Location|cd|sl|chdir|Import-Module|Remove-Module|ipmo|rmo|Set-Alias|New-Alias|Remove-Alias|sal|nal|Set-Variable|New-Variable|Remove-Variable|sv|nv|rv|Set-Item|Remove-Item|New-Item|Clear-Item|Invoke-Expression|iex|Add-Type|Set-StrictMode|Set-PSDebug)\b|\[(System\.)?(Environment|Console|IO\.Directory)\]::|(^|[;&|]\s*)\.\s+)",
    )
    .unwrap()
});

fn can_recycle_session(cmd: &str, kind: Kind) -> bool {
    match kind {
        Kind::Bash => crate::rtk::is_bash_stateless(cmd),
        Kind::Pwsh => !PWSH_STATEFUL_RE.is_match(cmd),
        Kind::Direct => false,
    }
}

fn same_dir(current: &Path, requested: &str) -> bool {
    let req = native_cwd(requested);
    if cfg!(windows) {
        let a = slash(current);
        let b = slash(&req);
        a.trim_end_matches('/')
            .eq_ignore_ascii_case(b.trim_end_matches('/'))
    } else {
        current == req
    }
}

fn rewrite(command: &str, kind: Kind, raw: bool) -> Option<String> {
    if raw || kind != Kind::Bash || !*RTK_ENABLED {
        return None;
    }
    crate::rtk::rewrite_command(command)
}

#[cfg(windows)]
fn hidden(command: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    command
}

#[cfg(windows)]
pub(crate) type Job = std::os::windows::io::OwnedHandle;

#[cfg(unix)]
#[derive(Clone)]
pub(crate) struct Job(std::sync::Arc<Mutex<Option<libc::pid_t>>>);

pub(crate) type SharedJob = Arc<Mutex<Option<Job>>>;

/// Cooperative + hard-kill cancellation handle for background jobs (`cancel_job_id`).
#[derive(Default)]
pub(crate) struct CancelHandle {
    cancelled: AtomicBool,
    jobs: Mutex<Vec<SharedJob>>,
}

impl CancelHandle {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn register(&self, job: &SharedJob) -> bool {
        let mut list = self.jobs.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) {
            drop(job.lock().unwrap().take());
            return false;
        }
        list.push(job.clone());
        true
    }

    pub fn unregister(&self, job: &SharedJob) {
        let mut list = self.jobs.lock().unwrap();
        list.retain(|j| !Arc::ptr_eq(j, job));
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let jobs = std::mem::take(&mut *self.jobs.lock().unwrap());
        for j in jobs {
            drop(j.lock().unwrap().take());
        }
    }
}

#[cfg(unix)]
impl Drop for Job {
    fn drop(&mut self) {
        let mut process = self.0.lock().unwrap();
        if let Some(pid) = process.take() {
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
pub(crate) fn new_job() -> io::Result<Job> {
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

#[cfg(unix)]
fn attach(child: &mut Child) -> io::Result<Job> {
    Ok(Job(std::sync::Arc::new(Mutex::new(Some(
        child.id() as libc::pid_t
    )))))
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
        // 512 KiB pipe buffer slashes kernel round-trips on large (64 MiB+) streams.
        if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 524_288) } != 0 {
            let read = unsafe { OwnedHandle::from_raw_handle(read) };
            let write = unsafe { OwnedHandle::from_raw_handle(write) };
            return Ok((read.into(), write.into()));
        }
    }
    let _ = kind;
    io::pipe()
}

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

struct HandshakeGuard {
    active: AtomicBool,
    addr: SocketAddr,
    notify: Mutex<Option<mpsc::Sender<Option<TcpStream>>>>,
}

impl HandshakeGuard {
    fn abort(&self) {
        if self.active.swap(false, Ordering::AcqRel) {
            if let Some(tx) = self.notify.lock().unwrap().take() {
                let _ = tx.send(None);
            }
            let _ = TcpStream::connect(self.addr);
        }
    }
}

fn prepare_bash_socket() -> Option<(TcpListener, SocketAddr, String)> {
    if !cfg!(windows) || env::var_os("TERM_BASH_SOCKET").is_some_and(|v| v == "0") {
        return None;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let addr = listener.local_addr().ok()?;
    Some((listener, addr, token()))
}

fn await_bash_socket(
    input: &mut impl Write,
    listener: TcpListener,
    token: String,
    guard: Arc<HandshakeGuard>,
    done_rx: mpsc::Receiver<Option<TcpStream>>,
) -> Option<TcpStream> {
    let port = guard.addr.port();
    let script = format!(
        "if {{ exec {{__ft_fd}}<>/dev/tcp/127.0.0.1/{port}; }} 2>/dev/null && builtin printf '%s\\0' {token} >&\"$__ft_fd\"; then\n{BASH_LOOP}\nelse builtin printf '%s\\n' {BASH_PIPE_MODE}; fi\n"
    );
    if input.write_all(script.as_bytes()).is_err() {
        guard.abort();
        return None;
    }
    let expected = format!("{token}\0");
    let guard_bg = guard.clone();
    thread::spawn(move || {
        while guard_bg.active.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    if !guard_bg.active.load(Ordering::Acquire) {
                        break;
                    }
                    let mut got = vec![0; expected.len()];
                    if stream.set_read_timeout(Some(Duration::from_secs(5))).is_ok()
                        && stream.read_exact(&mut got).is_ok()
                        && got == expected.as_bytes()
                        && stream.set_read_timeout(None).is_ok()
                        && stream.set_nodelay(true).is_ok()
                    {
                        if guard_bg.active.swap(false, Ordering::AcqRel)
                            && let Some(tx) = guard_bg.notify.lock().unwrap().take()
                        {
                            let _ = tx.send(Some(stream));
                        }
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        guard_bg.abort();
    });
    match done_rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Some(stream)) => Some(stream),
        _ => {
            guard.abort();
            None
        }
    }
}

fn native_cwd(path: &str) -> PathBuf {
    crate::native_path(path).into_owned().into()
}

enum ShellProcess {
    #[cfg(windows)]
    Windows(crate::native_windows::NativeProcess),
    #[cfg(unix)]
    Unix(Child),
}

impl ShellProcess {
    fn id(&self) -> u32 {
        match self {
            #[cfg(windows)]
            Self::Windows(p) => p.id(),
            #[cfg(unix)]
            Self::Unix(c) => c.id(),
        }
    }

    fn alive(&mut self) -> bool {
        match self {
            #[cfg(windows)]
            Self::Windows(p) => p.alive(),
            #[cfg(unix)]
            Self::Unix(c) => child_exited(c, true).is_ok_and(|exited| !exited),
        }
    }

    fn kill(&mut self) {
        match self {
            #[cfg(windows)]
            Self::Windows(p) => p.kill(),
            #[cfg(unix)]
            Self::Unix(c) => {
                let _ = c.kill();
            }
        }
    }
}

#[cfg(windows)]
type ShellInput = io::PipeWriter;
#[cfg(unix)]
type ShellInput = ChildStdin;

pub struct Session {
    child: ShellProcess,
    job: SharedJob,
    input: ShellInput,
    socket: Option<TcpStream>,
    rx: mpsc::Receiver<Vec<u8>>,
    recycle: mpsc::SyncSender<Vec<u8>>,
    kind: Kind,
    sequence: u64,
    pending: Vec<u8>,
    pub cwd: Option<PathBuf>,
}

/// Contiguous head + tail output clipper (replaces VecDeque byte-by-byte extend with memcpy slices).
struct Output {
    head: Vec<u8>,
    tail: Vec<u8>,
    limit: usize,
    seen: usize,
}

impl Output {
    fn new(limit: usize) -> Self {
        Self {
            head: Vec::new(),
            tail: Vec::new(),
            limit,
            seen: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.seen = self.seen.saturating_add(bytes.len());
        let head_limit = self.limit * 2 / 5;
        let take = head_limit.saturating_sub(self.head.len()).min(bytes.len());
        if take > 0 {
            self.head.extend_from_slice(&bytes[..take]);
        }
        let rest = &bytes[take..];
        if rest.is_empty() {
            return;
        }
        let tail_limit = self.limit - head_limit;
        if tail_limit == 0 {
            return;
        }
        if rest.len() >= tail_limit {
            self.tail.clear();
            self.tail
                .extend_from_slice(&rest[rest.len() - tail_limit..]);
        } else {
            let total = self.tail.len() + rest.len();
            if total > tail_limit {
                let trim = total - tail_limit;
                let keep = self.tail.len() - trim;
                self.tail.copy_within(trim.., 0);
                self.tail.truncate(keep);
            }
            self.tail.extend_from_slice(rest);
        }
    }

    fn finish(mut self) -> String {
        let omitted = self
            .seen
            .saturating_sub(self.head.len() + self.tail.len());
        if omitted > 0 {
            let mut text = String::from_utf8_lossy(&self.head).into_owned();
            text.push_str(&format!(
                "\n[term: {omitted} bytes omitted; filter the command to see them]\n"
            ));
            text.push_str(&String::from_utf8_lossy(&self.tail));
            return if text.as_bytes().contains(&b'\r') {
                text.replace('\r', "")
            } else {
                text
            };
        }
        if !self.tail.is_empty() {
            self.head.extend_from_slice(&self.tail);
        }
        // Fast path: zero copy & zero allocation when output is valid UTF-8 with no '\r'!
        if memchr(b'\r', &self.head).is_none() {
            match String::from_utf8(self.head) {
                Ok(s) => return s,
                Err(e) => return String::from_utf8_lossy(e.as_bytes()).into_owned(),
            }
        }
        String::from_utf8_lossy(&self.head).replace('\r', "")
    }
}

struct RunResult {
    output: String,
    code: Option<i64>,
    timed_out: bool,
    ms: f64,
}

impl Session {
    fn start(kind: Kind, socket: bool, persistent: bool) -> Result<Self> {
        let (read, write) = output_pipe(kind).map_err(|e| e.to_string())?;

        #[cfg(windows)]
        let (child, job, mut input) = {
            let (in_read, in_write) = io::pipe().map_err(|e| e.to_string())?;
            let job = new_job().map_err(|e| format!("Couldn't create job object: {e}"))?;
            let iso_val = if persistent { "0" } else { "1" };
            let (program, args, envs): (&Path, Vec<&str>, Vec<(&str, &OsStr)>) = match kind {
                Kind::Bash => {
                    let mut envs: Vec<(&str, &OsStr)> = vec![
                        ("LANG", OsStr::new("C.UTF-8")),
                        ("PYTHONIOENCODING", OsStr::new("utf-8")),
                        ("PYTHONUTF8", OsStr::new("1")),
                    ];
                    if let Some(path) = BASH_PATH.as_ref() {
                        envs.push(("PATH", path.as_os_str()));
                    }
                    (BASH.as_path(), vec!["--noprofile", "--norc", "-s"], envs)
                }
                Kind::Pwsh => (
                    PWSH.as_path(),
                    vec![
                        "-NoLogo",
                        "-NoProfile",
                        "-NonInteractive",
                        "-OutputFormat",
                        "Text",
                        "-EncodedCommand",
                        PWSH_WORKER.as_str(),
                    ],
                    vec![
                        ("LANG", OsStr::new("C.UTF-8")),
                        ("PYTHONIOENCODING", OsStr::new("utf-8")),
                        ("PYTHONUTF8", OsStr::new("1")),
                        ("TERM", OsStr::new("dumb")),
                        ("FT_ISOLATED", OsStr::new(iso_val)),
                    ],
                ),
                Kind::Direct => unreachable!("direct commands do not start a shell"),
            };
            let proc = crate::native_windows::spawn_ex(
                program,
                &args,
                None,
                crate::native_windows::StdHandle::Handle(&in_read),
                crate::native_windows::StdHandle::Handle(&write),
                None,
                &envs,
                Some(&job),
            )
            .map_err(|e| format!("Couldn't start {}: {e}", program.to_string_lossy()))?;
            drop(in_read);
            drop(write);
            (ShellProcess::Windows(proc), job, in_write)
        };

        #[cfg(unix)]
        let (child, job, mut input) = {
            let mut command = match kind {
                Kind::Bash => {
                    let mut cmd = Command::new(&*BASH);
                    cmd.args(["--noprofile", "--norc", "-s"]);
                    cmd
                }
                Kind::Pwsh => {
                    let mut cmd = Command::new(&*PWSH);
                    cmd.args([
                        "-NoLogo",
                        "-NoProfile",
                        "-NonInteractive",
                        "-OutputFormat",
                        "Text",
                        "-EncodedCommand",
                        &PWSH_WORKER,
                    ])
                    .env("TERM", "dumb")
                    .env("FT_ISOLATED", if persistent { "0" } else { "1" });
                    cmd
                }
                Kind::Direct => unreachable!("direct commands do not start a shell"),
            };
            new_process_group(&mut command);
            let err = write.try_clone().map_err(|e| e.to_string())?;
            let mut child = command
                .envs([
                    ("LANG", "C.UTF-8"),
                    ("PYTHONIOENCODING", "utf-8"),
                    ("PYTHONUTF8", "1"),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::from(write))
                .stderr(Stdio::from(err))
                .spawn()
                .map_err(|e| {
                    format!(
                        "Couldn't start {}: {e}",
                        command.get_program().to_string_lossy()
                    )
                })?;
            let job = attach(&mut child)
                .map_err(|e| format!("Couldn't isolate the shell process tree: {e}"))?;
            let input = child.stdin.take().unwrap();
            (ShellProcess::Unix(child), job, input)
        };

        let socket_prep = if kind == Kind::Bash && socket {
            prepare_bash_socket()
        } else {
            None
        };
        let (handshake, done_rx, listener_tok) = match socket_prep {
            Some((listener, addr, tok)) => {
                let (done_tx, done_rx) = mpsc::channel();
                let guard = Arc::new(HandshakeGuard {
                    active: AtomicBool::new(true),
                    addr,
                    notify: Mutex::new(Some(done_tx)),
                });
                (Some(guard), Some(done_rx), Some((listener, tok)))
            }
            None => (None, None, None),
        };
        let handshake_reader = handshake.clone();
        let chunk_cap = if kind == Kind::Bash { 131_072 } else { 16_384 };
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(8);
        for _ in 0..4 {
            let _ = recycle_tx.try_send(Vec::with_capacity(chunk_cap));
        }
        thread::spawn(move || {
            let mut pipe = read;
            let fallback = handshake_reader
                .as_ref()
                .map(|_| Finder::new(BASH_PIPE_MODE.as_bytes()));
            let mut probe = Vec::new();
            loop {
                let mut buf = recycle_rx
                    .try_recv()
                    .unwrap_or_else(|_| Vec::with_capacity(chunk_cap));
                if buf.capacity() < chunk_cap {
                    buf.reserve(chunk_cap - buf.capacity());
                }
                buf.resize(chunk_cap, 0);
                match pipe.read(&mut buf) {
                    Ok(0) => {
                        if let Some(ref guard) = handshake_reader {
                            guard.abort();
                        }
                        break;
                    }
                    Ok(n) => {
                        buf.truncate(n);
                        if let Some(ref guard) = handshake_reader
                            && guard.active.load(Ordering::Acquire)
                        {
                            probe.extend_from_slice(&buf);
                            if let Some(at) = fallback.as_ref().unwrap().find(&probe) {
                                let end = memchr(b'\n', &probe[at..])
                                    .map_or(probe.len(), |k| at + k + 1);
                                probe.drain(at..end);
                                guard.abort();
                                buf.clear();
                                buf.extend_from_slice(&probe);
                                probe.clear();
                            } else if probe.len() > 64 {
                                let keep = BASH_PIPE_MODE.len();
                                let drop_n = probe.len() - keep;
                                probe.drain(..drop_n);
                            }
                        }
                        if !buf.is_empty() && tx.send(buf).is_err() {
                            break;
                        }
                    }
                    _ => {
                        if let Some(ref guard) = handshake_reader {
                            guard.abort();
                        }
                        break;
                    }
                }
            }
        });
        let pending = Vec::new();
        let mut channel = None;
        if kind == Kind::Bash {
            input
                .write_all(BASH_REPORT.as_bytes())
                .map_err(|e| format!("Bash initialization failed: {e}"))?;
            if let (Some(guard), Some(done_rx), Some((listener, tok))) =
                (handshake, done_rx, listener_tok)
            {
                channel = await_bash_socket(&mut input, listener, tok, guard, done_rx);
            }
        }
        let mut session = Self {
            child,
            job: Arc::new(Mutex::new(Some(job))),
            input,
            socket: channel,
            rx,
            recycle: recycle_tx,
            kind,
            sequence: 0,
            pending,
            cwd: None,
        };
        if kind == Kind::Pwsh && !persistent {
            let _ = session.run("'warm'", None, Duration::from_secs(10), 128);
        }
        Ok(session)
    }

    fn alive(&mut self) -> bool {
        self.child.alive()
    }

    fn recycle_buf(&self, mut buf: Vec<u8>) {
        buf.clear();
        let _ = self.recycle.try_send(buf);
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
        let effective_cwd = cwd.filter(|req| {
            !self
                .cwd
                .as_ref()
                .is_some_and(|cur| same_dir(cur, req))
        });
        let line = match self.kind {
            Kind::Bash => {
                let cd = effective_cwd
                    .map(|p| format!("builtin cd -- {} && ", sh_quote(&slash(Path::new(p)))))
                    .unwrap_or_default();
                let body = format!("{cd}builtin eval -- {}", sh_quote(command));
                if body.contains('\0') {
                    return Err("The working directory contains a NUL byte.".into());
                }
                if self.socket.is_some() {
                    format!("{}\0{body}\0", &marker[1..])
                } else {
                    format!(
                        "{body} </dev/null; __fastterm_report \"$?\" {}\n",
                        &marker[1..]
                    )
                }
            }
            Kind::Pwsh => {
                let encoded = STANDARD.encode(command.as_bytes());
                let cd = effective_cwd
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
        let keep = prefix.len().saturating_sub(1);
        let finder = Finder::new(prefix);
        let mut carry = std::mem::take(&mut self.pending);
        let mut output = Output::new(limit);
        let mut code = None;
        let mut timed_out = false;
        let mut exited = false;
        let mut bridge = [0u8; 128];

        // Helper closure to finish parsing once `carry` starts immediately after `prefix`.
        let parse_after_marker = |carry: &mut Vec<u8>,
                                  output: &mut Output,
                                  rx: &mpsc::Receiver<Vec<u8>>,
                                  recycle: &mpsc::SyncSender<Vec<u8>>,
                                  timed_out: &mut bool,
                                  exited: &mut bool|
         -> Option<(Option<i64>, PathBuf, Vec<u8>)> {
            while memchr(b'\n', carry).is_none() {
                match rx.recv_timeout(timeout.saturating_sub(t.elapsed())) {
                    Ok(mut chunk) => {
                        carry.extend_from_slice(&chunk);
                        chunk.clear();
                        let _ = recycle.try_send(chunk);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        *timed_out = true;
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        *exited = true;
                        break;
                    }
                }
            }
            if let Some(end) = memchr(b'\n', carry) {
                let content = String::from_utf8_lossy(&carry[..end]);
                if let Some((exit, cwd_str)) = content
                    .trim_end_matches('\r')
                    .strip_suffix("__FT_END")
                    .and_then(|s| s.split_once('_'))
                {
                    let parsed_code = exit.parse::<i64>().ok();
                    let parsed_cwd = native_cwd(cwd_str);
                    let rest = carry.split_off(end + 1);
                    return Some((parsed_code, parsed_cwd, rest));
                }
                output.push(prefix);
                output.push(&carry[..=end]);
                carry.drain(..=end);
                return None;
            }
            output.push(carry);
            carry.clear();
            None
        };

        'outer: loop {
            // 1. Drain any existing `carry` (usually empty or <= keep bytes).
            while !carry.is_empty() {
                if let Some(at) = finder.find(&carry) {
                    output.push(&carry[..at]);
                    carry.drain(..at + prefix.len());
                    if let Some((c, dir, rest)) = parse_after_marker(
                        &mut carry,
                        &mut output,
                        &self.rx,
                        &self.recycle,
                        &mut timed_out,
                        &mut exited,
                    ) {
                        code = c;
                        self.cwd = Some(dir);
                        self.pending = rest;
                        break 'outer;
                    }
                    if timed_out || exited {
                        break 'outer;
                    }
                    continue;
                }
                if carry.len() > keep {
                    let cutoff = carry.len() - keep;
                    output.push(&carry[..cutoff]);
                    let rem = keep;
                    carry.copy_within(cutoff.., 0);
                    carry.truncate(rem);
                }
                break;
            }

            // 2. Receive next chunk directly from reader thread (zero-copy scan!).
            let chunk = match self.rx.recv_timeout(timeout.saturating_sub(t.elapsed())) {
                Ok(chunk) => chunk,
                Err(e) => {
                    timed_out = e == mpsc::RecvTimeoutError::Timeout;
                    exited = !timed_out;
                    output.push(&carry);
                    break;
                }
            };

            // 2a. Check boundary spanning `carry` + start of `chunk` (only <= 96 bytes!).
            if !carry.is_empty() {
                let tail_take = chunk.len().min(keep);
                let b_len = carry.len() + tail_take;
                if b_len <= bridge.len() {
                    bridge[..carry.len()].copy_from_slice(&carry);
                    bridge[carry.len()..b_len].copy_from_slice(&chunk[..tail_take]);
                    if let Some(at) = finder.find(&bridge[..b_len]) {
                        output.push(&bridge[..at]);
                        let consumed_from_chunk = (at + prefix.len()).saturating_sub(carry.len());
                        carry.clear();
                        carry.extend_from_slice(&chunk[consumed_from_chunk..]);
                        self.recycle_buf(chunk);
                        if let Some((c, dir, rest)) = parse_after_marker(
                            &mut carry,
                            &mut output,
                            &self.rx,
                            &self.recycle,
                            &mut timed_out,
                            &mut exited,
                        ) {
                            code = c;
                            self.cwd = Some(dir);
                            self.pending = rest;
                            break 'outer;
                        }
                        if timed_out || exited {
                            break 'outer;
                        }
                        continue;
                    }
                } else {
                    carry.extend_from_slice(&chunk);
                    self.recycle_buf(chunk);
                    continue;
                }
            }

            // 2b. Zero-copy SIMD search directly on the received chunk!
            if let Some(at) = finder.find(&chunk) {
                output.push(&carry);
                carry.clear();
                output.push(&chunk[..at]);
                carry.extend_from_slice(&chunk[at + prefix.len()..]);
                self.recycle_buf(chunk);
                if let Some((c, dir, rest)) = parse_after_marker(
                    &mut carry,
                    &mut output,
                    &self.rx,
                    &self.recycle,
                    &mut timed_out,
                    &mut exited,
                ) {
                    code = c;
                    self.cwd = Some(dir);
                    self.pending = rest;
                    break 'outer;
                }
                if timed_out || exited {
                    break 'outer;
                }
                continue;
            }

            // 2c. No marker in chunk (fast path for 64 MiB streams): push straight to Output & recycle!
            if chunk.len() >= keep {
                output.push(&carry);
                carry.clear();
                let cutoff = chunk.len() - keep;
                output.push(&chunk[..cutoff]);
                carry.extend_from_slice(&chunk[cutoff..]);
            } else {
                carry.extend_from_slice(&chunk);
                if carry.len() > keep {
                    let cutoff = carry.len() - keep;
                    output.push(&carry[..cutoff]);
                    let rem = keep;
                    carry.copy_within(cutoff.., 0);
                    carry.truncate(rem);
                }
            }
            self.recycle_buf(chunk);

            if t.elapsed() >= timeout {
                timed_out = true;
                output.push(&carry);
                break;
            }
        }

        let mut output = output.finish();
        if exited {
            output.push_str("\n[term: shell exited]");
        }
        if timed_out || exited {
            drop(self.job.lock().unwrap().take());
            self.child.kill();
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
        if let Some(job) = self.job.lock().unwrap().take() {
            drop(job);
        } else {
            self.child.kill();
        }
        #[cfg(unix)]
        if let ShellProcess::Unix(ref mut c) = self.child {
            let _ = c.wait();
        }
    }
}

fn ms_text(ms: f64) -> String {
    if ms < 0.1 {
        format!("{ms:.3}")
    } else if ms < 10.0 {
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

pub fn prestart(kind: Kind) -> Option<Session> {
    Session::start(kind, true, true).ok()
}

pub fn run_primary(
    kind: Kind,
    session: &mut Option<Session>,
    args: &Value,
) -> Result<(String, bool)> {
    let cmd = string(args, "command")?;
    if session.as_mut().is_none_or(|s| !s.alive()) || flag(args, "restart") {
        drop(session.take());
        *session = Some(Session::start(kind, true, true)?);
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

struct PooledSession {
    session: Session,
    idle_since: Instant,
}

struct Pool {
    clean: Mutex<Vec<PooledSession>>,
    active_fillers: AtomicUsize,
    reaper_running: AtomicBool,
    kind: Kind,
    baseline: usize,
    size: AtomicUsize,
    adaptive: bool,
    idle_ttl: Duration,
}

impl Pool {
    fn fill(&'static self) {
        loop {
            let cur = self.active_fillers.load(Ordering::Relaxed);
            let have = self.clean.lock().unwrap().len();
            let want = self.size.load(Ordering::Relaxed);
            let missing = want.saturating_sub(have);
            let max_fillers = missing.min(4);
            if missing == 0 || cur >= max_fillers || have + cur >= want {
                return;
            }
            if self
                .active_fillers
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                thread::spawn(move || {
                    loop {
                        if self.clean.lock().unwrap().len() >= self.size.load(Ordering::Relaxed) {
                            break;
                        }
                        let Ok(session) = Session::start(self.kind, true, false) else {
                            break;
                        };
                        let mut guard = self.clean.lock().unwrap();
                        if guard.len() < self.size.load(Ordering::Relaxed).max(self.baseline) {
                            guard.push(PooledSession {
                                session,
                                idle_since: Instant::now(),
                            });
                        } else {
                            break;
                        }
                    }
                    self.active_fillers.fetch_sub(1, Ordering::Release);
                });
            }
        }
    }

    fn prune_idle(&'static self) -> bool {
        if !self.adaptive {
            return false;
        }
        let now = Instant::now();
        let mut to_drop = Vec::new();
        let remaining_above_base;
        {
            let mut guard = self.clean.lock().unwrap();
            let mut i = 0;
            while guard.len() > self.baseline && i < guard.len() {
                if now.saturating_duration_since(guard[i].idle_since) >= self.idle_ttl {
                    to_drop.push(guard.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            if !to_drop.is_empty() {
                let next_size = guard.len().max(self.baseline);
                self.size.fetch_min(next_size, Ordering::Relaxed);
            }
            remaining_above_base = self.size.load(Ordering::Relaxed) > self.baseline;
        }
        // Drop excess sessions outside the lock (closes their Job Objects immediately).
        drop(to_drop);
        remaining_above_base
    }

    fn ensure_reaper(&'static self) {
        if !self.adaptive || self.size.load(Ordering::Relaxed) <= self.baseline {
            return;
        }
        if self
            .reaper_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let interval = (self.idle_ttl / 2).clamp(Duration::from_secs(1), Duration::from_secs(15));
        if thread::Builder::new()
            .name("ft-pool-reaper".into())
            .spawn(move || {
                loop {
                    thread::sleep(interval);
                    if !self.prune_idle() {
                        break;
                    }
                }
                self.reaper_running.store(false, Ordering::Release);
            })
            .is_err()
        {
            self.reaper_running.store(false, Ordering::Release);
        }
    }

    fn take(&'static self) -> Result<Session> {
        loop {
            let candidate = self.clean.lock().unwrap().pop();
            match candidate {
                Some(mut item) => {
                    if item.session.alive() {
                        return Ok(item.session);
                    }
                }
                None => return Session::start(self.kind, true, false),
            }
        }
    }

    fn put(&'static self, mut session: Session) {
        if !session.alive() || !session.pending.is_empty() {
            self.prepare(0);
            return;
        }
        let cap = self.size.load(Ordering::Relaxed).max(self.baseline);
        let mut guard = self.clean.lock().unwrap();
        if guard.len() < cap {
            guard.push(PooledSession {
                session,
                idle_since: Instant::now(),
            });
        }
        drop(guard);
        self.ensure_reaper();
    }

    fn bump_demand(&'static self, demand: usize) {
        if self.adaptive && demand > self.baseline {
            self.size.fetch_max(demand.min(12), Ordering::Relaxed);
            self.ensure_reaper();
        }
    }

    fn prepare(&'static self, demand: usize) {
        self.bump_demand(demand);
        if self.size.load(Ordering::Relaxed) > self.clean.lock().unwrap().len() {
            self.fill();
        }
    }
}

fn pool(kind: Kind) -> &'static Pool {
    static BASH_POOL: OnceLock<Pool> = OnceLock::new();
    static PWSH_POOL: OnceLock<Pool> = OnceLock::new();
    let (cell, key, default_size) = match kind {
        Kind::Bash => (&BASH_POOL, "TERM_SPARES", 4),
        Kind::Pwsh => (&PWSH_POOL, "TERM_PWSH_SPARES", 2),
        Kind::Direct => unreachable!("direct commands do not need a shell pool"),
    };
    cell.get_or_init(|| {
        let baseline = env_number(key, default_size, 16);
        let ttl_secs = env_number("TERM_POOL_IDLE_SECS", 90, 86_400).max(1) as u64;
        Pool {
            clean: Mutex::new(Vec::new()),
            active_fillers: AtomicUsize::new(0),
            reaper_running: AtomicBool::new(false),
            kind,
            baseline,
            size: AtomicUsize::new(baseline),
            adaptive: env::var_os(key).is_none(),
            idle_ttl: Duration::from_secs(ttl_secs),
        }
    })
}

pub fn prime_all_spares() {
    pool(Kind::Bash).prepare(0);
    pool(Kind::Pwsh).prepare(0);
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

enum NativeChild {
    #[cfg(windows)]
    Windows(crate::native_windows::NativeProcess),
    #[cfg(unix)]
    Unix(Child, Job),
}

impl NativeChild {
    fn wait(self) -> io::Result<ExitStatus> {
        match self {
            #[cfg(windows)]
            Self::Windows(proc) => proc.wait(),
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
    if env::var_os("TERM_NATIVE_WORKER").is_none() {
        let launched = new_job().and_then(|job| {
            crate::native_windows::spawn(program, arguments, cwd, &write, &job)
                .map(|proc| (job, proc))
        });
        match launched {
            Ok((job, proc)) => return Ok((read, job, NativeChild::Windows(proc))),
            Err(error) if env::var_os("TERM_NATIVE_REQUIRE_DIRECT").is_some() => {
                return Err(error.to_string());
            }
            Err(_) => {}
        }
    }

    // Fallback launcher also goes through lock-free `native_windows::spawn_ex`!
    let request = json!({"cwd": cwd, "argv": std::iter::once(slash(program))
        .chain(arguments.iter().map(|arg| (*arg).to_owned())).collect::<Vec<_>>()});
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let (in_read, mut in_write) = io::pipe().map_err(|e| e.to_string())?;
    let job = new_job().map_err(|e| e.to_string())?;
    let proc = crate::native_windows::spawn_ex(
        &exe,
        &["--native-worker"],
        None,
        crate::native_windows::StdHandle::Handle(&in_read),
        crate::native_windows::StdHandle::Handle(&write),
        None,
        &[],
        Some(&job),
    )
    .map_err(|e| e.to_string())?;
    drop(in_read);
    drop(write);
    serde_json::to_writer(&mut in_write, &request).map_err(|e| e.to_string())?;
    in_write.write_all(b"\n").map_err(|e| e.to_string())?;
    drop(in_write);
    Ok((read, job, NativeChild::Windows(proc)))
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
    let mut child = launcher
        .args(arguments)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(write))
        .stderr(Stdio::from(err))
        .spawn()
        .map_err(|error| error.to_string())?;
    let job = attach(&mut child).map_err(|error| error.to_string())?;
    Ok((read, job.clone(), NativeChild::Unix(child, job)))
}

enum NativeDone {
    Output(Output),
    Status(io::Result<ExitStatus>),
}

struct UnregisterGuard<'a> {
    cancel: Option<&'a CancelHandle>,
    job: &'a SharedJob,
}

impl Drop for UnregisterGuard<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.cancel {
            c.unregister(self.job);
        }
    }
}

/// Zero-allocation pipe capture: reader thread writes directly into `Output` without per-chunk Vec/mpsc copies.
fn run_native(
    cwd: &Path,
    item: &Value,
    timeout: Duration,
    limit: usize,
    cancel: Option<&CancelHandle>,
) -> Result<RunResult> {
    if cancel.is_some_and(CancelHandle::is_cancelled) {
        return Err("Job cancelled.".into());
    }
    let t = Instant::now();
    let (program, arguments) = native_spec(item, cwd)?;
    let (mut read, job, child) = launch_native(cwd, &program, &arguments)?;
    let shared_job: SharedJob = Arc::new(Mutex::new(Some(job)));
    if let Some(c) = cancel
        && !c.register(&shared_job)
    {
        drop(shared_job.lock().unwrap().take());
        let _ = child.wait();
        return Err("Job cancelled.".into());
    }
    let _unregister = UnregisterGuard {
        cancel,
        job: &shared_job,
    };
    let (tx, events) = mpsc::sync_channel::<NativeDone>(2);
    let tx_out = tx.clone();
    thread::spawn(move || {
        let mut output = Output::new(limit);
        let mut buffer = vec![0u8; 65_536];
        loop {
            match read.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => output.push(&buffer[..n]),
            }
        }
        let _ = tx_out.send(NativeDone::Output(output));
    });
    thread::spawn(move || {
        let _ = tx.send(NativeDone::Status(child.wait()));
    });

    let mut output: Option<Output> = None;
    let mut code = None;
    let mut timed_out = false;
    loop {
        match events.recv_timeout(timeout.saturating_sub(t.elapsed())) {
            Ok(NativeDone::Output(out)) => output = Some(out),
            Ok(NativeDone::Status(status)) => {
                code = status
                    .map_err(|e| e.to_string())?
                    .code()
                    .map(i64::from)
                    .or(Some(1));
                drop(shared_job.lock().unwrap().take());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                timed_out = true;
                drop(shared_job.lock().unwrap().take());
                if output.is_none()
                    && let Ok(NativeDone::Output(out)) =
                        events.recv_timeout(Duration::from_millis(200))
                {
                    output = Some(out);
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if output.is_some() && code.is_some() {
            break;
        }
        if t.elapsed() >= timeout {
            timed_out = true;
            drop(shared_job.lock().unwrap().take());
            break;
        }
    }
    Ok(RunResult {
        output: output.map_or_else(String::new, Output::finish),
        code,
        timed_out,
        ms: t.elapsed().as_secs_f64() * 1000.0,
    })
}

pub(crate) fn run_native_primary(
    root: &Path,
    args: &Value,
    cancel: Option<&CancelHandle>,
) -> Result<(String, bool)> {
    if args.get("command").is_some() || args.get("shell").is_some() {
        return Err("Choose either argv or a shell command.".into());
    }
    let cwd = args["cwd"]
        .as_str()
        .map_or_else(|| root.to_path_buf(), |cwd| resolve(root, cwd));
    run_native(&cwd, args, timeout(args), MAX_OUT.saturating_sub(100), cancel)
        .map(|result| formatted(result, false, "process tree terminated"))
}

pub(crate) fn run_isolated(
    cwd: &Path,
    args: &Value,
    cancel: Option<&CancelHandle>,
) -> Result<(String, bool)> {
    if cancel.is_some_and(CancelHandle::is_cancelled) {
        return Err("Job cancelled.".into());
    }
    let kind = Kind::of(args);
    let cmd = string(args, "command")?;
    let cwd_text = slash(cwd);
    let directory = args["cwd"].as_str().unwrap_or(&cwd_text);
    let condensed = rewrite(cmd, kind, flag(args, "raw"));
    let pool = pool(kind);
    let mut session = pool.take()?;
    let shared_job = session.job.clone();
    if let Some(c) = cancel
        && !c.register(&shared_job)
    {
        drop(session);
        pool.prepare(0);
        return Err("Job cancelled.".into());
    }
    let _unregister = UnregisterGuard {
        cancel,
        job: &shared_job,
    };
    let effective = condensed.as_deref().unwrap_or(cmd);
    let result = session.run(
        effective,
        Some(directory),
        timeout(args),
        MAX_OUT.saturating_sub(100),
    )?;
    drop(_unregister);
    if !result.timed_out
        && result.code.is_some()
        && !cancel.is_some_and(CancelHandle::is_cancelled)
        && can_recycle_session(effective, kind)
    {
        pool.put(session);
    } else {
        drop(session);
        pool.prepare(0);
    }
    Ok(formatted(
        result,
        condensed.is_some(),
        "background shell stopped",
    ))
}

pub(crate) fn run_batch(
    cwd: &Path,
    args: &Value,
    cancel: Option<&CancelHandle>,
) -> Result<(String, bool)> {
    if args.get("argv").is_some() {
        return Err("Use either one argv job or a commands batch.".into());
    }
    let commands = args["commands"].as_array().ok_or("Provide commands.")?;
    let chain = flag(args, "chain");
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
            if cancel.is_some_and(CancelHandle::is_cancelled) {
                return Err("Job cancelled.".into());
            }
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
                    cancel,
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
            let effective = condensed.as_deref().unwrap_or(cmd);
            let p = pool(kind);
            let mut session = p.take()?;
            let shared_job = session.job.clone();
            if let Some(c) = cancel
                && !c.register(&shared_job)
            {
                drop(session);
                return Err("Job cancelled.".into());
            }
            let _unregister = UnregisterGuard {
                cancel,
                job: &shared_job,
            };
            let result = session.run(effective, Some(directory), timeout(args), limit)?;
            drop(_unregister);
            if !result.timed_out
                && result.code.is_some()
                && !cancel.is_some_and(CancelHandle::is_cancelled)
                && can_recycle_session(effective, kind)
            {
                p.put(session);
            } else {
                drop(session);
            }
            Ok(formatted(result, condensed.is_some(), "shell restarted"))
        })();
        let (body, error) = result.unwrap_or_else(|e| (format!("term error: {e}"), true));
        (format!("### [{}] {label}\n{body}", i + 1), error)
    };
    if !chain {
        if bash_count > 1 {
            pool(Kind::Bash).bump_demand(bash_count);
        }
        if pwsh_count > 1 {
            pool(Kind::Pwsh).bump_demand(pwsh_count);
        }
    }
    let all_direct = commands
        .iter()
        .all(|item| item.get("argv").is_none() && Kind::with_default(item, default) == Kind::Direct);
    let results: Vec<_> = if chain {
        let mut out = Vec::with_capacity(commands.len());
        for (i, item) in commands.iter().enumerate() {
            if cancel.is_some_and(CancelHandle::is_cancelled) {
                break;
            }
            let r = execute((i, item));
            let failed = r.1;
            out.push(r);
            if failed {
                let skipped = commands.len().saturating_sub(i + 1);
                if skipped > 0 {
                    out.push((
                        format!(
                            "[chain stopped after step {} failed; {skipped} skipped]",
                            i + 1
                        ),
                        true,
                    ));
                }
                break;
            }
        }
        out
    } else if commands.len() == 1 {
        commands.iter().enumerate().map(execute).collect()
    } else if all_direct {
        commands.par_iter().enumerate().map(execute).collect()
    } else {
        let max_workers = thread::available_parallelism()
            .map_or(8, |n| n.get())
            .clamp(4, 16);
        crate::run_io_batch(commands, max_workers, |i, item| execute((i, item)))
    };
    if !chain {
        if bash_count > 0 {
            pool(Kind::Bash).prepare(bash_count.max(4));
        }
        if pwsh_count > 0 {
            pool(Kind::Pwsh).prepare(pwsh_count.max(2));
        }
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
