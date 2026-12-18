//! Content cache, directory snapshots, and in-memory trigram index for search/tree/outline,
//! sized by `TERM_SEARCH_CACHE_MB` (256 MB by default; 0 disables caching and snapshots).
//!
//! Opening a file is the expensive part of a search on Windows: every open passes through
//! antivirus and file-system filter drivers. We keep small settled files in memory and cache
//! `.gitignore`-filtered directory snapshots (`SearchSnapshot` / `TreeSnapshot`), guarded by
//! `ReadDirectoryChangesW` with a synchronous overlapped-event barrier (`sync_watcher`) so
//! edits, renames, deletes, and `.gitignore` updates are reflected immediately on the next query.

use rayon::prelude::*;
use std::{
    cmp::Ordering,
    collections::HashMap,
    fs,
    hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrd},
    },
    thread,
    time::{Duration, SystemTime},
};

/// 1-cycle FxHash for internal `u32` trigram keys (3x faster build & lookup than SipHash).
#[derive(Default)]
struct FxHasher(u64);
impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517cc1b727220a95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517cc1b727220a95);
    }
}
type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Files above this size are searched straight from disk, as before.
pub const SHARE_MAX: u64 = 256 * 1024;
const SHARDS: usize = 64;
const SETTLE: Duration = Duration::from_secs(2);
const MAX_SNAPSHOTS: usize = 8;
const TRIGRAM_MIN_DOCS: usize = 64;

/// Cached file bytes with precomputed binary/UTF-16 flags (eliminates repeated full-file memchr(0)).
pub struct CachedBytes {
    pub bytes: Vec<u8>,
    pub is_binary: bool,
}

impl CachedBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        let is_utf16_bom = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
        let is_binary = is_utf16_bom || memchr::memchr(0, &bytes).is_some();
        Self { bytes, is_binary }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Version {
    pub(crate) fn new(metadata: &fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

struct Entry {
    len: u64,
    version: Version,
    bytes: Arc<CachedBytes>,
    used: u64,
}

struct Cache {
    shards: Vec<Mutex<HashMap<String, Entry>>>,
    hasher: RandomState,
    total: AtomicUsize,
    cap: usize,
    generation: AtomicU64,
    full: AtomicU64,
    evict_cursor: AtomicUsize,
}

static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache {
    shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
    hasher: RandomState::new(),
    total: AtomicUsize::new(0),
    cap: crate::env_number("TERM_SEARCH_CACHE_MB", 256, 16_384) << 20,
    generation: AtomicU64::new(0),
    full: AtomicU64::new(u64::MAX),
    evict_cursor: AtomicUsize::new(0),
});

fn cost(key_len: usize, bytes: usize) -> usize {
    key_len + bytes + 96
}

impl Cache {
    fn shard_index(&self, key: &str) -> usize {
        self.hasher.hash_one(key) as usize % SHARDS
    }

    fn shard(&self, key: &str) -> &Mutex<HashMap<String, Entry>> {
        &self.shards[self.shard_index(key)]
    }

    fn get(
        &self,
        key: &str,
        len: u64,
        version: Version,
        generation: u64,
    ) -> Option<Arc<CachedBytes>> {
        let mut shard = self.shard(key).lock().unwrap();
        let entry = shard.get_mut(key)?;
        if entry.len == len && entry.version == version {
            entry.used = generation;
            return Some(entry.bytes.clone());
        }
        let stale = shard.remove(key)?;
        self.total
            .fetch_sub(cost(key.len(), stale.bytes.bytes.len()), AtomicOrd::Relaxed);
        None
    }

    fn get_any(&self, key: &str) -> Option<Arc<CachedBytes>> {
        let shard = self.shard(key).lock().unwrap();
        shard.get(key).map(|e| e.bytes.clone())
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn remove(&self, key: &str) {
        if let Some(old) = self.shard(key).lock().unwrap().remove(key) {
            self.total
                .fetch_sub(cost(key.len(), old.bytes.bytes.len()), AtomicOrd::Relaxed);
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn remove_prefix(&self, prefix: &str) {
        for shard in &self.shards {
            shard.lock().unwrap().retain(|key, entry| {
                let keep = !key.starts_with(prefix);
                if !keep {
                    self.total
                        .fetch_sub(cost(key.len(), entry.bytes.bytes.len()), AtomicOrd::Relaxed);
                }
                keep
            });
        }
    }

    fn insert(
        &self,
        key: String,
        len: u64,
        version: Version,
        bytes: Arc<CachedBytes>,
        generation: u64,
    ) {
        let size = cost(key.len(), bytes.bytes.len());
        let idx = self.shard_index(&key);
        if self.total.load(AtomicOrd::Relaxed) + size > self.cap
            && !self.evict_local(idx, size, generation)
        {
            return;
        }
        self.total.fetch_add(size, AtomicOrd::Relaxed);
        let entry = Entry {
            len,
            version,
            bytes,
            used: generation,
        };
        let key_len = key.len();
        if let Some(old) = self.shards[idx].lock().unwrap().insert(key, entry) {
            self.total
                .fetch_sub(cost(key_len, old.bytes.bytes.len()), AtomicOrd::Relaxed);
        }
    }

    /// O(1) amortized approximate-LRU eviction using per-shard sampling.
    fn evict_local(&self, start_shard: usize, needed: usize, generation: u64) -> bool {
        if self.full.load(AtomicOrd::Relaxed) == generation {
            return false;
        }
        if needed > self.cap {
            return false;
        }
        let target = self.cap.saturating_sub(needed.max(self.cap / 32));
        let mut probed = 0usize;
        let base = if self.shards[start_shard].try_lock().is_ok() {
            start_shard
        } else {
            self.evict_cursor.fetch_add(1, AtomicOrd::Relaxed) % SHARDS
        };
        while self.total.load(AtomicOrd::Relaxed) + needed > self.cap && probed < SHARDS {
            let shard_idx = (base + probed) % SHARDS;
            probed += 1;
            let mut shard = self.shards[shard_idx].lock().unwrap();
            if shard.is_empty() {
                continue;
            }
            let mut victims = Vec::new();
            for (k, e) in shard.iter() {
                if e.used < generation {
                    victims.push((e.used, k.clone()));
                    if victims.len() >= 16 {
                        break;
                    }
                }
            }
            if victims.is_empty() {
                continue;
            }
            victims.sort_unstable_by_key(|(used, _)| *used);
            for (_, k) in victims.into_iter().take(8) {
                if let Some(entry) = shard.remove(&k) {
                    self.total.fetch_sub(
                        cost(k.len(), entry.bytes.bytes.len()),
                        AtomicOrd::Relaxed,
                    );
                }
                if self.total.load(AtomicOrd::Relaxed) <= target {
                    return true;
                }
            }
        }
        let fits = self.total.load(AtomicOrd::Relaxed) + needed <= self.cap;
        if !fits {
            self.full.store(generation, AtomicOrd::Relaxed);
        }
        fits
    }
}

/// Case-folded key text: NTFS names are case-insensitive and both slash styles name the same file.
pub(crate) fn fold(text: &str) -> String {
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_owned()
    }
}

pub(crate) fn canonical_prefix(root: &Path) -> Option<(PathBuf, String)> {
    let real = fs::canonicalize(root).ok()?;
    let text = real.to_string_lossy();
    let text = text
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .unwrap_or_else(|| text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned());
    let separator = std::path::MAIN_SEPARATOR;
    let mut prefix = fold(&text);
    if !prefix.ends_with(separator) {
        prefix.push(separator);
    }
    Some((real, prefix))
}

/// Compare two `'/'`-separated relative paths in exact `Path::components()` order.
pub(crate) fn cmp_rel_paths(a: &str, b: &str) -> Ordering {
    a.split('/').cmp(b.split('/'))
}

// ---------------------------------------------------------------------------
// Directory Snapshots (SearchSnapshot & TreeSnapshot) + In-Memory Trigram Index
// ---------------------------------------------------------------------------

pub struct SnapEntry {
    pub rel_path: Box<str>,
    pub cache_key: Box<str>,
    pub ext: Box<str>,
    pub depth: u16,
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub version: Option<Version>,
}

enum Postings {
    List(Vec<u32>),
    Dense,
}

pub struct TrigramIndex {
    table: FxMap<u32, Postings>,
    /// Docs that were unindexed (large > SHARE_MAX, binary/UTF-16, unsettled, or uncached).
    always_check: Vec<u32>,
    /// Lock-free bitset of docs modified after this index was built.
    dirty_bits: Vec<AtomicU64>,
    num_docs: usize,
}

impl TrigramIndex {
    fn build(snapshot: &SearchSnapshot) -> Self {
        let num_docs = snapshot.entries.len();
        let dense_limit = (num_docs / 4).max(2048);
        let guard = snapshot.contents.read().unwrap();

        let chunk_size = (num_docs / rayon::current_num_threads().max(1)).clamp(64, 2048);
        let partials: Vec<(FxMap<u32, Vec<u32>>, Vec<u32>)> = (0..num_docs)
            .step_by(chunk_size)
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|start| {
                let end = (start + chunk_size).min(num_docs);
                let mut local_map: FxMap<u32, Vec<u32>> = FxMap::with_capacity_and_hasher(4096, Default::default());
                let mut always = Vec::new();
                let mut bits = vec![0u64; 1 << 18].into_boxed_slice();
                let mut touched: Vec<u32> = Vec::with_capacity(2048);
                for doc_id in start..end {
                    let Some(ref cached) = guard[doc_id] else {
                        always.push(doc_id as u32);
                        continue;
                    };
                    if cached.is_binary {
                        always.push(doc_id as u32);
                        continue;
                    }
                    let bytes = &cached.bytes;
                    if bytes.len() < 3 {
                        continue;
                    }
                    touched.clear();
                    let mut prev0 = bytes[0].to_ascii_lowercase() as u32;
                    let mut prev1 = bytes[1].to_ascii_lowercase() as u32;
                    for &b in &bytes[2..] {
                        let cur = b.to_ascii_lowercase() as u32;
                        let tri = (prev0 << 16) | (prev1 << 8) | cur;
                        let word = &mut bits[(tri >> 6) as usize];
                        let mask = 1u64 << (tri & 63);
                        if (*word & mask) == 0 {
                            *word |= mask;
                            touched.push(tri);
                        }
                        prev0 = prev1;
                        prev1 = cur;
                    }
                    let id = doc_id as u32;
                    for &tri in &touched {
                        bits[(tri >> 6) as usize] = 0;
                        let list = local_map.entry(tri).or_default();
                        if list.len() <= dense_limit {
                            list.push(id);
                        }
                    }
                }
                (local_map, always)
            })
            .collect();
        drop(guard);

        let mut table: FxMap<u32, Postings> = FxMap::with_capacity_and_hasher(32_768, Default::default());
        let mut always_check = Vec::new();
        for (local_map, local_always) in partials {
            always_check.extend(local_always);
            for (tri, ids) in local_map {
                match table.get_mut(&tri) {
                    Some(Postings::Dense) => {}
                    Some(Postings::List(existing)) => {
                        if existing.len() + ids.len() > dense_limit {
                            table.insert(tri, Postings::Dense);
                        } else {
                            existing.extend(ids);
                        }
                    }
                    None => {
                        if ids.len() > dense_limit {
                            table.insert(tri, Postings::Dense);
                        } else {
                            table.insert(tri, Postings::List(ids));
                        }
                    }
                }
            }
        }
        // Ensure sorted postings for O(n+m) intersection
        for posting in table.values_mut() {
            if let Postings::List(ids) = posting {
                ids.sort_unstable();
            }
        }
        always_check.sort_unstable();
        let dirty_words = num_docs.div_ceil(64);
        Self {
            table,
            always_check,
            dirty_bits: (0..dirty_words).map(|_| AtomicU64::new(0)).collect(),
            num_docs,
        }
    }

    pub fn mark_dirty(&self, doc_id: usize) {
        if doc_id < self.num_docs {
            self.dirty_bits[doc_id >> 6].fetch_or(1u64 << (doc_id & 63), AtomicOrd::Release);
        }
    }

    /// Intersect all required trigrams for a byte literal (ASCII-folded), returning None if all
    /// trigrams are Dense (no narrowing), or Some(sorted doc_ids) (which may be empty = 0 matches!).
    pub fn query_literal(&self, lit: &[u8]) -> Option<Vec<u32>> {
        if lit.len() < 3 {
            return None;
        }
        let mut lists: Vec<&[u32]> = Vec::new();
        let mut seen = Vec::new();
        for w in lit.windows(3) {
            let tri = ((w[0].to_ascii_lowercase() as u32) << 16)
                | ((w[1].to_ascii_lowercase() as u32) << 8)
                | (w[2].to_ascii_lowercase() as u32);
            if seen.contains(&tri) {
                continue;
            }
            seen.push(tri);
            match self.table.get(&tri) {
                None => return Some(Vec::new()), // Impossible for any clean indexed doc to match!
                Some(Postings::Dense) => {}
                Some(Postings::List(ids)) => lists.push(ids.as_slice()),
            }
        }
        if lists.is_empty() {
            return None;
        }
        // Intersect shortest posting lists first!
        lists.sort_unstable_by_key(|l| l.len());
        let mut cur = lists[0].to_vec();
        for next in &lists[1..] {
            if cur.is_empty() {
                break;
            }
            cur = intersect_sorted(&cur, next);
        }
        Some(cur)
    }

    /// Merge `always_check` and any `dirty_bits` into a candidate doc list so zero false negatives occur.
    pub fn finalize_candidates(&self, mut candidates: Vec<u32>) -> Vec<u32> {
        let mut has_extra = !self.always_check.is_empty();
        if has_extra {
            candidates.extend_from_slice(&self.always_check);
        }
        for (word_idx, word) in self.dirty_bits.iter().enumerate() {
            let mut bits = word.load(AtomicOrd::Acquire);
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                candidates.push((word_idx * 64 + tz) as u32);
                bits &= bits - 1;
                has_extra = true;
            }
        }
        if has_extra {
            candidates.sort_unstable();
            candidates.dedup();
        }
        candidates
    }
}

pub(crate) fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    // Gallop / binary search when sizes are skewed (huge speedup for rare ∩ medium!)
    if b.len() > a.len().saturating_mul(8) {
        let mut lo = 0usize;
        for &x in a {
            match b[lo..].binary_search(&x) {
                Ok(pos) => {
                    out.push(x);
                    lo += pos + 1;
                }
                Err(pos) => {
                    lo += pos;
                }
            }
            if lo >= b.len() {
                break;
            }
        }
        return out;
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

pub(crate) fn union_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

pub struct SearchSnapshot {
    pub root: PathBuf,
    pub root_slash: Box<str>,
    pub prefix: Box<str>,
    pub watch_version: u64,
    pub entries: Vec<SnapEntry>,
    pub ext_buckets: HashMap<Box<str>, Vec<u32>>,
    pub shallow_indices: Vec<u32>,
    pub key_to_id: HashMap<Box<str>, u32>,
    /// Per-entry cached content aligned with `entries` (1 read lock for all 32k files!).
    pub contents: RwLock<Vec<Option<Arc<CachedBytes>>>>,
    /// Cached `ignore::types` matching index lists per `file_type` string.
    pub type_cache: RwLock<HashMap<Box<str>, Arc<Vec<u32>>>>,
    /// Optional lazily/background-built in-memory trigram index.
    pub trigram: RwLock<Option<Arc<TrigramIndex>>>,
    trigram_started: AtomicBool,
    cached_bytes: AtomicUsize,
    /// Number of small (<= SHARE_MAX) entries currently absent from `contents` (enables O(1) skip).
    pub missing_small: AtomicUsize,
}

impl SearchSnapshot {
    pub fn from_walk_entries(
        root: &Path,
        prefix: &str,
        watch_version: u64,
        mut entries: Vec<SnapEntry>,
    ) -> Arc<Self> {
        entries.sort_unstable_by(|a, b| cmp_rel_paths(&a.rel_path, &b.rel_path));
        let n = entries.len();
        let mut ext_buckets: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        let mut shallow_indices = Vec::new();
        let mut key_to_id = HashMap::with_capacity(n);
        let mut contents = Vec::with_capacity(n);
        let mut cached_bytes = 0usize;
        let mut missing_small = 0usize;

        for (i, entry) in entries.iter().enumerate() {
            let id = i as u32;
            if entry.depth == 1 {
                shallow_indices.push(id);
            }
            if !entry.ext.is_empty() {
                ext_buckets.entry(entry.ext.clone()).or_default().push(id);
            }
            key_to_id.insert(entry.cache_key.clone(), id);
            let hit = if entry.len <= SHARE_MAX
                && let Some(ver) = entry.version
            {
                CACHE.get(&entry.cache_key, entry.len, ver, 0)
            } else {
                None
            };
            if let Some(ref c) = hit {
                cached_bytes += c.bytes.len();
            } else if entry.len <= SHARE_MAX {
                missing_small += 1;
            }
            contents.push(hit);
        }

        let mut root_slash = crate::slash(root);
        if !root_slash.ends_with('/') {
            root_slash.push('/');
        }
        Arc::new(Self {
            root: root.to_path_buf(),
            root_slash: root_slash.into_boxed_str(),
            prefix: prefix.to_owned().into_boxed_str(),
            watch_version,
            entries,
            ext_buckets,
            shallow_indices,
            key_to_id,
            contents: RwLock::new(contents),
            type_cache: RwLock::new(HashMap::new()),
            trigram: RwLock::new(None),
            trigram_started: AtomicBool::new(false),
            cached_bytes: AtomicUsize::new(cached_bytes),
            missing_small: AtomicUsize::new(missing_small),
        })
    }

    /// Format full `'/'`-separated path for a snapshot entry with minimal allocation.
    pub fn format_path(&self, id: usize) -> String {
        let rel = &self.entries[id].rel_path;
        let mut out = String::with_capacity(self.root_slash.len() + rel.len());
        out.push_str(&self.root_slash);
        out.push_str(rel);
        out
    }

    /// Binary search the contiguous slice of entries inside directory prefix `dir_prefix`
    /// (e.g. `"src/part_000/"`, with `'/'` separator and trailing `'/'`).
    pub fn prefix_range(&self, dir_prefix: &str) -> std::ops::Range<usize> {
        let dir = dir_prefix.trim_end_matches('/');
        if dir.is_empty() {
            return 0..self.entries.len();
        }
        let target_parts: Vec<&str> = dir.split('/').collect();
        let lo = self.entries.partition_point(|e| {
            let mut ep = e.rel_path.split('/');
            for &tp in &target_parts {
                match ep.next() {
                    Some(c) => match c.cmp(tp) {
                        Ordering::Less => return true,
                        Ordering::Greater => return false,
                        Ordering::Equal => {}
                    },
                    None => return true,
                }
            }
            // Equal to prefix components: files strictly inside `dir/` have at least 1 more component.
            false
        });
        let hi = lo
            + self.entries[lo..].partition_point(|e| {
                let mut ep = e.rel_path.split('/');
                for &tp in &target_parts {
                    if ep.next() != Some(tp) {
                        return false;
                    }
                }
                ep.next().is_some()
            });
        lo..hi
    }

    /// Populate missing small settled files into `self.contents` (respecting `CACHE.cap`) and
    /// trigger background trigram index construction once populated.
    pub fn populate_missing(&self, loaded: Vec<(usize, Arc<CachedBytes>)>, generation: u64) {
        if !loaded.is_empty() {
            let mut guard = self.contents.write().unwrap();
            let mut filled = 0usize;
            for (id, bytes) in loaded {
                if guard[id].is_none() {
                    let entry = &self.entries[id];
                    let sz = bytes.bytes.len();
                    if self.cached_bytes.load(AtomicOrd::Relaxed) + sz <= CACHE.cap {
                        self.cached_bytes.fetch_add(sz, AtomicOrd::Relaxed);
                        guard[id] = Some(bytes.clone());
                        filled += 1;
                    }
                    if let Some(ver) = entry.version {
                        CACHE.insert(
                            entry.cache_key.to_string(),
                            entry.len,
                            ver,
                            bytes,
                            generation,
                        );
                    }
                }
            }
            if filled > 0 {
                self.missing_small.fetch_sub(filled, AtomicOrd::Release);
            }
        }
    }

    pub fn maybe_build_trigram(self: &Arc<Self>, sync: bool) {
        if self.entries.len() < TRIGRAM_MIN_DOCS || CACHE.cap == 0 {
            return;
        }
        if self.trigram_started.swap(true, AtomicOrd::AcqRel) {
            return;
        }
        if sync {
            let idx = Arc::new(TrigramIndex::build(self));
            *self.trigram.write().unwrap() = Some(idx);
            return;
        }
        let snap = self.clone();
        thread::Builder::new()
            .name("ft-trigram".into())
            .spawn(move || {
                let idx = Arc::new(TrigramIndex::build(&snap));
                *snap.trigram.write().unwrap() = Some(idx);
            })
            .ok();
    }

    fn invalidate_file(&self, folded_key: &str) {
        if let Some(&id) = self.key_to_id.get(folded_key) {
            let idx = id as usize;
            {
                let mut guard = self.contents.write().unwrap();
                if let Some(old) = guard[idx].take() {
                    self.cached_bytes
                        .fetch_sub(old.bytes.len(), AtomicOrd::Relaxed);
                    if self.entries[idx].len <= SHARE_MAX {
                        self.missing_small.fetch_add(1, AtomicOrd::Release);
                    }
                }
            }
            if let Some(ref tri) = *self.trigram.read().unwrap() {
                tri.mark_dirty(idx);
            }
        }
    }
}

struct SnapshotStore {
    search: RwLock<Vec<Arc<SearchSnapshot>>>,
    tree: RwLock<Vec<(Box<str>, u64, Arc<crate::files::TreeNode>)>>,
    /// Fast raw-path -> canonical folded prefix cache to avoid `fs::canonicalize()` (0.4ms)
    /// on every hot search/glob/tree call while the directory watcher is alive.
    root_aliases: RwLock<HashMap<PathBuf, Box<str>>>,
}

static SNAPSHOTS: LazyLock<SnapshotStore> = LazyLock::new(|| SnapshotStore {
    search: RwLock::new(Vec::new()),
    tree: RwLock::new(Vec::new()),
    root_aliases: RwLock::new(HashMap::new()),
});

impl SnapshotStore {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn invalidate_prefix(&self, prefix: &str) {
        self.search
            .write()
            .unwrap()
            .retain(|s| !s.prefix.starts_with(prefix) && !prefix.starts_with(s.prefix.as_ref()));
        self.tree
            .write()
            .unwrap()
            .retain(|(p, _, _)| !p.starts_with(prefix) && !prefix.starts_with(p.as_ref()));
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn invalidate_alias_prefix(&self, prefix: &str) {
        self.root_aliases
            .write()
            .unwrap()
            .retain(|_, p| !p.starts_with(prefix) && !prefix.starts_with(p.as_ref()));
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn invalidate_file(&self, folded_key: &str) {
        let snaps = self.search.read().unwrap();
        for s in snaps.iter() {
            if folded_key.starts_with(s.prefix.as_ref()) {
                s.invalidate_file(folded_key);
            }
        }
    }
}

#[cfg(windows)]
fn resolve_watched_prefix(root: &Path) -> Option<(String, u64)> {
    // Fast path (~1 us, zero syscalls except WaitForSingleObject(0)): reuse cached canonical prefix
    // if an active watcher already covers it!
    if let Some(prefix) = SNAPSHOTS.root_aliases.read().unwrap().get(root).cloned()
        && let Some(version) = watch::sync_version_if_watched(prefix.as_ref())
    {
        return Some((prefix.into_string(), version));
    }
    let (real, prefix) = canonical_prefix(root)?;
    let version = watch::ensure_and_sync(&real, &prefix)?;
    {
        let mut aliases = SNAPSHOTS.root_aliases.write().unwrap();
        if aliases.len() >= 64 {
            aliases.clear();
        }
        aliases.insert(root.to_path_buf(), prefix.clone().into_boxed_str());
    }
    Some((prefix, version))
}

/// Look up an existing valid `SearchSnapshot` for `root`, syncing the OS watcher first.
pub fn lookup_search_snapshot(
    root: &Path,
) -> Option<(String, u64, Option<Arc<SearchSnapshot>>)> {
    #[cfg(not(windows))]
    {
        let _ = root;
        return None;
    }
    #[cfg(windows)]
    {
        if CACHE.cap == 0 {
            return None;
        }
        let (prefix, version) = resolve_watched_prefix(root)?;
        let snaps = SNAPSHOTS.search.read().unwrap();
        let hit = snaps
            .iter()
            .find(|s| s.prefix.as_ref() == prefix.as_str() && s.watch_version == version)
            .cloned();
        Some((prefix, version, hit))
    }
}

pub fn store_search_snapshot(snapshot: Arc<SearchSnapshot>) {
    let mut snaps = SNAPSHOTS.search.write().unwrap();
    snaps.retain(|s| s.prefix != snapshot.prefix);
    if snaps.len() >= MAX_SNAPSHOTS {
        snaps.remove(0);
    }
    snaps.push(snapshot);
}

pub fn lookup_tree_snapshot(
    root: &Path,
) -> Option<(String, u64, Option<Arc<crate::files::TreeNode>>)> {
    #[cfg(not(windows))]
    {
        let _ = root;
        return None;
    }
    #[cfg(windows)]
    {
        if CACHE.cap == 0 {
            return None;
        }
        let (prefix, version) = resolve_watched_prefix(root)?;
        let trees = SNAPSHOTS.tree.read().unwrap();
        let hit = trees
            .iter()
            .find(|(p, v, _)| p.as_ref() == prefix.as_str() && *v == version)
            .map(|(_, _, node)| node.clone());
        Some((prefix, version, hit))
    }
}

pub fn store_tree_snapshot(prefix: String, version: u64, node: Arc<crate::files::TreeNode>) {
    let mut trees = SNAPSHOTS.tree.write().unwrap();
    trees.retain(|(p, _, _)| p.as_ref() != prefix.as_str());
    if trees.len() >= MAX_SNAPSHOTS {
        trees.remove(0);
    }
    trees.push((prefix.into_boxed_str(), version, node));
}

/// Fast read of a single cached file (used by `outline`). Only hits if the file lives under
/// an active, synced watcher and is cached in `CACHE`.
pub fn read_cached_file(path: &Path) -> Option<Arc<CachedBytes>> {
    #[cfg(not(windows))]
    {
        let _ = path;
        return None;
    }
    #[cfg(windows)]
    {
        if CACHE.cap == 0 {
            return None;
        }
        let parent = path.parent()?;
        let (_, parent_prefix) = canonical_prefix(parent)?;
        if !watch::sync_if_watched(&parent_prefix) {
            return None;
        }
        let name = path.file_name()?.to_string_lossy();
        let key = format!("{parent_prefix}{}", fold(&name));
        CACHE.get_any(&key)
    }
}

pub fn next_generation() -> u64 {
    CACHE.generation.fetch_add(1, AtomicOrd::Relaxed) + 1
}

/// Read a single small file from disk (bounded by `SHARE_MAX`), returning `(CachedBytes, settled)`.
pub fn read_small_file(
    path: &Path,
    expected_len: u64,
    version: Option<Version>,
) -> Option<(Arc<CachedBytes>, bool)> {
    if expected_len > SHARE_MAX {
        return None;
    }
    let mut bytes = Vec::with_capacity((expected_len as usize).saturating_add(1));
    fs::File::open(path)
        .and_then(|file| file.take(SHARE_MAX + 1).read_to_end(&mut bytes))
        .ok()?;
    if bytes.len() as u64 > SHARE_MAX {
        return None;
    }
    let settled = expected_len > 0
        && bytes.len() as u64 == expected_len
        && version.is_some_and(|v| v.modified.elapsed().is_ok_and(|age| age >= SETTLE));
    Some((Arc::new(CachedBytes::new(bytes)), settled))
}

/// One search's view of the cache, tied to the root the walker starts from.
pub struct Scope<'a> {
    root: &'a Path,
    prefix: Option<String>,
    generation: u64,
}

impl<'a> Scope<'a> {
    pub fn new(root: &'a Path) -> Self {
        let generation = next_generation();
        let prefix = (CACHE.cap > 0)
            .then(|| canonical_prefix(root))
            .flatten()
            .and_then(|(real, prefix)| {
                #[cfg(windows)]
                let ok = watch::ensure_and_sync(&real, &prefix).is_some();
                #[cfg(not(windows))]
                let ok = watch::ensure(&real, &prefix);
                ok.then_some(prefix)
            });
        Self {
            root,
            prefix,
            generation,
        }
    }

    /// The bytes of a small file for an in-memory search, or None to search the path from disk.
    /// `share` asks for the bytes even without the cache, when several queries read one file.
    pub fn load(&self, entry: &ignore::DirEntry, share: bool) -> Option<Arc<CachedBytes>> {
        if self.prefix.is_none() && !share {
            return None;
        }
        // Free on Windows: the walker keeps the metadata FindNextFileW returned.
        let metadata = if cfg!(windows) || self.prefix.is_some() {
            Some(entry.metadata().ok()?)
        } else {
            None
        };
        if metadata.as_ref().is_some_and(|m| m.len() > SHARE_MAX) {
            return None;
        }
        let path = entry.path();
        let stamp = self
            .prefix
            .as_ref()
            .zip(metadata.as_ref())
            .and_then(|(prefix, metadata)| {
                let relative = path.strip_prefix(self.root).ok()?;
                let key = format!("{prefix}{}", fold(&relative.to_string_lossy()));
                Some((key, metadata.len(), Version::new(metadata)?))
            });
        if let Some((key, len, version)) = &stamp
            && let Some(hit) = CACHE.get(key, *len, *version, self.generation)
        {
            return Some(hit);
        }
        let expected = metadata.as_ref().map_or(8 * 1024, |m| m.len() as usize);
        let mut bytes = Vec::with_capacity(expected + 1);
        fs::File::open(path)
            .and_then(|file| file.take(SHARE_MAX + 1).read_to_end(&mut bytes))
            .ok()?;
        if bytes.len() as u64 > SHARE_MAX {
            return None;
        }
        let bytes = Arc::new(CachedBytes::new(bytes));
        if let Some((key, len, version)) = stamp
            && len > 0
            && bytes.bytes.len() as u64 == len
            && version.modified.elapsed().is_ok_and(|age| age >= SETTLE)
        {
            CACHE.insert(key, len, version, bytes.clone(), self.generation);
        }
        Some(bytes)
    }
}

#[cfg(not(windows))]
mod watch {
    pub fn ensure(_: &std::path::Path, _: &str) -> bool {
        true
    }
}

#[cfg(windows)]
mod watch {
    use super::{CACHE, SNAPSHOTS};
    use std::{
        mem::offset_of,
        os::windows::ffi::OsStrExt,
        path::Path,
        ptr::{null, null_mut},
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
        Storage::FileSystem::{
            CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
            FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
            FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME,
            FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
            FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING, ReadDirectoryChangesW,
        },
        System::{
            IO::{GetOverlappedResult, OVERLAPPED},
            Threading::{CreateEventW, ResetEvent, WaitForSingleObject},
        },
    };

    const MAX_ROOTS: usize = 16;
    const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_CREATION;

    struct RootEntry {
        prefix: String,
        state: Arc<WatchState>,
    }

    struct WatchState {
        /// Structural version: bumped on add/remove/rename, ignore file edits, or buffer overflow.
        version: AtomicU64,
        /// Manual-reset Win32 event attached to `OVERLAPPED.hEvent` for zero-cost sync checks.
        event: isize,
        processing: AtomicBool,
        sync_lock: Mutex<u64>,
        sync_cv: Condvar,
        alive: AtomicBool,
    }

    impl WatchState {
        fn sync(&self) {
            // Fast path (~0.5 us): if neither event is signaled nor watcher is mid-processing,
            // kernel has zero pending notifications for this directory tree.
            let pending = || unsafe {
                WaitForSingleObject(self.event as HANDLE, 0) == WAIT_OBJECT_0
            };
            if !self.processing.load(Ordering::Acquire) && !pending() {
                return;
            }
            let deadline = Instant::now() + Duration::from_millis(50);
            let mut guard = self.sync_lock.lock().unwrap();
            while self.alive.load(Ordering::Acquire)
                && (self.processing.load(Ordering::Acquire) || pending())
            {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                guard = self.sync_cv.wait_timeout(guard, left).unwrap().0;
            }
        }
    }

    static ROOTS: Mutex<Vec<RootEntry>> = Mutex::new(Vec::new());

    struct Watch {
        handle: HANDLE,
        overlapped: Box<OVERLAPPED>,
        buffer: Box<[u32]>,
        prefix: String,
        state: Arc<WatchState>,
    }

    unsafe impl Send for Watch {}

    impl Watch {
        fn arm(&mut self) -> bool {
            let event = self.state.event as HANDLE;
            unsafe { ResetEvent(event) };
            *self.overlapped = unsafe { std::mem::zeroed() };
            self.overlapped.hEvent = event;
            unsafe {
                ReadDirectoryChangesW(
                    self.handle,
                    self.buffer.as_mut_ptr().cast(),
                    (self.buffer.len() * 4) as u32,
                    1,
                    FILTER,
                    null_mut(),
                    &mut *self.overlapped,
                    None,
                ) != 0
            }
        }

        fn forget(&self, bytes: usize) {
            let base = self.buffer.as_ptr().cast::<u8>();
            let name_at = offset_of!(FILE_NOTIFY_INFORMATION, FileName);
            let mut offset = 0;
            let mut structural = false;
            while offset + name_at <= bytes {
                let info = unsafe { base.add(offset).cast::<FILE_NOTIFY_INFORMATION>().read() };
                let units = (info.FileNameLength as usize / 2).min((bytes - offset - name_at) / 2);
                let name = unsafe {
                    std::slice::from_raw_parts(base.add(offset + name_at).cast::<u16>(), units)
                };
                let rel = String::from_utf16_lossy(name).to_lowercase();
                let full = format!("{}{rel}", self.prefix);
                CACHE.remove(&full);
                SNAPSHOTS.invalidate_file(&full);

                let is_ignore = rel.ends_with(".gitignore")
                    || rel.ends_with(".rgignore")
                    || rel.ends_with(".ignore")
                    || rel.ends_with(r".git\info\exclude");

                if is_ignore
                    || matches!(
                        info.Action,
                        FILE_ACTION_ADDED
                            | FILE_ACTION_REMOVED
                            | FILE_ACTION_RENAMED_OLD_NAME
                            | FILE_ACTION_RENAMED_NEW_NAME
                    )
                {
                    structural = true;
                }
                if matches!(
                    info.Action,
                    FILE_ACTION_REMOVED
                        | FILE_ACTION_RENAMED_OLD_NAME
                        | FILE_ACTION_RENAMED_NEW_NAME
                ) {
                    let mut dir_prefix = full;
                    if !dir_prefix.ends_with('\\') {
                        dir_prefix.push('\\');
                    }
                    CACHE.remove_prefix(&dir_prefix);
                }
                if info.NextEntryOffset == 0 {
                    break;
                }
                offset += info.NextEntryOffset as usize;
            }
            if structural {
                self.state.version.fetch_add(1, Ordering::Release);
                SNAPSHOTS.invalidate_prefix(&self.prefix);
            }
        }

        fn listen(mut self) {
            loop {
                let mut bytes = 0;
                if unsafe { GetOverlappedResult(self.handle, &*self.overlapped, &mut bytes, 1) }
                    == 0
                {
                    break;
                }
                self.state.processing.store(true, Ordering::Release);
                if bytes == 0 {
                    // Buffer overflow: drop whole tree content & snapshots.
                    CACHE.remove_prefix(&self.prefix);
                    self.state.version.fetch_add(1, Ordering::Release);
                    SNAPSHOTS.invalidate_prefix(&self.prefix);
                } else {
                    self.forget(bytes as usize);
                }
                let armed = self.arm();
                {
                    let mut seq = self.state.sync_lock.lock().unwrap();
                    self.state.processing.store(false, Ordering::Release);
                    *seq += 1;
                    self.state.sync_cv.notify_all();
                }
                if !armed {
                    break;
                }
            }
            self.state.alive.store(false, Ordering::Release);
            {
                let mut seq = self.state.sync_lock.lock().unwrap();
                self.state.processing.store(false, Ordering::Release);
                *seq += 1;
                self.state.sync_cv.notify_all();
            }
            ROOTS.lock().unwrap().retain(|r| r.prefix != self.prefix);
            CACHE.remove_prefix(&self.prefix);
            self.state.version.fetch_add(1, Ordering::Release);
            SNAPSHOTS.invalidate_prefix(&self.prefix);
            SNAPSHOTS.invalidate_alias_prefix(&self.prefix);
            unsafe {
                CloseHandle(self.handle);
                CloseHandle(self.state.event as HANDLE);
            }
        }
    }

    pub fn sync_version_if_watched(prefix: &str) -> Option<u64> {
        let state = {
            let roots = ROOTS.lock().unwrap();
            roots
                .iter()
                .find(|r| prefix.starts_with(r.prefix.as_str()))
                .map(|r| r.state.clone())
        }?;
        state.sync();
        if !state.alive.load(Ordering::Acquire) {
            return None;
        }
        Some(state.version.load(Ordering::Acquire))
    }

    pub fn sync_if_watched(prefix: &str) -> bool {
        let state = {
            let roots = ROOTS.lock().unwrap();
            roots
                .iter()
                .find(|r| prefix.starts_with(r.prefix.as_str()))
                .map(|r| r.state.clone())
        };
        if let Some(state) = state {
            state.sync();
            true
        } else {
            false
        }
    }

    /// Ensure a watcher covers `prefix`, synchronize any completed OS notifications,
    /// and return its current structural version.
    pub fn ensure_and_sync(directory: &Path, prefix: &str) -> Option<u64> {
        let existing = {
            let roots = ROOTS.lock().unwrap();
            roots
                .iter()
                .find(|r| prefix.starts_with(r.prefix.as_str()))
                .map(|r| r.state.clone())
        };
        if let Some(state) = existing {
            state.sync();
            return Some(state.version.load(Ordering::Acquire));
        }

        let mut roots = ROOTS.lock().unwrap();
        if let Some(r) = roots.iter().find(|r| prefix.starts_with(r.prefix.as_str())) {
            let state = r.state.clone();
            drop(roots);
            state.sync();
            return Some(state.version.load(Ordering::Acquire));
        }
        if roots.len() >= MAX_ROOTS {
            return None;
        }
        let wide: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            unsafe { CloseHandle(handle) };
            return None;
        }
        let state = Arc::new(WatchState {
            version: AtomicU64::new(1),
            event: event as isize,
            processing: AtomicBool::new(false),
            sync_lock: Mutex::new(0),
            sync_cv: Condvar::new(),
            alive: AtomicBool::new(true),
        });
        let mut watch = Watch {
            handle,
            overlapped: Box::new(unsafe { std::mem::zeroed() }),
            buffer: vec![0u32; 64 * 1024].into_boxed_slice(),
            prefix: prefix.to_owned(),
            state: state.clone(),
        };
        let (armed, is_armed) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("ft-watch".into())
            .spawn(move || {
                let ok = watch.arm();
                let _ = armed.send(ok);
                if ok {
                    watch.listen();
                } else {
                    watch.state.alive.store(false, Ordering::Release);
                    unsafe {
                        CloseHandle(watch.handle);
                        CloseHandle(watch.state.event as HANDLE);
                    }
                }
            })
            .ok()?;
        if !is_armed.recv().unwrap_or(false) {
            return None;
        }
        let version = state.version.load(Ordering::Acquire);
        roots.push(RootEntry {
            prefix: prefix.to_owned(),
            state,
        });
        Some(version)
    }
}
