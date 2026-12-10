//! Content cache for grep, sized by `TERM_SEARCH_CACHE_MB` (128 MB by default; 0 disables it).
//!
//! Opening a file is the expensive part of a search on Windows: every open passes through the
//! antivirus and other file-system filters. The directory walk already holds each file's size and
//! modification time (FindNextFileW returns them with the name), so small files are kept in memory
//! and reused only while both values still match what the walk sees now. A repeat search then
//! opens just the files that changed.
//!
//! Two more rules guard against old bytes:
//! - a file is stored only when the bytes read match the size in its directory entry and it was
//!   last written at least `SETTLE` ago, so files that are still being written are never kept;
//! - on Windows each cached tree has a directory watcher that drops an entry as soon as a change
//!   to it is reported; on Unix the change timestamp is part of each file's cache version.
//!
//! Why it is off by default: when another program keeps a file open while writing to it (a dev
//! server's log, say), Windows updates the directory entry and sends the change notification only
//! lazily, 0.4 to 2 seconds later in tests. Until then a cached search returns the old text.
//! Checking for certain means opening the file, which costs about as much as reading it, so the
//! gap cannot be closed from user mode. Saves through an editor or Claude's Edit (open, write,
//! close) show up on the very next search.

use std::{
    collections::HashMap,
    fs,
    hash::BuildHasher,
    hash::RandomState,
    io::Read,
    path::Path,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};

/// Files above this size are searched straight from disk, as before.
pub const SHARE_MAX: u64 = 256 * 1024;
const SHARDS: usize = 64;
const SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Version {
    fn new(metadata: &fs::Metadata) -> Option<Self> {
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
    bytes: Arc<Vec<u8>>,
    used: u64,
}

struct Cache {
    shards: Vec<Mutex<HashMap<String, Entry>>>,
    hasher: RandomState,
    total: AtomicUsize,
    cap: usize,
    generation: AtomicU64,
    full: AtomicU64,
    evicting: Mutex<()>,
}

static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache {
    shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
    hasher: RandomState::new(),
    total: AtomicUsize::new(0),
    cap: crate::env_number("TERM_SEARCH_CACHE_MB", 128, 16_384) << 20,
    generation: AtomicU64::new(0),
    full: AtomicU64::new(u64::MAX),
    evicting: Mutex::new(()),
});

fn cost(key_len: usize, bytes: usize) -> usize {
    key_len + bytes + 96
}

impl Cache {
    fn shard(&self, key: &str) -> &Mutex<HashMap<String, Entry>> {
        &self.shards[self.hasher.hash_one(key) as usize % SHARDS]
    }

    fn get(&self, key: &str, len: u64, version: Version, generation: u64) -> Option<Arc<Vec<u8>>> {
        let mut shard = self.shard(key).lock().unwrap();
        let entry = shard.get_mut(key)?;
        if entry.len == len && entry.version == version {
            entry.used = generation;
            return Some(entry.bytes.clone());
        }
        let stale = shard.remove(key)?;
        self.total
            .fetch_sub(cost(key.len(), stale.bytes.len()), Relaxed);
        None
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn remove(&self, key: &str) {
        if let Some(old) = self.shard(key).lock().unwrap().remove(key) {
            self.total
                .fetch_sub(cost(key.len(), old.bytes.len()), Relaxed);
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn remove_prefix(&self, prefix: &str) {
        for shard in &self.shards {
            shard.lock().unwrap().retain(|key, entry| {
                let keep = !key.starts_with(prefix);
                if !keep {
                    self.total
                        .fetch_sub(cost(key.len(), entry.bytes.len()), Relaxed);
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
        bytes: Arc<Vec<u8>>,
        generation: u64,
    ) {
        let size = cost(key.len(), bytes.len());
        if self.total.load(Relaxed) + size > self.cap && !self.evict(size, generation) {
            return;
        }
        self.total.fetch_add(size, Relaxed);
        let entry = Entry {
            len,
            version,
            bytes,
            used: generation,
        };
        let key_len = key.len();
        if let Some(old) = self.shard(&key).lock().unwrap().insert(key, entry) {
            self.total
                .fetch_sub(cost(key_len, old.bytes.len()), Relaxed);
        }
    }

    /// Drop entries that the current search has not used, least recently used first. A search
    /// over more data than the cap then keeps a stable part cached instead of churning all of it.
    fn evict(&self, needed: usize, generation: u64) -> bool {
        if self.full.load(Relaxed) == generation {
            return false;
        }
        let _one_at_a_time = self.evicting.lock().unwrap();
        if self.total.load(Relaxed) + needed <= self.cap {
            return true;
        }
        let mut old = Vec::new();
        for (index, shard) in self.shards.iter().enumerate() {
            for (key, entry) in shard.lock().unwrap().iter() {
                if entry.used < generation {
                    old.push((entry.used, index, key.clone()));
                }
            }
        }
        old.sort_unstable();
        // Free an extra eighth so evictions stay rare.
        let target = self.cap - self.cap / 8;
        for (_, index, key) in old {
            if self.total.load(Relaxed) + needed <= target {
                break;
            }
            if let Some(entry) = self.shards[index].lock().unwrap().remove(&key) {
                self.total
                    .fetch_sub(cost(key.len(), entry.bytes.len()), Relaxed);
            }
        }
        let fits = self.total.load(Relaxed) + needed <= self.cap;
        if !fits {
            self.full.store(generation, Relaxed);
        }
        fits
    }
}

/// Case-folded key text: NTFS names are case-insensitive and both slash styles name the same file.
fn fold(text: &str) -> String {
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_owned()
    }
}

/// One search's view of the cache, tied to the root the walker starts from.
pub struct Scope<'a> {
    root: &'a Path,
    prefix: Option<String>,
    generation: u64,
}

impl<'a> Scope<'a> {
    pub fn new(root: &'a Path) -> Self {
        let generation = CACHE.generation.fetch_add(1, Relaxed) + 1;
        let prefix = (CACHE.cap > 0)
            .then(|| fs::canonicalize(root).ok())
            .flatten()
            .and_then(|real| {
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
                watch::ensure(&real, &prefix).then_some(prefix)
            });
        Self {
            root,
            prefix,
            generation,
        }
    }

    /// The bytes of a small file for an in-memory search, or None to search the path from disk.
    /// `share` asks for the bytes even without the cache, when several queries read one file.
    pub fn load(&self, entry: &ignore::DirEntry, share: bool) -> Option<Arc<Vec<u8>>> {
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
        // Sized from the directory entry, so a small file arrives in one read call instead of a
        // string of growing probe reads, each of which passes the file-system filters again.
        let expected = metadata.as_ref().map_or(8 * 1024, |m| m.len() as usize);
        let mut bytes = Vec::with_capacity(expected + 1);
        fs::File::open(path)
            .and_then(|file| file.take(SHARE_MAX + 1).read_to_end(&mut bytes))
            .ok()?;
        if bytes.len() as u64 > SHARE_MAX {
            return None;
        }
        let bytes = Arc::new(bytes);
        if let Some((key, len, version)) = stamp
            && len > 0
            && bytes.len() as u64 == len
            && version.modified.elapsed().is_ok_and(|age| age >= SETTLE)
        {
            CACHE.insert(key, len, version, bytes.clone(), self.generation);
        }
        Some(bytes)
    }
}

#[cfg(not(windows))]
mod watch {
    // stat supplies the change and modification timestamps on Unix.
    pub fn ensure(_: &std::path::Path, _: &str) -> bool {
        true
    }
}

#[cfg(windows)]
mod watch {
    use super::CACHE;
    use std::{
        mem::offset_of,
        os::windows::ffi::OsStrExt,
        path::Path,
        ptr::{null, null_mut},
        sync::{Mutex, mpsc},
        thread,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
            FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
            FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            ReadDirectoryChangesW,
        },
        System::IO::{GetOverlappedResult, OVERLAPPED},
    };

    const MAX_ROOTS: usize = 16;
    const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_CREATION;
    static ROOTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Watch {
        handle: HANDLE,
        overlapped: Box<OVERLAPPED>,
        buffer: Box<[u32]>,
        prefix: String,
    }

    // The handle and buffers belong to this watch alone; only its thread touches them.
    unsafe impl Send for Watch {}

    impl Watch {
        fn arm(&mut self) -> bool {
            *self.overlapped = unsafe { std::mem::zeroed() };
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
            while offset + name_at <= bytes {
                let info = unsafe { base.add(offset).cast::<FILE_NOTIFY_INFORMATION>().read() };
                let units = (info.FileNameLength as usize / 2).min((bytes - offset - name_at) / 2);
                let name = unsafe {
                    std::slice::from_raw_parts(base.add(offset + name_at).cast::<u16>(), units)
                };
                CACHE.remove(&format!(
                    "{}{}",
                    self.prefix,
                    String::from_utf16_lossy(name).to_lowercase()
                ));
                if info.NextEntryOffset == 0 {
                    break;
                }
                offset += info.NextEntryOffset as usize;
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
                if bytes == 0 {
                    // More changes than the buffer holds: drop the whole tree.
                    CACHE.remove_prefix(&self.prefix);
                } else {
                    self.forget(bytes as usize);
                }
                if !self.arm() {
                    break;
                }
            }
            // The directory went away or stopped reporting: stop caching under it.
            ROOTS.lock().unwrap().retain(|root| *root != self.prefix);
            CACHE.remove_prefix(&self.prefix);
            unsafe { CloseHandle(self.handle) };
        }
    }

    /// Make sure a watcher covers `prefix`; false when none can, and the tree is not cached.
    /// The watch is armed before this returns, so no change after it can be missed.
    pub fn ensure(directory: &Path, prefix: &str) -> bool {
        let mut roots = ROOTS.lock().unwrap();
        if roots.iter().any(|root| prefix.starts_with(root.as_str())) {
            return true;
        }
        if roots.len() >= MAX_ROOTS {
            return false;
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
            return false;
        }
        let mut watch = Watch {
            handle,
            overlapped: Box::new(unsafe { std::mem::zeroed() }),
            buffer: vec![0u32; 64 * 1024].into_boxed_slice(),
            prefix: prefix.to_owned(),
        };
        // Windows cancels pending I/O when the thread that issued it exits, and this caller is a
        // short-lived request thread. So the watcher thread issues every read itself, and this
        // thread only waits until the first one is armed.
        let (armed, is_armed) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let ok = watch.arm();
            let _ = armed.send(ok);
            if ok {
                watch.listen();
            } else {
                unsafe { CloseHandle(watch.handle) };
            }
        });
        if !is_armed.recv().unwrap_or(false) {
            return false;
        }
        roots.push(prefix.to_owned());
        true
    }
}
