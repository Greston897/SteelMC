//! `WeavingMobEffect` behavior.

use std::sync::Arc;

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::Direction;
use steel_registry::{vanilla_blocks, vanilla_entities, vanilla_game_rules};
use steel_utils::BlockPos;
use steel_utils::types::UpdateFlags;

use super::MobEffectBehavior;
use crate::entity::LivingEntity;
use crate::world::{LevelReader as _, World};

/// Minimum cobwebs placed on death, matching vanilla `WeavingMobEffect`.
const MIN_COBWEBS: usize = 2;
/// Maximum cobwebs placed on death, matching vanilla `WeavingMobEffect`.
const MAX_COBWEBS: usize = 3;

/// Weaving mob effect behavior.
pub struct WeavingBehavior;

impl MobEffectBehavior for WeavingBehavior {
    /// Vanilla `WeavingMobEffect.onMobRemoved`: on death (respecting
    /// `mobGriefing` for non-players) the mob places two to three cobwebs on
    /// replaceable blocks resting on a sturdy upper face within a 3x3x3 cube.
    fn on_mob_removed(&self, world: &Arc<World>, mob: &dyn LivingEntity) {
        let is_player = mob.entity_type() == &vanilla_entities::PLAYER;
        if !is_player && !world.get_game_rule(&vanilla_game_rules::MOB_GRIEFING) {
            return;
        }

        let origin = mob.block_position();
        let mut candidates = Vec::with_capacity(27);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    candidates.push(origin.offset(dx, dy, dz));
                }
            }
        }
        // Shuffle candidate positions like vanilla `BlockPos.randomInCube`.
        for i in (1..candidates.len()).rev() {
            let j = rand::random_range(0..=i);
            candidates.swap(i, j);
        }

        let target_count = rand::random_range(MIN_COBWEBS..=MAX_COBWEBS);
        let cobweb = vanilla_blocks::COBWEB.default_state();
        let mut placed = 0usize;
        for pos in candidates {
            if placed >= target_count {
                break;
            }
            if !can_place_weaving_cobweb(world, pos) {
                continue;
            }
            if world.set_block(pos, cobweb, UpdateFlags::UPDATE_ALL) {
                placed += 1;
            }
        }
    }
}

fn can_place_weaving_cobweb(world: &World, pos: BlockPos) -> bool {
    let below = pos.below();
    world.get_block_state(pos).is_replaceable()
        && world.is_face_sturdy(world.get_block_state(below), below, Direction::Up)
}

#[cfg(test)]
mod tests {
    use glam::DVec3;
    use steel_utils::ChunkPos;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::{
        EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, spawn_entity,
    };
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

    fn count_cobwebs_in_cube(world: &World, origin: BlockPos) -> usize {
        let mut count = 0usize;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if world.get_block_state(origin.offset(dx, dy, dz)).get_block()
                        == &vanilla_blocks::COBWEB
                    {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    #[test]
    fn weaving_respects_mob_griefing_and_requires_sturdy_support_below() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("weaving_mob_effect");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        // Build a 3x3 stone floor at y = 63 around (8, 64, 8).
        for dx in -1..=1 {
            for dz in -1..=1 {
                fixture.world.set_block(
                    BlockPos::new(8 + dx, 63, 8 + dz),
                    vanilla_blocks::STONE.default_state(),
                    UpdateFlags::UPDATE_ALL,
                );
            }
        }

        // Disable mobGriefing: non-player zombie places 0 cobwebs.
        assert!(
            fixture
                .world
                .set_game_rule(&vanilla_game_rules::MOB_GRIEFING, false)
        );
        let zombie = spawn_entity(
            &fixture.world,
            EntitySpawnRequest {
                entity_type: &vanilla_entities::ZOMBIE,
                placement: EntitySpawnPlacement::Exact {
                    pos: DVec3::new(8.5, 64.0, 8.5),
                    y_rot: 0.0,
                    x_rot: 0.0,
                },
                reason: EntitySpawnReason::Command,
                finalize_spawn: false,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: false,
            },
        )
        .expect("zombie spawns");
        let origin = BlockPos::new(8, 64, 8);
        WeavingBehavior.on_mob_removed(
            &fixture.world,
            zombie.as_living_entity().expect("zombie is living"),
        );
        assert_eq!(count_cobwebs_in_cube(&fixture.world, origin), 0);

        // Players ignore mobGriefing: 2..=3 cobwebs placed, each resting on sturdy Up face.
        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Weaver", 31).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 8.5));
        WeavingBehavior.on_mob_removed(&fixture.world, player.as_ref());
        let placed = count_cobwebs_in_cube(&fixture.world, origin);
        assert!(
            (MIN_COBWEBS..=MAX_COBWEBS).contains(&placed),
            "expected {MIN_COBWEBS}..={MAX_COBWEBS} cobwebs, got {placed}"
        );
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let pos = origin.offset(dx, dy, dz);
                    if fixture.world.get_block_state(pos).get_block() == &vanilla_blocks::COBWEB {
                        let below = pos.below();
                        assert!(fixture.world.is_face_sturdy(
                            fixture.world.get_block_state(below),
                            below,
                            Direction::Up,
                        ));
                    }
                }
            }
        }

        // In mid-air with no sturdy block below, 0 cobwebs are placed.
        let air_origin = BlockPos::new(8, 90, 8);
        player
            .base()
            .set_position_local(DVec3::new(8.5, 90.0, 8.5));
        WeavingBehavior.on_mob_removed(&fixture.world, player.as_ref());
        assert_eq!(count_cobwebs_in_cube(&fixture.world, air_origin), 0);
    }
}
