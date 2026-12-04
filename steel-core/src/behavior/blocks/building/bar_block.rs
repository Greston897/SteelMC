//! bar block behavior implementation.
//!
//! bars connect to adjacent bars, bar solid blocks.

use std::sync::Arc;
use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, BoolProperty, Direction};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, BlockStateId};

use crate::behavior::block::{BlockBehavior, schedule_water_tick_if_waterlogged};
use crate::behavior::blocks::WeatherState;
use crate::behavior::blocks::building::WeatheringCopper;
use crate::behavior::blocks::utils::is_excluded_for_connection;
use crate::behavior::context::BlockPlaceContext;
use crate::entity::ai::path::PathComputationType;
use crate::world::{LevelReader, ScheduledTickAccess, World};

/// Behavior for bar blocks.
///
/// bars have 4 boolean properties (north, east, south, west) that indicate
/// whether the bar connects in that direction. A bar connects to:
/// - Other bars of the same type
/// - bar gates facing the appropriate direction
/// - Blocks with a sturdy face on the connecting side
#[block_behavior]
pub struct IronBarsBlock {
    block: BlockRef,
}

/// North connection property.
const NORTH: &BoolProperty = &BlockStateProperties::NORTH;
/// East connection property.
const EAST: &BoolProperty = &BlockStateProperties::EAST;
/// South connection property.
const SOUTH: &BoolProperty = &BlockStateProperties::SOUTH;
/// West connection property.
const WEST: &BoolProperty = &BlockStateProperties::WEST;
/// Waterlogged property.
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

impl IronBarsBlock {
    /// Creates a new bar block behavior for the given block.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for IronBarsBlock {
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        update_shape(world, state, neighbor_state, neighbor_pos, direction)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(
            get_connection_state(self.block, context.world, &context.place_pos())
                .set_value(WATERLOGGED, context.is_water_source()),
        )
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }
}

/// Behavior for copper bar blocks.
///
/// bars have 4 boolean properties (north, east, south, west) that indicate
/// whether the bar connects in that direction. A bar connects to:
/// - Other bars of the same type
/// - bar gates facing the appropriate direction
/// - Blocks with a sturdy face on the connecting side
#[block_behavior]
pub struct WeatheringCopperBarsBlock {
    block: BlockRef,
    #[json_arg(r#enum = "WeatherState", json = "weather_state")]
    weathering: WeatheringCopper,
}

impl WeatheringCopperBarsBlock {
    /// Creates a new bar block behavior for the given block.
    #[must_use]
    pub const fn new(block: BlockRef, weather_state: WeatherState) -> Self {
        Self {
            block,
            weathering: WeatheringCopper::new(weather_state),
        }
    }
}

impl BlockBehavior for WeatheringCopperBarsBlock {
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        update_shape(world, state, neighbor_state, neighbor_pos, direction)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(
            get_connection_state(self.block, context.world, &context.place_pos())
                .set_value(WATERLOGGED, context.is_water_source()),
        )
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.weathering.change_over_time(state, world, pos);
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }
}

/// Checks if this bar should connect to the given neighbor state.
fn connects_to(
    world: &dyn LevelReader,
    neighbor_state: BlockStateId,
    neighbor_pos: BlockPos,
    direction: Direction,
) -> bool {
    let neighbor_block = neighbor_state.get_block();
    let excluded = is_excluded_for_connection(neighbor_block);
    (!excluded && world.is_face_sturdy(neighbor_state, neighbor_pos, direction.opposite()))
        || neighbor_block.has_tag(&BlockTag::BARS)
        || neighbor_block.has_tag(&BlockTag::WALLS)
        || neighbor_block.has_tag(&BlockTag::C_GLASS_PANES)
}

/// Gets the connection state for a position by checking all 4 horizontal neighbors.
pub(crate) fn get_connection_state(block: BlockRef, world: &World, pos: &BlockPos) -> BlockStateId {
    let mut state = block.default_state();

    // Check north
    let north_pos = Direction::North.relative(*pos);
    let north_state = world.get_block_state(north_pos);
    let connects_north = connects_to(world, north_state, north_pos, Direction::North);
    state = state.set_value(NORTH, connects_north);

    // Check east
    let east_pos = Direction::East.relative(*pos);
    let east_state = world.get_block_state(east_pos);
    let connects_east = connects_to(world, east_state, east_pos, Direction::East);
    state = state.set_value(EAST, connects_east);

    // Check south
    let south_pos = Direction::South.relative(*pos);
    let south_state = world.get_block_state(south_pos);
    let connects_south = connects_to(world, south_state, south_pos, Direction::South);
    state = state.set_value(SOUTH, connects_south);

    // Check west
    let west_pos = Direction::West.relative(*pos);
    let west_state = world.get_block_state(west_pos);
    let connects_west = connects_to(world, west_state, west_pos, Direction::West);
    state = state.set_value(WEST, connects_west);

    state
}

pub(crate) fn update_shape(
    world: &dyn LevelReader,
    state: BlockStateId,
    neighbor_state: BlockStateId,
    neighbor_pos: BlockPos,
    direction: Direction,
) -> BlockStateId {
    match direction {
        Direction::North => {
            let connects = connects_to(world, neighbor_state, neighbor_pos, Direction::North);
            state.set_value(NORTH, connects)
        }
        Direction::East => {
            let connects = connects_to(world, neighbor_state, neighbor_pos, Direction::East);
            state.set_value(EAST, connects)
        }
        Direction::South => {
            let connects = connects_to(world, neighbor_state, neighbor_pos, Direction::South);
            state.set_value(SOUTH, connects)
        }
        Direction::West => {
            let connects = connects_to(world, neighbor_state, neighbor_pos, Direction::West);
            state.set_value(WEST, connects)
        }
        Direction::Up | Direction::Down => state,
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::blocks::properties::{BlockStateProperties, Direction};
    use steel_registry::vanilla_block_tags::BlockTag;
    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::{BLOCK_BEHAVIORS, init_behaviors};
    use crate::test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk};

    fn bars_world(name: &str) -> (TestWorld, BlockPos) {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world(name);
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));
        (fixture, BlockPos::new(8, 64, 8))
    }

    /// Vanilla `IronBarsBlock.connectsTo`: bars join other bars, walls, glass
    /// panes and sturdy faces, and never leaves.
    #[test]
    fn bars_connect_to_the_vanilla_categories() {
        let (fixture, pos) = bars_world("bars_connect");
        let world = &fixture.world;
        let neighbour = pos.north();

        assert!(
            !connects_to(
                world.as_ref(),
                vanilla_blocks::AIR.default_state(),
                neighbour,
                Direction::North
            ),
            "air never connects"
        );
        assert!(
            connects_to(
                world.as_ref(),
                vanilla_blocks::IRON_BARS.default_state(),
                neighbour,
                Direction::North
            ),
            "bars connect to bars"
        );
        assert!(
            connects_to(
                world.as_ref(),
                vanilla_blocks::COBBLESTONE_WALL.default_state(),
                neighbour,
                Direction::North
            ),
            "bars connect to walls"
        );
        assert!(
            connects_to(
                world.as_ref(),
                vanilla_blocks::GLASS_PANE.default_state(),
                neighbour,
                Direction::North
            ),
            "bars connect to glass panes"
        );
        assert!(
            !connects_to(
                world.as_ref(),
                vanilla_blocks::OAK_LEAVES.default_state(),
                neighbour,
                Direction::North
            ),
            "leaves are excluded even though the shape is solid"
        );

        // A sturdy block placed in the world connects through its face.
        assert!(world.set_block(
            neighbour,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE
        ));
        let stone = world.get_block_state(neighbour);
        assert!(connects_to(world.as_ref(), stone, neighbour, Direction::North));
    }

    /// Vanilla `IronBarsBlock.getConnectionState` reads all four horizontal
    /// neighbours and leaves the vertical axes alone.
    #[test]
    fn connection_state_reads_every_horizontal_neighbour() {
        let (fixture, pos) = bars_world("bars_state");
        let world = &fixture.world;
        let stone = vanilla_blocks::STONE.default_state();

        for direction in [Direction::North, Direction::South] {
            assert!(world.set_block(
                direction.relative(pos),
                stone,
                UpdateFlags::UPDATE_NONE
            ));
        }

        let state = get_connection_state(vanilla_blocks::IRON_BARS, world, &pos);
        assert_eq!(state.get_value(&BlockStateProperties::NORTH), true);
        assert_eq!(state.get_value(&BlockStateProperties::SOUTH), true);
        assert_eq!(state.get_value(&BlockStateProperties::EAST), false);
        assert_eq!(state.get_value(&BlockStateProperties::WEST), false);
    }

    /// Vanilla `IronBarsBlock.updateShape` only updates the axis it was told
    /// about, and the vertical directions change nothing.
    #[test]
    fn update_shape_touches_only_the_reported_axis() {
        let (fixture, pos) = bars_world("bars_update");
        let world = &fixture.world;
        let bars = vanilla_blocks::IRON_BARS.default_state();
        let east_pos = pos.east();

        let west_connected = update_shape(
            world.as_ref(),
            bars,
            vanilla_blocks::STONE.default_state(),
            east_pos,
            Direction::East,
        );
        assert_eq!(west_connected.get_value(&BlockStateProperties::EAST), true);
        assert_eq!(west_connected.get_value(&BlockStateProperties::NORTH), false);
        assert_eq!(west_connected.get_value(&BlockStateProperties::SOUTH), false);
        assert_eq!(west_connected.get_value(&BlockStateProperties::WEST), false);

        for direction in [Direction::Up, Direction::Down] {
            assert_eq!(
                update_shape(
                    world.as_ref(),
                    bars,
                    vanilla_blocks::STONE.default_state(),
                    pos.above(),
                    direction
                ),
                bars,
                "vertical neighbours must not touch the shape"
            );
        }

        let cleared = update_shape(
            world.as_ref(),
            west_connected,
            vanilla_blocks::AIR.default_state(),
            east_pos,
            Direction::East,
        );
        assert_eq!(cleared.get_value(&BlockStateProperties::EAST), false);
    }

    /// Vanilla bars never block pathfinding, and both bar behaviours share the
    /// same rule.
    #[test]
    fn bars_are_not_pathfindable() {
        init_vanilla_registry();
        init_behaviors();
        for block in [vanilla_blocks::IRON_BARS, vanilla_blocks::COPPER_BARS] {
            let behavior = BLOCK_BEHAVIORS.get_behavior(block);
            for computation_type in [
                PathComputationType::Land,
                PathComputationType::Water,
                PathComputationType::Air,
            ] {
                assert!(
                    !behavior.is_pathfindable(block.default_state(), computation_type),
                    "{:?} must not be pathfindable",
                    block.key
                );
            }
        }
    }

    /// Vanilla `IronBarsBlock` never drops the `waterlogged` property while it
    /// recomputes its connections.
    #[test]
    fn shape_updates_keep_the_waterlogged_property() {
        let (fixture, pos) = bars_world("bars_waterlogged");
        let world = &fixture.world;
        let waterlogged = vanilla_blocks::IRON_BARS
            .default_state()
            .set_value(&BlockStateProperties::WATERLOGGED, true);

        let updated = update_shape(
            world.as_ref(),
            waterlogged,
            vanilla_blocks::STONE.default_state(),
            pos.north(),
            Direction::North,
        );
        assert_eq!(
            updated.get_value(&BlockStateProperties::WATERLOGGED),
            true
        );
        assert_eq!(updated.get_value(&BlockStateProperties::NORTH), true);
    }

    /// The tag-based categories the behaviour relies on are present in the
    /// synced vanilla data.
    #[test]
    fn the_bar_tags_are_populated() {
        init_vanilla_registry();
        assert!(vanilla_blocks::IRON_BARS.has_tag(&BlockTag::BARS));
        assert!(vanilla_blocks::COBBLESTONE_WALL.has_tag(&BlockTag::WALLS));
    }
}
