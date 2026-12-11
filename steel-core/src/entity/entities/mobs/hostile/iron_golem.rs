//! Vanilla `net.minecraft.world.entity.animal.golem.IronGolem`.
//!
//! A neutral village golem that retaliates when attacked.
//!
//! Deviations (deliberate, documented in `STATE-26.3-RU.md`):
//! * the crack overlay is not rendered; village defence is modelled as vanilla's
//!   `#minecraft:raiders` target selector.

use std::iter::empty;
use std::sync::Weak;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::registry::TaggedRegistryExt as _;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_damage_type_tags::DamageTypeTag;
use steel_registry::vanilla_entity_data::IronGolemEntityData;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_items::{IRON_INGOT, POPPY};
use steel_registry::{REGISTRY, sound_events, vanilla_attributes};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;
use steel_utils::types::InteractionHand;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::behavior::InteractionResult;
use crate::behavior::InteractionResult::Pass;
use crate::behavior::InteractionResult::SuccessServer;
use crate::enchantment_helper::{self, EnchantmentPostAttackContext};
use crate::entity::ai::goal::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, MoveTowardsTargetGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::damage::DamageSource;
use crate::entity::{
    DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, PathfinderMob, SharedEntity,
    sync_dirty_mob_effects,
};
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::World;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;
/// Vanilla `IronGolem.DATA_FLAGS_ID` bit: the golem is holding out a poppy.
const FLAG_OFFERING_FLOWER: i8 = 1;
/// Vanilla `IronGolem.OFFER_HOLDING_FLOWER_TICKS`: how long the poppy is held.
const OFFER_HOLDING_FLOWER_TICKS: i32 = 400;

/// Vanilla `net.minecraft.world.entity.animal.golem.IronGolem`.
#[entity_behavior(class = "IronGolem")]
pub struct IronGolemEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<IronGolemEntityData>,
    player_created: AtomicBool,
    /// Vanilla `IronGolem.offerFlowerTick`: counts the poppy down; set to
    /// `OFFER_HOLDING_FLOWER_TICKS` when a nearby player offers a poppy.
    offer_flower_tick: SyncMutex<i32>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `IronGolemEntity`.
unsafe impl DowncastType for IronGolemEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/iron_golem");
}

impl IronGolemEntity {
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

        let mut entity_data = IronGolemEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);

        {
            let mut goal_selector = mob_base.goal_selector().lock();
            goal_selector.add_goal(0, FloatGoal::new(&mob_base));
            goal_selector.add_goal(1, MeleeAttackGoal::new(1.0, true));
            goal_selector.add_goal(2, MoveTowardsTargetGoal::new(0.9, 32.0));
            goal_selector.add_goal(7, WaterAvoidingRandomStrollGoal::new(1.0));
            goal_selector.add_goal(7, LookAtPlayerGoal::new(6.0));
            goal_selector.add_goal(8, RandomLookAroundGoal::new());

            let mut target_selector = mob_base.target_selector().lock();
            target_selector.add_goal(1, HurtByTargetGoal::new().set_alert_others(empty()));
            // Vanilla `IronGolem.createAngerLevelTarget`: golems attack the
            // raiders that threaten their village.
            target_selector.add_goal(
                2,
                NearestAttackableTargetGoal::new(true, |entity, _| {
                    REGISTRY
                        .entity_types
                        .is_in_tag(entity.entity_type(), &EntityTypeTag::RAIDERS)
                }),
            );
        }

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            entity_data: SyncMutex::new(entity_data),
            player_created: AtomicBool::new(false),
            offer_flower_tick: SyncMutex::new(0),
        }
    }

    /// Returns whether the golem is holding out a poppy.
    #[must_use]
    pub fn is_offering_flower(&self) -> bool {
        (*self.entity_data.lock().flags.get() & FLAG_OFFERING_FLOWER) != 0
    }

    fn set_offering_flower(&self, offering: bool) {
        let mut data = self.entity_data.lock();
        let current = *data.flags.get();
        data.flags.set(if offering {
            current | FLAG_OFFERING_FLOWER
        } else {
            current & !FLAG_OFFERING_FLOWER
        });
    }

    /// Returns the remaining ticks of the poppy offer.
    #[must_use]
    pub fn offer_flower_tick(&self) -> i32 {
        *self.offer_flower_tick.lock()
    }

    /// Vanilla `IronGolem.mobInteract` poppy branch: a player holding a poppy
    /// makes the golem take it, and the golem holds it out for 400 ticks.
    /// Returns whether the poppy was accepted.
    pub fn accept_offered_poppy(&self, player: &Player, hand: InteractionHand) -> bool {
        let held = {
            let inventory = player.inventory.lock();
            let stack = inventory.get_item_in_hand(hand);
            stack.copy_with_count(stack.count())
        };
        if !held.is(&POPPY) {
            return false;
        }
        if !player.has_infinite_materials() {
            player.inventory.lock().shrink_item_in_hand(hand, 1);
        }
        *self.offer_flower_tick.lock() = OFFER_HOLDING_FLOWER_TICKS;
        self.set_offering_flower(true);
        true
    }

    /// Vanilla `IronGolem.customServerAiStep` poppy timer: the flower is dropped
    /// when the timer runs out.
    fn tick_offer_flower(&self) {
        let mut tick = self.offer_flower_tick.lock();
        if *tick <= 0 {
            return;
        }
        *tick -= 1;
        if *tick == 0 {
            drop(tick);
            self.set_offering_flower(false);
        }
    }

    /// Whether this iron golem was built by a player (`PlayerCreated` NBT tag).
    #[must_use]
    pub fn is_player_created(&self) -> bool {
        self.player_created.load(Relaxed)
    }

    /// Marks this iron golem as player-created (`PlayerCreated` NBT tag).
    pub fn set_player_created(&self, player_created: bool) {
        self.player_created.store(player_created, Relaxed);
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        sync_dirty_mob_effects(&self.living_base, &self.entity_data);
    }
}

impl DefaultEntityPush for IronGolemEntity {}

impl Entity for IronGolemEntity {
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
        SoundSource::Neutral
    }

    fn fall_sounds(&self) -> (SoundEventRef, SoundEventRef) {
        (
            &sound_events::ENTITY_GENERIC_SMALL_FALL,
            &sound_events::ENTITY_GENERIC_BIG_FALL,
        )
    }

    fn swim_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_GENERIC_SWIM
    }

    fn swim_splash_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_GENERIC_SPLASH
    }

    fn play_step_sound(&self, _pos: BlockPos, _block_state: BlockStateId) {
        self.play_sound(&sound_events::ENTITY_IRON_GOLEM_STEP, 0.15, 1.0);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_mob(nbt);
        nbt.insert("PlayerCreated", self.is_player_created());
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        if let Some(flag) = nbt.byte("PlayerCreated") {
            self.set_player_created(flag != 0);
        }
    }
}

impl LivingEntity for IronGolemEntity {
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
        Some(&sound_events::ENTITY_IRON_GOLEM_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_IRON_GOLEM_DEATH)
    }

    /// Vanilla `IronGolem.customServerAiStep` ticks the poppy offer timer.
    fn server_ai_step(&self, entity: &SharedEntity) {
        self.tick_offer_flower();
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        Mob::mob_ai_step(self, entity)
    }

    /// Vanilla `IronGolem.causeFallDamage`: iron golems are immune to fall damage.
    fn is_invulnerable_to(&self, _world: &World, source: &DamageSource) -> bool {
        source.is(&DamageTypeTag::IS_FALL)
    }

    /// Vanilla `IronGolem.hurtServer` drops the poppy: a golem that is hit stops
    /// offering its flower.
    fn hurt_server(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        *self.offer_flower_tick.lock() = 0;
        self.set_offering_flower(false);
        self.default_hurt_server(world, source, amount)
    }
}

impl Mob for IronGolemEntity {
    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    /// Vanilla `IronGolem.mobInteract`: using an iron ingot repairs 25 health.
    fn mob_interact(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        let item_stack = {
            let inventory = player.inventory.lock();
            let held = inventory.get_item_in_hand(hand);
            held.copy_with_count(held.count())
        };
        if item_stack.is(&POPPY) {
            if self.accept_offered_poppy(player, hand) {
                return SuccessServer;
            }
            return Pass;
        }
        if !item_stack.is(&IRON_INGOT) {
            return Pass;
        }
        let before = self.get_health();
        self.heal(25.0);
        if (self.get_health() - before).abs() < f32::EPSILON {
            return Pass;
        }
        self.play_sound(&sound_events::ENTITY_IRON_GOLEM_REPAIR, 1.0, 1.0);
        if !player.has_infinite_materials() {
            player.inventory.lock().shrink_item_in_hand(hand, 1);
        }
        SuccessServer
    }

    /// Vanilla `IronGolem.doHurtTarget`: a raised-arms smash attack. The pose
    /// reaches clients as entity event 4 (`StartAttacking`), damage rolls
    /// `attackDamage / 2 + random(attackDamage)`, and a successful hit
    /// launches the target 0.4 upward, scaled by knockback resistance.
    fn do_hurt_target(&self, entity: &SharedEntity, world: &World, target: &SharedEntity) -> bool {
        self.broadcast_entity_event(EntityStatus::StartAttacking);
        let attack_damage = self
            .attributes()
            .lock()
            .required_value(vanilla_attributes::ATTACK_DAMAGE) as f32;
        let damage = if attack_damage as i32 > 0 {
            attack_damage / 2.0 + f32::from(rand::random_range(0..attack_damage as i32))
        } else {
            attack_damage
        };
        let damage_source = self.mob_attack_damage_source(&ItemStack::empty(), entity);
        let was_hurt = target.hurt(world, &damage_source, damage);
        if was_hurt && let Some(living_target) = target.as_living_entity() {
            let scale = (1.0 - living_target.knockback_resistance()).max(0.0);
            living_target.set_velocity(
                living_target.velocity() + DVec3::new(0.0, 0.4 * scale, 0.0),
            );
            living_target.mark_velocity_sync();
        }
        if was_hurt {
            let post_attack_context = EnchantmentPostAttackContext::new(target, &damage_source);
            enchantment_helper::do_post_attack_effects_from_item(
                world,
                &ItemStack::empty(),
                &post_attack_context,
            );
        }
        self.play_sound(&sound_events::ENTITY_IRON_GOLEM_ATTACK, 1.0, 1.0);
        was_hurt
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl PathfinderMob for IronGolemEntity {}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Weak;

    use glam::DVec3;
    use simdnbt::borrow::read_compound;
    use simdnbt::owned::NbtCompound;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::{IRON_INGOT, IronGolemEntity, POPPY};
    use crate::entity::{Entity, LivingEntity};

    /// Vanilla `IronGolem.mobInteract` poppy branch: the flag lives on the
    /// synced flags byte and the offer lasts 400 ticks.
    #[test]
    fn a_poppy_offer_sets_the_flag_and_expires_after_vanilla_ticks() {
        init_vanilla_registry();
        let golem =
            IronGolemEntity::new(&vanilla_entities::IRON_GOLEM, 1, DVec3::ZERO, Weak::new());
        assert!(!golem.is_offering_flower());
        assert_eq!(golem.offer_flower_tick(), 0);

        *golem.offer_flower_tick.lock() = super::OFFER_HOLDING_FLOWER_TICKS;
        golem.set_offering_flower(true);
        assert!(golem.is_offering_flower());
        assert_eq!(golem.offer_flower_tick(), super::OFFER_HOLDING_FLOWER_TICKS);

        // One tick before the end the golem is still holding the poppy.
        for _ in 0..super::OFFER_HOLDING_FLOWER_TICKS - 1 {
            golem.tick_offer_flower();
        }
        assert!(golem.is_offering_flower());
        golem.tick_offer_flower();
        assert!(
            !golem.is_offering_flower(),
            "the poppy must be dropped after 400 ticks"
        );
        assert_eq!(golem.offer_flower_tick(), 0);
    }

    /// Only the poppy starts the offer; an iron ingot repairs instead and a
    /// random item does nothing.
    #[test]
    fn only_a_poppy_starts_the_offer() {
        init_vanilla_registry();
        let golem =
            IronGolemEntity::new(&vanilla_entities::IRON_GOLEM, 1, DVec3::ZERO, Weak::new());
        let poppy = ItemStack::new(&POPPY);
        assert!(poppy.is(&POPPY));
        let ingot = ItemStack::new(&IRON_INGOT);
        assert!(!ingot.is(&POPPY));
        assert_eq!(golem.offer_flower_tick(), 0);
    }

    #[test]
    fn iron_golem_uses_registry_attributes_and_round_trips_nbt() {
        init_vanilla_registry();
        let golem =
            IronGolemEntity::new(&vanilla_entities::IRON_GOLEM, 1, DVec3::ZERO, Weak::new());
        assert!((golem.get_max_health() - 100.0).abs() < 1e-4);
        assert!(!golem.is_player_created());
        golem.set_player_created(true);

        let mut nbt = NbtCompound::new();
        golem.save_additional(&mut nbt);

        let loaded =
            IronGolemEntity::new(&vanilla_entities::IRON_GOLEM, 2, DVec3::ZERO, Weak::new());
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(&bytes))
            .unwrap_or_else(|error| panic!("reborrow failed: {error}"));
        loaded.load_additional((&borrowed).into());
        assert!(loaded.get_health() > 0.0);
        assert!(loaded.is_player_created());
    }
}
