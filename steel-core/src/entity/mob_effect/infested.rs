//! `InfestedMobEffect` behavior.

use std::sync::Arc;

use steel_registry::vanilla_entities;

use super::MobEffectBehavior;
use crate::entity::{
    EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, LivingEntity, spawn_entity,
};
use crate::world::World;

/// Chance per hit, mirroring vanilla `InfestedMobEffect.CHANCE_TO_SPAWN`.
const CHANCE_TO_SPAWN: f32 = 0.1;
/// Minimum silverfish spawned per trigger (`1`), matching vanilla `InfestedMobEffect`.
const MIN_SILVERFISH: i32 = 1;
/// Maximum silverfish spawned per trigger (`2`), matching vanilla `InfestedMobEffect`.
const MAX_SILVERFISH: i32 = 2;

/// Infested mob effect behavior.
pub struct InfestedBehavior;

impl MobEffectBehavior for InfestedBehavior {
    /// Vanilla `InfestedMobEffect.onMobHurt`: each hit has a 10% chance to spill
    /// one to two silverfish around the mob (independent of effect amplifier).
    fn on_mob_hurt(&self, world: &Arc<World>, mob: &dyn LivingEntity, _amplifier: i32) {
        if rand::random::<f32>() >= CHANCE_TO_SPAWN {
            return;
        }
        let pos = mob.block_position();
        let count = rand::random_range(MIN_SILVERFISH..=MAX_SILVERFISH);
        for _ in 0..count {
            let request = EntitySpawnRequest {
                entity_type: &vanilla_entities::SILVERFISH,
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
            let _ = spawn_entity(world, request);
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::entity_type::EntityTypeRef;
    use steel_registry::vanilla_mob_effects;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::MobEffectInstance;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn infested_spawns_one_to_two_silverfish_independent_of_amplifier() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("infested_mob_effect");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let target = spawn_entity(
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
        let target_living = target.as_living_entity().expect("zombie is living");
        let search = target_living.bounding_box().inflate(4.0);

        let mut prev_count = 0usize;
        let mut triggers = 0usize;
        // 300 hits at 10% probability has <1e-13 chance of zero triggers.
        for _ in 0..300 {
            InfestedBehavior.on_mob_hurt(&fixture.world, target_living, 5);
            let now = fixture
                .world
                .get_entities_in_aabb_matching(&search, |entity| {
                    entity.entity_type() == &vanilla_entities::SILVERFISH
                })
                .len();
            let delta = now - prev_count;
            if delta > 0 {
                assert!(
                    (1..=2).contains(&delta),
                    "each Infested trigger must spawn 1..=2 silverfish, got {delta}"
                );
                triggers += 1;
            }
            prev_count = now;
        }
        assert!(triggers > 0, "Infested should trigger across 300 hits");
    }

    #[test]
    fn default_can_be_affected_checks_every_immunity_tag_independently() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("mob_effect_tag_immunities");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let spawn = |entity_type: EntityTypeRef| {
            spawn_entity(
                &fixture.world,
                EntitySpawnRequest {
                    entity_type,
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
            .expect("mob spawns")
        };

        let silverfish = spawn(&vanilla_entities::SILVERFISH);
        let sf = silverfish.as_living_entity().expect("silverfish is living");
        assert!(!sf.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::INFESTED,
            100,
            0,
        )));
        assert!(sf.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::SPEED,
            100,
            0,
        )));

        let slime = spawn(&vanilla_entities::SLIME);
        let sl = slime.as_living_entity().expect("slime is living");
        assert!(!sl.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::OOZING,
            100,
            0,
        )));
        assert!(sl.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::SPEED,
            100,
            0,
        )));

        let zombie = spawn(&vanilla_entities::ZOMBIE);
        let zb = zombie.as_living_entity().expect("zombie is living");
        assert!(!zb.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::POISON,
            100,
            0,
        )));
        assert!(!zb.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::REGENERATION,
            100,
            0,
        )));
        assert!(zb.can_be_affected(&MobEffectInstance::with_duration(
            &vanilla_mob_effects::SPEED,
            100,
            0,
        )));
    }
}
