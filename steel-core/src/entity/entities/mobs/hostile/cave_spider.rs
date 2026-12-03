//! Vanilla `net.minecraft.world.entity.monster.CaveSpider`.
//!
//! Melee hostile mob built on the shared `Monster` layer: attributes and
//! dimensions come from the extracted `entities.json`, the AI is the vanilla
//! skeleton (float, melee attack, random stroll, look goals) plus the standard
//! hostile target selector. Daylight burning is driven by the
//! `minecraft:burn_in_daylight` entity type tag, not by this file.
//!
//! Vanilla `CaveSpider.doHurtTarget` also poisons the victim: `Poison` for
//! `140 * 20` ticks (300 on hard) with amplifier `0` whenever the difficulty is
//! not peaceful. That hook is `poison_bite` below, called from `do_hurt_target`
//! after the target was actually hurt, so a missed swing cannot poison.

use std::iter::empty;
use std::sync::Weak;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::CaveSpiderEntityData;
use steel_registry::vanilla_mob_effects::POISON;
use steel_registry::{sound_events, vanilla_attributes};
use steel_utils::locks::SyncMutex;
use steel_utils::types::Difficulty;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, MobEffectInstance, Monster,
    PathfinderMob, SharedEntity, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;

/// Vanilla `CaveSpider.doHurtTarget` poison duration on normal difficulty.
pub const CAVE_SPIDER_POISON_TICKS: i32 = 140 * 20;

/// Vanilla hard-difficulty poison duration (`300 * 20`).
pub const CAVE_SPIDER_POISON_TICKS_HARD: i32 = 300 * 20;

/// Vanilla `net.minecraft.world.entity.monster.CaveSpider`.
#[entity_behavior(class = "CaveSpider")]
pub struct CaveSpiderEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<CaveSpiderEntityData>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `CaveSpiderEntity`.
unsafe impl DowncastType for CaveSpiderEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/cave_spider");
}

impl CaveSpiderEntity {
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

        let mut entity_data = CaveSpiderEntityData::new();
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
        }
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
    }

    /// Vanilla `CaveSpider.doHurtTarget`: poison the victim for `140 * 20`
    /// ticks (`300 * 20` on hard) at amplifier `0`, and only when the
    /// difficulty is not peaceful.
    pub fn poison_bite(&self, world: &World, target: &SharedEntity) {
        let duration = match world.difficulty() {
            Difficulty::Peaceful => return,
            Difficulty::Hard => CAVE_SPIDER_POISON_TICKS_HARD,
            _ => CAVE_SPIDER_POISON_TICKS,
        };
        let Some(victim) = target.as_living_entity() else {
            return;
        };
        victim.add_mob_effect(MobEffectInstance::simple(POISON, duration, 0));
    }
}

impl DefaultEntityPush for CaveSpiderEntity {}

impl Entity for CaveSpiderEntity {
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

    fn play_step_sound(&self, _pos: BlockPos, _block_state: BlockStateId) {
        self.play_sound(&sound_events::ENTITY_SPIDER_STEP, 0.15, 1.0);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
    }
}

impl LivingEntity for CaveSpiderEntity {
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
        Some(&sound_events::ENTITY_SPIDER_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_SPIDER_DEATH)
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

impl Mob for CaveSpiderEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    /// Vanilla `CaveSpider.doHurtTarget`: after a successful bite, poison the
    /// victim. Steel applies the same rule here instead of inside
    /// `MeleeAttackGoal`, so every path that lands a melee hit gets the poison.
    fn do_hurt_target(&self, entity: &SharedEntity, world: &World, target: &SharedEntity) -> bool {
        let hurt = self.default_hurt_target(entity, world, target);
        if hurt {
            self.poison_bite(world, target);
        }
        hurt
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_SPIDER_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for CaveSpiderEntity {}

impl PathfinderMob for CaveSpiderEntity {}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Weak};

    use glam::DVec3;
    use simdnbt::borrow::read_compound;
    use simdnbt::owned::NbtCompound;
    use steel_registry::vanilla_mob_effects::POISON;
    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::types::Difficulty;

    use super::{CAVE_SPIDER_POISON_TICKS, CAVE_SPIDER_POISON_TICKS_HARD, CaveSpiderEntity};
    use crate::entity::{Entity, LivingEntity, SharedEntity};
    use crate::test_support::fresh_test_world_with_difficulty;

    #[test]
    fn cave_spider_uses_registry_attributes_and_round_trips_nbt() {
        init_vanilla_registry();
        let cave_spider =
            CaveSpiderEntity::new(&vanilla_entities::CAVE_SPIDER, 1, DVec3::ZERO, Weak::new());
        assert!((cave_spider.get_max_health() - 12.0).abs() < 1e-4);

        let mut nbt = NbtCompound::new();
        cave_spider.save_additional(&mut nbt);

        let loaded =
            CaveSpiderEntity::new(&vanilla_entities::CAVE_SPIDER, 2, DVec3::ZERO, Weak::new());
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(&bytes))
            .unwrap_or_else(|error| panic!("reborrow failed: {error}"));
        loaded.load_additional((&borrowed).into());
        assert!(loaded.get_health() > 0.0);
    }

    /// Vanilla `CaveSpider.doHurtTarget`: poison for `140 * 20` ticks at
    /// amplifier 0 on normal difficulty.
    #[test]
    fn poison_bite_uses_normal_duration_and_amplifier() {
        init_vanilla_registry();
        let fixture =
            fresh_test_world_with_difficulty("cave_spider_poison_normal", Difficulty::Normal);
        let world = &fixture.world;
        let spider =
            CaveSpiderEntity::new(&vanilla_entities::CAVE_SPIDER, 1, DVec3::ZERO, Weak::new());
        let victim = CaveSpiderEntity::new(
            &vanilla_entities::CAVE_SPIDER,
            2,
            DVec3::new(1.0, 0.0, 0.0),
            Arc::downgrade(world),
        );
        let victim_entity: SharedEntity = Arc::new(victim);

        spider.poison_bite(world, &victim_entity);

        let effects = victim_entity
            .as_living_entity()
            .expect("the victim is a living entity")
            .living_base()
            .active_mob_effects();
        assert_eq!(effects.len(), 1, "exactly one effect must be applied");
        assert_eq!(effects[0].effect().key, POISON.key);
        assert_eq!(effects[0].duration(), CAVE_SPIDER_POISON_TICKS);
        assert_eq!(effects[0].amplifier(), 0);
    }

    /// Hard difficulty doubles the poison length; peaceful applies nothing.
    #[test]
    fn poison_bite_scales_with_difficulty_and_skips_peaceful() {
        init_vanilla_registry();
        for (difficulty, expected) in [
            (Difficulty::Easy, Some(CAVE_SPIDER_POISON_TICKS)),
            (Difficulty::Hard, Some(CAVE_SPIDER_POISON_TICKS_HARD)),
            (Difficulty::Peaceful, None),
        ] {
            let key = format!("cave_spider_poison_{difficulty:?}");
            let fixture = fresh_test_world_with_difficulty(key.as_str(), difficulty);
            let world = &fixture.world;
            let spider = CaveSpiderEntity::new(
                &vanilla_entities::CAVE_SPIDER,
                1,
                DVec3::ZERO,
                Weak::new(),
            );
            let victim = CaveSpiderEntity::new(
                &vanilla_entities::CAVE_SPIDER,
                2,
                DVec3::new(1.0, 0.0, 0.0),
                Arc::downgrade(world),
            );
            let victim_entity: SharedEntity = Arc::new(victim);

            spider.poison_bite(world, &victim_entity);

            let effects = victim_entity
                .as_living_entity()
                .expect("the victim is a living entity")
                .living_base()
                .active_mob_effects();
            match expected {
                Some(duration) => {
                    assert_eq!(effects.len(), 1, "{difficulty:?} must poison");
                    assert_eq!(effects[0].duration(), duration, "{difficulty:?}");
                }
                None => assert!(effects.is_empty(), "peaceful must not poison"),
            }
        }
    }
}
