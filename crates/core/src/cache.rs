//! Bounded LRU thumbnail cache (memory + disk) and cancellable worker pool.
//!
//! Keeps memory usage well under 150 MB RSS on 1,000+ RAW+JPEG cards by:
//! - capping both the in-memory and on-disk LRU caches,
//! - capping concurrent SD-card extraction workers to `min(num_cpus, 4)`, and
//! - supporting immediate cancellation on device switch, scroll-out, or close.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{OffloadError, Result};

/// Default disk cache limit: 256 MiB.
pub const DEFAULT_DISK_CACHE_LIMIT_BYTES: u64 = 256 * 1024 * 1024;
/// Default in-memory cache limit: 32 MiB.
pub const DEFAULT_MEMORY_CACHE_LIMIT_BYTES: u64 = 32 * 1024 * 1024;
/// Hard ceiling on background thumbnail extraction workers.
pub const MAX_EXTRACTION_WORKERS: usize = 4;

/// Stable thumbnail cache key derived from `(source_id, file_size, mtime)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey(String);

impl CacheKey {
    pub fn new(source_id: &str, file_size: u64, modified: Option<SystemTime>) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(source_id.as_bytes());
        hasher.update(&[0u8]);
        hasher.update(&file_size.to_le_bytes());
        let (secs, nanos) = modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_nanos()));
        hasher.update(&secs.to_le_bytes());
        hasher.update(&nanos.to_le_bytes());
        Self(hasher.finalize().to_hex().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Snapshot of cache usage for the Preferences dialog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub bytes_used: u64,
    pub item_count: usize,
}

/// Cooperative cancellation token shared across worker pool jobs.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Compute the default disk cache directory (`$XDG_CACHE_HOME/offload/thumbnails`).
pub fn default_cache_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("offload").join("thumbnails");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".cache")
            .join("offload")
            .join("thumbnails");
    }
    std::env::temp_dir().join("offload").join("thumbnails")
}

/// Return the bounded thumbnail worker count: `min(num_cpus, 4)`, always `>= 1`.
pub fn default_worker_count() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, MAX_EXTRACTION_WORKERS)
}

#[derive(Debug)]
struct MemLru {
    limit_bytes: u64,
    used_bytes: u64,
    entries: HashMap<String, Vec<u8>>,
    /// Oldest key at front, most-recently-used key at back.
    order: VecDeque<String>,
}

impl MemLru {
    fn new(limit_bytes: u64) -> Self {
        Self {
            limit_bytes,
            used_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_string());
    }

    fn get(&mut self, key: &str) -> Option<Vec<u8>> {
        let data = self.entries.get(key)?.clone();
        self.touch(key);
        Some(data)
    }

    fn insert(&mut self, key: String, bytes: Vec<u8>) {
        let size = bytes.len() as u64;
        if self.limit_bytes == 0 || size > self.limit_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.len() as u64);
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while self.used_bytes + size > self.limit_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.len() as u64);
            }
        }
        self.used_bytes += size;
        self.entries.insert(key.clone(), bytes);
        self.order.push_back(key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.used_bytes = 0;
    }

    fn set_limit(&mut self, limit_bytes: u64) {
        self.limit_bytes = limit_bytes;
        while self.used_bytes > self.limit_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.len() as u64);
            }
        }
    }
}

#[derive(Debug)]
struct DiskEntry {
    size: u64,
    last_access_seq: u64,
}

#[derive(Debug)]
struct DiskIndex {
    limit_bytes: u64,
    used_bytes: u64,
    seq: u64,
    entries: HashMap<String, DiskEntry>,
}

/// Thread-safe bounded LRU thumbnail cache backed by memory and disk.
pub struct ThumbnailCache {
    dir: PathBuf,
    mem: Mutex<MemLru>,
    disk: Mutex<DiskIndex>,
}

impl ThumbnailCache {
    pub fn new(
        dir: impl Into<PathBuf>,
        memory_limit_bytes: u64,
        disk_limit_bytes: u64,
    ) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| OffloadError::io(&dir, e))?;

        let mut entries = HashMap::new();
        let mut used_bytes = 0u64;
        let mut seq = 0u64;

        let mut existing: Vec<(String, u64, SystemTime)> = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| OffloadError::io(&dir, e))? {
            let entry = entry.map_err(|e| OffloadError::io(&dir, e))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jpg") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                existing.push((stem.to_string(), meta.len(), mtime));
            }
        }
        // Oldest mtime gets lowest sequence number so eviction drops oldest first.
        existing.sort_by_key(|e| e.2);
        for (name, size, _) in existing {
            seq += 1;
            used_bytes += size;
            entries.insert(
                name,
                DiskEntry {
                    size,
                    last_access_seq: seq,
                },
            );
        }

        let cache = Self {
            dir,
            mem: Mutex::new(MemLru::new(memory_limit_bytes)),
            disk: Mutex::new(DiskIndex {
                limit_bytes: disk_limit_bytes,
                used_bytes,
                seq,
                entries,
            }),
        };
        cache.evict_disk_if_needed();
        Ok(cache)
    }

    pub fn open_default() -> Result<Self> {
        Self::new(
            default_cache_dir(),
            DEFAULT_MEMORY_CACHE_LIMIT_BYTES,
            DEFAULT_DISK_CACHE_LIMIT_BYTES,
        )
    }

    pub fn cache_dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(format!("{}.jpg", key.as_str()))
    }

    /// Fast, non-I/O lookup from the in-memory LRU cache only.
    pub fn get_memory(&self, key: &CacheKey) -> Option<Vec<u8>> {
        self.mem.lock().unwrap().get(key.as_str())
    }

    /// Look up thumbnail bytes on disk (warming the in-memory cache on hit).
    pub fn get_disk(&self, key: &CacheKey) -> Option<Vec<u8>> {
        let path = self.path_for(key);
        let bytes = fs::read(&path).ok()?;
        self.touch_disk_entry(key.as_str());
        self.mem
            .lock()
            .unwrap()
            .insert(key.as_str().to_string(), bytes.clone());
        Some(bytes)
    }

    /// Look up thumbnail bytes in memory, falling back to disk and warming memory.
    pub fn get(&self, key: &CacheKey) -> Option<Vec<u8>> {
        if let Some(bytes) = self.get_memory(key) {
            self.touch_disk_entry(key.as_str());
            return Some(bytes);
        }
        self.get_disk(key)
    }

    fn touch_disk_entry(&self, key: &str) {
        let mut disk = self.disk.lock().unwrap();
        let next_seq = disk.seq + 1;
        if let Some(entry) = disk.entries.get_mut(key) {
            entry.last_access_seq = next_seq;
            disk.seq = next_seq;
        }
    }

    /// Insert thumbnail bytes into both memory and disk caches, evicting LRU entries.
    pub fn insert(&self, key: &CacheKey, bytes: Vec<u8>) -> Result<()> {
        let size = bytes.len() as u64;
        self.mem
            .lock()
            .unwrap()
            .insert(key.as_str().to_string(), bytes.clone());

        let limit = self.disk.lock().unwrap().limit_bytes;
        if limit == 0 || size > limit {
            return Ok(());
        }

        let final_path = self.path_for(key);
        let tmp_path = self.dir.join(format!("{}.tmp", key.as_str()));
        fs::write(&tmp_path, &bytes).map_err(|e| OffloadError::io(&tmp_path, e))?;
        fs::rename(&tmp_path, &final_path).map_err(|e| OffloadError::io(&final_path, e))?;

        {
            let mut disk = self.disk.lock().unwrap();
            if let Some(old) = disk.entries.remove(key.as_str()) {
                disk.used_bytes = disk.used_bytes.saturating_sub(old.size);
            }
            disk.seq += 1;
            let seq = disk.seq;
            disk.used_bytes += size;
            disk.entries.insert(
                key.as_str().to_string(),
                DiskEntry {
                    size,
                    last_access_seq: seq,
                },
            );
        }
        self.evict_disk_if_needed();
        Ok(())
    }

    /// Update the disk cache size limit and evict LRU entries if currently over budget.
    pub fn set_disk_limit(&self, limit_bytes: u64) {
        self.disk.lock().unwrap().limit_bytes = limit_bytes;
        self.evict_disk_if_needed();
    }

    /// Update the in-memory cache size limit.
    pub fn set_memory_limit(&self, limit_bytes: u64) {
        self.mem.lock().unwrap().set_limit(limit_bytes);
    }

    /// Current disk cache statistics (`bytes_used`, `item_count`).
    pub fn cache_stats(&self) -> CacheStats {
        let disk = self.disk.lock().unwrap();
        CacheStats {
            bytes_used: disk.used_bytes,
            item_count: disk.entries.len(),
        }
    }

    /// Remove all cached thumbnails from both memory and disk.
    pub fn clear_cache(&self) -> Result<()> {
        self.mem.lock().unwrap().clear();
        let keys: Vec<String> = {
            let mut disk = self.disk.lock().unwrap();
            disk.used_bytes = 0;
            disk.entries.drain().map(|(k, _)| k).collect()
        };
        for key in keys {
            let path = self.dir.join(format!("{key}.jpg"));
            if path.exists() {
                fs::remove_file(&path).map_err(|e| OffloadError::io(&path, e))?;
            }
        }
        Ok(())
    }

    fn evict_disk_if_needed(&self) {
        let to_remove: Vec<String> = {
            let mut disk = self.disk.lock().unwrap();
            let mut evicted = Vec::new();
            while disk.used_bytes > disk.limit_bytes {
                let oldest = disk
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_access_seq)
                    .map(|(k, _)| k.clone());
                let Some(key) = oldest else {
                    break;
                };
                if let Some(entry) = disk.entries.remove(&key) {
                    disk.used_bytes = disk.used_bytes.saturating_sub(entry.size);
                    evicted.push(key);
                }
            }
            evicted
        };
        for key in to_remove {
            let _ = fs::remove_file(self.dir.join(format!("{key}.jpg")));
        }
    }
}

type Job = Box<dyn FnOnce() + Send + 'static>;

struct PoolQueue {
    jobs: VecDeque<(CancelToken, Job)>,
    shutdown: bool,
}

/// Bounded, cancellable background worker pool for thumbnail extraction.
///
/// Strictly caps concurrency to `min(requested, MAX_EXTRACTION_WORKERS)` (4).
pub struct ExtractionPool {
    worker_count: usize,
    queue: Arc<(Mutex<PoolQueue>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
    active: Arc<AtomicUsize>,
}

impl ExtractionPool {
    pub fn new(requested_workers: usize) -> Self {
        let worker_count = requested_workers.clamp(1, MAX_EXTRACTION_WORKERS);
        let queue = Arc::new((
            Mutex::new(PoolQueue {
                jobs: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let active = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::with_capacity(worker_count);

        for idx in 0..worker_count {
            let q = Arc::clone(&queue);
            let act = Arc::clone(&active);
            let handle = thread::Builder::new()
                .name(format!("offload-thumb-{idx}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let (lock, cvar) = &*q;
                            let mut guard = lock.lock().unwrap();
                            while guard.jobs.is_empty() && !guard.shutdown {
                                guard = cvar.wait(guard).unwrap();
                            }
                            if guard.shutdown {
                                return;
                            }
                            guard.jobs.pop_front()
                        };
                        if let Some((token, job)) = task {
                            if token.is_cancelled() {
                                continue;
                            }
                            act.fetch_add(1, Ordering::SeqCst);
                            job();
                            act.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                })
                .expect("failed to spawn thumbnail worker thread");
            workers.push(handle);
        }

        Self {
            worker_count,
            queue,
            workers,
            active,
        }
    }

    pub fn with_default_workers() -> Self {
        Self::new(default_worker_count())
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    pub fn active_count(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// Submit a cancellable job to the pool. Cancelled tokens are skipped immediately.
    pub fn submit<F>(&self, token: CancelToken, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if token.is_cancelled() {
            return;
        }
        let (lock, cvar) = &*self.queue;
        let mut guard = lock.lock().unwrap();
        if guard.shutdown {
            return;
        }
        guard.jobs.push_back((token, Box::new(job)));
        cvar.notify_one();
    }

    /// Drop any queued jobs whose token has been cancelled.
    pub fn prune_cancelled(&self) {
        let (lock, _) = &*self.queue;
        let mut guard = lock.lock().unwrap();
        guard.jobs.retain(|(t, _)| !t.is_cancelled());
    }
}

impl Drop for ExtractionPool {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.queue;
            let mut guard = lock.lock().unwrap();
            guard.shutdown = true;
            guard.jobs.clear();
            cvar.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn cache_hit_miss_eviction_and_clear() {
        let tmp = TempDir::new().unwrap();
        // Allow only 2 entries of 10 bytes each (20 bytes total).
        let cache = ThumbnailCache::new(tmp.path(), 20, 20).unwrap();

        let k1 = CacheKey::new("a", 100, None);
        let k2 = CacheKey::new("b", 100, None);
        let k3 = CacheKey::new("c", 100, None);

        assert!(cache.get(&k1).is_none());

        cache.insert(&k1, vec![1u8; 10]).unwrap();
        cache.insert(&k2, vec![2u8; 10]).unwrap();
        assert_eq!(cache.cache_stats().item_count, 2);
        assert_eq!(cache.cache_stats().bytes_used, 20);

        // Touch k1 so k2 becomes the least-recently-used entry.
        assert_eq!(cache.get(&k1).unwrap(), vec![1u8; 10]);

        cache.insert(&k3, vec![3u8; 10]).unwrap();
        assert_eq!(cache.cache_stats().item_count, 2);
        assert_eq!(cache.cache_stats().bytes_used, 20);
        assert!(cache.get(&k2).is_none(), "LRU entry k2 should be evicted");
        assert_eq!(cache.get(&k1).unwrap(), vec![1u8; 10]);
        assert_eq!(cache.get(&k3).unwrap(), vec![3u8; 10]);

        cache.clear_cache().unwrap();
        assert_eq!(cache.cache_stats(), CacheStats::default());
        assert!(cache.get(&k1).is_none());
        assert!(cache.get(&k3).is_none());
    }

    #[test]
    fn cache_key_changes_with_size_or_mtime() {
        let t1 = UNIX_EPOCH + Duration::from_secs(1000);
        let t2 = UNIX_EPOCH + Duration::from_secs(2000);
        let a = CacheKey::new("card/DSC_0001.NEF", 100, Some(t1));
        let b = CacheKey::new("card/DSC_0001.NEF", 101, Some(t1));
        let c = CacheKey::new("card/DSC_0001.NEF", 100, Some(t2));
        assert_ne!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn worker_pool_caps_concurrency_and_respects_cancellation() {
        // Requesting 16 workers must be clamped to MAX_EXTRACTION_WORKERS (4).
        let pool = ExtractionPool::new(16);
        assert_eq!(pool.worker_count(), MAX_EXTRACTION_WORKERS);

        let peak = Arc::new(AtomicUsize::new(0));
        let current = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let active_token = CancelToken::new();

        for _ in 0..12 {
            let peak = Arc::clone(&peak);
            let current = Arc::clone(&current);
            let tx = tx.clone();
            pool.submit(active_token.clone(), move || {
                let c = current.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(c, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(25));
                current.fetch_sub(1, Ordering::SeqCst);
                let _ = tx.send(());
            });
        }
        drop(tx);
        for _ in 0..12 {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= MAX_EXTRACTION_WORKERS);

        // Cancelled token must never execute.
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let ran = Arc::new(AtomicBool::new(false));
        let ran_clone = Arc::clone(&ran);
        pool.submit(cancelled, move || {
            ran_clone.store(true, Ordering::SeqCst);
        });
        thread::sleep(Duration::from_millis(30));
        assert!(!ran.load(Ordering::SeqCst));
    }
}
