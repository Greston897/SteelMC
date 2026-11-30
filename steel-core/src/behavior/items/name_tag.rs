use crate::behavior::{InteractionResult, ItemBehavior};
use crate::entity::LivingEntity;
use crate::player::Player;
use steel_macros::item_behavior;
use steel_registry::data_components::vanilla_components::CUSTOM_NAME;
use steel_registry::item_stack::ItemStack;
use steel_utils::types::InteractionHand;

/// Vanilla name tag behavior.
#[item_behavior]
pub struct NameTagItem;

impl ItemBehavior for NameTagItem {
    fn interact_living_entity(
        &self,
        stack: &mut ItemStack,
        player: &Player,
        target: &dyn LivingEntity,
        _hand: InteractionHand,
    ) -> InteractionResult {
        if target.entity_type().can_serialize
            && let Some(component) = stack.get(CUSTOM_NAME)
        {
            if LivingEntity::is_alive(target) {
                target.set_custom_name(Some(component.clone()));
                if let Some(mob) = target.as_mob() {
                    mob.set_persistence_required();
                }
                stack.consume_one(player.has_infinite_materials());
            }
            InteractionResult::Success
        } else {
            InteractionResult::Pass
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;
    use steel_registry::{vanilla_entities, vanilla_items};
    use steel_utils::ChunkPos;
    use steel_utils::types::GameType;
    use text_components::TextComponent;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::{
        Entity, EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, spawn_entity,
    };
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn name_tag_renames_mobs_sets_persistence_and_ignores_unnamed_or_players() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("name_tag_behavior");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Namer", 52).build();
        player.restore_game_modes(GameType::Survival, None);
        player
            .abilities
            .lock()
            .update_for_game_mode(GameType::Survival);
        let other_player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Target", 53).build();

        let pig = spawn_entity(
            &fixture.world,
            EntitySpawnRequest {
                entity_type: &vanilla_entities::PIG,
                placement: EntitySpawnPlacement::Exact {
                    pos: DVec3::new(8.5, 64.0, 8.5),
                    y_rot: 0.0,
                    x_rot: 0.0,
                },
                reason: EntitySpawnReason::Command,
                finalize_spawn: false,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: false,
            },
        )
        .expect("pig spawns");
        let pig_living = pig.as_living_entity().expect("pig is living");
        let pig_mob = pig.as_mob().expect("pig is mob");

        // Unnamed name tag passes without consuming or renaming.
        let mut unnamed = ItemStack::new(&vanilla_items::NAME_TAG);
        assert_eq!(
            NameTagItem.interact_living_entity(
                &mut unnamed,
                &player,
                pig_living,
                InteractionHand::MainHand,
            ),
            InteractionResult::Pass
        );
        assert_eq!(unnamed.count(), 1);
        assert_eq!(Entity::custom_name(pig_living), None);
        assert!(!pig_mob.is_persistence_required());

        // Named tag cannot rename players (can_serialize == false).
        let mut named = ItemStack::with_count(&vanilla_items::NAME_TAG, 2);
        named.set(CUSTOM_NAME, Some(TextComponent::plain("Dinnerbone")));
        assert_eq!(
            NameTagItem.interact_living_entity(
                &mut named,
                &player,
                other_player.as_ref(),
                InteractionHand::MainHand,
            ),
            InteractionResult::Pass
        );
        assert_eq!(named.count(), 2);

        // Named tag renames pig, sets persistence, and consumes one tag in Survival.
        assert_eq!(
            NameTagItem.interact_living_entity(
                &mut named,
                &player,
                pig_living,
                InteractionHand::MainHand,
            ),
            InteractionResult::Success
        );
        assert_eq!(
            Entity::custom_name(pig_living),
            Some(TextComponent::plain("Dinnerbone"))
        );
        assert!(pig_mob.is_persistence_required());
        assert_eq!(named.count(), 1);
    }
}
