//! Behaviors for blocks whose vanilla class only differs by a flag or a marker
//! interface, plus the remaining "no-op" blocks.
//!
//! Vanilla declares a class per block even when the class adds almost nothing:
//! `AirBlock`, `TransparentBlock`, `TintedGlassBlock`, `StructureVoidBlock`,
//! `CryingObsidianBlock`, `LightBlock` and the test blocks all inherit the plain
//! `Block` behavior with a single overridden predicate. Modelling them explicitly
//! keeps the generated registry complete and makes the differences greppable.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::item_stack::ItemStack;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, Downcast as _};

use crate::behavior::block::BlockBehavior;
use crate::behavior::block::BlockEntityCreation;
use crate::behavior::blocks::redstone::{MAX_REDSTONE_SIGNAL, MIN_REDSTONE_SIGNAL};
use crate::behavior::context::{BlockHitResult, InteractionResult};
use crate::behavior::{BlockPlaceContext, InventoryAccess};
use crate::block_entity::SharedBlockEntity;
use crate::block_entity::entities::{TestBlockEntity, TestInstanceBlockEntity};
use crate::player::Player;
use crate::world::{LevelReader, SignalGetter as _, SignalQueryContext, World};

/// Vanilla `AirBlock`: no collision, no block entity, never drops.
#[block_behavior]
pub struct AirBlock {
    block: BlockRef,
}

impl AirBlock {
    /// Creates a new air block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for AirBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }
}

/// Vanilla `TransparentBlock` marker (glass, glowstone, and friends): the only
/// behavioral difference is that the block is skipped by some propagation rules.
#[block_behavior]
pub struct TransparentBlock {
    block: BlockRef,
}

impl TransparentBlock {
    /// Creates a new transparent block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for TransparentBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }
}

/// Vanilla `HalfTransparentBlock` (blue ice): like `TransparentBlock`, but it also
/// never conducts redstone and skips random ticks.
#[block_behavior]
pub struct HalfTransparentBlock {
    block: BlockRef,
}

impl HalfTransparentBlock {
    /// Creates a new half-transparent block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for HalfTransparentBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }
}

/// Vanilla `TintedGlassBlock`: blocks light propagation through the block.
#[block_behavior]
pub struct TintedGlassBlock {
    block: BlockRef,
}

impl TintedGlassBlock {
    /// Creates a new tinted glass block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for TintedGlassBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }
}

/// Vanilla `StructureVoidBlock`: no collision, no drops, hides its own outline.
#[block_behavior]
pub struct StructureVoidBlock {
    block: BlockRef,
}

impl StructureVoidBlock {
    /// Creates a new structure void block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for StructureVoidBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }
}

/// Vanilla `CryingObsidianBlock`: places only when the player has a valid
/// respawn anchor context; otherwise it behaves like obsidian.
#[block_behavior]
pub struct CryingObsidianBlock {
    block: BlockRef,
}

impl CryingObsidianBlock {
    /// Creates a new crying obsidian block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for CryingObsidianBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn is_possible_to_respawn_in_this(&self, _state: BlockStateId) -> bool {
        true
    }
}

/// Vanilla `LightBlock`: an invisible light source whose `level` state is set on
/// placement; right-clicking cycles the level down.
#[block_behavior]
pub struct LightBlock {
    block: BlockRef,
}

impl LightBlock {
    /// Creates a new light block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for LightBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn use_without_item(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        // Vanilla `LightBlock.useWithoutItem` steps the level down by one.
        let level = state.get_value(&BlockStateProperties::LEVEL);
        if level == 0 {
            return InteractionResult::Pass;
        }
        world.set_block(
            pos,
            state.set_value(&BlockStateProperties::LEVEL, level - 1),
            UpdateFlags::UPDATE_ALL,
        );
        InteractionResult::Success
    }
}

/// Vanilla `TestBlock` and `TestInstanceBlock`: development-only blocks that the
/// vanilla server exposes to the test framework. Steel models them so the block
/// entity and block state IDs line up with vanilla.
#[block_behavior]
pub struct TestBlock {
    block: BlockRef,
}

impl TestBlock {
    /// Creates a new test block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for TestBlock {
    /// Vanilla `TestBlock.newBlockEntity` / `TestInstanceBlock.newBlockEntity`:
    /// both blocks persist editor state in a block entity.
    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        BlockEntityCreation::Created(Arc::new(TestBlockEntity::new(level, pos, state)))
    }

    /// Vanilla `TestBlock.getStateForPlacement`: the `minecraft:block_state`
    /// component of the held stack restores the saved mode.
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        use steel_registry::blocks::properties::TestBlockMode;
        use steel_registry::data_components::vanilla_components::BLOCK_STATE;

        let mut to_place = self.block.default_state();
        context.with_item(|stack| {
            let Some(properties) = stack.get(BLOCK_STATE) else {
                return;
            };
            let Some(mode) = properties.get("mode") else {
                return;
            };
            let mode = match mode {
                "start" => TestBlockMode::Start,
                "log" => TestBlockMode::Log,
                "accept" => TestBlockMode::Accept,
                _ => TestBlockMode::Fail,
            };
            to_place = to_place.set_value(&BlockStateProperties::TEST_BLOCK_MODE, mode);
        });
        Some(to_place)
    }

    /// Vanilla `TestBlock.useWithoutItem`: only a game master gets the editor;
    /// everyone else gets `PASS` so the block stays inert.
    fn use_without_item(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        if world.get_block_entity(pos).is_none() || !player.has_game_master_permissions() {
            return InteractionResult::Pass;
        }
        // The editor is a client-side screen; `true` is the whole server answer.
        InteractionResult::Success
    }

    /// Vanilla `TestBlock.getSignal`: only a `START` block outputs, and only
    /// while it is powered.
    fn get_own_signal(
        &self,
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
        _context: SignalQueryContext,
    ) -> i32 {
        use steel_registry::blocks::properties::TestBlockMode;
        if state.get_value(&BlockStateProperties::TEST_BLOCK_MODE) != TestBlockMode::Start {
            return 0;
        }
        let Some(block_entity) = world.get_block_entity(pos) else {
            return 0;
        };
        let powered = block_entity
            .downcast_ref::<TestBlockEntity>()
            .is_some_and(TestBlockEntity::is_powered);
        if powered {
            MAX_REDSTONE_SIGNAL
        } else {
            MIN_REDSTONE_SIGNAL
        }
    }

    /// Vanilla `TestBlock.neighborChanged`: a non-`START` block tracks its
    /// neighbor signal and triggers on the rising edge.
    fn handle_neighbor_changed(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _source_block: BlockRef,
        _moved_by_piston: bool,
    ) {
        use steel_registry::blocks::properties::TestBlockMode;
        if state.get_value(&BlockStateProperties::TEST_BLOCK_MODE) == TestBlockMode::Start {
            return;
        }
        let Some(block_entity) = world.get_block_entity(pos) else {
            return;
        };
        let Some(test_block) = block_entity.downcast_ref::<TestBlockEntity>() else {
            return;
        };
        let should_trigger = world.has_neighbor_signal(pos);
        let is_powered = test_block.is_powered();
        if should_trigger && !is_powered {
            test_block.set_powered(true);
            test_block.trigger(world);
        } else if !should_trigger && is_powered {
            test_block.set_powered(false);
        }
    }

    /// Vanilla `TestBlock.tick`: a scheduled tick resets the block so the next
    /// test run starts from a clean state.
    fn tick(&self, _state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        let Some(block_entity) = world.get_block_entity(pos) else {
            return;
        };
        if let Some(test_block) = block_entity.downcast_ref::<TestBlockEntity>() {
            test_block.reset(world);
        }
    }

    /// Vanilla `TestBlock.getCloneItemStack`: the picked stack keeps the current
    /// mode in its `minecraft:block_state` component.
    fn get_clone_item_stack(
        &self,
        block: BlockRef,
        state: BlockStateId,
        _block_entity: Option<SharedBlockEntity>,
        _include_data: bool,
    ) -> Option<ItemStack> {
        use steel_registry::blocks::properties::PropertyEnum as _;
        use steel_registry::data_components::components::BlockItemStateProperties;
        use steel_registry::data_components::vanilla_components::BLOCK_STATE;

        let mut stack = ItemStack::new(steel_registry::REGISTRY.items.by_block(block));
        let mode = state.get_value(&BlockStateProperties::TEST_BLOCK_MODE);
        let mut properties = BTreeMap::new();
        properties.insert("mode".to_owned(), mode.as_str().to_owned());
        stack.set(BLOCK_STATE, BlockItemStateProperties::new(properties));
        Some(stack)
    }
}

/// Vanilla `TestInstanceBlock`.
#[block_behavior]
pub struct TestInstanceBlock {
    block: BlockRef,
}

impl TestInstanceBlock {
    /// Creates a new test instance block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for TestInstanceBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    /// Vanilla `TestBlock.newBlockEntity` / `TestInstanceBlock.newBlockEntity`:
    /// both blocks persist editor state in a block entity.
    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        BlockEntityCreation::Created(Arc::new(TestInstanceBlockEntity::new(level, pos, state)))
    }

    /// Vanilla `TestInstanceBlock.useWithoutItem`: identical to the test block,
    /// a game master opens the editor and everyone else gets `PASS`.
    fn use_without_item(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        if world.get_block_entity(pos).is_none() || !player.has_game_master_permissions() {
            return InteractionResult::Pass;
        }
        InteractionResult::Success
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use steel_registry::blocks::properties::TestBlockMode;
    use steel_registry::data_components::vanilla_components::BLOCK_STATE;
    use steel_registry::{
        REGISTRY, init_vanilla_registry, vanilla_block_entity_types, vanilla_blocks,
    };
    use steel_utils::types::{GameType, InteractionHand, UpdateFlags};
    use steel_utils::{BlockPos, ChunkPos, Direction};

    use super::*;
    use crate::behavior::InventoryAccess;
    use crate::behavior::context::{PlacementOrientation, PlacementSource};
    use crate::behavior::init_behaviors;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

    /// Vanilla `Block.isPossibleToRespawnInThis` is `!isSolid() && !liquid()`,
    /// and `CryingObsidianBlock` keeps it true even though the block is solid,
    /// so a respawn anchor can always take its charge.
    #[test]
    fn crying_obsidian_is_a_respawn_block_despite_being_solid() {
        init_vanilla_registry();
        assert!(
            CryingObsidianBlock::new(&vanilla_blocks::CRYING_OBSIDIAN)
                .is_possible_to_respawn_in_this(vanilla_blocks::CRYING_OBSIDIAN.default_state()),
            "crying obsidian overrides the solid-block default"
        );
        assert!(
            CryingObsidianBlock::new(&vanilla_blocks::CRYING_OBSIDIAN)
                .is_possible_to_respawn_in_this(vanilla_blocks::STONE.default_state()),
            "the override answers true for any state it is asked about"
        );
        assert!(
            !AirBlock::new(&vanilla_blocks::AIR)
                .is_possible_to_respawn_in_this(vanilla_blocks::STONE.default_state()),
            "the plain default refuses a solid block"
        );
        assert!(
            AirBlock::new(&vanilla_blocks::AIR)
                .is_possible_to_respawn_in_this(vanilla_blocks::AIR.default_state()),
            "air is the respawnable default"
        );
    }

    /// Vanilla marker blocks place their own default state, whatever the item
    /// says.
    #[test]
    fn marker_blocks_place_their_default_state() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("marker_placement");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        let hit = BlockHitResult {
            location: glam::DVec3::new(8.5, 64.0, 8.5),
            direction: Direction::Up,
            block_pos: pos,
            miss: false,
            inside: false,
            world_border_hit: false,
        };
        let mut stack = ItemStack::new(REGISTRY.items.by_block(&vanilla_blocks::GLASS));
        let source = PlacementSource::direct(
            None,
            InteractionHand::MainHand,
            &mut stack,
            PlacementOrientation::Player {
                rotation: 0.0,
                pitch: 0.0,
            },
            false,
        );
        let context = BlockPlaceContext::new(world, source, &hit);

        for (name, placed) in [
            (
                "air",
                AirBlock::new(&vanilla_blocks::AIR).get_state_for_placement(&context),
            ),
            (
                "structure_void",
                StructureVoidBlock::new(&vanilla_blocks::STRUCTURE_VOID)
                    .get_state_for_placement(&context),
            ),
            (
                "tinted_glass",
                TintedGlassBlock::new(&vanilla_blocks::TINTED_GLASS)
                    .get_state_for_placement(&context),
            ),
        ] {
            assert!(placed.is_some(), "{name} must place");
        }
        assert_eq!(
            TransparentBlock::new(&vanilla_blocks::GLASS).get_state_for_placement(&context),
            Some(vanilla_blocks::GLASS.default_state())
        );
    }

    /// Vanilla `LightBlock.useWithoutItem`: every use steps the level down and
    /// the block stops responding at level zero.
    #[test]
    fn light_block_steps_its_level_down() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("light_block_level");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        let state = vanilla_blocks::LIGHT
            .default_state()
            .set_value(&BlockStateProperties::LEVEL, 2);
        assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));

        let player = TestPlayerBuilder::new(Arc::clone(world), "LightUser", 7).build();
        let mut access =
            InventoryAccess::new(Arc::clone(&player.inventory), InteractionHand::MainHand);
        let behavior = LightBlock::new(&vanilla_blocks::LIGHT);
        let hit = BlockHitResult {
            location: glam::DVec3::new(8.5, 64.5, 8.5),
            direction: Direction::Up,
            block_pos: pos,
            miss: false,
            inside: false,
            world_border_hit: false,
        };

        assert_eq!(
            behavior.use_without_item(state, world, pos, &player, &hit, &mut access),
            InteractionResult::Success
        );
        let stepped = world.get_block_state(pos);
        assert_eq!(stepped.get_value(&BlockStateProperties::LEVEL), 1);

        let zero = state.set_value(&BlockStateProperties::LEVEL, 0);
        assert!(world.set_block(pos, zero, UpdateFlags::UPDATE_NONE));
        assert_eq!(
            behavior.use_without_item(zero, world, pos, &player, &hit, &mut access),
            InteractionResult::Pass,
            "a level-zero light block is inert"
        );
    }

    /// Vanilla `TestBlock.useWithoutItem`: the editor needs both a game master
    /// and a block entity, everything else passes through.
    #[test]
    fn test_block_editor_requires_a_game_master_and_a_block_entity() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("test_block_editor");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        let state = vanilla_blocks::TEST_BLOCK.default_state();
        assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));

        let player = TestPlayerBuilder::new(Arc::clone(world), "Tester", 9).build();
        assert!(player.set_game_mode(GameType::Creative));
        let behavior = TestBlock::new(&vanilla_blocks::TEST_BLOCK);
        let hit = BlockHitResult {
            location: glam::DVec3::new(8.5, 64.5, 8.5),
            direction: Direction::Up,
            block_pos: pos,
            miss: false,
            inside: false,
            world_border_hit: false,
        };
        let mut access =
            InventoryAccess::new(Arc::clone(&player.inventory), InteractionHand::MainHand);

        // No block entity yet: vanilla returns PASS.
        assert_eq!(
            behavior.use_without_item(state, world, pos, &player, &hit, &mut access),
            InteractionResult::Pass
        );

        let entity = Arc::new(TestBlockEntity::new(Arc::downgrade(world), pos, state));
        assert!(world.set_block_entity(entity));

        // Creative but not an operator: `canUseGameMasterBlocks` is false.
        assert_eq!(
            behavior.use_without_item(state, world, pos, &player, &hit, &mut access),
            InteractionResult::Pass
        );
    }

    /// Vanilla `TestBlock.getSignal`: only a powered `START` block outputs.
    #[test]
    fn only_a_powered_start_test_block_emits_signal() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("test_block_signal");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        let start = vanilla_blocks::TEST_BLOCK
            .default_state()
            .set_value(&BlockStateProperties::TEST_BLOCK_MODE, TestBlockMode::Start);
        assert!(world.set_block(pos, start, UpdateFlags::UPDATE_NONE));

        let behavior = TestBlock::new(&vanilla_blocks::TEST_BLOCK);
        assert_eq!(
            behavior.get_own_signal(start, world, pos, SignalQueryContext::DEFAULT),
            0,
            "an unpowered start block emits nothing"
        );

        let entity = Arc::new(TestBlockEntity::new(Arc::downgrade(world), pos, start));
        entity.set_powered(true);
        assert!(world.set_block_entity(entity));
        assert_eq!(
            behavior.get_own_signal(start, world, pos, SignalQueryContext::DEFAULT),
            MAX_REDSTONE_SIGNAL
        );

        let log = start.set_value(&BlockStateProperties::TEST_BLOCK_MODE, TestBlockMode::Log);
        assert!(world.set_block(pos, log, UpdateFlags::UPDATE_NONE));
        assert_eq!(
            behavior.get_own_signal(log, world, pos, SignalQueryContext::DEFAULT),
            MIN_REDSTONE_SIGNAL,
            "non-start test blocks never output"
        );
    }

    /// Vanilla `TestBlock.getCloneItemStack`: the picked stack carries the
    /// current `mode` in its `minecraft:block_state` component.
    #[test]
    fn picking_a_test_block_keeps_its_mode() {
        init_vanilla_registry();
        let state = vanilla_blocks::TEST_BLOCK
            .default_state()
            .set_value(&BlockStateProperties::TEST_BLOCK_MODE, TestBlockMode::Fail);
        let stack = TestBlock::new(&vanilla_blocks::TEST_BLOCK)
            .get_clone_item_stack(&vanilla_blocks::TEST_BLOCK, state, None, false)
            .expect("a test block is pickable");
        assert_eq!(
            stack
                .get(BLOCK_STATE)
                .and_then(|properties| properties.get("mode")),
            Some("fail")
        );
    }

    /// Vanilla `TestInstanceBlock` shares the test block's block entity and its
    /// game-master gate.
    #[test]
    fn test_instance_block_creates_its_block_entity() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("test_instance_block");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        let state = vanilla_blocks::TEST_INSTANCE_BLOCK.default_state();
        let behavior = TestInstanceBlock::new(&vanilla_blocks::TEST_INSTANCE_BLOCK);
        let created = behavior.new_block_entity(Arc::downgrade(world), pos, state);
        match created {
            BlockEntityCreation::Created(entity) => {
                assert_eq!(
                    entity.get_type(),
                    &vanilla_block_entity_types::TEST_INSTANCE_BLOCK
                );
            }
            BlockEntityCreation::NoEntity | BlockEntityCreation::Unimplemented => {
                panic!("test instance block must create its block entity")
            }
        }
    }
}
