//! Object pooling for frequently allocated types to reduce allocation pressure
//! and improve cache locality under heavy load.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use smallvec::SmallVec;
use rustc_hash::FxHashMap;
use parking_lot::Mutex;

/// Global statistics for pool monitoring
static POOL_STATS: Mutex<PoolStats> = Mutex::new(PoolStats::new());

#[derive(Debug, Default)]
struct PoolStats {
    total_created: AtomicUsize,
    total_reused: AtomicUsize,
    total_returned: AtomicUsize,
    peak_in_use: AtomicUsize,
    current_in_use: AtomicUsize,
}

impl PoolStats {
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

/// Thread-local object pool for a specific type
pub struct ThreadLocalPool<T> {
    local: RefCell<Vec<T>>,
    factory: fn() -> T,
    reset: fn(&mut T),
    max_size: usize,
}

impl<T> ThreadLocalPool<T> {
    /// Create a new thread-local pool
    pub const fn new(factory: fn() -> T, reset: fn(&mut T), max_size: usize) -> Self {
        Self {
            local: RefCell::new(Vec::new()),
            factory,
            reset,
            max_size,
        }
    }

    /// Get an object from the pool, creating if necessary
    pub fn get(&self) -> PooledObject<'_, T> {
        let mut local = self.local.borrow_mut();
        let obj = local.pop().unwrap_or_else(|| {
            POOL_STATS.lock().record_create();
            (self.factory)()
        });
        PooledObject {
            obj: Some(obj),
            pool: self,
        }
    }

    /// Return an object to the pool
    fn return_obj(&self, mut obj: T) {
        (self.reset)(&mut obj);
        let mut local = self.local.borrow_mut();
        if local.len() < self.max_size {
            local.push(obj);
            POOL_STATS.lock().record_return();
        } else {
            // Pool full, drop the object
            POOL_STATS.lock().record_return();
        }
    }

    /// Get current pool size for this thread
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.local.borrow().len()
    }

    /// Check if pool is empty
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.local.borrow().is_empty()
    }
}

/// RAII guard for pooled objects
pub struct PooledObject<'a, T> {
    obj: Option<T>,
    pool: &'a ThreadLocalPool<T>,
}

impl<T> std::ops::Deref for PooledObject<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        self.obj.as_ref().expect("PooledObject used after return")
    }
}

impl<T> std::ops::DerefMut for PooledObject<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.obj.as_mut().expect("PooledObject used after return")
    }
}

impl<T> Drop for PooledObject<'_, T> {
    fn drop(&mut self) {
        if let Some(obj) = self.obj.take() {
            self.pool.return_obj(obj);
        }
    }
}

/// Global shared pool with cross-thread access
pub struct SharedPool<T> {
    inner: Arc<Mutex<Vec<T>>>,
    factory: fn() -> T,
    reset: fn(&mut T),
    max_size: usize,
}

impl<T> SharedPool<T> {
    pub fn new(factory: fn() -> T, reset: fn(&mut T), max_size: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Vec::with_capacity(max_size))),
            factory,
            reset,
            max_size,
        }
    }

    pub fn get(&self) -> SharedPooledObject<'_, T> {
        let mut guard = self.inner.lock();
        let obj = guard.pop().unwrap_or_else(|| {
            POOL_STATS.lock().record_create();
            (self.factory)()
        });
        POOL_STATS.lock().record_reuse();
        SharedPooledObject {
            obj: Some(obj),
            pool: self,
        }
    }
}

pub struct SharedPooledObject<'a, T> {
    obj: Option<T>,
    pool: &'a SharedPool<T>,
}

impl<T> std::ops::Deref for SharedPooledObject<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        self.obj.as_ref().expect("SharedPooledObject used after return")
    }
}

impl<T> std::ops::DerefMut for SharedPooledObject<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.obj.as_mut().expect("SharedPooledObject used after return")
    }
}

impl<T> Drop for SharedPooledObject<'_, T> {
    fn drop(&mut self) {
        if let Some(obj) = self.obj.take() {
            let mut guard = self.pool.inner.lock();
            if guard.len() < self.pool.max_size {
                (self.pool.reset)(&mut obj);
                guard.push(obj);
                POOL_STATS.lock().record_return();
            }
        }
    }
}

/// Pre-configured pools for common types

/// Pool for `Vec<T>` with initial capacity
pub fn vec_pool<T>() -> ThreadLocalPool<Vec<T>> {
    ThreadLocalPool::new(Vec::new, |v| v.clear(), 32)
}

/// Pool for `Vec<T>` with pre-reserved capacity
pub fn vec_pool_with_capacity<T>(capacity: usize) -> ThreadLocalPool<Vec<T>> {
    ThreadLocalPool::new(
        move || Vec::with_capacity(capacity),
        |v| v.clear(),
        32,
    )
}

/// Pool for `SmallVec<[T; N]>`
pub fn smallvec_pool<T, const N: usize>() -> ThreadLocalPool<SmallVec<[T; N]>> {
    ThreadLocalPool::new(SmallVec::new, |v| v.clear(), 64)
}

/// Pool for `FxHashMap<K, V>`
pub fn fxhashmap_pool<K, V>() -> ThreadLocalPool<FxHashMap<K, V>> {
    ThreadLocalPool::new(
        FxHashMap::default,
        |m| m.clear(),
        16,
    )
}

/// Pool for `FxHashMap<K, V>` with pre-reserved capacity
pub fn fxhashmap_pool_with_capacity<K, V>(capacity: usize) -> ThreadLocalPool<FxHashMap<K, V>> {
    ThreadLocalPool::new(
        move || FxHashMap::with_capacity_and_hasher(capacity, rustc_hash::FxBuildHasher),
        |m| m.clear(),
        16,
    )
}

/// Pool for `String` with capacity
pub fn string_pool(capacity: usize) -> ThreadLocalPool<String> {
    ThreadLocalPool::new(
        move || String::with_capacity(capacity),
        |s| s.clear(),
        32,
    )
}

/// Get global pool statistics
#[allow(dead_code)]
pub fn pool_stats() -> (usize, usize, usize, usize, usize) {
    POOL_STATS.lock().snapshot()
}

/// Reset global pool statistics (for testing)
#[allow(dead_code)]
pub fn reset_pool_stats() {
    *POOL_STATS.lock() = PoolStats::new();
}

/// Macro for declaring thread-local pools
#[macro_export]
macro_rules! thread_local_pool {
    ($name:ident, $type:ty, $factory:expr, $reset:expr, $max:expr $(,)?) => {
        thread_local! {
            static $name: $crate::utils::object_pool::ThreadLocalPool<$type> =
                $crate::utils::object_pool::ThreadLocalPool::new($factory, $reset, $max);
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use smallvec::SmallVec;

    #[test]
    fn thread_local_pool_basic() {
        let pool = ThreadLocalPool::new(Vec::new, |v: &mut Vec<i32>| v.clear(), 4);
        
        let mut obj1 = pool.get();
        obj1.push(1);
        obj1.push(2);
        drop(obj1);
        
        let mut obj2 = pool.get();
        assert!(obj2.is_empty()); // Should be reset
        obj2.push(3);
        drop(obj2);
        
        let obj3 = pool.get();
        assert!(obj3.is_empty());
    }

    #[test]
    fn thread_local_pool_reuse() {
        let pool = ThreadLocalPool::new(
            || Vec::with_capacity(16),
            |v: &mut Vec<i32>| v.clear(),
            4,
        );
        
        for i in 0..10 {
            let mut obj = pool.get();
            obj.push(i);
        }
        
        // Pool should have reused objects
        assert_eq!(pool.len(), 4); // Max size
    }

    #[test]
    fn smallvec_pool_works() {
        let pool = smallvec_pool::<i32, 8>();
        let mut obj = pool.get();
        obj.push(1);
        obj.push(2);
        drop(obj);
        
        let obj = pool.get();
        assert!(obj.is_empty());
    }

    #[test]
    fn fxhashmap_pool_works() {
        let pool = fxhashmap_pool::<i32, String>();
        let mut obj = pool.get();
        obj.insert(1, "test".to_string());
        drop(obj);
        
        let obj = pool.get();
        assert!(obj.is_empty());
    }

    #[test]
    fn shared_pool_cross_thread() {
        let pool = Arc::new(SharedPool::new(
            Vec::new,
            |v: &mut Vec<i32>| v.clear(),
            8,
        ));
        
        let handles: Vec<_> = (0..4).map(|_| {
            let p = Arc::clone(&pool);
            std::thread::spawn(move || {
                for _ in 0..10 {
                    let mut obj = p.get();
                    obj.push(1);
                }
            })
        }).collect();
        
        for h in handles {
            h.join().unwrap();
        }
        
        // Pool should have some objects
        assert!(!pool.inner.lock().is_empty());
    }
}