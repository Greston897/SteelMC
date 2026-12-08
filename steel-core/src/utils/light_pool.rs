//! Thread-local object pools for light propagation to eliminate allocation pressure.
//!
//! Light propagation creates massive amounts of short-lived objects (queues, worksets,
//! cache layouts). These pools reuse allocations across ticks.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use smallvec::SmallVec;
use rustc_hash::FxHashMap;
use parking_lot::Mutex;

/// Global statistics for pool monitoring
static LIGHT_POOL_STATS: Mutex<LightPoolStats> = Mutex::new(LightPoolStats::new());

#[derive(Debug, Default)]
struct LightPoolStats {
    total_created: AtomicUsize,
    total_reused: AtomicUsize,
    total_returned: AtomicUsize,
    peak_in_use: AtomicUsize,
    current_in_use: AtomicUsize,
}

impl LightPoolStats {
    const fn new() -> Self {
        Self {
            total_created: AtomicUsize::new(0),
            total_reused: AtomicUsize::new(0),
            total_returned: AtomicUsize::new(0),
            peak_in_use: AtomicUsize::new(0),
            current_in_use: AtomicUsize::new(0),
        }
    }

    fn record_create(&self) {
        self.total_created.fetch_add(1, Ordering::Relaxed);
        let current = self.current_in_use.fetch_add(1, Ordering::Relaxed) + 1;
        let mut peak = self.peak_in_use.load(Ordering::Relaxed);
        while current > peak {
            match self.peak_in_use.compare_exchange_weak(peak, current, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(p) => peak = p,
            }
        }
    }

    fn record_reuse(&self) {
        self.total_reused.fetch_add(1, Ordering::Relaxed);
    }

    fn record_return(&self) {
        self.total_returned.fetch_add(1, Ordering::Relaxed);
        self.current_in_use.fetch_sub(1, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    fn snapshot(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.total_created.load(Ordering::Relaxed),
            self.total_reused.load(Ordering::Relaxed),
            self.total_returned.load(Ordering::Relaxed),
            self.peak_in_use.load(Ordering::Relaxed),
            self.current_in_use.load(Ordering::Relaxed),
        )
    }
}

/// Thread-local pool for light propagation queues
thread_local! {
    static LIGHT_QUEUE_POOL: RefCell<Vec<super::light::queue::PackedLightPropagationQueues>> = RefCell::new(Vec::with_capacity(8));
    static LIGHT_WORKSET_POOL: RefCell<Vec<super::light::workset::LightWorkset>> = RefCell::new(Vec::with_capacity(8));
    static LIGHT_CACHE_LAYOUT_POOL: RefCell<Vec<super::light::cache::LightCacheLayout>> = RefCell::new(Vec::with_capacity(8));
    static LIGHT_SECTION_CACHE_POOL: RefCell<Vec<super::light::cache::LightSectionReadCache>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_CHUNK_CACHE_POOL: RefCell<Vec<super::light::cache::LightChunkCache>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_UPDATE_NOTIFICATION_POOL: RefCell<Vec<super::light::cache::LightUpdateNotificationCache>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_EMPTY_SECTIONS_POOL: RefCell<Vec<SmallVec<[super::light::cache::LightSectionEmptinessChange; 4]>>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_POSITIONS_POOL: RefCell<Vec<Vec<steel_utils::BlockPos>>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_UPDATED_SECTIONS_POOL: RefCell<Vec<Vec<steel_utils::SectionPos>>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_CHANGED_CHUNKS_POOL: RefCell<Vec<Vec<steel_utils::ChunkPos>>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_SKY_UPDATES_POOL: RefCell<Vec<Vec<super::LightSectionData>>> = RefCell::new(Vec::with_capacity(16));
    static LIGHT_BLOCK_UPDATES_POOL: RefCell<Vec<Vec<super::LightSectionData>>> = RefCell::new(Vec::with_capacity(16));
}

/// Get a pooled light propagation queues instance
pub fn get_light_queues() -> PooledLightQueues {
    LIGHT_QUEUE_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let queues = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            super::light::queue::PackedLightPropagationQueues::new()
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightQueues { inner: Some(queues) }
    })
}

/// Get a pooled light workset instance
pub fn get_light_workset() -> PooledLightWorkset {
    LIGHT_WORKSET_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let workset = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            // We'll create a minimal workset and let the caller initialize it
            panic!("LightWorkset must be created via setup() - use get_light_workset_initialized instead")
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightWorkset { inner: Some(workset) }
    })
}

/// Get a pooled light workset with custom layout
pub fn get_light_workset_initialized(layout: super::light::cache::LightCacheLayout) -> PooledLightWorkset {
    LIGHT_WORKSET_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let workset = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            super::light::workset::LightWorkset::empty(layout)
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightWorkset { inner: Some(workset) }
    })
}

/// Get a pooled light cache layout
pub fn get_light_cache_layout() -> PooledLightCacheLayout {
    LIGHT_CACHE_LAYOUT_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let layout = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            super::light::cache::LightCacheLayout::default()
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightCacheLayout { inner: Some(layout) }
    })
}

/// Get a pooled light section read cache
pub fn get_light_section_cache() -> PooledLightSectionCache {
    LIGHT_SECTION_CACHE_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let cache = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            super::light::cache::LightSectionReadCache::new()
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightSectionCache { inner: Some(cache) }
    })
}

/// Get a pooled light chunk cache
pub fn get_light_chunk_cache() -> PooledLightChunkCache {
    LIGHT_CHUNK_CACHE_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let cache = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            super::light::cache::LightChunkCache::new()
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightChunkCache { inner: Some(cache) }
    })
}

/// Get a pooled light update notification cache
pub fn get_light_update_notification() -> PooledLightUpdateNotification {
    LIGHT_UPDATE_NOTIFICATION_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let cache = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            super::light::cache::LightUpdateNotificationCache::new()
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightUpdateNotification { inner: Some(cache) }
    })
}

/// Get a pooled empty sections vec
pub fn get_light_empty_sections() -> PooledLightEmptySections {
    LIGHT_EMPTY_SECTIONS_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let vec = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            SmallVec::new()
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightEmptySections { inner: Some(vec) }
    })
}

/// Get a pooled positions vec
pub fn get_light_positions() -> PooledLightPositions {
    LIGHT_POSITIONS_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let vec = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            Vec::with_capacity(256)
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightPositions { inner: Some(vec) }
    })
}

/// Get a pooled updated sections vec (for light propagation)
pub fn get_light_updated_sections() -> PooledLightUpdatedSections {
    LIGHT_UPDATED_SECTIONS_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let vec = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            Vec::with_capacity(64)
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightUpdatedSections { inner: Some(vec) }
    })
}

/// Get a pooled changed chunks vec (for light propagation)
pub fn get_light_changed_chunks() -> PooledLightChangedChunks {
    LIGHT_CHANGED_CHUNKS_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let vec = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            Vec::with_capacity(16)
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightChangedChunks { inner: Some(vec) }
    })
}

/// Get a pooled sky updates vec (for packet building)
pub fn get_light_sky_updates() -> PooledLightSkyUpdates {
    LIGHT_SKY_UPDATES_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let vec = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            Vec::with_capacity(32)
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightSkyUpdates { inner: Some(vec) }
    })
}

/// Get a pooled block updates vec (for packet building)
pub fn get_light_block_updates() -> PooledLightBlockUpdates {
    LIGHT_BLOCK_UPDATES_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let vec = pool.pop().unwrap_or_else(|| {
            LIGHT_POOL_STATS.lock().record_create();
            Vec::with_capacity(32)
        });
        LIGHT_POOL_STATS.lock().record_reuse();
        PooledLightBlockUpdates { inner: Some(vec) }
    })
}

/// RAII wrapper for pooled light queues
pub struct PooledLightQueues {
    inner: Option<super::light::queue::PackedLightPropagationQueues>,
}

impl std::ops::Deref for PooledLightQueues {
    type Target = super::light::queue::PackedLightPropagationQueues;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightQueues used after return")
    }
}

impl std::ops::DerefMut for PooledLightQueues {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightQueues used after return")
    }
}

impl Drop for PooledLightQueues {
    fn drop(&mut self) {
        if let Some(mut queues) = self.inner.take() {
            queues.clear();
            LIGHT_QUEUE_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 8 {
                    pool.push(queues);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light workset
pub struct PooledLightWorkset {
    inner: Option<super::light::workset::LightWorkset>,
}

impl std::ops::Deref for PooledLightWorkset {
    type Target = super::light::workset::LightWorkset;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightWorkset used after return")
    }
}

impl std::ops::DerefMut for PooledLightWorkset {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightWorkset used after return")
    }
}

impl Drop for PooledLightWorkset {
    fn drop(&mut self) {
        if let Some(workset) = self.inner.take() {
            LIGHT_WORKSET_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 8 {
                    pool.push(workset);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light cache layout
pub struct PooledLightCacheLayout {
    inner: Option<super::light::cache::LightCacheLayout>,
}

impl std::ops::Deref for PooledLightCacheLayout {
    type Target = super::light::cache::LightCacheLayout;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightCacheLayout used after return")
    }
}

impl std::ops::DerefMut for PooledLightCacheLayout {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightCacheLayout used after return")
    }
}

impl Drop for PooledLightCacheLayout {
    fn drop(&mut self) {
        if let Some(layout) = self.inner.take() {
            LIGHT_CACHE_LAYOUT_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 8 {
                    pool.push(layout);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light section cache
pub struct PooledLightSectionCache {
    inner: Option<super::light::cache::LightSectionReadCache>,
}

impl std::ops::Deref for PooledLightSectionCache {
    type Target = super::light::cache::LightSectionReadCache;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightSectionCache used after return")
    }
}

impl std::ops::DerefMut for PooledLightSectionCache {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightSectionCache used after return")
    }
}

impl Drop for PooledLightSectionCache {
    fn drop(&mut self) {
        if let Some(cache) = self.inner.take() {
            LIGHT_SECTION_CACHE_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(cache);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light chunk cache
pub struct PooledLightChunkCache {
    inner: Option<super::light::cache::LightChunkCache>,
}

impl std::ops::Deref for PooledLightChunkCache {
    type Target = super::light::cache::LightChunkCache;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightChunkCache used after return")
    }
}

impl std::ops::DerefMut for PooledLightChunkCache {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightChunkCache used after return")
    }
}

impl Drop for PooledLightChunkCache {
    fn drop(&mut self) {
        if let Some(cache) = self.inner.take() {
            LIGHT_CHUNK_CACHE_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(cache);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light update notification
pub struct PooledLightUpdateNotification {
    inner: Option<super::light::cache::LightUpdateNotificationCache>,
}

impl std::ops::Deref for PooledLightUpdateNotification {
    type Target = super::light::cache::LightUpdateNotificationCache;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightUpdateNotification used after return")
    }
}

impl std::ops::DerefMut for PooledLightUpdateNotification {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightUpdateNotification used after return")
    }
}

impl Drop for PooledLightUpdateNotification {
    fn drop(&mut self) {
        if let Some(cache) = self.inner.take() {
            LIGHT_UPDATE_NOTIFICATION_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(cache);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light empty sections
pub struct PooledLightEmptySections {
    inner: Option<SmallVec<[super::light::cache::LightSectionEmptinessChange; 4]>>,
}

impl std::ops::Deref for PooledLightEmptySections {
    type Target = SmallVec<[super::light::cache::LightSectionEmptinessChange; 4]>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightEmptySections used after return")
    }
}

impl std::ops::DerefMut for PooledLightEmptySections {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightEmptySections used after return")
    }
}

impl Drop for PooledLightEmptySections {
    fn drop(&mut self) {
        if let Some(mut vec) = self.inner.take() {
            vec.clear();
            LIGHT_EMPTY_SECTIONS_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(vec);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled light positions
pub struct PooledLightPositions {
    inner: Option<Vec<steel_utils::BlockPos>>,
}

impl std::ops::Deref for PooledLightPositions {
    type Target = Vec<steel_utils::BlockPos>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightPositions used after return")
    }
}

impl std::ops::DerefMut for PooledLightPositions {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightPositions used after return")
    }
}

impl Drop for PooledLightPositions {
    fn drop(&mut self) {
        if let Some(mut vec) = self.inner.take() {
            vec.clear();
            LIGHT_POSITIONS_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(vec);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled updated sections
pub struct PooledLightUpdatedSections {
    inner: Option<Vec<steel_utils::SectionPos>>,
}

impl std::ops::Deref for PooledLightUpdatedSections {
    type Target = Vec<steel_utils::SectionPos>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightUpdatedSections used after return")
    }
}

impl std::ops::DerefMut for PooledLightUpdatedSections {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightUpdatedSections used after return")
    }
}

impl PooledLightUpdatedSections {
    /// Extract the inner Vec, preventing it from being returned to the pool.
    pub fn into_inner(self) -> Vec<steel_utils::SectionPos> {
        self.inner.take().unwrap_or_default()
    }
}

impl Drop for PooledLightUpdatedSections {
    fn drop(&mut self) {
        if let Some(mut vec) = self.inner.take() {
            vec.clear();
            LIGHT_UPDATED_SECTIONS_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(vec);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled changed chunks
pub struct PooledLightChangedChunks {
    inner: Option<Vec<steel_utils::ChunkPos>>,
}

impl std::ops::Deref for PooledLightChangedChunks {
    type Target = Vec<steel_utils::ChunkPos>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightChangedChunks used after return")
    }
}

impl std::ops::DerefMut for PooledLightChangedChunks {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightChangedChunks used after return")
    }
}

impl Drop for PooledLightChangedChunks {
    fn drop(&mut self) {
        if let Some(mut vec) = self.inner.take() {
            vec.clear();
            LIGHT_CHANGED_CHUNKS_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(vec);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled sky updates
pub struct PooledLightSkyUpdates {
    inner: Option<Vec<super::LightSectionData>>,
}

impl std::ops::Deref for PooledLightSkyUpdates {
    type Target = Vec<super::LightSectionData>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightSkyUpdates used after return")
    }
}

impl std::ops::DerefMut for PooledLightSkyUpdates {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightSkyUpdates used after return")
    }
}

impl PooledLightSkyUpdates {
    /// Extract the inner Vec, preventing it from being returned to the pool.
    pub fn into_inner(self) -> Vec<super::LightSectionData> {
        self.inner.take().unwrap_or_default()
    }
}

impl Drop for PooledLightSkyUpdates {
    fn drop(&mut self) {
        if let Some(mut vec) = self.inner.take() {
            vec.clear();
            LIGHT_SKY_UPDATES_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(vec);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// RAII wrapper for pooled block updates
pub struct PooledLightBlockUpdates {
    inner: Option<Vec<super::LightSectionData>>,
}

impl std::ops::Deref for PooledLightBlockUpdates {
    type Target = Vec<super::LightSectionData>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("PooledLightBlockUpdates used after return")
    }
}

impl std::ops::DerefMut for PooledLightBlockUpdates {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("PooledLightBlockUpdates used after return")
    }
}

impl PooledLightBlockUpdates {
    /// Extract the inner Vec, preventing it from being returned to the pool.
    pub fn into_inner(self) -> Vec<super::LightSectionData> {
        self.inner.take().unwrap_or_default()
    }
}

impl Drop for PooledLightBlockUpdates {
    fn drop(&mut self) {
        if let Some(mut vec) = self.inner.take() {
            vec.clear();
            LIGHT_BLOCK_UPDATES_POOL.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.len() < 16 {
                    pool.push(vec);
                    LIGHT_POOL_STATS.lock().record_return();
                }
            });
        }
    }
}

/// Get global pool statistics
#[allow(dead_code)]
pub fn light_pool_stats() -> (usize, usize, usize, usize, usize) {
    LIGHT_POOL_STATS.lock().snapshot()
}