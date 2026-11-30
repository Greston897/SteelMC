//! `WindChargedMobEffect` behavior.

use std::sync::Arc;

use glam::DVec3;
use steel_registry::particle_type::ParticleData;
use steel_registry::sound_event::SoundEventHolder;
use steel_registry::{sound_events, vanilla_damage_types, vanilla_particle_types};

use super::MobEffectBehavior;
use crate::entity::LivingEntity;
use crate::entity::damage::DamageSource;
use crate::world::{
    ExplosionInteraction, ExplosionOptions, SimpleExplosionDamageCalculator, World,
};

/// Vanilla `WindChargedMobEffect` burst radius (`3.5F`).
const WIND_CHARGED_RADIUS: f32 = 3.5;

/// Vanilla `WindChargedMobEffect` damage calculator: neither breaks/triggers
/// blocks nor deals explosion damage, and applies a 1.5x knockback multiplier.
const WIND_CHARGED_DAMAGE_CALCULATOR: SimpleExplosionDamageCalculator =
    SimpleExplosionDamageCalculator::new(false, false, Some(1.5), None);

/// Wind charged mob effect behavior.
pub struct WindChargedBehavior;

impl MobEffectBehavior for WindChargedBehavior {
    /// Vanilla `WindChargedMobEffect.onMobRemoved`: the dying mob bursts into a
    /// blockless, damageless wind-charge explosion at its midpoint.
    fn on_mob_removed(&self, world: &Arc<World>, mob: &dyn LivingEntity) {
        let bb = mob.bounding_box();
        let center = DVec3::new(
            mob.position().x,
            f64::midpoint(bb.min_y(), bb.max_y()),
            mob.position().z,
        );
        let mut options = ExplosionOptions::new(
            center,
            WIND_CHARGED_RADIUS,
            ExplosionInteraction::Trigger,
        );
        options.damage_source = Some(DamageSource::environment(
            &vanilla_damage_types::WIND_CHARGE,
        ));
        options.damage_calculator = Some(&WIND_CHARGED_DAMAGE_CALCULATOR);
        options.small_explosion_particle =
            ParticleData::simple(&vanilla_particle_types::GUST_EMITTER_SMALL);
        options.large_explosion_particle =
            ParticleData::simple(&vanilla_particle_types::GUST_EMITTER_LARGE);
        options.explosion_sound =
            SoundEventHolder::registry(&sound_events::ENTITY_WIND_CHARGE_WIND_BURST);
        world.explode(options);
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{vanilla_blocks, vanilla_entities};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::{
        EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, spawn_entity,
    };
    use crate::player::ResetReason;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn wind_charged_death_burst_is_damageless_blockless_and_pushes_nearby_players() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("wind_charged_mob_effect");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let button_pos = BlockPos::new(8, 64, 9);
        fixture.world.set_block(
            button_pos,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_ALL,
        );

        let victim = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Nearby", 30).build();
        victim
            .base()
            .set_position_local(DVec3::new(9.5, 64.0, 8.0));
        victim.set_client_loaded(true);
        assert!(
            fixture
                .world
                .add_player(Arc::clone(&victim), ResetReason::InitialJoin)
        );
        let initial_health = victim.health();

        let dying = spawn_entity(
            &fixture.world,
            EntitySpawnRequest {
                entity_type: &vanilla_entities::ZOMBIE,
                placement: EntitySpawnPlacement::Exact {
                    pos: DVec3::new(8.0, 64.0, 8.0),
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
        let dying_living = dying.as_living_entity().expect("zombie is living");

        WindChargedBehavior.on_mob_removed(&fixture.world, dying_living);

        assert_eq!(victim.health(), initial_health);
        assert!(
            victim.velocity().x > 0.0,
            "wind charged burst must push nearby players, got {:?}",
            victim.velocity()
        );
        assert_eq!(
            fixture.world.get_block_state(button_pos),
            vanilla_blocks::STONE.default_state()
        );
    }
}
