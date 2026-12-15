//! Fluid collision and passability logic.
//!
//! Equivalent to various collision checks in FlowingFluid.java.

use std::ptr;
use std::sync::{Arc, LazyLock};

use rustc_hash::FxHashSet;

use crate::behavior::BlockStateBehaviorExt;
use crate::behavior::{BLOCK_BEHAVIORS, FLUID_BEHAVIORS};
use crate::physics::shapes::merged_offset_face_occludes;
use crate::physics::{StaticCollisionKind, static_collision_kind};
use crate::world::World;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::Direction;
use steel_registry::fluid::FluidRef;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{REGISTRY, RegistryExt as _, TaggedRegistryExt as _, vanilla_blocks};
use steel_utils::{BlockPos, BlockStateId};

// Vanilla caches these wall checks in a 200-entry thread-local LRU. Steel calls
// through directly: the lookup is a cached per-state collision kind plus a tag
// test on data that is already cached per chunk, so the extra index has not been
// worth the invalidation cost.

/// Checks if fluid can pass through a wall between two positions.
#[inline]
#[must_use]
pub fn can_pass_through_wall(
    world: &Arc<World>,
    from: BlockPos,
    from_state: BlockStateId,
    to: BlockPos,
    to_state: BlockStateId,
    direction: Direction,
) -> bool {
    if !world.is_in_valid_bounds(to) {
        return false;
    }

    let from_kind = static_collision_kind(from_state);
    let to_kind = static_collision_kind(to_state);

    if from_kind == StaticCollisionKind::Empty && to_kind == StaticCollisionKind::Empty {
        return true;
    }

    // A static full cube seals the face outright. `compute_collision_state_meta`
    // classifies a state as `Dynamic` as soon as its collision shape uses a
    // positional offset, so `FullCube` guarantees the shape is the whole
    // `[0..1]^3` cube and `merged_offset_face_occludes` would return `true`.
    // Answering here skips two shape constructions on the hottest wall case.
    if from_kind == StaticCollisionKind::FullCube || to_kind == StaticCollisionKind::FullCube {
        return false;
    }

    let from_shape = from_state.get_collision_shape_at(from);
    let to_shape = to_state.get_collision_shape_at(to);
    if from_shape.is_empty() && to_shape.is_empty() {
        return true;
    }

    !merged_offset_face_occludes(from_shape, to_shape, direction)
}

/// Checks if a block state can hold any fluid, without world access.
///
/// Vanilla equivalent: `FlowingFluid.canHoldAnyFluid(BlockState)`.
/// Uses `blocksMotion()` check instead of `has_collision` — vanilla's
/// `blocksMotion()` = `block != Cobweb && block != BambooSapling && isSolid()`.
#[must_use]
pub fn can_hold_any_fluid_state(state: BlockStateId) -> bool {
    // The fluid spread asks this for every neighbour it considers, so answer the
    // two dominant cases from the cached per-state collision kind first: air and
    // water hold fluid, and a static full cube (stone, dirt, ore) never does.
    // Both would otherwise walk into the block behavior and shape lookups below.
    if state.is_air() {
        return true;
    }
    if static_collision_kind(state) == StaticCollisionKind::FullCube {
        return false;
    }

    // Vanilla: block instanceof LiquidBlockContainer → true
    if state.is_liquid_container() {
        return true;
    }

    // Vanilla: state.blocksMotion() ? false : !(exclusion list)
    if state.blocks_motion() {
        return false;
    }

    // Non-solid blocks that still reject fluid.
    !is_fluid_excluded_block(state.get_block())
}

// The baked set never changes. When any datapack block-tag overlay is present,
// use live tags instead; clearing the overlay immediately restores this path.
static BAKED_FLUID_EXCLUSIONS: LazyLock<FxHashSet<usize>> = LazyLock::new(|| {
    let mut excluded = FxHashSet::default();
    for block in [
        &vanilla_blocks::LADDER,
        &vanilla_blocks::CACTUS,
        &vanilla_blocks::SUGAR_CANE,
        &vanilla_blocks::BUBBLE_COLUMN,
        &vanilla_blocks::NETHER_PORTAL,
        &vanilla_blocks::END_PORTAL,
        &vanilla_blocks::END_GATEWAY,
        &vanilla_blocks::STRUCTURE_VOID,
    ] {
        excluded.insert(ptr::from_ref(block) as usize);
    }
    for tag in [&BlockTag::SIGNS, &BlockTag::DOORS] {
        if let Some(keys) = REGISTRY.blocks.baked_tag_keys(tag) {
            for key in keys {
                if let Some(block) = REGISTRY.blocks.by_key(key) {
                    excluded.insert(ptr::from_ref(block) as usize);
                }
            }
        }
    }
    excluded
});

/// Checks live tags when a datapack overlay is active, and baked tags otherwise.
fn is_fluid_excluded_block(block: BlockRef) -> bool {
    if !REGISTRY.blocks.has_tag_overlay() {
        return BAKED_FLUID_EXCLUSIONS.contains(&(ptr::from_ref(block) as usize));
    }

    block == &vanilla_blocks::LADDER
        || block == &vanilla_blocks::CACTUS
        || block == &vanilla_blocks::SUGAR_CANE
        || block == &vanilla_blocks::BUBBLE_COLUMN
        || block == &vanilla_blocks::NETHER_PORTAL
        || block == &vanilla_blocks::END_PORTAL
        || block == &vanilla_blocks::END_GATEWAY
        || block == &vanilla_blocks::STRUCTURE_VOID
        || block.has_tag(&BlockTag::SIGNS)
        || block.has_tag(&BlockTag::DOORS)
}

/// Vanilla equivalent: `FlowingFluid.canHoldSpecificFluid(BlockGetter, BlockPos, BlockState, Fluid)`.
///
/// For `LiquidBlockContainer` blocks, delegates to `canPlaceLiquid(null, ...)`.
/// For other blocks, always returns true.
#[must_use]
pub fn can_hold_specific_fluid(state: BlockStateId, fluid: FluidRef) -> bool {
    if state.is_liquid_container() {
        let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
        behavior.can_place_liquid(state, fluid)
    } else {
        true
    }
}

/// Vanilla equivalent: `FlowingFluid.canHoldFluid(BlockGetter, BlockPos, BlockState, Fluid)`.
///
/// Combined check: `canHoldAnyFluid(state) && canHoldSpecificFluid(state, fluid)`.
#[must_use]
pub fn can_hold_fluid(state: BlockStateId, fluid: FluidRef) -> bool {
    can_hold_any_fluid_state(state) && can_hold_specific_fluid(state, fluid)
}

/// Core passability logic for horizontal fluid spread.
///
/// Vanilla equivalent: `!isSourceBlockOfThisType(testFluidState) && canHoldAnyFluid(testState)`.
#[must_use]
pub fn can_pass_horizontally_internal(state: BlockStateId, target_fluid_id: FluidRef) -> bool {
    // Vanilla: !isSourceBlockOfThisType — reject same-type source blocks
    let fluid_state = state.get_fluid_state();
    if FLUID_BEHAVIORS
        .get_behavior(target_fluid_id)
        .is_same(fluid_state.fluid_id)
        && fluid_state.is_source()
    {
        return false;
    }

    // Vanilla: canHoldAnyFluid
    can_hold_any_fluid_state(state)
}

#[cfg(test)]
mod tests {
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use steel_registry::blocks::properties::{BlockStateProperties, SlabType};
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_fluids};
    use steel_utils::ChunkPos;

    use super::*;

    // Runs as a separate process: mutating the global registry overlay must not
    // race the rest of the workspace tests.
    #[test]
    #[ignore = "global tag overlay; run separately with --exact --ignored"]
    fn fluid_exclusions_follow_tag_overlay_reload() {
        use steel_registry::{REGISTRY, RegistryTagOverlay, TaggedRegistryExt as _};

        init_vanilla_registry();
        let block = &vanilla_blocks::STONE;
        assert!(!is_fluid_excluded_block(block));
        assert!(is_fluid_excluded_block(&vanilla_blocks::OAK_SIGN));

        let mut signs = RegistryTagOverlay::new();
        signs.insert(BlockTag::SIGNS, vec![&block.key]);
        REGISTRY.blocks.install_tag_overlay(signs);
        assert!(is_fluid_excluded_block(block));
        assert!(!is_fluid_excluded_block(&vanilla_blocks::OAK_SIGN));

        let mut doors = RegistryTagOverlay::new();
        doors.insert(BlockTag::SIGNS, Vec::<&steel_utils::Identifier>::new());
        doors.insert(BlockTag::DOORS, vec![&block.key]);
        REGISTRY.blocks.install_tag_overlay(doors);
        assert!(is_fluid_excluded_block(block));

        let mut empty = RegistryTagOverlay::new();
        empty.insert(BlockTag::SIGNS, Vec::<&steel_utils::Identifier>::new());
        empty.insert(BlockTag::DOORS, Vec::<&steel_utils::Identifier>::new());
        REGISTRY.blocks.install_tag_overlay(empty);
        assert!(!is_fluid_excluded_block(block));
        REGISTRY.blocks.clear_tag_overlay();
        assert!(!is_fluid_excluded_block(block));
        assert!(is_fluid_excluded_block(&vanilla_blocks::OAK_SIGN));
    }

    /// The `FullCube` shortcut in [`can_pass_through_wall`] must agree with
    /// asking `merged_offset_face_occludes` directly for every state pairing
    /// the fluid code can meet here.
    #[test]
    fn full_cube_shortcut_matches_the_offset_shape_check() {
        init_vanilla_registry();
        init_behaviors();

        let fixture = fresh_test_world("fluid_wall_full_cube_shortcut");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let from = BlockPos::new(4, 64, 4);
        let to = from.east();
        let states = [
            vanilla_blocks::AIR.default_state(),
            vanilla_blocks::WATER.default_state(),
            vanilla_blocks::STONE.default_state(),
            vanilla_blocks::OAK_SLAB
                .default_state()
                .set_value(&BlockStateProperties::SLAB_TYPE, SlabType::Bottom),
            vanilla_blocks::OAK_FENCE.default_state(),
            vanilla_blocks::OAK_STAIRS.default_state(),
            vanilla_blocks::OAK_LEAVES
                .default_state()
                .set_value(&BlockStateProperties::WATERLOGGED, true),
        ];

        for from_state in states {
            for to_state in states {
                let expected = {
                    let shape_a = from_state.get_collision_shape_at(from);
                    let shape_b = to_state.get_collision_shape_at(to);
                    !merged_offset_face_occludes(shape_a, shape_b, Direction::East)
                };

                let actual =
                    can_pass_through_wall(world, from, from_state, to, to_state, Direction::East);
                assert_eq!(actual, expected, "{from_state:?} -> {to_state:?}");
            }
        }
    }

    #[test]
    fn waterlogged_source_blocks_block_same_fluid_flowing_variant_spread() {
        init_vanilla_registry();
        init_behaviors();

        let waterlogged = vanilla_blocks::OAK_LEAVES
            .default_state()
            .set_value(&BlockStateProperties::WATERLOGGED, true);

        assert!(!can_pass_horizontally_internal(
            waterlogged,
            &vanilla_fluids::FLOWING_WATER
        ));
        assert!(!can_pass_horizontally_internal(
            waterlogged,
            &vanilla_fluids::WATER
        ));
    }

    #[test]
    fn cactus_blocks_fluid_until_its_survival_tick_removes_it() {
        init_vanilla_registry();
        assert!(!can_hold_any_fluid_state(
            vanilla_blocks::CACTUS.default_state()
        ));
        assert!(can_hold_any_fluid_state(
            vanilla_blocks::AIR.default_state()
        ));
    }

    #[test]
    fn dry_waterloggable_blocks_reject_flowing_water() {
        init_vanilla_registry();
        init_behaviors();

        let dry = vanilla_blocks::OAK_SLAB
            .default_state()
            .set_value(&BlockStateProperties::SLAB_TYPE, SlabType::Bottom)
            .set_value(&BlockStateProperties::WATERLOGGED, false);

        assert!(can_hold_specific_fluid(dry, &vanilla_fluids::WATER));
        assert!(!can_hold_specific_fluid(
            dry,
            &vanilla_fluids::FLOWING_WATER
        ));
    }

    #[test]
    fn kelp_is_liquid_container_without_waterlogged_property() {
        init_vanilla_registry();
        init_behaviors();

        let kelp = vanilla_blocks::KELP.default_state();

        assert!(
            kelp.try_get_value(&BlockStateProperties::WATERLOGGED)
                .is_none()
        );
        assert!(kelp.is_liquid_container());
        assert!(can_hold_any_fluid_state(kelp));
        assert!(!can_hold_specific_fluid(kelp, &vanilla_fluids::WATER));
        assert!(!can_hold_specific_fluid(kelp, &vanilla_fluids::LAVA));
    }
}
