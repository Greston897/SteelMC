use crate::behavior::blocks::SkullBlock;
use crate::behavior::blocks::decoration::skull::abstract_skull_block::AbstractSkullBlock;
use crate::behavior::{BlockBehavior, BlockEntityCreation, BlockLootContext, BlockPlaceContext};
use crate::block_entity::SharedBlockEntity;
use crate::entity::ENTITIES;
use crate::entity::EntitySpawnReason;
use crate::entity::ai::path::PathComputationType;
use crate::entity::next_entity_id;
use crate::world::World;
use glam::DVec3;
use std::sync::{Arc, Weak};
use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_entities;
use steel_utils::types::{Difficulty, UpdateFlags};
use steel_utils::{BlockPos, BlockStateId};

/// The 6 cardinal unit vectors representing a multiblock's "up" axis.
const CARDINAL_AXES: [(i32, i32, i32); 6] = [
    (0, 1, 0),
    (0, -1, 0),
    (1, 0, 0),
    (-1, 0, 0),
    (0, 0, 1),
    (0, 0, -1),
];

/// Behavior for wither skull blocks.
#[block_behavior]
pub struct WitherSkullBlock {
    base: SkullBlock,
}

impl WitherSkullBlock {
    /// Creates a new wither skull block behavior for the given block.
    pub const fn new(block: BlockRef) -> Self {
        Self {
            base: SkullBlock::new(block),
        }
    }

    /// Vanilla `WitherSkullBlock.checkSpawn`: matches the full 3×3 T-shaped
    /// wither pattern in any 3D orientation (upright, sideways, or upside-down)
    /// regardless of which of the three skulls was placed last, consumes all
    /// seven pattern blocks (three skulls and four soul sand/soil blocks), and
    /// spawns the wither in its 220-tick invulnerable spawn phase.
    ///
    /// Does not spawn on Peaceful difficulty, matching vanilla.
    pub(crate) fn check_spawn(world: &Arc<World>, skull_pos: BlockPos) -> bool {
        if world.difficulty() == Difficulty::Peaceful {
            return false;
        }
        let Some((feet, blocks)) = Self::find_wither_pattern(world, skull_pos) else {
            return false;
        };
        if !spawn_wither(world, feet) {
            return false;
        }
        for pos in blocks {
            world.set_block(
                pos,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_CLIENTS,
            );
        }
        for pos in blocks {
            world.update_neighbors_at(pos, &vanilla_blocks::AIR);
        }
        true
    }

    /// Searches all 3D orientations around `skull_pos` for the vanilla Wither
    /// multiblock (`^ ^ ^` / `###` / `~#~`), returning `(feet_pos, all_7_blocks)`.
    pub(crate) fn find_wither_pattern(
        world: &World,
        skull_pos: BlockPos,
    ) -> Option<(BlockPos, [BlockPos; 7])> {
        if !is_wither_skull(world, skull_pos) {
            return None;
        }
        for up in CARDINAL_AXES {
            let arm_axes: [(i32, i32, i32); 2] = if up.1 != 0 {
                [(1, 0, 0), (0, 0, 1)]
            } else if up.0 != 0 {
                [(0, 1, 0), (0, 0, 1)]
            } else {
                [(1, 0, 0), (0, 1, 0)]
            };
            for arm in arm_axes {
                for placed_offset in [-1_i32, 0, 1] {
                    let center_skull = skull_pos.offset(
                        -placed_offset * arm.0,
                        -placed_offset * arm.1,
                        -placed_offset * arm.2,
                    );
                    let skull_left = center_skull.offset(-arm.0, -arm.1, -arm.2);
                    let skull_right = center_skull.offset(arm.0, arm.1, arm.2);
                    if !is_wither_skull(world, center_skull)
                        || !is_wither_skull(world, skull_left)
                        || !is_wither_skull(world, skull_right)
                    {
                        continue;
                    }
                    let torso = center_skull.offset(-up.0, -up.1, -up.2);
                    let arm_left = torso.offset(-arm.0, -arm.1, -arm.2);
                    let arm_right = torso.offset(arm.0, arm.1, arm.2);
                    let feet = torso.offset(-up.0, -up.1, -up.2);
                    if !is_soul_base(world, torso)
                        || !is_soul_base(world, arm_left)
                        || !is_soul_base(world, arm_right)
                        || !is_soul_base(world, feet)
                    {
                        continue;
                    }
                    let corner_left = feet.offset(-arm.0, -arm.1, -arm.2);
                    let corner_right = feet.offset(arm.0, arm.1, arm.2);
                    if !world.get_block_state(corner_left).is_air()
                        || !world.get_block_state(corner_right).is_air()
                    {
                        continue;
                    }
                    return Some((
                        feet,
                        [
                            center_skull,
                            skull_left,
                            skull_right,
                            torso,
                            arm_left,
                            arm_right,
                            feet,
                        ],
                    ));
                }
            }
        }
        None
    }
}

/// Returns whether `pos` holds soul sand or soul soil.
fn is_soul_base(world: &World, pos: BlockPos) -> bool {
    let block = world.get_block_state(pos).get_block();
    block == &vanilla_blocks::SOUL_SAND || block == &vanilla_blocks::SOUL_SOIL
}

/// Returns whether `pos` holds a wither skeleton skull, floor or wall variant.
fn is_wither_skull(world: &World, pos: BlockPos) -> bool {
    let block = world.get_block_state(pos).get_block();
    block == &vanilla_blocks::WITHER_SKELETON_SKULL
        || block == &vanilla_blocks::WITHER_SKELETON_WALL_SKULL
}

/// Creates and adds the wither entity centered at the pattern's base block.
fn spawn_wither(world: &Arc<World>, feet: BlockPos) -> bool {
    let position = DVec3::new(
        f64::from(feet.x()) + 0.5,
        f64::from(feet.y()) + 0.55,
        f64::from(feet.z()) + 0.5,
    );

    let Some(entity) = ENTITIES.create(
        &vanilla_entities::WITHER,
        next_entity_id(),
        position,
        Arc::downgrade(world),
    ) else {
        return false;
    };

    if let Some(mob) = entity.as_mob() {
        let _ = mob.finalize_spawn(world, EntitySpawnReason::Event, None);
    }
    world.try_add_entity(entity).is_ok()
}

impl BlockBehavior for WitherSkullBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.base.get_state_for_placement(context)
    }

    fn on_place(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _old_state: BlockStateId,
        moved_by_piston: bool,
    ) {
        if moved_by_piston {
            return;
        }
        Self::check_spawn(world, pos);
    }

    fn handle_neighbor_changed(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        source_block: BlockRef,
        moved_by_piston: bool,
    ) {
        self.base
            .handle_neighbor_changed(state, world, pos, source_block, moved_by_piston);
    }

    fn is_pathfindable(&self, state: BlockStateId, computation_type: PathComputationType) -> bool {
        self.base.is_pathfindable(state, computation_type)
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        self.base.new_block_entity(level, pos, state)
    }

    fn get_clone_item_stack(
        &self,
        block: BlockRef,
        state: BlockStateId,
        block_entity: Option<SharedBlockEntity>,
        include_data: bool,
    ) -> Option<ItemStack> {
        self.base
            .get_clone_item_stack(block, state, block_entity, include_data)
    }

    fn get_drops(
        &self,
        state: BlockStateId,
        context: &BlockLootContext<'_>,
    ) -> Option<Vec<ItemStack>> {
        self.base.get_drops(state, context)
    }
}

impl AbstractSkullBlock for WitherSkullBlock {
    fn state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.base.state_for_placement(context)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use steel_registry::blocks::block_state_ext::BlockStateExt as _;
    use steel_registry::{blocks::BlockRef, init_vanilla_registry, vanilla_blocks};
    use steel_utils::types::{Difficulty, UpdateFlags};
    use steel_utils::{BlockPos, ChunkPos};

    use super::WitherSkullBlock;
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use crate::world::World;

    fn place(world: &Arc<World>, pos: BlockPos, block: BlockRef) {
        world.set_block(pos, block.default_state(), UpdateFlags::UPDATE_NONE);
    }

    #[test]
    fn wither_pattern_matches_any_placed_skull_and_sideways_orientation() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("wither_pattern_3d");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        // Hold on Peaceful while placing so `on_place` does not consume the T
        // before we verify pattern matching from every skull position.
        world.set_difficulty(Difficulty::Peaceful);

        // Upright T with mixed soul sand / soul soil and a wall skull on the right.
        let feet = BlockPos::new(4, 64, 4);
        let torso = BlockPos::new(4, 65, 4);
        let arm_l = BlockPos::new(3, 65, 4);
        let arm_r = BlockPos::new(5, 65, 4);
        let skull_l = BlockPos::new(3, 66, 4);
        let skull_c = BlockPos::new(4, 66, 4);
        let skull_r = BlockPos::new(5, 66, 4);

        place(world, feet, &vanilla_blocks::SOUL_SAND);
        place(world, torso, &vanilla_blocks::SOUL_SOIL);
        place(world, arm_l, &vanilla_blocks::SOUL_SAND);
        place(world, arm_r, &vanilla_blocks::SOUL_SOIL);
        place(world, skull_l, &vanilla_blocks::WITHER_SKELETON_SKULL);
        place(world, skull_c, &vanilla_blocks::WITHER_SKELETON_SKULL);
        place(world, skull_r, &vanilla_blocks::WITHER_SKELETON_WALL_SKULL);

        for placed in [skull_l, skull_c, skull_r] {
            let (matched_feet, blocks) = WitherSkullBlock::find_wither_pattern(world, placed)
                .expect("wither T must match regardless of which skull was placed last");
            assert_eq!(matched_feet, feet);
            assert_eq!(blocks.len(), 7);
        }

        // Blocking either bottom air corner rejects the pattern.
        place(world, BlockPos::new(3, 64, 4), &vanilla_blocks::STONE);
        assert!(WitherSkullBlock::find_wither_pattern(world, skull_c).is_none());
        place(world, BlockPos::new(3, 64, 4), &vanilla_blocks::AIR);

        // Peaceful blocks spawning; Normal consumes all 7 blocks and summons the Wither.
        assert!(!WitherSkullBlock::check_spawn(world, skull_r));
        world.set_difficulty(Difficulty::Normal);
        assert!(WitherSkullBlock::check_spawn(world, skull_r));
        for pos in [feet, torso, arm_l, arm_r, skull_l, skull_c, skull_r] {
            assert!(world.get_block_state(pos).is_air());
        }

        // Sideways (+X up, Z arms) wither pattern matches as well.
        world.set_difficulty(Difficulty::Peaceful);
        let side_feet = BlockPos::new(8, 70, 8);
        let side_torso = BlockPos::new(9, 70, 8);
        for pos in [
            side_feet,
            side_torso,
            BlockPos::new(9, 70, 7),
            BlockPos::new(9, 70, 9),
        ] {
            place(world, pos, &vanilla_blocks::SOUL_SAND);
        }
        for pos in [
            BlockPos::new(10, 70, 7),
            BlockPos::new(10, 70, 8),
            BlockPos::new(10, 70, 9),
        ] {
            place(world, pos, &vanilla_blocks::WITHER_SKELETON_SKULL);
        }
        let (matched_feet, _) =
            WitherSkullBlock::find_wither_pattern(world, BlockPos::new(10, 70, 7))
                .expect("sideways wither T must match");
        assert_eq!(matched_feet, side_feet);
    }
}
