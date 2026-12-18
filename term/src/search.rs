use crate::{Result, cache, flag, number, resolve, slash, string};
use grep_printer::{StandardBuilder, SummaryBuilder, SummaryKind};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkFinish, SinkMatch};
use ignore::{
    WalkBuilder, WalkState,
    overrides::{Override, OverrideBuilder},
    types::{Types, TypesBuilder},
};
use memchr::memmem;
use rayon::prelude::*;
use regex::bytes::RegexSetBuilder;
use regex_syntax::hir::{Hir, HirKind};
use serde_json::Value;
use std::{
    collections::{BinaryHeap, HashMap, VecDeque},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    thread,
    time::{Instant, SystemTime},
};

static THREADS: LazyLock<usize> = LazyLock::new(|| {
    let available = thread::available_parallelism().map_or(1, |n| n.get());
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

#[derive(Clone)]
enum TriPlan {
    All,
    Lit(Vec<u8>),
    And(Vec<TriPlan>),
    Or(Vec<TriPlan>),
}

impl TriPlan {
    fn from_hir(hir: &Hir, ignore_case: bool) -> Self {
        match hir.kind() {
            HirKind::Empty | HirKind::Look(_) => Self::All,
            HirKind::Literal(lit) => Self::from_literal(&lit.0, ignore_case),
            HirKind::Class(cls) => Self::from_class(cls, ignore_case),
            HirKind::Capture(cap) => Self::from_hir(&cap.sub, ignore_case),
            HirKind::Repetition(rep) => {
                if rep.min >= 1 {
                    Self::from_hir(&rep.sub, ignore_case)
                } else {
                    Self::All
                }
            }
            HirKind::Concat(subs) => {
                let mut parts = Vec::new();
                let mut run = Vec::new();
                let flush_run = |run: &mut Vec<u8>, parts: &mut Vec<TriPlan>| {
                    if run.len() >= 3 {
                        parts.push(TriPlan::Lit(std::mem::take(run)));
                    } else {
                        run.clear();
                    }
                };
                for sub in subs {
                    if let Some(bytes) = Self::extract_run_bytes(sub, ignore_case) {
                        run.extend_from_slice(&bytes);
                    } else {
                        flush_run(&mut run, &mut parts);
                        let p = Self::from_hir(sub, ignore_case);
                        if !matches!(p, TriPlan::All) {
                            parts.push(p);
                        }
                    }
                }
                flush_run(&mut run, &mut parts);
                match parts.len() {
                    0 => Self::All,
                    1 => parts.pop().unwrap(),
                    _ => Self::And(parts),
                }
            }
            HirKind::Alternation(subs) => {
                if subs.is_empty() || subs.len() > 16 {
                    return Self::All;
                }
                let mut branches = Vec::with_capacity(subs.len());
                for sub in subs {
                    let p = Self::from_hir(sub, ignore_case);
                    if matches!(p, TriPlan::All) {
                        return Self::All;
                    }
                    branches.push(p);
                }
                Self::Or(branches)
            }
        }
    }

    fn extract_run_bytes(hir: &Hir, ignore_case: bool) -> Option<Vec<u8>> {
        match hir.kind() {
            HirKind::Literal(lit) => {
                if ignore_case && lit.0.iter().any(|&b| b >= 0x80) {
                    return None;
                }
                Some(lit.0.to_vec())
            }
            HirKind::Class(cls) => match cls {
                regex_syntax::hir::Class::Unicode(u) => {
                    let ranges = u.ranges();
                    if ranges.len() == 1 && ranges[0].start() == ranges[0].end() {
                        let ch = ranges[0].start();
                        if !ignore_case || ch.is_ascii() {
                            let mut buf = [0u8; 4];
                            return Some(ch.encode_utf8(&mut buf).as_bytes().to_vec());
                        }
                    } else if ranges.len() == 2
                        && ranges[0].start() == ranges[0].end()
                        && ranges[1].start() == ranges[1].end()
                    {
                        let a = ranges[0].start();
                        let b = ranges[1].start();
                        if a.is_ascii_alphabetic()
                            && b.is_ascii_alphabetic()
                            && a.to_ascii_lowercase() == b.to_ascii_lowercase()
                        {
                            return Some(vec![a.to_ascii_lowercase() as u8]);
                        }
                    }
                    None
                }
                regex_syntax::hir::Class::Bytes(b) => {
                    let ranges = b.ranges();
                    if ranges.len() == 1 && ranges[0].start() == ranges[0].end() {
                        let byte = ranges[0].start();
                        if !ignore_case || byte < 0x80 {
                            return Some(vec![byte]);
                        }
                    } else if ranges.len() == 2
                        && ranges[0].start() == ranges[0].end()
                        && ranges[1].start() == ranges[1].end()
                    {
                        let x = ranges[0].start();
                        let y = ranges[1].start();
                        if x.is_ascii_alphabetic()
                            && y.is_ascii_alphabetic()
                            && x.to_ascii_lowercase() == y.to_ascii_lowercase()
                        {
                            return Some(vec![x.to_ascii_lowercase()]);
                        }
                    }
                    None
                }
            },
            HirKind::Capture(cap) => Self::extract_run_bytes(&cap.sub, ignore_case),
            _ => None,
        }
    }

    fn from_literal(bytes: &[u8], ignore_case: bool) -> Self {
        if !ignore_case || bytes.is_ascii() {
            return if bytes.len() >= 3 {
                Self::Lit(bytes.to_vec())
            } else {
                Self::All
            };
        }
        // Under -i, non-ASCII Unicode case folding can change UTF-8 bytes; split into ASCII runs.
        let mut parts = Vec::new();
        for run in bytes.split(|&b| b >= 0x80) {
            if run.len() >= 3 {
                parts.push(Self::Lit(run.to_vec()));
            }
        }
        match parts.len() {
            0 => Self::All,
            1 => parts.pop().unwrap(),
            _ => Self::And(parts),
        }
    }

    fn from_class(cls: &regex_syntax::hir::Class, ignore_case: bool) -> Self {
        let _ = (cls, ignore_case);
        Self::All
    }

    fn eval(&self, idx: &cache::TrigramIndex) -> Option<Vec<u32>> {
        match self {
            Self::All => None,
            Self::Lit(bytes) => idx.query_literal(bytes),
            Self::And(parts) => {
                let mut best: Option<Vec<u32>> = None;
                for p in parts {
                    if let Some(list) = p.eval(idx) {
                        if list.is_empty() {
                            return Some(Vec::new());
                        }
                        best = Some(match best {
                            None => list,
                            Some(cur) => cache::intersect_sorted(&cur, &list),
                        });
                        if best.as_ref().is_some_and(Vec::is_empty) {
                            return Some(Vec::new());
                        }
                    }
                }
                best
            }
            Self::Or(branches) => {
                let mut acc: Option<Vec<u32>> = None;
                for b in branches {
                    let list = b.eval(idx)?;
                    acc = Some(match acc {
                        None => list,
                        Some(cur) => cache::union_sorted(&cur, &list),
                    });
                }
                acc
            }
        }
    }
}

#[derive(Clone)]
struct CompiledPattern {
    matcher: RegexMatcher,
    exact_literal: Option<Arc<[u8]>>,
    tri_plan: TriPlan,
    pattern: String,
    ignore_case: bool,
    multiline: bool,
}

type RegexCache = VecDeque<((String, bool, bool), CompiledPattern)>;
static MATCHERS: Mutex<RegexCache> = Mutex::new(VecDeque::new());

type OverrideCache = VecDeque<(String, Override)>;
static REL_OVERRIDES: Mutex<OverrideCache> = Mutex::new(VecDeque::new());

fn cached_rel_override(pattern: &str) -> Result<Override> {
    {
        let mut cache = REL_OVERRIDES.lock().unwrap();
        if let Some(idx) = cache.iter().position(|(k, _)| k == pattern) {
            let hit = cache.remove(idx).unwrap();
            let ov = hit.1.clone();
            cache.push_front(hit);
            return Ok(ov);
        }
    }
    let mut b = OverrideBuilder::new("");
    b.add(pattern).map_err(|e| e.to_string())?;
    let ov = b.build().map_err(|e| e.to_string())?;
    let mut cache = REL_OVERRIDES.lock().unwrap();
    cache.push_front((pattern.to_owned(), ov.clone()));
    if cache.len() > 64 {
        cache.pop_back();
    }
    Ok(ov)
}

fn compile_pattern(pattern: &str, ignore_case: bool, multiline: bool) -> Result<CompiledPattern> {
    let key = (pattern.to_owned(), ignore_case, multiline);
    {
        let mut cache = MATCHERS.lock().unwrap();
        if let Some(index) = cache.iter().position(|(k, _)| *k == key) {
            let hit = cache.remove(index).unwrap();
            let compiled = hit.1.clone();
            cache.push_front(hit);
            return Ok(compiled);
        }
    }
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(ignore_case)
        .multi_line(true)
        .dot_matches_new_line(multiline)
        .line_terminator((!multiline).then_some(b'\n'))
        .build(pattern)
        .map_err(|e| e.to_string())?;

    let hir = regex_syntax::ParserBuilder::new()
        .case_insensitive(ignore_case)
        .multi_line(true)
        .dot_matches_new_line(multiline)
        .build()
        .parse(pattern)
        .ok();

    let exact_literal = if !ignore_case {
        hir.as_ref().and_then(|h| match h.kind() {
            HirKind::Literal(lit)
                if !lit.0.is_empty() && !lit.0.contains(&b'\n') && !lit.0.contains(&b'\r') =>
            {
                Some(Arc::from(lit.0.as_ref()))
            }
            _ => None,
        })
    } else {
        None
    };

    let tri_plan = hir
        .as_ref()
        .map_or(TriPlan::All, |h| TriPlan::from_hir(h, ignore_case));

    let compiled = CompiledPattern {
        matcher,
        exact_literal,
        tri_plan,
        pattern: pattern.to_owned(),
        ignore_case,
        multiline,
    };
    let mut cache = MATCHERS.lock().unwrap();
    cache.push_front((key, compiled.clone()));
    if cache.len() > 64 {
        cache.pop_back();
    }
    Ok(compiled)
}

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

fn literal_prefix_slash(pattern: &str) -> Option<String> {
    literal_prefix(pattern).map(|p| {
        let mut s = slash(&p);
        if !s.ends_with('/') {
            s.push('/');
        }
        s
    })
}

/// Detect exact `**/*.<ext>` glob pattern where `<ext>` contains no wildcard/brace characters.
fn exact_recursive_ext(pattern: &str) -> Option<&str> {
    let ext = pattern.strip_prefix("**/*.")?;
    if !ext.is_empty()
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Some(ext)
    } else {
        None
    }
}

fn prune_to(walker: &mut WalkBuilder, root: &Path, prefixes: Vec<PathBuf>) {
    if prefixes.is_empty() {
        return;
    }
    let prefixes: Vec<_> = prefixes
        .into_iter()
        .map(|prefix| root.join(prefix))
        .collect();
    walker.filter_entry(move |entry| {
        entry.depth() == 0
            || prefixes
                .iter()
                .any(|p| entry.path().starts_with(p) || p.starts_with(entry.path()))
    });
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
    compiled: CompiledPattern,
}

fn build_types(kind: &str) -> Result<Types> {
    TypesBuilder::new()
        .add_defaults()
        .select(kind)
        .build()
        .map_err(|e| e.to_string())
}

fn build_rel_override(pattern: &str) -> Result<Override> {
    cached_rel_override(pattern)
}

fn query_walker(query: &Query, threads: usize) -> Result<WalkBuilder> {
    let globs: Vec<&str> = query.glob.as_deref().into_iter().collect();
    let mut walker = walk(&query.root, &globs, false, false)?;
    if let Some(prefix) = query.glob.as_deref().and_then(literal_prefix) {
        prune_to(&mut walker, &query.root, vec![prefix]);
    }
    if let Some(kind) = query.file_type.as_deref() {
        walker.types(build_types(kind)?);
    }
    walker.threads(threads);
    Ok(walker)
}

struct SnapCollector<'a> {
    root: &'a Path,
    prefix: &'a str,
    local: Vec<cache::SnapEntry>,
    dest: &'a Mutex<Vec<cache::SnapEntry>>,
}

impl Drop for SnapCollector<'_> {
    fn drop(&mut self) {
        if !self.local.is_empty() {
            self.dest.lock().unwrap().append(&mut self.local);
        }
    }
}

fn build_search_snapshot_guarded(
    root: &Path,
    prefix: &str,
    watch_version: u64,
    threads: usize,
) -> Result<Arc<cache::SearchSnapshot>> {
    let mut walker = walk(root, &[], false, false)?;
    walker.threads(threads);
    let collected: Mutex<Vec<cache::SnapEntry>> = Mutex::new(Vec::new());
    walker.build_parallel().run(|| {
        let mut collector = SnapCollector {
            root,
            prefix,
            local: Vec::with_capacity(256),
            dest: &collected,
        };
        Box::new(move |entry| {
            if let Ok(entry) = entry
                && entry.file_type().is_some_and(|k| k.is_file())
                && let Ok(relative) = entry.path().strip_prefix(collector.root)
            {
                let rel_slash = slash(relative);
                let cache_key = format!("{}{}", collector.prefix, cache::fold(&rel_slash));
                let file_name = rel_slash
                    .rsplit_once('/')
                    .map_or(rel_slash.as_str(), |(_, f)| f);
                let ext = file_name
                    .rsplit_once('.')
                    .map_or("", |(_, e)| e)
                    .to_owned()
                    .into_boxed_str();
                let depth = (rel_slash.bytes().filter(|&b| b == b'/').count() + 1)
                    .min(u16::MAX as usize) as u16;
                let meta = entry.metadata().ok();
                let len = meta.as_ref().map_or(0, fs::Metadata::len);
                let modified = meta.as_ref().and_then(|m| m.modified().ok());
                let version = meta.as_ref().and_then(cache::Version::new);
                collector.local.push(cache::SnapEntry {
                    rel_path: rel_slash.into_boxed_str(),
                    cache_key: cache_key.into_boxed_str(),
                    ext,
                    depth,
                    len,
                    modified,
                    version,
                });
            }
            WalkState::Continue
        })
    });
    let entries = collected.into_inner().unwrap();
    let snap = cache::SearchSnapshot::from_walk_entries(root, prefix, watch_version, entries);
    cache::store_search_snapshot(snap.clone());
    Ok(snap)
}

/// Obtain a `SearchSnapshot` for `root` if caching is enabled. When `allow_build` is false
/// (for narrow queries before any full snapshot exists), returns `None` on cold miss so narrow
/// queries don't pay for a full-tree walk.
fn get_snapshot(root: &Path, threads: usize, allow_build: bool) -> Result<Option<Arc<cache::SearchSnapshot>>> {
    let Some((prefix, version, hit)) = cache::lookup_search_snapshot(root) else {
        return Ok(None);
    };
    if let Some(snap) = hit {
        return Ok(Some(snap));
    }
    if !allow_build {
        return Ok(None);
    }
    Ok(Some(build_search_snapshot_guarded(
        root, &prefix, version, threads,
    )?))
}

/// Compute (and cache on the snapshot) the sorted list of doc IDs matching `file_type`.
fn snapshot_type_ids(snap: &cache::SearchSnapshot, kind: &str) -> Result<Arc<Vec<u32>>> {
    if let Some(hit) = snap.type_cache.read().unwrap().get(kind) {
        return Ok(hit.clone());
    }
    let types = build_types(kind)?;
    let ids: Vec<u32> = snap
        .entries
        .par_iter()
        .enumerate()
        .filter_map(|(i, e)| types.matched(Path::new(e.rel_path.as_ref()), false).is_whitelist().then_some(i as u32))
        .collect();
    let arc = Arc::new(ids);
    snap.type_cache
        .write()
        .unwrap()
        .insert(kind.to_owned().into_boxed_str(), arc.clone());
    Ok(arc)
}

/// Compute eligible sorted doc IDs for a grep query on `snap`.
/// Returns `Ok(None)` when ALL entries (`0..snap.entries.len()`) are eligible.
fn eligible_grep_ids(snap: &cache::SearchSnapshot, query: &Query) -> Result<Option<Arc<Vec<u32>>>> {
    let type_ids = match query.file_type.as_deref() {
        Some(kind) => Some(snapshot_type_ids(snap, kind)?),
        None => None,
    };
    let Some(glob_str) = query.glob.as_deref() else {
        return Ok(type_ids);
    };
    let negated = glob_str.starts_with('!');
    let filter = build_rel_override(glob_str)?;
    let matches_glob = |rel: &str| {
        let m = filter.matched(Path::new(rel), false);
        m.is_whitelist() || (negated && !m.is_ignore())
    };
    let range = literal_prefix_slash(glob_str)
        .map(|p| snap.prefix_range(&p))
        .unwrap_or(0..snap.entries.len());

    let ids: Vec<u32> = if let Some(t_ids) = type_ids {
        // Intersect range & type_ids & glob filter
        let lo = t_ids.partition_point(|&id| (id as usize) < range.start);
        let hi = t_ids.partition_point(|&id| (id as usize) < range.end);
        let slice = &t_ids[lo..hi];
        if slice.len() > 2048 {
            slice
                .par_iter()
                .copied()
                .filter(|&id| matches_glob(&snap.entries[id as usize].rel_path))
                .collect()
        } else {
            slice
                .iter()
                .copied()
                .filter(|&id| matches_glob(&snap.entries[id as usize].rel_path))
                .collect()
        }
    } else if range.len() > 2048 {
        range
            .into_par_iter()
            .filter_map(|id| matches_glob(&snap.entries[id].rel_path).then_some(id as u32))
            .collect()
    } else {
        range
            .filter_map(|id| matches_glob(&snap.entries[id].rel_path).then_some(id as u32))
            .collect()
    };
    Ok(Some(Arc::new(ids)))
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

/// Format sorted doc IDs from a `SearchSnapshot` into the standard paginated path output.
fn finish_snap_paths(
    snap: &cache::SearchSnapshot,
    matched_ids: &[u32],
    total_found: usize,
    query: &Query,
    start: Instant,
) -> String {
    let mut page = Page {
        total: query.offset.min(total_found),
        remaining_bytes: crate::MAX_OUT.saturating_sub(256),
        ..Page::default()
    };
    for &id in matched_ids.iter().skip(query.offset).take(query.limit) {
        page.push(&snap.format_path(id as usize), query);
    }
    page.total = total_found;
    page.finish(query.offset, "files", start, "No matches")
}

/// Fast non-binary large-file literal matcher (512 KiB reusable buffer + single-pass SIMD memmem).
/// Avoids scanning non-matching files twice for NUL bytes: only checks for preceding NUL bytes when
/// a match is actually found (exact `BinaryDetection::quit(0)` semantics, ~1.8x less memory bandwidth!).
fn match_large_file_literal(
    path: &Path,
    lit: &[u8],
    finder: &memmem::Finder<'_>,
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    buf: &mut Vec<u8>,
) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let overlap = lit.len().saturating_sub(1);
    let want = 512 * 1024 + overlap;
    if buf.len() < want {
        buf.resize(want, 0);
    }
    let mut carry = 0usize;
    let mut first_chunk = true;
    let mut abs_offset = 0u64;
    loop {
        let n = match file.read(&mut buf[carry..want]) {
            Ok(0) => return false,
            Ok(n) => n,
            Err(_) => return false,
        };
        let valid = carry + n;
        if first_chunk {
            first_chunk = false;
            if valid >= 2 && (buf[..2] == [0xFF, 0xFE] || buf[..2] == [0xFE, 0xFF]) {
                let mut found = FirstMatch::default();
                return searcher.search_path(matcher, path, &mut found).is_ok() && found.0;
            }
        }
        if let Some(hit) = finder.find(&buf[..valid]) {
            if abs_offset == 0 {
                return memchr::memchr(0, &buf[..hit]).is_none();
            }
            if memchr::memchr(0, &buf[..hit]).is_some() {
                return false;
            }
            use std::io::{Seek, SeekFrom};
            if file.seek(SeekFrom::Start(0)).is_err() {
                return false;
            }
            let mut rem = abs_offset as usize;
            while rem > 0 {
                let take = rem.min(buf.len());
                match file.read(&mut buf[..take]) {
                    Ok(0) | Err(_) => return false,
                    Ok(r) => {
                        if memchr::memchr(0, &buf[..r]).is_some() {
                            return false;
                        }
                        rem -= r;
                    }
                }
            }
            return true;
        }
        if overlap > 0 && valid > overlap {
            abs_offset += (valid - overlap) as u64;
            buf.copy_within(valid - overlap..valid, 0);
            carry = overlap;
        } else {
            abs_offset += valid as u64;
            carry = 0;
        }
    }
}

/// Fast line-count for single-line exact literals on non-binary slices.
fn count_literal_lines(bytes: &[u8], finder: &memmem::Finder<'_>) -> usize {
    let mut count = 0usize;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some(rel) = finder.find(&bytes[pos..]) else {
            break;
        };
        count += 1;
        let hit = pos + rel;
        match memchr::memchr(b'\n', &bytes[hit..]) {
            Some(nl) => pos = hit + nl + 1,
            None => break,
        }
    }
    count
}

fn search_file<S: Sink>(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    path: &Path,
    cached: Option<&cache::CachedBytes>,
    sink: S,
) -> std::result::Result<(), S::Error> {
    match cached {
        Some(c) if !c.is_binary => searcher.search_slice(matcher, &c.bytes, sink),
        Some(c) => searcher.search_reader(matcher, c.bytes.as_slice(), sink),
        None => searcher.search_path(matcher, path, sink),
    }
}

fn match_doc_paths(
    snap: &cache::SearchSnapshot,
    id: usize,
    cached: Option<&cache::CachedBytes>,
    prepared: &PreparedGrep,
    finder: Option<&memmem::Finder<'_>>,
    searcher: &mut Searcher,
    large_buf: &mut Vec<u8>,
) -> bool {
    if let Some(c) = cached {
        if !c.is_binary {
            if let Some(f) = finder {
                return f.find(&c.bytes).is_some();
            }
            let mut found = FirstMatch::default();
            return searcher
                .search_slice(&prepared.compiled.matcher, &c.bytes, &mut found)
                .is_ok()
                && found.0;
        }
        let mut found = FirstMatch::default();
        return searcher
            .search_reader(&prepared.compiled.matcher, c.bytes.as_slice(), &mut found)
            .is_ok()
            && found.0;
    }
    let path = snap.root.join(snap.entries[id].rel_path.as_ref());
    if let (Some(lit), Some(f)) = (prepared.compiled.exact_literal.as_deref(), finder) {
        return match_large_file_literal(
            &path,
            lit,
            f,
            searcher,
            &prepared.compiled.matcher,
            large_buf,
        );
    }
    let mut found = FirstMatch::default();
    searcher
        .search_path(&prepared.compiled.matcher, &path, &mut found)
        .is_ok()
        && found.0
}

fn grep_paths_snapshot(
    snap: &Arc<cache::SearchSnapshot>,
    prepared: &[PreparedGrep],
    start: Instant,
) -> Result<Vec<String>> {
    let eligible = eligible_grep_ids(snap, &prepared[0].query)?;
    let n_docs = snap.entries.len();
    let eligible_len = eligible.as_ref().map_or(n_docs, |v| v.len());

    // O(1) skip when all small files in the snapshot are already cached!
    let mut ephemeral: HashMap<usize, Arc<cache::CachedBytes>> = HashMap::new();
    let mut bulk_populated = false;
    if snap.missing_small.load(std::sync::atomic::Ordering::Acquire) > 0 {
        let missing_ids: Vec<usize> = {
            let guard = snap.contents.read().unwrap();
            let check = |id: usize| {
                guard[id].is_none() && snap.entries[id].len <= cache::SHARE_MAX
            };
            if let Some(ref ids) = eligible {
                ids.iter().copied().map(|i| i as usize).filter(|&i| check(i)).collect()
            } else {
                (0..n_docs).filter(|&i| check(i)).collect()
            }
        };
        if !missing_ids.is_empty() {
            let generation = cache::next_generation();
            let loaded: Vec<(usize, Arc<cache::CachedBytes>, bool)> = missing_ids
                .par_iter()
                .filter_map(|&id| {
                    let e = &snap.entries[id];
                    let path = snap.root.join(e.rel_path.as_ref());
                    let (bytes, settled) = cache::read_small_file(&path, e.len, e.version)?;
                    Some((id, bytes, settled))
                })
                .collect();
            let mut to_store = Vec::new();
            for (id, bytes, settled) in loaded {
                if settled {
                    to_store.push((id, bytes));
                } else {
                    ephemeral.insert(id, bytes);
                }
            }
            if !to_store.is_empty() {
                bulk_populated = to_store.len() >= 256;
                snap.populate_missing(to_store, generation);
            }
        }
    }
    if eligible.is_none() || eligible_len >= 64 {
        snap.maybe_build_trigram(bulk_populated);
    }

    let trigram = snap.trigram.read().unwrap().clone();
    let contents = snap.contents.read().unwrap();

    let mut outputs: Vec<Option<String>> = vec![None; prepared.len()];
    let mut dense_indices: Vec<usize> = Vec::new();

    for (qi, prep) in prepared.iter().enumerate() {
        if let Some(ref tri) = trigram
            && let Some(raw_cands) = prep.compiled.tri_plan.eval(tri)
        {
            let cands = tri.finalize_candidates(raw_cands);
            let filtered: Vec<u32> = if let Some(ref elig) = eligible {
                if cands.len() <= elig.len() {
                    cache::intersect_sorted(&cands, elig)
                } else {
                    cache::intersect_sorted(elig, &cands)
                }
            } else {
                cands
            };
            if filtered.len() * 10 <= eligible_len * 3 || filtered.len() <= 512 {
                let finder = prep
                    .compiled
                    .exact_literal
                    .as_deref()
                    .map(memmem::Finder::new);
                let has_uncached = filtered
                    .iter()
                    .any(|&id| contents[id as usize].is_none());
                let matched_ids: Vec<u32> = if filtered.len() > 64 || (has_uncached && filtered.len() >= 4) {
                    filtered
                        .par_iter()
                        .copied()
                        .map_init(
                            || (searcher(&prep.query, false), Vec::new()),
                            |(srch, large_buf), id| {
                                let idx = id as usize;
                                let c = contents[idx]
                                    .as_deref()
                                    .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
                                match_doc_paths(snap, idx, c, prep, finder.as_ref(), srch, large_buf)
                                    .then_some(id)
                            },
                        )
                        .flatten()
                        .collect()
                } else {
                    let mut srch = searcher(&prep.query, false);
                    let mut large_buf = Vec::new();
                    filtered
                        .iter()
                        .copied()
                        .filter(|&id| {
                            let idx = id as usize;
                            let c = contents[idx]
                                .as_deref()
                                .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
                            match_doc_paths(
                                snap,
                                idx,
                                c,
                                prep,
                                finder.as_ref(),
                                &mut srch,
                                &mut large_buf,
                            )
                        })
                        .collect()
                };
                let total = matched_ids.len();
                outputs[qi] = Some(finish_snap_paths(snap, &matched_ids, total, &prep.query, start));
                continue;
            }
        }
        dense_indices.push(qi);
    }

    if dense_indices.len() == 1 {
        let qi = dense_indices[0];
        let prep = &prepared[qi];
        let keep = prep.query.offset.saturating_add(prep.query.limit);
        let finder = prep
            .compiled
            .exact_literal
            .as_deref()
            .map(memmem::Finder::new);

        let scan_chunk = |ids: &[u32]| -> (usize, Vec<u32>) {
            let mut srch = searcher(&prep.query, false);
            let mut large_buf = Vec::new();
            let mut found = 0usize;
            let mut kept = Vec::new();
            for &id in ids {
                let idx = id as usize;
                let c = contents[idx]
                    .as_deref()
                    .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
                if match_doc_paths(snap, idx, c, prep, finder.as_ref(), &mut srch, &mut large_buf) {
                    found += 1;
                    if kept.len() < keep {
                        kept.push(id);
                    }
                }
            }
            (found, kept)
        };

        let (total, kept) = if let Some(ref ids) = eligible {
            let chunk_sz = (ids.len() / rayon::current_num_threads().max(1)).clamp(4, 1024);
            let chunks: Vec<(usize, Vec<u32>)> = ids
                .par_chunks(chunk_sz)
                .map(scan_chunk)
                .collect();
            merge_ordered_chunks(chunks, keep)
        } else {
            let chunk_sz = (n_docs / rayon::current_num_threads().max(1)).clamp(64, 1024);
            let starts: Vec<usize> = (0..n_docs).step_by(chunk_sz).collect();
            let chunks: Vec<(usize, Vec<u32>)> = starts
                .into_par_iter()
                .map(|lo| {
                    let hi = (lo + chunk_sz).min(n_docs);
                    let mut srch = searcher(&prep.query, false);
                    let mut large_buf = Vec::new();
                    let mut found = 0usize;
                    let mut kept = Vec::new();
                    for idx in lo..hi {
                        let c = contents[idx]
                            .as_deref()
                            .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
                        if match_doc_paths(
                            snap,
                            idx,
                            c,
                            prep,
                            finder.as_ref(),
                            &mut srch,
                            &mut large_buf,
                        ) {
                            found += 1;
                            if kept.len() < keep {
                                kept.push(idx as u32);
                            }
                        }
                    }
                    (found, kept)
                })
                .collect();
            merge_ordered_chunks(chunks, keep)
        };
        outputs[qi] = Some(finish_snap_paths(snap, &kept, total, &prep.query, start));
    } else if dense_indices.len() > 1 {
        let first_ci = prepared[dense_indices[0]].compiled.ignore_case;
        let can_regex_set = dense_indices.iter().all(|&qi| {
            !prepared[qi].compiled.multiline && prepared[qi].compiled.ignore_case == first_ci
        });
        let regex_set = if can_regex_set {
            let patterns: Vec<&str> = dense_indices
                .iter()
                .map(|&qi| prepared[qi].compiled.pattern.as_str())
                .collect();
            RegexSetBuilder::new(&patterns)
                .case_insensitive(first_ci)
                .multi_line(true)
                .build()
                .ok()
        } else {
            None
        };
        let finders: Vec<Option<memmem::Finder<'_>>> = dense_indices
            .iter()
            .map(|&qi| {
                prepared[qi]
                    .compiled
                    .exact_literal
                    .as_deref()
                    .map(memmem::Finder::new)
            })
            .collect();
        let keeps: Vec<usize> = dense_indices
            .iter()
            .map(|&qi| prepared[qi].query.offset.saturating_add(prepared[qi].query.limit))
            .collect();

        let run_multi_chunk = |range_ids: &[u32]| -> Vec<(usize, Vec<u32>)> {
            let mut srchs: Vec<Searcher> = dense_indices
                .iter()
                .map(|&qi| searcher(&prepared[qi].query, false))
                .collect();
            let mut large_buf = Vec::new();
            let mut acc: Vec<(usize, Vec<u32>)> =
                vec![(0, Vec::new()); dense_indices.len()];
            for &id in range_ids {
                let idx = id as usize;
                let c = contents[idx]
                    .as_deref()
                    .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
                if let (Some(rset), Some(cb)) = (&regex_set, c)
                    && !cb.is_binary
                {
                    for m in rset.matches(&cb.bytes).into_iter() {
                        acc[m].0 += 1;
                        if acc[m].1.len() < keeps[m] {
                            acc[m].1.push(id);
                        }
                    }
                } else {
                    for (slot, &qi) in dense_indices.iter().enumerate() {
                        if match_doc_paths(
                            snap,
                            idx,
                            c,
                            &prepared[qi],
                            finders[slot].as_ref(),
                            &mut srchs[slot],
                            &mut large_buf,
                        ) {
                            acc[slot].0 += 1;
                            if acc[slot].1.len() < keeps[slot] {
                                acc[slot].1.push(id);
                            }
                        }
                    }
                }
            }
            acc
        };

        let all_ids: Vec<u32>;
        let id_slice: &[u32] = if let Some(ref ids) = eligible {
            ids.as_slice()
        } else {
            all_ids = (0..n_docs as u32).collect();
            &all_ids
        };
        let chunk_sz = (id_slice.len() / rayon::current_num_threads().max(1)).clamp(4, 1024);
        let chunk_results: Vec<Vec<(usize, Vec<u32>)>> = id_slice
            .par_chunks(chunk_sz)
            .map(run_multi_chunk)
            .collect();

        for (slot, &qi) in dense_indices.iter().enumerate() {
            let per_slot: Vec<(usize, Vec<u32>)> = chunk_results
                .iter()
                .map(|c| (c[slot].0, c[slot].1.clone()))
                .collect();
            let (total, kept) = merge_ordered_chunks(per_slot, keeps[slot]);
            outputs[qi] = Some(finish_snap_paths(
                snap,
                &kept,
                total,
                &prepared[qi].query,
                start,
            ));
        }
    }

    Ok(outputs.into_iter().map(Option::unwrap).collect())
}

fn merge_ordered_chunks(chunks: Vec<(usize, Vec<u32>)>, keep: usize) -> (usize, Vec<u32>) {
    let mut total = 0usize;
    let mut kept = Vec::with_capacity(keep.min(1024));
    for (found, mut part) in chunks {
        total += found;
        if kept.len() < keep {
            let need = keep - kept.len();
            if part.len() > need {
                part.truncate(need);
            }
            kept.extend(part);
        }
    }
    (total, kept)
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
                &input.compiled.matcher,
                path,
                bytes.as_deref(),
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
    let first = &prepared[0].query;
    let is_narrow = first.glob.as_deref().and_then(literal_prefix).is_some();
    if let Some(snap) = get_snapshot(&first.root, threads, !is_narrow)? {
        return grep_paths_snapshot(&snap, prepared, start);
    }

    let results = Mutex::new(
        prepared
            .iter()
            .map(|p| PathPage::new(&p.query))
            .collect::<Vec<_>>(),
    );
    let scope = cache::Scope::new(&first.root);
    query_walker(first, threads)?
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
    bytes: Option<&cache::CachedBytes>,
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
    let compiled = compile_pattern(
        name,
        flag(args, "-i") || flag(args, "ignore_case"),
        query.multiline,
    )
    .map_err(|e| format!("Invalid regex: {e}"))?;
    Ok(PreparedGrep { query, compiled })
}

/// Fast `Mode::Count` and `Mode::Content` over a `SearchSnapshot` (using TrigramIndex +
/// parallel cached-slice literal line counting for `Mode::Count`!).
fn grep_snapshot_non_paths(
    snap: &Arc<cache::SearchSnapshot>,
    prepared: &PreparedGrep,
    start: Instant,
) -> Result<String> {
    let query = &prepared.query;
    let eligible = eligible_grep_ids(snap, query)?;
    let n_docs = snap.entries.len();
    let eligible_len = eligible.as_ref().map_or(n_docs, |v| v.len());

    let mut ephemeral: HashMap<usize, Arc<cache::CachedBytes>> = HashMap::new();
    if snap.missing_small.load(std::sync::atomic::Ordering::Acquire) > 0 {
        let missing_ids: Vec<usize> = {
            let guard = snap.contents.read().unwrap();
            let check = |id: usize| guard[id].is_none() && snap.entries[id].len <= cache::SHARE_MAX;
            if let Some(ref ids) = eligible {
                ids.iter().copied().map(|i| i as usize).filter(|&i| check(i)).collect()
            } else {
                (0..n_docs).filter(|&i| check(i)).collect()
            }
        };
        if !missing_ids.is_empty() {
            let generation = cache::next_generation();
            let loaded: Vec<(usize, Arc<cache::CachedBytes>, bool)> = missing_ids
                .par_iter()
                .filter_map(|&id| {
                    let e = &snap.entries[id];
                    let path = snap.root.join(e.rel_path.as_ref());
                    let (bytes, settled) = cache::read_small_file(&path, e.len, e.version)?;
                    Some((id, bytes, settled))
                })
                .collect();
            let mut to_store = Vec::new();
            for (id, bytes, settled) in loaded {
                if settled {
                    to_store.push((id, bytes));
                } else {
                    ephemeral.insert(id, bytes);
                }
            }
            if !to_store.is_empty() {
                snap.populate_missing(to_store, generation);
            }
        }
    }
    if eligible.is_none() || eligible_len >= 64 {
        snap.maybe_build_trigram(false);
    }

    // Optionally narrow candidate set via trigram index!
    let trigram_filtered: Option<Vec<u32>> = {
        let tri = snap.trigram.read().unwrap().clone();
        tri.and_then(|t| {
            let raw = prepared.compiled.tri_plan.eval(&t)?;
            let cands = t.finalize_candidates(raw);
            let out = if let Some(ref elig) = eligible {
                if cands.len() <= elig.len() {
                    cache::intersect_sorted(&cands, elig)
                } else {
                    cache::intersect_sorted(elig, &cands)
                }
            } else {
                cands
            };
            (out.len() * 10 <= eligible_len * 3 || out.len() <= 512).then_some(out)
        })
    };

    let contents = snap.contents.read().unwrap();
    let keep = query.offset.saturating_add(query.limit);

    // Ultra-fast Mode::Count path: zero global Mutex locking, direct SIMD literal counting!
    if query.mode == Mode::Count {
        let finder = prepared
            .compiled
            .exact_literal
            .as_deref()
            .map(memmem::Finder::new);

        let count_doc = |idx: usize, srch: &mut Searcher, buf: &mut Lines| -> usize {
            let c = contents[idx]
                .as_deref()
                .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
            if let (Some(cb), Some(f)) = (c, finder.as_ref())
                && !cb.is_binary
            {
                return count_literal_lines(&cb.bytes, f);
            }
            let path = snap.root.join(snap.entries[idx].rel_path.as_ref());
            if match_file(srch, &prepared.compiled.matcher, &path, c, query, buf).is_ok()
                && buf.total > 0
            {
                // SummaryKind::Count outputs `path:COUNT\n`
                let line = String::from_utf8_lossy(&buf.saved);
                if let Some((_, num)) = line.trim_end().rsplit_once(':')
                    && let Ok(n) = num.parse::<usize>()
                {
                    return n;
                }
                return 1;
            }
            0
        };

        let all_ids_owned: Vec<u32>;
        let slice: &[u32] = if let Some(ref tf) = trigram_filtered {
            tf.as_slice()
        } else if let Some(ref elig) = eligible {
            elig.as_slice()
        } else {
            all_ids_owned = (0..n_docs as u32).collect();
            &all_ids_owned
        };

        let chunk_sz = (slice.len() / rayon::current_num_threads().max(1)).clamp(64, 2048);
        let chunks: Vec<(usize, Vec<(u32, usize)>)> = slice
            .par_chunks(chunk_sz)
            .map(|ids| {
                let mut srch = searcher(query, false);
                let mut buf = Lines::new(4);
                let mut found = 0usize;
                let mut kept = Vec::new();
                for &id in ids {
                    let n = count_doc(id as usize, &mut srch, &mut buf);
                    if n > 0 {
                        found += 1;
                        if kept.len() < keep {
                            kept.push((id, n));
                        }
                    }
                }
                (found, kept)
            })
            .collect();

        let mut total_files = 0usize;
        let mut rows: Vec<(u32, usize)> = Vec::with_capacity(keep.min(1024));
        for (found, mut part) in chunks {
            total_files += found;
            if rows.len() < keep {
                let need = keep - rows.len();
                if part.len() > need {
                    part.truncate(need);
                }
                rows.extend(part);
            }
        }

        let mut page = Page {
            total: query.offset.min(total_files),
            remaining_bytes: crate::MAX_OUT.saturating_sub(256),
            ..Page::default()
        };
        for (id, n) in rows.into_iter().skip(query.offset).take(query.limit) {
            page.push(&format!("{}:{n}", snap.format_path(id as usize)), query);
        }
        page.total = total_files;
        return Ok(page.finish(query.offset, "files", start, "No matches"));
    }

    // Mode::Content over snapshot (leverages trigram narrowing + cached slices!)
    let save_lines = keep;
    let page = Mutex::new(Page {
        remaining_bytes: crate::MAX_OUT.saturating_sub(256),
        ..Page::default()
    });
    let finder = prepared
        .compiled
        .exact_literal
        .as_deref()
        .map(memmem::Finder::new);

    let all_ids_owned: Vec<u32>;
    let slice: &[u32] = if let Some(ref tf) = trigram_filtered {
        tf.as_slice()
    } else if let Some(ref elig) = eligible {
        elig.as_slice()
    } else {
        all_ids_owned = (0..n_docs as u32).collect();
        &all_ids_owned
    };

    let chunk_sz = (slice.len() / rayon::current_num_threads().max(1)).clamp(32, 1024);
    slice.par_chunks(chunk_sz).for_each(|ids| {
        let mut srch = searcher(query, false);
        let mut buf = Lines::new(save_lines);
        for &id in ids {
            let idx = id as usize;
            let c = contents[idx]
                .as_deref()
                .or_else(|| ephemeral.get(&idx).map(Arc::as_ref));
            // Fast pre-check before constructing StandardBuilder printer!
            if let (Some(cb), Some(f)) = (c, finder.as_ref())
                && !cb.is_binary
                && f.find(&cb.bytes).is_none()
            {
                continue;
            }
            let path = snap.root.join(snap.entries[idx].rel_path.as_ref());
            if match_file(&mut srch, &prepared.compiled.matcher, &path, c, query, &mut buf).is_ok()
                && buf.total > 0
            {
                page.lock().unwrap().add_file(&buf, query);
            }
        }
    });

    Ok(page
        .into_inner()
        .unwrap()
        .finish(query.offset, "lines", start, "No matches"))
}

fn grep(cwd: &Path, args: &Value, threads: usize) -> Result<String> {
    let start = Instant::now();
    let prepared = prepare_grep(cwd, args)?;
    let is_narrow = prepared
        .query
        .glob
        .as_deref()
        .and_then(literal_prefix)
        .is_some();
    // Fast path: check live watched snapshot BEFORE calling `root.is_dir()` syscall!
    if let Some(snap) = get_snapshot(&prepared.query.root, threads, false)? {
        if prepared.query.mode == Mode::Paths {
            return grep_paths_snapshot(&snap, &[prepared], start).map(|mut r| r.remove(0));
        }
        return grep_snapshot_non_paths(&snap, &prepared, start);
    }
    if prepared.query.mode == Mode::Paths && prepared.query.root.is_dir() {
        return grep_paths(&[prepared], threads, start).map(|mut result| result.remove(0));
    }
    if prepared.query.root.is_dir()
        && let Some(snap) = get_snapshot(&prepared.query.root, threads, !is_narrow)?
    {
        return grep_snapshot_non_paths(&snap, &prepared, start);
    }
    let PreparedGrep { query, compiled } = prepared;
    let matched = compiled.matcher;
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
                        scope.load(&entry, false).as_deref(),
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
    pattern: String,
    rel_filter: Option<Override>,
    no_ignore: bool,
    shallow: bool,
    negated: bool,
    prefix: Option<PathBuf>,
    prefix_slash: Option<String>,
    exact_ext: Option<String>,
    offset: usize,
    limit: usize,
}

struct GlobWorker<'a> {
    prepared: &'a [PreparedGlob],
    filters: Vec<Override>,
    local: Vec<Vec<GlobEntry>>,
    destination: &'a Mutex<Vec<Vec<GlobEntry>>>,
}

impl GlobWorker<'_> {
    fn visit(&mut self, entry: ignore::DirEntry) {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            return;
        }
        let mut modified = None;
        for ((query, filter), local) in self
            .prepared
            .iter()
            .zip(&self.filters)
            .zip(&mut self.local)
        {
            if query.shallow && entry.depth() > 1 {
                continue;
            }
            let accepted = filter.matched(entry.path(), false);
            if accepted.is_whitelist() || (query.negated && !accepted.is_ignore()) {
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
    let exact_ext = exact_recursive_ext(pat).map(str::to_owned);
    let rel_filter = if exact_ext.is_some() {
        None
    } else {
        Some(cached_rel_override(pat)?)
    };
    Ok(PreparedGlob {
        root,
        pattern: pat.to_owned(),
        rel_filter,
        no_ignore: flag(args, "no_ignore"),
        shallow: !pat.contains('/') && !pat.starts_with("**"),
        negated: pat.starts_with('!'),
        prefix: literal_prefix(pat),
        prefix_slash: literal_prefix_slash(pat),
        exact_ext,
        offset: number(args, "offset", 0),
        limit: number(args, "limit", 100).min(100_000),
    })
}

fn finish_glob_ids(
    snap: &cache::SearchSnapshot,
    ids: &[u32],
    query: &PreparedGlob,
    start: Instant,
) -> String {
    let total = ids.len();
    let lines: Vec<String> = if total <= 2000 {
        // Sort by modified descending, then path ascending (ids are already path-ascending!).
        let mut ranked: Vec<(u32, SystemTime)> = ids
            .iter()
            .map(|&id| {
                let m = snap.entries[id as usize]
                    .modified
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (id, m)
            })
            .collect();
        ranked.sort_unstable_by(|(a, a_t), (b, b_t)| b_t.cmp(a_t).then_with(|| a.cmp(b)));
        ranked
            .into_iter()
            .skip(query.offset)
            .take(query.limit)
            .map(|(id, _)| snap.format_path(id as usize))
            .collect()
    } else {
        // Already sorted in exact PathBuf ascending order -> O(limit) slice!
        ids.iter()
            .skip(query.offset)
            .take(query.limit)
            .map(|&id| snap.format_path(id as usize))
            .collect()
    };
    Page {
        lines,
        total,
        ..Page::default()
    }
    .finish(query.offset, "files", start, "No files found")
}

fn glob_one_snapshot(
    snap: &cache::SearchSnapshot,
    query: &PreparedGlob,
    start: Instant,
) -> String {
    // Fast-path 1: exact `**/*.ext` -> O(1) extension bucket lookup!
    if let Some(ref ext) = query.exact_ext {
        let ids: &[u32] = snap
            .ext_buckets
            .get(ext.as_str())
            .map_or(&[], Vec::as_slice);
        return finish_glob_ids(snap, ids, query, start);
    }
    let rel_filter = query
        .rel_filter
        .as_ref()
        .expect("non-exact_ext PreparedGlob always has rel_filter");
    let matches_rel = |rel: &str| {
        let accepted = rel_filter.matched(Path::new(rel), false);
        accepted.is_whitelist() || (query.negated && !accepted.is_ignore())
    };
    // Fast-path 2: shallow pattern (e.g. `*.py`) -> check only depth-1 entries!
    if query.shallow {
        let ids: Vec<u32> = snap
            .shallow_indices
            .iter()
            .copied()
            .filter(|&id| matches_rel(&snap.entries[id as usize].rel_path))
            .collect();
        return finish_glob_ids(snap, &ids, query, start);
    }
    // Fast-path 3: literal directory prefix (e.g. `src/part_000/*.py`) -> binary search contiguous range!
    if let Some(ref dir_prefix) = query.prefix_slash {
        let range = snap.prefix_range(dir_prefix);
        let ids: Vec<u32> = if range.len() > 2048 {
            range
                .into_par_iter()
                .filter_map(|id| matches_rel(&snap.entries[id].rel_path).then_some(id as u32))
                .collect()
        } else {
            range
                .filter_map(|id| matches_rel(&snap.entries[id].rel_path).then_some(id as u32))
                .collect()
        };
        return finish_glob_ids(snap, &ids, query, start);
    }
    // General glob: parallel filter over snapshot entries (already path-sorted!)
    let ids: Vec<u32> = if snap.entries.len() > 2048 {
        (0..snap.entries.len())
            .into_par_iter()
            .filter_map(|id| matches_rel(&snap.entries[id].rel_path).then_some(id as u32))
            .collect()
    } else {
        (0..snap.entries.len())
            .filter_map(|id| matches_rel(&snap.entries[id].rel_path).then_some(id as u32))
            .collect()
    };
    finish_glob_ids(snap, &ids, query, start)
}

fn glob_group(queries: &[PreparedGlob], threads: usize, start: Instant) -> Result<Vec<String>> {
    let first = &queries[0];
    if !first.no_ignore {
        // Fast path: check existing watched snapshot BEFORE `root.is_dir()` syscall!
        if let Some(snap) = get_snapshot(&first.root, threads, false)? {
            let results: Vec<String> = if queries.len() > 1 {
                queries
                    .par_iter()
                    .map(|q| glob_one_snapshot(&snap, q, start))
                    .collect()
            } else {
                vec![glob_one_snapshot(&snap, first, start)]
            };
            return Ok(results);
        }
    }
    if !first.root.is_dir() && !first.root.is_file() {
        return Err(format!("Search path not found: {}", slash(&first.root)));
    }
    if !first.no_ignore && first.root.is_dir() {
        let all_narrow = queries
            .iter()
            .all(|q| q.shallow || q.prefix.is_some());
        if let Some(snap) = get_snapshot(&first.root, threads, !all_narrow)? {
            let results: Vec<String> = if queries.len() > 1 {
                queries
                    .par_iter()
                    .map(|q| glob_one_snapshot(&snap, q, start))
                    .collect()
            } else {
                vec![glob_one_snapshot(&snap, first, start)]
            };
            return Ok(results);
        }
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
    let filters: Result<Vec<Override>> = queries
        .iter()
        .map(|q| {
            let mut b = OverrideBuilder::new(&q.root);
            b.add(&q.pattern).map_err(|e| e.to_string())?;
            b.build().map_err(|e| e.to_string())
        })
        .collect();
    let filters = filters?;
    let all = Mutex::new(vec![Vec::new(); queries.len()]);
    walker.build_parallel().run(|| {
        let mut worker = GlobWorker {
            prepared: queries,
            filters: filters.clone(),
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

/// Non-blocking inline fast path for hot `glob` queries already backed by a live `SearchSnapshot`.
pub fn try_glob_fast(cwd: &Path, args: &Value) -> Option<Result<String>> {
    if flag(args, "no_ignore") {
        return None;
    }
    let start = Instant::now();
    if let Some(queries) = args["queries"].as_array().filter(|a| !a.is_empty()) {
        if !(2..=32).contains(&queries.len()) {
            return None;
        }
        let merged: Vec<Value> = queries
            .iter()
            .map(|q| {
                let mut m = args.as_object().cloned().unwrap_or_default();
                m.remove("queries");
                if let Some(opts) = q.as_object() {
                    m.extend(opts.clone());
                }
                Value::Object(m)
            })
            .collect();
        let prepared: Vec<PreparedGlob> = merged
            .iter()
            .map(|a| prepare_glob(cwd, a))
            .collect::<Result<Vec<_>>>()
            .ok()?;
        let first = &prepared[0];
        if !prepared.iter().all(|p| {
            p.root == first.root
                && !p.no_ignore
                && (p.exact_ext.is_some() || p.shallow || p.prefix_slash.is_some())
        }) {
            return None;
        }
        let (_, _, Some(snap)) = cache::lookup_search_snapshot(&first.root)? else {
            return None;
        };
        let parts: Vec<String> = prepared
            .iter()
            .zip(&merged)
            .enumerate()
            .map(|(i, (q, a))| {
                let text = glob_one_snapshot(&snap, q, start);
                format!(
                    "### [{}] {}\n{text}",
                    i + 1,
                    a["pattern"].as_str().unwrap_or_default()
                )
            })
            .collect();
        return Some(Ok(parts.join("\n\n")));
    }
    let q = prepare_glob(cwd, args).ok()?;
    if q.no_ignore || (q.exact_ext.is_none() && !q.shallow && q.prefix_slash.is_none()) {
        return None;
    }
    let (_, _, Some(snap)) = cache::lookup_search_snapshot(&q.root)? else {
        return None;
    };
    Some(Ok(glob_one_snapshot(&snap, &q, start)))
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
                if prepared.iter().all(|p| {
                    p.query.mode == Mode::Paths
                        && p.query.root == first.root
                        && p.query.glob == first.glob
                        && p.query.file_type == first.file_type
                }) && (get_snapshot(&first.root, *THREADS, false)
                    .ok()
                    .flatten()
                    .is_some()
                    || first.root.is_dir())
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
