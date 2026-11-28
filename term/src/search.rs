use crate::{Result, cache, flag, number, resolve, slash, string};
use grep_printer::{StandardBuilder, SummaryBuilder, SummaryKind};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkFinish, SinkMatch};
use ignore::{
    WalkBuilder, WalkState,
    overrides::{Override, OverrideBuilder},
    types::TypesBuilder,
};
use rayon::prelude::*;
use serde_json::Value;
use std::{
    collections::{BinaryHeap, VecDeque},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    thread,
    time::{Instant, SystemTime},
};

static THREADS: LazyLock<usize> = LazyLock::new(|| {
    let available = thread::available_parallelism().map_or(1, |n| n.get());
    // Windows file-open latency benefits from more concurrent walkers than
    // CPU-bound shell jobs. The cap limits contention on large machines.
    let default = if cfg!(windows) {
        available.saturating_mul(2).min(24)
    } else {
        available.min(12)
    };
    crate::env_number("TERM_SEARCH_THREADS", default, 64).max(1)
});

pub(super) fn worker_count() -> usize {
    *THREADS
}
type RegexCache = VecDeque<((String, bool, bool), RegexMatcher)>;
static MATCHERS: Mutex<RegexCache> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Paths,
    Count,
    Content,
}

struct Query {
    root: PathBuf,
    glob: Option<String>,
    file_type: Option<String>,
    mode: Mode,
    before: usize,
    after: usize,
    numbered: bool,
    multiline: bool,
    limit: usize,
    offset: usize,
}

pub(super) fn walk(
    root: &Path,
    globs: &[&str],
    no_ignore: bool,
    tree: bool,
) -> Result<WalkBuilder> {
    let mut overrides = OverrideBuilder::new(root);
    overrides.add("!.git").map_err(|e| e.to_string())?;
    for glob in globs {
        overrides.add(glob).map_err(|e| e.to_string())?;
    }
    let mut walker = WalkBuilder::new(root);
    walker.overrides(overrides.build().map_err(|e| e.to_string())?);
    if no_ignore {
        walker.standard_filters(false);
    } else {
        walker.add_custom_ignore_filename(".rgignore");
    }
    walker.hidden(false);
    if tree {
        walker.require_git(false);
    }
    Ok(walker)
}

fn literal_prefix(pattern: &str) -> Option<PathBuf> {
    let pattern = pattern.trim_start_matches("./");
    if pattern.starts_with('!') || pattern.contains('\\') {
        return None;
    }
    let directory = pattern
        .strip_prefix('/')
        .unwrap_or(pattern)
        .rsplit_once('/')?
        .0;
    let mut prefix = PathBuf::new();
    for part in directory.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        if !part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        {
            break;
        }
        prefix.push(part);
    }
    (!prefix.as_os_str().is_empty()).then_some(prefix)
}

fn prune_to(walker: &mut WalkBuilder, root: &Path, prefixes: Vec<PathBuf>) {
    if prefixes.is_empty() {
        return;
    }
    let prefixes: Vec<_> = prefixes
        .into_iter()
        .map(|prefix| root.join(prefix))
        .collect();
    // Keep the walk rooted at the requested project so ignore rules and
    // symlink handling still apply at every ancestor.
    walker.filter_entry(move |entry| {
        entry.depth() == 0
            || prefixes
                .iter()
                .any(|p| entry.path().starts_with(p) || p.starts_with(entry.path()))
    });
}

fn matcher(pattern: &str, ignore_case: bool, multiline: bool) -> Result<RegexMatcher> {
    let key = (pattern.to_owned(), ignore_case, multiline);
    {
        let mut cache = MATCHERS.lock().unwrap();
        if let Some(index) = cache.iter().position(|(k, _)| *k == key) {
            let hit = cache.remove(index).unwrap();
            let matcher = hit.1.clone();
            cache.push_front(hit);
            return Ok(matcher);
        }
    }
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(ignore_case)
        .multi_line(true)
        .dot_matches_new_line(multiline)
        .line_terminator((!multiline).then_some(b'\n'))
        .build(pattern)
        .map_err(|e| e.to_string())?;
    let mut cache = MATCHERS.lock().unwrap();
    cache.push_front((key, matcher.clone()));
    if cache.len() > 64 {
        cache.pop_back();
    }
    Ok(matcher)
}

fn searcher(options: &Query, explicit: bool) -> Searcher {
    SearcherBuilder::new()
        .line_number(options.mode == Mode::Content && options.numbered)
        .binary_detection(if explicit {
            BinaryDetection::convert(0)
        } else {
            BinaryDetection::quit(0)
        })
        .multi_line(options.multiline)
        .before_context(options.before)
        .after_context(options.after)
        .build()
}

struct PreparedGrep {
    query: Query,
    matcher: RegexMatcher,
}

fn query_walker(query: &Query, threads: usize) -> Result<WalkBuilder> {
    let globs: Vec<&str> = query.glob.as_deref().into_iter().collect();
    let mut walker = walk(&query.root, &globs, false, false)?;
    if let Some(prefix) = query.glob.as_deref().and_then(literal_prefix) {
        prune_to(&mut walker, &query.root, vec![prefix]);
    }
    if let Some(kind) = query.file_type.as_deref() {
        let types = TypesBuilder::new()
            .add_defaults()
            .select(kind)
            .build()
            .map_err(|e| e.to_string())?;
        walker.types(types);
    }
    walker.threads(threads);
    Ok(walker)
}

#[derive(Default)]
struct FirstMatch(bool);

impl Sink for FirstMatch {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, _: &SinkMatch<'_>) -> io::Result<bool> {
        self.0 = true;
        Ok(false)
    }

    fn finish(&mut self, searcher: &Searcher, finish: &SinkFinish) -> io::Result<()> {
        if searcher.binary_detection().quit_byte().is_some()
            && finish.binary_byte_offset().is_some()
        {
            self.0 = false;
        }
        Ok(())
    }
}

struct PathPage {
    found: usize,
    keep: usize,
    paths: BinaryHeap<PathBuf>,
}

impl PathPage {
    fn new(query: &Query) -> Self {
        Self {
            found: 0,
            keep: query.offset.saturating_add(query.limit),
            paths: BinaryHeap::new(),
        }
    }

    fn needs(&self, path: &Path) -> bool {
        self.keep > 0
            && (self.paths.len() < self.keep
                || self.paths.peek().is_some_and(|last| path < last.as_path()))
    }

    fn save(&mut self, path: PathBuf) {
        if self.paths.len() < self.keep {
            self.paths.push(path);
        } else if let Some(mut last) = self.paths.peek_mut() {
            *last = path;
        }
    }

    fn match_path(&mut self, path: &Path) {
        self.found += 1;
        if self.needs(path) {
            self.save(path.to_owned());
        }
    }

    fn merge(&mut self, other: Self) {
        self.found += other.found;
        for path in other.paths {
            if self.needs(&path) {
                self.save(path);
            }
        }
    }

    fn finish(self, query: &Query, start: Instant) -> String {
        let mut page = Page {
            total: query.offset.min(self.found),
            remaining_bytes: crate::MAX_OUT.saturating_sub(256),
            ..Page::default()
        };
        for p in self.paths.into_sorted_vec().into_iter().skip(query.offset) {
            page.push(&slash(&p), query);
        }
        page.total = self.found;
        page.finish(query.offset, "files", start, "No matches")
    }
}

/// Search one file from bytes already in memory when there are some, otherwise from disk.
/// Text without NUL bytes takes the fast slice path, as shared reads always did. Binary files go
/// through the reader, the same path `search_path` uses (memory maps are off), so binary
/// detection stops exactly where it would on disk.
fn search_file<S: Sink>(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    path: &Path,
    bytes: Option<&[u8]>,
    sink: S,
) -> std::result::Result<(), S::Error> {
    match bytes {
        Some(bytes) if memchr::memchr(0, bytes).is_none() => {
            searcher.search_slice(matcher, bytes, sink)
        }
        Some(bytes) => searcher.search_reader(matcher, bytes, sink),
        None => searcher.search_path(matcher, path, sink),
    }
}

struct PathWorker<'a> {
    prepared: &'a [PreparedGrep],
    results: &'a Mutex<Vec<PathPage>>,
    searches: Vec<(Searcher, PathPage)>,
    scope: &'a cache::Scope<'a>,
}

impl PathWorker<'_> {
    fn visit(&mut self, entry: ignore::DirEntry) {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            return;
        }
        let path = entry.path();
        let bytes = self.scope.load(&entry, self.prepared.len() > 1);
        for (input, (searcher, results)) in self.prepared.iter().zip(&mut self.searches) {
            let mut found = FirstMatch::default();
            let searched = search_file(
                searcher,
                &input.matcher,
                path,
                bytes.as_ref().map(|b| b.as_slice()),
                &mut found,
            );
            if searched.is_ok() && found.0 {
                results.match_path(path);
            }
        }
    }
}

impl Drop for PathWorker<'_> {
    fn drop(&mut self) {
        let mut results = self.results.lock().unwrap();
        for (destination, (_, local)) in results.iter_mut().zip(self.searches.drain(..)) {
            destination.merge(local);
        }
    }
}

fn grep_paths(prepared: &[PreparedGrep], threads: usize, start: Instant) -> Result<Vec<String>> {
    let results = Mutex::new(
        prepared
            .iter()
            .map(|p| PathPage::new(&p.query))
            .collect::<Vec<_>>(),
    );
    let scope = cache::Scope::new(&prepared[0].query.root);
    query_walker(&prepared[0].query, threads)?
        .build_parallel()
        .run(|| {
            let mut worker = PathWorker {
                prepared,
                results: &results,
                searches: prepared
                    .iter()
                    .map(|p| (searcher(&p.query, false), PathPage::new(&p.query)))
                    .collect(),
                scope: &scope,
            };
            Box::new(move |entry| {
                if let Ok(entry) = entry {
                    worker.visit(entry);
                }
                WalkState::Continue
            })
        });
    Ok(results
        .into_inner()
        .unwrap()
        .into_iter()
        .zip(prepared)
        .map(|(page, prepared)| page.finish(&prepared.query, start))
        .collect())
}

#[derive(Default)]
struct Page {
    total: usize,
    lines: Vec<String>,
    remaining_bytes: usize,
    has_output: bool,
}

impl Page {
    fn push(&mut self, line: &str, options: &Query) {
        let index = self.total;
        self.total = self.total.saturating_add(1);
        if index < options.offset || self.lines.len() >= options.limit || self.remaining_bytes == 0
        {
            return;
        }
        let mut limit = self.remaining_bytes.min(line.len());
        while !line.is_char_boundary(limit) {
            limit -= 1;
        }
        let mut row = line[..limit].replace('\r', "");
        if limit < line.len() {
            row.push_str(" […]");
        }
        self.remaining_bytes = self.remaining_bytes.saturating_sub(limit + 1);
        self.lines.push(row);
    }

    fn add_file(&mut self, buffer: &Lines, options: &Query) {
        if buffer.total == 0 {
            return;
        }
        if self.has_output && (options.before != 0 || options.after != 0) {
            self.push("--", options);
        }
        self.has_output = true;
        if self.lines.len() >= options.limit || self.remaining_bytes == 0 {
            self.total = self.total.saturating_add(buffer.total);
            return;
        }
        let rendered = String::from_utf8_lossy(&buffer.saved);
        let mut counted: usize = 0;
        for line in rendered.lines() {
            if line.is_empty() {
                continue;
            }
            self.push(line, options);
            counted += 1;
        }
        self.total = self
            .total
            .saturating_add(buffer.total.saturating_sub(counted));
    }

    fn finish(self, offset: usize, unit: &str, start: Instant, empty: &str) -> String {
        if self.total == 0 {
            return format!("{empty} · {}ms", start.elapsed().as_millis());
        }
        let shown = self.lines.len();
        let mut lines = self.lines;
        let remaining = self.total.saturating_sub(offset.saturating_add(shown));
        if remaining > 0 {
            lines.push(format!(
                "[{remaining} more; raise head_limit/limit or narrow the search]"
            ));
        }
        lines.push(format!(
            "[{} {unit} · {}ms]",
            self.total,
            start.elapsed().as_millis()
        ));
        lines.join("\n")
    }
}

// Keep only the prefix a page can consume while counting the complete result.
struct Lines {
    saved: Vec<u8>,
    total: usize,
    save_lines: usize,
}

impl Lines {
    fn new(save_lines: usize) -> Self {
        Self {
            saved: Vec::new(),
            total: 0,
            save_lines,
        }
    }
    fn reset(&mut self) {
        self.saved.clear();
        self.total = 0;
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let remaining = self.save_lines.saturating_sub(self.total);
        let mut complete = 0;
        let mut keep = if remaining > 0 { bytes.len() } else { 0 };
        for (i, &byte) in bytes.iter().enumerate() {
            if byte == b'\n' {
                complete += 1;
                if complete == remaining {
                    keep = i + 1;
                }
            }
        }
        self.saved.extend_from_slice(&bytes[..keep]);
        self.total = self.total.saturating_add(complete);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn match_file(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    path: &Path,
    bytes: Option<&[u8]>,
    query: &Query,
    buffer: &mut Lines,
) -> io::Result<()> {
    buffer.reset();
    if query.mode == Mode::Content {
        let mut printer = StandardBuilder::new()
            .path(true)
            .separator_path(Some(b'/'))
            .max_columns(Some(300))
            .max_columns_preview(true)
            .separator_context(Some(b"--".to_vec()))
            .build_no_color(buffer);
        search_file(
            searcher,
            matcher,
            path,
            bytes,
            printer.sink_with_path(matcher, path),
        )?;
    } else {
        let kind = if query.mode == Mode::Count {
            SummaryKind::Count
        } else {
            SummaryKind::PathWithMatch
        };
        let mut printer = SummaryBuilder::new()
            .kind(kind)
            .path(true)
            .exclude_zero(true)
            .separator_path(Some(b'/'))
            .build_no_color(buffer);
        search_file(
            searcher,
            matcher,
            path,
            bytes,
            printer.sink_with_path(matcher, path),
        )?;
    }
    Ok(())
}

fn prepare_grep(cwd: &Path, args: &Value) -> Result<PreparedGrep> {
    let name = string(args, "pattern")?;
    let mode = match args["output_mode"].as_str() {
        Some("content") => Mode::Content,
        Some("count") => Mode::Count,
        _ => Mode::Paths,
    };
    let root = args["path"]
        .as_str()
        .map(|p| resolve(cwd, p))
        .unwrap_or_else(|| cwd.to_owned());
    let glob = args["glob"]
        .as_str()
        .filter(|g| !g.is_empty())
        .map(str::to_owned);
    let context = number(args, "-C", 0);
    let query = Query {
        root,
        glob,
        mode,
        file_type: args["type"].as_str().map(str::to_owned),
        before: if mode == Mode::Content {
            number(args, "-B", context).min(10_000)
        } else {
            0
        },
        after: if mode == Mode::Content {
            number(args, "-A", context).min(10_000)
        } else {
            0
        },
        numbered: args["-n"].as_bool().unwrap_or(true),
        multiline: flag(args, "multiline"),
        limit: number(args, "head_limit", 250).min(100_000),
        offset: number(args, "offset", 0),
    };
    let matched = matcher(
        name,
        flag(args, "-i") || flag(args, "ignore_case"),
        query.multiline,
    )
    .map_err(|e| format!("Invalid regex: {e}"))?;
    Ok(PreparedGrep {
        query,
        matcher: matched,
    })
}

fn grep(cwd: &Path, args: &Value, threads: usize) -> Result<String> {
    let start = Instant::now();
    let prepared = prepare_grep(cwd, args)?;
    if prepared.query.mode == Mode::Paths && prepared.query.root.is_dir() {
        return grep_paths(&[prepared], threads, start).map(|mut result| result.remove(0));
    }
    let PreparedGrep {
        query,
        matcher: matched,
    } = prepared;
    let save_lines = query.offset.saturating_add(query.limit);
    let page = Mutex::new(Page {
        remaining_bytes: crate::MAX_OUT.saturating_sub(256),
        ..Page::default()
    });
    if query.root.is_file() {
        let mut searcher = searcher(&query, true);
        let mut buffer = Lines::new(save_lines);
        match_file(
            &mut searcher,
            &matched,
            &query.root,
            None,
            &query,
            &mut buffer,
        )
        .map_err(|e| e.to_string())?;
        page.lock().unwrap().add_file(&buffer, &query);
    } else {
        if !query.root.is_dir() {
            return Err(format!("Search path not found: {}", slash(&query.root)));
        }
        let walker = query_walker(&query, threads)?;
        let scope = cache::Scope::new(&query.root);
        walker.build_parallel().run(|| {
            let mut searcher = searcher(&query, false);
            let mut buffer = Lines::new(save_lines);
            let query = &query;
            let matched = &matched;
            let page = &page;
            let scope = &scope;
            Box::new(move |entry| {
                if let Ok(entry) = entry
                    && entry.file_type().is_some_and(|kind| kind.is_file())
                    && match_file(
                        &mut searcher,
                        matched,
                        entry.path(),
                        scope.load(&entry, false).as_ref().map(|b| b.as_slice()),
                        query,
                        &mut buffer,
                    )
                    .is_ok()
                    && buffer.total > 0
                {
                    page.lock().unwrap().add_file(&buffer, query);
                }
                WalkState::Continue
            })
        });
    }
    Ok(page.into_inner().unwrap().finish(
        query.offset,
        if query.mode == Mode::Content {
            "lines"
        } else {
            "files"
        },
        start,
        "No matches",
    ))
}

type GlobEntry = (PathBuf, Option<SystemTime>);

struct PreparedGlob {
    root: PathBuf,
    filter: Override,
    no_ignore: bool,
    shallow: bool,
    negated: bool,
    prefix: Option<PathBuf>,
    offset: usize,
    limit: usize,
}

struct GlobWorker<'a> {
    prepared: &'a [PreparedGlob],
    local: Vec<Vec<GlobEntry>>,
    destination: &'a Mutex<Vec<Vec<GlobEntry>>>,
}

impl GlobWorker<'_> {
    fn visit(&mut self, entry: ignore::DirEntry) {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            return;
        }
        let mut modified = None;
        for (query, local) in self.prepared.iter().zip(&mut self.local) {
            if query.shallow && entry.depth() > 1 {
                continue;
            }
            let accepted = query.filter.matched(entry.path(), false);
            if accepted.is_whitelist() || (query.negated && !accepted.is_ignore()) {
                // The Windows walker already holds the entry's metadata.
                let time = *modified.get_or_insert_with(|| {
                    if cfg!(windows) {
                        entry.metadata().ok().and_then(|m| m.modified().ok())
                    } else {
                        None
                    }
                });
                local.push((entry.path().to_owned(), time));
            }
        }
    }
}

impl Drop for GlobWorker<'_> {
    fn drop(&mut self) {
        for (all, local) in self
            .destination
            .lock()
            .unwrap()
            .iter_mut()
            .zip(&mut self.local)
        {
            all.append(local);
        }
    }
}

fn prepare_glob(cwd: &Path, args: &Value) -> Result<PreparedGlob> {
    let pat = string(args, "pattern")?.trim_start_matches("./");
    let root = args["path"]
        .as_str()
        .map(|p| resolve(cwd, p))
        .unwrap_or_else(|| cwd.to_owned());
    let mut filter = OverrideBuilder::new(&root);
    filter.add(pat).map_err(|e| e.to_string())?;
    let filter = filter.build().map_err(|e| e.to_string())?;
    Ok(PreparedGlob {
        root,
        filter,
        no_ignore: flag(args, "no_ignore"),
        shallow: !pat.contains('/') && !pat.starts_with("**"),
        negated: pat.starts_with('!'),
        prefix: literal_prefix(pat),
        offset: number(args, "offset", 0),
        limit: number(args, "limit", 100).min(100_000),
    })
}

fn glob_group(queries: &[PreparedGlob], threads: usize, start: Instant) -> Result<Vec<String>> {
    let first = &queries[0];
    if !first.root.is_dir() && !first.root.is_file() {
        return Err(format!("Search path not found: {}", slash(&first.root)));
    }
    let mut walker = walk(&first.root, &[], first.no_ignore, false)?;
    if let Some(prefixes) = queries
        .iter()
        .map(|q| q.prefix.clone())
        .collect::<Option<Vec<_>>>()
    {
        prune_to(&mut walker, &first.root, prefixes);
    }
    if queries.iter().all(|q| q.shallow) {
        walker.max_depth(Some(1));
    }
    walker.threads(threads);
    let all = Mutex::new(vec![Vec::new(); queries.len()]);
    walker.build_parallel().run(|| {
        let mut worker = GlobWorker {
            prepared: queries,
            local: vec![Vec::new(); queries.len()],
            destination: &all,
        };
        Box::new(move |entry| {
            if let Ok(entry) = entry {
                worker.visit(entry);
            }
            WalkState::Continue
        })
    });
    Ok(all
        .into_inner()
        .unwrap()
        .into_iter()
        .zip(queries)
        .map(|(files, query)| finish_glob(files, query, start))
        .collect())
}

fn finish_glob(mut files: Vec<GlobEntry>, query: &PreparedGlob, start: Instant) -> String {
    if files.len() <= 2000 {
        for (path, modified) in &mut files {
            if modified.is_none() {
                *modified = Some(
                    fs::metadata(path)
                        .and_then(|m| m.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH),
                );
            }
        }
        files
            .sort_unstable_by(|(a, a_time), (b, b_time)| b_time.cmp(a_time).then_with(|| a.cmp(b)));
    } else {
        files.sort_unstable();
    }
    let total = files.len();
    let lines = files
        .into_iter()
        .skip(query.offset)
        .take(query.limit)
        .map(|(path, _)| slash(&path))
        .collect();
    Page {
        lines,
        total,
        ..Page::default()
    }
    .finish(query.offset, "files", start, "No files found")
}

fn glob(cwd: &Path, args: &Value, threads: usize) -> Result<String> {
    let start = Instant::now();
    glob_group(&[prepare_glob(cwd, args)?], threads, start).map(|mut result| result.remove(0))
}

pub fn query(cwd: &Path, name: &str, args: &Value) -> Result<String> {
    let run = |a: &Value, threads| {
        if name == "grep" {
            grep(cwd, a, threads)
        } else {
            glob(cwd, a, threads)
        }
    };
    if let Some(queries) = args["queries"].as_array().filter(|a| !a.is_empty()) {
        let merged: Vec<_> = queries
            .iter()
            .map(|q| {
                let mut merged = args.as_object().cloned().unwrap_or_default();
                merged.remove("queries");
                if let Some(options) = q.as_object() {
                    merged.extend(options.clone());
                }
                Value::Object(merged)
            })
            .collect();
        let labelled = |i: usize, merged: &Value, text: &str| {
            let pattern = merged["pattern"].as_str().unwrap_or_default();
            let label = if name == "grep" {
                format!(
                    "/{pattern}/ in {}",
                    merged["path"].as_str().unwrap_or("cwd")
                )
            } else {
                pattern.to_owned()
            };
            format!("### [{}] {label}\n{text}", i + 1)
        };
        let display = |results: Vec<String>| {
            results
                .iter()
                .zip(&merged)
                .enumerate()
                .map(|(i, (text, args))| labelled(i, args, text))
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        if name == "grep" && (2..=32).contains(&merged.len()) {
            let start = Instant::now();
            let prepared = merged
                .iter()
                .map(|a| prepare_grep(cwd, a))
                .collect::<Result<Vec<_>>>();
            if let Ok(prepared) = prepared {
                let first = &prepared[0].query;
                if first.root.is_dir()
                    && prepared.iter().all(|p| {
                        p.query.mode == Mode::Paths
                            && p.query.root == first.root
                            && p.query.glob == first.glob
                            && p.query.file_type == first.file_type
                    })
                    && let Ok(results) = grep_paths(&prepared, *THREADS, start)
                {
                    return Ok(display(results));
                }
            }
        }
        if name == "glob" && (2..=32).contains(&merged.len()) {
            let start = Instant::now();
            let prepared = merged
                .iter()
                .map(|a| prepare_glob(cwd, a))
                .collect::<Result<Vec<_>>>();
            if let Ok(prepared) = prepared {
                let first = &prepared[0];
                if prepared
                    .iter()
                    .all(|p| p.root == first.root && p.no_ignore == first.no_ignore)
                    && let Ok(results) = glob_group(&prepared, *THREADS, start)
                {
                    return Ok(display(results));
                }
            }
        }
        let threads = (*THREADS / queries.len()).max(1);
        let results: Vec<String> = merged
            .par_iter()
            .enumerate()
            .map(|(i, merged)| {
                let text = run(merged, threads).unwrap_or_else(|e| format!("term error: {e}"));
                labelled(i, merged, &text)
            })
            .collect();
        Ok(results.join("\n\n"))
    } else {
        run(args, *THREADS)
    }
}
