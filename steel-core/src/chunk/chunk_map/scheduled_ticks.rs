use std::time::Instant;

use rustc_hash::{FxBuildHasher, FxHashMap};

use super::{
    Arc, BLOCK_BEHAVIORS, BlockStateExt, BlockTick, BlockTickBatchGuard, ChunkMap, ChunkStatus,
    FLUID_BEHAVIORS, FluidTick, FluidTickBatchGuard, MAX_SCHEDULED_TICKS_PER_TICK,
    TickingChunkSnapshot, World,
};
use crate::chunk::gameplay_chunk_lookup_cache::LocalFullChunkHolderCache;
use crate::server::mspt_profiler::{BatchAccum, MsptCategory};

impl ChunkMap {
    /// Collects this tick's block batch from sparse live-container heads.
    pub(super) fn collect_scheduled_block_ticks(
        world: &World,
        tickable_chunks: &TickingChunkSnapshot,
        current_tick: i64,
    ) -> Vec<BlockTick> {
        let collected =
            world.begin_scheduled_tick_phase(current_tick, MAX_SCHEDULED_TICKS_PER_TICK);
        for index in collected.changed_containers {
            let tickable = &tickable_chunks.block[index];
            let Some(chunk) = tickable.holder.try_chunk(ChunkStatus::Full) else {
                panic!("published ticking snapshot lost a Full chunk");
            };
            chunk.mark_dirty();
        }

        collected.ticks
    }

    /// Collects this tick's fluid batch after block callbacks have run.
    pub(super) fn collect_scheduled_fluid_ticks(
        world: &World,
        tickable_chunks: &TickingChunkSnapshot,
        current_tick: i64,
    ) -> Vec<FluidTick> {
        let collected =
            world.collect_scheduled_fluid_tick_batch(current_tick, MAX_SCHEDULED_TICKS_PER_TICK);
        for index in collected.changed_containers {
            let tickable = &tickable_chunks.block[index];
            let Some(chunk) = tickable.holder.try_chunk(ChunkStatus::Full) else {
                panic!("published ticking snapshot lost a Full chunk");
            };
            chunk.mark_dirty();
        }
        collected.ticks
    }

    /// Executes ready scheduled block ticks in their collected order.
    pub(super) fn execute_scheduled_block_ticks(
        world: &Arc<World>,
        ready_block_ticks: Vec<BlockTick>,
    ) {
        if !ready_block_ticks.is_empty() {
            let profiler = world.mspt_profiler();
            let mut batch_prof: Option<FxHashMap<&'static str, BatchAccum>> = profiler
                .as_ref()
                .map(|_| FxHashMap::with_capacity_and_hasher(16, FxBuildHasher));
            let batch = BlockTickBatchGuard::new(world, ready_block_ticks);
            let block_behaviors = &*BLOCK_BEHAVIORS;
            
            // Optimization: Only create chunk cache if there are multiple ticks
            // that might benefit from it (same chunk). For single ticks or ticks
            // in different chunks, the cache adds overhead.
            let mut chunk_cache = if batch.ticks().len() > 1 {
                Some(LocalFullChunkHolderCache::new())
            } else {
                None
            };
            
            for (index, tick) in batch.ticks().iter().enumerate() {
                batch.start(index);
                let state = if let Some(cache) = chunk_cache.as_mut() {
                    world.get_block_state_with_local_holder_cache(tick.pos, cache)
                } else {
                    world.get_block_state(tick.pos)
                };
                if state.get_block() != tick.tick_type {
                    continue;
                }
                let tick_start = batch_prof.as_ref().map(|_| Instant::now());
                block_behaviors
                    .get_behavior(tick.tick_type)
                    .tick(state, world, tick.pos);
                if let (Some(map), Some(start)) = (batch_prof.as_mut(), tick_start) {
                    let name: &'static str = &tick.tick_type.key.path;
                    map.entry(name).or_default().add(start.elapsed());
                }
            }
            if let (Some(prof), Some(map)) = (profiler.as_deref(), batch_prof.as_ref()) {
                prof.record_batch(
                    MsptCategory::ScheduledBlock,
                    world.profiler_world_tag(),
                    "scheduled_block:",
                    "steel-core/src/chunk/chunk_map/scheduled_ticks.rs (execute_scheduled_block_ticks)",
                    "Optimize hot redstone/gravity/observer scheduled block tick callbacks.",
                    map,
                );
            }
        }
    }

    /// Executes ready scheduled fluid ticks in their collected order.
    pub(super) fn execute_scheduled_fluid_ticks(
        world: &Arc<World>,
        ready_fluid_ticks: Vec<FluidTick>,
    ) {
        if !ready_fluid_ticks.is_empty() {
            let profiler = world.mspt_profiler();
            let mut batch_prof: Option<FxHashMap<&'static str, BatchAccum>> = profiler
                .as_ref()
                .map(|_| FxHashMap::with_capacity_and_hasher(4, FxBuildHasher));
            let batch = FluidTickBatchGuard::new(world, ready_fluid_ticks);
            let fluid_behaviors = &*FLUID_BEHAVIORS;
            
            // Optimization: Only create chunk cache if there are multiple ticks
            // that might benefit from it (same chunk). For single ticks or ticks
            // in different chunks, the cache adds overhead.
            let mut chunk_cache = if batch.ticks().len() > 1 {
                Some(LocalFullChunkHolderCache::new())
            } else {
                None
            };
            
            for (index, tick) in batch.ticks().iter().enumerate() {
                batch.start(index);
                let state = if let Some(cache) = chunk_cache.as_mut() {
                    world.get_block_state_with_local_holder_cache(tick.pos, cache)
                } else {
                    world.get_block_state(tick.pos)
                };
                let fluid_state = state.get_fluid_state();

                // Only execute if the fluid at this location still matches the scheduled tick
                if fluid_state.fluid_id != tick.tick_type {
                    continue;
                }

                let tick_start = batch_prof.as_ref().map(|_| Instant::now());
                fluid_behaviors.get_behavior(tick.tick_type).tick(
                    world,
                    tick.pos,
                    state,
                    fluid_state,
                );
                if let (Some(map), Some(start)) = (batch_prof.as_mut(), tick_start) {
                    let name: &'static str = &tick.tick_type.key.path;
                    map.entry(name).or_default().add(start.elapsed());
                }
            }
            if let (Some(prof), Some(map)) = (profiler.as_deref(), batch_prof.as_ref()) {
                prof.record_batch(
                    MsptCategory::ScheduledFluid,
                    world.profiler_world_tag(),
                    "scheduled_fluid:",
                    "steel-core/src/chunk/chunk_map/scheduled_ticks.rs (execute_scheduled_fluid_ticks)",
                    "Optimize flowing water/lava slope search and block-state lookups.",
                    map,
                );
            }
        }
    }
}
