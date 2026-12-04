//! Hanging sign item behavior implementation.
//! Wall and standing signs are handled by `StandingAndWallBlockItem`, not here.

use std::sync::Arc;
use steel_macros::item_behavior;
use steel_registry::REGISTRY;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, Direction};
use steel_registry::blocks::shapes::SupportType;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, BlockStateId};

use crate::behavior::context::{InteractionResult, UseOnContext};
use crate::behavior::items::block_item::SurvivalCheck;
use crate::behavior::{BlockItem, ItemBehavior, StandingAndWallBlockItem};
use crate::world::{LevelReader as _, World};

/// Behavior for hanging sign items that place hanging sign blocks.
///
/// Hanging signs can be placed as ceiling hanging signs or wall hanging signs.
#[item_behavior]
pub struct HangingSignItem {
    /// The ceiling hanging sign block.
    #[json_arg(vanilla_blocks, json = "block")]
    pub ceiling_block: BlockRef,
    /// The wall hanging sign block.
    #[json_arg(vanilla_blocks, json = "wall_block")]
    pub wall_block: BlockRef,

    base: StandingAndWallBlockItem,
}

impl HangingSignItem {
    /// Creates a new hanging sign item behavior.
    #[must_use]
    pub const fn new(ceiling_block: BlockRef, wall_block: BlockRef) -> Self {
        Self {
            ceiling_block,
            wall_block,
            base: StandingAndWallBlockItem::new(ceiling_block, wall_block, Direction::Up),
        }
    }
}

/// Checks if a wall hanging sign can attach to a neighboring block.
///
/// This matches vanilla's `WallHangingSignBlock.canAttachTo`.
fn can_attach_to(
    world: &Arc<World>,
    sign_facing: Direction,
    attach_pos: BlockPos,
    attach_face: Direction,
) -> bool {
    let attach_state = world.get_block_state(attach_pos);
    let attach_block = REGISTRY.blocks.by_state_id(attach_state);

    if let Some(block) = attach_block
        && block.has_tag(&BlockTag::WALL_HANGING_SIGNS)
        && let Some(neighbor_facing) =
            attach_state.try_get_value(&BlockStateProperties::HORIZONTAL_FACING)
    {
        return neighbor_facing.axis() == sign_facing.axis();
    }
    world.is_face_sturdy_for(attach_state, attach_pos, attach_face, SupportType::Full)
}

/// Checks if a wall hanging sign can be placed at the given position.
///
/// This matches vanilla's `WallHangingSignBlock.canPlace` which is called
/// from `HangingSignItem.canPlace` in addition to `canSurvive`.
fn can_wall_hanging_sign_place(world: &Arc<World>, state: BlockStateId, pos: BlockPos) -> bool {
    let Some(facing) = state.try_get_value(&BlockStateProperties::HORIZONTAL_FACING) else {
        return false;
    };

    let clockwise = facing.rotate_y_clockwise();
    let counter_clockwise = facing.rotate_y_counter_clockwise();

    let can_attach_clockwise = {
        let attach_pos = clockwise.relative(pos);
        can_attach_to(world, facing, attach_pos, counter_clockwise)
    };

    let can_attach_counter = {
        let attach_pos = counter_clockwise.relative(pos);
        can_attach_to(world, facing, attach_pos, clockwise)
    };

    can_attach_clockwise || can_attach_counter
}

/// Checks if a wall hanging sign block state can be placed.
///
/// This matches vanilla's `HangingSignItem.canPlace` override which adds
/// an additional check for `WallHangingSignBlock.canPlace`.
///
/// Survival is already checked by `get_state_for_placement`.
fn can_place_hanging_sign(world: &Arc<World>, state: BlockStateId, pos: BlockPos) -> bool {
    let is_wall_hanging_sign = REGISTRY
        .blocks
        .by_state_id(state)
        .is_some_and(|block| block.has_tag(&BlockTag::WALL_HANGING_SIGNS));

    !is_wall_hanging_sign || can_wall_hanging_sign_place(world, state, pos)
}

impl ItemBehavior for HangingSignItem {
    // Survival check required here because it was a true function and this should be better
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        self.base.base.place_with_policy(
            context.build_place_context(),
            Some,
            SurvivalCheck::Skipped,
            BlockItem::place_block,
            self.ceiling_block.config.sound_type.place_sound,
            |context| {
                self.base
                    .get_placement_state(context, can_place_hanging_sign)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::blocks::properties::{BlockStateProperties, Direction};
    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk};

    fn hanging_world(name: &str) -> (TestWorld, BlockPos) {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world(name);
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(8, 64, 8);
        (fixture, pos)
    }

    /// Vanilla `WallHangingSignBlock.canAttachTo`: a wall hanging sign joins a
    /// solid block behind it, and refuses air.
    #[test]
    fn a_wall_hanging_sign_needs_a_sturdy_neighbour() {
        let (fixture, pos) = hanging_world("hanging_sign_attach");
        let world = &fixture.world;
        let north = Direction::North.relative(pos);

        assert!(
            !can_attach_to(world, Direction::South, north, Direction::South),
            "air must not support a wall hanging sign"
        );

        assert!(world.set_block(
            north,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE
        ));
        assert!(
            can_attach_to(world, Direction::South, north, Direction::South),
            "a solid block supports the sign"
        );
    }

    /// Vanilla `WallHangingSignBlock.canAttachTo`: two wall hanging signs on the
    /// same axis attach to each other, different axes do not.
    #[test]
    fn wall_hanging_signs_attach_only_on_the_same_axis() {
        let (fixture, pos) = hanging_world("hanging_sign_axis");
        let world = &fixture.world;
        let north = Direction::North.relative(pos);

        let along_x = vanilla_blocks::OAK_WALL_HANGING_SIGN
            .default_state()
            .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::East);
        assert!(world.set_block(north, along_x, UpdateFlags::UPDATE_NONE));
        assert!(
            can_attach_to(world, Direction::West, north, Direction::South),
            "an east-facing sign shares the X axis with a west-facing one"
        );
        assert!(
            !can_attach_to(world, Direction::South, north, Direction::South),
            "an east-facing sign does not support a south-facing one"
        );
    }

    /// Vanilla `WallHangingSignBlock.canPlace`: a wall sign needs one of its two
    /// sides to attach, a ceiling sign needs no extra check.
    #[test]
    fn wall_placement_requires_a_side_to_attach() {
        let (fixture, pos) = hanging_world("hanging_sign_place");
        let world = &fixture.world;
        let wall_state = vanilla_blocks::OAK_WALL_HANGING_SIGN
            .default_state()
            .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::South);
        let ceiling_state = vanilla_blocks::OAK_HANGING_SIGN.default_state();

        assert!(
            !can_place_hanging_sign(world, wall_state, pos),
            "a wall sign with nothing beside it must not place"
        );
        assert!(
            can_place_hanging_sign(world, ceiling_state, pos),
            "a ceiling sign has no extra placement check"
        );

        // Facing south, the sign's sides are east and west.
        let east = Direction::East.relative(pos);
        assert!(world.set_block(
            east,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE
        ));
        assert!(
            can_place_hanging_sign(world, wall_state, pos),
            "a solid block on either side is enough"
        );
    }

    /// The item wraps the ceiling block and the wall block with an upward
    /// standing face, exactly like vanilla `HangingSignItem`.
    #[test]
    fn the_item_wraps_both_hanging_sign_blocks() {
        init_vanilla_registry();
        let item = HangingSignItem::new(
            &vanilla_blocks::OAK_HANGING_SIGN,
            &vanilla_blocks::OAK_WALL_HANGING_SIGN,
        );
        assert_eq!(item.ceiling_block.key, vanilla_blocks::OAK_HANGING_SIGN.key);
        assert_eq!(
            item.wall_block.key,
            vanilla_blocks::OAK_WALL_HANGING_SIGN.key
        );
    }
}
