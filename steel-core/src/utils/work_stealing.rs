//! Work-stealing thread pool for parallel entity ticking and other CPU-bound work.
//!
//! Uses crossbeam's deque for efficient work stealing with minimal contention.

use crossbeam::deque::{Injector, Stealer, Worker};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

/// A work-stealing thread pool for parallel task execution.
pub struct WorkStealingPool {
    injector: Arc<Injector<Box<dyn FnOnce() + Send>>>,
    workers: Vec<Worker<Box<dyn FnOnce() + Send>>>,
    stealers: Vec<Stealer<Box<dyn FnOnce() + Send>>>,
    num_workers: usize,
    shutdown: Arc<AtomicBool>,
}

impl WorkStealingPool {
    /// Create a new work-stealing pool with the given number of workers.
    pub fn new(num_workers: usize) -> Self {
        let injector = Arc::new(Injector::new());
        let mut workers = Vec::with_capacity(num_workers);
        let mut stealers = Vec::with_capacity(num_workers);

        for _ in 0..num_workers {
            let worker = Worker::new_fifo();
            stealers.push(worker.stealer());
            workers.push(worker);
        }

        Self {
            injector,
            workers,
            stealers,
            num_workers,
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Spawn the worker threads.
    pub fn spawn<F>(&self, name_prefix: &str, work_fn: F)
    where
        F: Fn(usize, &Stealer<Box<dyn FnOnce() + Send>>, &Injector<Box<dyn FnOnce() + Send>>) + Send + 'static,
    {
        for (i, (worker, stealer)) in self.workers.iter().zip(self.stealers.iter()).enumerate() {
            let injector = Arc::clone(&self.injector);
            let stealer = stealer.clone();
            let shutdown = Arc::clone(&self.shutdown);
            let name = format!("{}-{}", name_prefix, i);

            thread::Builder::new()
                .name(name)
                .spawn(move || {
                    work_fn(i, &stealer, &injector);
                    while !shutdown.load(Ordering::Relaxed) {
                        // Steal work from other workers or the injector
                        let task = worker.pop()
                            .or_else(|| {
                                let steal_result: crossbeam::deque::Steal<Vec<Box<dyn FnOnce() + Send>>> = injector.steal_batch(&worker);
                                match steal_result {
                                    crossbeam::deque::Steal::Success(mut tasks) => {
                                        // Push all but the first task back to our worker queue
                                        if let Some(first) = tasks.pop() {
                                            for task in tasks.drain(..) {
                                                worker.push(task).ok();
                                            }
                                            Some(first)
                                        } else {
                                            None
                                        }
                                    }
                                    _ => None,
                                }
                            })
                            .or_else(|| {
                                for s in &stealer {
                                    if let crossbeam::deque::Steal::Success(task) = s.steal() {
                                        return Some(task);
                                    }
                                }
                                None
                            });

                        if let Some(task) = task {
                            task();
                        } else {
                            // No work available, yield to reduce CPU usage
                            thread::yield_now();
                        }
                    }
                })
                .expect("Failed to spawn work-stealing worker");
        }
    }

    /// Submit a task to the pool.
    pub fn submit(&self, task: Box<dyn FnOnce() + Send>) {
        self.injector.push(task);
    }

    /// Submit multiple tasks efficiently.
    pub fn submit_batch(&self, tasks: Vec<Box<dyn FnOnce() + Send>>) {
        for task in tasks {
            self.injector.push(task);
        }
    }

    /// Get the number of pending tasks in the injector.
    pub fn injector_len(&self) -> usize {
        self.injector.len()
    }

    /// Get the total number of workers.
    pub fn num_workers(&self) -> usize {
        self.num_workers
    }

    /// Signal shutdown and wait for workers to finish.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        // Workers will exit their loops on next iteration
    }
}

/// Scoped work-stealing execution for parallel iteration.
pub struct WorkStealingScope<'a> {
    pool: &'a WorkStealingPool,
    pending: Arc<AtomicUsize>,
}

impl<'a> WorkStealingScope<'a> {
    pub fn new(pool: &'a WorkStealingPool) -> Self {
        Self {
            pool,
            pending: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Execute a parallel loop with work stealing.
    pub fn par_for_each<I, F>(&self, iter: I, f: F)
    where
        I: IntoIterator + Send,
        I::Item: Send,
        F: Fn(I::Item) + Send + Sync + Clone + 'static,
    {
        let items: Vec<_> = iter.into_iter().collect();
        let count = items.len();
        self.pending.store(count, Ordering::Relaxed);

        let chunk_size = (count / self.pool.num_workers).max(1);
        let f = Arc::new(f);

        for chunk in items.chunks(chunk_size) {
            let chunk = chunk.to_vec();
            let f = Arc::clone(&f);
            let pending = Arc::clone(&self.pending);

            self.pool.submit(Box::new(move || {
                for item in chunk {
                    f(item);
                }
                pending.fetch_sub(chunk.len(), Ordering::Relaxed);
            }));
        }

        // Wait for completion with work stealing
        while self.pending.load(Ordering::Relaxed) > 0 {
            thread::yield_now();
        }
    }

    /// Execute a parallel map with work stealing.
    pub fn par_map<I, T, F>(&self, iter: I, f: F) -> Vec<T>
    where
        I: IntoIterator + Send,
        I::Item: Send,
        T: Send,
        F: Fn(I::Item) -> T + Send + Sync + Clone + 'static,
    {
        let items: Vec<_> = iter.into_iter().collect();
        let count = items.len();
        self.pending.store(count, Ordering::Relaxed);

        let chunk_size = (count / self.pool.num_workers).max(1);
        let f = Arc::new(f);
        let results = Arc::new(parking_lot::Mutex::new(Vec::with_capacity(count)));

        for chunk in items.chunks(chunk_size) {
            let chunk = chunk.to_vec();
            let f = Arc::clone(&f);
            let pending = Arc::clone(&self.pending);
            let results = Arc::clone(&results);

            self.pool.submit(Box::new(move || {
                let mut local_results = Vec::with_capacity(chunk.len());
                for item in chunk {
                    local_results.push(f(item));
                }
                results.lock().extend(local_results);
                pending.fetch_sub(chunk.len(), Ordering::Relaxed);
            }));
        }

        // Wait for completion
        while self.pending.load(Ordering::Relaxed) > 0 {
            thread::yield_now();
        }

        Arc::try_unwrap(results).unwrap().into_inner()
    }
}

/// Parallel entity ticking with work stealing.
pub fn parallel_entity_tick<F>(
    pool: &WorkStealingPool,
    entities: Vec<std::sync::Arc<dyn crate::entity::Entity + Send + Sync>>,
    tick_fn: F,
) where
    F: Fn(std::sync::Arc<dyn crate::entity::Entity + Send + Sync>) + Send + Sync + Clone + 'static,
{
    let scope = WorkStealingScope::new(pool);
    scope.par_for_each(entities, tick_fn);
}

/// Parallel chunk processing with work stealing.
pub fn parallel_chunk_process<F, T>(
    pool: &WorkStealingPool,
    chunks: Vec<T>,
    process_fn: F,
) -> Vec<T>
where
    T: Send,
    F: Fn(T) -> T + Send + Sync + Clone + 'static,
{
    let scope = WorkStealingScope::new(pool);
    scope.par_map(chunks, process_fn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn work_stealing_pool_basic() {
        let pool = WorkStealingPool::new(4);
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = Arc::clone(&counter);

        pool.spawn("test", move |_id, _stealer, _injector| {
            counter_clone.fetch_add(1, Ordering::Relaxed);
        });

        // Submit some tasks
        for _ in 0..100 {
            let c = Arc::clone(&counter);
            pool.submit(Box::new(move || {
                c.fetch_add(1, Ordering::Relaxed);
            }));
        }

        // Wait for completion
        thread::sleep(Duration::from_millis(100));
        pool.shutdown();

        // Should have executed all tasks
        assert_eq!(counter.load(Ordering::Relaxed), 104); // 4 workers + 100 tasks
    }

    #[test]
    fn parallel_for_each() {
        let pool = WorkStealingPool::new(4);
        let scope = WorkStealingScope::new(&pool);

        let mut data: Vec<i32> = (0..1000).collect();
        let results = Arc::new(parking_lot::Mutex::new(Vec::new()));

        scope.par_for_each(data, |x| {
            let r = x * 2;
            results.lock().push(r);
        });

        let results = results.lock();
        assert_eq!(results.len(), 1000);
        for r in results.iter() {
            assert!(*r % 2 == 0);
        }

        pool.shutdown();
    }

    #[test]
    fn parallel_map() {
        let pool = WorkStealingPool::new(4);
        let scope = WorkStealingScope::new(&pool);

        let data: Vec<i32> = (0..100).collect();
        let results = scope.par_map(data, |x| x * 3);

        assert_eq!(results.len(), 100);
        for (i, r) in results.iter().enumerate() {
            assert_eq!(*r, i as i32 * 3);
        }

        pool.shutdown();
    }
}