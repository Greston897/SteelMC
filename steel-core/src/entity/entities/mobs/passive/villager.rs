//! Vanilla `net.minecraft.world.entity.npc.villager.Villager`.
//!
//! Deviations (deliberate, documented in `STATE-26.3-RU.md`):
//! * trading covers the novice tier of every profession; levelling and
//!   restocking are not modelled, so the offer list is fixed for the villager's
//!   lifetime. Gossip and reputation *are* modelled: hits and murders file
//!   negative gossip with the villagers in range, trades file positive gossip,
//!   and the reputation lowers the prices in the trade screen.
//! * the `villager_data` synced component is stored as-is.
//! * no natural spawning: vanilla villages place villagers through structure
//!   generation and the wandering trader arrives with the trader event, both of
//!   which Steel does not run yet.
use std::sync::{Arc, Weak};

use uuid::Uuid;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_data::VillagerData;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::VillagerEntityData;
use steel_registry::{sound_events, vanilla_attributes};
use steel_utils::locks::SyncMutex;
use steel_utils::{Downcast as _, DowncastType, DowncastTypeKey};

use crate::entity::ai::goal::{
    AvoidEntityGoal, BreedGoal, FloatGoal, FollowParentGoal, LookAtPlayerGoal,
    MoveTowardsRestrictionGoal, OpenDoorGoal, PanicGoal, RandomLookAroundGoal,
    RestrictOpenDoorGoal, SleepInBedGoal, WaterAvoidingRandomStrollGoal,
};

use crate::behavior::InteractionResult;
use crate::entity::damage::DamageSource;
use crate::entity::villager_gossip::{GossipStore, GossipType};
use crate::entity::villager_trades;
use crate::entity::{
    AgeableMob, AgeableMobBase, DefaultEntityPush, Entity, EntityBase, EntityBaseLoad, EntityPose,
    EntitySyncedData, LivingEntity, LivingEntityBase, Mob, MobBase, PathfinderMob, SharedEntity,
    sync_dirty_mob_effects,
};
use crate::inventory::menu::kinds::{SharedTrades, merchant_with_gossip};
use crate::physics::MoveResult;
use crate::player::Player;
use crate::world::World;
use steel_utils::types::InteractionHand;

const DEFAULT_STEP_HEIGHT: f32 = 0.6;

/// Vanilla `Villager.registerGoals` avoidance selector.
///
/// Vanilla avoids the whole `Zombie` class, which covers husks, drowned, zombie
/// villagers and zombified piglins, so the generated class-hierarchy flag is the
/// right test rather than a single entity-type comparison.
fn is_zombie(entity: &dyn LivingEntity, _world: &World) -> bool {
    Entity::entity_type(entity).is_zombie
}

#[entity_behavior(class = "Villager")]
/// The vanilla villager (profession, type and level live in the synced data).
pub struct VillagerEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    ageable_base: AgeableMobBase,
    entity_data: SyncMutex<VillagerEntityData>,
    /// The villager's trades, shared with the open merchant screen so a
    /// completed trade lowers the stock the entity reports on the next open.
    trades: SharedTrades,
    /// Vanilla `Villager.gossips`: what this villager remembers about each
    /// player, which is what its prices and the iron golems react to.
    gossips: Arc<SyncMutex<GossipStore>>,
}

/// Vanilla `AbstractVillager` gossip radius: witnesses are gathered inside this
/// inflation of the villager's bounding box.
const GOSSIP_WITNESS_RADIUS: f64 = 16.0;
/// Vanilla files 25 points of `MINOR_NEGATIVE` on every hit (vanilla splits it
/// between `MINOR_NEGATIVE` and a reduced `MAJOR_NEGATIVE` after 5 hits; the
/// single accumulator reaches the same negative cap here).
const HIT_GOSSIP: i32 = 25;
/// Vanilla files 25 points of `MAJOR_NEGATIVE` with every nearby villager when a
/// villager is killed.
const MURDER_GOSSIP: i32 = 25;

// SAFETY: This key is owned by Steel and uniquely identifies `VillagerEntity`.
unsafe impl DowncastType for VillagerEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/villager");
}

impl VillagerEntity {
    // Vanilla `SpawnPlacements` predicate for villagers: they only spawn
    // inside a village, which Steel's world generation does not build yet.

    /// Creates a new entity at runtime.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::new_with_base(
            EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
        )
    }

    /// Reconstructs a villager from persisted base entity state.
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
        let mut entity_data = VillagerEntityData::new();
        living_base.initialize_synced_data(&mut entity_data);

        {
            // Shared animal goal priorities and speeds in vanilla order.
            let mut goal_selector = mob_base.goal_selector().lock();
            goal_selector.add_goal(0, FloatGoal::new(&mob_base));
            goal_selector.add_goal(1, PanicGoal::new(2.0));
            // Vanilla `Villager.registerGoals`: `AvoidEntityGoal<Zombie>` at
            // priority 1 with an 8 block radius and 0.6 speed modifiers.
            goal_selector.add_goal(1, AvoidEntityGoal::with_selector(8.0, 0.6, 0.6, is_zombie));
            goal_selector.add_goal(2, BreedGoal::new(1.0));
            // Vanilla `Villager.registerGoals` walks back toward its home POI and
            // opens doors on the way, so a villager that strayed still returns.
            goal_selector.add_goal(3, MoveTowardsRestrictionGoal::new(0.6));
            goal_selector.add_goal(3, OpenDoorGoal::new(true));
            // Vanilla also registers `RestrictOpenDoorGoal` at the same priority:
            // a villager inside its village shuts doors a raider is holding open.
            goal_selector.add_goal(3, RestrictOpenDoorGoal::new());
            goal_selector.add_goal(4, FollowParentGoal::new(1.25));
            // Vanilla `Villager.eatAndDigestFood`/`SleepInBedGoal` keeps a villager
            // in its bed from dusk to dawn instead of wandering all night.
            goal_selector.add_goal(0, SleepInBedGoal::new());
            goal_selector.add_goal(5, WaterAvoidingRandomStrollGoal::new(1.0));
            goal_selector.add_goal(6, LookAtPlayerGoal::new(6.0));
            goal_selector.add_goal(7, RandomLookAroundGoal::new());
        }

        // The trade list is built once from the profession; vanilla rebuilds it
        // when the villager levels up, which needs experience tracking that the
        // villager does not have yet.
        let profession = *entity_data.villager().villager_data.get();
        let trades = Arc::new(SyncMutex::new(villager_trades::offers_for_profession_id(
            profession.profession,
        )));

        Self {
            base,
            entity_type,
            living_base,
            mob_base,
            ageable_base,
            entity_data: SyncMutex::new(entity_data),
            trades,
            gossips: Arc::new(SyncMutex::new(GossipStore::default())),
        }
    }

    /// The gossip store, shared with the trade screen so the customer's
    /// reputation applies to the prices they see.
    #[must_use]
    pub const fn gossips(&self) -> &Arc<SyncMutex<GossipStore>> {
        &self.gossips
    }

    /// Vanilla `Villager.getPlayerReputation`.
    #[must_use]
    pub fn reputation_of(&self, player: Uuid) -> i32 {
        self.gossips.lock().reputation(player)
    }

    /// Vanilla `Villager.onReputationEventFrom`.
    pub fn add_gossip(&self, player: Uuid, gossip_type: GossipType, value: i32) {
        self.gossips.lock().add(player, gossip_type, value);
    }

    /// Vanilla `Villager.setLastHurtByMob`: a hit from a player files
    /// `MINOR_NEGATIVE` gossip about that player.
    fn file_hit_gossip(&self, source: &DamageSource) {
        let Some(player) = source
            .causing_entity()
            .and_then(|entity| entity.as_player())
        else {
            return;
        };
        self.add_gossip(player.uuid(), GossipType::MinorNegative, HIT_GOSSIP);
    }

    /// Vanilla `Villager.tellWitnessesThatIWasMurdered`: every villager inside
    /// the gossip radius files `MAJOR_NEGATIVE` about the killer.
    fn tell_witnesses_that_i_was_murdered(&self, source: &DamageSource) {
        let Some(world) = self.level() else {
            return;
        };
        let Some(killer) = source
            .causing_entity()
            .filter(|entity| entity.as_player().is_some())
        else {
            return;
        };
        let killer = killer.uuid();
        let reach = self.bounding_box().inflate(GOSSIP_WITNESS_RADIUS);
        let witnesses = world.get_entities_in_aabb_matching(&reach, |entity| {
            entity.id() != self.id() && entity.downcast_ref::<VillagerEntity>().is_some()
        });
        for witness in witnesses {
            let Some(witness) = witness.downcast_ref::<VillagerEntity>() else {
                continue;
            };
            witness.add_gossip(killer, GossipType::MajorNegative, MURDER_GOSSIP);
        }
    }

    /// Vanilla `Villager.getVillagerData`.
    #[must_use]
    pub fn villager_data(&self) -> VillagerData {
        *self.entity_data.lock().villager().villager_data.get()
    }

    /// Sets the vanilla villager data (profession, type, level).
    pub fn set_villager_data(&self, data: VillagerData) {
        self.entity_data
            .lock()
            .villager_mut()
            .villager_data
            .set(data);
    }

    /// Vanilla `AbstractVillager.getUnhappyCounter`.
    #[must_use]
    pub fn unhappy_counter(&self) -> i32 {
        *self
            .entity_data
            .lock()
            .abstract_villager()
            .unhappy_counter
            .get()
    }

    fn update_dirty_mob_effect_entity_data(&self) {
        if let Some(display) = sync_dirty_mob_effects(&self.living_base, &self.entity_data) {
            self.entity_data
                .set_base_glowing_flag(self.has_glowing_tag() || display.glowing);
        }
    }
}

impl VillagerEntity {
    /// Builds the merchant screen for `player` from this villager's trades.
    fn open_trading_screen(&self, player: &Player) -> InteractionResult {
        let trades = Arc::clone(&self.trades);
        if trades.lock().is_empty() {
            // Vanilla `AbstractVillager.mobInteract`: a villager with no trades
            // (a nitwit, or a baby) cannot be traded with.
            return InteractionResult::Pass;
        }

        let inventory = Arc::clone(&player.inventory);
        let gossips = Arc::clone(&self.gossips);
        player.open_menu(self.display_name(), move |context| {
            // Vanilla applies the customer's reputation to the prices before the
            // offers are sent, so the gossip store travels into the menu.
            merchant_with_gossip(inventory, context.container_id, trades, gossips)
        });
        InteractionResult::Success
    }
}

impl DefaultEntityPush for VillagerEntity {}

impl Entity for VillagerEntity {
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

    /// Vanilla `Villager.openMenu` through `MenuProvider`: spectators reach the
    /// trade screen through this path.
    fn open_menu_for(&self, player: &Player) -> InteractionResult {
        self.open_trading_screen(player)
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
        // Vanilla `Villager.addAdditionalSaveData` writes the per-player
        // gossip, which is what its prices are computed from, so a reloaded
        // villager keeps the reputation it earned.
        let gossips = self.gossips.lock();
        if !gossips.is_empty() {
            nbt.insert("Gossips", gossips.to_nbt());
        }
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_mob(nbt);
        self.load_ageable_mob(nbt);
        *self.gossips.lock() = GossipStore::from_nbt(nbt);
    }
}

impl LivingEntity for VillagerEntity {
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

    fn sound_volume(&self) -> f32 {
        0.4
    }

    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_VILLAGER_HURT)
    }

    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_VILLAGER_DEATH)
    }

    /// Vanilla `Villager.hurtServer` calls `updateSpecialPrices` and files
    /// `MINOR_NEGATIVE` gossip about the player who hit it.
    fn hurt_server(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        self.file_hit_gossip(source);
        self.default_hurt_server(world, source, amount)
    }

    /// Vanilla `Villager.die` tells nearby villagers who the killer was.
    fn on_death(&self, source: &DamageSource) {
        self.tell_witnesses_that_i_was_murdered(source);
    }

    fn server_ai_step(&self, entity: &SharedEntity) {
        Mob::mob_server_ai_step(self, entity);
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        let result = Mob::mob_ai_step(self, entity);

        AgeableMob::tick_ageable_mob(self);
        result
    }
}

impl AgeableMob for VillagerEntity {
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

impl Mob for VillagerEntity {
    /// Vanilla `AbstractVillager.mobInteract`: right-clicking an adult villager
    /// opens the trade screen.
    fn mob_interact(&self, player: &Player, _hand: InteractionHand) -> InteractionResult {
        if AgeableMob::is_baby(self) {
            return InteractionResult::Pass;
        }
        self.open_trading_screen(player)
    }

    fn mob_base(&self) -> &MobBase {
        &self.mob_base
    }

    fn tick_goal_selectors(&self, entity: &SharedEntity) {
        PathfinderMob::tick_pathfinder_goal_selectors(self, entity);
    }

    fn tick_path_navigation(&self) {
        PathfinderMob::tick_pathfinder_path_navigation(self);
    }

    fn ambient_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_VILLAGER_AMBIENT)
    }

    fn mob_flags(&self) -> i8 {
        *self.entity_data.lock().mob().mob_flags.get()
    }

    fn set_mob_flags(&self, flags: i8) {
        self.entity_data.lock().mob_mut().mob_flags.set(flags);
    }
}

impl PathfinderMob for VillagerEntity {}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Weak;

    use glam::DVec3;
    use simdnbt::borrow::read_compound;
    use simdnbt::owned::NbtCompound;
    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use uuid::Uuid;

    use super::VillagerEntity;
    use crate::entity::villager_gossip::{GossipStore, GossipType};
    use crate::entity::{Entity, EntityBaseLoad};

    fn new_villager(id: i32) -> VillagerEntity {
        VillagerEntity::new(&vanilla_entities::VILLAGER, id, DVec3::ZERO, Weak::new())
    }

    /// Vanilla `Villager.addAdditionalSaveData` writes `Gossips`, so a villager
    /// that saved its reputation keeps the same prices after a reload.
    #[test]
    fn gossip_survives_a_save_and_load_round_trip() {
        init_vanilla_registry();
        let player = Uuid::from_u128(0x1234);
        let villager = new_villager(1);
        villager
            .gossips()
            .lock()
            .add(player, GossipType::MinorNegative, 25);

        let mut nbt = NbtCompound::new();
        villager.save_additional(&mut nbt);
        assert!(nbt.list("Gossips").is_some(), "gossip must be persisted");

        let loaded = new_villager(2);
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed =
            read_compound(&mut Cursor::new(&bytes)).unwrap_or_else(|e| panic!("reborrow: {e}"));
        loaded.load_additional((&borrowed).into());

        assert_eq!(loaded.reputation_of(player), -25);
    }

    /// A villager with no gossip writes no list, like vanilla skipping an empty
    /// store; loading must then leave the fresh store empty.
    #[test]
    fn a_fresh_villager_saves_no_gossip_and_loads_an_empty_store() {
        init_vanilla_registry();
        let villager = new_villager(3);
        let mut nbt = NbtCompound::new();
        villager.save_additional(&mut nbt);
        assert!(nbt.list("Gossips").is_none());

        let loaded = new_villager(4);
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed =
            read_compound(&mut Cursor::new(&bytes)).unwrap_or_else(|e| panic!("reborrow: {e}"));
        loaded.load_additional((&borrowed).into());
        assert_eq!(*loaded.gossips().lock(), GossipStore::default());
    }
}
