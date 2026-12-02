//! `OozingMobEffect` behavior.

use std::sync::Arc;

use steel_registry::{vanilla_entities, vanilla_game_rules};
use steel_utils::Downcast as _;

use super::MobEffectBehavior;
use crate::entity::entities::mobs::hostile::slime::SlimeEntity;
use crate::entity::{
    EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, LivingEntity, spawn_entity,
};
use crate::world::World;

/// Vanilla `OozingMobEffect` target slime count (`2`).
const SLIMES_TO_SPAWN: i32 = 2;
/// Vanilla `OozingMobEffect` nearby slime scan expansion (`2.0` blocks).
const NEARBY_SLIME_INFLATE: f64 = 2.0;

/// Vanilla `OozingMobEffect.numberOfSlimesToSpawn`: caps the spawned slime
/// count by the remaining `maxEntityCramming` headroom around the dying mob.
#[must_use]
pub(crate) const fn number_of_slimes_to_spawn(
    max_entity_cramming: i32,
    nearby_slimes: i32,
    slimes_to_spawn: i32,
) -> i32 {
    if max_entity_cramming < 1 {
        return slimes_to_spawn;
    }
    let available = max_entity_cramming.saturating_sub(nearby_slimes);
    if available <= 0 {
        0
    } else if available > slimes_to_spawn {
        slimes_to_spawn
    } else {
        available
    }
}

/// Oozing mob effect behavior.
pub struct OozingBehavior;

impl MobEffectBehavior for OozingBehavior {
    /// Vanilla `OozingMobEffect.onMobRemoved`: on death the mob spawns up to
    /// two size-2 slimes, capped by `maxEntityCramming` nearby slimes.
    fn on_mob_removed(&self, world: &Arc<World>, mob: &dyn LivingEntity) {
        let max_cramming = world.get_game_rule(&vanilla_game_rules::MAX_ENTITY_CRAMMING);
        let search_box = mob.bounding_box().inflate(NEARBY_SLIME_INFLATE);
        let nearby_slimes = i32::try_from(
            world
                .get_entities_in_aabb_matching(&search_box, |entity| {
                    entity.entity_type() == &vanilla_entities::SLIME && entity.id() != mob.id()
                })
                .len(),
        )
        .unwrap_or(i32::MAX);

        let count = number_of_slimes_to_spawn(max_cramming, nearby_slimes, SLIMES_TO_SPAWN);
        let pos = mob.block_position();
        for _ in 0..count {
            let request = EntitySpawnRequest {
                entity_type: &vanilla_entities::SLIME,
                placement: EntitySpawnPlacement::Block {
                    pos,
                    try_move_down: false,
                    moved_up: false,
                },
                reason: EntitySpawnReason::Conversion,
                finalize_spawn: true,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: false,
            };
            if let Ok(entity) = spawn_entity(world, request)
                && let Some(slime) = entity.downcast_ref::<SlimeEntity>()
            {
                slime.set_size(2, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn number_of_slimes_to_spawn_respects_cramming_headroom_and_zero_disable() {
        assert_eq!(number_of_slimes_to_spawn(24, 0, 2), 2);
        assert_eq!(number_of_slimes_to_spawn(24, 22, 2), 2);
        assert_eq!(number_of_slimes_to_spawn(24, 23, 2), 1);
        assert_eq!(number_of_slimes_to_spawn(24, 24, 2), 0);
        assert_eq!(number_of_slimes_to_spawn(24, 40, 2), 0);
        assert_eq!(number_of_slimes_to_spawn(0, 100, 2), 2);
    }

    #[test]
    fn oozing_spawns_two_size_two_slimes_and_honors_max_entity_cramming() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("oozing_mob_effect");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let dying = spawn_entity(
            &fixture.world,
            EntitySpawnRequest {
                entity_type: &vanilla_entities::ZOMBIE,
                placement: EntitySpawnPlacement::Block {
                    pos: BlockPos::new(8, 64, 8),
                    try_move_down: false,
                    moved_up: false,
                },
                reason: EntitySpawnReason::Command,
                finalize_spawn: false,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: false,
            },
        )
        .expect("zombie spawns");
        let dying_living = dying.as_living_entity().expect("zombie is living");

        OozingBehavior.on_mob_removed(&fixture.world, dying_living);

        let search = dying_living.bounding_box().inflate(4.0);
        let slimes = fixture
            .world
            .get_entities_in_aabb_matching(&search, |entity| {
                entity.entity_type() == &vanilla_entities::SLIME
            });
        assert_eq!(slimes.len(), 2);
        for slime_entity in &slimes {
            let slime = slime_entity
                .downcast_ref::<SlimeEntity>()
                .expect("spawned entity is SlimeEntity");
            assert_eq!(slime.size(), 2);
        }

        // Now cap maxEntityCramming to 2: two slimes are already nearby, so 0 more spawn.
        assert!(
            fixture
                .world
                .set_game_rule(&vanilla_game_rules::MAX_ENTITY_CRAMMING, 2)
        );
        OozingBehavior.on_mob_removed(&fixture.world, dying_living);
        let after = fixture
            .world
            .get_entities_in_aabb_matching(&search, |entity| {
                entity.entity_type() == &vanilla_entities::SLIME
            });
        assert_eq!(after.len(), 2);
    }
}
