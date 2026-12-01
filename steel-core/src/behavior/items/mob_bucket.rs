//! Vanilla `MobBucketItem` (7 items: `cod_bucket`, `salmon_bucket`,
//! `tropical_fish_bucket`, `pufferfish_bucket`, `axolotl_bucket`,
//! `sulfur_cube_bucket`, `tadpole_bucket`).
//!
//! Vanilla generates all seven from `MobBucketItem(entityType, fluid,
//! emptySound, properties)`, which extends `BucketItem`: using the bucket
//! places its water at the targeted block (including waterlogging and Nether
//! evaporation), releases the stored mob with its `minecraft:bucket_entity_data`
//! and `minecraft:custom_name`, plays the mob-specific empty sound, and returns
//! an empty [`vanilla_items::BUCKET`] in survival (or keeps the stack in
//! creative).

use std::sync::Arc;

use glam::DVec3;
use steel_macros::item_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::{
    sound_events, vanilla_entities, vanilla_fluids, vanilla_game_events, vanilla_items,
};

use super::bucket::{filled_bucket_success_stack, place_fluid_from_bucket};
use crate::behavior::item_utils::create_filled_result;
use crate::behavior::{InteractionResult, ItemBehavior, UseItemContext};
use crate::entity::bucketable;
use crate::entity::{ENTITIES, Entity as _, next_entity_id};
use crate::world::game_event::GameEventContext;

/// Vanilla `MobBucketItem`.
#[item_behavior(class = "MobBucketItem")]
pub struct MobBucketItem;

impl MobBucketItem {
    /// Maps a mob bucket item to the entity it carries.
    #[must_use]
    pub fn entity_type_for_item(stack: &ItemStack) -> Option<EntityTypeRef> {
        if stack.is(&vanilla_items::COD_BUCKET) {
            Some(&vanilla_entities::COD)
        } else if stack.is(&vanilla_items::SALMON_BUCKET) {
            Some(&vanilla_entities::SALMON)
        } else if stack.is(&vanilla_items::TROPICAL_FISH_BUCKET) {
            Some(&vanilla_entities::TROPICAL_FISH)
        } else if stack.is(&vanilla_items::PUFFERFISH_BUCKET) {
            Some(&vanilla_entities::PUFFERFISH)
        } else if stack.is(&vanilla_items::AXOLOTL_BUCKET) {
            Some(&vanilla_entities::AXOLOTL)
        } else if stack.is(&vanilla_items::TADPOLE_BUCKET) {
            Some(&vanilla_entities::TADPOLE)
        } else if stack.is(&vanilla_items::SULFUR_CUBE_BUCKET) {
            Some(&vanilla_entities::SULFUR_CUBE)
        } else {
            None
        }
    }

    /// Maps a mob bucket item to its vanilla release sound.
    #[must_use]
    pub fn empty_sound_for_item(stack: &ItemStack) -> SoundEventRef {
        if stack.is(&vanilla_items::AXOLOTL_BUCKET) {
            &sound_events::ITEM_BUCKET_EMPTY_AXOLOTL
        } else if stack.is(&vanilla_items::TADPOLE_BUCKET) {
            &sound_events::ITEM_BUCKET_EMPTY_TADPOLE
        } else if stack.is(&vanilla_items::SULFUR_CUBE_BUCKET) {
            &sound_events::ITEM_BUCKET_EMPTY_SULFUR_CUBE
        } else {
            &sound_events::ITEM_BUCKET_EMPTY_FISH
        }
    }
}

impl ItemBehavior for MobBucketItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let held = context.inv.with_item(|stack: &mut ItemStack| stack.clone());
        let Some(entity_type) = Self::entity_type_for_item(&held) else {
            return InteractionResult::Pass;
        };

        let placed_pos = match place_fluid_from_bucket(
            &vanilla_fluids::WATER,
            context,
            Some(Self::empty_sound_for_item(&held)),
        ) {
            Ok(pos) => pos,
            Err(result) => return result,
        };

        let position = DVec3::new(
            f64::from(placed_pos.x()) + 0.5,
            f64::from(placed_pos.y()),
            f64::from(placed_pos.z()) + 0.5,
        );

        let Some(entity) = ENTITIES.create(
            entity_type,
            next_entity_id(),
            position,
            Arc::downgrade(context.world),
        ) else {
            log::warn!("Failed to create bucketed entity {}", entity_type.key);
            return InteractionResult::Fail;
        };
        entity.set_rotation((context.player.rotation().0, 0.0));
        // Vanilla `MobBucketItem.spawn`: restore saved bucket NBT and custom name.
        bucketable::release_from_bucket(entity.as_ref(), &held);

        if let Err(error) = context.world.try_add_entity(entity) {
            log::warn!("Failed to add bucketed entity {}: {error}", entity_type.key);
            return InteractionResult::Fail;
        }

        context.world.game_event(
            &vanilla_game_events::ENTITY_PLACE,
            placed_pos,
            &GameEventContext::new(
                Some(context.player.as_ref()),
                Some(context.world.get_block_state(placed_pos.below())),
            ),
        );
        context
            .player
            .award_stat(&vanilla_stat_types::ITEM_USED, held.item());

        let result_stack = filled_bucket_success_stack(context);
        create_filled_result(context, result_stack, true);

        InteractionResult::Success
    }
}
