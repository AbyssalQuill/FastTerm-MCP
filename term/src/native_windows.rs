use std::{
    env,
    ffi::{OsStr, OsString, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
    ptr,
    sync::LazyLock,
};
use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
        GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
        STARTUPINFOW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    },
};

/// Single process-wide read-only NUL handle duplicated into child handle lists on demand.
static NUL_FILE: LazyLock<io::Result<File>> = LazyLock::new(|| File::open("NUL"));

pub struct NativeProcess {
    handle: OwnedHandle,
    pid: u32,
}

impl NativeProcess {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    pub fn kill(&self) {
        unsafe {
            TerminateProcess(self.handle.as_raw_handle(), 1);
        }
    }

    pub fn wait(self) -> io::Result<ExitStatus> {
        wait(self.handle)
    }
}

struct Attributes {
    pointer: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
        let pointer = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(pointer, count, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pointer,
            _storage: storage,
        })
    }

    // Windows borrows the handle array until CreateProcessW returns.
    unsafe fn add(&mut self, kind: u32, handles: &[HANDLE]) -> io::Result<()> {
        if unsafe {
            UpdateProcThreadAttribute(
                self.pointer,
                0,
                kind as usize,
                handles.as_ptr().cast::<c_void>(),
                std::mem::size_of_val(handles),
                ptr::null_mut(),
                ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.pointer) };
    }
}

fn inheritable_raw(raw: HANDLE) -> io::Result<OwnedHandle> {
    let mut inherited = ptr::null_mut();
    unsafe {
        let current = GetCurrentProcess();
        if DuplicateHandle(
            current,
            raw,
            current,
            &mut inherited,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(inherited))
    }
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in a process argument or path",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn append_argument(line: &mut Vec<u16>, arg: &str) {
    // Apply standard Windows CRT argv quoting rules.
    let quote = u16::from(b'"');
    let slash = u16::from(b'\\');
    line.extend([u16::from(b' '), quote]);
    let mut pending = 0usize;
    for unit in arg.encode_utf16() {
        if unit == slash {
            pending += 1;
        } else {
            let count = if unit == quote {
                2 * pending + 1
            } else {
                pending
            };
            line.extend(std::iter::repeat_n(slash, count));
            line.push(unit);
            pending = 0;
        }
    }
    line.extend(std::iter::repeat_n(slash, 2 * pending));
    line.push(quote);
}

/// Build a UTF-16 Windows environment block (`CREATE_UNICODE_ENVIRONMENT`), sorted
/// case-insensitively by variable name with `overrides` replacing matching keys.
fn build_env_block(overrides: &[(&str, &OsStr)]) -> io::Result<Vec<u16>> {
    let mut vars: Vec<(OsString, OsString)> = env::vars_os().collect();
    for &(key, val) in overrides {
        if let Some(slot) = vars
            .iter_mut()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(key))
        {
            slot.0 = OsString::from(key);
            slot.1 = val.to_os_string();
        } else {
            vars.push((OsString::from(key), val.to_os_string()));
        }
    }
    // Windows requires the Unicode environment block to be sorted case-insensitively.
    vars.sort_unstable_by(|(a, _), (b, _)| {
        a.to_string_lossy()
            .to_uppercase()
            .cmp(&b.to_string_lossy().to_uppercase())
    });
    let mut block = Vec::with_capacity(4096);
    for (k, v) in vars {
        for u in k.encode_wide() {
            if u == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in env key"));
            }
            block.push(u);
        }
        block.push(u16::from(b'='));
        for u in v.encode_wide() {
            if u == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in env value"));
            }
            block.push(u);
        }
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

pub enum StdHandle<'a> {
    Null,
    Handle(&'a dyn AsRawHandle),
    Raw(HANDLE),
}

impl StdHandle<'_> {
    fn resolve_raw(&self) -> io::Result<HANDLE> {
        match self {
            Self::Null => match &*NUL_FILE {
                Ok(f) => Ok(f.as_raw_handle()),
                Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
            },
            Self::Handle(h) => Ok(h.as_raw_handle()),
            Self::Raw(h) => Ok(*h),
        }
    }
}

/// Unified lock-free Windows process creation using `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
/// (and optional atomic `PROC_THREAD_ATTRIBUTE_JOB_LIST`).
///
/// Because EVERY child process in FastTerm uses an explicit handle whitelist, concurrent
/// spawns never leak handles into each other and no global `SPAWN_LOCK` is required.
#[allow(clippy::too_many_arguments)]
pub fn spawn_ex(
    program: &Path,
    arguments: &[&str],
    cwd: Option<&Path>,
    stdin: StdHandle<'_>,
    stdout: StdHandle<'_>,
    stderr: Option<StdHandle<'_>>,
    env_overrides: &[(&str, &OsStr)],
    job: Option<&OwnedHandle>,
) -> io::Result<NativeProcess> {
    let application = wide(program.as_os_str())?;
    let directory = cwd.map(|c| wide(c.as_os_str())).transpose()?;
    let quote = u16::from(b'"');
    let mut command = vec![quote];
    command.extend(&application[..application.len() - 1]);
    command.push(quote);
    for arg in arguments {
        if arg.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NUL in a process argument",
            ));
        }
        append_argument(&mut command, arg);
    }
    command.push(0);

    let env_block = if env_overrides.is_empty() {
        None
    } else {
        Some(build_env_block(env_overrides)?)
    };

    let in_owned = inheritable_raw(stdin.resolve_raw()?)?;
    let out_owned = inheritable_raw(stdout.resolve_raw()?)?;
    let err_owned = match stderr {
        Some(err_h) => Some(inheritable_raw(err_h.resolve_raw()?)?),
        None => None,
    };

    let mut handles: Vec<HANDLE> = Vec::with_capacity(3);
    handles.push(in_owned.as_raw_handle());
    handles.push(out_owned.as_raw_handle());
    let err_raw = if let Some(ref e) = err_owned {
        let raw = e.as_raw_handle();
        handles.push(raw);
        raw
    } else {
        out_owned.as_raw_handle()
    };

    let attr_count = if job.is_some() { 2 } else { 1 };
    let mut attributes = Attributes::new(attr_count)?;
    let jobs = job.map(|j| [j.as_raw_handle()]);

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = in_owned.as_raw_handle();
    startup.StartupInfo.hStdOutput = out_owned.as_raw_handle();
    startup.StartupInfo.hStdError = err_raw;
    startup.lpAttributeList = attributes.pointer;

    let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW;
    if env_block.is_some() {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }
    let mut info = PROCESS_INFORMATION::default();

    unsafe {
        attributes.add(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
        if let Some(ref jobs) = jobs {
            attributes.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs)?;
        }
        let ok = CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            flags,
            env_block
                .as_ref()
                .map_or(ptr::null(), |b| b.as_ptr().cast::<c_void>()),
            directory.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
            (&startup as *const STARTUPINFOEXW).cast::<STARTUPINFOW>(),
            &mut info,
        );
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(NativeProcess {
            handle: OwnedHandle::from_raw_handle(info.hProcess),
            pid: info.dwProcessId,
        })
    }
}

pub fn spawn(
    program: &Path,
    arguments: &[&str],
    cwd: &Path,
    output: &io::PipeWriter,
    job: &OwnedHandle,
) -> io::Result<NativeProcess> {
    spawn_ex(
        program,
        arguments,
        Some(cwd),
        StdHandle::Null,
        StdHandle::Handle(output),
        None,
        &[],
        Some(job),
    )
}

pub fn wait(process: OwnedHandle) -> io::Result<ExitStatus> {
    let mut code = 0;
    let handle = process.as_raw_handle();
    unsafe {
        if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(handle, &mut code) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(ExitStatus::from_raw(code))
}
