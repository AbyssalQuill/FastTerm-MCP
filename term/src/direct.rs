use super::{Output, RunResult, formatted, timeout};
use crate::{MAX_OUT, Result, resolve, slash, string};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// A literal argument reader, shared by Windows and Unix. Backslashes remain
// literal so that Windows paths work without doubling every separator.
fn words(command: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut active = false;
    let mut quote = None;
    for ch in command.chars() {
        if matches!(ch, '\0' | '\n' | '\r') {
            return Err("Direct mode accepts a single command line.".into());
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                word.push(ch);
            }
        } else {
            match ch {
                ' ' | '\t' => {
                    if active {
                        args.push(std::mem::take(&mut word));
                        active = false;
                    }
                    continue;
                }
                '\'' | '"' => quote = Some(ch),
                '|' | '&' | ';' | '<' | '>' | '\x60' | '$' | '*' | '?' | '[' | ']' | '(' | ')'
                | '{' | '}' | '~' => {
                    return Err(
                        "Quote literal paths, or use Bash or PowerShell for shell syntax.".into(),
                    );
                }
                _ => word.push(ch),
            }
        }
        active = true;
    }
    if quote.is_some() {
        return Err("Unclosed quote in direct command.".into());
    }
    if active {
        args.push(word);
    }
    Ok(args)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn at(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn open_regular(path: &Path) -> io::Result<File> {
    if !fs::metadata(path)?.is_file() {
        return Err(invalid("expected a regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("expected a regular file"));
    }
    Ok(file)
}

struct Direct {
    start: Instant,
    timeout: Duration,
    output: Output,
}

impl Direct {
    fn check(&self) -> io::Result<()> {
        if self.start.elapsed() >= self.timeout {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            Ok(())
        }
    }

    fn copy(&mut self, mut input: impl Read) -> io::Result<u64> {
        let mut buffer = [0; 8192];
        let mut total = 0;
        loop {
            self.check()?;
            let n = input.read(&mut buffer)?;
            if n == 0 {
                return Ok(total);
            }
            self.output.push(&buffer[..n]);
            total += n as u64;
        }
    }

    // The middle of a large file would be clipped anyway. Seek over it once
    // the prefix has been read, then read the suffix through the same limiter.
    fn cat(&mut self, mut file: File, size: u64) -> io::Result<()> {
        let keep = self.output.limit as u64;
        if size > keep * 2 {
            let offset = file.stream_position()?;
            if self.copy((&mut file).take(keep))? == keep {
                file.seek(SeekFrom::Start(offset + size - keep))?;
                self.output.seen = self
                    .output
                    .seen
                    .saturating_add(usize::try_from(size - 2 * keep).unwrap_or(usize::MAX));
            }
        }
        self.copy(file).map(|_| ())
    }

    fn head(&mut self, mut file: File, mut count: usize) -> io::Result<()> {
        let mut data = [0; 8192];
        while count > 0 {
            self.check()?;
            let n = file.read(&mut data)?;
            if n == 0 {
                break;
            }
            if let Some(end) = memchr::memchr_iter(b'\n', &data[..n]).find(|_| {
                count -= 1;
                count == 0
            }) {
                self.output.push(&data[..=end]);
            } else {
                self.output.push(&data[..n]);
            }
        }
        Ok(())
    }

    fn tail(&mut self, mut file: File, size: u64, mut count: usize) -> io::Result<()> {
        if count == 0 || size == 0 {
            return Ok(());
        }
        let mut data = [0; 8192];
        let mut end = size;
        while end > 0 {
            self.check()?;
            let n = end.min(data.len() as u64);
            let start = end - n;
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut data[..n as usize])?;
            let skip_terminal = u64::from(end == size && data[n as usize - 1] == b'\n');
            for index in memchr::memchr_iter(b'\n', &data[..(n - skip_terminal) as usize]).rev() {
                count -= 1;
                if count == 0 {
                    file.seek(SeekFrom::Start(start + index as u64 + 1))?;
                    return self.cat(file, size - start - index as u64 - 1);
                }
            }
            end = start;
        }
        file.rewind()?;
        self.cat(file, size)
    }

    fn list(&mut self, name: &str, args: &[String], cwd: &Path) -> io::Result<()> {
        let mut all = name == "la";
        let mut almost = false;
        let mut long = name == "ll";
        let mut directory = false;
        let mut options = true;
        let mut paths = Vec::new();
        for arg in args {
            match arg.as_str() {
                "--" if options => options = false,
                option if options && option.starts_with('-') && option.len() > 1 => {
                    for flag in option[1..].chars() {
                        match flag {
                            'a' => all = true,
                            'A' => almost = true,
                            'l' => long = true,
                            '1' => long = false,
                            'd' => directory = true,
                            _ => return Err(invalid(format!("Unsupported ls option: {option}"))),
                        }
                    }
                }
                path => paths.push(path),
            }
        }
        if paths.is_empty() {
            paths.push(".");
        }
        for (i, label) in paths.iter().enumerate() {
            self.check()?;
            let path = resolve(cwd, label);
            let metadata = fs::metadata(&path).map_err(|error| at(&path, error))?;
            if directory || !metadata.is_dir() {
                self.entry(&path, label, long)?;
                continue;
            }
            if paths.len() > 1 {
                self.output
                    .push(format!("{}{label}:\n", if i == 0 { "" } else { "\n" }).as_bytes());
            }
            // Scan with file names only. Collect metadata solely for long rows.
            let mut entries = Vec::new();
            for item in fs::read_dir(&path).map_err(|error| at(&path, error))? {
                self.check()?;
                let name = item?.file_name();
                if all || almost || !name.to_string_lossy().starts_with('.') {
                    entries.push(name);
                }
            }
            entries.sort_unstable();
            if all {
                self.entry(&path.join("."), ".", long)?;
                self.entry(&path.join(".."), "..", long)?;
            }
            for name in entries {
                self.entry(&path.join(&name), &name.to_string_lossy(), long)?;
            }
        }
        Ok(())
    }

    fn entry(&mut self, path: &Path, name: &str, long: bool) -> io::Result<()> {
        self.check()?;
        if long {
            let meta = fs::symlink_metadata(path).map_err(|error| at(path, error))?;
            let kind = if meta.is_dir() {
                'd'
            } else if meta.is_symlink() {
                'l'
            } else {
                '-'
            };
            self.output
                .push(format!("{kind}\t{}\t{name}\n", meta.len()).as_bytes());
        } else {
            self.output.push(name.as_bytes());
            self.output.push(b"\n");
        }
        Ok(())
    }

    fn execute(&mut self, args: &[String], cwd: &Path) -> io::Result<i64> {
        self.check()?;
        let (name, args) = args
            .split_first()
            .ok_or_else(|| invalid("Provide a direct command."))?;
        match name.as_str() {
            "ls" | "la" | "ll" => self.list(name, args, cwd)?,
            "pwd" if args.is_empty() => self.output.push(slash(cwd).as_bytes()),
            "true" if args.is_empty() => {}
            "false" if args.is_empty() => return Ok(1),
            "cat" | "head" | "tail" => {
                let (mut count, mut files) = (10, args);
                if name != "cat" && files.first().is_some_and(|arg| arg == "-n") {
                    count = files
                        .get(1)
                        .and_then(|arg| arg.parse().ok())
                        .ok_or_else(|| invalid("Use -n with a nonnegative line count."))?;
                    files = &files[2..];
                }
                let literal = files.first().is_some_and(|arg| arg == "--");
                if literal {
                    files = &files[1..];
                }
                if files.is_empty()
                    || files
                        .iter()
                        .any(|arg| (!literal && arg.starts_with('-')) || arg.is_empty())
                {
                    return Err(invalid(
                        "Provide regular file paths; use -- before a path starting with '-'.",
                    ));
                }
                for (i, label) in files.iter().enumerate() {
                    self.check()?;
                    let path = resolve(cwd, label);
                    let result = (|| {
                        let file = open_regular(&path)?;
                        if name != "cat" && files.len() > 1 {
                            self.output.push(
                                format!("{}==> {label} <==\n", if i == 0 { "" } else { "\n" })
                                    .as_bytes(),
                            );
                        }
                        match name.as_str() {
                            "head" => self.head(file, count),
                            _ => {
                                let size = file.metadata()?.len();
                                if name == "cat" {
                                    self.cat(file, size)
                                } else {
                                    self.tail(file, size, count)
                                }
                            }
                        }
                    })();
                    result.map_err(|error| at(&path, error))?;
                }
            }
            _ => {
                return Err(invalid(
                    "Direct commands: ls, la, ll, pwd, cat, head, tail, true, false. Use Bash, PowerShell, or argv for other commands.",
                ));
            }
        }
        self.check()?;
        Ok(0)
    }
}

pub(super) fn run(
    root: &Path,
    command: &str,
    cwd: Option<&str>,
    timeout: Duration,
    limit: usize,
) -> Result<(String, bool)> {
    let start = Instant::now();
    let args = words(command)?;
    let directory: PathBuf = cwd.map_or_else(|| root.to_path_buf(), |cwd| resolve(root, cwd));
    let mut state = Direct {
        start,
        timeout,
        output: Output::new(limit),
    };
    let result = (|| {
        state.check()?;
        if cwd.is_some() && !directory.is_dir() {
            return Err(invalid(format!(
                "Working directory not found: {}",
                directory.display()
            )));
        }
        state.execute(&args, &directory)
    })();
    let (code, timed_out) = match result {
        Ok(code) => (Some(code), false),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => (None, true),
        Err(error) => {
            state.output.push(format!("{error}\n").as_bytes());
            (Some(1), false)
        }
    };
    let result = RunResult {
        code,
        timed_out,
        output: state.output.finish(),
        ms: start.elapsed().as_secs_f64() * 1000.0,
    };
    Ok(formatted(result, false, "direct command stopped"))
}

pub(crate) fn primary(root: &Path, args: &Value) -> Result<(String, bool)> {
    run(
        root,
        string(args, "command")?,
        args["cwd"].as_str(),
        timeout(args),
        MAX_OUT.saturating_sub(100),
    )
}
