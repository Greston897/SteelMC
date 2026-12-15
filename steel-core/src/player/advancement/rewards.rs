//! use to manage rewards

use crate::entity::{Entity, entity_loot_ref, living_loot_equipment};
use crate::player::Player;
use std::sync::Arc;
use steel_registry::advancement::Advancement;
use steel_registry::advancement::AdvancementRewards;
use steel_registry::loot_table::LootContext;

/// Grants experience and loot rewards but recipes and functions are not handled yet
pub fn grant_reward(player: &Player, reward: &AdvancementRewards, advancement: &Advancement) {
    player.give_experience_points(reward.experience);

    let resources = player.data_resources();
    let position = player.position();
    let equipment = living_loot_equipment(player);
    let mut rng = rand::rng();
    let mut ctx = LootContext::new(&mut rng)
        .with_this_entity(entity_loot_ref(player, Some(&equipment)))
        .with_origin(position.x, position.y, position.z)
        .with_loot_tables(Arc::clone(&resources.loot_tables))
        .with_recipes(Arc::clone(&resources.recipes));

    let mut changes = false;
    for loot_table in &reward.loots {
        for mut item in loot_table.get_random_items(&mut ctx) {
            if player.add_item_with_sound(&mut item) {
                changes = true;
                continue;
            }
            if let Some(drop) = player.spawn_dropped_item(item, false, false) {
                drop.set_no_pickup_delay();
                drop.set_owner(Some(player.gameprofile.id()));
            }
        }
    }

    if changes {
        player.broadcast_inventory_changes();
    }

    // Vanilla `AdvancementRewards.grant`: unlocked recipes go into the player's
    // recipe book. Functions still have no runtime, so they are skipped.
    let recipes: Vec<steel_utils::Identifier> = advancement
        .rewards()
        .recipes
        .iter()
        .map(|recipe| recipe.key().clone())
        .collect();
    if !recipes.is_empty() {
        let mut book = player.recipe_book.lock();
        for key in recipes {
            book.add_in(&resources.recipes, &key);
        }
    }
}
