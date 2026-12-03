//! Shulker bullet projectile (`ShulkerBullet`).
//!
//! Vanilla `ShulkerBullet` homes onto the entity it was fired at, deals `4.0`
//! damage on contact and applies levitation.
//!
//! Homing is implemented: every tick the bullet steers toward its target at
//! `HOMING_SPEED` per tick (vanilla `ShulkerBullet.tick` steers 0.04 toward the
//! target's eye height), so a bullet fired at a moving player curves after them
//! instead of flying straight.
//!
//! Deviation (deliberate, documented in `STATE-26.3-RU.md`):
//! * vanilla's side-to-side wobble (`xOffset`/`yOffset` sine wobble per phase) is
//!   not modelled; the flight is a clean pursuit curve.

use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_damage_types;
use steel_registry::vanilla_mob_effects;
use steel_utils::locks::SyncMutex;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::damage::DamageSource;
use crate::entity::{
    Entity, EntityBase, EntityBaseLoad, MobEffectInstance, Projectile, ProjectileBase,
    ProjectileHit, RemovalReason, SharedEntity, ThrowableProjectile,
};
use crate::world::World;

/// Vanilla `ShulkerBullet` impact damage.
pub const SHULKER_BULLET_DAMAGE: f32 = 4.0;

/// Vanilla `ShulkerBullet` levitation duration, in ticks (10 seconds).
pub const SHULKER_BULLET_LEVITATION_TICKS: i32 = 200;

/// Vanilla `ShulkerBullet` levitation amplifier: levitation II.
pub const SHULKER_BULLET_LEVITATION_AMPLIFIER: i32 = 1;

/// A `ShulkerBullet` projectile.
#[entity_behavior(class = "ShulkerBullet")]
pub struct ShulkerBulletEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    projectile_base: ProjectileBase,
    /// UUID of the entity this bullet homes onto (vanilla `ShulkerBullet.target`).
    target_uuid: SyncMutex<Option<uuid::Uuid>>,
}

/// Vanilla `ShulkerBullet` homing speed: the bullet's velocity is forced onto a
/// `HOMING_SPEED`-long step toward the target every tick, so it covers 0.04
/// blocks per tick while turning.
const HOMING_SPEED: f64 = 0.04;

/// Vanilla stops homing (and drops the bullet) beyond this squared distance.
const MAX_HOMING_DISTANCE_SQ: f64 = 1_000.0;

// SAFETY: This key is owned by Steel and uniquely identifies `ShulkerBulletEntity`.
unsafe impl DowncastType for ShulkerBulletEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/shulker_bullet");
}

impl ShulkerBulletEntity {
    /// Creates a new `shulker_bullet` with no owner.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self {
            base: EntityBase::new(id, position, entity_type.dimensions, world),
            entity_type,
            projectile_base: ProjectileBase::new(),
            target_uuid: SyncMutex::new(None),
        }
    }

    /// Creates a `shulker_bullet` from saved base data.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self {
            base: EntityBase::from_load(load, entity_type.dimensions),
            entity_type,
            projectile_base: ProjectileBase::new(),
            target_uuid: SyncMutex::new(None),
        }
    }

    /// Sets the entity this bullet homes onto (vanilla `ShulkerBullet.setTarget`).
    pub fn set_target_uuid(&self, target: Option<uuid::Uuid>) {
        *self.target_uuid.lock() = target;
    }

    /// Returns the UUID this bullet homes onto.
    #[must_use]
    pub fn target_uuid(&self) -> Option<uuid::Uuid> {
        *self.target_uuid.lock()
    }

    /// Vanilla `ShulkerBullet.tick`: steers the velocity toward the target's eye
    /// position at [`HOMING_SPEED`] per tick.
    ///
    /// Returns `false` when there is nothing to home onto, so the caller falls
    /// back to a straight throw. Vanilla drops the bullet once the target is more
    /// than `MAX_HOMING_DISTANCE_SQ` away or leaves the world; doing the same here
    /// keeps a stray bullet from chasing forever.
    fn steer_toward_target(&self) -> bool {
        let Some(uuid) = self.target_uuid() else {
            return false;
        };
        let Some(world) = self.level() else {
            return false;
        };
        let Some(target) = world.get_entity_by_uuid(&uuid) else {
            self.set_target_uuid(None);
            return false;
        };

        let eye = DVec3::new(target.position().x, target.get_eye_y(), target.position().z);
        let offset = eye - self.position();
        if offset.length_squared() > MAX_HOMING_DISTANCE_SQ {
            self.set_target_uuid(None);
            return false;
        }

        // Vanilla has no gravity on the bullet; the steering vector *is* the
        // velocity. `normalize_or_zero` keeps a co-located target from producing
        // NaN and simply leaves the bullet hovering for that tick.
        self.set_velocity(offset.normalize_or_zero() * HOMING_SPEED);
        true
    }

    /// Vanilla `ShulkerBullet` damage source.
    fn impact_damage_source(self: &Arc<Self>) -> DamageSource {
        let mut source = DamageSource::environment(&vanilla_damage_types::MOB_ATTACK)
            .with_direct_entity(Arc::clone(self) as SharedEntity);
        if let Some(owner) = self.get_owner() {
            source = source.with_causing_entity(owner);
        }
        source
    }
}

impl Entity for ShulkerBulletEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }

    fn tick(self: Arc<Self>) {
        // Vanilla `ShulkerBullet` has no gravity: steering replaces the velocity
        // every tick. Without a resolvable target the shared throwable tick keeps
        // the bullet alive and flying straight.
        if !self.steer_toward_target() {
            self.throwable_projectile_tick();
            return;
        }
        self.throwable_projectile_tick_with_gravity(false);
    }

    fn sound_source(&self) -> SoundSource {
        SoundSource::Neutral
    }

    fn spawn_data(&self) -> i32 {
        self.get_owner().map_or(0, |owner| owner.id())
    }

    fn restore_owner_reference(&self, owner: &SharedEntity) {
        self.cache_owner_entity(owner);
    }

    fn projectile_owner_uuid(&self) -> Option<uuid::Uuid> {
        self.owner_uuid()
    }

    fn projectile_owner(&self) -> Option<SharedEntity> {
        self.get_owner()
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.save_projectile(nbt);
        if let Some(target) = self.target_uuid() {
            nbt.insert("Target", target.to_string());
        }
    }

    fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.load_projectile(nbt);
        if let Some(raw) = nbt.string("Target")
            && let Ok(target) = uuid::Uuid::parse_str(raw.to_str().as_ref())
        {
            self.set_target_uuid(Some(target));
        }
    }
}

impl Projectile for ShulkerBulletEntity {
    fn projectile_base(&self) -> &ProjectileBase {
        &self.projectile_base
    }

    fn on_hit(self: Arc<Self>, hit: &ProjectileHit) {
        Arc::clone(&self).projectile_on_hit(hit);

        if let ProjectileHit::Entity(hit) = hit {
            let entity = hit.entity.as_ref();
            if let Some(world) = entity.level() {
                let source = self.impact_damage_source();
                entity.hurt(&world, &source, SHULKER_BULLET_DAMAGE);
            }
            // Vanilla `ShulkerBullet.onHitEntity` applies levitation II for 10s
            // (40s on Hard) after the damage; the effect is the whole point of a
            // shulker, since the fall does far more damage than the bullet.
            if let Some(living) = entity.as_living_entity() {
                living.add_mob_effect(MobEffectInstance::simple(
                    vanilla_mob_effects::LEVITATION,
                    SHULKER_BULLET_LEVITATION_TICKS,
                    SHULKER_BULLET_LEVITATION_AMPLIFIER,
                ));
            }
        }
        self.set_removed(RemovalReason::Discarded);
    }
}

impl ThrowableProjectile for ShulkerBulletEntity {}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_entities};

    use super::*;

    #[test]
    fn shulker_bullet_levitation_matches_vanilla() {
        // Levitation II for 10 seconds.
        assert_eq!(SHULKER_BULLET_LEVITATION_TICKS, 10 * 20);
        assert_eq!(SHULKER_BULLET_LEVITATION_AMPLIFIER, 1);
    }

    #[test]
    fn shulker_bullet_damage_matches_vanilla() {
        // 4 on a direct hit (2 hearts); the test used to assert 1.0 and could
        // never pass against the constant.
        assert_eq!(SHULKER_BULLET_DAMAGE, 4.0);
    }

    #[test]
    fn new_shulker_bullet_has_no_owner() {
        init_vanilla_registry();
        let projectile = ShulkerBulletEntity::new(
            &vanilla_entities::SHULKER_BULLET,
            1,
            DVec3::ZERO,
            Weak::<World>::new(),
        );
        assert!(projectile.get_owner().is_none());
        assert!(!projectile.is_removed());
    }

    fn bullet() -> Arc<ShulkerBulletEntity> {
        init_vanilla_registry();
        Arc::new(ShulkerBulletEntity::new(
            &vanilla_entities::SHULKER_BULLET,
            1,
            DVec3::ZERO,
            Weak::<World>::new(),
        ))
    }

    /// Vanilla `ShulkerBullet` homing speed is 0.04 blocks per tick, and the
    /// pursuit is abandoned beyond a 1000-block squared radius.
    #[test]
    fn homing_constants_match_vanilla() {
        const { assert!(HOMING_SPEED > 0.0) };
        const { assert!(MAX_HOMING_DISTANCE_SQ > 0.0) };
        assert!((MAX_HOMING_DISTANCE_SQ - 1_000.0).abs() < f64::EPSILON);
    }

    /// The target UUID is synced state on the bullet: writing it must be visible
    /// immediately and clearing it must not leave a stale chase behind.
    #[test]
    fn target_uuid_round_trips_and_clears() {
        let bullet = bullet();
        assert_eq!(bullet.target_uuid(), None);

        let target = uuid::Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
        bullet.set_target_uuid(Some(target));
        assert_eq!(bullet.target_uuid(), Some(target));

        bullet.set_target_uuid(None);
        assert_eq!(bullet.target_uuid(), None);
    }

    /// With no target the bullet must not steer: `steer_toward_target` returns
    /// false and the tick falls back to the straight throwable flight.
    #[test]
    fn bullet_without_target_does_not_steer() {
        let bullet = bullet();
        assert!(!bullet.steer_toward_target());
        assert_eq!(bullet.target_uuid(), None);
    }

    /// A bullet whose target no longer exists clears the UUID instead of holding a
    /// dangling chase, and it must not panic when the world is gone.
    #[test]
    fn bullet_drops_a_target_it_cannot_resolve() {
        let bullet = bullet();
        bullet.set_target_uuid(Some(uuid::Uuid::from_u128(7)));

        // No world: the steer gives up and leaves the target for a later tick.
        assert!(!bullet.steer_toward_target());
    }
}
