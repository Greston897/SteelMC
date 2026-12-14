//! Container viewer counting, mirroring vanilla `ContainerOpenersCounter`.
//!
//! Vanilla tracks how many players currently have a container open so it can
//! switch the `open` block state, emit open/close sounds, and notify neighbours
//! (which drives comparators and the piglin anger check). The counter is
//! deliberately per block entity: a double chest runs one counter per half, so
//! both halves open together while each keeps its own viewer count.

use crate::world::game_event::GameEventContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use glam::DVec3;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::blocks::{BlockRef, block_state_ext::BlockStateExt};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_blocks::TRAPPED_CHEST;
use steel_registry::vanilla_game_events::CONTAINER_CLOSE;
use steel_registry::vanilla_game_events::CONTAINER_OPEN;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId};

use crate::entity::Entity;
use crate::inventory::lock::ContainerRef;
use crate::world::World;

/// Sounds and state hook used when the viewer count changes.
#[derive(Clone, Copy)]
pub struct OpenerHooks {
    /// Sound played when the first viewer opens the container.
    pub open_sound: SoundEventRef,
    /// Sound played when the last viewer closes the container.
    pub close_sound: SoundEventRef,
    /// Whether the block has an `open` boolean state to drive.
    pub sets_open_state: bool,
    /// Whether viewer-count changes emit chest lid block event 1.
    pub emits_lid_events: bool,
}

/// Vanilla `ContainerOpenersCounter`.
///
/// The hooks run on the world thread; the counter itself is atomic so the block
/// behavior can query it from comparator and tick paths without locking the
/// inventory.
pub struct ContainerOpenersCounter {
    openers: AtomicI32,
    max_interaction_range: AtomicU64,
    hooks: OpenerHooks,
    /// Chest sounds are looked up from the current block so retained copper
    /// chest entities follow oxidation and wax transformations.
    sound_for_block: Option<fn(BlockRef, bool) -> SoundEventRef>,
    /// Exact sound position; chest LEFT halves return `None` to stay silent.
    sound_position: Option<fn(BlockStateId, BlockPos) -> Option<DVec3>>,
}

impl ContainerOpenersCounter {
    /// Creates a counter for a block whose open/close emits the given sounds.
    #[must_use]
    pub const fn new(hooks: OpenerHooks) -> Self {
        Self {
            openers: AtomicI32::new(0),
            max_interaction_range: AtomicU64::new(0),
            hooks,
            sound_for_block: None,
            sound_position: None,
        }
    }

    /// Creates a counter that does not drive an `open` block state (chests).
    #[must_use]
    pub const fn without_open_state(open_sound: SoundEventRef, close_sound: SoundEventRef) -> Self {
        Self::new(OpenerHooks {
            open_sound,
            close_sound,
            sets_open_state: false,
            emits_lid_events: true,
        })
    }

    /// Resolves chest hinge sounds from the current block at each open/close.
    #[must_use]
    pub const fn with_block_sound_resolver(
        mut self,
        sound_for_block: fn(BlockRef, bool) -> SoundEventRef,
    ) -> Self {
        self.sound_for_block = Some(sound_for_block);
        self
    }

    /// Resolves Vanilla's exact sound position, suppressing a silent chest half.
    #[must_use]
    pub const fn with_sound_position_resolver(
        mut self,
        sound_position: fn(BlockStateId, BlockPos) -> Option<DVec3>,
    ) -> Self {
        self.sound_position = Some(sound_position);
        self
    }

    /// Tracks the greatest active opener reach (vanilla uses reach + 4 for its scan).
    pub(crate) fn register_interaction_range(&self, range: f64) {
        if range.is_finite() && range >= 0.0 {
            self.max_interaction_range
                .fetch_max(range.to_bits(), Ordering::AcqRel);
        }
    }

    /// Current number of viewers.
    #[must_use]
    pub fn openers(&self) -> i32 {
        self.openers.load(Ordering::Acquire)
    }

    /// Vanilla `ContainerOpenersCounter.incrementOpeners`.
    ///
    /// Called when a player opens the menu backed by this container.
    pub fn increment_openers(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block: BlockRef,
    ) {
        self.increment_openers_with_source(world, pos, state, block, None);
    }

    /// Opens with the originating player attached to the vibration context.
    pub(crate) fn increment_openers_with_source(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block: BlockRef,
        source: Option<&dyn Entity>,
    ) {
        let previous = self.openers.fetch_add(1, Ordering::AcqRel);
        let current = previous + 1;
        if previous == 0 {
            self.on_open(world, pos, state, block);
            self.container_event(world, pos, true, source);
            world.schedule_block_tick_default(pos, block, 5);
        }
        self.notify_signal_change(world, pos, block, previous, current);
    }

    /// Vanilla `ContainerOpenersCounter.decrementOpeners`.
    ///
    /// Called when a player closes the menu. Returns the remaining viewer count.
    pub fn decrement_openers(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block: BlockRef,
    ) -> i32 {
        self.decrement_openers_with_source(world, pos, state, block, None)
    }

    /// Closes with the originating player attached to the vibration context.
    pub(crate) fn decrement_openers_with_source(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block: BlockRef,
        source: Option<&dyn Entity>,
    ) -> i32 {
        let old = self
            .openers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                Some((value - 1).max(0))
            })
            .unwrap_or(0);
        let remaining = (old - 1).max(0);
        if old == 1 {
            self.max_interaction_range.store(0, Ordering::Release);
            self.on_close(world, pos, state, block);
            self.container_event(world, pos, false, source);
        }
        if old != remaining {
            self.notify_signal_change(world, pos, block, old, remaining);
        }
        remaining
    }

    /// Vanilla `ContainerOpenersCounter.getEntitiesWithContainerOpen` emptiness query.
    #[must_use]
    pub fn has_open_viewers(&self, world: &World, pos: BlockPos) -> bool {
        self.scan_viewers(world, pos)
            .is_some_and(|(count, _, _)| count > 0)
    }

    fn scan_viewers(&self, world: &World, pos: BlockPos) -> Option<(i32, f64, bool)> {
        let container = world
            .get_block_entity(pos)
            .and_then(ContainerRef::from_block_entity)?;
        let mut actual = 0;
        let mut max_range: f64 = 0.0;
        let range = f64::from_bits(self.max_interaction_range.load(Ordering::Acquire)) + 4.0;
        let search = steel_utils::WorldAabb::new(
            f64::from(pos.x()) - range,
            f64::from(pos.y()) - range,
            f64::from(pos.z()) - range,
            f64::from(pos.x() + 1) + range,
            f64::from(pos.y() + 1) + range,
            f64::from(pos.z() + 1) + range,
        );
        let mut unavailable = false;
        world.players.iter_players(|_, player| {
            if player.is_spectator() || !search.intersects(player.bounding_box()) {
                return true;
            }
            match player.views_container(container.container_id()) {
                Some(true) => {
                    actual += 1;
                    max_range = max_range.max(player.block_interaction_range());
                }
                Some(false) => {}
                None => unavailable = true,
            }
            true
        });
        Some((actual, max_range, unavailable))
    }

    /// Recomputes the count from scratch, matching `recheckOpeners`.
    ///
    /// Counts nearby non-spectator players whose active menu references this
    /// exact backing inventory. Temporarily dispatched menus defer the scan.
    pub fn recheck_openers(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block: BlockRef,
    ) {
        let Some((actual, max_range, unavailable)) = self.scan_viewers(world, pos) else {
            return;
        };
        if unavailable {
            world.schedule_block_tick_default(pos, block, 5);
            return;
        }
        self.max_interaction_range
            .store(max_range.to_bits(), Ordering::Release);
        let old = self.openers.swap(actual, Ordering::AcqRel);
        if old == 0 && actual > 0 {
            self.on_open(world, pos, state, block);
            self.container_event(world, pos, true, None);
        } else if old > 0 && actual == 0 {
            self.on_close(world, pos, state, block);
            self.container_event(world, pos, false, None);
        }
        // Vanilla calls `openerCountChanged` even when a scheduled recheck
        // finds the same viewer count. Chests therefore republish their lid
        // count every five ticks; sounds and game events remain edge-triggered.
        self.notify_signal_change(world, pos, block, old, actual);
        if self.hooks.sets_open_state {
            self.sync_open_state(world, pos, state, block, actual > 0);
        }
        if actual > 0 {
            world.schedule_block_tick_default(pos, block, 5);
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "the helper mirrors the vanilla signature"
    )]
    fn container_event(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        opening: bool,
        source: Option<&dyn Entity>,
    ) {
        let event = if opening {
            &CONTAINER_OPEN
        } else {
            &CONTAINER_CLOSE
        };
        world.game_event(event, pos, &GameEventContext::new(source, None));
    }

    fn notify_signal_change(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        block: BlockRef,
        previous: i32,
        current: i32,
    ) {
        if self.hooks.emits_lid_events {
            world.block_event(pos, block, 1, current);
        }
        if block == &TRAPPED_CHEST && previous != current {
            world.update_neighbors_at(pos, block);
            world.update_neighbors_at(pos.below(), block);
        }
    }

    fn on_open(&self, world: &Arc<World>, pos: BlockPos, state: BlockStateId, block: BlockRef) {
        if self.hooks.sets_open_state {
            self.sync_open_state(world, pos, state, block, true);
        }
        let sound = self
            .sound_for_block
            .map_or(self.hooks.open_sound, |resolve| resolve(block, true));
        self.play_sound(world, pos, state, sound);
    }

    fn on_close(&self, world: &Arc<World>, pos: BlockPos, state: BlockStateId, block: BlockRef) {
        if self.hooks.sets_open_state {
            self.sync_open_state(world, pos, state, block, false);
        }
        let sound = self
            .sound_for_block
            .map_or(self.hooks.close_sound, |resolve| resolve(block, false));
        self.play_sound(world, pos, state, sound);
    }

    fn play_sound(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        sound: SoundEventRef,
    ) {
        let Some(resolve_position) = self.sound_position else {
            world.play_block_sound(sound, pos, 0.5, 0.5, None);
            return;
        };
        let Some(position) = resolve_position(state, pos) else {
            return;
        };
        let pitch = rand::random::<f32>() * 0.1 + 0.9;
        world.play_sound_at(sound, SoundSource::Blocks, position, 0.5, pitch, None);
    }

    #[expect(
        clippy::unused_self,
        reason = "the helper mirrors the vanilla signature"
    )]
    fn sync_open_state(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block: BlockRef,
        open: bool,
    ) {
        let current = world.get_block_state(pos);
        if current.get_block() != block {
            return;
        }
        if current.get_value(&BlockStateProperties::OPEN) == open {
            return;
        }
        let updated = current.set_value(&BlockStateProperties::OPEN, open);
        world.set_block(pos, updated, UpdateFlags::UPDATE_ALL);
        let _ = state;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_registry::sound_events::BLOCK_BARREL_CLOSE;
    use steel_registry::sound_events::BLOCK_BARREL_OPEN;

    #[test]
    fn counter_tracks_viewers() {
        let counter = ContainerOpenersCounter::new(OpenerHooks {
            open_sound: &BLOCK_BARREL_OPEN,
            close_sound: &BLOCK_BARREL_CLOSE,
            sets_open_state: true,
            emits_lid_events: false,
        });
        assert_eq!(counter.openers(), 0);
        counter.openers.fetch_add(1, Ordering::AcqRel);
        assert_eq!(counter.openers(), 1);
        counter.openers.fetch_sub(1, Ordering::AcqRel);
        assert_eq!(counter.openers(), 0);
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::{
        block_entity::entities::{BarrelBlockEntity, ChestBlockEntity},
        bootstrap::init_globals,
        inventory::menu::kinds::{chest, double_chest},
        test_support::{
            TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk, tick_test_world,
        },
    };
    use glam::DVec3;
    use steel_registry::vanilla_blocks;
    use steel_utils::{
        ChunkPos, Downcast as _,
        types::{GameType, UpdateFlags},
    };
    use text_components::TextComponent;

    const POS: BlockPos = BlockPos::new(8, 64, 8);

    #[test]
    fn barrel_menu_lifetime_updates_viewers_and_closed_state() {
        init_globals();
        let fixture = fresh_test_world("barrel_menu_viewers");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        world.set_block(
            POS,
            vanilla_blocks::BARREL.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let entity = world
            .get_block_entity(POS)
            .expect("the block entity should exist");
        let barrel = entity
            .downcast_ref::<BarrelBlockEntity>()
            .expect("the block entity should have the expected type");
        let first = TestPlayerBuilder::new(Arc::clone(world), "ViewerA", 1).build();
        let second = TestPlayerBuilder::new(Arc::clone(world), "ViewerB", 2).build();
        for player in [&first, &second] {
            player.base().set_position_local(DVec3::new(8.5, 64.0, 7.5));
            world.players.insert(Arc::clone(player));
            let container = entity
                .container_ref()
                .expect("the container should be present");
            let inventory = Arc::clone(&player.inventory);
            player.open_menu(TextComponent::plain("Barrel"), move |ctx| {
                chest(inventory, ctx.container_id, container, 3)
            });
        }
        assert_eq!(barrel.openers_counter().openers(), 2);
        assert!(
            world
                .get_block_state(POS)
                .get_value(&BlockStateProperties::OPEN)
        );
        barrel.openers_counter().recheck_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::BARREL,
        );
        assert_eq!(barrel.openers_counter().openers(), 2);
        first.close_container();
        assert_eq!(barrel.openers_counter().openers(), 1);
        assert!(
            world
                .get_block_state(POS)
                .get_value(&BlockStateProperties::OPEN)
        );
        second.close_container();
        assert_eq!(barrel.openers_counter().openers(), 0);
        assert!(
            !world
                .get_block_state(POS)
                .get_value(&BlockStateProperties::OPEN)
        );
        // A second cleanup after a scan must not underflow the count.
        barrel.openers_counter().decrement_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::BARREL,
        );
        assert_eq!(barrel.openers_counter().openers(), 0);
    }

    #[test]
    fn closing_old_menu_does_not_decrement_replacement_container() {
        init_globals();
        let fixture = fresh_test_world("barrel_replaced_viewer_identity");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        world.set_block(
            POS,
            vanilla_blocks::BARREL.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let player = TestPlayerBuilder::new(Arc::clone(world), "OldViewer", 1).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 7.5));
        let old = world
            .get_block_entity(POS)
            .expect("the block entity should exist")
            .container_ref()
            .expect("the container should be present");
        let inventory = Arc::clone(&player.inventory);
        player.open_menu(TextComponent::plain("Old barrel"), move |ctx| {
            chest(inventory, ctx.container_id, old, 3)
        });
        world.set_block(
            POS,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.set_block(
            POS,
            vanilla_blocks::BARREL.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let replacement = world
            .get_block_entity(POS)
            .expect("the block entity should exist");
        let counter = replacement
            .downcast_ref::<BarrelBlockEntity>()
            .expect("the block entity should have the expected type")
            .openers_counter();
        counter.increment_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::BARREL,
        );
        player.close_container();
        assert_eq!(counter.openers(), 1);
        assert!(
            world
                .get_block_state(POS)
                .get_value(&BlockStateProperties::OPEN)
        );
    }

    #[test]
    fn scheduled_recheck_clears_stale_barrel_opener_without_menu() {
        init_globals();
        let fixture = fresh_test_world("barrel_stale_recheck");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        world.set_block(
            POS,
            vanilla_blocks::BARREL.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let entity = world
            .get_block_entity(POS)
            .expect("the block entity should exist");
        let barrel = entity
            .downcast_ref::<BarrelBlockEntity>()
            .expect("the block entity should have the expected type");
        barrel.openers_counter().increment_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::BARREL,
        );
        assert_eq!(barrel.openers_counter().openers(), 1);
        for tick in 0..6 {
            tick_test_world(world, tick, true);
        }
        assert_eq!(barrel.openers_counter().openers(), 0);
        assert!(
            !world
                .get_block_state(POS)
                .get_value(&BlockStateProperties::OPEN)
        );
    }

    #[test]
    fn double_chest_counts_each_half_and_scan_filters_spectators_and_distance() {
        init_globals();
        let fixture = fresh_test_world("double_chest_viewers");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let other_pos = POS.offset(1, 0, 0);
        for pos in [POS, other_pos] {
            world.set_block(
                pos,
                vanilla_blocks::CHEST.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
        let a = world
            .get_block_entity(POS)
            .expect("the block entity should exist");
        let b = world
            .get_block_entity(other_pos)
            .expect("the block entity should exist");
        let ca = a
            .downcast_ref::<ChestBlockEntity>()
            .expect("the block entity should have the expected type")
            .openers_counter();
        let cb = b
            .downcast_ref::<ChestBlockEntity>()
            .expect("the block entity should have the expected type")
            .openers_counter();
        let player = TestPlayerBuilder::new(Arc::clone(world), "DoubleViewer", 1).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 7.5));
        world.players.insert(Arc::clone(&player));
        let first = a.container_ref().expect("the container should be present");
        let second = b.container_ref().expect("the container should be present");
        let inventory = Arc::clone(&player.inventory);
        player.open_menu(TextComponent::plain("Double"), move |ctx| {
            double_chest(inventory, ctx.container_id, first, second)
        });
        assert_eq!((ca.openers(), cb.openers()), (1, 1));
        for (pos, counter) in [(POS, ca), (other_pos, cb)] {
            counter.recheck_openers(
                world,
                pos,
                world.get_block_state(pos),
                &vanilla_blocks::CHEST,
            );
            assert_eq!(counter.openers(), 1);
        }
        // Vanilla 26.3 uses the maximum opener reach + 4, not a fixed radius 5.
        player
            .base()
            .set_position_local(DVec3::new(14.5, 64.0, 7.5));
        ca.recheck_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::CHEST,
        );
        assert_eq!(ca.openers(), 1);
        // Radius scan only counts nearby non-spectators with this inventory.
        player
            .base()
            .set_position_local(DVec3::new(40.0, 64.0, 7.5));
        ca.recheck_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::CHEST,
        );
        assert_eq!(ca.openers(), 0);
        player.base().set_position_local(DVec3::new(8.5, 64.0, 7.5));
        ca.recheck_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::CHEST,
        );
        assert_eq!(ca.openers(), 1);
        player.set_game_mode(GameType::Spectator);
        ca.recheck_openers(
            world,
            POS,
            world.get_block_state(POS),
            &vanilla_blocks::CHEST,
        );
        assert_eq!(ca.openers(), 0);
        player.close_container();
        cb.recheck_openers(
            world,
            other_pos,
            world.get_block_state(other_pos),
            &vanilla_blocks::CHEST,
        );
        assert_eq!(cb.openers(), 0);
    }
}

#[cfg(test)]
mod signal_tests {
    use super::*;
    use crate::{
        behavior::BLOCK_BEHAVIORS,
        block_entity::entities::ChestBlockEntity,
        bootstrap::init_globals,
        test_support::{fresh_test_world, insert_ready_full_chunk},
        world::SignalQueryContext,
    };
    use steel_registry::vanilla_blocks;
    use steel_utils::{ChunkPos, Direction, Downcast as _, types::UpdateFlags};

    #[test]
    fn trapped_chest_signal_clamps_and_updates_adjacent_hopper_on_every_viewer_edge() {
        init_globals();
        let fixture = fresh_test_world("trapped_chest_viewer_signal");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        let hopper = pos.offset(1, 0, 0);
        world.set_block(
            pos,
            vanilla_blocks::TRAPPED_CHEST.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        world.set_block(
            hopper,
            vanilla_blocks::HOPPER.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let entity = world
            .get_block_entity(pos)
            .expect("the block entity should exist");
        let counter = entity
            .downcast_ref::<ChestBlockEntity>()
            .expect("the block entity should have the expected type")
            .openers_counter();
        let behavior = BLOCK_BEHAVIORS.get_behavior(&vanilla_blocks::TRAPPED_CHEST);
        let state = world.get_block_state(pos);
        let ctx = SignalQueryContext::DEFAULT;
        assert!(behavior.is_signal_source(state, ctx));
        for count in 1..=16 {
            counter.increment_openers(world, pos, state, &vanilla_blocks::TRAPPED_CHEST);
            for direction in Direction::ALL {
                assert_eq!(
                    behavior.get_signal(state, world.as_ref(), pos, direction, ctx),
                    count.min(15)
                );
                assert_eq!(
                    behavior.get_direct_signal(state, world.as_ref(), pos, direction, ctx),
                    if direction == Direction::Up {
                        count.min(15)
                    } else {
                        0
                    }
                );
            }
            assert!(
                !world
                    .get_block_state(hopper)
                    .get_value(&BlockStateProperties::ENABLED)
            );
        }
        for remaining in (0..16).rev() {
            assert_eq!(
                counter.decrement_openers(world, pos, state, &vanilla_blocks::TRAPPED_CHEST),
                remaining
            );
            assert_eq!(
                behavior.get_own_signal(state, world.as_ref(), pos, ctx),
                remaining.min(15)
            );
            assert_eq!(
                world
                    .get_block_state(hopper)
                    .get_value(&BlockStateProperties::ENABLED),
                remaining == 0
            );
        }
    }
}

#[cfg(test)]
mod event_tests {
    use super::*;
    use crate::{
        block_entity::entities::BarrelBlockEntity,
        bootstrap::init_globals,
        test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk},
        world::game_event::{GameEventContext, GameEventListener, SharedGameEventListener},
    };
    use glam::DVec3;
    use steel_registry::{game_events::GameEventRef, vanilla_blocks, vanilla_game_events};
    use steel_utils::{ChunkPos, Downcast as _, SectionPos, locks::SyncMutex, types::UpdateFlags};

    type Recorded = Arc<SyncMutex<Vec<(GameEventRef, Option<i32>)>>>;
    struct Listener(Recorded);
    impl GameEventListener for Listener {
        fn listener_pos(&self) -> Option<DVec3> {
            Some(DVec3::new(8.5, 64.5, 8.5))
        }
        fn listener_radius(&self) -> i32 {
            16
        }
        fn handle_game_event(
            &self,
            _world: &Arc<World>,
            event: GameEventRef,
            context: &GameEventContext<'_>,
            _pos: DVec3,
        ) -> bool {
            self.0
                .lock()
                .push((event, context.source_entity().map(Entity::id)));
            true
        }
    }

    #[test]
    fn container_events_only_fire_on_first_open_last_close_and_recheck_edges() {
        init_globals();
        let fixture = fresh_test_world("container_event_source_edges");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        world.set_block(
            pos,
            vanilla_blocks::BARREL.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let entity = world
            .get_block_entity(pos)
            .expect("the block entity should exist");
        let counter = entity
            .downcast_ref::<BarrelBlockEntity>()
            .expect("the block entity should have the expected type")
            .openers_counter();
        let events: Recorded = Arc::new(SyncMutex::new(Vec::new()));
        let listener: SharedGameEventListener = Arc::new(Listener(Arc::clone(&events)));
        world.register_game_event_listener(SectionPos::from_block_pos(pos), listener);
        let player = TestPlayerBuilder::new(Arc::clone(world), "EventSource", 731).build();
        let state = world.get_block_state(pos);
        for _ in 0..2 {
            counter.increment_openers_with_source(
                world,
                pos,
                state,
                &vanilla_blocks::BARREL,
                Some(player.as_ref()),
            );
        }
        assert_eq!(
            events.lock().as_slice(),
            &[(&vanilla_game_events::CONTAINER_OPEN, Some(731))]
        );
        counter.decrement_openers_with_source(
            world,
            pos,
            state,
            &vanilla_blocks::BARREL,
            Some(player.as_ref()),
        );
        assert_eq!(events.lock().len(), 1);
        counter.decrement_openers_with_source(
            world,
            pos,
            state,
            &vanilla_blocks::BARREL,
            Some(player.as_ref()),
        );
        counter.decrement_openers_with_source(
            world,
            pos,
            state,
            &vanilla_blocks::BARREL,
            Some(player.as_ref()),
        );
        assert_eq!(
            events.lock().as_slice(),
            &[
                (&vanilla_game_events::CONTAINER_OPEN, Some(731)),
                (&vanilla_game_events::CONTAINER_CLOSE, Some(731)),
            ]
        );
        events.lock().clear();
        counter.increment_openers(world, pos, state, &vanilla_blocks::BARREL);
        counter.recheck_openers(
            world,
            pos,
            world.get_block_state(pos),
            &vanilla_blocks::BARREL,
        );
        assert_eq!(
            events.lock().as_slice(),
            &[
                (&vanilla_game_events::CONTAINER_OPEN, None),
                (&vanilla_game_events::CONTAINER_CLOSE, None),
            ]
        );
    }
}
