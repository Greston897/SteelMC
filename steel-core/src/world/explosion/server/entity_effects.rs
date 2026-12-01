//! Entity damage, knockback, and post-explosion callbacks.

use glam::DVec3;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::{REGISTRY, TaggedRegistryExt as _, vanilla_attributes};
use steel_utils::types::GameType;
use steel_utils::{BlockPos, Downcast, Identifier, WorldAabb};

use crate::behavior::BlockCollisionContext;
use crate::entity::Entity;
use crate::entity::entities::{
    ExperienceOrbEntity, FallingBlockEntity, ItemEntity, PrimedTntEntity,
};
use crate::world::explosion::ExplosionDamageCalculator as _;
use crate::world::raycast::ExplosionExposureRaycast;

use super::ServerExplosion;
use super::exposure::EntityExplosionExposure;

const MIN_DAMAGE_RADIUS: f32 = 1.0e-5;
const DAMAGE_RADIUS_SCALE: f32 = 2.0;
const ENTITY_QUERY_PADDING: f64 = 1.0;
const NORMALIZE_EPSILON: f64 = 1.0e-5_f32 as f64;

/// Returns whether an explosion target is a built-in Steel entity whose
/// `ignore_explosion`, `hurt`, `push_impulse`, and `on_explosion_hit`
/// implementations are guaranteed not to mutate world blocks.
fn is_inert_explosion_target(entity: &dyn Entity) -> bool {
    if Downcast::downcast_ref::<PrimedTntEntity>(entity).is_some()
        || Downcast::downcast_ref::<ExperienceOrbEntity>(entity).is_some()
        || Downcast::downcast_ref::<FallingBlockEntity>(entity).is_some()
    {
        return true;
    }
    if let Some(item_entity) = Downcast::downcast_ref::<ItemEntity>(entity) {
        return item_entity.item_ref().key.namespace == Identifier::VANILLA_NAMESPACE;
    }
    false
}

impl ServerExplosion<'_> {
    pub(super) fn hurt_entities(&mut self) {
        if self.radius < MIN_DAMAGE_RADIUS {
            return;
        }

        let double_radius = f64::from(self.radius * DAMAGE_RADIUS_SCALE);
        let bounds = WorldAabb::from_min_max(
            DVec3::new(
                (self.center.x - double_radius - ENTITY_QUERY_PADDING).floor(),
                (self.center.y - double_radius - ENTITY_QUERY_PADDING).floor(),
                (self.center.z - double_radius - ENTITY_QUERY_PADDING).floor(),
            ),
            DVec3::new(
                (self.center.x + double_radius + ENTITY_QUERY_PADDING).floor(),
                (self.center.y + double_radius + ENTITY_QUERY_PADDING).floor(),
                (self.center.z + double_radius + ENTITY_QUERY_PADDING).floor(),
            ),
        );
        let source_id = self.source.as_ref().map(|source| source.id());
        let entities = self.world.get_entities_in_aabb_matching(&bounds, |entity| {
            source_id != Some(entity.id()) && !entity.is_spectator()
        });
        let builtin_entity_effects = self.damage_calculator.has_builtin_entity_effects();
        let mut exposure_raycast =
            ExplosionExposureRaycast::new(self.world.as_ref(), BlockCollisionContext::empty());
        exposure_raycast.configure_clear_grid(
            BlockPos::from(bounds.min_corner()),
            BlockPos::from(bounds.max_corner()),
        );
        // The freshly constructed cache is valid until a non-inert entity callback runs.
        let mut cache_valid = true;

        for entity in entities {
            if entity.ignore_explosion(self) {
                continue;
            }
            let distance = entity.position().distance(self.center) / double_radius;
            if distance > 1.0 {
                continue;
            }

            let inert_entity = builtin_entity_effects && is_inert_explosion_target(entity.as_ref());
            if !cache_valid {
                exposure_raycast.clear();
                cache_valid = true;
            }
            if !inert_entity {
                cache_valid = false;
            }

            let delta = entity.explosion_damage_origin() - self.center;
            let delta_length = delta.length();
            let direction = if delta_length < NORMALIZE_EPSILON {
                DVec3::ZERO
            } else {
                delta / delta_length
            };
            let should_damage = self
                .damage_calculator
                .should_damage_entity(self, entity.as_ref());
            let knockback_multiplier = self.damage_calculator.knockback_multiplier(entity.as_ref());
            let exposure = if !should_damage && knockback_multiplier == 0.0 {
                0.0
            } else {
                EntityExplosionExposure::capture(entity.as_ref())
                    .calculate_cached_with(&mut exposure_raycast, self.center)
            };

            if should_damage {
                let amount =
                    self.damage_calculator
                        .entity_damage_amount(self, entity.as_ref(), exposure);
                entity.hurt(self.world, &self.damage_source, amount);
            }

            let knockback_resistance = entity.as_living_entity().map_or(0.0, |living| {
                living
                    .attributes()
                    .lock()
                    .required_value(vanilla_attributes::EXPLOSION_KNOCKBACK_RESISTANCE)
            });
            let knockback_power = (1.0 - distance)
                * f64::from(exposure)
                * f64::from(knockback_multiplier)
                * (1.0 - knockback_resistance);
            let knockback = direction * knockback_power;
            entity.push_impulse(knockback);

            if let Some(projectile) = entity.as_projectile() {
                if REGISTRY.entity_types.is_in_tag(
                    entity.entity_type(),
                    &EntityTypeTag::REDIRECTABLE_PROJECTILE,
                ) {
                    projectile.set_owner_entity(self.damage_source.causing_entity());
                }
            } else if let Some(player) = entity.as_player()
                && !player.is_spectator()
                && (player.game_mode() != GameType::Creative || !player.abilities.lock().flying)
            {
                self.hit_players.insert(player.id(), knockback);
            }

            entity.on_explosion_hit(self.source.as_deref());
        }
    }
}
