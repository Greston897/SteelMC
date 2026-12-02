//! Data-driven vanilla spawn-egg behavior.

use std::sync::Arc;

use steel_macros::item_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::components::EntityData;
use steel_registry::data_components::vanilla_components::ENTITY_DATA;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::{vanilla_game_events, vanilla_game_rules};
use steel_utils::types::Difficulty;
use steel_utils::{BlockPos, translations};
use text_components::TextComponent;

use crate::behavior::item_utils::get_player_pov_hit_result;
use crate::behavior::{
    BLOCK_BEHAVIORS, BlockCollisionContext, BlockStateBehaviorExt as _, ITEM_BEHAVIORS,
    InteractionResult, InventoryAccess, ItemBehavior, UseItemContext, UseOnContext,
};
use crate::entity::{
    EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, Mob, SharedEntity,
    add_spawned_entity, apply_implicit_item_stack_components, create_entity_instance, spawn_entity,
};
use crate::player::Player;
use crate::world::ClipFluid;
use crate::world::World;
use crate::world::game_event::GameEventContext;

/// Behavior for every data-driven `SpawnEggItem` registry entry.
#[item_behavior(class = "SpawnEggItem")]
pub struct SpawnEggItem;

impl SpawnEggItem {
    fn entity_type(stack: &ItemStack) -> Option<EntityTypeRef> {
        stack.get(ENTITY_DATA).map(EntityData::entity_type)
    }

    fn spawn_mob(
        world: &Arc<World>,
        player: &Player,
        inventory: &InventoryAccess,
        stack: &ItemStack,
        spawn_pos: BlockPos,
        try_move_down: bool,
        moved_up: bool,
    ) -> InteractionResult {
        let Some(entity_type) = Self::entity_type(stack) else {
            return InteractionResult::Fail;
        };

        let request = EntitySpawnRequest {
            entity_type,
            placement: EntitySpawnPlacement::Block {
                pos: spawn_pos,
                try_move_down,
                moved_up,
            },
            reason: EntitySpawnReason::SpawnItemUse,
            finalize_spawn: true,
            play_ambient_sound: true,
            item_stack: Some(stack),
            user_is_operator: player.is_operator(),
        };
        if spawn_entity(world, request).is_err() {
            return InteractionResult::Fail;
        }

        inventory.with_item(|item| item.consume_one(player.has_infinite_materials()));
        world.game_event(
            &vanilla_game_events::ENTITY_PLACE,
            spawn_pos,
            &GameEventContext::new(Some(player), None),
        );
        InteractionResult::Success
    }

    /// Runs the interaction before normal mob handling.
    pub(crate) fn interact_with_mob<M: Mob + ?Sized>(
        stack: &mut ItemStack,
        player: &Player,
        parent: &M,
    ) -> InteractionResult {
        if ITEM_BEHAVIORS
            .get_behavior(stack.item())
            .as_spawn_egg()
            .is_none()
        {
            return InteractionResult::Pass;
        }
        if Self::spawn_offspring(stack, parent).is_none() {
            return InteractionResult::Pass;
        }
        stack.consume_one(player.has_infinite_materials());
        InteractionResult::SuccessServer
    }

    fn spawn_offspring<M: Mob + ?Sized>(stack: &ItemStack, parent: &M) -> Option<SharedEntity> {
        let entity_type = Self::entity_type(stack)?;
        if entity_type != parent.entity_type() {
            return None;
        }

        let world = parent.level()?;
        if world.difficulty() == Difficulty::Peaceful && !entity_type.allowed_in_peaceful {
            return None;
        }
        let offspring = if let Some(ageable) = parent.as_ageable_mob() {
            ageable.get_breed_offspring(&world, ageable)?
        } else {
            match create_entity_instance(&world, entity_type, parent.position()) {
                Ok(offspring) => offspring,
                Err(error) => {
                    log::warn!(
                        "Failed to create spawn-egg offspring {} at {:?}: {error:?}",
                        entity_type.key,
                        parent.position()
                    );
                    return None;
                }
            }
        };

        let mob = offspring.as_mob()?;
        mob.set_baby(true);
        if !mob.is_baby() {
            return None;
        }

        offspring.base().set_position_local(parent.position());
        offspring.set_rotation((0.0, 0.0));
        offspring.set_old_position_to_current();
        offspring.base().set_old_rotation_to_current();
        apply_implicit_item_stack_components(&offspring, stack);
        add_spawned_entity(&world, Arc::clone(&offspring)).ok()?;
        Some(offspring)
    }
}

impl ItemBehavior for SpawnEggItem {
    fn as_spawn_egg(&self) -> Option<&SpawnEggItem> {
        Some(self)
    }

    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        let stack = context.inv.with_item(|item| item.clone());
        let Some(entity_type) = Self::entity_type(&stack) else {
            return InteractionResult::Fail;
        };
        if context.world.difficulty() == Difficulty::Peaceful && !entity_type.allowed_in_peaceful {
            return InteractionResult::Fail;
        }

        let clicked_pos = context.hit_result.block_pos;
        let clicked_state = context.world.get_block_state(clicked_pos);
        if let Some(block_entity) = context.world.get_block_entity(clicked_pos)
            && let Some(spawner) = block_entity.as_spawner()
        {
            if !context
                .world
                .get_game_rule(&vanilla_game_rules::SPAWNER_BLOCKS_WORK)
            {
                context.player.send_message(&TextComponent::translated(
                    translations::ADV_MODE_NOT_ENABLED_SPAWNER.msg(),
                ));
                return InteractionResult::Fail;
            }

            if context.player.is_operator()
                && let Some(entity_data) = stack.get(ENTITY_DATA)
            {
                spawner.set_entity_data(entity_data);
            } else {
                spawner.set_entity_id(entity_type);
            }
            let has_infinite_materials = context.player.has_infinite_materials();
            context
                .inv
                .with_item(|item| item.consume_one(has_infinite_materials));
            context.world.game_event(
                &vanilla_game_events::BLOCK_CHANGE,
                clicked_pos,
                &GameEventContext::new(Some(context.player.as_ref()), None),
            );
            return InteractionResult::Success;
        }

        let clicked_face = context.hit_result.direction;
        let shape = BLOCK_BEHAVIORS
            .get_behavior(clicked_state.get_block())
            .get_collision_shape(
                clicked_state,
                context.world.as_ref(),
                clicked_pos,
                BlockCollisionContext::empty(),
            );
        let spawn_pos = if shape.is_empty() {
            clicked_pos
        } else {
            clicked_face.relative(clicked_pos)
        };

        Self::spawn_mob(
            context.world,
            context.player,
            &context.inv,
            &stack,
            spawn_pos,
            true,
            spawn_pos != clicked_pos && clicked_face == steel_utils::Direction::Up,
        )
    }

    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let hit_result =
            get_player_pov_hit_result(context.world, context.player, ClipFluid::SourceOnly);
        if hit_result.miss {
            return InteractionResult::Pass;
        }

        let stack = context.inv.with_item(|item| item.clone());
        let Some(entity_type) = Self::entity_type(&stack) else {
            return InteractionResult::Fail;
        };
        if context.world.difficulty() == Difficulty::Peaceful && !entity_type.allowed_in_peaceful {
            return InteractionResult::Fail;
        }

        let pos = hit_result.block_pos;
        let state = context.world.get_block_state(pos);
        if !state.is_liquid_block() {
            return InteractionResult::Pass;
        }
        if !context.world.may_interact(context.player, pos)
            || !context
                .player
                .may_use_item_at(pos, hit_result.direction, &stack)
        {
            return InteractionResult::Fail;
        }

        let result = Self::spawn_mob(
            context.world,
            context.player,
            &context.inv,
            &stack,
            pos,
            false,
            false,
        );
        if result == InteractionResult::Success {
            context
                .player
                .award_stat(&vanilla_stat_types::ITEM_USED, stack.item());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use glam::DVec3;
    use steel_registry::{vanilla_blocks, vanilla_entities, vanilla_items};
    use steel_utils::types::{GameType, InteractionHand, UpdateFlags};
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::bootstrap::init_globals;
    use crate::entity::Entity;
    use crate::player::game_mode::use_item;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn water_spawn_egg_enforces_peaceful_difficulty() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("spawn_egg_water_peaceful");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let water_pos = BlockPos::new(8, 65, 10);
        assert!(fixture.world.set_block(
            water_pos,
            vanilla_blocks::WATER.default_state(),
            UpdateFlags::UPDATE_ALL,
        ));

        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Spawner", 45).build();
        player.base().set_position_local(DVec3::new(8.5, 64.0, 8.5));
        player.set_rotation((0.0, 0.0));
        player.restore_game_modes(GameType::Survival, None);
        player
            .abilities
            .lock()
            .update_for_game_mode(GameType::Survival);
        let search = player.bounding_box().inflate(6.0);

        // Peaceful blocks hostile water spawn eggs (Guardian) and does not consume the item.
        fixture.world.set_difficulty(Difficulty::Peaceful);
        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::GUARDIAN_SPAWN_EGG));
        assert_eq!(
            use_item(&player, &fixture.world, InteractionHand::MainHand),
            InteractionResult::Fail
        );
        assert!(
            player
                .inventory
                .lock()
                .get_selected_item()
                .is(&vanilla_items::GUARDIAN_SPAWN_EGG)
        );
        assert_eq!(
            fixture
                .world
                .get_entities_in_aabb_matching(&search, |e| {
                    e.entity_type() == &vanilla_entities::GUARDIAN
                })
                .len(),
            0
        );

        // Peaceful still allows passive water spawn eggs (Cod).
        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::COD_SPAWN_EGG));
        assert_eq!(
            use_item(&player, &fixture.world, InteractionHand::MainHand),
            InteractionResult::Success
        );
        assert_eq!(
            fixture
                .world
                .get_entities_in_aabb_matching(&search, |e| {
                    e.entity_type() == &vanilla_entities::COD
                })
                .len(),
            1
        );

        // Switching to Normal allows hostile water spawn eggs.
        fixture.world.set_difficulty(Difficulty::Normal);
        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::GUARDIAN_SPAWN_EGG));
        assert_eq!(
            use_item(&player, &fixture.world, InteractionHand::MainHand),
            InteractionResult::Success
        );
        assert_eq!(
            fixture
                .world
                .get_entities_in_aabb_matching(&search, |e| {
                    e.entity_type() == &vanilla_entities::GUARDIAN
                })
                .len(),
            1
        );
    }

    #[test]
    fn mob_offspring_spawn_egg_enforces_peaceful_difficulty() {
        init_globals();
        init_behaviors();
        let fixture = fresh_test_world("spawn_egg_offspring_peaceful");
        insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));

        let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Spawner", 46).build();
        fixture.world.set_difficulty(Difficulty::Normal);
        let zombie = spawn_entity(
            &fixture.world,
            EntitySpawnRequest {
                entity_type: &vanilla_entities::ZOMBIE,
                placement: EntitySpawnPlacement::Block {
                    pos: BlockPos::new(8, 64, 9),
                    try_move_down: false,
                    moved_up: false,
                },
                reason: EntitySpawnReason::Command,
                finalize_spawn: false,
                play_ambient_sound: false,
                item_stack: None,
                user_is_operator: false,
            },
        )
        .expect("zombie spawns in Normal");
        let zombie_mob = zombie.as_mob().expect("zombie is Mob");

        fixture.world.set_difficulty(Difficulty::Peaceful);
        let mut zombie_egg = ItemStack::new(&vanilla_items::ZOMBIE_SPAWN_EGG);
        assert_eq!(
            SpawnEggItem::interact_with_mob(&mut zombie_egg, &player, zombie_mob),
            InteractionResult::Pass
        );
        assert_eq!(zombie_egg.count(), 1);
    }
}
