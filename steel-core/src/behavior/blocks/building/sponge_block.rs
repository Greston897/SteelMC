use std::sync::Arc;

use steel_macros::block_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::Direction;
use steel_registry::vanilla_fluid_tags::FluidTag;
use steel_registry::{sound_events, vanilla_blocks};
use steel_utils::{
    BlockPos, BlockStateId,
    types::{TraversalNodeStatus, UpdateFlags},
};

use crate::behavior::{
    BLOCK_BEHAVIORS, BlockBehavior, BlockPlaceContext, pickup_waterlogged_block,
};
use crate::world::{ConditionalBlockSetResult, World};

const MAX_DEPTH: i32 = 6;
const MAX_COUNT: i32 = 64;

#[block_behavior]
/// Sponge behavior
pub struct SpongeBlock {
    block: BlockRef,
}

impl SpongeBlock {
    /// Creates a new sponge block
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    fn try_absorb_water(world: &Arc<World>, pos: BlockPos) {
        if !Self::remove_water_breadth_first_search(world, pos) {
            return;
        }

        world.set_block(
            pos,
            vanilla_blocks::WET_SPONGE.default_state(),
            UpdateFlags::UPDATE_CLIENTS,
        );
        world.play_sound(
            &sound_events::BLOCK_SPONGE_ABSORB,
            SoundSource::Blocks,
            pos,
            1.0,
            1.0,
            None,
        );
    }

    fn remove_water_breadth_first_search(world: &Arc<World>, start_pos: BlockPos) -> bool {
        BlockPos::breadth_first_traversal(
            start_pos,
            MAX_DEPTH,
            MAX_COUNT + 1,
            |pos, consumer| {
                for direction in Direction::ALL {
                    consumer(pos.relative(direction));
                }
            },
            |pos| {
                if pos == start_pos || Self::remove_water_at(world, pos) {
                    TraversalNodeStatus::Accept
                } else {
                    TraversalNodeStatus::Skip
                }
            },
        ) > 1
    }

    fn remove_water_at(world: &Arc<World>, pos: BlockPos) -> bool {
        let state = world.get_block_state(pos);
        let fluid_state = state.get_fluid_state();
        if !fluid_state.fluid_id.has_tag(&FluidTag::WATER) {
            return false;
        }

        let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
        if behavior.pickup_block(world, pos, state, None).is_some() {
            return true;
        }

        if pickup_waterlogged_block(behavior, world, pos, state, None).is_some() {
            return true;
        }

        if state.get_block() == &vanilla_blocks::WATER {
            return world.set_block_if_unchanged(
                pos,
                state,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_ALL,
            ) == ConditionalBlockSetResult::Changed;
        }

        if !Self::is_absorbable_water_plant(state) {
            return false;
        }

        world.drop_resources(state, pos);
        world.set_block(
            pos,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL,
        )
    }

    fn is_absorbable_water_plant(state: BlockStateId) -> bool {
        let block = state.get_block();
        block == &vanilla_blocks::KELP
            || block == &vanilla_blocks::KELP_PLANT
            || block == &vanilla_blocks::SEAGRASS
            || block == &vanilla_blocks::TALL_SEAGRASS
    }
}

impl BlockBehavior for SpongeBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn on_place(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        old_state: BlockStateId,
        _moved_by_piston: bool,
    ) {
        if old_state.get_block() != state.get_block() {
            Self::try_absorb_water(world, pos);
        }
    }

    fn handle_neighbor_changed(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _source_block: BlockRef,
        _moved_by_piston: bool,
    ) {
        Self::try_absorb_water(world, pos);
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use crate::world::LevelReader as _;

    fn water(world: &Arc<World>, pos: BlockPos) {
        assert!(world.set_block(
            pos,
            vanilla_blocks::WATER.default_state(),
            UpdateFlags::UPDATE_NONE
        ));
    }

    /// Vanilla `SpongeBlock.emptyBlock`: a sponge with water next to it dries
    /// every reachable water block, up to 64 of them inside a six-block radius.
    #[test]
    fn a_placed_sponge_absorbs_surrounding_water() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("sponge_absorb");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pos = BlockPos::new(8, 64, 8);
        let neighbours = [
            pos.north(),
            pos.south(),
            pos.east(),
            pos.west(),
            pos.above(),
            pos.below(),
        ];
        for neighbour in neighbours {
            water(world, neighbour);
        }

        let sponge = vanilla_blocks::SPONGE.default_state();
        assert!(world.set_block(pos, sponge, UpdateFlags::UPDATE_NONE));
        SpongeBlock::new(&vanilla_blocks::SPONGE).on_place(
            sponge,
            world,
            pos,
            vanilla_blocks::AIR.default_state(),
            false,
        );

        assert_eq!(
            world.get_block_state(pos).get_block(),
            &vanilla_blocks::WET_SPONGE
        );
        for neighbour in neighbours {
            assert_ne!(
                world.get_block_state(neighbour).get_block(),
                &vanilla_blocks::WATER,
                "water at {neighbour:?} must be gone"
            );
        }
    }

    /// Vanilla `SpongeBlock` does nothing when there is no water to absorb, so a
    /// dry sponge stays a dry sponge.
    #[test]
    fn a_dry_sponge_stays_dry() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("sponge_dry");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pos = BlockPos::new(8, 64, 8);
        let sponge = vanilla_blocks::SPONGE.default_state();
        assert!(world.set_block(pos, sponge, UpdateFlags::UPDATE_NONE));
        SpongeBlock::new(&vanilla_blocks::SPONGE).on_place(
            sponge,
            world,
            pos,
            vanilla_blocks::AIR.default_state(),
            false,
        );
        assert_eq!(
            world.get_block_state(pos).get_block(),
            &vanilla_blocks::SPONGE
        );
    }

    /// Vanilla `SpongeBlock` only eats kelp and seagrass, never other plants
    /// standing in the water it clears.
    #[test]
    fn only_kelp_and_seagrass_count_as_absorbable_plants() {
        init_vanilla_registry();
        assert!(SpongeBlock::is_absorbable_water_plant(
            vanilla_blocks::KELP.default_state()
        ));
        assert!(SpongeBlock::is_absorbable_water_plant(
            vanilla_blocks::KELP_PLANT.default_state()
        ));
        assert!(SpongeBlock::is_absorbable_water_plant(
            vanilla_blocks::SEAGRASS.default_state()
        ));
        assert!(SpongeBlock::is_absorbable_water_plant(
            vanilla_blocks::TALL_SEAGRASS.default_state()
        ));
        assert!(!SpongeBlock::is_absorbable_water_plant(
            vanilla_blocks::OAK_LEAVES.default_state()
        ));
    }

    /// Vanilla `SpongeBlock` also reacts to a neighbour change, which is what
    /// dries water flowing into an already-placed sponge.
    #[test]
    fn a_neighbour_change_lets_a_sponge_absorb_again() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("sponge_neighbour");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pos = BlockPos::new(8, 64, 8);
        let sponge = vanilla_blocks::SPONGE.default_state();
        assert!(world.set_block(pos, sponge, UpdateFlags::UPDATE_NONE));
        water(world, pos.east());

        SpongeBlock::new(&vanilla_blocks::SPONGE).handle_neighbor_changed(
            sponge,
            world,
            pos,
            &vanilla_blocks::STONE,
            false,
        );
        assert_eq!(
            world.get_block_state(pos).get_block(),
            &vanilla_blocks::WET_SPONGE
        );
    }
}
