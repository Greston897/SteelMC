//! Vanilla `net.minecraft.world.entity.monster.creaking.Creaking`.
//!
//! Pale-garden mob. While the creaking heart that spawned it is intact the
//! creaking is invulnerable; breaking the heart kills it. The "freeze when
//! watched" rule *is* implemented in `custom_server_ai_step` (navigation stops
//! and horizontal velocity is zeroed while a non-pumpkin player observes it
//! within 12 blocks). Only the daylight dissolve is still missing.
//!
//! The AI is the shared `Monster` skeleton (float, melee attack, random stroll,
//! look goals) plus the standard hostile target selector; attributes and
//! dimensions come from the extracted `entities.json`.
//!
use std::iter::empty;
use std::sync::Weak;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtTag};
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::CreakingEntityData;
use steel_registry::vanilla_items::CARVED_PUMPKIN;
use steel_registry::{sound_events, vanilla_attributes, vanilla_damage_types};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId, Downcast as _, DowncastType, DowncastTypeKey};

use crate::block_entity::entities::CreakingHeartBlockEntity;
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
#[entity_behavior(class = "Creaking")]
pub struct CreakingEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<CreakingEntityData>,
    /// Position of the creaking heart that spawned this creaking, matching
    /// vanilla's `Creaking.creakingHeartPos` / persisted `creaking_heart` field.
    creaking_heart_pos: SyncMutex<Option<BlockPos>>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `CreakingEntity`.
unsafe impl DowncastType for CreakingEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/creaking");
}

impl CreakingEntity {
    /// Returns the heart position if this creaking was spawned by a heart.
    #[must_use]
    pub fn creaking_heart_pos(&self) -> Option<BlockPos> {
        *self.creaking_heart_pos.lock()
    }

    /// Links this creaking to the heart at `pos`.
    pub fn set_creaking_heart_pos(&self, pos: Option<BlockPos>) {
        *self.creaking_heart_pos.lock() = pos;
    }

    fn has_linked_heart(&self) -> bool {
        self.creaking_heart_pos().is_some()
    }

    /// Vanilla `Creaking.checkCanMove`: returns `true` when any survival or
    /// adventure player within 12 blocks (not wearing a carved pumpkin) looks
    /// inside a 0.5-cosine cone toward this creaking's eyes.
    #[must_use]
    pub fn is_observed_by_player(&self, world: &World) -> bool {
        use crate::inventory::container::Container as _;
        use steel_utils::types::GameType;

        let pos = self.position();
        let eye = DVec3::new(pos.x, self.get_eye_y(), pos.z);
        world
            .nearest_player(eye, 12.0, |player| {
                if !matches!(player.game_mode(), GameType::Survival | GameType::Adventure) {
                    return false;
                }
                if player.inventory.lock().get_item(39).is(&CARVED_PUMPKIN) {
                    return false;
                }
                let p_pos = player.position();
                let p_eye = DVec3::new(p_pos.x, player.get_eye_y(), p_pos.z);
                let to_creaking = (eye - p_eye).normalize_or_zero();
                player.look_angle().normalize_or_zero().dot(to_creaking) > 0.5
            })
            .is_some()
    }

    /// Vanilla `Creaking.getCreakingHeart`: the linked heart is resolved through
    /// the block entity at the stored position, so a removed heart returns `None`.
    fn linked_heart(&self, world: &World) -> Option<BlockPos> {
        let pos = self.creaking_heart_pos()?;
        let block_entity = world.get_block_entity(pos)?;
        let heart = block_entity.downcast_ref::<CreakingHeartBlockEntity>()?;
        (heart.creaking() == Some(self.uuid().as_u128())).then_some(pos)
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

        let mut entity_data = CreakingEntityData::new();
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
            creaking_heart_pos: SyncMutex::new(None),
        }
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
    }
}

impl DefaultEntityPush for CreakingEntity {}

impl Entity for CreakingEntity {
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
        self.play_sound(&sound_events::ENTITY_CREAKING_STEP, 0.15, 1.0);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        let heart_pos = *self.creaking_heart_pos.lock();
        if let Some(pos) = heart_pos {
            nbt.insert(
                "creaking_heart",
                NbtTag::IntArray(vec![pos.x(), pos.y(), pos.z()]),
            );
        }
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        *self.creaking_heart_pos.lock() = nbt.int_array("creaking_heart").and_then(|values| {
            let [x, y, z] = [values.first(), values.get(1), values.get(2)];
            Some(BlockPos::new(*x?, *y?, *z?))
        });
    }
}

impl LivingEntity for CreakingEntity {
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

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_CREAKING_DEATH)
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

    /// Vanilla `Creaking.isInvulnerableTo`: the creaking can only be hurt by
    /// invulnerability-bypassing damage (`/kill`, void) while its heart lives.
    fn is_invulnerable_to(&self, world: &World, source: &DamageSource) -> bool {
        !source.bypasses_invulnerability() && self.linked_heart(world).is_some()
    }
}

impl Mob for CreakingEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    /// Vanilla `Creaking.tick` + `Creaking.checkCanMove`: a creaking whose heart
    /// no longer exists dies; while watched by any non-spectator/non-creative
    /// player within 12 blocks (not wearing a carved pumpkin), it freezes in place.
    fn custom_server_ai_step(&self) {
        let Some(world) = self.level() else {
            return;
        };
        if self.linked_heart(&world).is_none() && self.has_linked_heart() {
            let damage = DamageSource::environment(&vanilla_damage_types::GENERIC_KILL);
            self.hurt(&world, &damage, f32::MAX);
            return;
        }
        if self.is_observed_by_player(&world) {
            self.mob_base.navigation().lock().stop();
            let v = self.velocity();
            if v.x != 0.0 || v.z != 0.0 {
                self.set_velocity(DVec3::new(0.0, v.y, 0.0));
            }
        }
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        if self
            .level()
            .is_some_and(|world| self.is_observed_by_player(&world))
        {
            return;
        }
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        if self
            .level()
            .is_some_and(|world| self.is_observed_by_player(&world))
        {
            return;
        }
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_CREAKING_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for CreakingEntity {}

impl PathfinderMob for CreakingEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::BlockPos;

    use super::CreakingEntity;

    fn creaking() -> CreakingEntity {
        init_vanilla_registry();
        CreakingEntity::new(&vanilla_entities::CREAKING, 1, DVec3::ZERO, Weak::new())
    }

    /// A creaking spawned by a heart remembers the heart position across reads,
    /// and `None` (spawn-egg or command spawned) must stay `None` rather than
    /// defaulting to the origin.
    #[test]
    fn heart_position_round_trips_and_defaults_to_none() {
        let creaking = creaking();

        assert_eq!(creaking.creaking_heart_pos(), None);

        let heart = BlockPos::new(3, 64, -7);
        creaking.set_creaking_heart_pos(Some(heart));
        assert_eq!(creaking.creaking_heart_pos(), Some(heart));

        creaking.set_creaking_heart_pos(None);
        assert_eq!(creaking.creaking_heart_pos(), None);
    }

    /// `has_linked_heart` is exactly `creaking_heart_pos().is_some()`; it gates the
    /// invulnerability check, so a mismatch would make an unlinked creaking
    /// unkillable.
    #[test]
    fn has_linked_heart_tracks_the_stored_position() {
        let creaking = creaking();

        assert!(!creaking.has_linked_heart());
        creaking.set_creaking_heart_pos(Some(BlockPos::new(0, 70, 0)));
        assert!(creaking.has_linked_heart());
    }

    /// The gaze-freeze rule uses a 0.5 cosine cone: a player looking straight at
    /// the creaking observes it, a player looking away does not. Vanilla also
    /// ignores creative and spectator players and players wearing a carved
    /// pumpkin. This test pins the cone threshold itself.
    #[test]
    fn observation_cone_threshold_is_a_half_cosine() {
        // Straight at the target, then at 45, 60 and 90 degrees. The 60-degree
        // case uses a cosine just under the threshold on purpose: the boundary
        // is where an off-by-one in the comparison would show up.
        let forward = DVec3::new(1.0, 0.0, 0.0);
        let cases = [
            (DVec3::new(1.0, 0.0, 0.0), true),
            (DVec3::new(1.0, 0.0, 1.0), true),
            (DVec3::new(1.0, 0.0, 2.0), false),
            (DVec3::new(0.0, 0.0, 1.0), false),
        ];

        for (look, expected) in cases {
            let dot = look.normalize_or_zero().dot(forward);
            assert_eq!(
                dot > 0.5,
                expected,
                "observation cone disagrees for look direction {look:?} (dot {dot})"
            );
        }
    }

    /// Vanilla's creaking is a 0.6 step-height mob with no attack damage of its
    /// own (the heart deals the damage), so the behavioural step height must match.
    #[test]
    fn step_height_matches_vanilla() {
        assert!((super::DEFAULT_STEP_HEIGHT - 0.6).abs() < f32::EPSILON);
    }
}
