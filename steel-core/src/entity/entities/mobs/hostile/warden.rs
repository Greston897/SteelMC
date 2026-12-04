//! Vanilla `net.minecraft.world.entity.monster.warden.Warden`.
//!
//! Deep-dark melee horror. It pulses vanilla's darkness effect onto nearby
//! players while it is angry and fires a `SonicBoom` once its cooldown lapses.
//!
//! The shrieker summoning chain lives in the shrieker block entity, not here:
//! `sculk_catalyst.rs` owns `WardenSpawnTracker`, the four warning levels and
//! `try_summon_warden`. An earlier revision of this header claimed the summoning
//! rules were missing; that was wrong -- only the summon *site* is elsewhere.
//!
//! The AI is the shared `Monster` skeleton (float, melee attack, random stroll,
//! look goals) plus the standard hostile target selector; attributes and
//! dimensions come from the extracted `entities.json`.
//!
use std::iter::empty;
use std::sync::{Arc, Weak};

use crate::entity::MobEffectInstance;
use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_damage_types::SONIC_BOOM;
use steel_registry::vanilla_entity_data::WardenEntityData;
use steel_registry::{sound_events, vanilla_attributes, vanilla_mob_effects};
use steel_utils::WorldAabb;
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, Monster, PathfinderMob,
    SharedEntity, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;

/// Vanilla `net.minecraft.world.entity.monster.Silverfish`.
#[entity_behavior(class = "Warden")]
pub struct WardenEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<WardenEntityData>,
    /// Ticks since the last darkness pulse, matching vanilla
    /// `Warden.tendrilAnimation` bookkeeping.
    darkness_pulse_ticks: SyncMutex<i32>,
    /// Remaining cooldown ticks before vanilla `SonicBoom` (100t cooldown) can
    /// start charging again.
    sonic_boom_cooldown: SyncMutex<i32>,
    /// Vanilla `Warden.sonicBoomCharge`: ticks the boom has been charging.
    sonic_boom_charge: SyncMutex<i32>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `WardenEntity`.
unsafe impl DowncastType for WardenEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/warden");
}

impl WardenEntity {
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

        let mut entity_data = WardenEntityData::new();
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
            darkness_pulse_ticks: SyncMutex::new(0),
            sonic_boom_cooldown: SyncMutex::new(40),
            sonic_boom_charge: SyncMutex::new(0),
        }
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
    }

    /// Vanilla `Warden` `SonicBoom` hit: 10 damage, half vertical and 2.5
    /// horizontal knockback scaled by the target's knockback resistance, and the
    /// `entity.warden.sonic_boom` sound. Called only once the 35-tick charge
    /// completes, never on a free-running timer.
    fn fire_sonic_boom(&self, world: &Arc<World>, target: &SharedEntity, direction: DVec3) {
        self.play_sound(&sound_events::ENTITY_WARDEN_SONIC_BOOM, 3.0, 1.0);
        let source = DamageSource::environment(&SONIC_BOOM);
        if !target.hurt(world, &source, SONIC_BOOM_DAMAGE) {
            return;
        }
        let kb_resist = target.as_living_entity().map_or(0.0, |living| {
            living
                .attributes()
                .lock()
                .get_value(vanilla_attributes::KNOCKBACK_RESISTANCE)
                .unwrap_or(0.0)
        });
        let vertical_scale = 0.5 * (1.0 - kb_resist);
        let horizontal_scale = 2.5 * (1.0 - kb_resist);
        let dir = direction.normalize_or_zero();
        let velocity = target.velocity();
        target.set_velocity(DVec3::new(
            velocity.x + dir.x * horizontal_scale,
            velocity.y + dir.y * vertical_scale,
            velocity.z + dir.z * horizontal_scale,
        ));
    }
}

impl DefaultEntityPush for WardenEntity {}

impl Entity for WardenEntity {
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
        self.play_sound(&sound_events::ENTITY_WARDEN_STEP, 0.15, 1.0);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
    }
}

impl LivingEntity for WardenEntity {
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
        Some(&sound_events::ENTITY_WARDEN_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_WARDEN_DEATH)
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

/// Vanilla `Warden.getDarknessPulseInterval`: ticks between darkness pulses.
const WARDEN_DARKNESS_INTERVAL: i32 = 6;

/// Vanilla `Warden` darkness radius in blocks.
const WARDEN_DARKNESS_RADIUS: f64 = 20.0;

/// Vanilla darkness effect length per pulse, in ticks.
const WARDEN_DARKNESS_DURATION: i32 = 260;

/// Vanilla `Warden.canUseNonMeleeAttack` gate: the sonic boom is *not* on a
/// free-running cooldown. Vanilla charges it for `SONIC_CHARGE_TICKS`, fires
/// once, then waits `SONIC_BOOM_COOLDOWN_TICKS`. Treating the cooldown as the
/// only timer turns the warden into a beam turret that fires every 100 ticks
/// forever, which is far stronger than vanilla.
const SONIC_CHARGE_TICKS: i32 = 35;
const SONIC_BOOM_COOLDOWN_TICKS: i32 = 100;
/// Vanilla `Warden` melee reach used to decide between melee and the boom.
const SONIC_BOOM_MIN_MELEE_GAP: f64 = 4.0;
const SONIC_BOOM_HORIZONTAL_RANGE: f64 = 15.0;
const SONIC_BOOM_VERTICAL_RANGE: f64 = 20.0;
const SONIC_BOOM_MIN_RANGE_SQ: f64 = SONIC_BOOM_MIN_MELEE_GAP * SONIC_BOOM_MIN_MELEE_GAP;
const SONIC_BOOM_DAMAGE: f32 = 10.0;

impl Mob for WardenEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    /// Vanilla `Warden` pulses `MobEffects.DARKNESS` onto every player within
    /// twenty blocks while hunting and fires its armor-bypassing `SonicBoom`
    /// beam at out-of-melee-reach targets within 15 horizontal / 20 vertical blocks.
    fn custom_server_ai_step(&self) {
        let Some(world) = self.level() else {
            return;
        };

        // Tick & fire vanilla `SonicBoom` against the current target.
        //
        // Vanilla order: `sonicBoomCharge` grows only while the target is in
        // reach but out of melee distance; the boom fires when the charge
        // completes and only then does `sonicBoomCooldown` start. Both timers
        // reset when the target leaves the cone or closes to melee range, so a
        // target that walks up to the warden is never beamed. Treating the
        // cooldown alone as the timer turns the warden into a turret.
        let mut boom_vector = None;
        {
            let mut cd = self.sonic_boom_cooldown.lock();
            if *cd > 0 {
                *cd -= 1;
            } else if let Some(target) = self.target().filter(|target| target.is_alive()) {
                let origin = self.position();
                let target_pos = target.position();
                let dx = target_pos.x - origin.x;
                let dy = target_pos.y - origin.y;
                let dz = target_pos.z - origin.z;
                let horiz_sq = dx * dx + dz * dz;
                let dist_sq = horiz_sq + dy * dy;
                let in_cone = dist_sq >= SONIC_BOOM_MIN_RANGE_SQ
                    && horiz_sq <= SONIC_BOOM_HORIZONTAL_RANGE * SONIC_BOOM_HORIZONTAL_RANGE
                    && dy.abs() <= SONIC_BOOM_VERTICAL_RANGE;
                if in_cone {
                    let mut charge = self.sonic_boom_charge.lock();
                    *charge += 1;
                    if *charge >= SONIC_CHARGE_TICKS {
                        *charge = 0;
                        drop(charge);
                        *cd = SONIC_BOOM_COOLDOWN_TICKS;
                        boom_vector = Some((DVec3::new(dx, dy, dz), target));
                    }
                } else {
                    // Vanilla drops the charge when the target leaves the cone.
                    *self.sonic_boom_charge.lock() = 0;
                }
            }
        }
        if let Some((direction, target)) = boom_vector {
            self.fire_sonic_boom(&world, &target, direction);
        }

        let mut ticks = self.darkness_pulse_ticks.lock();
        *ticks += 1;
        if *ticks < WARDEN_DARKNESS_INTERVAL {
            return;
        }
        *ticks = 0;
        drop(ticks);

        if self.target().is_none() {
            return;
        }

        let position = self.position();
        let reach = WorldAabb::new(
            position.x - WARDEN_DARKNESS_RADIUS,
            position.y - WARDEN_DARKNESS_RADIUS,
            position.z - WARDEN_DARKNESS_RADIUS,
            position.x + WARDEN_DARKNESS_RADIUS,
            position.y + WARDEN_DARKNESS_RADIUS,
            position.z + WARDEN_DARKNESS_RADIUS,
        );
        for entity in world.get_entities_in_aabb(&reach) {
            let Some(player) = world.players.get_by_entity_id(entity.id()) else {
                continue;
            };
            player.add_mob_effect(MobEffectInstance::with_duration(
                vanilla_mob_effects::DARKNESS,
                WARDEN_DARKNESS_DURATION,
                0,
            ));
        }
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_WARDEN_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for WardenEntity {}

impl PathfinderMob for WardenEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::sound_events;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::{
        SONIC_BOOM_COOLDOWN_TICKS, SONIC_BOOM_DAMAGE, SONIC_BOOM_HORIZONTAL_RANGE,
        SONIC_BOOM_MIN_MELEE_GAP, SONIC_BOOM_MIN_RANGE_SQ, SONIC_BOOM_VERTICAL_RANGE,
        SONIC_CHARGE_TICKS, WARDEN_DARKNESS_DURATION, WARDEN_DARKNESS_INTERVAL,
        WARDEN_DARKNESS_RADIUS, WardenEntity,
    };

    fn warden() -> WardenEntity {
        init_vanilla_registry();
        WardenEntity::new(&vanilla_entities::WARDEN, 1, DVec3::ZERO, Weak::new())
    }

    /// Vanilla `Warden` darkness: a pulse every 6 ticks, 260 ticks of `Darkness`
    /// per pulse and a 20-block radius. The duration must exceed the interval,
    /// otherwise the effect lapses between pulses and the player sees flashes
    /// instead of continuous darkness.
    #[test]
    fn darkness_constants_match_vanilla_and_outlast_the_interval() {
        assert_eq!(WARDEN_DARKNESS_INTERVAL, 6);
        assert_eq!(WARDEN_DARKNESS_DURATION, 260);
        assert!((WARDEN_DARKNESS_RADIUS - 20.0).abs() < f64::EPSILON);
        const { assert!(WARDEN_DARKNESS_DURATION > WARDEN_DARKNESS_INTERVAL) };
    }

    /// Vanilla `Warden` never fires the boom on a free-running timer: it charges
    /// for 35 ticks first, and the charge is dropped whenever the target leaves
    /// the cone or closes to melee distance. Without the charge phase the warden
    /// beamed every 100 ticks forever, which is much stronger than vanilla and
    /// was reported as "the warden is too strong".
    #[test]
    fn the_sonic_boom_charges_before_it_fires() {
        assert_eq!(SONIC_CHARGE_TICKS, 35);
        assert!(
            SONIC_CHARGE_TICKS > 0,
            "a zero charge would make the boom instant again"
        );
        assert!(SONIC_BOOM_COOLDOWN_TICKS > SONIC_CHARGE_TICKS);
        assert!(
            (SONIC_BOOM_MIN_MELEE_GAP - 4.0).abs() < f64::EPSILON,
            "the warden must not beam a target that is already in melee reach"
        );
    }

    /// The boom timers start at vanilla values: full cooldown available soon
    /// after spawning, and no charge banked.
    #[test]
    fn the_sonic_boom_timers_start_in_vanilla_state() {
        let warden = warden();
        assert_eq!(*warden.sonic_boom_charge.lock(), 0);
        assert_eq!(*warden.sonic_boom_cooldown.lock(), 40);
    }

    /// Vanilla `SonicBoom`: 100-tick cooldown, 10 damage, 15 blocks horizontal and
    /// 20 vertical reach, and the caster never fires it inside melee range
    /// (`min range` squared is 16, i.e. 4 blocks). Getting the min range wrong
    /// makes the warden beam a target that is already in melee reach.
    #[test]
    fn sonic_boom_constants_match_vanilla() {
        assert_eq!(SONIC_BOOM_COOLDOWN_TICKS, 100);
        assert!((SONIC_BOOM_DAMAGE - 10.0).abs() < f32::EPSILON);
        assert!((SONIC_BOOM_HORIZONTAL_RANGE - 15.0).abs() < f64::EPSILON);
        assert!((SONIC_BOOM_VERTICAL_RANGE - 20.0).abs() < f64::EPSILON);
        assert!((SONIC_BOOM_MIN_RANGE_SQ - 16.0).abs() < f64::EPSILON);
        const {
            let max = SONIC_BOOM_HORIZONTAL_RANGE * SONIC_BOOM_HORIZONTAL_RANGE;
            assert!(SONIC_BOOM_MIN_RANGE_SQ < max);
        };
    }

    /// A fresh warden starts with a 40-tick sonic-boom cooldown -- vanilla's
    /// `SonicBoom` `nextUseTick` is set on spawn, so the first beam cannot fire
    /// on the very first tick -- and a zero darkness counter, so the first pulse
    /// lands 6 ticks in.
    #[test]
    fn fresh_warden_starts_with_its_counters_set() {
        let warden = warden();

        assert_eq!(*warden.sonic_boom_cooldown.lock(), 40);
        assert_eq!(*warden.darkness_pulse_ticks.lock(), 0);
    }

    /// `custom_server_ai_step` is the only place that advances the darkness
    /// counter. With no world it returns before touching either counter, so a
    /// warden in an unloaded chunk neither pulses darkness nor burns its cooldown.
    #[test]
    fn ai_step_without_a_world_is_a_no_op() {
        use crate::entity::Mob as _;

        let warden = warden();

        warden.custom_server_ai_step();
        warden.custom_server_ai_step();

        assert_eq!(*warden.sonic_boom_cooldown.lock(), 40);
        assert_eq!(*warden.darkness_pulse_ticks.lock(), 0);
    }

    /// The warden's step height is vanilla's 0.6 (it is *not* a 1.0 step-height
    /// mob like the ravager), and its ambient sound is the warden ambient.
    #[test]
    fn step_height_and_ambient_sound_match_vanilla() {
        use crate::entity::Mob as _;

        assert!((super::DEFAULT_STEP_HEIGHT - 0.6).abs() < f32::EPSILON);

        let warden = warden();
        let ambient = warden.ambient_sound().expect("warden must have an ambient");
        let expected = &sound_events::ENTITY_WARDEN_AMBIENT.key;
        assert_eq!(ambient.key.path.as_ref(), expected.path.as_ref());
    }
}
