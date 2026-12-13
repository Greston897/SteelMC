use std::sync::Arc;

use crate::behavior::{BlockBehavior, BlockPlaceContext, BlockRef};
use crate::entity::entities::{CopperGolemEntity, IronGolemEntity};
use crate::entity::{add_spawned_entity, create_entity_instance};
use crate::world::World;
use glam::DVec3;
use steel_macros::block_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, Direction, EnumProperty};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::{vanilla_blocks, vanilla_entities};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, Downcast as _};

const HORIZONTAL_FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;

/// Behavior for carved pumpkins.
#[block_behavior]
pub struct CarvedPumpkinBlock {
    block: BlockRef,
}

impl CarvedPumpkinBlock {
    /// Creates a carved pumpkin block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    /// Returns the golem the pumpkin pattern starting at this pumpkin spawns,
    /// matching vanilla `CarvedPumpkinBlock` in all 3D orientations (upright,
    /// sideways, and upside-down).
    ///
    /// For snow and iron golems, `blocks[2]` is the feet block; for copper
    /// golems, `blocks[1]` is the copper block that becomes the copper chest.
    fn golem_for_pattern(world: &World, pos: BlockPos) -> Option<(EntityTypeRef, Vec<BlockPos>)> {
        const UP_AXES: [(i32, i32, i32); 6] = [
            (0, 1, 0),
            (0, -1, 0),
            (1, 0, 0),
            (-1, 0, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];

        for up in UP_AXES {
            let below1 = pos.offset(-up.0, -up.1, -up.2);
            let below2 = below1.offset(-up.0, -up.1, -up.2);

            if world.get_block_state(below1).get_block() == &vanilla_blocks::SNOW_BLOCK
                && world.get_block_state(below2).get_block() == &vanilla_blocks::SNOW_BLOCK
            {
                return Some((&vanilla_entities::SNOW_GOLEM, vec![pos, below1, below2]));
            }

            // Iron golem: upper arms + four clear corners, in any 3D orientation.
            if world.get_block_state(below1).get_block() == &vanilla_blocks::IRON_BLOCK
                && world.get_block_state(below2).get_block() == &vanilla_blocks::IRON_BLOCK
            {
                let arm_axes: [(i32, i32, i32); 2] = if up.1 != 0 {
                    [(1, 0, 0), (0, 0, 1)]
                } else if up.0 != 0 {
                    [(0, 1, 0), (0, 0, 1)]
                } else {
                    [(1, 0, 0), (0, 1, 0)]
                };
                for arm in arm_axes {
                    let arms = [
                        below1.offset(arm.0, arm.1, arm.2),
                        below1.offset(-arm.0, -arm.1, -arm.2),
                    ];
                    let corners = [
                        pos.offset(arm.0, arm.1, arm.2),
                        pos.offset(-arm.0, -arm.1, -arm.2),
                        below2.offset(arm.0, arm.1, arm.2),
                        below2.offset(-arm.0, -arm.1, -arm.2),
                    ];
                    if arms.iter().all(|&p| {
                        world.get_block_state(p).get_block() == &vanilla_blocks::IRON_BLOCK
                    }) && corners.iter().all(|&p| world.get_block_state(p).is_air())
                    {
                        let mut blocks = vec![pos, below1, below2];
                        blocks.extend(arms);
                        return Some((&vanilla_entities::IRON_GOLEM, blocks));
                    }
                }
            }
        }

        for up in UP_AXES {
            let below1 = pos.offset(-up.0, -up.1, -up.2);
            if Self::copper_variant(world.get_block_state(below1).get_block()).is_some() {
                return Some((&vanilla_entities::COPPER_GOLEM, vec![pos, below1]));
            }
        }
        None
    }

    fn copper_variant(block: BlockRef) -> Option<(BlockRef, i32)> {
        use steel_registry::vanilla_blocks as blocks;
        [
            (&blocks::COPPER_BLOCK, &blocks::COPPER_CHEST, 0),
            (&blocks::EXPOSED_COPPER, &blocks::EXPOSED_COPPER_CHEST, 1),
            (
                &blocks::WEATHERED_COPPER,
                &blocks::WEATHERED_COPPER_CHEST,
                2,
            ),
            (&blocks::OXIDIZED_COPPER, &blocks::OXIDIZED_COPPER_CHEST, 3),
            (&blocks::WAXED_COPPER_BLOCK, &blocks::WAXED_COPPER_CHEST, 0),
            (
                &blocks::WAXED_EXPOSED_COPPER,
                &blocks::WAXED_EXPOSED_COPPER_CHEST,
                1,
            ),
            (
                &blocks::WAXED_WEATHERED_COPPER,
                &blocks::WAXED_WEATHERED_COPPER_CHEST,
                2,
            ),
            (
                &blocks::WAXED_OXIDIZED_COPPER,
                &blocks::WAXED_OXIDIZED_COPPER_CHEST,
                3,
            ),
        ]
        .into_iter()
        .find_map(|(source, chest, age)| (block == source).then_some((chest, age)))
    }
}

impl BlockBehavior for CarvedPumpkinBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(
            self.block
                .default_state()
                .set_value(HORIZONTAL_FACING, context.horizontal_direction().opposite()),
        )
    }

    fn on_place(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        old_state: BlockStateId,
        _moved_by_piston: bool,
    ) {
        if old_state.get_block() == state.get_block() {
            return;
        }
        let Some((entity_type, blocks)) = Self::golem_for_pattern(world, pos) else {
            return;
        };
        let copper = if entity_type == &vanilla_entities::COPPER_GOLEM {
            let base_pos = blocks[1];
            Self::copper_variant(world.get_block_state(base_pos).get_block())
                .map(|(chest, age)| (base_pos, chest, age))
        } else {
            None
        };
        let feet = if copper.is_some() { pos } else { blocks[2] };
        let location = DVec3::new(
            f64::from(feet.x()) + 0.5,
            f64::from(feet.y()) + 0.05,
            f64::from(feet.z()) + 0.5,
        );
        let Ok(entity) = create_entity_instance(world, entity_type, location) else {
            return;
        };
        if let Some(golem) = entity.downcast_ref::<IronGolemEntity>() {
            golem.set_player_created(true);
        }
        if let Some((_, _, age)) = copper
            && let Some(golem) = entity.downcast_ref::<CopperGolemEntity>()
        {
            golem.set_spawn_weather_state(age);
        }
        // Publish successfully before consuming a pattern. A failed entity
        // insertion must not destroy the player's construction.
        if add_spawned_entity(world, entity).is_err() {
            return;
        }
        for &block_pos in &blocks {
            world.set_block(
                block_pos,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_CLIENTS,
            );
        }
        if let Some((base_pos, chest, _)) = copper {
            let chest = crate::behavior::blocks::state_for_golem_chest(
                chest,
                state.get_value(HORIZONTAL_FACING),
                world,
                base_pos,
            );
            world.set_block(base_pos, chest, UpdateFlags::UPDATE_CLIENTS);
        }
        // All pattern blocks must be gone before any neighbour sees the change.
        for block_pos in blocks {
            world.update_neighbors_at(block_pos, &vanilla_blocks::AIR);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use steel_utils::ChunkPos;

    #[test]
    fn iron_pattern_requires_upper_arms_and_clear_corners_in_both_axes() {
        steel_registry::init_vanilla_registry();
        let fixture = fresh_test_world("iron_golem_pattern");
        let world = &fixture.world;
        let head = BlockPos::new(8, 66, 8);
        let _holder = insert_ready_full_chunk(world, ChunkPos::from_block_pos(head));
        for (dx, dz) in [(1, 0), (0, 1)] {
            for y in [-1, -2] {
                world.set_block(
                    head.offset(0, y, 0),
                    vanilla_blocks::IRON_BLOCK.default_state(),
                    UpdateFlags::UPDATE_NONE,
                );
            }
            for sign in [-1, 1] {
                world.set_block(
                    head.offset(sign * dx, -1, sign * dz),
                    vanilla_blocks::IRON_BLOCK.default_state(),
                    UpdateFlags::UPDATE_NONE,
                );
            }
            assert_eq!(
                CarvedPumpkinBlock::golem_for_pattern(world, head)
                    .expect("the golem pattern should match")
                    .0,
                &vanilla_entities::IRON_GOLEM
            );
            let corner = head.offset(dx, 0, dz);
            world.set_block(
                corner,
                vanilla_blocks::STONE.default_state(),
                UpdateFlags::UPDATE_NONE,
            );
            assert!(CarvedPumpkinBlock::golem_for_pattern(world, head).is_none());
            world.set_block(
                corner,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_NONE,
            );
            for sign in [-1, 1] {
                world.set_block(
                    head.offset(sign * dx, -1, sign * dz),
                    vanilla_blocks::AIR.default_state(),
                    UpdateFlags::UPDATE_NONE,
                );
            }
            assert!(CarvedPumpkinBlock::golem_for_pattern(world, head).is_none());
        }
    }

    #[test]
    fn copper_construction_preserves_wax_and_oxidation_at_both_extremes() {
        steel_registry::init_vanilla_registry();
        assert_eq!(
            CarvedPumpkinBlock::copper_variant(&vanilla_blocks::COPPER_BLOCK),
            Some((&vanilla_blocks::COPPER_CHEST, 0))
        );
        assert_eq!(
            CarvedPumpkinBlock::copper_variant(&vanilla_blocks::WAXED_OXIDIZED_COPPER),
            Some((&vanilla_blocks::WAXED_OXIDIZED_COPPER_CHEST, 3))
        );
        assert!(CarvedPumpkinBlock::copper_variant(&vanilla_blocks::IRON_BLOCK).is_none());
    }

    #[test]
    fn sideways_iron_and_snow_golem_patterns_match() {
        use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

        steel_registry::init_vanilla_registry();
        let fixture = fresh_test_world("sideways_golems");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        // Sideways Snow Golem along +X.
        let snow_head = BlockPos::new(6, 65, 2);
        world.set_block(
            BlockPos::new(5, 65, 2),
            vanilla_blocks::SNOW_BLOCK.default_state(),
            UpdateFlags::UPDATE_NONE,
        );
        world.set_block(
            BlockPos::new(4, 65, 2),
            vanilla_blocks::SNOW_BLOCK.default_state(),
            UpdateFlags::UPDATE_NONE,
        );
        let (snow_ty, snow_blocks) = CarvedPumpkinBlock::golem_for_pattern(world, snow_head)
            .expect("sideways snow golem must match");
        assert_eq!(snow_ty, &vanilla_entities::SNOW_GOLEM);
        assert_eq!(snow_blocks[2], BlockPos::new(4, 65, 2));

        // Sideways Iron Golem lying flat on the floor (+X up, Z arms).
        let iron_head = BlockPos::new(10, 70, 8);
        for pos in [
            BlockPos::new(9, 70, 8),
            BlockPos::new(8, 70, 8),
            BlockPos::new(9, 70, 7),
            BlockPos::new(9, 70, 9),
        ] {
            let state = vanilla_blocks::IRON_BLOCK.default_state();
            world.set_block(pos, state, UpdateFlags::UPDATE_NONE);
        }
        let (iron_ty, iron_blocks) = CarvedPumpkinBlock::golem_for_pattern(world, iron_head)
            .expect("sideways iron golem must match");
        assert_eq!(iron_ty, &vanilla_entities::IRON_GOLEM);
        assert_eq!(iron_blocks[2], BlockPos::new(8, 70, 8));
    }
}
