//! `knowledge_book` item behavior.
//!
//! Vanilla `KnowledgeBookItem.use` awards the recipes in its `minecraft:recipes`
//! component and consumes one book. Unknown recipes are skipped silently.

use steel_macros::item_behavior;
use steel_registry::data_components::vanilla_components::RECIPES;
use steel_registry::stat::vanilla_stat_types;

use crate::behavior::context::{InteractionResult, UseItemContext};
use crate::behavior::item::ItemBehavior;
use crate::player::player_inventory::Prediction;

/// Behavior for the `knowledge_book` item (`KnowledgeBookItem`).
#[item_behavior(class = "KnowledgeBookItem")]
pub struct KnowledgeBookItem;

impl ItemBehavior for KnowledgeBookItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let keys = context
            .inv
            .with_item(|item| item.get(RECIPES).map(|recipes| recipes.keys().to_vec()));
        let Some(keys) = keys else {
            // Vanilla returns early without a result when the component is
            // missing, which leaves the book untouched.
            return InteractionResult::Pass;
        };

        let known: Vec<_> = keys
            .iter()
            .filter(|key| {
                context
                    .player
                    .data_resources()
                    .recipes
                    .by_key(key)
                    .is_some()
            })
            .cloned()
            .collect();
        let _ = context.player.award_recipes(&known);

        let has_infinite_materials = context.player.has_infinite_materials();
        context.inv.with_item(|item| {
            context
                .player
                .award_stat(&vanilla_stat_types::ITEM_USED, item.item());
            item.consume_one(has_infinite_materials);
        });
        InteractionResult::Success
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::data_components::Recipes;
    use steel_registry::data_components::vanilla_components::RECIPES;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{init_vanilla_registry, vanilla_items};
    use steel_utils::Identifier;

    use super::*;

    #[test]
    fn knowledge_book_component_keeps_its_keys() {
        init_vanilla_registry();
        let stack = ItemStack::new(&vanilla_items::KNOWLEDGE_BOOK);
        assert_eq!(
            stack.get(RECIPES),
            Some(&Recipes::empty()),
            "a plain knowledge book carries an empty recipe list"
        );
        let recipes = Recipes::new(vec![Identifier::vanilla_static("stick")]);
        assert_eq!(recipes.keys().len(), 1, "the recipe list round-trips");
        assert_eq!(recipes.keys()[0].path.as_ref(), "stick");
    }
}
