//! Wall block behavior implementation.
//!
//! Walls connect to adjacent walls, bars, fence gates and solid blocks. Each
//! horizontal side has a [`WallSide`] (none/low/tall) and an `UP` post flag.

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{
    BlockStateProperties, BoolProperty, Direction, EnumProperty, WallSide,
};
use steel_registry::blocks::shapes::{OffsetVoxelShape, offset_face_rectangles_cover};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, BlockStateId};

use crate::behavior::block::{BlockBehavior, schedule_water_tick_if_waterlogged};
use crate::behavior::blocks::building::FenceGateBlock;
use crate::behavior::blocks::utils::is_excluded_for_connection;
use crate::behavior::context::BlockPlaceContext;
use crate::entity::ai::path::PathComputationType;
use crate::world::{LevelReader as _, ScheduledTickAccess};

/// Behavior for wall blocks.
///
/// Walls have four [`WallSide`] properties (north, east, south, west) plus an
/// `UP` post flag and a `WATERLOGGED` flag. A wall connects to:
/// - Other walls
/// - Iron bars
/// - Fence gates facing the appropriate direction
/// - Blocks with a sturdy face on the connecting side
#[block_behavior]
pub struct WallBlock {
    block: BlockRef,
}

/// Post (center column) property.
const UP: &BoolProperty = &BlockStateProperties::UP;
/// North connection property.
const NORTH: &EnumProperty<WallSide> = &BlockStateProperties::NORTH_WALL;
/// East connection property.
const EAST: &EnumProperty<WallSide> = &BlockStateProperties::EAST_WALL;
/// South connection property.
const SOUTH: &EnumProperty<WallSide> = &BlockStateProperties::SOUTH_WALL;
/// West connection property.
const WEST: &EnumProperty<WallSide> = &BlockStateProperties::WEST_WALL;
/// Waterlogged property.
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

// Vanilla TEST_SHAPE_POST = Block.column(2.0, 0.0, 16.0), projected onto the DOWN face.
const POST_X_MIN: f64 = 7.0 / 16.0;
const POST_X_MAX: f64 = 9.0 / 16.0;
const POST_Z_MIN: f64 = 7.0 / 16.0;
const POST_Z_MAX: f64 = 9.0 / 16.0;

// Vanilla TEST_SHAPES_WALL = Shapes.rotateHorizontal(Block.boxZ(2.0, 16.0, 0.0, 9.0)),
// projected onto the DOWN face per direction.
const WALL_ARM_MIN: f64 = 7.0 / 16.0;
const WALL_ARM_MAX: f64 = 9.0 / 16.0;
const WALL_ARM_EXTENT: f64 = 9.0 / 16.0;

impl WallBlock {
    /// Creates a new wall block behavior for the given block.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }
}

impl BlockBehavior for WallBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let world = context.world;
        let pos = context.place_pos();

        let north_pos = Direction::North.relative(pos);
        let east_pos = Direction::East.relative(pos);
        let south_pos = Direction::South.relative(pos);
        let west_pos = Direction::West.relative(pos);
        let top_pos = Direction::Up.relative(pos);

        let north_state = world.get_block_state(north_pos);
        let east_state = world.get_block_state(east_pos);
        let south_state = world.get_block_state(south_pos);
        let west_state = world.get_block_state(west_pos);
        let top_state = world.get_block_state(top_pos);

        // Vanilla checks the neighbor's face that points back at the wall,
        // i.e. the opposite of the direction toward the neighbor.
        let north = connects_to(
            north_state,
            world.is_face_sturdy(north_state, north_pos, Direction::South),
            Direction::South,
        );
        let east = connects_to(
            east_state,
            world.is_face_sturdy(east_state, east_pos, Direction::West),
            Direction::West,
        );
        let south = connects_to(
            south_state,
            world.is_face_sturdy(south_state, south_pos, Direction::North),
            Direction::North,
        );
        let west = connects_to(
            west_state,
            world.is_face_sturdy(west_state, west_pos, Direction::East),
            Direction::East,
        );

        let state = self
            .block
            .default_state()
            .set_value(WATERLOGGED, context.is_water_source());

        Some(update_wall_state(
            state, top_pos, top_state, north, east, south, west,
        ))
    }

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

        match direction {
            // Base behavior: nothing below changes a wall's shape.
            Direction::Down => state,
            Direction::Up => top_update(state, neighbor_pos, neighbor_state),
            _ => side_update(world, pos, state, neighbor_pos, neighbor_state, direction),
        }
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }
}

/// Whether the wall is connected on the given side.
fn is_connected(state: BlockStateId, side: &EnumProperty<WallSide>) -> bool {
    state.get_value(side) != WallSide::None
}

/// `face_solid` is whether the neighbor has a sturdy face pointing back at
/// the wall; `direction` is that same (opposite-to-neighbor) direction.
fn connects_to(neighbor_state: BlockStateId, face_solid: bool, direction: Direction) -> bool {
    let block = neighbor_state.get_block();
    let connected_fence_gate = block.has_tag(&BlockTag::FENCE_GATES)
        && FenceGateBlock::connects_to_direction(neighbor_state, direction);

    block.has_tag(&BlockTag::WALLS)
        || (!is_excluded_for_connection(block) && face_solid)
        || block.has_tag(&BlockTag::BARS)
        || block.has_tag(&BlockTag::C_GLASS_PANES)
        || connected_fence_gate
}

fn top_update(state: BlockStateId, top_pos: BlockPos, top_neighbor: BlockStateId) -> BlockStateId {
    let north = is_connected(state, NORTH);
    let east = is_connected(state, EAST);
    let south = is_connected(state, SOUTH);
    let west = is_connected(state, WEST);
    update_wall_state(state, top_pos, top_neighbor, north, east, south, west)
}

fn side_update(
    world: &dyn ScheduledTickAccess,
    pos: BlockPos,
    state: BlockStateId,
    neighbor_pos: BlockPos,
    neighbor: BlockStateId,
    direction: Direction,
) -> BlockStateId {
    let opposite = direction.opposite();
    let connected = connects_to(
        neighbor,
        world.is_face_sturdy(neighbor, neighbor_pos, opposite),
        opposite,
    );

    let north = if direction == Direction::North {
        connected
    } else {
        is_connected(state, NORTH)
    };
    let east = if direction == Direction::East {
        connected
    } else {
        is_connected(state, EAST)
    };
    let south = if direction == Direction::South {
        connected
    } else {
        is_connected(state, SOUTH)
    };
    let west = if direction == Direction::West {
        connected
    } else {
        is_connected(state, WEST)
    };

    let above = Direction::Up.relative(pos);
    let above_state = world.get_block_state(above);
    update_wall_state(state, above, above_state, north, east, south, west)
}

/// Vanilla `WallBlock.updateShape` (private side/post helper).
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "mirrors vanilla WallBlock north/east/south/west signature"
)]
fn update_wall_state(
    state: BlockStateId,
    top_pos: BlockPos,
    top_neighbor: BlockStateId,
    north: bool,
    east: bool,
    south: bool,
    west: bool,
) -> BlockStateId {
    let above_shape = top_neighbor.get_collision_shape_at(top_pos);
    let sides = update_sides(state, above_shape, north, east, south, west);
    sides.set_value(UP, should_raise_post(sides, top_neighbor, above_shape))
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "mirrors vanilla WallBlock north/east/south/west signature"
)]
fn update_sides(
    state: BlockStateId,
    above_shape: OffsetVoxelShape,
    north: bool,
    east: bool,
    south: bool,
    west: bool,
) -> BlockStateId {
    state
        .set_value(
            NORTH,
            make_wall_state(
                north,
                above_shape,
                WALL_ARM_MIN,
                WALL_ARM_MAX,
                0.0,
                WALL_ARM_EXTENT,
            ),
        )
        .set_value(
            EAST,
            make_wall_state(
                east,
                above_shape,
                WALL_ARM_MIN,
                1.0,
                WALL_ARM_MIN,
                WALL_ARM_MAX,
            ),
        )
        .set_value(
            SOUTH,
            make_wall_state(
                south,
                above_shape,
                WALL_ARM_MIN,
                WALL_ARM_MAX,
                WALL_ARM_MIN,
                1.0,
            ),
        )
        .set_value(
            WEST,
            make_wall_state(
                west,
                above_shape,
                0.0,
                WALL_ARM_EXTENT,
                WALL_ARM_MIN,
                WALL_ARM_MAX,
            ),
        )
}

fn make_wall_state(
    connects_to_side: bool,
    above_shape: OffsetVoxelShape,
    x_min: f64,
    x_max: f64,
    z_min: f64,
    z_max: f64,
) -> WallSide {
    if !connects_to_side {
        return WallSide::None;
    }
    if is_covered(above_shape, x_min, x_max, z_min, z_max) {
        WallSide::Tall
    } else {
        WallSide::Low
    }
}

fn should_raise_post(
    state: BlockStateId,
    top_neighbor: BlockStateId,
    above_shape: OffsetVoxelShape,
) -> bool {
    let top_neighbor_has_post = top_neighbor.get_block().has_tag(&BlockTag::WALLS)
        && top_neighbor.try_get_value(UP).unwrap_or(false);
    if top_neighbor_has_post {
        return true;
    }

    let north_wall = state.get_value(NORTH);
    let south_wall = state.get_value(SOUTH);
    let east_wall = state.get_value(EAST);
    let west_wall = state.get_value(WEST);

    let north_none = north_wall == WallSide::None;
    let south_none = south_wall == WallSide::None;
    let east_none = east_wall == WallSide::None;
    let west_none = west_wall == WallSide::None;

    let has_corner = (north_none && south_none && west_none && east_none)
        || (north_none != south_none)
        || (west_none != east_none);
    if has_corner {
        return true;
    }

    let has_high_wall = (north_wall == WallSide::Tall && south_wall == WallSide::Tall)
        || (east_wall == WallSide::Tall && west_wall == WallSide::Tall);
    if has_high_wall {
        return false;
    }

    top_neighbor
        .get_block()
        .has_tag(&BlockTag::WALL_POST_OVERRIDE)
        || is_covered(above_shape, POST_X_MIN, POST_X_MAX, POST_Z_MIN, POST_Z_MAX)
}

/// Checks whether the block above's collision shape fully covers a test
/// rectangle on its DOWN face.
fn is_covered(
    above_shape: OffsetVoxelShape,
    x_min: f64,
    x_max: f64,
    z_min: f64,
    z_max: f64,
) -> bool {
    offset_face_rectangles_cover(above_shape, Direction::Down, x_min, x_max, z_min, z_max)
}

#[cfg(test)]
mod tests {
    use steel_registry::blocks::shapes::{OffsetVoxelShape, VoxelShape};
    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos, Direction};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    /// Vanilla `WallBlock.canConnect`/`connectsTo`: a solid neighbour's face
    /// pointing back at the wall connects, a non-sturdy one does not.
    #[test]
    fn connection_rules_match_vanilla_categories() {
        init_vanilla_registry();
        assert!(
            connects_to(
                vanilla_blocks::STONE.default_state(),
                true,
                Direction::South
            ),
            "a sturdy face must connect"
        );
        assert!(
            !connects_to(
                vanilla_blocks::STONE.default_state(),
                false,
                Direction::South
            ),
            "a non-sturdy face must not connect"
        );
        assert!(
            connects_to(
                vanilla_blocks::COBBLESTONE_WALL.default_state(),
                false,
                Direction::South
            ),
            "walls connect to walls regardless of face visibility"
        );
        assert!(
            connects_to(
                vanilla_blocks::IRON_BARS.default_state(),
                false,
                Direction::South
            ),
            "bars connect without a sturdy face"
        );
        assert!(
            connects_to(
                vanilla_blocks::GLASS_PANE.default_state(),
                false,
                Direction::South
            ),
            "glass panes connect without a sturdy face"
        );
        assert!(
            !connects_to(
                vanilla_blocks::OAK_LEAVES.default_state(),
                false,
                Direction::South
            ),
            "leaves are excluded from connection even when the shape is solid"
        );
    }

    /// Vanilla `WallBlock.makeWallState`: an uncovered arm is `low`, a covered
    /// one `tall`, and no connection is `none`.
    #[test]
    fn wall_side_depends_on_the_block_above() {
        let uncovered = OffsetVoxelShape::without_offset(VoxelShape::EMPTY);
        assert_eq!(
            make_wall_state(false, uncovered, 0.4375, 0.5625, 0.0, 0.5625),
            WallSide::None
        );
        assert_eq!(
            make_wall_state(true, uncovered, 0.4375, 0.5625, 0.0, 0.5625),
            WallSide::Low
        );

        let covered = OffsetVoxelShape::without_offset(VoxelShape::FULL_BLOCK);
        assert_eq!(
            make_wall_state(true, covered, 0.4375, 0.5625, 0.0, 0.5625),
            WallSide::Tall
        );
    }

    /// Vanilla `WallBlock.shouldRaisePost`: an isolated wall keeps its post, a
    /// straight run of tall walls drops it, and a post override above always
    /// raises it.
    #[test]
    fn post_raising_matches_vanilla_rules() {
        let empty = OffsetVoxelShape::without_offset(VoxelShape::EMPTY);
        let state = vanilla_blocks::COBBLESTONE_WALL
            .default_state()
            .set_value(NORTH, WallSide::None)
            .set_value(EAST, WallSide::None)
            .set_value(SOUTH, WallSide::None)
            .set_value(WEST, WallSide::None);
        assert!(
            should_raise_post(state, vanilla_blocks::AIR.default_state(), empty),
            "an isolated wall is a post"
        );

        let straight = vanilla_blocks::COBBLESTONE_WALL
            .default_state()
            .set_value(NORTH, WallSide::Tall)
            .set_value(SOUTH, WallSide::Tall);
        assert!(
            !should_raise_post(straight, vanilla_blocks::AIR.default_state(), empty),
            "two faces of tall wall drop the post"
        );

        let corner = vanilla_blocks::COBBLESTONE_WALL
            .default_state()
            .set_value(NORTH, WallSide::Low)
            .set_value(EAST, WallSide::Low)
            .set_value(SOUTH, WallSide::None);
        assert!(
            should_raise_post(corner, vanilla_blocks::AIR.default_state(), empty),
            "an uneven pair is a corner and keeps the post"
        );

        // Vanilla checks the tall-straight case before the override, so even a
        // `#minecraft:wall_post_override` block above a straight tall run keeps
        // the post down.
        assert!(
            !should_raise_post(
                straight,
                vanilla_blocks::TORCH.default_state(),
                empty
            ),
            "a straight tall run drops the post even under an override"
        );

        // On a low straight run the override decides: a torch above is in
        // `#minecraft:wall_post_override` and raises the post.
        let low_run = vanilla_blocks::COBBLESTONE_WALL
            .default_state()
            .set_value(NORTH, WallSide::Low)
            .set_value(SOUTH, WallSide::Low);
        assert!(
            !should_raise_post(low_run, vanilla_blocks::AIR.default_state(), empty),
            "a low straight run has no post on its own"
        );
        assert!(
            should_raise_post(
                low_run,
                vanilla_blocks::TORCH.default_state(),
                empty
            ),
            "a wall post override above raises the post"
        );
    }

    /// Vanilla `WallBlock.getStateForPlacement` + `updateShape` on a real world:
    /// a wall placed between two stone blocks connects east and west and shows
    /// arms, while the same wall dropped in mid-air connects to nothing.
    #[test]
    fn placed_wall_connects_to_solid_neighbours() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("wall_connections");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pos = BlockPos::new(8, 64, 8);
        assert!(world.set_block(
            pos.east(),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE
        ));
        assert!(world.set_block(
            pos.west(),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE
        ));

        let behavior = WallBlock::new(&vanilla_blocks::COBBLESTONE_WALL);
        let north = Direction::North.relative(pos);
        let east = Direction::East.relative(pos);
        let south = Direction::South.relative(pos);
        let west = Direction::West.relative(pos);
        let above = Direction::Up.relative(pos);

        let state = behavior.block.default_state().set_value(WATERLOGGED, false);
        let state = update_wall_state(
            state,
            above,
            world.get_block_state(above),
            connects_to(
                world.get_block_state(north),
                world.is_face_sturdy(world.get_block_state(north), north, Direction::South),
                Direction::South,
            ),
            connects_to(
                world.get_block_state(east),
                world.is_face_sturdy(world.get_block_state(east), east, Direction::West),
                Direction::West,
            ),
            connects_to(
                world.get_block_state(south),
                world.is_face_sturdy(world.get_block_state(south), south, Direction::North),
                Direction::North,
            ),
            connects_to(
                world.get_block_state(west),
                world.is_face_sturdy(world.get_block_state(west), west, Direction::East),
                Direction::East,
            ),
        );

        assert_eq!(state.get_value(EAST), WallSide::Low);
        assert_eq!(state.get_value(WEST), WallSide::Low);
        assert_eq!(state.get_value(NORTH), WallSide::None);
        assert_eq!(state.get_value(SOUTH), WallSide::None);
        assert!(
            !state.get_value(UP),
            "a wall running in a straight line has no post, as vanilla"
        );
    }

    /// Vanilla `WallBlock.updateShape(Direction.Up, ..)`: the block above
    /// decides whether the arms are `low` or `tall`, so the same wall gets
    /// taller arms the moment a block is placed on top of it.
    #[test]
    fn a_block_above_turns_low_arms_into_tall_ones() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("wall_arm_height");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pos = BlockPos::new(8, 64, 8);
        let above = pos.above();
        let behavior = WallBlock::new(&vanilla_blocks::COBBLESTONE_WALL);
        let state = vanilla_blocks::COBBLESTONE_WALL
            .default_state()
            .set_value(NORTH, WallSide::Low)
            .set_value(EAST, WallSide::Low)
            .set_value(UP, true);

        let uncovered = behavior.update_shape(
            state,
            world,
            pos,
            Direction::Up,
            above,
            vanilla_blocks::AIR.default_state(),
        );
        assert_eq!(uncovered.get_value(NORTH), WallSide::Low);

        let covered = behavior.update_shape(
            state,
            world,
            pos,
            Direction::Up,
            above,
            vanilla_blocks::STONE.default_state(),
        );
        assert_eq!(covered.get_value(NORTH), WallSide::Tall);
        assert_eq!(covered.get_value(EAST), WallSide::Tall);
    }

    /// Walls are never pathfindable, and a neighbour below never changes their
    /// shape (vanilla `updateShape` returns the state for `Direction.DOWN`).
    #[test]
    fn walls_are_not_pathfindable_and_ignore_the_block_below() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("wall_down_update");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let behavior = WallBlock::new(&vanilla_blocks::COBBLESTONE_WALL);
        let state = vanilla_blocks::COBBLESTONE_WALL
            .default_state()
            .set_value(NORTH, WallSide::Tall);
        assert!(!behavior.is_pathfindable(state, PathComputationType::Land));

        let pos = BlockPos::new(8, 64, 8);
        let after = behavior.update_shape(
            state,
            world,
            pos,
            Direction::Down,
            pos.below(),
            vanilla_blocks::STONE.default_state(),
        );
        assert_eq!(after.get_value(NORTH), WallSide::Tall);
        assert_eq!(after.get_value(SOUTH), state.get_value(SOUTH));
    }
}
