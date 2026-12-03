//! Vanilla `net.minecraft.world.entity.monster.ElderGuardian`.
//!
//! The elder guardian shares the whole `Guardian` synced-data layout; it only
//! differs in attributes, size and the mining-fatigue curse.
//!
//! Both guardian attacks are implemented.
//!
//! * The laser beam is implemented (`tick_guardian_beam`, sharing
//!   `guardian::GUARDIAN_ATTACK_TIME` / `GUARDIAN_BEAM_RANGE_SQ` /
//!   `GUARDIAN_BEAM_DAMAGE` with the ordinary guardian). An earlier revision of
//!   this header said it was missing, which was wrong.
//! * The mining-fatigue curse is implemented (`custom_server_ai_step`, every
//!   1,200 ticks, radius 50, `Mining Fatigue III` for 6,000 ticks, plus the
//!   `GuardianElderEffect` client event) -- an earlier revision of this header
//!   said it was missing, which was wrong.
//!
//! The beam charges before the curse in `custom_server_ai_step`, so the curse
//! interval (1,200 ticks) never delays it.

use std::iter::empty;
use std::sync::{Arc, Weak};

use glam::DVec3;
use rand::Rng;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::CGameEvent;
use steel_protocol::packets::game::GameEventType::GuardianElderEffect;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::fluid::is_water_fluid;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_damage_types;
use steel_registry::vanilla_entity_data::GuardianEntityData;
use steel_registry::vanilla_mob_effects::MINING_FATIGUE;
use steel_registry::{sound_events, vanilla_attributes};
use steel_utils::locks::SyncMutex;
use steel_utils::types::GameType::Adventure;
use steel_utils::types::GameType::Survival;
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey};

use crate::entity::MobEffectInstance;
use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::entities::mobs::hostile::guardian;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySpawnReason, EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, Monster,
    PathfinderMob, SharedEntity, SpawnRule, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::world::LevelReader;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;

/// Vanilla `ElderGuardian`: mining fatigue curse constants.
const CURSE_INTERVAL_TICKS: i32 = 1_200;
const CURSE_RADIUS: f64 = 50.0;
const CURSE_DURATION_TICKS: i32 = 6_000;
const CURSE_AMPLIFIER: i32 = 2;

/// Vanilla `net.minecraft.world.entity.monster.ElderGuardian`.
#[entity_behavior(class = "ElderGuardian", spawn_rule)]
pub struct ElderGuardianEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<GuardianEntityData>,
    curse_ticks: SyncMutex<i32>,
    /// Ticks the guardian laser has been charging (vanilla `Guardian.attackTime`).
    beam_ticks: SyncMutex<i32>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `ElderGuardianEntity`.
unsafe impl DowncastType for ElderGuardianEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/elder_guardian");
}

impl ElderGuardianEntity {
    /// Vanilla `Guardian.checkGuardianSpawnRules`: guardians may only pick a
    /// spot inside water that still has water below it.
    pub(crate) const SPAWN_RULE: SpawnRule = Self::check_guardian_spawn_rules;

    fn check_guardian_spawn_rules(
        entity_type: EntityTypeRef,
        level: &dyn LevelReader,
        spawn_reason: EntitySpawnReason,
        pos: BlockPos,
        _random: &mut dyn Rng,
    ) -> bool {
        is_water_fluid(level.get_block_state(pos).get_fluid_state().fluid_id)
            && is_water_fluid(
                level
                    .get_block_state(pos.below())
                    .get_fluid_state()
                    .fluid_id,
            )
            && <Self as Mob>::check_mob_spawn_rules(entity_type, level, spawn_reason, pos)
    }

    /// Creates a new entity of this vanilla type.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Loads a saved entity of this vanilla type.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self::new_with_base(
            EntityBase::from_load(load, entity_type.dimensions),
            entity_type,
        )
    }

    fn new_with_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let living_base = LivingEntityBase::new(entity_type);
        let mob_base = MobBase::new();

        let mut entity_data = GuardianEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);

        {
            let mut goal_selector = mob_base.goal_selector().lock();
            goal_selector.add_goal(0, FloatGoal::new(&mob_base));
            goal_selector.add_goal(2, MeleeAttackGoal::new(1.0, false));
            goal_selector.add_goal(7, WaterAvoidingRandomStrollGoal::new(1.0));
            goal_selector.add_goal(8, LookAtPlayerGoal::new(8.0));
            goal_selector.add_goal(9, RandomLookAroundGoal::new());

            let mut target_selector = mob_base.target_selector().lock();
            target_selector.add_goal(1, HurtByTargetGoal::new().set_alert_others(empty()));
            target_selector.add_goal(
                2,
                NearestAttackableTargetGoal::new_for_players(true, |_, _| true),
            );
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
            curse_ticks: SyncMutex::new(0),
            beam_ticks: SyncMutex::new(0),
        }
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
    }
}

impl DefaultEntityPush for ElderGuardianEntity {}

impl Entity for ElderGuardianEntity {
    fn is_hard_collision_relevant(&self) -> bool {
        false
    }

    fn as_default_entity_push(&self) -> Option<&dyn DefaultEntityPush> {
        Some(self)
    }

    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }

    fn movement_emission(&self) -> EntityMovementEmission {
        EntityMovementEmission::Events
    }

    fn base_tick(&self) {
        Mob::base_tick_mob(self);
    }

    fn dimensions_for_pose(&self, _pose: EntityPose) -> EntityDimensions {
        let scale = LivingEntity::get_scale(self);
        if self.entity_type.fixed {
            self.entity_type.dimensions
        } else {
            self.entity_type.dimensions.scale(scale)
        }
    }

    fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
        Some(&self.entity_data)
    }

    fn update_data_before_sync(&self) {
        self.update_dirty_mob_effect_entity_data();
    }

    fn max_up_step(&self) -> f32 {
        self.attributes()
            .lock()
            .get_value(vanilla_attributes::STEP_HEIGHT)
            .unwrap_or(f64::from(DEFAULT_STEP_HEIGHT)) as f32
    }

    fn sound_source(&self) -> SoundSource {
        Monster::sound_source_monster(self)
    }

    fn fall_sounds(&self) -> (SoundEventRef, SoundEventRef) {
        Monster::fall_sounds_monster(self)
    }

    fn swim_sound(&self) -> SoundEventRef {
        Monster::swim_sound_monster(self)
    }

    fn swim_splash_sound(&self) -> SoundEventRef {
        Monster::swim_splash_sound_monster(self)
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
    }
}

impl LivingEntity for ElderGuardianEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn get_health(&self) -> f32 {
        *self.entity_data.lock().living_entity().health.get()
    }

    fn set_health(&self, health: f32) {
        let max_health = self.get_max_health();
        let clamped = health.clamp(0.0, max_health);
        self.entity_data
            .lock()
            .living_entity_mut()
            .health
            .set(clamped);
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ELDER_GUARDIAN_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ELDER_GUARDIAN_DEATH)
    }

    fn should_drop_experience(&self) -> bool {
        Monster::should_drop_experience_monster(self)
    }

    fn should_drop_loot(&self, world: &World) -> bool {
        Monster::should_drop_loot_monster(self, world)
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        Monster::monster_ai_step(self, entity)
    }
}

impl ElderGuardianEntity {
    /// Vanilla `Guardian.attackTime` beam shared with `GuardianEntity`.
    ///
    /// Charges while a target stays within the guardian beam range and, once the
    /// charge reaches `GUARDIAN_ATTACK_TIME`, hurts the target for the guardian's
    /// magic damage. Losing the target resets the charge.
    fn tick_guardian_beam(&self, world: &Arc<World>) {
        let chasing = self.target().filter(|target| {
            let offset = target.position() - self.position();
            offset.length_squared() <= guardian::GUARDIAN_BEAM_RANGE_SQ
        });
        let Some(target) = chasing else {
            *self.beam_ticks.lock() = 0;
            return;
        };

        let mut beam_ticks = self.beam_ticks.lock();
        *beam_ticks += 1;
        if *beam_ticks < guardian::GUARDIAN_ATTACK_TIME {
            return;
        }
        *beam_ticks = 0;
        drop(beam_ticks);

        let damage = DamageSource::environment(&vanilla_damage_types::MAGIC);
        target.hurt(world, &damage, guardian::GUARDIAN_BEAM_DAMAGE);
    }
}

impl Mob for ElderGuardianEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    /// Vanilla `ElderGuardian.customServerAiStep`: every 1,200 ticks, applies
    /// `Mining Fatigue III` (`duration = 6000`, `amplifier = 2`) and sends the
    /// ghostly `GuardianElderEffect` client event to every survival/adventure
    /// player within 50 blocks who lacks Mining Fatigue III or has `< 1200` ticks left.
    fn custom_server_ai_step(&self) {
        let Some(world) = self.level() else {
            return;
        };
        // Vanilla `Guardian` beam: the elder guardian has the same charging laser
        // as the ordinary one, so it runs before the curse, which has its own
        // interval and must not gate the beam.
        self.tick_guardian_beam(&world);
        {
            let mut ticks = self.curse_ticks.lock();
            *ticks += 1;
            if *ticks < CURSE_INTERVAL_TICKS {
                return;
            }
            *ticks = 0;
        }
        let pos = self.position();
        let r2 = CURSE_RADIUS * CURSE_RADIUS;
        world.players.iter_players(|_, player| {
            let mode = player.game_mode();
            if !matches!(mode, Survival | Adventure) || !LivingEntity::is_alive(player.as_ref()) {
                return true;
            }
            if player.position().distance_squared(pos) >= r2 {
                return true;
            }
            let needs_curse = player.mob_effect(MINING_FATIGUE).is_none_or(|active| {
                active.amplifier() < CURSE_AMPLIFIER || active.duration() < CURSE_INTERVAL_TICKS
            });
            if needs_curse {
                player.send_packet(CGameEvent {
                    event: GuardianElderEffect,
                    data: 1.0,
                });
                player.add_mob_effect(MobEffectInstance::with_duration(
                    MINING_FATIGUE,
                    CURSE_DURATION_TICKS,
                    CURSE_AMPLIFIER,
                ));
            }
            true
        });
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_ELDER_GUARDIAN_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for ElderGuardianEntity {}

impl PathfinderMob for ElderGuardianEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use crate::entity::Mob as _;

    use super::{
        CURSE_AMPLIFIER, CURSE_DURATION_TICKS, CURSE_INTERVAL_TICKS, CURSE_RADIUS,
        ElderGuardianEntity, guardian,
    };

    fn guardian() -> ElderGuardianEntity {
        init_vanilla_registry();
        ElderGuardianEntity::new(
            &vanilla_entities::ELDER_GUARDIAN,
            1,
            DVec3::ZERO,
            Weak::new(),
        )
    }

    /// The four curse constants come straight from vanilla
    /// `ElderGuardian.customServerAiStep`: every 1,200 ticks, radius 50,
    /// `Mining Fatigue III` for 6,000 ticks. Any of them being off changes how
    /// often players get cursed without failing anything else.
    #[test]
    fn curse_constants_match_vanilla() {
        assert_eq!(CURSE_INTERVAL_TICKS, 1_200);
        assert_eq!(CURSE_RADIUS, 50.0);
        assert_eq!(CURSE_DURATION_TICKS, 6_000);
        assert_eq!(CURSE_AMPLIFIER, 2);
    }

    /// The curse duration must outlast the interval, otherwise a player standing
    /// still in range would drop out of Mining Fatigue between pulses and the
    /// "already cursed, skip" check in `custom_server_ai_step` would never fire.
    #[test]
    fn curse_duration_outlasts_the_pulse_interval() {
        const { assert!(CURSE_DURATION_TICKS > CURSE_INTERVAL_TICKS) };
    }

    /// A guardian spawned without a world has nothing to curse, and must return
    /// quietly instead of panicking on the missing level.
    #[test]
    fn custom_server_ai_step_without_a_level_is_a_no_op() {
        let guardian = guardian();

        guardian.custom_server_ai_step();
        guardian.custom_server_ai_step();

        // The beam also needs a world, so neither counter may advance.
        assert_eq!(*guardian.curse_ticks.lock(), 0);
        assert_eq!(*guardian.beam_ticks.lock(), 0);
    }

    /// The elder guardian shares the ordinary guardian's beam numbers: an 80-tick
    /// charge, a 16-block squared range and 2.0 magic damage. Pinning them here
    /// stops the two classes drifting apart, which is how the elder guardian
    /// ended up with no beam at all.
    #[test]
    fn beam_constants_are_shared_with_the_ordinary_guardian() {
        assert_eq!(guardian::GUARDIAN_ATTACK_TIME, 80);
        assert!((guardian::GUARDIAN_BEAM_RANGE_SQ - 256.0).abs() < f64::EPSILON);
        assert!((guardian::GUARDIAN_BEAM_DAMAGE - 2.0).abs() < f32::EPSILON);
        const {
            assert!(
                guardian::GUARDIAN_ATTACK_TIME > 0
            );
        };
    }

    /// A fresh elder guardian starts with both counters at zero, so the first
    /// beam charges from tick one and the curse fires after a full interval.
    #[test]
    fn fresh_elder_guardian_starts_with_zeroed_counters() {
        let guardian = guardian();
        assert_eq!(*guardian.beam_ticks.lock(), 0);
        assert_eq!(*guardian.curse_ticks.lock(), 0);
    }
}
