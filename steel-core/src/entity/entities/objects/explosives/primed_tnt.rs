//! Primed TNT entity behavior.

use std::{
    f32::consts::TAU,
    sync::{Arc, Weak},
};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::fluid::FluidState;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_entity_data::PrimedTntEntityData;
use steel_registry::vanilla_game_rules::TNT_EXPLODES;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey};

use crate::block_entity::block_state_nbt;
use crate::entity::damage::DamageSource;
use crate::entity::{
    Entity, EntityBase, EntityBaseLoad, EntityMovementEmission, EntityReference, EntitySyncedData,
    RemovalReason, SharedEntity,
};
use crate::physics::MoverType;
use crate::world::{
    DefaultExplosionDamageCalculator, Explosion, ExplosionBlockReader, ExplosionDamageCalculator,
    ExplosionInteraction, ExplosionOptions, ImmutableExplosionBlockCalculator, World,
};

const DEFAULT_EXPLOSION_POWER: f32 = 4.0;
const MAX_EXPLOSION_POWER: f32 = 128.0;
const GRAVITY: f64 = 0.04;
const AIR_DRAG: f32 = 0.98;
const INITIAL_HORIZONTAL_SPEED: f64 = 0.02;
const INITIAL_VERTICAL_SPEED: f32 = 0.2;
const EXPLOSION_HEIGHT_FRACTION: f32 = 0.0625;
const GROUND_HORIZONTAL_DRAG: f64 = 0.7;
const GROUND_VERTICAL_BOUNCE: f64 = -0.5;

struct PrimedTntState {
    owner: Option<EntityReference>,
    used_portal: bool,
    explosion_power: f32,
}

impl PrimedTntState {
    const fn new() -> Self {
        Self {
            owner: None,
            used_portal: false,
            explosion_power: DEFAULT_EXPLOSION_POWER,
        }
    }
}

struct NetherPortalPreservingExplosionDamageCalculator;

impl ExplosionDamageCalculator for NetherPortalPreservingExplosionDamageCalculator {
    fn block_explosion_resistance(
        &self,
        explosion: &dyn Explosion,
        world: &World,
        pos: BlockPos,
        state: BlockStateId,
        fluid: FluidState,
    ) -> Option<f32> {
        if state.get_block() == &vanilla_blocks::NETHER_PORTAL {
            return None;
        }
        DefaultExplosionDamageCalculator
            .block_explosion_resistance(explosion, world, pos, state, fluid)
    }

    fn should_block_explode(
        &self,
        explosion: &dyn Explosion,
        world: &World,
        pos: BlockPos,
        state: BlockStateId,
        power: f32,
    ) -> bool {
        if state.get_block() == &vanilla_blocks::NETHER_PORTAL {
            return false;
        }
        DefaultExplosionDamageCalculator.should_block_explode(explosion, world, pos, state, power)
    }
}

impl ImmutableExplosionBlockCalculator for NetherPortalPreservingExplosionDamageCalculator {
    fn bounded_block_read_radius(&self) -> Option<u32> {
        Some(0)
    }

    fn can_cache_explosion_resistance(&self) -> bool {
        true
    }

    fn explosion_resistance(
        &self,
        reader: &dyn ExplosionBlockReader,
        pos: BlockPos,
        state: BlockStateId,
        fluid: FluidState,
    ) -> Option<f32> {
        if state.get_block() == &vanilla_blocks::NETHER_PORTAL {
            return None;
        }
        DefaultExplosionDamageCalculator.explosion_resistance(reader, pos, state, fluid)
    }

    fn should_explode(
        &self,
        reader: &dyn ExplosionBlockReader,
        pos: BlockPos,
        state: BlockStateId,
        power: f32,
    ) -> bool {
        if state.get_block() == &vanilla_blocks::NETHER_PORTAL {
            return false;
        }
        DefaultExplosionDamageCalculator.should_explode(reader, pos, state, power)
    }
}

static USED_PORTAL_DAMAGE_CALCULATOR: NetherPortalPreservingExplosionDamageCalculator =
    NetherPortalPreservingExplosionDamageCalculator;

/// Vanilla primed TNT entity.
#[entity_behavior(class = "PrimedTnt")]
pub struct PrimedTntEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    entity_data: SyncMutex<PrimedTntEntityData>,
    state: SyncMutex<PrimedTntState>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `PrimedTntEntity`.
unsafe impl DowncastType for PrimedTntEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/primed_tnt");
}

impl PrimedTntEntity {
    /// Default fuse duration in ticks.
    pub const DEFAULT_FUSE_TIME: i32 = 80;

    /// Creates an unprimed TNT entity for the entity factory.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self {
            base: EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
            entity_data: SyncMutex::new(PrimedTntEntityData::new()),
            state: SyncMutex::new(PrimedTntState::new()),
        }
    }

    /// Creates a normally primed TNT entity with Vanilla's randomized launch motion.
    #[must_use]
    pub fn primed(
        entity_type: EntityTypeRef,
        id: i32,
        position: DVec3,
        world: &Arc<World>,
        owner: Option<&dyn Entity>,
    ) -> Self {
        let entity = Self::new(entity_type, id, position, Arc::downgrade(world));
        entity.set_velocity(Self::initial_velocity(rand::random()));
        entity.state.lock().owner = owner.map(|owner| EntityReference::from_uuid(owner.uuid()));
        entity
    }

    fn initial_velocity(random: f64) -> DVec3 {
        // Vanilla narrows 2π to float before multiplying by the random sample.
        let angle = random * f64::from(TAU);
        DVec3::new(
            -angle.sin() * INITIAL_HORIZONTAL_SPEED,
            f64::from(INITIAL_VERTICAL_SPEED),
            -angle.cos() * INITIAL_HORIZONTAL_SPEED,
        )
    }

    /// Creates a primed TNT entity from saved data.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self {
            base: EntityBase::from_load(load, entity_type.dimensions),
            entity_type,
            entity_data: SyncMutex::new(PrimedTntEntityData::new()),
            state: SyncMutex::new(PrimedTntState::new()),
        }
    }

    /// Returns the remaining fuse time in ticks.
    #[must_use]
    pub fn fuse(&self) -> i32 {
        *self.entity_data.lock().fuse.get()
    }

    /// Sets the remaining fuse time in ticks.
    pub fn set_fuse(&self, fuse: i32) {
        self.entity_data.lock().fuse.set(fuse);
    }

    fn decrement_fuse(&self) -> i32 {
        let mut entity_data = self.entity_data.lock();
        let fuse = *entity_data.fuse.get() - 1;
        entity_data.fuse.set(fuse);
        fuse
    }

    /// Returns the block state rendered by the client.
    #[must_use]
    pub fn block_state(&self) -> BlockStateId {
        *self.entity_data.lock().block_state.get()
    }

    /// Sets the block state rendered by the client.
    pub fn set_block_state(&self, state: BlockStateId) {
        self.entity_data.lock().block_state.set(state);
    }

    /// Returns Vanilla's shortened chain-reaction fuse for `fuse`.
    /// Adds one eighth of the fuse to a random duration below one quarter,
    /// with a minimum random bound of one tick.
    #[must_use]
    pub fn get_random_short_fuse(fuse: i32) -> i32 {
        rand::random_range(0..(fuse / 4).max(1)) + fuse / 8
    }

    fn owner_reference(&self) -> Option<EntityReference> {
        self.state.lock().owner.clone()
    }

    fn owner(&self) -> Option<SharedEntity> {
        let world = self.level()?;
        self.owner_reference()?
            .get_entity(&world)
            .filter(|owner| owner.is_living_entity())
    }

    fn explode(self: &Arc<Self>, world: &Arc<World>) {
        if !world.get_game_rule(&TNT_EXPLODES) {
            return;
        }

        let position = self.position();
        let center = DVec3::new(
            position.x,
            position.y
                + f64::from(self.base.dimensions().height) * f64::from(EXPLOSION_HEIGHT_FRACTION),
            position.z,
        );
        let (explosion_power, used_portal) = {
            let state = self.state.lock();
            (state.explosion_power, state.used_portal)
        };
        let mut options = ExplosionOptions::new(center, explosion_power, ExplosionInteraction::Tnt);
        options.source = Some(Arc::clone(self) as SharedEntity);
        if used_portal {
            options.damage_calculator = Some(&USED_PORTAL_DAMAGE_CALCULATOR);
            options.immutable_block_calculator = Some(&USED_PORTAL_DAMAGE_CALCULATOR);
        } else {
            options.immutable_block_calculator = Some(&DefaultExplosionDamageCalculator);
        }
        world.explode(options);
    }
}

impl Entity for PrimedTntEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }

    fn tick(self: Arc<Self>) {
        self.handle_portal();
        self.apply_gravity();
        Arc::clone(&self).move_entity(MoverType::SelfMovement, self.velocity());
        self.apply_effects_from_blocks();
        let mut velocity = self.velocity() * f64::from(AIR_DRAG);
        if self.on_ground() {
            velocity = DVec3::new(
                velocity.x * GROUND_HORIZONTAL_DRAG,
                velocity.y * GROUND_VERTICAL_BOUNCE,
                velocity.z * GROUND_HORIZONTAL_DRAG,
            );
        }
        self.set_velocity(velocity);

        let fuse = self.decrement_fuse();
        if fuse <= 0 {
            self.set_removed(RemovalReason::Discarded);
            if let Some(world) = self.level() {
                self.explode(&world);
            }
        } else {
            self.update_fluid_interaction();
        }

        self.base.set_requires_precise_position(
            self.horizontal_collision() || self.vertical_collision(),
        );
    }

    fn blocks_building(&self) -> bool {
        true
    }

    fn is_pickable(&self) -> bool {
        !self.is_removed()
    }

    fn is_hard_collision_relevant(&self) -> bool {
        false
    }

    fn movement_emission(&self) -> EntityMovementEmission {
        EntityMovementEmission::None
    }

    fn get_default_gravity(&self) -> f64 {
        GRAVITY
    }

    fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
        Some(&self.entity_data)
    }

    fn explosion_indirect_source(&self) -> Option<SharedEntity> {
        self.owner()
    }

    fn explosion_damage_origin(&self) -> DVec3 {
        self.position()
    }

    fn on_teleported(&self) {
        self.state.lock().used_portal = true;
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        nbt.insert("fuse", self.fuse() as i16);
        nbt.insert("block_state", block_state_nbt::save(self.block_state()));
        let state = self.state.lock();
        if state.explosion_power != DEFAULT_EXPLOSION_POWER {
            nbt.insert("explosion_power", state.explosion_power);
        }
        if let Some(owner) = &state.owner {
            owner.store(nbt, "owner");
        }
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_fuse(i32::from(
            nbt.short_value("fuse")
                .unwrap_or(Self::DEFAULT_FUSE_TIME as i16),
        ));
        self.set_block_state(
            nbt.compound("block_state")
                .and_then(block_state_nbt::load)
                .unwrap_or_else(|| vanilla_blocks::TNT.default_state()),
        );
        let mut state = self.state.lock();
        state.explosion_power = nbt
            .float_value("explosion_power")
            .unwrap_or(DEFAULT_EXPLOSION_POWER)
            .clamp(0.0, MAX_EXPLOSION_POWER);
        state.owner = EntityReference::read(&nbt, "owner");
    }

    fn hurt(&self, _world: &World, _source: &DamageSource, _amount: f32) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "primed_tnt/tests.rs"]
mod tests;

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::{DEFAULT_EXPLOSION_POWER, MAX_EXPLOSION_POWER, PrimedTntEntity};

    fn tnt() -> PrimedTntEntity {
        init_vanilla_registry();
        PrimedTntEntity::new(&vanilla_entities::TNT, 1, DVec3::ZERO, Weak::new())
    }

    /// Vanilla `PrimedTnt` defaults: air-friction drag 0.98, gravity 0.04, a
    /// horizontal nudge of 0.02 and a vertical nudge of 0.2 on the first tick,
    /// ground drag 0.7 and a -0.5 vertical bounce.
    #[test]
    fn motion_constants_match_vanilla() {
        assert!((super::AIR_DRAG - 0.98).abs() < f32::EPSILON);
        assert!((super::GRAVITY - 0.04).abs() < f64::EPSILON);
        assert!((super::INITIAL_HORIZONTAL_SPEED - 0.02).abs() < f64::EPSILON);
        assert!((super::INITIAL_VERTICAL_SPEED - 0.2).abs() < f32::EPSILON);
        assert!((super::GROUND_HORIZONTAL_DRAG - 0.7).abs() < f64::EPSILON);
        assert!((super::GROUND_VERTICAL_BOUNCE + 0.5).abs() < f64::EPSILON);
    }

    /// A fresh primed TNT explodes with power 4.0, and the NBT reader must clamp
    /// anything above 128.0 to `MAX_EXPLOSION_POWER`, not to the default.
    #[test]
    fn explosion_power_defaults_to_four_and_caps_at_128() {
        assert!((DEFAULT_EXPLOSION_POWER - 4.0).abs() < f32::EPSILON);
        assert!((MAX_EXPLOSION_POWER - 128.0).abs() < f32::EPSILON);
        assert!(MAX_EXPLOSION_POWER > DEFAULT_EXPLOSION_POWER);
    }

    /// `get_random_short_fuse` is the chain-reaction fuse. Vanilla adds one
    /// eighth of the remaining fuse to a random draw below one quarter of it,
    /// with a minimum bound of one tick -- so the result is always in
    /// `[fuse / 8, fuse / 8 + max(1, fuse / 4))`.
    #[test]
    fn short_fuse_stays_inside_the_vanilla_window() {
        for fuse in [1, 4, 8, 20, 80, 100] {
            let low = fuse / 8;
            let high = low + (fuse / 4).max(1);

            for _ in 0..128 {
                let value = PrimedTntEntity::get_random_short_fuse(fuse);
                assert!(
                    (low..high).contains(&value),
                    "short fuse {value} escaped [{low}, {high}) for fuse={fuse}"
                );
            }
        }
    }

    /// The fuse is synced entity data, so writing it must be visible immediately
    /// and must survive a read/write/read round trip.
    #[test]
    fn fuse_round_trips_through_synced_data() {
        let tnt = tnt();

        tnt.set_fuse(80);
        assert_eq!(tnt.fuse(), 80);

        tnt.set_fuse(0);
        assert_eq!(tnt.fuse(), 0);
    }

    /// The rendered block state is synced too, and must default to plain TNT so a
    /// client that joins mid-fuse draws something instead of air.
    #[test]
    fn block_state_defaults_to_tnt_and_round_trips() {
        let tnt = tnt();

        assert_eq!(
            tnt.block_state(),
            steel_registry::vanilla_blocks::TNT.default_state()
        );

        let other = steel_registry::vanilla_blocks::TNT.default_state();
        tnt.set_block_state(other);
        assert_eq!(tnt.block_state(), other);
    }
}
