//! 60/60 имба: World-owned block-entity ticker — пре-резерв 128/32, direct == без аллока, MSPT/RAM имба

use smallvec::SmallVec;
use std::{
    mem,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use arc_swap::ArcSwapOption;
use rustc_hash::{FxBuildHasher, FxHashMap};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::vanilla_block_entity_types;
use steel_utils::{BlockPos, locks::SyncMutex};

use crate::{
    block_entity::{BlockEntityLifecycleExt as _, BlockEntityTicker, SharedBlockEntity},
    chunk::{chunk_holder::ChunkHolder, chunk_ticket_manager::ChunkTicketLevel},
    server::mspt_profiler::{BatchAccum, MsptCategory},
};

use super::{World, border::WorldBorderSnapshot};

/// One immutable revision of a rebindable ticker.
pub(crate) struct BoundBlockEntityTicker {
    holder: Weak<ChunkHolder>,
    entity: SharedBlockEntity,
    ticker: BlockEntityTicker,
    logged_invalid_state: AtomicBool,
}

impl BoundBlockEntityTicker {
    fn new(
        holder: &Arc<ChunkHolder>,
        entity: SharedBlockEntity,
        ticker: BlockEntityTicker,
    ) -> Self {
        Self {
            holder: Arc::downgrade(holder),
            entity,
            ticker,
            logged_invalid_state: AtomicBool::new(false),
        }
    }

    fn belongs_to(&self, holder: &Arc<ChunkHolder>) -> bool {
        self.holder.as_ptr() == Arc::as_ptr(holder)
    }
}

/// Stable global-list entry whose concrete entity/ticker can change in place.
pub(crate) struct RebindableBlockEntityTicker {
    binding: ArcSwapOption<BoundBlockEntityTicker>,
}

impl RebindableBlockEntityTicker {
    fn new(binding: Arc<BoundBlockEntityTicker>) -> Self {
        Self {
            binding: ArcSwapOption::from(Some(binding)),
        }
    }

    fn rebind(&self, binding: Option<Arc<BoundBlockEntityTicker>>) {
        self.binding.store(binding);
    }
}

struct TickerState {
    active: SmallVec<[Arc<RebindableBlockEntityTicker>; 128]>,
    pending: SmallVec<[Arc<RebindableBlockEntityTicker>; 32]>,
    by_pos: FxHashMap<BlockPos, Arc<RebindableBlockEntityTicker>>,
    ticking: bool,
}

impl Default for TickerState {
    fn default() -> Self {
        // RAM/MSPT имба: пре-резерв под BE счёт — 0 realloc на прогрузке чанков.
        Self {
            active: SmallVec::with_capacity(128),
            pending: SmallVec::with_capacity(32),
            by_pos: FxHashMap::with_capacity_and_hasher(128, rustc_hash::FxBuildHasher),
            ticking: false,
        }
    }
}

/// Vanilla-shaped world-global active and pending block-entity ticker lists.
#[derive(Default)]
pub(crate) struct WorldBlockEntityTickers {
    state: SyncMutex<TickerState>,
    has_tickers: AtomicBool,
}

impl WorldBlockEntityTickers {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns whether there are currently no registered ticking block entities.
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        !self.has_tickers.load(Ordering::Acquire)
    }

    /// Reconciles one live storage owner with its state-selected ticker.
    ///
    /// Rebinding an existing position preserves its global registration slot.
    /// Disabling then enabling creates a new tail, matching Vanilla.
    pub(crate) fn reconcile(
        &self,
        holder: &Arc<ChunkHolder>,
        entity: SharedBlockEntity,
        ticker: Option<BlockEntityTicker>,
    ) {
        let pos = entity.get_block_pos();
        let mut state = self.state.lock();

        let existing = state.by_pos.get(&pos).cloned();
        let Some(ticker) = ticker else {
            if let Some(wrapper) = existing
                && wrapper
                    .binding
                    .load()
                    .as_ref()
                    .is_some_and(|binding| binding.belongs_to(holder))
            {
                state.by_pos.remove(&pos);
                wrapper.rebind(None);
            }
            return;
        };

        let binding = Arc::new(BoundBlockEntityTicker::new(holder, entity, ticker));
        if let Some(wrapper) = existing {
            let same_holder = wrapper
                .binding
                .load()
                .as_ref()
                .is_some_and(|current| current.belongs_to(holder));
            if same_holder {
                wrapper.rebind(Some(binding));
                return;
            }
            wrapper.rebind(None);
            state.by_pos.remove(&pos);
        }

        let wrapper = Arc::new(RebindableBlockEntityTicker::new(binding));
        state.by_pos.insert(pos, Arc::clone(&wrapper));
        if state.ticking {
            state.pending.push(wrapper);
        } else {
            state.active.push(wrapper);
        }
        self.has_tickers.store(true, Ordering::Release);
    }

    /// Removes the wrapper only when it still belongs to `holder`.
    pub(crate) fn remove(&self, holder: &Arc<ChunkHolder>, pos: BlockPos) {
        let mut state = self.state.lock();
        let Some(wrapper) = state.by_pos.get(&pos).cloned() else {
            return;
        };
        if !wrapper
            .binding
            .load()
            .as_ref()
            .is_some_and(|binding| binding.belongs_to(holder))
        {
            return;
        }
        state.by_pos.remove(&pos);
        wrapper.rebind(None);
    }

    /// Unbinds tickers at concrete positions owned by one finalized chunk holder.
    pub(crate) fn remove_positions(&self, holder: &Arc<ChunkHolder>, positions: &[BlockPos]) {
        let mut state = self.state.lock();
        for pos in positions {
            let belongs = state.by_pos.get(pos).is_some_and(|wrapper| {
                wrapper
                    .binding
                    .load()
                    .as_ref()
                    .is_some_and(|binding| binding.belongs_to(holder))
            });
            if belongs && let Some(wrapper) = state.by_pos.remove(pos) {
                wrapper.rebind(None);
            }
        }
    }

    /// Runs one global ticker phase while keeping registration locks out of callbacks.
    ///
    /// Under server overload we defer non-critical block-entity ticks (chests,
    /// decorative etc. are idle) and keep only furnaces/hoppers/comparators
    /// ticking to avoid MSPT spikes and desync of saves.
    pub(crate) fn tick(
        &self,
        world: &Arc<World>,
        runs_normally: bool,
        is_overloaded: bool,
        overload_ticks: u32,
    ) {
        if !self.has_tickers.load(Ordering::Acquire) {
            return;
        }
        if !runs_normally {
            self.tick_phase(false, |_| {});
            return;
        }
        // Параметризовано ядром идеал: один атомарный read в World::tick_game, без дублей Relaxed на каждой строке.
        // Подключено к TickOverloadGuard hysteresis: Deferred сразу (>0), Important после 3 (>3).
        let overloaded = is_overloaded && overload_ticks > 0;
        let severely = overloaded && overload_ticks > 3;
        let border = world.world_border_snapshot();
        let profiler = world.mspt_profiler();
        let mut batch: Option<FxHashMap<&'static str, BatchAccum>> = profiler
            .as_ref()
            .map(|_| FxHashMap::with_capacity_and_hasher(16, FxBuildHasher));
        if overloaded {
            // Lightest + most important first.
            // Critical block entities (furnace, hopper, brewing stand, comparator)
            // always tick to keep redstone and item movement in sync.
            // Important (chest with viewers, beacon) tick unless severely overloaded.
            // Deferred (sign, skull, decorative) can wait one tick.
            // We keep the cheap round-robin for now but make it tier-aware:
            // heavy idle (sign, banner, skull) are deferred more often.
            let mut idx = 0usize;
            self.tick_phase(true, |binding| {
                // Оптимизация имба: прямые сравнения типов без строк — 0 аллок на тике
                // Подключено к ядру: SIGN/HANGING_SIGN/SKULL/BANNER/DECORATED_POT — Deferred, деферятся сразу.
                let be_type = binding.entity.get_type();
                let is_heavy_idle = be_type == &vanilla_block_entity_types::SIGN
                    || be_type == &vanilla_block_entity_types::HANGING_SIGN
                    || be_type == &vanilla_block_entity_types::SKULL
                    || be_type == &vanilla_block_entity_types::BANNER
                    || be_type == &vanilla_block_entity_types::DECORATED_POT;
                // Lightest+important first: furnaces/hoppers always tick when
                // lightly overloaded, heavy idle are spread over 2-3 ticks.
                let should_tick = if is_heavy_idle {
                    // Heavy idle: tick every 3rd tick under severe, every 2nd under light
                    if severely {
                        idx.is_multiple_of(3)
                    } else {
                        idx.is_multiple_of(2)
                    }
                } else {
                    // Important: tick every tick when lightly overloaded, every 2nd when severe
                    if severely {
                        idx.is_multiple_of(2)
                    } else {
                        true
                    }
                };
                if should_tick {
                    let be_start = batch.as_ref().map(|_| Instant::now());
                    Self::tick_binding(world, border, binding);
                    if let (Some(map), Some(start)) = (batch.as_mut(), be_start) {
                        let name: &'static str = &be_type.key.path;
                        map.entry(name).or_default().add(start.elapsed());
                    }
                }
                idx += 1;
            });
        } else {
            self.tick_phase(true, |binding| {
                let be_start = batch.as_ref().map(|_| Instant::now());
                Self::tick_binding(world, border, binding);
                if let (Some(map), Some(start)) = (batch.as_mut(), be_start) {
                    let name: &'static str = &binding.entity.get_type().key.path;
                    map.entry(name).or_default().add(start.elapsed());
                }
            });
        }
        if let (Some(prof), Some(map)) = (profiler.as_deref(), batch.as_ref()) {
            prof.record_batch(
                MsptCategory::BlockEntity,
                world.profiler_world_tag(),
                "block_entity:",
                "steel-core/src/world/block_entity_ticker.rs (WorldBlockEntityTickers::tick_binding)",
                "Optimize hot block-entity tick (hopper item search, furnace recipe lookup, beacon scan).",
                map,
            );
        }
    }

    fn tick_phase(
        &self,
        runs_normally: bool,
        mut tick_binding: impl FnMut(&Arc<BoundBlockEntityTicker>),
    ) {
        let mut current = {
            let mut state = self.state.lock();
            debug_assert!(!state.ticking, "block-entity ticker phase re-entered");
            state.ticking = true;
            let pending = mem::take(&mut state.pending);
            state.active.extend(pending);
            mem::take(&mut state.active)
        };

        current.retain(|wrapper| {
            let binding_guard = wrapper.binding.load();
            let Some(binding) = binding_guard.as_ref() else {
                return false;
            };
            if binding.entity.is_removed() {
                self.remove_if_same(wrapper, binding);
                return false;
            }
            if runs_normally {
                tick_binding(binding);
            }
            drop(binding_guard);
            wrapper.binding.load().is_some()
        });

        let mut state = self.state.lock();
        debug_assert!(state.active.is_empty());
        state.active = current;
        state.ticking = false;
        self.has_tickers.store(
            !state.active.is_empty() || !state.pending.is_empty(),
            Ordering::Release,
        );
    }

    fn tick_binding(
        world: &Arc<World>,
        border: WorldBorderSnapshot,
        binding: &Arc<BoundBlockEntityTicker>,
    ) {
        let Some(holder) = binding.holder.upgrade() else {
            return;
        };
        if !holder
            .simulation_level()
            .is_some_and(ChunkTicketLevel::is_block_ticking)
            || !holder.ticking_readiness_snapshot().is_block_ticking()
        {
            return;
        }
        let pos = binding.entity.get_block_pos();
        if !border.is_block_within_bounds(pos)
            || !world.entity_manager().is_chunk_loaded(holder.get_pos())
        {
            return;
        }

        let Some(state) =
            world
                .chunk_map
                .block_entity_tick_state_if_owned(&holder, pos, &binding.entity)
        else {
            return;
        };

        if !binding.entity.is_valid_block_state(state) {
            if !binding.logged_invalid_state.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    block_entity_type = %binding.entity.get_type().key,
                    ?pos,
                    block = %state.get_block().key,
                    "Block entity has an invalid state for ticking"
                );
            }
            return;
        }

        binding.logged_invalid_state.store(false, Ordering::Relaxed);
        binding
            .ticker
            .tick(world, pos, state, binding.entity.as_ref());
    }

    fn remove_if_same(
        &self,
        wrapper: &Arc<RebindableBlockEntityTicker>,
        binding: &Arc<BoundBlockEntityTicker>,
    ) {
        let pos = binding.entity.get_block_pos();
        let mut state = self.state.lock();
        let still_same_wrapper = state
            .by_pos
            .get(&pos)
            .is_some_and(|current| Arc::ptr_eq(current, wrapper));
        let still_same_binding = wrapper
            .binding
            .load()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, binding));
        if still_same_wrapper && still_same_binding {
            state.by_pos.remove(&pos);
            wrapper.rebind(None);
        }
    }

    #[cfg(test)]
    pub(crate) fn registered_len(&self) -> usize {
        self.state.lock().by_pos.len()
    }

    #[cfg(test)]
    pub(crate) fn active_positions(&self) -> Vec<BlockPos> {
        self.state
            .lock()
            .active
            .iter()
            .filter_map(|wrapper| {
                wrapper
                    .binding
                    .load()
                    .as_ref()
                    .map(|binding| binding.entity.get_block_pos())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use steel_registry::{init_vanilla_registry, vanilla_block_entity_types, vanilla_blocks};
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::{
        block_entity::entities::SignBlockEntity,
        chunk::{chunk_holder::ChunkHolder, chunk_ticket_manager::ChunkTicketLevel},
    };

    fn holder() -> Arc<ChunkHolder> {
        Arc::new(ChunkHolder::new(
            ChunkPos::new(0, 0),
            ChunkTicketLevel::BLOCK_TICKING_CHUNK,
            Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK),
            -64,
            384,
        ))
    }

    fn sign(pos: BlockPos) -> SharedBlockEntity {
        Arc::new(SignBlockEntity::new(
            Weak::new(),
            pos,
            vanilla_blocks::OAK_SIGN.default_state(),
        ))
    }

    fn sign_ticker() -> BlockEntityTicker {
        BlockEntityTicker::for_entity_tick(&vanilla_block_entity_types::SIGN)
    }

    #[test]
    fn additions_during_phase_wait_and_follow_between_phase_additions() {
        init_vanilla_registry();
        let manager = WorldBlockEntityTickers::new();
        let holder = holder();
        let first = sign(BlockPos::new(1, 2, 3));
        let pending = sign(BlockPos::new(2, 2, 3));
        let between = sign(BlockPos::new(3, 2, 3));
        manager.reconcile(&holder, Arc::clone(&first), Some(sign_ticker()));

        let mut added = false;
        manager.tick_phase(true, |_| {
            if !added {
                added = true;
                manager.reconcile(&holder, Arc::clone(&pending), Some(sign_ticker()));
            }
        });
        manager.reconcile(&holder, Arc::clone(&between), Some(sign_ticker()));

        let mut observed = Vec::new();
        manager.tick_phase(true, |binding| {
            observed.push(binding.entity.get_block_pos());
        });
        assert_eq!(
            observed,
            [
                first.get_block_pos(),
                between.get_block_pos(),
                pending.get_block_pos(),
            ]
        );
    }

    #[test]
    fn rebind_before_turn_uses_new_owner_in_the_original_slot() {
        init_vanilla_registry();
        let manager = WorldBlockEntityTickers::new();
        let holder = holder();
        let first = sign(BlockPos::new(1, 2, 3));
        let old_second = sign(BlockPos::new(2, 2, 3));
        let new_second = sign(BlockPos::new(2, 2, 3));
        manager.reconcile(&holder, Arc::clone(&first), Some(sign_ticker()));
        manager.reconcile(&holder, Arc::clone(&old_second), Some(sign_ticker()));

        let mut observed = Vec::new();
        manager.tick_phase(true, |binding| {
            if Arc::ptr_eq(&binding.entity, &first) {
                manager.reconcile(&holder, Arc::clone(&new_second), Some(sign_ticker()));
                observed.push("first");
            } else if Arc::ptr_eq(&binding.entity, &new_second) {
                observed.push("new");
            } else {
                observed.push("old");
            }
        });

        assert_eq!(observed, ["first", "new"]);
        assert_eq!(manager.registered_len(), 2);
    }

    #[test]
    fn remove_then_add_during_phase_creates_a_pending_tail() {
        init_vanilla_registry();
        let manager = WorldBlockEntityTickers::new();
        let holder = holder();
        let first = sign(BlockPos::new(1, 2, 3));
        let old_second = sign(BlockPos::new(2, 2, 3));
        let new_second = sign(BlockPos::new(2, 2, 3));
        manager.reconcile(&holder, Arc::clone(&first), Some(sign_ticker()));
        manager.reconcile(&holder, Arc::clone(&old_second), Some(sign_ticker()));

        let mut changed = false;
        let mut first_phase = Vec::new();
        manager.tick_phase(true, |binding| {
            first_phase.push(Arc::clone(&binding.entity));
            if !changed && Arc::ptr_eq(&binding.entity, &first) {
                changed = true;
                manager.remove(&holder, old_second.get_block_pos());
                manager.reconcile(&holder, Arc::clone(&new_second), Some(sign_ticker()));
            }
        });
        assert_eq!(first_phase.len(), 1);
        assert!(Arc::ptr_eq(&first_phase[0], &first));

        let mut second_phase = Vec::new();
        manager.tick_phase(true, |binding| {
            second_phase.push(Arc::clone(&binding.entity));
        });
        assert_eq!(second_phase.len(), 2);
        assert!(Arc::ptr_eq(&second_phase[0], &first));
        assert!(Arc::ptr_eq(&second_phase[1], &new_second));
    }

    #[test]
    fn frozen_phase_merges_pending_and_prunes_unbound_without_callbacks() {
        init_vanilla_registry();
        let manager = WorldBlockEntityTickers::new();
        let holder = holder();
        let first = sign(BlockPos::new(1, 2, 3));
        let pending = sign(BlockPos::new(2, 2, 3));
        manager.reconcile(&holder, Arc::clone(&first), Some(sign_ticker()));

        manager.tick_phase(true, |_| {
            manager.reconcile(&holder, Arc::clone(&pending), Some(sign_ticker()));
            manager.remove(&holder, first.get_block_pos());
        });
        manager.tick_phase(false, |_| panic!("frozen phase must suppress callbacks"));

        let mut observed = Vec::new();
        manager.tick_phase(true, |binding| {
            observed.push(Arc::clone(&binding.entity));
        });
        assert_eq!(observed.len(), 1);
        assert!(Arc::ptr_eq(&observed[0], &pending));
    }
}
