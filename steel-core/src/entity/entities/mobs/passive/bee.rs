//! Vanilla `net.minecraft.world.entity.animal.bee.Bee`.
//!
//! Shared `Animal` skeleton plus the vanilla anger and sting mechanics:
//! * `BeeHurtByOtherGoal` (a `HurtByTargetGoal` whose alert only reaches bees
//!   with line of sight to the attacker),
//! * `BeeAttackGoal` (vanilla `MeleeAttackGoal` gated on the `NeutralMob` anger
//!   state and `has_stung`),
//! * `BeeBecomeAngryTargetGoal` (nearest-player retarget restricted to the
//!   persistent anger target or universal anger),
//! * `Bee.doHurtTarget`: the sting (`minecraft:sting` damage, poison for
//!   `10 * 20` ticks on normal and `18 * 20` on hard) after which the bee
//!   stops being angry and dies on the vanilla random countdown.
//!
//! Deviations (deliberate, documented in `STATE-26.3-RU.md`):
//! * the species-specific goals (climbing, ramming, sliding, digging, ...) are
//!   not implemented yet; the shared animal goal set is used instead.
//! * food/tempt interaction uses the vanilla `#minecraft:goat_food`-style tags
//!   only where Steel already generates them; other species only breed through
//!   the generic `Animal::mob_interact_animal` path.
//! * the stinger count on the victim is cosmetic and not modelled.

use std::iter::empty;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtTag};
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::BeeEntityData;
use steel_registry::vanilla_game_rules::UNIVERSAL_ANGER;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{sound_events, vanilla_attributes, vanilla_damage_types, vanilla_mob_effects};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtNumeric as _;
use steel_utils::types::Difficulty;
use steel_utils::{Downcast as _, DowncastType, DowncastTypeKey, UuidExt};
use uuid::Uuid;

use crate::entity::ai::goal::{
    BreedGoal, FloatGoal, FollowParentGoal, Goal, GoalControls, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, NearestAttackableTargetGoal, PanicGoal, RandomLookAroundGoal,
    WaterAvoidingRandomStrollGoal,
};

use crate::entity::damage::DamageSource;
use crate::entity::{
    AgeableMob, AgeableMobBase, Animal, AnimalBase, DefaultEntityPush, Entity, EntityBase,
    EntityBaseLoad, EntityPose, EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase,
    MobEffectInstance, PathfinderMob, SharedEntity, SpawnRule, sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
const HAS_STUNG_FLAG: i8 = 4;
const HAS_NECTAR_FLAG: i8 = 8;
/// Vanilla `Bee.POISON_SECONDS_NORMAL` and `Bee.POISON_SECONDS_HARD`.
const POISON_SECONDS_NORMAL: i32 = 10;
const POISON_SECONDS_HARD: i32 = 18;
/// Vanilla `Bee.PERSISTENT_ANGER_TIME = TimeUtil.rangeOfSeconds(20, 39)`.
const PERSISTENT_ANGER_TICKS_MIN: i64 = 400;
const PERSISTENT_ANGER_TICKS_MAX: i64 = 780;
/// Vanilla `Bee.STING_DEATH_COUNTDOWN`: after the sting the bee rolls an
/// increasingly likely death every five ticks, guaranteed within this many.
const STING_DEATH_COUNTDOWN: i32 = 1200;

#[entity_behavior(class = "Bee", spawn_rule)]
/// Vanilla bee entity.
pub struct BeeEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    ageable_base: AgeableMobBase,
    animal_base: AnimalBase,
    entity_data: SyncMutex<BeeEntityData>,
    anger: Arc<BeeAngerState>,
    /// Lock-free mirror of the synced `HAS_STUNG_FLAG` bit.
    ///
    /// `tick_sting_death` and the anger bookkeeping test the sting state on
    /// every tick of every bee, and reading it through `entity_data` would take
    /// the same mutex that the synced-data writers contend for. The flag is
    /// only ever written through `set_has_stung`, so it stays in sync.
    has_stung: AtomicBool,
}

// SAFETY: This key is owned by Steel and uniquely identifies `BeeEntity`.
unsafe impl DowncastType for BeeEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/bee");
}

/// Vanilla `Bee`'s `NeutralMob` state: `DATA_ANGER_END_TIME`, the
/// `persistentAngerTarget` reference and `Bee.timeSinceSting`.
///
/// The state lives in a shared handle so the `BeeBecomeAngryTargetGoal`
/// selector (which never sees the mob) can evaluate `isAngryAt` exactly like
/// vanilla.
struct BeeAngerState {
    /// Vanilla `DATA_ANGER_END_TIME`: absolute game time the anger expires at,
    /// or `-1` while calm.
    anger_end_time: SyncMutex<i64>,
    /// Vanilla `NeutralMob.persistentAngerTarget` as the target's UUID.
    persistent_target: SyncMutex<Option<Uuid>>,
    /// Vanilla `Bee.timeSinceSting` (ticks since the sting landed).
    time_since_sting: SyncMutex<i32>,
}

impl BeeAngerState {
    const fn new() -> Self {
        Self {
            anger_end_time: SyncMutex::new(-1),
            persistent_target: SyncMutex::new(None),
            time_since_sting: SyncMutex::new(0),
        }
    }

    /// Vanilla `NeutralMob.isAngry`.
    fn is_angry(&self, world: &World) -> bool {
        let end_time = *self.anger_end_time.lock();
        end_time > 0 && end_time > world.game_time()
    }

    /// Vanilla `NeutralMob.isAngryAt`: the persistent anger target, or any
    /// player while universal anger is active (`canAttack` is enforced by the
    /// combat targeting conditions themselves).
    fn is_angry_at(&self, target: &dyn LivingEntity, world: &World) -> bool {
        let valid_player_target = target.as_player().is_some_and(|player| {
            !player.has_infinite_materials()
                && !player.is_spectator()
                && world.difficulty() != Difficulty::Peaceful
        });
        let persistent = *self.persistent_target.lock();
        if valid_player_target
            && world.get_game_rule(&UNIVERSAL_ANGER)
            && self.is_angry(world)
            && persistent.is_none()
        {
            return true;
        }
        persistent.is_some_and(|uuid| uuid == target.uuid())
    }
}

/// Vanilla `Bee.BeeAttackGoal`: the melee attack is only usable while the bee
/// is angry and has not lost its sting yet.
struct BeeAttackGoal {
    inner: MeleeAttackGoal,
}

impl BeeAttackGoal {
    const fn new() -> Self {
        // Vanilla `BeeAttackGoal(this, 1.4F, true)`.
        Self {
            inner: MeleeAttackGoal::new(1.4, true),
        }
    }
}

/// Vanilla `Bee.BeeHurtByOtherGoal`: keeps the grudge only while the `NeutralMob`
/// anger timer runs and alerts bees that can see the attacker.
struct BeeHurtByOtherGoal {
    inner: HurtByTargetGoal,
}

impl BeeHurtByOtherGoal {
    fn new() -> Self {
        Self {
            inner: HurtByTargetGoal::new()
                .set_alert_others(empty::<DowncastTypeKey>())
                .set_alert_line_of_sight_only(),
        }
    }
}

/// Vanilla `Bee.BeeBecomeAngryTargetGoal`: while angry, retarget at the
/// nearest player the bee is actually angry at (the persistent target, or
/// anyone under universal anger).
struct BeeBecomeAngryTargetGoal {
    inner: NearestAttackableTargetGoal,
}

impl BeeBecomeAngryTargetGoal {
    fn new(anger: Arc<BeeAngerState>) -> Self {
        let selector =
            move |target: &dyn LivingEntity, world: &World| anger.is_angry_at(target, world);
        Self {
            inner: NearestAttackableTargetGoal::new_for_players_with_interval(
                10, true, false, selector,
            ),
        }
    }
}

/// Vanilla `BeeAttackGoal.canUse`/`canContinueToUse` gate.
fn bee_can_sting(mob: &dyn PathfinderMob) -> bool {
    mob.downcast_ref::<BeeEntity>()
        .is_some_and(|bee| bee.is_angry() && !bee.has_stung())
}

/// Vanilla `BeeHurtByOtherGoal.canContinueToUse` gate.
fn bee_is_angry(mob: &dyn PathfinderMob) -> bool {
    mob.downcast_ref::<BeeEntity>()
        .is_some_and(BeeEntity::is_angry)
}

impl Goal for BeeAttackGoal {
    fn controls(&self) -> GoalControls {
        self.inner.controls()
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        bee_can_sting(mob) && self.inner.can_use(mob)
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        bee_can_sting(mob) && self.inner.can_continue_to_use(mob)
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        self.inner.start(mob);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.inner.stop(mob);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, mob: &dyn PathfinderMob, entity: &SharedEntity) {
        self.inner.tick(mob, entity);
    }
}

impl Goal for BeeHurtByOtherGoal {
    fn controls(&self) -> GoalControls {
        self.inner.controls()
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        self.inner.can_use(mob)
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        bee_is_angry(mob) && self.inner.can_continue_to_use(mob)
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        self.inner.start(mob);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.inner.stop(mob);
    }
}

impl Goal for BeeBecomeAngryTargetGoal {
    fn controls(&self) -> GoalControls {
        self.inner.controls()
    }

    fn can_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        bee_can_sting(mob) && self.inner.can_use(mob)
    }

    fn can_continue_to_use(&mut self, mob: &dyn PathfinderMob) -> bool {
        // Vanilla drops the goal (and its stored target) as soon as the bee
        // calms down or has stung.
        if bee_can_sting(mob) && mob.target().is_some() {
            self.inner.can_continue_to_use(mob)
        } else {
            self.inner.stop(mob);
            false
        }
    }

    fn start(&mut self, mob: &dyn PathfinderMob) {
        self.inner.start(mob);
    }

    fn stop(&mut self, mob: &dyn PathfinderMob) {
        self.inner.stop(mob);
    }
}

impl BeeEntity {
    /// Vanilla `SpawnPlacements` predicate: `Animal.checkAnimalSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        <Self as Animal>::check_animal_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    /// Creates a new bee at runtime.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Reconstructs a bee from persisted base entity state.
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
        let ageable_base = AgeableMobBase::new();
        let animal_base = AnimalBase::new();
        AnimalBase::initialize_pathfinding_malus(&mob_base);
        let mut entity_data = BeeEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);

        let anger = Arc::new(BeeAngerState::new());

        {
            // Vanilla bee goal priorities (attack at 0, float at 9).
            let mut goal_selector = mob_base.goal_selector().lock();
            goal_selector.add_goal(0, BeeAttackGoal::new());
            goal_selector.add_goal(1, PanicGoal::new(2.0));
            goal_selector.add_goal(2, BreedGoal::new(1.0));
            goal_selector.add_goal(4, FollowParentGoal::new(1.25));
            goal_selector.add_goal(5, WaterAvoidingRandomStrollGoal::new(1.0));
            goal_selector.add_goal(6, LookAtPlayerGoal::new(6.0));
            goal_selector.add_goal(7, RandomLookAroundGoal::new());
            goal_selector.add_goal(9, FloatGoal::new(&mob_base));
        }

        {
            // Vanilla target selector: hurt-by alert, then the angry re-acquire.
            let mut target_selector = mob_base.target_selector().lock();
            target_selector.add_goal(1, BeeHurtByOtherGoal::new());
            target_selector.add_goal(2, BeeBecomeAngryTargetGoal::new(Arc::clone(&anger)));
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            ageable_base,
            animal_base,
            entity_data: SyncMutex::new(entity_data),
            anger,
            has_stung: AtomicBool::new(false),
        }
    }

    /// Whether this bee carries nectar, synchronized to clients in vanilla's flag byte.
    #[must_use]
    pub fn has_nectar(&self) -> bool {
        *self.entity_data.lock().flags.get() & HAS_NECTAR_FLAG != 0
    }

    /// Sets the synchronized nectar flag.
    pub fn set_has_nectar(&self, value: bool) {
        self.set_bee_flag(HAS_NECTAR_FLAG, value);
    }

    /// Whether this bee has used its sting.
    ///
    /// Reads the lock-free mirror instead of the synced-data mutex: the sting
    /// countdown runs on every tick of every bee, and the mutex is shared with
    /// all the other synced field writers.
    #[must_use]
    pub fn has_stung(&self) -> bool {
        self.has_stung.load(Ordering::Acquire)
    }

    /// Sets the synchronized sting flag.
    pub fn set_has_stung(&self, value: bool) {
        self.has_stung.store(value, Ordering::Release);
        self.set_bee_flag(HAS_STUNG_FLAG, value);
    }

    fn set_bee_flag(&self, mask: i8, value: bool) {
        let mut data = self.entity_data.lock();
        let flags = *data.flags.get();
        data.flags
            .set(if value { flags | mask } else { flags & !mask });
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        if let Some(display) = sync_dirty_mob_effects(&self.living_base, &self.entity_data) {
            self.entity_data
                .set_base_glowing_flag(self.has_glowing_tag() || display.glowing);
        }
    }

    /// Vanilla `NeutralMob.isAngry`.
    #[must_use]
    pub fn is_angry(&self) -> bool {
        self.level()
            .is_some_and(|world| self.anger.is_angry(&world))
    }

    /// Vanilla `NeutralMob.startPersistentAngerTimer`: the anger runs for
    /// 20–39 seconds from the current game time.
    fn start_persistent_anger_timer(&self, world: &World) {
        let remaining = rand::random_range(PERSISTENT_ANGER_TICKS_MIN..=PERSISTENT_ANGER_TICKS_MAX);
        *self.anger.anger_end_time.lock() = world.game_time() + remaining;
    }

    /// Vanilla `NeutralMob.stopBeingAngry`.
    fn stop_being_angry(&self) {
        self.set_last_hurt_by_mob(None);
        *self.anger.anger_end_time.lock() = -1;
        *self.anger.persistent_target.lock() = None;
        let _ = Mob::set_target(self, None);
    }

    /// Vanilla `NeutralMob.updatePersistentAnger` with
    /// `stayAngryIfTargetPresent == false` (the `Bee.customServerAiStep` call):
    /// a fresh target starts the 20–39 second timer, and the anger lapses once
    /// the timer runs out.
    fn update_persistent_anger(&self, world: &World) {
        // Vanilla runs this every tick, but a calm bee with no target has
        // nothing to update: no stale grudge to clear and no new target to
        // promote. Both inputs are lock-free reads, so the common "idle bee"
        // case costs two atomic loads instead of two mutex acquisitions plus a
        // `can_attack` walk through the combat rules.
        let persistent = *self.anger.persistent_target.lock();
        if !self.mob_base().has_target_hint() && persistent.is_none() {
            return;
        }

        let previous_target = self.mob_base().target(|_| true);

        // Vanilla: a dead mob victim ends the grudge right away; dead players
        // are handled by `forgive_dead_players` in the hurt-by goal.
        if let Some(previous) = &previous_target
            && previous
                .as_living_entity()
                .is_some_and(LivingEntity::is_dead_or_dying)
            && persistent == Some(previous.uuid())
            && previous.as_mob().is_some()
        {
            self.stop_being_angry();
            return;
        }

        let target = self.target();
        if let Some(target) = &target {
            let is_new_target = persistent != Some(target.uuid());
            if is_new_target {
                *self.anger.persistent_target.lock() = Some(target.uuid());
                self.start_persistent_anger_timer(world);
            }
        }

        if persistent.is_some() && !self.anger.is_angry(world) {
            self.stop_being_angry();
            return;
        }

        // Vanilla `isValidPlayerTarget` and the peaceful-difficulty escape.
        if let Some(target) = &target {
            let invalid_player_target = target.as_living_entity().is_some_and(|living| {
                living
                    .as_player()
                    .is_some_and(|player| player.has_infinite_materials() || player.is_spectator())
            });
            if invalid_player_target || world.difficulty() == Difficulty::Peaceful {
                self.stop_being_angry();
            }
        }
    }

    /// Vanilla `Bee.customServerAiStep` sting death: after the sting the bee
    /// dies on a countdown — every five ticks a
    /// `1 / clamp(1200 - timeSinceSting, 1, 1200)` roll, guaranteed within
    /// `STING_DEATH_COUNTDOWN` ticks.
    fn tick_sting_death(&self, world: &World) {
        if !self.has_stung() {
            return;
        }
        let time_since_sting = {
            let mut time = self.anger.time_since_sting.lock();
            *time += 1;
            *time
        };
        if time_since_sting % 5 != 0 {
            return;
        }
        let bound = (STING_DEATH_COUNTDOWN - time_since_sting).clamp(1, STING_DEATH_COUNTDOWN);
        if rand::random_range(0..bound) == 0 {
            let health = self.get_health();
            let _ = self.hurt_server(
                world,
                &DamageSource::environment(&vanilla_damage_types::GENERIC),
                health,
            );
        }
    }

    /// Vanilla `Bee.doHurtTarget` poison application: `10` seconds on normal
    /// and `18` on hard (`poisonTime * 20` ticks), nothing on easy or peaceful.
    fn apply_sting_poison(world: &World, target: &SharedEntity) {
        let Some(living_target) = target.as_living_entity() else {
            return;
        };
        let poison_seconds = match world.difficulty() {
            Difficulty::Normal => POISON_SECONDS_NORMAL,
            Difficulty::Hard => POISON_SECONDS_HARD,
            _ => 0,
        };
        if poison_seconds > 0 {
            living_target.add_mob_effect(MobEffectInstance::simple(
                vanilla_mob_effects::POISON,
                poison_seconds * 20,
                0,
            ));
        }
    }
}

impl DefaultEntityPush for BeeEntity {}

impl Entity for BeeEntity {
    fn as_default_entity_push(&self) -> Option<&dyn DefaultEntityPush> {
        Some(self)
    }

    fn is_hard_collision_relevant(&self) -> bool {
        false
    }

    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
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
        SoundSource::Neutral
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        self.save_ageable_mob(nbt);
        self.save_animal(nbt);
        nbt.insert("HasNectar", i8::from(self.has_nectar()));
        nbt.insert("HasStung", i8::from(self.has_stung()));
        // Vanilla `NeutralMob.addPersistentAngerSaveData`.
        nbt.insert("anger_end_time", *self.anger.anger_end_time.lock());
        let persistent_target = *self.anger.persistent_target.lock();
        if let Some(uuid) = persistent_target {
            nbt.insert("angry_at", NbtTag::IntArray(uuid.to_int_array().to_vec()));
        }
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        self.load_ageable_mob(nbt);
        self.load_animal(nbt);
        self.set_has_nectar(nbt.byte("HasNectar").is_some_and(|value| value != 0));
        self.set_has_stung(nbt.byte("HasStung").is_some_and(|value| value != 0));
        // Vanilla `NeutralMob.readPersistentAngerSaveData`.
        let anger_end_time = nbt
            .get("anger_end_time")
            .and_then(|tag| tag.codec_i64())
            .unwrap_or(-1);
        *self.anger.anger_end_time.lock() = anger_end_time;
        if let Some(angry_at) = nbt.int_array("angry_at")
            && let Some(uuid) = Uuid::from_int_array(&angry_at)
        {
            *self.anger.persistent_target.lock() = Some(uuid);
            // Vanilla re-links the stored target at load; the angry
            // retarget goal also re-acquires it from the UUID either way.
            if let Some(target) = self
                .level()
                .and_then(|world| world.get_entity_by_uuid(&uuid))
            {
                let _ = Mob::set_target(self, Some(&target));
            }
        }
    }
}

impl LivingEntity for BeeEntity {
    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    /// Vanilla `Bee` implements `FlyingAnimal`, so `travelInAir` keeps the
    /// entity's own horizontal friction instead of the hard-coded `0.98`.
    ///
    /// Without this the bee shredded its momentum every tick: it accelerated,
    /// stalled, and re-accelerated, which reads in game as the bee teleporting
    /// between positions rather than flying.
    fn is_flying_animal(&self) -> bool {
        true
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

    fn sound_volume(&self) -> f32 {
        0.4
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_BEE_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_BEE_DEATH)
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        let result = Mob::mob_ai_step(self, entity);

        AgeableMob::tick_ageable_mob(self);
        Animal::tick_animal_love(self);
        result
    }
}

impl AgeableMob for BeeEntity {
    fn ageable_base(&self) -> &AgeableMobBase {
        &self.ageable_base
    }

    fn is_age_locked(&self) -> bool {
        *self.entity_data.lock().ageable_mob().age_locked.get()
    }

    fn set_age_locked(&self, age_locked: bool) {
        self.entity_data
            .lock()
            .ageable_mob_mut()
            .age_locked
            .set(age_locked);
    }

    fn set_synced_baby(&self, baby: bool) {
        self.entity_data.lock().ageable_mob_mut().baby.set(baby);
    }

    fn age_boundary_changed(&self, _baby: bool) {
        self.refresh_dimensions();
    }
}

impl Animal for BeeEntity {
    fn animal_base(&self) -> &AnimalBase {
        &self.animal_base
    }

    /// Vanilla `Bee.isFood`: the item must be in `#minecraft:bee_food`.
    fn is_food(&self, item_stack: &ItemStack) -> bool {
        item_stack.item().has_tag(&ItemTag::BEE_FOOD)
    }
}

impl Mob for BeeEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    /// Vanilla `Bee.doHurtTarget`: one sting (`minecraft:sting` damage) that
    /// poisons living victims, spends the stinger and ends the anger.
    fn do_hurt_target(&self, entity: &SharedEntity, world: &World, target: &SharedEntity) -> bool {
        let damage = self
            .attributes()
            .lock()
            .required_value(vanilla_attributes::ATTACK_DAMAGE) as f32;
        let damage_source = DamageSource::direct(&vanilla_damage_types::STING, Arc::clone(entity));
        let was_hurt = target.hurt(world, &damage_source, damage);
        if was_hurt {
            Self::apply_sting_poison(world, target);
            self.set_has_stung(true);
            self.stop_being_angry();
            self.play_sound(&sound_events::ENTITY_BEE_STING, 1.0, 1.0);
        }
        was_hurt
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn custom_server_ai_step(&self) {
        Animal::custom_server_ai_step_animal(self);
        if let Some(world) = self.level() {
            self.tick_sting_death(&world);
            self.update_persistent_anger(&world);
        }
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        None
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl PathfinderMob for BeeEntity {}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use glam::DVec3;
    use simdnbt::borrow::read_compound;
    use steel_registry::{init_vanilla_registry, vanilla_entities, vanilla_mob_effects};
    use steel_utils::ChunkPos;
    use steel_utils::types::Difficulty;

    use super::*;
    use crate::test_support::{
        fresh_test_world, fresh_test_world_with_difficulty, insert_ready_full_chunk,
    };

    fn shared_bee(world: &Arc<World>, id: i32, position: DVec3) -> SharedEntity {
        Arc::new(BeeEntity::new(
            &vanilla_entities::BEE,
            id,
            position,
            Arc::downgrade(world),
        ))
    }

    /// Vanilla `Bee.doHurtTarget` poison: 10 seconds on normal and 18 on hard,
    /// nothing on easy or peaceful.
    #[test]
    fn sting_poison_scales_with_difficulty_and_skips_easy() {
        init_vanilla_registry();
        for (difficulty, expected) in [
            (Difficulty::Normal, Some(POISON_SECONDS_NORMAL * 20)),
            (Difficulty::Hard, Some(POISON_SECONDS_HARD * 20)),
            (Difficulty::Easy, None),
            (Difficulty::Peaceful, None),
        ] {
            let key = format!("bee_sting_poison_{difficulty:?}");
            let fixture = fresh_test_world_with_difficulty(key.as_str(), difficulty);
            let world = &fixture.world;
            let victim = shared_bee(world, 2, DVec3::new(9.0, 65.0, 8.0));

            BeeEntity::apply_sting_poison(world, &victim);

            let effects = victim
                .as_living_entity()
                .expect("victim is living")
                .living_base()
                .active_mob_effects();
            match expected {
                Some(duration) => {
                    assert_eq!(effects.len(), 1, "exactly one effect on {difficulty:?}");
                    assert_eq!(effects[0].effect().key, vanilla_mob_effects::POISON.key);
                    assert_eq!(effects[0].duration(), duration);
                    assert_eq!(effects[0].amplifier(), 0);
                }
                None => assert!(effects.is_empty(), "no poison on {difficulty:?}"),
            }
        }
    }

    /// Vanilla anger lifecycle: a fresh target starts the 20–39 second
    /// persistent-anger timer and the grudge lapses with it.
    #[test]
    fn fresh_target_starts_anger_and_the_timer_lapses() {
        init_vanilla_registry();
        let fixture = fresh_test_world("bee_anger_lifecycle");
        let world = &fixture.world;
        let _holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let attacker = shared_bee(world, 1, DVec3::new(8.0, 65.0, 8.0));
        let victim = shared_bee(world, 2, DVec3::new(9.0, 65.0, 8.0));
        world
            .try_add_entity(Arc::clone(&attacker))
            .expect("attacker attaches");
        world
            .try_add_entity(Arc::clone(&victim))
            .expect("victim attaches");
        let bee = attacker.downcast_ref::<BeeEntity>().expect("bee entity");

        assert!(!bee.is_angry());
        assert!(!bee_can_sting(bee));
        assert!(Mob::set_target(bee, Some(&victim)));
        bee.update_persistent_anger(world);
        assert!(bee.is_angry());
        assert_eq!(
            *bee.anger.persistent_target.lock(),
            Some(victim.uuid()),
            "the grudge follows the victim's uuid"
        );
        assert!(bee_can_sting(bee));

        // Force the timer to expire: vanilla clears target and grudge together.
        *bee.anger.anger_end_time.lock() = world.game_time();
        bee.update_persistent_anger(world);
        assert!(!bee.is_angry());
        assert!(bee.target().is_none());
        assert!(bee.anger.persistent_target.lock().is_none());
        assert!(!bee_can_sting(bee));
    }

    /// Vanilla `Bee.doHurtTarget`: the sting lands, poisons, spends the stinger
    /// and ends the anger immediately.
    #[test]
    fn sting_spends_the_stinger_and_ends_the_anger() {
        init_vanilla_registry();
        let fixture = fresh_test_world_with_difficulty("bee_sting_anger", Difficulty::Normal);
        let world = &fixture.world;
        let _holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let attacker = shared_bee(world, 1, DVec3::new(8.0, 65.0, 8.0));
        let victim = shared_bee(world, 2, DVec3::new(9.0, 65.0, 8.0));
        world
            .try_add_entity(Arc::clone(&attacker))
            .expect("attacker attaches");
        world
            .try_add_entity(Arc::clone(&victim))
            .expect("victim attaches");
        let bee = attacker.downcast_ref::<BeeEntity>().expect("bee entity");

        assert!(Mob::set_target(bee, Some(&victim)));
        bee.update_persistent_anger(world);
        assert!(bee.is_angry());

        let was_hurt = bee.do_hurt_target(&attacker, world, &victim);
        assert!(was_hurt, "the sting must land");
        assert!(bee.has_stung());
        assert!(!bee.is_angry(), "stinging ends the anger");
        assert!(bee.target().is_none());
        assert!(!bee_can_sting(bee));
        let effects = victim
            .as_living_entity()
            .expect("victim is living")
            .living_base()
            .active_mob_effects();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].effect().key, vanilla_mob_effects::POISON.key);
        assert_eq!(effects[0].duration(), POISON_SECONDS_NORMAL * 20);
    }

    /// Vanilla `NeutralMob` persistence: the grudge round-trips through NBT
    /// with its end time and victim uuid.
    #[test]
    fn anger_state_round_trips_through_nbt() {
        init_vanilla_registry();
        let fixture = fresh_test_world("bee_anger_nbt");
        let world = &fixture.world;
        let _holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let attacker = shared_bee(world, 1, DVec3::new(8.0, 65.0, 8.0));
        let victim = shared_bee(world, 2, DVec3::new(9.0, 65.0, 8.0));
        world
            .try_add_entity(Arc::clone(&victim))
            .expect("victim attaches");
        let bee = attacker.downcast_ref::<BeeEntity>().expect("bee entity");

        assert!(Mob::set_target(bee, Some(&victim)));
        bee.update_persistent_anger(world);
        bee.set_has_stung(true);

        let mut nbt = NbtCompound::new();
        bee.save_additional(&mut nbt);

        let loaded = shared_bee(world, 3, DVec3::new(8.0, 65.0, 9.0));
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(&bytes))
            .unwrap_or_else(|error| panic!("reborrow failed: {error}"));
        loaded.load_additional((&borrowed).into());
        let loaded_bee = loaded.downcast_ref::<BeeEntity>().expect("bee entity");

        assert!(loaded_bee.has_stung());
        assert!(loaded_bee.is_angry(), "the grudge end time survives");
        assert_eq!(
            *loaded_bee.anger.persistent_target.lock(),
            Some(victim.uuid()),
            "the anger target uuid survives"
        );
    }
}
