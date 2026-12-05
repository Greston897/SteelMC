//! Vanilla `net.minecraft.world.entity.monster.piglin.Piglin`.
//!
//! Melee hostile mob built on the shared `Monster` layer: attributes and
//! dimensions come from the extracted `entities.json`, the AI is the vanilla
//! skeleton (float, melee attack, random stroll, look goals) plus the standard
//! hostile target selector. Daylight burning is driven by the
//! `minecraft:burn_in_daylight` entity type tag, not by this file.
//!
//! Deviations (deliberate, documented in `STATE-26.3-RU.md`):
//! * vanilla piglins are neutral unless provoked or the player wears no gold
//!   armor; Steel registers them as always hostile.
//! * **bartering is implemented** (`mob_interact` + `barter_ticks`): an adult
//!   piglin takes a gold ingot, admires it for `BARTER_DURATION_TICKS` (120,
//!   the vanilla six seconds) and then throws the result of
//!   `minecraft:gameplay/piglin_bartering`. Taking damage cancels the barter
//!   and the ingot is lost, as in vanilla. Picking ingots up off the ground is
//!   not implemented -- only the "use the ingot on the piglin" path is.
//!   `mob_interact` already refuses babies, but `PiglinEntity` does not
//!   implement `AgeableMob`, so Steel piglins are always adults and that
//!   branch cannot trigger yet. Anger/neutrality, gold-armor pacification and
//!   zombification are still missing.

use std::iter::empty;
use std::sync::Weak;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::loot_table::LootContext;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::PiglinEntityData;
use steel_registry::items::ItemRef;
use steel_registry::{
    sound_events, vanilla_attributes, vanilla_dimension_types, vanilla_entities, vanilla_items,
    vanilla_loot_tables,
};
use steel_utils::locks::SyncMutex;
use steel_utils::types::InteractionHand;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};
use uuid::Uuid;

use crate::behavior::InteractionResult;
use crate::behavior::InteractionResult::Pass;
use crate::behavior::InteractionResult::Success;
use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::conversion::{AfterConversion, ConversionParams};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, Monster, PathfinderMob,
    SharedEntity, entity_loot_ref, living_loot_equipment, sync_dirty_mob_effects,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;

/// Vanilla `Piglin` barter examination time: six seconds.
const BARTER_DURATION_TICKS: i32 = 120;

/// How far a piglin throws the bartered item toward its partner.
const BARTER_THROW_RANGE: f64 = 16.0;

/// Horizontal speed of the thrown barter item.
const BARTER_THROW_SPEED: f64 = 0.2;

/// Upward speed of the thrown barter item.
const BARTER_THROW_LIFT: f64 = 0.2;

/// Vanilla `net.minecraft.world.entity.monster.piglin.Piglin`.
#[entity_behavior(class = "Piglin")]
pub struct PiglinEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<PiglinEntityData>,
    /// Remaining examination ticks of the current barter; `0` means idle.
    barter_ticks: SyncMutex<i32>,
    /// UUID of the player the current barter belongs to, matching vanilla's
    /// remembered `barteringPlayer`.
    bartering_player: SyncMutex<Option<Uuid>>,
    /// Vanilla `Piglin.zombificationTime`: ticks spent outside the Nether.
    zombification_ticks: SyncMutex<i32>,
    /// Vanilla `Piglin` anger bookkeeping: the last player it was hurt by plus
    /// the remaining anger ticks (`AngerLevel`'s 400-tick expiry).
    anger: SyncMutex<Option<(Uuid, i32)>>,
}

/// Vanilla `AngerLevel.PASSIVE`/`ANGRY` expiry: 400 ticks of remembered anger.
pub const PIGLIN_ANGER_TICKS: i32 = 400;

/// Vanilla `Piglin.ZOMBIFICATION_DELAY` (15 s) in ticks.
pub const PIGLIN_ZOMBIFICATION_TICKS: i32 = 300;

// SAFETY: This key is owned by Steel and uniquely identifies `PiglinEntity`.
unsafe impl DowncastType for PiglinEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/piglin");
}

impl PiglinEntity {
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

        let mut entity_data = PiglinEntityData::new();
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
                NearestAttackableTargetGoal::new_for_players(true, |candidate, _| {
                    candidate
                        .as_player()
                        .is_none_or(|player| !Self::is_wearing_safe_armor(player))
                }),
            );
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
            barter_ticks: SyncMutex::new(0),
            bartering_player: SyncMutex::new(None),
            zombification_ticks: SyncMutex::new(0),
            anger: SyncMutex::new(None),
        }
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
    }

    /// Remaining barter examination ticks; `0` when the piglin is idle.
    #[must_use]
    pub fn barter_ticks(&self) -> i32 {
        *self.barter_ticks.lock()
    }

    /// True while the piglin is admiring a gold ingot.
    #[must_use]
    pub fn is_bartering(&self) -> bool {
        self.barter_ticks() > 0
    }

    /// Vanilla `Piglin.startBartering`: begins the six-second examination
    /// with `player` as the partner the item is later thrown toward.
    pub fn start_bartering(&self, player_uuid: Uuid) {
        *self.barter_ticks.lock() = BARTER_DURATION_TICKS;
        *self.bartering_player.lock() = Some(player_uuid);
        self.play_sound(&sound_events::ENTITY_PIGLIN_ADMIRING_ITEM, 1.0, 1.0);
    }

    /// Vanilla `Piglin.stopBartering`: the admired ingot is confiscated, so
    /// hitting the piglin loses the gold.
    pub fn stop_bartering(&self) {
        *self.barter_ticks.lock() = 0;
        *self.bartering_player.lock() = None;
    }

    /// The player the current barter belongs to, if any.
    #[must_use]
    pub fn bartering_player(&self) -> Option<Uuid> {
        *self.bartering_player.lock()
    }

    /// Vanilla `PiglinAi.throwItemsTowardPlayer` + `stopBartering`: the barter
    /// finishes by throwing one roll of `gameplay/piglin_bartering` toward the
    /// player, upward when the player is out of sight.
    fn finish_bartering(&self) {
        let Some(world) = self.level() else {
            return;
        };
        let mut rng = rand::rng();
        let equipment = living_loot_equipment(self);
        let position = self.position();
        // Vanilla `LootContextParamSets.BARTER` carries ORIGIN and THIS_ENTITY.
        let mut context = LootContext::new(&mut rng)
            .with_origin(position.x, position.y, position.z)
            .with_this_entity(entity_loot_ref(self, Some(&equipment)));
        let items = vanilla_loot_tables::GAMEPLAY_PIGLIN_BARTERING.get_random_items(&mut context);

        let partner = self.barter_partner(&world);
        for item in items {
            let Some(item_entity) = self.spawn_at_location(item, 1.0) else {
                continue;
            };
            let velocity = match &partner {
                Some(player) if player.position().distance(position) <= BARTER_THROW_RANGE => {
                    // Vanilla `PiglinAi.throwItemsTowardPlayer`.
                    let delta = player.position() - position;
                    let horizontal = (delta.x * delta.x + delta.z * delta.z).sqrt();
                    if horizontal < f64::EPSILON {
                        DVec3::new(0.0, BARTER_THROW_LIFT, 0.0)
                    } else {
                        DVec3::new(
                            delta.x / horizontal * BARTER_THROW_SPEED,
                            BARTER_THROW_LIFT,
                            delta.z / horizontal * BARTER_THROW_SPEED,
                        )
                    }
                }
                // No partner in sight: vanilla tosses the item straight up.
                _ => DVec3::new(0.0, BARTER_THROW_LIFT, 0.0),
            };
            item_entity.set_velocity(velocity);
        }
    }

    /// Vanilla `Piglin.getBarteringPlayer()`: the stored partner, resolved
    /// through the world so a logged-out player simply drops the aim. `None`
    /// means the item goes straight up, as vanilla throws it.
    fn barter_partner(&self, world: &World) -> Option<SharedEntity> {
        world.get_entity_by_uuid(&self.bartering_player()?)
    }

    /// Vanilla `Piglin.customServerAiStep` barter timer: the ingot is examined
    /// for `BARTER_DURATION_TICKS` and then the loot roll happens once.
    fn tick_bartering(&self) {
        let finished = {
            let mut ticks = self.barter_ticks.lock();
            if *ticks <= 0 {
                return;
            }
            *ticks -= 1;
            *ticks == 0
        };
        if finished {
            self.finish_bartering();
        }
    }
}

impl DefaultEntityPush for PiglinEntity {}

impl PiglinEntity {
    /// Vanilla `PiglinAi.isWearingSafeArmor`: only the helmet, chestplate and
    /// leggings count - golden boots do not stop a piglin from attacking.
    ///
    /// Vanilla reads the `#minecraft:piglin_safe_armor` item tag. Steel's tag
    /// set is generated from the datapack asset bundle, which does not ship that
    /// entry, so the three pieces are compared directly.
    #[must_use]
    pub fn is_wearing_safe_armor(player: &Player) -> bool {
        const SAFE_ARMOR: [ItemRef; 3] = [
            &vanilla_items::GOLDEN_HELMET,
            &vanilla_items::GOLDEN_CHESTPLATE,
            &vanilla_items::GOLDEN_LEGGINGS,
        ];
        let equipment = player.living_base().equipment().lock();
        [
            EquipmentSlot::Head,
            EquipmentSlot::Chest,
            EquipmentSlot::Legs,
        ]
        .iter()
        .any(|slot| {
            let stack = equipment.get_ref(*slot);
            !stack.is_empty() && SAFE_ARMOR.iter().any(|armor| stack.is(armor))
        })
    }

    /// Vanilla `PiglinAi.isPlayerHoldingLovedItem` counterpart used by the
    /// neutrality rule: a piglin ignores a player in golden armour unless that
    /// player has angered it.
    #[must_use]
    pub fn is_neutral_to(&self, player: &Player) -> bool {
        let angry = self.is_angry_at(player.uuid());
        !angry && Self::is_wearing_safe_armor(player)
    }

    /// Whether this piglin still remembers anger at `uuid`.
    #[must_use]
    pub fn is_angry_at(&self, uuid: Uuid) -> bool {
        self.anger
            .lock()
            .as_ref()
            .is_some_and(|(target, ticks)| *target == uuid && *ticks > 0)
    }

    /// Vanilla `PiglinAi.angerNearbyPiglins`/`HurtByTargetGoal`: being hurt by a
    /// player makes the piglin hostile for [`PIGLIN_ANGER_TICKS`].
    pub fn anger_at(&self, uuid: Uuid) {
        *self.anger.lock() = Some((uuid, PIGLIN_ANGER_TICKS));
    }

    fn tick_anger(&self) {
        let mut anger = self.anger.lock();
        if let Some((_, ticks)) = anger.as_mut() {
            *ticks -= 1;
            if *ticks <= 0 {
                *anger = None;
            }
        }
    }

    /// Vanilla `Piglin.customServerAiStep` zombification: a piglin that is not
    /// in the Nether shivers for 15 seconds and then becomes a zombified piglin.
    fn tick_zombification(&self) {
        let Some(world) = self.level() else {
            return;
        };
        if world.dimension_type == &vanilla_dimension_types::THE_NETHER {
            *self.zombification_ticks.lock() = 0;
            return;
        }
        let mut ticks = self.zombification_ticks.lock();
        if *ticks == 0 {
            self.play_sound(&sound_events::ENTITY_PIGLIN_ANGRY, 1.0, 1.0);
        }
        *ticks += 1;
        if *ticks < PIGLIN_ZOMBIFICATION_TICKS {
            return;
        }
        *ticks = 0;
        drop(ticks);

        // Vanilla `Piglin.customServerAiStep`: keep the equipment, drop the loot.
        let after: AfterConversion<'_> = &|_zombified| {};
        let params = ConversionParams::single(true, true);
        let _ = self.convert_to(&vanilla_entities::ZOMBIFIED_PIGLIN, params, Some(after));
    }
}

impl Entity for PiglinEntity {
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
        self.play_sound(&sound_events::ENTITY_PIGLIN_STEP, 0.15, 1.0);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
    }
}

impl LivingEntity for PiglinEntity {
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
        Some(&sound_events::ENTITY_PIGLIN_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_PIGLIN_DEATH)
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

    /// Vanilla `Piglin.hurtServer` calls `stopBartering()`: a piglin that is hit
    /// while admiring confuses the ingot, so the gold is lost and no item is
    /// ever thrown.
    fn hurt_server(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if let Some(player) = source
            .causing_entity()
            .and_then(|entity| entity.as_player())
        {
            self.anger_at(player.uuid());
        }
        self.stop_bartering();
        self.default_hurt_server(world, source, amount)
    }
}

impl Mob for PiglinEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    /// Vanilla `PiglinAi.mobInteract`: an adult piglin takes a gold ingot and
    /// starts bartering. Babies and anything else pass.
    fn mob_interact(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        let held = {
            let inventory = player.inventory.lock();
            let stack = inventory.get_item_in_hand(hand);
            stack.copy_with_count(stack.count())
        };
        if !held.is(&vanilla_items::GOLD_INGOT) || self.is_bartering() || self.is_baby() {
            return Pass;
        }
        if !player.has_infinite_materials() {
            player.inventory.lock().shrink_item_in_hand(hand, 1);
        }
        self.start_bartering(player.uuid());
        Success
    }

    /// Vanilla `Piglin.customServerAiStep` runs the barter timer and the
    /// zombification timer every tick.
    fn custom_server_ai_step(&self) {
        self.tick_bartering();
        self.tick_zombification();
        self.tick_anger();
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_PIGLIN_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl Monster for PiglinEntity {}

impl PathfinderMob for PiglinEntity {}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Weak};

    use glam::DVec3;
    use simdnbt::borrow::read_compound;
    use simdnbt::owned::NbtCompound;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::items::ItemRef;
    use steel_registry::vanilla_damage_types;
    use steel_registry::{init_vanilla_registry, vanilla_entities, vanilla_items};
    use steel_utils::types::InteractionHand;

    use super::{
        BARTER_DURATION_TICKS, PIGLIN_ANGER_TICKS, PIGLIN_ZOMBIFICATION_TICKS, PiglinEntity,
    };
    use crate::behavior::InteractionResult;
    use crate::entity::conversion::{AfterConversion, ConversionParams, convert_to};
    use crate::entity::damage::DamageSource;
    use crate::entity::{Entity, LivingEntity, Mob};
    use crate::inventory::equipment::{EntityEquipment, EquipmentSlot};
    use crate::test_support::{TestPlayerBuilder, fresh_test_world};

    fn stack_of(item: ItemRef, count: i32) -> ItemStack {
        ItemStack::with_count(item, count)
    }

    /// Vanilla `AngerLevel.ANGRY` remembers the player for 20 seconds.
    #[test]
    fn piglin_anger_lasts_vanilla_ticks_and_breaks_golden_armor_neutrality() {
        init_vanilla_registry();
        let fixture = fresh_test_world("piglin_anger");
        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Hit", 1).build();
        let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 2, DVec3::ZERO, Weak::new());
        let uuid = player.uuid();

        assert_eq!(PIGLIN_ANGER_TICKS, 400);
        piglin
            .living_base()
            .equipment()
            .lock()
            .set(EquipmentSlot::Head, ItemStack::new(&vanilla_items::GOLDEN_HELMET));
        assert!(piglin.is_neutral_to(&player));

        piglin.anger_at(uuid);
        assert!(piglin.is_angry_at(uuid));
        assert!(
            !piglin.is_neutral_to(&player),
            "anger must override the golden-helmet truce"
        );

        for _ in 0..PIGLIN_ANGER_TICKS {
            piglin.tick_anger();
        }
        assert!(!piglin.is_angry_at(uuid));
        assert!(
            piglin.is_neutral_to(&player),
            "the truce returns once the anger expires"
        );
    }

    /// Vanilla `Piglin.ZOMBIFICATION_DELAY` is 15 seconds, i.e. 300 ticks.
    #[test]
    fn piglin_zombification_delay_matches_vanilla() {
        assert_eq!(PIGLIN_ZOMBIFICATION_TICKS, 300);
    }

    /// Vanilla `PiglinAi.isWearingSafeArmor`: a golden helmet, chestplate or
    /// leggings pacifies a piglin; golden boots do not.
    #[test]
    fn golden_armor_pacifies_a_piglin_but_golden_boots_do_not() {
        init_vanilla_registry();
        let fixture = fresh_test_world("piglin_safe_armor");
        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Gold", 1).build();
        let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 2, DVec3::ZERO, Weak::new());

        assert!(
            !piglin.is_neutral_to(&player),
            "an unarmoured player must not be ignored"
        );

        for armor in [
            &vanilla_items::GOLDEN_HELMET,
            &vanilla_items::GOLDEN_CHESTPLATE,
            &vanilla_items::GOLDEN_LEGGINGS,
        ] {
            let slot = match armor.key.path.as_ref() {
                "golden_helmet" => EquipmentSlot::Head,
                "golden_chestplate" => EquipmentSlot::Chest,
                _ => EquipmentSlot::Legs,
            };
            player
                .living_base()
                .equipment()
                .lock()
                .set(slot, ItemStack::new(armor));
            assert!(
                piglin.is_neutral_to(&player),
                "{} must pacify a piglin",
                armor.key
            );
            player
                .living_base()
                .equipment()
                .lock()
                .set(slot, ItemStack::empty());
        }

        player
            .living_base()
            .equipment()
            .lock()
            .set(
                EquipmentSlot::Feet,
                ItemStack::new(&vanilla_items::GOLDEN_BOOTS),
            );
        assert!(
            !piglin.is_neutral_to(&player),
            "vanilla explicitly excludes boots from piglin_safe_armor"
        );
    }

    #[test]
    fn piglin_uses_registry_attributes_and_round_trips_nbt() {
        init_vanilla_registry();
        let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 1, DVec3::ZERO, Weak::new());
        assert!((piglin.get_max_health() - 16.0).abs() < 1e-4);

        let mut nbt = NbtCompound::new();
        piglin.save_additional(&mut nbt);

        let loaded = PiglinEntity::new(&vanilla_entities::PIGLIN, 2, DVec3::ZERO, Weak::new());
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(&bytes))
            .unwrap_or_else(|error| panic!("reborrow failed: {error}"));
        loaded.load_additional((&borrowed).into());
        assert!(loaded.get_health() > 0.0);
    }

    /// Vanilla `Piglin.mobInteract`: a gold ingot is taken, the examination
    /// starts and the ingot leaves the player's hand.
    #[test]
    fn gold_ingot_starts_a_barter_and_consumes_the_ingot() {
        init_vanilla_registry();
        let world_fixture = fresh_test_world("piglin_barter_start");
        let world = &world_fixture.world;
        let player = TestPlayerBuilder::new(Arc::clone(world), "Barterer", 21).build();
        player
            .inventory
            .lock()
            .set_selected_item(stack_of(&vanilla_items::GOLD_INGOT, 2));

        let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 1, DVec3::ZERO, Weak::new());
        assert!(!piglin.is_bartering());

        assert_eq!(
            Mob::mob_interact(&piglin, player.as_ref(), InteractionHand::MainHand),
            InteractionResult::Success
        );
        assert_eq!(piglin.barter_ticks(), BARTER_DURATION_TICKS);
        assert_eq!(piglin.bartering_player(), Some(player.uuid()));
        assert_eq!(
            player.inventory.lock().get_selected_item().count(),
            1,
            "one ingot must be consumed"
        );
    }

    /// Anything that is not a gold ingot passes, and a second click while the
    /// piglin is already admiring is ignored so a stack cannot be drained.
    #[test]
    fn only_one_barter_runs_at_a_time_and_only_for_gold_ingots() {
        init_vanilla_registry();
        let world_fixture = fresh_test_world("piglin_barter_reject");
        let world = &world_fixture.world;
        let player = TestPlayerBuilder::new(Arc::clone(world), "Cheapskate", 22).build();
        let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 1, DVec3::ZERO, Weak::new());

        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::STONE));
        assert_eq!(
            Mob::mob_interact(&piglin, player.as_ref(), InteractionHand::MainHand),
            InteractionResult::Pass
        );
        assert!(!piglin.is_bartering());

        piglin.start_bartering(player.uuid());
        player
            .inventory
            .lock()
            .set_selected_item(stack_of(&vanilla_items::GOLD_INGOT, 5));
        assert_eq!(
            Mob::mob_interact(&piglin, player.as_ref(), InteractionHand::MainHand),
            InteractionResult::Pass
        );
        assert_eq!(player.inventory.lock().get_selected_item().count(), 5);
    }

    /// The timer counts down one per server AI tick and stops bartering on its
    /// own; without a level the finished barter simply has nowhere to drop.
    #[test]
    fn barter_timer_runs_out_after_the_vanilla_examination_time() {
        init_vanilla_registry();
        let piglin = PiglinEntity::new(&vanilla_entities::PIGLIN, 1, DVec3::ZERO, Weak::new());
        piglin.start_bartering(uuid::Uuid::nil());

        for _ in 0..BARTER_DURATION_TICKS {
            Mob::custom_server_ai_step(&piglin);
        }
        assert_eq!(piglin.barter_ticks(), 0);
        assert!(!piglin.is_bartering());

        // Idle piglins ignore the tick entirely.
        Mob::custom_server_ai_step(&piglin);
        assert_eq!(piglin.barter_ticks(), 0);
    }

    /// A hit confiscates the ingot: the barter stops and never finishes.
    #[test]
    fn taking_damage_stops_the_barter_without_a_reward() {
        init_vanilla_registry();
        let world_fixture = fresh_test_world("piglin_barter_hit");
        let world = &world_fixture.world;
        // Damage recording needs the victim's level, so this piglin is attached
        // to the fixture world instead of a dangling weak handle.
        let piglin = PiglinEntity::new(
            &vanilla_entities::PIGLIN,
            1,
            DVec3::ZERO,
            Arc::downgrade(world),
        );
        piglin.start_bartering(uuid::Uuid::nil());

        let source = DamageSource::environment(&vanilla_damage_types::GENERIC);
        assert!(LivingEntity::hurt_server(&piglin, world, &source, 1.0));

        assert_eq!(piglin.barter_ticks(), 0);
        assert_eq!(piglin.bartering_player(), None);
    }
}
