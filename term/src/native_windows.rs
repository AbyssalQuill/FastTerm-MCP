use std::{
    ffi::{OsStr, c_void},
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
};
use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
        WaitForSingleObject,
    },
};

struct Attributes {
    pointer: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
        let pointer = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(pointer, 2, 0, &mut bytes) } == 0 {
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

fn inheritable(handle: &impl AsRawHandle) -> io::Result<OwnedHandle> {
    let mut inherited = ptr::null_mut();
    unsafe {
        let current = GetCurrentProcess();
        if DuplicateHandle(
            current,
            handle.as_raw_handle(),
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
    // Apply the standard Windows CRT argv rules, including runs of backslashes
    // before a literal quote and before the closing quote.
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

pub fn spawn(
    program: &Path,
    arguments: &[&str],
    cwd: &Path,
    output: &io::PipeWriter,
    job: &OwnedHandle,
) -> io::Result<OwnedHandle> {
    let application = wide(program.as_os_str())?;
    let directory = wide(cwd.as_os_str())?;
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
    let input = inheritable(&File::open("NUL")?)?;
    let output = inheritable(output)?;
    let handles = [input.as_raw_handle(), output.as_raw_handle()];
    let jobs = [job.as_raw_handle()];
    let mut attributes = Attributes::new()?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[1];
    startup.lpAttributeList = attributes.pointer;
    let mut info = PROCESS_INFORMATION::default();

    // Restrict inherited handles and assign the process at creation, so even a
    // fast executable has no opportunity to spawn children outside the Job.
    unsafe {
        attributes.add(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
        attributes.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        let ok = CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            ptr::null(),
            directory.as_ptr(),
            (&startup as *const STARTUPINFOEXW).cast::<STARTUPINFOW>(),
            &mut info,
        );
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(OwnedHandle::from_raw_handle(info.hProcess))
    }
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
