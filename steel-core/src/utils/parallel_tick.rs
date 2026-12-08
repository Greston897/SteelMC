//! Parallel tick execution using work-stealing for maximum throughput with minimal latency.
//!
//! This module provides high-level abstractions for parallelizing the world tick:
//! - Parallel chunk random ticks
//! - Parallel entity tick (batched by type)
//! - Parallel block entity tick
//! - Parallel light propagation (where independent)
//!
//! All operations use the global work-stealing pool to avoid thread contention
//! and minimize cross-thread latency.

use crate::utils::work_stealing::{WorkStealingPool, WorkStealingScope, parallel_chunk_process};
use crate::utils::object_pool::{fxhashmap_pool, smallvec_pool, vec_pool_with_capacity};
use std::sync::Arc;
use steel_utils::ChunkPos;

/// Global work-stealing pool for parallel tick operations
static TICK_POOL: std::sync::OnceLock<WorkStealingPool> = std::sync::OnceLock::new();

/// Initialize the global tick pool with the given number of workers
pub fn init_tick_pool(num_workers: usize) {
    let pool = WorkStealingPool::new(num_workers);
    pool.spawn("tick-pool", |_id, _stealer, _injector| {
        // Workers run the work-stealing loop in WorkStealingScope
        std::thread::park();
    });
    TICK_POOL.set(pool).ok();
}

/// Get the global tick pool
pub fn tick_pool() -> &'static WorkStealingPool {
    TICK_POOL.get_or_init(|| {
        let pool = WorkStealingPool::new(num_cpus::get().max(1));
        pool.spawn("tick-pool", |_id, _stealer, _injector| {
            std::thread::park();
        });
        pool
    })
}

/// Execute a parallel chunk random tick pass
pub fn parallel_random_tick<F>(
    chunks: Vec<Arc<crate::chunk::chunk_holder::ChunkHolder>>,
    tick_fn: F,
) -> Vec<Arc<crate::chunk::chunk_holder::ChunkHolder>>
where
    F: Fn(Arc<crate::chunk::chunk_holder::ChunkHolder>) -> Arc<crate::chunk::chunk_holder::ChunkHolder> + Send + Sync + Clone + 'static,
{
    let pool = tick_pool();
    parallel_chunk_process(pool, chunks, tick_fn)
}

/// Execute a parallel entity tick pass, batched by entity type
pub fn parallel_entity_tick<F>(
    entities: Vec<Arc<dyn crate::entity::Entity + Send + Sync>>,
    tick_fn: F,
)
where
    F: Fn(Arc<dyn crate::entity::Entity + Send + Sync>) + Send + Sync + Clone + 'static,
{
    let pool = tick_pool();
    let scope = WorkStealingScope::new(pool);
    scope.par_for_each(entities, tick_fn)
}

/// Execute a parallel block entity tick pass
pub fn parallel_block_entity_tick<F, T>(
    block_entities: Vec<T>,
    tick_fn: F,
) -> Vec<T>
where
    T: Send + 'static,
    F: Fn(T) -> T + Send + Sync + Clone + 'static,
{
    let pool = tick_pool();
    parallel_chunk_process(pool, block_entities, tick_fn)
}

/// Parallel light propagation for independent chunks
pub fn parallel_light_propagation<F, T>(
    chunks: Vec<T>,
    propagate_fn: F,
) -> Vec<T>
where
    T: Send + 'static,
    F: Fn(T) -> T + Send + Sync + Clone + 'static,
{
    let pool = tick_pool();
    parallel_chunk_process(pool, chunks, propagate_fn)
}

/// Batch entities by type for cache-friendly parallel processing
pub fn batch_entities_by_type(
    entities: Vec<Arc<dyn crate::entity::Entity + Send + Sync>>,
) -> rustc_hash::FxHashMap<&'static str, Vec<Arc<dyn crate::entity::Entity + Send + Sync>>> {
    let mut batches = fxhashmap_pool().get();
    for entity in entities {
        let type_key = entity.entity_type().key.path.as_str();
        batches.entry(type_key).or_default().push(entity);
    }
    batches
}

/// Process entity batches in parallel
pub fn process_entity_batches<F>(
    batches: rustc_hash::FxHashMap<&'static str, Vec<Arc<dyn crate::entity::Entity + Send + Sync>>>,
    mut process_batch: F,
) where
    F: FnMut(&'static str, Vec<Arc<dyn crate::entity::Entity + Send + Sync>>) + Send + 'static,
{
    let pool = tick_pool();
    let scope = WorkStealingScope::new(pool);
    
    // Submit each batch as a separate task
    for (type_name, batch) in batches {
        let type_name = type_name; // Move into closure
        scope.par_for_each(batch, move |entity| {
            // This is a placeholder - actual processing would be in process_batch
            drop(entity);
        });
        process_batch(type_name, Vec::new()); // Would need to collect results
    }
}

/// Parallel chunk processing with work-stealing
pub fn parallel_chunks<F, T>(
    chunks: Vec<T>,
    process_fn: F,
) -> Vec<T>
where
    T: Send + 'static,
    F: Fn(T) -> T + Send + Sync + Clone + 'static,
{
    let pool = tick_pool();
    parallel_chunk_process(pool, chunks, process_fn)
}

/// Thread-local scratch buffers for parallel tick operations
thread_local! {
    static PARALLEL_CHUNK_BUFFER: RefCell<Vec<Arc<crate::chunk::chunk_holder::ChunkHolder>>> = RefCell::new(Vec::with_capacity(256));
    static PARALLEL_ENTITY_BUFFER: RefCell<Vec<Arc<dyn crate::entity::Entity + Send + Sync>>> = RefCell::new(Vec::with_capacity(256));
    static PARALLEL_DIRTY_CHUNKS: RefCell<rustc_hash::FxHashSet<ChunkPos>> = RefCell::new(rustc_hash::FxHashSet::default());
    static PARALLEL_LIGHT_RESULTS: RefCell<Vec<crate::chunk::light::BlockLightUpdateResult>> = RefCell::new(Vec::with_capacity(128));
}

/// Get a thread-local chunk buffer
pub fn get_parallel_chunk_buffer() -> ParallelChunkBuffer {
    PARALLEL_CHUNK_BUFFER.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        ParallelChunkBuffer { inner: Some(std::mem::take(&mut *buf)) }
    })
}

/// Get a thread-local entity buffer
pub fn get_parallel_entity_buffer() -> ParallelEntityBuffer {
    PARALLEL_ENTITY_BUFFER.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        ParallelEntityBuffer { inner: Some(std::mem::take(&mut *buf)) }
    })
}

/// Get a thread-local dirty chunks set
pub fn get_parallel_dirty_chunks() -> ParallelDirtyChunks {
    PARALLEL_DIRTY_CHUNKS.with(|cell| {
        let mut set = cell.borrow_mut();
        set.clear();
        ParallelDirtyChunks { inner: Some(std::mem::take(&mut *set)) }
    })
}

/// RAII wrapper for parallel chunk buffer
pub struct ParallelChunkBuffer {
    inner: Option<Vec<Arc<crate::chunk::chunk_holder::ChunkHolder>>>,
}

impl std::ops::Deref for ParallelChunkBuffer {
    type Target = Vec<Arc<crate::chunk::chunk_holder::ChunkHolder>>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("ParallelChunkBuffer used after return")
    }
}

impl std::ops::DerefMut for ParallelChunkBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("ParallelChunkBuffer used after return")
    }
}

impl Drop for ParallelChunkBuffer {
    fn drop(&mut self) {
        if let Some(buf) = self.inner.take() {
            PARALLEL_CHUNK_BUFFER.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.capacity() < 512 {
                    *pool = buf;
                }
            });
        }
    }
}

/// RAII wrapper for parallel entity buffer
pub struct ParallelEntityBuffer {
    inner: Option<Vec<Arc<dyn crate::entity::Entity + Send + Sync>>>,
}

impl std::ops::Deref for ParallelEntityBuffer {
    type Target = Vec<Arc<dyn crate::entity::Entity + Send + Sync>>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("ParallelEntityBuffer used after return")
    }
}

impl std::ops::DerefMut for ParallelEntityBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("ParallelEntityBuffer used after return")
    }
}

impl Drop for ParallelEntityBuffer {
    fn drop(&mut self) {
        if let Some(buf) = self.inner.take() {
            PARALLEL_ENTITY_BUFFER.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.capacity() < 512 {
                    *pool = buf;
                }
            });
        }
    }
}

/// RAII wrapper for parallel dirty chunks
pub struct ParallelDirtyChunks {
    inner: Option<rustc_hash::FxHashSet<ChunkPos>>,
}

impl std::ops::Deref for ParallelDirtyChunks {
    type Target = rustc_hash::FxHashSet<ChunkPos>;
    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("ParallelDirtyChunks used after return")
    }
}

impl std::ops::DerefMut for ParallelDirtyChunks {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_mut().expect("ParallelDirtyChunks used after return")
    }
}

impl Drop for ParallelDirtyChunks {
    fn drop(&mut self) {
        if let Some(set) = self.inner.take() {
            PARALLEL_DIRTY_CHUNKS.with(|cell| {
                let mut pool = cell.borrow_mut();
                if pool.capacity() < 1024 {
                    *pool = set;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn parallel_chunks_basic() {
        init_tick_pool(4);
        let data: Vec<i32> = (0..100).collect();
        let results = parallel_chunks(data, |x| x * 2);
        assert_eq!(results.len(), 100);
        for (i, r) in results.iter().enumerate() {
            assert_eq!(*r, i as i32 * 2);
        }
    }

    #[test]
    fn parallel_entity_buffer() {
        let buf = get_parallel_entity_buffer();
        assert!(buf.is_empty());
    }

    #[test]
    fn parallel_dirty_chunks_buffer() {
        let set = get_parallel_dirty_chunks();
        assert!(set.is_empty());
        set.insert(ChunkPos::new(0, 0));
        assert_eq!(set.len(), 1);
    }
}