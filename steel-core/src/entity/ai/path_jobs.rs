//! Off-thread A* execution for Steel's async pathfinding.
//!
//! Vanilla computes every path on the server tick thread inside the goal or
//! navigation call that asked for it (`PathNavigation#createPath`). Under mob
//! pressure those A* runs stack into the MSPT tail. Petal's async pathfinding
//! (ported by Leaf as `0092-optimize-pathfinding`) moves the *search* onto
//! worker threads and lands the finished path on a later tick instead.
//!
//! This module is the worker side of that split. A job deliberately carries
//! only owned data: the world handle, snapshot collision facts, and the search
//! parameters. It never borrows the mob and never touches `PathNavigation`, so
//! a worker can run the vanilla-shaped search with a job-local [`PathFinder`]
//! while the tick thread keeps ticking the mob. The tick thread applies the
//! result through the navigation's async completion API.

use std::sync::{Arc, OnceLock};

use rayon::{ThreadPool, ThreadPoolBuilder};
use steel_utils::BlockPos;
use steel_utils::locks::SyncMutex;
use steel_utils::threading::available_worker_threads;

use crate::entity::ai::path::{Path, PathfindingContext};
use crate::entity::ai::pathfinder::{PathFinder, PathRequest};
use crate::entity::ai::walk::MobPathSettings;
use crate::physics::{EntityContextFacts, WorldCollisionProvider};
use crate::world::World;

/// Search limits captured from [`crate::entity::ai::navigation::PathNavigation`]
/// under its lock, so the worker runs the same bounded search the synchronous
/// path would.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AsyncSearchParams {
    /// `PathNavigation::max_path_length` for the mob's follow range.
    pub max_path_length: f32,
    /// `PathFinder::max_visited_nodes` after the navigation updated it.
    pub max_visited_nodes: i32,
    /// The navigation's current visited-node budget multiplier.
    pub max_visited_nodes_multiplier: f32,
}

/// Everything one off-thread A* run needs.
///
/// Contains no mob references on purpose: workers read the world but never
/// mutable mob state, and the search is pinned to the mob's position at submit
/// time exactly like vanilla's synchronous search.
pub(crate) struct PathSearchInputs {
    /// World handle shared with the ticking server.
    pub world: Arc<World>,
    /// Snapshot of the entity-collision facts the vanilla path context reads.
    pub facts: EntityContextFacts,
    /// The mob's path settings, captured at submit time.
    pub settings: MobPathSettings,
    /// Search targets, already adjusted by `path_target_for_mob`.
    pub targets: Box<[BlockPos]>,
    /// Vanilla reach range of the request.
    pub reach_range: i32,
    /// Search limits captured from the navigation.
    pub params: AsyncSearchParams,
    /// The mob's block position at submit time (search start).
    pub search_origin: BlockPos,
    /// The mob's bounding-box bottom at submit time (collision context).
    pub collision_y: f64,
    /// The mob's descending flag at submit time (collision context).
    pub descending: bool,
}

/// A finished off-thread search, delivered to the tick thread through the
/// navigation's result slot.
#[derive(Debug, Clone)]
pub(crate) struct AsyncPathCompletion {
    /// Job sequence number captured at submit; stale results are discarded.
    pub seq: u64,
    /// The vanilla-shaped search result, `None` when no path exists.
    pub path: Option<Path>,
}

/// Runs one vanilla-shaped A* search exactly like
/// `PathNavigation::create_path_with_cache`, but with a job-local [`PathFinder`]
/// and without taking the navigation lock.
pub(crate) fn run_path_search(inputs: &PathSearchInputs) -> Option<Path> {
    let mut path_finder = PathFinder::new(inputs.params.max_visited_nodes);
    let collision_world =
        WorldCollisionProvider::for_path_navigation_with_facts(&inputs.world, inputs.facts);
    let mut collision = |aabb| {
        collision_world.has_entity_context_collision(aabb, inputs.collision_y, inputs.descending)
    };

    inputs
        .world
        .with_pathfinding_scratch(inputs.settings.clone(), |path_type_cache, evaluator| {
            let mut context = PathfindingContext::with_cache(
                inputs.world.as_ref(),
                inputs.search_origin,
                path_type_cache,
            );
            path_finder.find_path(
                evaluator,
                &mut context,
                &mut collision,
                PathRequest {
                    targets: &inputs.targets,
                    max_path_length: inputs.params.max_path_length,
                    reach_range: inputs.reach_range,
                    max_visited_nodes_multiplier: inputs.params.max_visited_nodes_multiplier,
                },
            )
        })
}

/// Dedicated worker pool for off-thread A* runs.
///
/// Sized once from the first submission (`0` = auto: one worker per four
/// cores, clamped to `1..=4`) so path jobs add CPU without stealing workers
/// from the entity tick pool.
fn path_job_pool(worker_count: usize) -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        ThreadPoolBuilder::new()
            .thread_name(|index| format!("steel-pathfinding-{index}"))
            .num_threads(worker_count)
            .build()
            .expect("pathfinding worker pool must build")
    })
}

fn resolve_worker_count(configured: u8) -> usize {
    if configured > 0 {
        return usize::from(configured);
    }
    // Auto: one worker per four container-aware cores, clamped to 1..=4 —
    // path jobs must add throughput without stealing tick-loop cores.
    //
    // `available_worker_threads()` probes several cgroup control files per
    // call, so the auto size resolves exactly once and is cached: a per-job
    // probe would cost more than the short searches this pool exists to save.
    static AUTO_WORKERS: OnceLock<usize> = OnceLock::new();
    *AUTO_WORKERS.get_or_init(|| (available_worker_threads() / 4).clamp(1, 4))
}

/// Queues one async path job on the pathfinding pool.
///
/// The worker writes [`AsyncPathCompletion`] into `slot`; the mob's tick drains
/// it and applies the path. If the worker never reports (panic, pool shutdown)
/// the navigation expires the job by tick age instead of waiting forever.
pub(crate) fn submit_path_job(
    configured_threads: u8,
    seq: u64,
    inputs: PathSearchInputs,
    slot: Arc<SyncMutex<Option<AsyncPathCompletion>>>,
) {
    let pool = path_job_pool(resolve_worker_count(configured_threads));
    pool.spawn(move || {
        let path = run_path_search(&inputs);
        *slot.lock() = Some(AsyncPathCompletion { seq, path });
    });
}
