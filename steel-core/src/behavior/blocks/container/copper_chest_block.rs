//! Copper chest behavior.
//!
//! Vanilla `ChestBlock` for the copper chest family: facing from the player's
//! view, `waterlogged` from the placement fluid, and the vanilla double-chest
//! connection rule that pairs two chests facing the same direction.
//!
//! The block entity, combined menu, viewer tracking and comparator output are
//! shared with wooden chests; placement additionally unifies a connected pair
//! to Vanilla's least-oxidized (and, on wax mismatch, unwaxed) chest variant.

use std::sync::{Arc, Weak};

use steel_macros::block_behavior;
use steel_registry::block_entity_type::BlockEntityTypeRef;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, ChestType};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::{REGISTRY, vanilla_block_tags::BlockTag};
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast as _};

use crate::behavior::block::{
    BlockBehavior, BlockEntityCreation, schedule_water_tick_if_waterlogged,
};
use crate::behavior::blocks::{WeatherState, WeatheringCopper};
use crate::behavior::waxables::get_normal_from_waxed_variant;
use crate::behavior::weathering::get_weather_state;
use crate::behavior::{BlockHitResult, BlockPlaceContext, InteractionResult, InventoryAccess};
use crate::block_entity::{BlockEntityTicker, entities::ChestBlockEntity};
use crate::entity::ai::path::PathComputationType;
use crate::player::Player;
use crate::world::{ScheduledTickAccess, World};

use super::chest_block::{
    ChestBlock, chest_block_entity_ticker, chest_trigger_event, container_signal,
    create_chest_block_entity, recheck_chest_openers,
};

/// Waxed copper chest behavior (`CopperChestBlock.isWaxed() == true`).
#[block_behavior]
pub struct CopperChestBlock {
    block: BlockRef,
    #[json_arg(sound_events, json = "open_sound")]
    open_sound: SoundEventRef,
    #[json_arg(sound_events, json = "close_sound")]
    close_sound: SoundEventRef,
}

impl CopperChestBlock {
    /// Creates a waxed copper chest behavior.
    #[must_use]
    pub const fn new(
        block: BlockRef,
        open_sound: SoundEventRef,
        close_sound: SoundEventRef,
    ) -> Self {
        Self {
            block,
            open_sound,
            close_sound,
        }
    }
}

/// Vanilla `ChestBlock.getStateForPlacement` followed by copper's
/// `getLeastOxidizedChestOfConnectedBlocks` normalization.
fn chest_state_for_placement(block: BlockRef, context: &BlockPlaceContext<'_>) -> BlockStateId {
    let world = context.world;
    let pos = context.place_pos();
    let mut facing = context.horizontal_direction().opposite();
    let mut chest_type = ChestType::Single;
    let secondary_use = context.is_secondary_use_active();
    let clicked_face = context.clicked_face();
    if clicked_face.axis().is_horizontal() && secondary_use {
        let toward_clicked = clicked_face.opposite();
        if let Some(partner_facing) = candidate_partner_facing(world, pos, toward_clicked)
            && partner_facing.axis() != clicked_face.axis()
        {
            facing = partner_facing;
            chest_type = if facing.rotate_y_counter_clockwise() == toward_clicked {
                ChestType::Right
            } else {
                ChestType::Left
            };
        }
    }
    if chest_type == ChestType::Single && !secondary_use {
        chest_type = chest_type_at(world, pos, facing);
    }
    let state = block
        .default_state()
        .set_value(
            &BlockStateProperties::WATERLOGGED,
            context.is_water_source(),
        )
        .set_value(&BlockStateProperties::HORIZONTAL_FACING, facing)
        .set_value(&BlockStateProperties::CHEST_TYPE, chest_type);
    least_oxidized_chest_state(state, world, pos)
}

fn candidate_partner_facing(
    world: &World,
    pos: BlockPos,
    neighbor_direction: Direction,
) -> Option<Direction> {
    let state = world.get_block_state(neighbor_direction.relative(pos));
    (state.get_block().has_tag(&BlockTag::COPPER_CHESTS)
        && state.try_get_value(&BlockStateProperties::CHEST_TYPE) == Some(ChestType::Single))
    .then(|| state.get_value(&BlockStateProperties::HORIZONTAL_FACING))
}

fn chest_type_at(world: &World, pos: BlockPos, facing: Direction) -> ChestType {
    if candidate_partner_facing(world, pos, facing.rotate_y_clockwise()) == Some(facing) {
        ChestType::Left
    } else if candidate_partner_facing(world, pos, facing.rotate_y_counter_clockwise())
        == Some(facing)
    {
        ChestType::Right
    } else {
        ChestType::Single
    }
}

fn least_oxidized_chest_state(state: BlockStateId, world: &World, pos: BlockPos) -> BlockStateId {
    if state.get_value(&BlockStateProperties::CHEST_TYPE) == ChestType::Single {
        return state;
    }
    let connected = world.get_block_state(connected_direction(state).relative(pos));
    if !connected.get_block().has_tag(&BlockTag::COPPER_CHESTS) {
        return state;
    }
    REGISTRY.blocks.copy_matching_properties(
        state,
        unified_copper_chest_block(state.get_block(), connected.get_block()),
    )
}

impl BlockBehavior for CopperChestBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(chest_state_for_placement(self.block, context))
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        update_shape(state, direction, neighbor_state)
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        recheck_chest_openers(state, world, pos);
    }

    fn use_without_item(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        ChestBlock::new(self.block, self.open_sound, self.close_sound)
            .open_menu(world, pos, state, player)
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        create_chest_block_entity(level, pos, state)
    }

    fn get_block_entity_ticker(
        &self,
        _world: &Arc<World>,
        _state: BlockStateId,
        block_entity_type: BlockEntityTypeRef,
    ) -> Option<BlockEntityTicker> {
        chest_block_entity_ticker(block_entity_type)
    }

    fn trigger_event(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        event: i32,
        open_count: i32,
    ) -> bool {
        chest_trigger_event(world, pos, event, open_count)
    }

    fn affect_neighbors_after_removal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _moved_by_piston: bool,
    ) {
        world.update_neighbor_for_output_signal(pos, state.get_block());
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }

    fn has_analog_output_signal(&self, _state: BlockStateId) -> bool {
        true
    }

    fn get_analog_output_signal(
        &self,
        _state: BlockStateId,
        world: &World,
        pos: BlockPos,
        _direction: Direction,
    ) -> i32 {
        container_signal(world, pos)
    }
}

/// Unwaxed copper chest behavior with random-tick oxidation.
#[block_behavior]
pub struct WeatheringCopperChestBlock {
    block: BlockRef,
    #[json_arg(r#enum = "WeatherState", json = "weather_state")]
    weathering: WeatheringCopper,
    #[json_arg(sound_events, json = "open_sound")]
    open_sound: SoundEventRef,
    #[json_arg(sound_events, json = "close_sound")]
    close_sound: SoundEventRef,
}

impl WeatheringCopperChestBlock {
    /// Creates an unwaxed copper chest behavior.
    #[must_use]
    pub const fn new(
        block: BlockRef,
        weather_state: WeatherState,
        open_sound: SoundEventRef,
        close_sound: SoundEventRef,
    ) -> Self {
        Self {
            block,
            weathering: WeatheringCopper::new(weather_state),
            open_sound,
            close_sound,
        }
    }
}

impl BlockBehavior for WeatheringCopperChestBlock {
    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        // Vanilla only weathers the left half, so a double chest oxidises once,
        // and skips chests with viewers so an open chest never changes block.
        if state.get_value(&BlockStateProperties::CHEST_TYPE) == ChestType::Right {
            return;
        }
        let chest_has_openers = world
            .get_block_entity(pos)
            .as_ref()
            .and_then(|entity| entity.downcast_ref::<ChestBlockEntity>())
            .is_some_and(|chest| chest.openers_counter().has_open_viewers(world, pos));
        if !chest_has_openers {
            self.weathering.change_over_time(state, world, pos);
        }
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(chest_state_for_placement(self.block, context))
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        update_shape(state, direction, neighbor_state)
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        recheck_chest_openers(state, world, pos);
    }

    fn use_without_item(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        ChestBlock::new(self.block, self.open_sound, self.close_sound)
            .open_menu(world, pos, state, player)
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        create_chest_block_entity(level, pos, state)
    }

    fn get_block_entity_ticker(
        &self,
        _world: &Arc<World>,
        _state: BlockStateId,
        block_entity_type: BlockEntityTypeRef,
    ) -> Option<BlockEntityTicker> {
        chest_block_entity_ticker(block_entity_type)
    }

    fn trigger_event(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        event: i32,
        open_count: i32,
    ) -> bool {
        chest_trigger_event(world, pos, event, open_count)
    }

    fn affect_neighbors_after_removal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _moved_by_piston: bool,
    ) {
        world.update_neighbor_for_output_signal(pos, state.get_block());
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }

    fn has_analog_output_signal(&self, _state: BlockStateId) -> bool {
        true
    }

    fn get_analog_output_signal(
        &self,
        _state: BlockStateId,
        world: &World,
        pos: BlockPos,
        _direction: Direction,
    ) -> i32 {
        container_signal(world, pos)
    }
}

/// Vanilla `CopperChestBlock.getFromCopperBlock` for copper-golem assembly.
#[cfg(test)]
fn state_from_copper_block(
    copper_block: BlockRef,
    facing: Direction,
    world: &World,
    pos: BlockPos,
) -> BlockStateId {
    use steel_registry::vanilla_blocks as blocks;

    let chest = if copper_block == &blocks::EXPOSED_COPPER {
        &blocks::EXPOSED_COPPER_CHEST
    } else if copper_block == &blocks::WEATHERED_COPPER {
        &blocks::WEATHERED_COPPER_CHEST
    } else if copper_block == &blocks::OXIDIZED_COPPER {
        &blocks::OXIDIZED_COPPER_CHEST
    } else if copper_block == &blocks::WAXED_COPPER_BLOCK {
        &blocks::WAXED_COPPER_CHEST
    } else if copper_block == &blocks::WAXED_EXPOSED_COPPER {
        &blocks::WAXED_EXPOSED_COPPER_CHEST
    } else if copper_block == &blocks::WAXED_WEATHERED_COPPER {
        &blocks::WAXED_WEATHERED_COPPER_CHEST
    } else if copper_block == &blocks::WAXED_OXIDIZED_COPPER {
        &blocks::WAXED_OXIDIZED_COPPER_CHEST
    } else {
        &blocks::COPPER_CHEST
    };
    state_for_golem_chest(chest, facing, world, pos)
}

/// Builds the golem chest after the caller saved its variant before clearing
/// the construction pattern.
pub(crate) fn state_for_golem_chest(
    chest: BlockRef,
    facing: Direction,
    world: &World,
    pos: BlockPos,
) -> BlockStateId {
    let state = chest
        .default_state()
        .set_value(&BlockStateProperties::HORIZONTAL_FACING, facing)
        .set_value(
            &BlockStateProperties::CHEST_TYPE,
            chest_type_at(world, pos, facing),
        );
    least_oxidized_chest_state(state, world, pos)
}

/// Vanilla `CopperChestBlock.getLeastOxidizedChestOfConnectedBlocks` block choice.
fn unified_copper_chest_block(placed: BlockRef, connected: BlockRef) -> BlockRef {
    let attributes = |block: BlockRef| {
        let unwaxed = get_normal_from_waxed_variant(block);
        let base = unwaxed.unwrap_or(block);
        get_weather_state(base).map(|weather| (weather, unwaxed.is_some(), base))
    };
    let (
        Some((placed_age, placed_waxed, placed_base)),
        Some((connected_age, connected_waxed, connected_base)),
    ) = (attributes(placed), attributes(connected))
    else {
        return placed;
    };
    let placed_candidate = if placed_waxed == connected_waxed {
        placed
    } else {
        placed_base
    };
    let connected_candidate = if placed_waxed == connected_waxed {
        connected
    } else {
        connected_base
    };
    if placed_age <= connected_age {
        placed_candidate
    } else {
        connected_candidate
    }
}

fn update_shape(
    mut state: BlockStateId,
    direction: Direction,
    neighbor_state: BlockStateId,
) -> BlockStateId {
    let neighbor_type = neighbor_state
        .get_block()
        .has_tag(&BlockTag::COPPER_CHESTS)
        .then(|| neighbor_state.try_get_value(&BlockStateProperties::CHEST_TYPE))
        .flatten();
    if let Some(neighbor_type) = &neighbor_type
        && direction.is_horizontal()
    {
        if state.get_value(&BlockStateProperties::CHEST_TYPE) == ChestType::Single
            && *neighbor_type != ChestType::Single
            && state.get_value(&BlockStateProperties::HORIZONTAL_FACING)
                == neighbor_state.get_value(&BlockStateProperties::HORIZONTAL_FACING)
            && connected_direction(neighbor_state) == direction.opposite()
        {
            let opposite_type = match neighbor_type {
                ChestType::Left => ChestType::Right,
                ChestType::Right => ChestType::Left,
                ChestType::Single => ChestType::Single,
            };
            state = state.set_value(&BlockStateProperties::CHEST_TYPE, opposite_type);
        }
    } else if connected_direction(state) == direction {
        state = state.set_value(&BlockStateProperties::CHEST_TYPE, ChestType::Single);
    }

    if neighbor_type.is_some()
        && state.get_value(&BlockStateProperties::CHEST_TYPE) != ChestType::Single
        && connected_direction(state) == direction
    {
        // `neighbourState.getBlock().withPropertiesOf(blockState)` in Vanilla:
        // adopt the connected block while copying this half's properties.
        return neighbor_state.with_properties_of(state);
    }
    state
}

fn connected_direction(state: BlockStateId) -> Direction {
    let facing = state.get_value(&BlockStateProperties::HORIZONTAL_FACING);
    if state.get_value(&BlockStateProperties::CHEST_TYPE) == ChestType::Left {
        facing.rotate_y_clockwise()
    } else {
        facing.rotate_y_counter_clockwise()
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::vanilla_blocks;
    use steel_registry::vanilla_items;
    use steel_utils::ChunkPos;
    use steel_utils::types::{InteractionHand, UpdateFlags};

    use super::*;
    use crate::behavior::{BLOCK_BEHAVIORS, BlockItem, PlacementOrientation, PlacementSource};
    use crate::bootstrap::init_globals;
    use crate::inventory::lock::ContainerRef;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use steel_registry::item_stack::ItemStack;

    const COPPER_CHESTS: [BlockRef; 8] = [
        &vanilla_blocks::COPPER_CHEST,
        &vanilla_blocks::EXPOSED_COPPER_CHEST,
        &vanilla_blocks::WEATHERED_COPPER_CHEST,
        &vanilla_blocks::OXIDIZED_COPPER_CHEST,
        &vanilla_blocks::WAXED_COPPER_CHEST,
        &vanilla_blocks::WAXED_EXPOSED_COPPER_CHEST,
        &vanilla_blocks::WAXED_WEATHERED_COPPER_CHEST,
        &vanilla_blocks::WAXED_OXIDIZED_COPPER_CHEST,
    ];

    #[test]
    fn every_copper_chest_creates_a_container_and_comparator_output() {
        init_globals();
        let fixture = fresh_test_world("all_copper_chest_block_entities");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        for (index, block) in COPPER_CHESTS.into_iter().enumerate() {
            let pos = BlockPos::new(index as i32, 64, 0);
            let state = block.default_state();
            assert!(world.set_block(pos, state, UpdateFlags::UPDATE_ALL));
            let entity = world
                .get_block_entity(pos)
                .unwrap_or_else(|| panic!("missing block entity for {}", block.key));
            assert!(entity.downcast_ref::<ChestBlockEntity>().is_some());
            let container = entity.container_ref().expect("chest container");
            assert_eq!(container.lock().get_container_size(), 27);
            container
                .lock()
                .set_item(0, ItemStack::with_count(&vanilla_items::STONE, 64));

            let behavior = BLOCK_BEHAVIORS.get_behavior(block);
            assert!(behavior.trigger_event(state, world, pos, 1, 1));
            assert!(!behavior.trigger_event(state, world, pos, 2, 1));
            assert!(!behavior.is_pathfindable(state, PathComputationType::Land));
            assert!(!behavior.is_pathfindable(state, PathComputationType::Air));
            assert!(!behavior.is_pathfindable(state, PathComputationType::Water));
            assert!(behavior.has_analog_output_signal(state));
            assert_eq!(
                behavior.get_analog_output_signal(state, world, pos, Direction::North),
                1,
                "one full stack in 27 slots for {}",
                block.key,
            );
        }
    }

    fn placement_hit(
        world: &Arc<World>,
        target: BlockPos,
        clicked_face: Direction,
    ) -> BlockHitResult {
        let hit_pos = clicked_face.opposite().relative(target);
        if world.get_block_state(hit_pos).is_air() {
            world.set_block(
                hit_pos,
                vanilla_blocks::STONE.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
        BlockHitResult {
            location: glam::DVec3::new(
                f64::from(target.x()) + 0.5,
                f64::from(target.y()),
                f64::from(target.z()) + 0.5,
            ),
            direction: clicked_face,
            block_pos: hit_pos,
            miss: false,
            inside: false,
            world_border_hit: false,
        }
    }

    fn placed_state(
        world: &Arc<World>,
        block: BlockRef,
        target: BlockPos,
        clicked_face: Direction,
        secondary_use: bool,
    ) -> BlockStateId {
        let hit = placement_hit(world, target, clicked_face);
        let mut stack = ItemStack::empty();
        let source = PlacementSource::direct(
            None,
            InteractionHand::MainHand,
            &mut stack,
            PlacementOrientation::Directional {
                direction: Direction::South,
            },
            secondary_use,
        );
        let context = BlockPlaceContext::new(world, source, &hit);
        chest_state_for_placement(block, &context)
    }

    fn place_chest(
        world: &Arc<World>,
        block: BlockRef,
        target: BlockPos,
        secondary_use: bool,
    ) -> BlockStateId {
        let hit = placement_hit(world, target, Direction::Up);
        let mut stack = ItemStack::with_count(REGISTRY.items.by_block(block), 1);
        let source = PlacementSource::direct(
            None,
            InteractionHand::MainHand,
            &mut stack,
            PlacementOrientation::Directional {
                direction: Direction::South,
            },
            secondary_use,
        );
        let context = BlockPlaceContext::new(world, source, &hit);
        assert_eq!(
            BlockItem::new(block).place(context),
            InteractionResult::Success
        );
        assert!(stack.is_empty());
        world.get_block_state(target)
    }

    #[test]
    fn copper_chest_placement_faces_the_placer_and_honors_secondary_use() {
        init_globals();
        let fixture = fresh_test_world("copper_chest_placement_rules");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let target = BlockPos::new(4, 64, 4);
        let facing_north = vanilla_blocks::COPPER_CHEST
            .default_state()
            .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::North);
        world.set_block(target.east(), facing_north, UpdateFlags::UPDATE_ALL);

        let paired = placed_state(
            world,
            &vanilla_blocks::COPPER_CHEST,
            target,
            Direction::Up,
            false,
        );
        assert_eq!(
            paired.get_value(&BlockStateProperties::HORIZONTAL_FACING),
            Direction::North,
            "looking south places a chest facing north toward the placer",
        );
        assert_eq!(
            paired.get_value(&BlockStateProperties::CHEST_TYPE),
            ChestType::Left,
        );

        let sneaking = placed_state(
            world,
            &vanilla_blocks::COPPER_CHEST,
            target.west(),
            Direction::Up,
            true,
        );
        assert_eq!(
            sneaking.get_value(&BlockStateProperties::CHEST_TYPE),
            ChestType::Single,
        );

        let side_clicked = placed_state(
            world,
            &vanilla_blocks::COPPER_CHEST,
            target,
            Direction::West,
            true,
        );
        assert_eq!(
            side_clicked.get_value(&BlockStateProperties::HORIZONTAL_FACING),
            Direction::North,
        );
        assert_eq!(
            side_clicked.get_value(&BlockStateProperties::CHEST_TYPE),
            ChestType::Left,
        );
    }

    #[test]
    fn full_sneaking_placement_keeps_adjacent_copper_chests_single() {
        init_globals();
        let fixture = fresh_test_world("copper_chest_full_sneaking_placement");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        for (index, block) in [
            &vanilla_blocks::COPPER_CHEST,
            &vanilla_blocks::WAXED_COPPER_CHEST,
        ]
        .into_iter()
        .enumerate()
        {
            let x = 2 + index as i32 * 6;
            let sneak_east = BlockPos::new(x + 1, 64, 4);
            let sneak_west = BlockPos::new(x, 64, 4);
            place_chest(world, block, sneak_east, false);
            place_chest(world, block, sneak_west, true);
            for pos in [sneak_west, sneak_east] {
                let state = world.get_block_state(pos);
                assert_eq!(
                    state.get_value(&BlockStateProperties::CHEST_TYPE),
                    ChestType::Single,
                    "secondary use must survive the complete BlockItem::place path",
                );
                assert_eq!(
                    state.get_value(&BlockStateProperties::HORIZONTAL_FACING),
                    Direction::North,
                );
            }

            let pair_east = BlockPos::new(x + 1, 64, 8);
            let pair_west = BlockPos::new(x, 64, 8);
            place_chest(world, block, pair_east, false);
            place_chest(world, block, pair_west, false);
            assert_eq!(
                world
                    .get_block_state(pair_west)
                    .get_value(&BlockStateProperties::CHEST_TYPE),
                ChestType::Left,
            );
            assert_eq!(
                world
                    .get_block_state(pair_east)
                    .get_value(&BlockStateProperties::CHEST_TYPE),
                ChestType::Right,
            );
        }
    }

    #[test]
    fn connected_pair_uses_least_oxidized_variant_and_unwaxes_on_mismatch() {
        init_globals();
        let cases = [
            (
                &vanilla_blocks::WAXED_OXIDIZED_COPPER_CHEST,
                &vanilla_blocks::WEATHERED_COPPER_CHEST,
                &vanilla_blocks::WEATHERED_COPPER_CHEST,
            ),
            (
                &vanilla_blocks::OXIDIZED_COPPER_CHEST,
                &vanilla_blocks::WAXED_COPPER_CHEST,
                &vanilla_blocks::COPPER_CHEST,
            ),
            (
                &vanilla_blocks::WAXED_WEATHERED_COPPER_CHEST,
                &vanilla_blocks::WAXED_OXIDIZED_COPPER_CHEST,
                &vanilla_blocks::WAXED_WEATHERED_COPPER_CHEST,
            ),
            (
                &vanilla_blocks::EXPOSED_COPPER_CHEST,
                &vanilla_blocks::COPPER_CHEST,
                &vanilla_blocks::COPPER_CHEST,
            ),
        ];
        for (placed, connected, expected) in cases {
            assert_eq!(unified_copper_chest_block(placed, connected), expected);
            assert_eq!(unified_copper_chest_block(connected, placed), expected);
        }
    }

    #[test]
    fn copper_golem_conversion_pairs_and_normalizes_with_an_adjacent_chest() {
        init_globals();
        let fixture = fresh_test_world("copper_golem_chest_normalization");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(4, 64, 4);
        world.set_block(
            pos.east(),
            vanilla_blocks::WAXED_OXIDIZED_COPPER_CHEST
                .default_state()
                .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::North),
            UpdateFlags::UPDATE_ALL,
        );

        let state = state_from_copper_block(
            &vanilla_blocks::WEATHERED_COPPER,
            Direction::North,
            world,
            pos,
        );
        assert_eq!(state.get_block(), &vanilla_blocks::WEATHERED_COPPER_CHEST);
        assert_eq!(
            state.get_value(&BlockStateProperties::CHEST_TYPE),
            ChestType::Left,
        );
    }

    #[test]
    fn connecting_mixed_copper_chests_preserves_the_existing_block_entity_and_items() {
        init_globals();
        let fixture = fresh_test_world("copper_chest_pair_preserves_entity");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let placed_pos = BlockPos::new(4, 64, 4);
        let connected_pos = placed_pos.east();
        let facing = |block: BlockRef| {
            block
                .default_state()
                .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::North)
        };
        let connected_state = facing(&vanilla_blocks::WEATHERED_COPPER_CHEST);
        world.set_block(connected_pos, connected_state, UpdateFlags::UPDATE_ALL);
        let original_entity = world
            .get_block_entity(connected_pos)
            .expect("connected chest entity");
        let original_container = ContainerRef::from_block_entity(Arc::clone(&original_entity))
            .expect("connected chest container");
        original_container
            .lock()
            .set_item(7, ItemStack::with_count(&vanilla_items::DIAMOND, 3));
        place_chest(
            world,
            &vanilla_blocks::WAXED_OXIDIZED_COPPER_CHEST,
            placed_pos,
            false,
        );

        for (pos, expected_type) in [
            (placed_pos, ChestType::Left),
            (connected_pos, ChestType::Right),
        ] {
            let state = world.get_block_state(pos);
            assert_eq!(state.get_block(), &vanilla_blocks::WEATHERED_COPPER_CHEST);
            assert_eq!(
                state.get_value(&BlockStateProperties::CHEST_TYPE),
                expected_type
            );
        }
        let retained = world
            .get_block_entity(connected_pos)
            .expect("retained chest entity");
        assert!(Arc::ptr_eq(&original_entity, &retained));
        assert_eq!(original_container.lock().get_item(7).count(), 3);
        assert_eq!(
            super::super::chest_container::chest_containers_at(world, placed_pos, true)
                .expect("composed copper chest")
                .len(),
            2,
        );
    }
}
