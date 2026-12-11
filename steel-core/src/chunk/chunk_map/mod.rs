use arc_swap::ArcSwap;
use rayon::{ThreadPool, prelude::*};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use std::{
    io, mem,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use steel_protocol::packet_traits::EncodedPacket;
use steel_protocol::packets::game::{
    BlockChange, CBlockUpdate, CLightUpdate, CSectionBlocksUpdate, CSetChunkCenter,
};
use steel_protocol::utils::ConnectionProtocol;
use steel_registry::dimension_type::DimensionTypeRef;
use steel_registry::{
    blocks::{BlockRef, block_state_ext::BlockStateExt},
    fluid::FluidRef,
};
use steel_utils::{BlockPos, BlockStateId, ChunkPos, PackedChunkPos, SectionPos, locks::SyncMutex};
use tokio::runtime::Runtime;
use tokio::sync::Notify;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::instrument;

use crate::behavior::{BLOCK_BEHAVIORS, FLUID_BEHAVIORS};
use crate::block_entity::{BlockEntityLifecycleExt as _, ClearedBlockEntities, SharedBlockEntity};
use crate::chunk::chunk_holder::{
    ChunkHolder, ChunkSaveDependency, PostProcessGenerationError, TickingReadiness,
};
use crate::chunk::chunk_request::ChunkRequestLease;
pub use crate::chunk::chunk_scheduler::ChunkMapSchedulingTimings;
#[cfg(test)]
use crate::chunk::chunk_scheduler::PlayerTicketOperation;
use crate::chunk::chunk_scheduler::{ChunkSchedulingCoordinator, ChunkTicketReceipt};
use crate::chunk::chunk_ticket_manager::{
    ChunkTicketLevel, FullChunkStatus, LoadLevelChange, full_status, generation_status,
    is_block_ticking, is_entity_ticking, is_full,
};
use crate::chunk::chunk_ticket_storage::{
    ChunkTicketStorage, ENDER_PEARL_TICKET_TIMEOUT_TICKS, PersistentChunkTickets,
    TimedTicketExpiration,
};
use crate::chunk::full_chunk_readiness::{
    FullNeighborhoodCounts, FullNeighborhoodError, FullNeighborhoodIndex, FullPublication,
    FullPublicationQueue,
};
pub use crate::chunk::gameplay_chunk_lookup_cache::GameplayChunkLookupCacheStats;
use crate::chunk::gameplay_chunk_lookup_cache::{
    GameplayChunkLookupCacheScope, lookup_or_insert_with,
};
use crate::chunk::light::{
    LIGHT_CACHE_RADIUS, LightCacheLayout, LightCacheSetupRadius, LightLayer,
    LightSectionEmptinessChange, LightSectionRange, LightWorkWindowGate, LightWorkset,
    PooledPackedLightQueues, build_chunk_light_update_packet_for_sections,
    propagate_block_light_changes_in_cache, propagate_sky_light_changes_in_cache,
};
use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::chunk::simulation_ticket_manager::SimulationLevelChange;
use crate::chunk::{
    Chunk,
    chunk_generation_task::ChunkGenerationTask,
    full_chunk::{BlockRandomPositionGenerator, FullChunkRef},
    status::ChunkStatus,
};
use crate::chunk_saver::ChunkStorage;
use crate::player::chunk_sender::EncodedChunkCache;
use crate::server::mspt_profiler::{MsptCategory, MsptProfiler};
use crate::world::World;
use crate::world::broadcasts::{TickPlayerLookup, send_encoded_to_player_ids};
use crate::world::tick_scheduler::{BlockTick, FluidTick, ScheduledTickRunBatch};
use crate::worldgen::{ChunkGeneratorType, WorldGenContext};
use crate::{entity::Entity, player::Player};

mod generation_readiness;
mod light_update_state;
mod light_updates;
mod persistence;
mod player_tracking;
mod scheduled_ticks;

#[cfg(test)]
use light_update_state::PendingLightUpdates;
use light_update_state::{InFlightLightUpdates, LightUpdateState, PendingChunkLightUpdates};

const GENERATION_THREAD_MULTIPLE: usize = 2;
// Vanilla applies this limit independently to block ticks and fluid ticks.
const MAX_SCHEDULED_TICKS_PER_TICK: usize = 65_536;

/// Lifetime, in ticks, of a thrown ender pearl's chunk ticket (vanilla
/// `TicketType.ENDER_PEARL` timeout). The pearl refreshes it every
/// `ENDER_PEARL_TICKET_TIMEOUT - 1` ticks while it flies.
pub const ENDER_PEARL_TICKET_TIMEOUT: i64 = ENDER_PEARL_TICKET_TIMEOUT_TICKS;

/// Timing information for the game tick portion of chunk map operations.
#[derive(Debug, Default)]
pub struct ChunkMapGameTickTimings {
    /// Timing for the unified loading and simulation chunk-source phase.
    pub scheduling: ChunkMapSchedulingTimings,
    /// Time spent broadcasting block changes.
    pub broadcast_changes: Duration,
    /// Time spent collecting tickable chunks.
    pub collect_tickable: Duration,
    /// Time spent ticking chunks (random ticks, etc.).
    pub tick_chunks: Duration,
    /// Time spent ticking block entities.
    pub tick_block_entities: Duration,
    /// Number of block-ticking chunks.
    pub tickable_count: usize,
    /// Total number of loaded chunks.
    pub total_chunks: usize,
    /// Scoped holder-cache activity across the world game tick.
    pub lookup_cache: GameplayChunkLookupCacheStats,
}

#[derive(Clone)]
struct TickableChunk {
    pos: ChunkPos,
    holder: Arc<ChunkHolder>,
}

/// Immutable views of the chunk sets consumed during a game tick.
///
/// Entries retain the optimized SCC traversal order captured at the last
/// membership-changing lifecycle boundary. This is also Steel's documented
/// final order for the implementation-specific cross-chunk ties that Vanilla
/// derives from its fastutil map state.
#[derive(Default)]
struct TickingChunkSnapshot {
    block: Box<[TickableChunk]>,
    random_chunk_indices: Box<[usize]>,
    entity_indices: Box<[usize]>,
}

struct FinalizedBlockEntityUnload {
    holder: Arc<ChunkHolder>,
    lifecycle_dispatchers: Vec<SharedBlockEntity>,
    positions: Vec<BlockPos>,
}

struct BlockTickBatchGuard<'a> {
    world: &'a World,
    batch: Arc<ScheduledTickRunBatch<BlockRef>>,
}

impl<'a> BlockTickBatchGuard<'a> {
    fn new(world: &'a World, ticks: Vec<BlockTick>) -> Self {
        Self {
            world,
            batch: world.begin_scheduled_block_tick_batch(ticks),
        }
    }

    fn ticks(&self) -> &[BlockTick] {
        self.batch.ticks()
    }

    fn start(&self, index: usize) {
        self.batch.start(index);
    }
}

impl Drop for BlockTickBatchGuard<'_> {
    fn drop(&mut self) {
        self.world.end_scheduled_block_tick_batch(&self.batch);
    }
}

struct FluidTickBatchGuard<'a> {
    world: &'a World,
    batch: Arc<ScheduledTickRunBatch<FluidRef>>,
}

impl<'a> FluidTickBatchGuard<'a> {
    fn new(world: &'a World, ticks: Vec<FluidTick>) -> Self {
        Self {
            world,
            batch: world.begin_scheduled_fluid_tick_batch(ticks),
        }
    }

    fn ticks(&self) -> &[FluidTick] {
        self.batch.ticks()
    }

    fn start(&self, index: usize) {
        self.batch.start(index);
    }
}

impl Drop for FluidTickBatchGuard<'_> {
    fn drop(&mut self) {
        self.world.end_scheduled_fluid_tick_batch(&self.batch);
    }
}

struct TickingReadinessCandidate {
    pos: ChunkPos,
    holder: Arc<ChunkHolder>,
    desired: TickingReadiness,
    target: TickingReadiness,
}

/// One load-level change that can still move a chunk's ticking readiness.
///
/// Only changes that leave the Full band, or that cross a ticking band, are kept,
/// so a view-distance ramp no longer evaluates a readiness candidate per level
/// change. A change inside one ticking band cannot move the desired readiness, and
/// the predicate used to compute the target reads the same band, so falling back to
/// the holder's current level for those positions is exact.
struct TickingReadinessChanger {
    /// Whether the change moves the chunk into another ticking band.
    band_changed: bool,
    /// The holder to drop from the Full-neighborhood index, when the change
    /// leaves the Full band.
    removal: Option<Arc<ChunkHolder>>,
    /// New load level, or `None` when the chunk is being unloaded.
    new_level: Option<ChunkTicketLevel>,
}

#[derive(Default)]
struct ReadinessReconcileResult {
    snapshot_changed: bool,
    post_process_generation: Duration,
    post_process_chunk_count: usize,
    post_process_position_count: usize,
    candidate_count: usize,
}

/// A map of chunks managing their state, loading, and generation.
pub struct ChunkMap {
    /// Map of active chunks.
    pub(crate) chunks: scc::HashMap<ChunkPos, Arc<ChunkHolder>, FxBuildHasher>,
    /// Map of chunks currently being unloaded.
    pub(crate) unloading_chunks: scc::HashMap<ChunkPos, Arc<ChunkHolder>, FxBuildHasher>,
    /// Queue of pending generation tasks.
    pub pending_generation_tasks: SyncMutex<Vec<Arc<ChunkGenerationTask>>>,
    /// Lock-free mirror indicating whether `pending_generation_tasks` may be non-empty.
    has_pending_generation_tasks: AtomicBool,
    /// Tracker for generation, save, and unload tasks.
    pub task_tracker: TaskTracker,
    /// Authoritative ticket storage and loading/simulation propagation.
    scheduling: ChunkSchedulingCoordinator,
    /// Serializes live and startup chunk-phase drivers.
    source_phase_guard: SyncMutex<()>,
    /// Full status completions awaiting lifecycle-boundary reconciliation.
    full_publications: Arc<FullPublicationQueue>,
    /// Incremental radius-1/radius-2 Full-neighborhood state.
    full_neighborhood: SyncMutex<FullNeighborhoodIndex>,
    /// Readiness-driven chunk views published at lifecycle boundaries.
    ticking_chunks: ArcSwap<TickingChunkSnapshot>,
    /// Final-unload callbacks waiting for the serialized lifecycle boundary.
    finalized_block_entity_unloads: SyncMutex<Vec<FinalizedBlockEntityUnload>>,
    /// Lock-free mirror indicating whether `finalized_block_entity_unloads` may be non-empty.
    has_finalized_block_entity_unloads: AtomicBool,
    /// The world generation context.
    pub world_gen_context: Arc<WorldGenContext>,
    /// The thread pool to use for chunk generation (throughput-oriented).
    pub generation_pool: Arc<ThreadPool>,
    /// The thread pool to use for CPU-heavy chunk persistence work.
    chunk_encoding_pool: Arc<ThreadPool>,
    /// Bounded cross-tick cache of encoded `CLevelChunkWithLight` packets.
    encoded_chunk_cache: EncodedChunkCache,
    /// The thread pool to use for chunk ticking (latency-oriented).
    //pub tick_pool: Arc<ThreadPool>,
    /// The runtime to use for chunk tasks.
    pub chunk_runtime: Arc<Runtime>,
    /// Storage backend for chunk saving and loading.
    pub storage: Arc<ChunkStorage>,
    /// Chunk holders with pending block changes to broadcast.
    pub chunks_to_broadcast: SyncMutex<Vec<Arc<ChunkHolder>>>,
    /// Lock-free mirror indicating whether `chunks_to_broadcast` may be non-empty.
    has_chunks_to_broadcast: AtomicBool,
    /// List taken out of `chunks_to_broadcast` by the previous broadcast pass.
    ///
    /// A block-light or flowing-water burst queues hundreds of holders per tick,
    /// so a fresh `Vec` (and its growth) was allocated on the tick thread every
    /// tick. The drained list is kept here and reused, with the swap done under
    /// the queue lock so no two passes ever share one buffer.
    broadcast_scratch: SyncMutex<Vec<Arc<ChunkHolder>>>,
    /// Coalesced light changes and drained-but-not-yet-applied light work.
    light_updates: SyncMutex<LightUpdateState>,
    /// Lock-free mirror indicating whether queued light updates are pending.
    has_pending_light_updates: AtomicBool,
    /// Notifies save barriers when in-flight light propagation state changes.
    light_updates_progress_notify: Notify,
    /// Radius-2 work-window gate for light-engine worksets.
    light_work_window_gate: Arc<LightWorkWindowGate>,
    /// Number of top-level generation tasks currently running.
    running_generation_tasks: AtomicUsize,
    /// Wakes the generation refill loop when pending/running task state changes.
    generation_refill_notify: Notify,
    /// Cancels the generation refill loop without cancelling active generation tasks.
    generation_refill_cancel_token: CancellationToken,
    /// Fast shutdown flag for the generation refill loop.
    generation_refill_stopped: AtomicBool,
    /// Whether the notify-driven refill loop has been started for this map.
    generation_refill_started: AtomicBool,
    /// Persistent vanilla `Level.randValue` LCG state for uniform random block ticks.
    random_tick_lcg: AtomicI32,
    /// Whether `random_tick_lcg` and `weather_rng` have been initialized from world seed.
    random_tick_lcg_seeded: AtomicBool,
    /// Persistent deterministic PRNG state for per-chunk 1/48 precipitation rolls.
    weather_rng: AtomicU64,
    /// Parent cancellation token for all generation tasks.
    /// Child tokens are created per-task; cancelling this cancels everything.
    pub cancel_token: CancellationToken,
}

struct HolderBroadcast {
    light_packet: Option<(Vec<i32>, EncodedPacket)>,
    block_tracking_players: Vec<i32>,
    block_packets: Vec<EncodedPacket>,
    block_entity_positions: Vec<BlockPos>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct GenerationTaskPriority {
    simulation_bucket: u8,
    simulation_level: ChunkTicketLevel,
    load_level: ChunkTicketLevel,
}

impl GenerationTaskPriority {
    const fn for_levels(
        load_level: Option<ChunkTicketLevel>,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> Self {
        let simulation_bucket = if simulation_level.is_some() { 0 } else { 1 };
        Self {
            simulation_bucket,
            simulation_level: match simulation_level {
                Some(level) => level,
                None => ChunkTicketLevel::MAX,
            },
            load_level: match load_level {
                Some(level) => level,
                None => ChunkTicketLevel::MAX,
            },
        }
    }
}

struct RunningGenerationTaskPermit {
    chunk_map: Arc<ChunkMap>,
    task: Arc<ChunkGenerationTask>,
}

impl Drop for RunningGenerationTaskPermit {
    fn drop(&mut self) {
        self.task
            .center_holder()
            .clear_generation_task_if_current(&self.task);
        self.chunk_map
            .running_generation_tasks
            .fetch_sub(1, Ordering::AcqRel);
        self.chunk_map.notify_generation_refill();
    }
}

impl ChunkMap {
    /// Creates a new chunk map with a custom storage backend.
    ///
    /// This allows using different storage implementations (disk, RAM, etc.).
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "chunk-map construction requires its world and scheduling configuration"
    )]
    pub fn new_with_storage(
        chunk_runtime: Arc<Runtime>,
        world: Weak<World>,
        dimension_type: DimensionTypeRef,
        sea_level: i32,
        view_distance: u8,
        simulation_distance: u8,
        storage: Arc<ChunkStorage>,
        generator: Arc<ChunkGeneratorType>,
        generation_pool: Arc<ThreadPool>,
    ) -> Self {
        let chunk_encoding_pool = Arc::clone(&generation_pool);
        Self::new_with_storage_and_ticket_storage(
            chunk_runtime,
            world,
            dimension_type,
            sea_level,
            storage,
            generator,
            generation_pool,
            chunk_encoding_pool,
            view_distance,
            simulation_distance,
            ChunkTicketStorage::new(),
        )
    }

    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "extends ChunkMap::new_with_storage with restored runtime ticket state"
    )]
    pub(crate) fn new_with_storage_and_ticket_storage(
        chunk_runtime: Arc<Runtime>,
        world: Weak<World>,
        dimension_type: DimensionTypeRef,
        sea_level: i32,
        storage: Arc<ChunkStorage>,
        generator: Arc<ChunkGeneratorType>,
        generation_pool: Arc<ThreadPool>,
        chunk_encoding_pool: Arc<ThreadPool>,
        view_distance: u8,
        simulation_distance: u8,
        ticket_storage: ChunkTicketStorage,
    ) -> Self {
        let full_publications = Arc::new(FullPublicationQueue::default());

        Self {
            // RAM/MSPT имба: пре-резерв chunks 2048/unloading 256 — нулевые ре-хеши при варпе/тп/флае.
            chunks: scc::HashMap::with_capacity_and_hasher(2048, FxBuildHasher),
            unloading_chunks: scc::HashMap::with_capacity_and_hasher(256, FxBuildHasher),
            pending_generation_tasks: SyncMutex::new(Vec::with_capacity(32)),
            has_pending_generation_tasks: AtomicBool::new(false),
            task_tracker: TaskTracker::new(),
            scheduling: ChunkSchedulingCoordinator::new(
                ticket_storage,
                view_distance,
                simulation_distance,
            ),
            source_phase_guard: SyncMutex::new(()),
            full_publications,
            full_neighborhood: SyncMutex::new(FullNeighborhoodIndex::default()),
            ticking_chunks: ArcSwap::from_pointee(TickingChunkSnapshot::default()),
            finalized_block_entity_unloads: SyncMutex::new(Vec::new()),
            has_finalized_block_entity_unloads: AtomicBool::new(false),
            world_gen_context: Arc::new(WorldGenContext::new(
                generator,
                world,
                dimension_type.min_y,
                dimension_type.height,
                sea_level,
            )),
            generation_pool,
            chunk_encoding_pool,
            encoded_chunk_cache: EncodedChunkCache::default(),
            chunk_runtime,
            storage,
            chunks_to_broadcast: SyncMutex::new(Vec::new()),
            has_chunks_to_broadcast: AtomicBool::new(false),
            broadcast_scratch: SyncMutex::new(Vec::new()),
            light_updates: SyncMutex::new(LightUpdateState::default()),
            has_pending_light_updates: AtomicBool::new(false),
            light_updates_progress_notify: Notify::new(),
            light_work_window_gate: Arc::new(LightWorkWindowGate::new()),
            running_generation_tasks: AtomicUsize::new(0),
            generation_refill_notify: Notify::new(),
            generation_refill_cancel_token: CancellationToken::new(),
            generation_refill_stopped: AtomicBool::new(false),
            generation_refill_started: AtomicBool::new(false),
            random_tick_lcg: AtomicI32::new(0),
            random_tick_lcg_seeded: AtomicBool::new(false),
            weather_rng: AtomicU64::new(0),
            cancel_token: CancellationToken::new(),
        }
    }

    pub(crate) fn light_work_window_gate(&self) -> Arc<LightWorkWindowGate> {
        Arc::clone(&self.light_work_window_gate)
    }

    /// Starts the notify-driven generation refill loop for this chunk map.
    pub fn start_generation_refill_loop(self: &Arc<Self>) {
        if self.generation_refill_started.swap(true, Ordering::AcqRel) {
            return;
        }

        let chunk_map = Arc::clone(self);
        self.task_tracker.spawn_on(
            async move {
                loop {
                    tokio::select! {
                        () = chunk_map.generation_refill_cancel_token.cancelled() => break,
                        () = chunk_map.generation_refill_notify.notified() => {
                            chunk_map.run_generation_tasks_b();
                        }
                    }
                }
            },
            self.chunk_runtime.handle(),
        );
    }

    /// Stops the generation refill loop and cancels work that has not started.
    /// Active generation tasks are left alone for the task tracker to drain.
    pub fn stop_generation_refill_loop(&self) {
        self.generation_refill_stopped
            .store(true, Ordering::Release);
        self.generation_refill_cancel_token.cancel();
        self.generation_refill_notify.notify_waiters();

        let pending = {
            let mut guard = self.pending_generation_tasks.lock();
            self.has_pending_generation_tasks
                .store(false, Ordering::Release);
            mem::take(&mut *guard)
        };
        for task in pending {
            task.cancel();
            task.center_holder().clear_generation_task_if_current(&task);
        }
    }

    pub(crate) fn notify_generation_refill(&self) {
        if self.has_pending_generation_tasks.load(Ordering::Acquire) {
            self.generation_refill_notify.notify_one();
        }
    }

    fn run_or_notify_generation_refill(&self) {
        if !self.has_pending_generation_tasks.load(Ordering::Acquire) {
            return;
        }
        if self.generation_refill_started.load(Ordering::Acquire) {
            self.notify_generation_refill();
        } else {
            self.run_generation_tasks_b();
        }
    }

    /// Returns whether this chunk map currently has no active/unloading chunks,
    /// queued ticket changes, or pending light/block broadcasts.
    #[must_use]
    pub(crate) fn is_idle(&self) -> bool {
        self.chunks.is_empty()
            && self.unloading_chunks.is_empty()
            && !self.scheduling.has_pending_updates()
            && !self.scheduling.has_timed_tickets()
            && !self.has_pending_light_updates.load(Ordering::Acquire)
            && !self.has_chunks_to_broadcast.load(Ordering::Acquire)
            && !self
                .has_finalized_block_entity_unloads
                .load(Ordering::Acquire)
            && !self.has_pending_generation_tasks.load(Ordering::Acquire)
    }

    /// Executes a function with access to a fully loaded chunk.
    /// Returns `None` if the chunk is not loaded or not at Full status.
    pub fn with_full_chunk<F, R>(&self, pos: ChunkPos, f: F) -> Option<R>
    where
        F: FnOnce(FullChunkRef<'_>) -> R,
    {
        let holder = self.lookup_active_holder(pos)?;
        if holder.is_status_disallowed(ChunkStatus::Full) {
            return None;
        }
        holder.try_full_chunk().map(f)
    }

    /// Returns the active holder for a fully loaded chunk.
    pub(crate) fn active_full_chunk_holder(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        let holder = self.lookup_active_holder(pos)?;
        if holder.is_status_disallowed(ChunkStatus::Full)
            || holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return None;
        }
        Some(holder)
    }

    /// Returns vanilla's `LevelChunk.getFullStatus()` for a loaded chunk.
    ///
    /// `None` when no chunk is loaded there at all, which callers treat like
    /// vanilla's `!(chunk instanceof LevelChunk)`.
    #[must_use]
    pub fn full_chunk_status(&self, pos: ChunkPos) -> Option<FullChunkStatus> {
        self.active_full_chunk_holder(pos)
            .map(|holder| full_status(holder.simulation_level()))
    }

    /// Inserts a non-simulated holder into an empty gameplay view for worldgen benchmarks.
    ///
    /// Runtime lifecycle code must use ticket-driven insertion. Benchmark holders
    /// cannot enter a ticking snapshot, so bulk fixture construction needs no rebuild.
    #[doc(hidden)]
    #[cfg(feature = "benchmark-support")]
    pub fn insert_benchmark_chunk_holder(&self, pos: ChunkPos, holder: Arc<ChunkHolder>) {
        assert!(holder.simulation_level().is_none());
        assert!(self.ticking_chunks.load().block.is_empty());
        let _ = self.chunks.insert_sync(pos, holder);
    }

    #[inline]
    fn lookup_active_holder(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        lookup_or_insert_with(self, pos, || {
            self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder))
        })
    }

    /// Returns whether an active full chunk is currently block ticking.
    #[must_use]
    pub(crate) fn is_block_ticking_full_chunk_loaded(&self, pos: ChunkPos) -> bool {
        self.lookup_active_holder(pos).is_some_and(|holder| {
            is_block_ticking(holder.load_level())
                && holder.ticking_readiness_snapshot().is_block_ticking()
        })
    }

    /// Returns whether the chunk is in block simulation range with confirmed r1 readiness.
    #[must_use]
    pub fn is_block_ticking_full_chunk_simulated(&self, pos: ChunkPos) -> bool {
        self.lookup_active_holder(pos).is_some_and(|holder| {
            is_block_ticking(holder.simulation_level())
                && holder.ticking_readiness_snapshot().is_block_ticking()
        })
    }

    /// Executes a function with access to a chunk at the requested generation status or later.
    /// Returns `None` if the chunk is not loaded or has not reached the requested status.
    pub(crate) fn with_chunk_at_status<F, R>(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        f: F,
    ) -> Option<R>
    where
        F: FnOnce(&Chunk) -> R,
    {
        let chunk_holder = self.lookup_active_holder(pos)?;
        // Holders retain completed higher-status data for saving and quick revival. Gameplay
        // lookups must still honor the currently permitted generation status.
        if chunk_holder.is_status_disallowed(status) {
            return None;
        }
        let chunk = chunk_holder.try_chunk(status)?;
        Some(f(chunk))
    }

    #[cfg(test)]
    pub(crate) fn queue_test_player_ticket_add(
        &self,
        pos: ChunkPos,
        player_id: uuid::Uuid,
    ) -> ChunkTicketReceipt {
        self.scheduling
            .queue_player_ticket_operation(PlayerTicketOperation::Add { pos, player_id })
    }

    #[cfg(test)]
    pub(crate) fn queue_test_player_ticket_remove(
        &self,
        pos: ChunkPos,
        player_id: uuid::Uuid,
    ) -> ChunkTicketReceipt {
        self.scheduling
            .queue_player_ticket_operation(PlayerTicketOperation::Remove { pos, player_id })
    }

    pub(crate) fn acquire_chunk_request_leases(
        &self,
        positions: &[ChunkPos],
        ticket_level: ChunkTicketLevel,
    ) -> Option<ChunkTicketReceipt> {
        self.scheduling
            .acquire_chunk_request_leases(positions.iter().copied(), ticket_level)
    }

    pub(crate) fn release_chunk_request_leases(
        &self,
        positions: &[ChunkPos],
        ticket_level: ChunkTicketLevel,
    ) -> Option<ChunkTicketReceipt> {
        self.scheduling
            .release_chunk_request_leases(positions.iter().copied(), ticket_level)
    }

    pub(crate) fn is_ticket_receipt_committed(&self, receipt: ChunkTicketReceipt) -> bool {
        self.scheduling.is_receipt_committed(receipt)
    }

    /// Drives startup scheduling until a full square is ready, runs `f`, then
    /// removes the temporary ticket.
    pub(crate) async fn with_full_chunks_in_radius<F, R>(
        self: &Arc<Self>,
        center: ChunkPos,
        radius: u8,
        f: F,
    ) -> Option<R>
    where
        F: FnOnce() -> R,
    {
        let ticket_level = ChunkTicketLevel::for_full_chunk_radius(radius);
        let lease = ChunkRequestLease::new(Arc::clone(self), Box::new([center]), ticket_level);
        let Some(ticket_receipt) = lease.submission_receipt else {
            unreachable!("one chunk request lease must produce a receipt");
        };
        let radius = i32::from(radius);

        loop {
            self.advance_scheduling();
            if self.is_ticket_receipt_committed(ticket_receipt)
                && self.full_square_is_ready(center, radius)
            {
                break;
            }

            if self.cancel_token.is_cancelled() {
                drop(lease);
                self.advance_scheduling();
                return None;
            }

            sleep(Duration::from_millis(10)).await;
        }

        let result = f();
        drop(lease);
        self.advance_scheduling();

        Some(result)
    }

    /// Adds or refreshes vanilla's post-portal chunk ticket.
    pub(crate) fn place_portal_ticket(&self, ticket_position: BlockPos) {
        let center = ChunkPos::from_block_pos(ticket_position);
        self.scheduling.add_or_refresh_portal_ticket(center);
    }

    /// Vanilla `EnderDragonFight.tick`'s
    /// `addTicketWithRadius(TicketType.DRAGON, new ChunkPos(0, 0), 9)`.
    pub(crate) fn add_dragon_ticket(&self) {
        self.scheduling
            .add_or_refresh_dragon_ticket(ChunkPos::new(0, 0));
    }

    /// Vanilla `EnderDragonFight.tick`'s
    /// `removeTicketWithRadius(TicketType.DRAGON, new ChunkPos(0, 0), 9)`, used
    /// once the fight has no players left.
    pub(crate) fn remove_dragon_ticket(&self) {
        self.scheduling.remove_dragon_ticket(ChunkPos::new(0, 0));
    }

    /// Advances eligible timed chunk tickets by one server tick.
    pub(crate) fn tick_timed_tickets(&self) {
        if !self.scheduling.has_timed_tickets() {
            return;
        }
        let expirations = self.eligible_timed_ticket_expirations();
        if expirations.is_empty() {
            return;
        }
        self.scheduling.tick_timed_tickets(&expirations);
    }

    fn eligible_timed_ticket_expirations(&self) -> Vec<TimedTicketExpiration> {
        // Holder readiness is checked without holding the ticket-ingress lock.
        let mut expirations = self.scheduling.timed_ticket_expirations();
        expirations.retain(|expiration| {
            expiration.can_expire_if_unloaded() || self.can_timed_ticket_expire(expiration.pos())
        });
        expirations
    }

    pub(crate) fn persistent_chunk_tickets(&self) -> PersistentChunkTickets {
        self.scheduling.persistent_chunk_tickets()
    }

    fn can_timed_ticket_expire(&self, pos: ChunkPos) -> bool {
        self.chunks
            .read_sync(&pos, |_, holder| holder.is_ready_for_saving())
            .unwrap_or(true)
    }

    fn full_square_is_ready(&self, center: ChunkPos, radius: i32) -> bool {
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let pos = ChunkPos::new(center.0.x + dx, center.0.y + dz);
                let Some(holder) = self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder))
                else {
                    return false;
                };
                if holder.try_chunk(ChunkStatus::Full).is_none() {
                    return false;
                }
            }
        }
        true
    }

    /// Returns the world's bounded cross-tick encoded chunk packet cache.
    #[must_use]
    pub(crate) const fn encoded_chunk_cache(&self) -> &EncodedChunkCache {
        &self.encoded_chunk_cache
    }

    /// Broadcasts pending block changes and completed light changes to nearby players.
    pub fn broadcast_changed_chunks(&self) {
        self.propagate_queued_light_changes();

        if !self.has_chunks_to_broadcast.load(Ordering::Acquire) {
            return;
        }

        let mut holders = {
            let mut guard = self.chunks_to_broadcast.lock();
            self.has_chunks_to_broadcast.store(false, Ordering::Release);
            if guard.is_empty() {
                return;
            }
            // Hand the queue the buffer the previous pass returned: a light or
            // flowing-water burst queues hundreds of holders per tick, and the
            // queue no longer re-grows from zero every time.
            let mut scratch = self.broadcast_scratch.lock();
            mem::replace(&mut *guard, mem::take(&mut *scratch))
        };

        self.broadcast_taken_holders(&holders);

        holders.clear();
        *self.broadcast_scratch.lock() = holders;
    }

    /// Encodes and sends the changes of the holders drained by the broadcast pass.
    fn broadcast_taken_holders(&self, holders: &[Arc<ChunkHolder>]) {
        let world = self.world_gen_context.world();
        let player_lookup = TickPlayerLookup::from_players(&world.players);
        if player_lookup.is_empty() {
            for holder in holders {
                holder.clear_broadcast_queued();
                let _ = holder.take_changed_light_sections();
                let _ = holder.take_changed_blocks();
            }
            return;
        }

        // Encode independent per-chunk light and block delta packets in parallel
        // across `chunk_encoding_pool` when a burst dirties multiple chunks (e.g.
        // TNT chains, flowing water waves, or piston/redstone contraptions).
        let broadcasts: Vec<HolderBroadcast> =
            if holders.len() >= 4 && self.chunk_encoding_pool.current_num_threads() > 1 {
                self.chunk_encoding_pool.install(|| {
                    holders
                        .par_iter()
                        .filter_map(|holder| Self::encode_holder_broadcast(holder, &world))
                        .collect()
                })
            } else {
                holders
                    .iter()
                    .filter_map(|holder| Self::encode_holder_broadcast(holder, &world))
                    .collect()
            };

        for broadcast in broadcasts {
            if let Some((recipients, encoded)) = broadcast.light_packet {
                send_encoded_to_player_ids(&player_lookup, &recipients, None, encoded);
            }
            for encoded in broadcast.block_packets {
                send_encoded_to_player_ids(
                    &player_lookup,
                    &broadcast.block_tracking_players,
                    None,
                    encoded,
                );
            }
            for block_pos in broadcast.block_entity_positions {
                world.broadcast_block_entity_if_needed(block_pos);
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "block and light packet construction share the same holder drain"
    )]
    fn encode_holder_broadcast(holder: &ChunkHolder, world: &World) -> Option<HolderBroadcast> {
        let chunk_pos = holder.get_pos();
        // Vanilla publishes block changes independently of unfinished light propagation.
        let has_skylight = world.dimension_type.has_skylight;
        let min_y = holder.min_y();
        holder.clear_broadcast_queued();

        let light_changes = holder.take_changed_light_sections();
        let changes_by_section = holder.take_changed_blocks();
        let has_publishable_light_changes =
            !light_changes.block.is_empty() || (has_skylight && !light_changes.sky.is_empty());

        if !has_publishable_light_changes && changes_by_section.is_empty() {
            return None;
        }

        let mut light_packet = None;
        if has_publishable_light_changes && let Some(chunk) = holder.try_chunk(ChunkStatus::Full) {
            let tracking_players = world.get_light_packet_tracking_players(chunk_pos);
            if !tracking_players.is_empty() {
                let light_data = {
                    let light = chunk.light();
                    let sky_sections = if has_skylight {
                        light_changes.sky.as_slice()
                    } else {
                        &[]
                    };
                    build_chunk_light_update_packet_for_sections(
                        chunk_pos,
                        &light,
                        has_skylight,
                        sky_sections,
                        &light_changes.block,
                    )
                };
                let capacity_hint = light_data
                    .sky_updates
                    .len()
                    .saturating_add(light_data.block_updates.len())
                    .saturating_mul(2048)
                    .saturating_add(128);
                let packet = CLightUpdate {
                    x: chunk_pos.0.x,
                    z: chunk_pos.0.y,
                    light_data,
                };

                match EncodedPacket::from_bare_with_capacity(
                    packet,
                    capacity_hint,
                    world.compression,
                    ConnectionProtocol::Play,
                ) {
                    Ok(encoded) => {
                        light_packet = Some((tracking_players, encoded));
                    }
                    Err(_) => {
                        log::warn!("Failed to encode light update packet");
                    }
                }
            }
        }

        if changes_by_section.is_empty() {
            return light_packet.map(|light_packet| HolderBroadcast {
                light_packet: Some(light_packet),
                block_tracking_players: Vec::new(),
                block_packets: Vec::new(),
                block_entity_positions: Vec::new(),
            });
        }

        // Get players whose client already has the base chunk packet.
        let block_tracking_players = world.get_packet_tracking_players(chunk_pos);
        if block_tracking_players.is_empty() {
            return light_packet.map(|light_packet| HolderBroadcast {
                light_packet: Some(light_packet),
                block_tracking_players: Vec::new(),
                block_packets: Vec::new(),
                block_entity_positions: Vec::new(),
            });
        }

        let full_chunk = holder.try_full_chunk();
        let may_have_block_entities =
            full_chunk.is_none_or(|chunk| !chunk.common().block_entities.is_empty());

        let mut block_packets = Vec::with_capacity(changes_by_section.len());
        let mut block_entity_positions = Vec::new();

        for (section_index, changed_positions) in changes_by_section {
            let section_y = min_y / 16 + section_index as i32;
            let section_pos = SectionPos::new(chunk_pos.0.x, section_y, chunk_pos.0.y);
            let section = full_chunk
                .as_ref()
                .and_then(|chunk| chunk.sections().sections.get(section_index));

            if changed_positions.len() == 1 {
                let Some(&packed) = changed_positions.iter().next() else {
                    continue;
                };
                let block_pos = section_pos.relative_to_block_pos(packed);
                let block_state = section.map_or_else(
                    || world.get_block_state(block_pos),
                    |sec| {
                        sec.read().states().get(
                            (block_pos.0.x & 15) as usize,
                            (block_pos.0.y & 15) as usize,
                            (block_pos.0.z & 15) as usize,
                        )
                    },
                );

                tracing::trace!(
                    ?block_pos,
                    ?block_state,
                    player_count = block_tracking_players.len(),
                    "Broadcasting single block update"
                );

                let update_packet = CBlockUpdate {
                    pos: block_pos,
                    block_state,
                };

                let Ok(encoded) = EncodedPacket::from_bare(
                    update_packet,
                    world.compression,
                    ConnectionProtocol::Play,
                ) else {
                    log::warn!("Failed to encode block update packet");
                    continue;
                };
                block_packets.push(encoded);
                if may_have_block_entities {
                    block_entity_positions.push(block_pos);
                }
            } else {
                let changes: Vec<BlockChange> = if let Some(sec) = section {
                    let guard = sec.read();
                    let states = guard.states();
                    changed_positions
                        .iter()
                        .map(|&packed| {
                            let block_pos = section_pos.relative_to_block_pos(packed);
                            let block_state = states.get(
                                (block_pos.0.x & 15) as usize,
                                (block_pos.0.y & 15) as usize,
                                (block_pos.0.z & 15) as usize,
                            );
                            BlockChange {
                                pos: packed,
                                block_state,
                            }
                        })
                        .collect()
                } else {
                    changed_positions
                        .iter()
                        .map(|&packed| {
                            let block_pos = section_pos.relative_to_block_pos(packed);
                            let block_state = world.get_block_state(block_pos);
                            BlockChange {
                                pos: packed,
                                block_state,
                            }
                        })
                        .collect()
                };

                tracing::trace!(
                    change_count = changes.len(),
                    ?section_pos,
                    player_count = block_tracking_players.len(),
                    "Broadcasting section block updates"
                );

                let capacity_hint = changes.len().saturating_mul(6).saturating_add(16);
                let packet = CSectionBlocksUpdate {
                    section_pos,
                    changes,
                };

                let Ok(encoded) = EncodedPacket::from_bare_with_capacity(
                    packet,
                    capacity_hint,
                    world.compression,
                    ConnectionProtocol::Play,
                ) else {
                    log::warn!("Failed to encode section block update packet");
                    continue;
                };
                block_packets.push(encoded);
                if may_have_block_entities {
                    for &packed in &changed_positions {
                        block_entity_positions.push(section_pos.relative_to_block_pos(packed));
                    }
                }
            }
        }

        if light_packet.is_none() && block_packets.is_empty() && block_entity_positions.is_empty() {
            return None;
        }

        Some(HolderBroadcast {
            light_packet,
            block_tracking_players,
            block_packets,
            block_entity_positions,
        })
    }

    /// Returns the number of currently tracked chunk holders in this map.
    #[must_use]
    pub fn loaded_chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Processes chunk updates, ticks chunks, and executes ready scheduled ticks.
    ///
    /// # Arguments
    /// * `world` - The world reference (needed for executing scheduled tick callbacks)
    /// Game tick: scheduled ticks, the unified chunk-source phase, random ticks,
    /// broadcasts, and unload handoff. Generation and persistence work remain async.
    #[expect(
        clippy::too_many_lines,
        reason = "chunk map game tick orchestrates vanilla phases and records per-phase MSPT metrics"
    )]
    #[instrument(level = "trace", skip(self, world), name = "chunk_map_game_tick")]
    pub fn tick_game(
        self: &Arc<Self>,
        world: &Arc<World>,
        tick_count: u64,
        random_tick_speed: u32,
        runs_normally: bool,
    ) -> ChunkMapGameTickTimings {
        let _source_phase_guard = self.source_phase_guard.lock();
        let mut timings = ChunkMapGameTickTimings::default();
        let profiler = world.mspt_profiler();
        let world_tag = world.profiler_world_tag();

        if tick_count.is_multiple_of(100) {
            tracing::debug!(
                chunks = self.chunks.len(),
                unloading = self.unloading_chunks.len(),
                "Chunk map status"
            );
        }

        if runs_normally {
            let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(self);
            let _span = tracing::trace_span!("collect_tickable").entered();
            let start = Instant::now();
            let tickable_chunks = self.ticking_chunks.load();
            timings.collect_tickable = start.elapsed();
            if !tickable_chunks.block.is_empty() {
                let _span = tracing::trace_span!(
                    "scheduled_ticks",
                    block_ticking_count = tickable_chunks.block.len(),
                    total_chunks = self.chunks.len()
                )
                .entered();
                let start = Instant::now();
                // Block and fluid collection share the same post-`tick_time`
                // timestamp even though block callbacks run between the phases.
                let current_tick = world.game_time();
                let block_collect_start = profiler.as_ref().map(|_| Instant::now());
                let ready_block_ticks =
                    Self::collect_scheduled_block_ticks(world, &tickable_chunks, current_tick);
                let block_tick_count = ready_block_ticks.len() as u64;
                if let (Some(prof), Some(t0)) = (profiler.as_deref(), block_collect_start) {
                    prof.record_world_span(
                        MsptCategory::Chunk,
                        world_tag,
                        "chunk.collect_scheduled_blocks",
                        t0.elapsed(),
                        1,
                        "steel-core/src/world/tick_scheduler/scheduler.rs",
                        "Optimize sparse scheduled-block head scan when many chunks are ticking.",
                    );
                }
                let block_exec_start = profiler.as_ref().map(|_| Instant::now());
                Self::execute_scheduled_block_ticks(world, ready_block_ticks);
                if let (Some(prof), Some(t0)) = (profiler.as_deref(), block_exec_start)
                    && block_tick_count > 0
                {
                    prof.record_world_span(
                        MsptCategory::Chunk,
                        world_tag,
                        "chunk.exec_scheduled_blocks_total",
                        t0.elapsed(),
                        block_tick_count,
                        "steel-core/src/chunk/chunk_map/scheduled_ticks.rs",
                        "Inspect scheduled_block:<block> entries for redstone/gravity hotspots.",
                    );
                }

                let fluid_collect_start = profiler.as_ref().map(|_| Instant::now());
                let ready_fluid_ticks =
                    Self::collect_scheduled_fluid_ticks(world, &tickable_chunks, current_tick);
                let fluid_tick_count = ready_fluid_ticks.len() as u64;
                if let (Some(prof), Some(t0)) = (profiler.as_deref(), fluid_collect_start) {
                    prof.record_world_span(
                        MsptCategory::Chunk,
                        world_tag,
                        "chunk.collect_scheduled_fluids",
                        t0.elapsed(),
                        1,
                        "steel-core/src/world/tick_scheduler/scheduler.rs",
                        "Optimize sparse scheduled-fluid head scan.",
                    );
                }
                let fluid_exec_start = profiler.as_ref().map(|_| Instant::now());
                Self::execute_scheduled_fluid_ticks(world, ready_fluid_ticks);
                if let (Some(prof), Some(t0)) = (profiler.as_deref(), fluid_exec_start)
                    && fluid_tick_count > 0
                {
                    prof.record_world_span(
                        MsptCategory::Chunk,
                        world_tag,
                        "chunk.exec_scheduled_fluids_total",
                        t0.elapsed(),
                        fluid_tick_count,
                        "steel-core/src/chunk/chunk_map/scheduled_ticks.rs",
                        "Inspect scheduled_fluid:<fluid> entries for flowing water/lava hotspots.",
                    );
                }
                timings.tick_chunks += start.elapsed();
            }
            timings.lookup_cache.merge(lookup_cache_scope.finish());
        }

        // Vanilla purges stale tickets only during normal level ticks, then
        // propagates simulation and loading levels together in ServerChunkCache::tick.
        if runs_normally {
            let tt_start = profiler.as_ref().map(|_| Instant::now());
            self.tick_timed_tickets();
            if let (Some(prof), Some(t0)) = (profiler.as_deref(), tt_start) {
                prof.record_world_span(
                    MsptCategory::Chunk,
                    world_tag,
                    "chunk.timed_tickets",
                    t0.elapsed(),
                    1,
                    "steel-core/src/chunk/chunk_ticket_storage.rs",
                    "Skip timed ticket lock/scan when no timed tickets exist.",
                );
            }
        }
        timings.scheduling = self.run_chunk_source_updates();
        if let Some(prof) = profiler.as_deref() {
            Self::record_scheduling_timings(prof, world_tag, &timings.scheduling);
        }

        {
            let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(self);
            let _span = tracing::trace_span!("collect_tickable").entered();
            let start = Instant::now();
            let tickable_chunks = self.ticking_chunks.load();
            timings.collect_tickable += start.elapsed();
            timings.total_chunks = self.chunks.len();
            timings.tickable_count = tickable_chunks.block.len();

            if runs_normally && random_tick_speed > 0 && !tickable_chunks.block.is_empty() {
                let _span = tracing::trace_span!(
                    "random_chunk_ticks",
                    block_ticking_count = tickable_chunks.block.len(),
                    total_chunks = timings.total_chunks
                )
                .entered();
                let start = Instant::now();
                // Vanilla parity: persist `Level.randValue` across ticks (initialized once
                // from the world seed for determinism) instead of re-seeding linearly per tick,
                // which starves upper-bit Y coordinates in `BlockRandomPositionGenerator`.
                self.ensure_random_tick_rng_seeded(world.seed());
                let mut random_positions = BlockRandomPositionGenerator::from_seed(
                    self.random_tick_lcg.load(Ordering::Relaxed),
                );
                let mut weather_state = self.weather_rng.load(Ordering::Relaxed);
                let can_have_weather = world.can_have_weather();
                let mut precip_dur = Duration::ZERO;
                let mut precip_calls = 0u64;
                let mut random_dur = Duration::ZERO;
                let mut random_chunk_calls = 0u64;
                let activation = world.activation_snapshot();
                for &index in &tickable_chunks.random_chunk_indices {
                    // Vanilla random chunk ticks use the entity-ticking range but only
                    // require the same confirmed block-ticking chunk used by scheduled ticks.
                    let tickable_chunk = &tickable_chunks.block[index];
                    if !activation.should_tick_chunk_random(tickable_chunk.pos, tick_count) {
                        continue;
                    }
                    if let Some(chunk) = tickable_chunk.holder.try_full_chunk() {
                        // Precipitation samples the column height once per chunk with
                        // vanilla's 1/48 chance (`Level.random.nextInt(48) == 0`),
                        // independently of `random_tick_speed` and section block bits.
                        if can_have_weather && Self::next_weather_roll(&mut weather_state) {
                            let p_start = profiler.as_ref().map(|_| Instant::now());
                            let (x, _, z) = random_positions.next_local();
                            let pos = tickable_chunk.pos;
                            world.tick_precipitation_column(
                                pos.0.x * 16 + x as i32,
                                pos.0.y * 16 + z as i32,
                            );
                            if let Some(t0) = p_start {
                                precip_dur += t0.elapsed();
                                precip_calls += 1;
                            }
                        }
                        // The random-tick index is already published by the chunk's own
                        // section holder, so the snapshot does not keep a second `Arc` of
                        // it. Reading it here costs one pointer dereference and avoids an
                        // `Arc` per entry on every rebuild.
                        let has_random_ticks = !chunk.sections().random_tick_sections().is_empty();
                        if has_random_ticks {
                            let r_start = profiler.as_ref().map(|_| Instant::now());
                            chunk.tick_random_blocks(
                                world,
                                random_tick_speed,
                                &mut random_positions,
                            );
                            if let Some(t0) = r_start {
                                random_dur += t0.elapsed();
                                random_chunk_calls += 1;
                            }
                        }
                    }
                }
                self.random_tick_lcg
                    .store(random_positions.state(), Ordering::Relaxed);
                self.weather_rng.store(weather_state, Ordering::Relaxed);
                timings.tick_chunks += start.elapsed();
                if let Some(prof) = profiler.as_deref() {
                    if precip_calls > 0 {
                        prof.record_world_span(
                            MsptCategory::Chunk,
                            world_tag,
                            "chunk.precipitation",
                            precip_dur,
                            precip_calls,
                            "steel-core/src/world/mod.rs (World::tick_precipitation_column)",
                            "Short-circuit weather precipitation when not raining and biomes are warm.",
                        );
                    }
                    if random_chunk_calls > 0 {
                        prof.record_world_span(
                            MsptCategory::Chunk,
                            world_tag,
                            "chunk.random_ticks",
                            random_dur,
                            random_chunk_calls,
                            "steel-core/src/chunk/full_chunk/mod.rs (FullChunk::tick_random_blocks)",
                            "Optimize random-tick block dispatch, section lock acquisition, and light checks.",
                        );
                    }
                }
            }
            timings.lookup_cache.merge(lookup_cache_scope.finish());
        }

        {
            let _span = tracing::trace_span!("broadcast_changes").entered();
            let start = Instant::now();
            self.broadcast_changed_chunks();
            timings.broadcast_changes = start.elapsed();
            if let Some(prof) = profiler.as_deref() {
                prof.record_world_span(
                    MsptCategory::Chunk,
                    world_tag,
                    "chunk.broadcast_changes",
                    timings.broadcast_changes,
                    1,
                    "steel-core/src/chunk/chunk_map/mod.rs (ChunkMap::broadcast_changed_chunks)",
                    "Avoid iterating clean chunks or re-encoding unchanged sections.",
                );
            }
        }

        {
            let _span = tracing::trace_span!("process_unloads").entered();
            let start = Instant::now();
            self.process_unloads();
            timings.scheduling.process_unloads = start.elapsed();
            if let Some(prof) = profiler.as_deref() {
                prof.record_world_span(
                    MsptCategory::Chunk,
                    world_tag,
                    "chunk.process_unloads",
                    timings.scheduling.process_unloads,
                    1,
                    "steel-core/src/chunk/chunk_map/mod.rs (ChunkMap::process_unloads)",
                    "Keep unload queue lock-free when empty.",
                );
            }
        }

        timings
    }

    fn record_scheduling_timings(
        prof: &MsptProfiler,
        world_tag: &Arc<str>,
        scheduling: &ChunkMapSchedulingTimings,
    ) {
        let rows: [(&'static str, Duration, &'static str, &'static str); 11] = [
            (
                "chunk.ticket_updates",
                scheduling.ticket_updates,
                "steel-core/src/chunk/chunk_scheduler.rs (run_all_updates)",
                "Skip full ticket propagation when no source ticket mutations occurred.",
            ),
            (
                "chunk.block_entity_unloads",
                scheduling.block_entity_unloads,
                "steel-core/src/chunk/chunk_map/mod.rs (finish_block_entity_unloads)",
                "Short-circuit when no chunk holders are pending unload.",
            ),
            (
                "chunk.readiness_demotions",
                scheduling.readiness_demotions,
                "steel-core/src/chunk/chunk_map/mod.rs (run_chunk_source_updates)",
                "Avoid full neighborhood scans when load_changes is empty.",
            ),
            (
                "chunk.lifecycle_commit",
                scheduling.lifecycle_commit,
                "steel-core/src/chunk/chunk_map/mod.rs (run_chunk_source_updates)",
                "Keep lifecycle commits batched only for changed chunks.",
            ),
            (
                "chunk.readiness_reconcile",
                scheduling.readiness_reconcile,
                "steel-core/src/chunk/chunk_map/generation_readiness.rs",
                "Optimize neighborhood readiness lookup and candidate deduplication.",
            ),
            (
                "chunk.post_process_generation",
                scheduling.post_process_generation,
                "steel-core/src/chunk/chunk_map/generation_readiness.rs",
                "Spread heavy post-processing spikes across ticks if max_ms spikes.",
            ),
            (
                "chunk.ticking_snapshot_rebuild",
                scheduling.ticking_snapshot_rebuild,
                "steel-core/src/chunk/chunk_map/mod.rs (rebuild_ticking_snapshot)",
                "Only rebuild ticking snapshot on actual membership changes.",
            ),
            (
                "chunk.ticking_snapshot_build",
                scheduling.ticking_snapshot_build,
                "steel-core/src/chunk/chunk_map/generation_readiness.rs",
                "Walk the chunk map into the new ticking slice.",
            ),
            (
                "chunk.ticking_snapshot_scheduler",
                scheduling.ticking_snapshot_scheduler,
                "steel-core/src/world/tick_scheduler/scheduler.rs (reconcile_active_chunks)",
                "Rebuild the active scheduled-tick index for the new slice.",
            ),
            (
                "chunk.schedule_generation",
                scheduling.schedule_generation,
                "steel-core/src/chunk/chunk_map/mod.rs (schedule_generation)",
                "Avoid scanning already-full holders when scheduling generation.",
            ),
            (
                "chunk.run_generation",
                scheduling.run_generation,
                "steel-core/src/chunk/chunk_map/mod.rs (run_generation)",
                "Avoid mutex contention on generation task queue.",
            ),
        ];
        for (name, dur, loc, hint) in rows {
            if !dur.is_zero() {
                prof.record_world_span(MsptCategory::Chunk, world_tag, name, dur, 1, loc, hint);
            }
        }
    }

    fn ensure_random_tick_rng_seeded(&self, world_seed: i64) {
        if self.random_tick_lcg_seeded.swap(true, Ordering::AcqRel) {
            return;
        }
        self.random_tick_lcg
            .store(world_seed as i32, Ordering::Relaxed);
        let mixed = (world_seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let initial_weather = mixed ^ 0xA076_1D64_78BD_642F;
        self.weather_rng.store(
            if initial_weather == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                initial_weather
            },
            Ordering::Relaxed,
        );
    }

    const fn next_weather_roll(state: &mut u64) -> bool {
        *state ^= *state >> 12;
        *state ^= *state << 25;
        *state ^= *state >> 27;
        let roll = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (roll >> 32).is_multiple_of(48)
    }

    /// Runs the chunk-source phase outside a live game tick.
    ///
    /// # Calling constraint
    ///
    /// This startup, pregeneration, and test helper must not overlap
    /// [`Self::tick_game`]. Live worlds run the same work from `tick_game`.
    #[instrument(level = "trace", skip(self), name = "advance_chunk_scheduling")]
    pub(crate) fn advance_scheduling(self: &Arc<Self>) -> ChunkMapSchedulingTimings {
        let _source_phase_guard = self.source_phase_guard.lock();
        let mut timings = self.run_chunk_source_updates();
        let start = Instant::now();
        self.process_unloads();
        timings.process_unloads = start.elapsed();
        timings
    }

    /// Flint entry point for [`Self::advance_scheduling`].
    ///
    /// Exposed only with the `test-framework` feature; the same calling constraint applies.
    #[cfg(feature = "test-framework")]
    pub fn flint_advance_scheduling(self: &Arc<Self>) -> ChunkMapSchedulingTimings {
        self.advance_scheduling()
    }

    fn apply_simulation_changes(&self, changes: &[SimulationLevelChange]) -> bool {
        let world = self.world_gen_context.world();
        let mut snapshot_changed = false;
        for change in changes {
            let Some(holder) = self
                .chunks
                .read_sync(&change.pos, |_, holder| Arc::clone(holder))
            else {
                continue;
            };
            let previous_level = holder.simulation_level();
            if previous_level == change.new_level {
                continue;
            }

            let readiness = holder.ticking_readiness_snapshot().readiness();
            let previous_visibility = holder.entity_visibility();
            holder.set_simulation_level(change.new_level);
            let previous_membership = Self::ticking_snapshot_membership(readiness, previous_level);
            let current_membership = Self::ticking_snapshot_membership(readiness, change.new_level);
            snapshot_changed |= previous_membership != current_membership;
            let new_visibility = holder.entity_visibility();
            if previous_visibility != new_visibility
                && holder.try_chunk(ChunkStatus::Empty).is_some()
            {
                world.update_entity_chunk_visibility(change.pos, new_visibility);
            }
        }
        snapshot_changed
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the ordered chunk-source commit is kept together so its Vanilla phase guarantees stay auditable"
    )]
    fn run_chunk_source_updates(self: &Arc<Self>) -> ChunkMapSchedulingTimings {
        // Gameplay caches retain misses as well as holders, so their scopes must
        // end before active-map membership changes, as in Vanilla's clearCache.
        debug_assert!(!GameplayChunkLookupCacheScope::is_active_for(self));
        let mut timings = ChunkMapSchedulingTimings::default();
        let mut batch = {
            let _span = tracing::trace_span!("ticket_updates").entered();
            let start = Instant::now();
            let world = self.world_gen_context.world();
            let batch = self
                .scheduling
                .run_all_updates(world.view_distance, world.simulation_distance);
            timings.ticket_updates = start.elapsed();
            batch
        };

        {
            let _span = tracing::trace_span!("block_entity_unloads").entered();
            let start = Instant::now();
            // Finalized old holders leave the block-entity world before a new holder at
            // the same position can be committed and activated below.
            self.finish_block_entity_unloads();
            timings.block_entity_unloads = start.elapsed();
        }

        let simulation_snapshot_changed = self.apply_simulation_changes(&batch.simulation_changes);

        // Which signal asked for a rebuild, attributed in the MSPT rows below.
        let trigger_simulation = simulation_snapshot_changed;
        let mut trigger_demotions = false;
        let mut trigger_readiness = false;

        let (changed_positions, mut rebuild_ticking_snapshot, rebuild_readiness) = {
            let _span = tracing::trace_span!("readiness_demotions").entered();
            let start = Instant::now();
            let changed_positions = batch
                .load_changes
                .iter()
                .map(|change| change.pos)
                .collect::<Vec<_>>();
            let mut rebuild_ticking_snapshot = simulation_snapshot_changed;
            let rebuild_readiness = match self
                .prepare_ticking_readiness_demotions(&batch.load_changes)
            {
                Ok(changed) => {
                    rebuild_ticking_snapshot |= changed;
                    trigger_demotions |= changed;
                    false
                }
                Err(error) => {
                    tracing::error!(
                        ?error,
                        "Full-neighborhood index invariant failed before lifecycle commit; rebuilding after the commit"
                    );
                    self.clear_all_ticking_readiness();
                    *self.full_neighborhood.lock() = FullNeighborhoodIndex::default();
                    trigger_demotions = true;
                    true
                }
            };
            timings.readiness_demotions = start.elapsed();
            (
                changed_positions,
                rebuild_ticking_snapshot,
                rebuild_readiness,
            )
        };

        let holders_to_schedule = {
            let _span = tracing::trace_span!("lifecycle_commit").entered();
            let start = Instant::now();
            let holders: Vec<(Arc<ChunkHolder>, ChunkTicketLevel)> = batch
                .load_changes
                .drain(..)
                .filter_map(|change| {
                    self.update_chunk_level(change.pos, change.new_level)
                        .zip(change.new_level)
                })
                .collect();
            timings.lifecycle_commit = start.elapsed();
            holders
        };

        let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(self);
        let readiness_result = {
            let _span = tracing::trace_span!("readiness_reconcile").entered();
            let start = Instant::now();
            let result = if rebuild_readiness {
                rebuild_ticking_snapshot = true;
                trigger_readiness = true;
                match self.rebuild_ticking_readiness() {
                    Ok(result) => result,
                    Err(error) => self.recover_ticking_readiness_index(error),
                }
            } else {
                match self.reconcile_ticking_readiness_measured(&changed_positions) {
                    Ok(result) => {
                        rebuild_ticking_snapshot |= result.snapshot_changed;
                        trigger_readiness |= result.snapshot_changed;
                        result
                    }
                    Err(error) => {
                        rebuild_ticking_snapshot = true;
                        trigger_readiness = true;
                        self.recover_ticking_readiness_index(error)
                    }
                }
            };
            timings.readiness_reconcile = start.elapsed();
            result
        };
        timings.lookup_cache = lookup_cache_scope.finish();
        timings.post_process_generation = readiness_result.post_process_generation;
        timings.post_process_chunk_count = readiness_result.post_process_chunk_count;
        timings.post_process_position_count = readiness_result.post_process_position_count;
        timings.readiness_candidate_count = readiness_result.candidate_count;

        if rebuild_ticking_snapshot {
            let _span = tracing::trace_span!("ticking_snapshot_rebuild").entered();
            let start = Instant::now();
            let rebuild = self.rebuild_ticking_chunk_snapshot();
            timings.rebuilt_ticking_chunk_count = rebuild.chunk_count;
            timings.ticking_snapshot_rebuild = start.elapsed();
            timings.ticking_snapshot_build = rebuild.build;
            timings.ticking_snapshot_scheduler = rebuild.scheduler;
            let world = self.world_gen_context.world();
            if let Some(prof) = world.mspt_profiler() {
                let world_tag = world.profiler_world_tag();
                for (name, fired) in [
                    ("chunk.rebuild_trigger.simulation", trigger_simulation),
                    ("chunk.rebuild_trigger.demotions", trigger_demotions),
                    ("chunk.rebuild_trigger.readiness", trigger_readiness),
                ] {
                    if fired {
                        prof.record_world_span(
                            MsptCategory::Chunk,
                            world_tag,
                            name,
                            Duration::from_nanos(1),
                            1,
                            "steel-core/src/chunk/chunk_map/mod.rs (run_chunk_source_updates)",
                            "Attribution counter for ticking snapshot rebuilds; duration is \
                             synthetic, read the calls/t column.",
                        );
                    }
                }
            }
        }

        {
            let _span = tracing::trace_span!("schedule_generation").entered();
            let start = Instant::now();
            if holders_to_schedule.len() >= 2 {
                let mut holder_cache = FxHashMap::with_capacity_and_hasher(
                    holders_to_schedule.len().saturating_mul(2),
                    FxBuildHasher,
                );
                for (holder, _) in &holders_to_schedule {
                    holder_cache.insert(holder.get_pos(), Arc::clone(holder));
                }
                let mut newly_scheduled = Vec::with_capacity(holders_to_schedule.len());
                for (holder, level) in &holders_to_schedule {
                    let Some(status) = generation_status(Some(*level)) else {
                        continue;
                    };
                    holder.schedule_chunk_generation_task_batched(
                        status,
                        self,
                        &mut holder_cache,
                        &mut newly_scheduled,
                    );
                }
                timings.scheduled_count = newly_scheduled.len();
                if !newly_scheduled.is_empty() {
                    let mut pending = self.pending_generation_tasks.lock();
                    pending.extend(newly_scheduled);
                    self.has_pending_generation_tasks
                        .store(true, Ordering::Release);
                }
            } else {
                timings.scheduled_count = holders_to_schedule
                    .iter()
                    .filter(|(holder, level)| {
                        let Some(status) = generation_status(Some(*level)) else {
                            return false;
                        };
                        holder.schedule_chunk_generation_task_b(status, self)
                    })
                    .count();
            }
            timings.schedule_generation = start.elapsed();
        }

        {
            let _span = tracing::trace_span!("run_generation").entered();
            let start = Instant::now();
            self.run_or_notify_generation_refill();
            timings.run_generation = start.elapsed();
        }

        self.scheduling.publish_committed(batch.through_receipt);
        self.scheduling.recycle_update_batch(batch);
        timings
    }

    /// Returns full chunks whose simulation level currently allows entity ticks.
    pub fn tickable_full_chunk_positions(&self) -> Vec<ChunkPos> {
        let snapshot = self.ticking_chunks.load();
        snapshot
            .entity_indices
            .iter()
            .map(|&index| snapshot.block[index].pos)
            .collect()
    }

    /// Picks a random entity-ticking full chunk without materializing the list.
    ///
    /// The natural spawner asks once per category per player, so the previous
    /// `tickable_full_chunk_positions().get(random)` shape allocated a fresh
    /// `Vec` on every attempt — up to `categories * players` allocations per
    /// 400-tick pass.
    pub fn random_entity_ticking_chunk(&self, random_index: usize) -> Option<ChunkPos> {
        let snapshot = self.ticking_chunks.load();
        if snapshot.entity_indices.is_empty() {
            return None;
        }
        let index = snapshot.entity_indices[random_index % snapshot.entity_indices.len()];
        Some(snapshot.block[index].pos)
    }

    /// Number of chunks whose simulation level currently allows entity ticks.
    #[must_use]
    pub fn entity_ticking_chunk_count(&self) -> usize {
        self.ticking_chunks.load().entity_indices.len()
    }

    /// Returns whether the chunk is full and currently allows entity ticks.
    pub fn is_entity_ticking_full_chunk_loaded(&self, pos: ChunkPos) -> bool {
        self.chunks
            .read_sync(&pos, |_, holder| holder.entity_visibility().is_ticking())
            .unwrap_or(false)
    }

    /// Captures the live state for an exact block-entity owner in an eligible holder.
    ///
    /// Holder data remains the outermost guard; the Full chunk view then acquires section
    /// and storage reads in the same order as block-state writers.
    pub(crate) fn block_entity_tick_state_if_owned(
        &self,
        holder: &Arc<ChunkHolder>,
        pos: BlockPos,
        expected: &SharedBlockEntity,
    ) -> Option<BlockStateId> {
        let chunk_pos = ChunkPos::from_block_pos(pos);
        let active = self
            .chunks
            .read_sync(&chunk_pos, |_, current| Arc::ptr_eq(current, holder))
            .unwrap_or(false);
        if !active
            || !is_block_ticking(holder.simulation_level())
            || !holder.ticking_readiness_snapshot().is_block_ticking()
        {
            return None;
        }

        holder
            .try_full_chunk()?
            .block_entity_tick_state_if_owned(pos, expected)
    }

    /// Re-selects one ticker from the live state without retaining a component lock
    /// across behavior selection or manager registration.
    pub(crate) fn reconcile_block_entity_ticker(&self, holder: &Arc<ChunkHolder>, pos: BlockPos) {
        let world = self.world_gen_context.world();
        let chunk_pos = ChunkPos::from_block_pos(pos);
        let active = self
            .chunks
            .read_sync(&chunk_pos, |_, current| Arc::ptr_eq(current, holder))
            .unwrap_or(false);
        if !active {
            world.block_entity_tickers().remove(holder, pos);
            return;
        }

        let target = {
            let Some(chunk) = holder.try_full_chunk() else {
                world.block_entity_tickers().remove(holder, pos);
                return;
            };
            chunk.block_entity_tick_target(pos)
        };
        let Some((state, block_entity)) = target else {
            world.block_entity_tickers().remove(holder, pos);
            return;
        };
        if block_entity.is_removed() {
            world.block_entity_tickers().remove(holder, pos);
            return;
        }

        let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
        let ticker = behavior.get_block_entity_ticker(&world, state, block_entity.get_type());
        let ticker = ticker.filter(|ticker| {
            let valid = ticker.accepts(block_entity.get_type());
            if !valid {
                tracing::error!(
                    block = %state.get_block().key,
                    block_entity_type = %block_entity.get_type().key,
                    ?pos,
                    "Block behavior returned a ticker for the wrong block-entity type"
                );
            }
            valid
        });
        world
            .block_entity_tickers()
            .reconcile(holder, block_entity, ticker);
    }

    pub(crate) fn activate_block_entities<'a>(
        &self,
        holders: impl IntoIterator<Item = &'a Arc<ChunkHolder>>,
    ) {
        for holder in holders {
            if !holder.load_level().is_some_and(is_full)
                || !self
                    .chunks
                    .read_sync(&holder.get_pos(), |_, active| Arc::ptr_eq(active, holder))
                    .unwrap_or(false)
                || !holder.is_full_status_initialized()
                || holder.published_status() != Some(ChunkStatus::Full)
            {
                continue;
            }
            let batch = {
                let Some(chunk) = holder.try_full_chunk() else {
                    continue;
                };
                chunk.prepare_block_entity_activation(holder)
            };
            let Some(batch) = batch else {
                continue;
            };
            for block_entity in batch.lifecycle_dispatchers {
                block_entity.dispatch_lifecycle_events();
            }
            for pos in batch.positions {
                {
                    let Some(chunk) = holder.try_full_chunk() else {
                        break;
                    };
                    chunk.reconcile_block_entity_game_event_listener(pos);
                }
                self.reconcile_block_entity_ticker(holder, pos);
            }
        }
    }

    fn finish_block_entity_unloads(&self) {
        if !self
            .has_finalized_block_entity_unloads
            .load(Ordering::Acquire)
        {
            return;
        }
        let finalized = {
            let mut guard = self.finalized_block_entity_unloads.lock();
            self.has_finalized_block_entity_unloads
                .store(false, Ordering::Release);
            mem::take(&mut *guard)
        };
        if finalized.is_empty() {
            return;
        }

        let world = self.world_gen_context.world();
        for mut unload in finalized {
            let mut lifecycle_dispatchers = unload
                .holder
                .try_full_chunk()
                .map_or_default(|chunk| chunk.deactivate_block_entities(&unload.holder));
            world
                .block_entity_tickers()
                .remove_positions(&unload.holder, &unload.positions);
            lifecycle_dispatchers.append(&mut unload.lifecycle_dispatchers);
            for block_entity in lifecycle_dispatchers {
                block_entity.dispatch_lifecycle_events();
            }
        }
    }

    /// Places (or refreshes) the timeout ticket that keeps a thrown ender pearl's
    /// chunk loaded and ticking while it flies.
    ///
    /// Mirrors vanilla `ServerPlayer.placeEnderPearlTicket` →
    /// `chunkSource.addTicketWithRadius(ENDER_PEARL, chunk, 2)`. Re-placing the
    /// same ticket resets its countdown rather than stacking duplicates.
    pub fn place_ender_pearl_ticket(&self, chunk: ChunkPos) {
        self.scheduling.add_or_refresh_ender_pearl_ticket(chunk);
    }

    /// Force-loads `chunk`, keeping it generated and ticked with or without a
    /// player nearby. The ticket is persistent, so it survives a restart the
    /// same way vanilla's `/forceload` does.
    pub fn force_load(&self, chunk: ChunkPos) {
        self.scheduling.add_forced_ticket(chunk);
    }

    /// Returns whether `chunk` is force-loaded.
    #[must_use]
    pub fn is_force_loaded(&self, chunk: ChunkPos) -> bool {
        self.scheduling.is_forced(chunk)
    }

    /// The number of force-loaded chunks in this dimension.
    #[must_use]
    pub fn forced_chunk_count(&self) -> usize {
        self.scheduling.forced_count()
    }

    /// Stops force-loading `chunk`. Returns whether it was force-loaded.
    pub fn remove_force_load(&self, chunk: ChunkPos) -> bool {
        self.scheduling.remove_forced_ticket(chunk)
    }

    /// Returns whether any ticket keeps this dimension active.
    ///
    /// Consulted by the idle-dimension check so a dimension with only
    /// force-loaded chunks or a portal ticket keeps ticking without players.
    pub fn dimension_kept_active(&self) -> bool {
        self.scheduling.dimension_kept_active()
    }
}

#[cfg(test)]
mod tests;
