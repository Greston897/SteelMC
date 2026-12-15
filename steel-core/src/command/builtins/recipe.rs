//! Vanilla `/recipe` command.
//!
//! Grants or revokes recipe unlocks for players. Vanilla exposes `give`/`take`
//! with `*` for every recipe and a specific recipe key; Steel's
//! `ServerRecipeBook` already stores exactly that set and already knows how to
//! add every registered recipe, so the command only translates the two forms.

use std::sync::Arc;

use steel_utils::Identifier;
use text_components::TextComponent;

use super::super::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::player::Player;

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("recipe"), |_| command())
}

fn command() -> Builder {
    literal("recipe")
        .then(literal("give").then(targets_then(true)))
        .then(literal("take").then(targets_then(false)))
}

/// `give|take <targets> <recipe>`, where `<recipe>` is `*` or a recipe key.
fn targets_then(give: bool) -> Builder {
    argument("targets", SteelArgumentType::players())
        .then(literal("*").executes(move |context| apply(context, give, None)))
        .then(
            argument("recipe", SteelArgumentType::identifier())
                .executes(move |context| apply(context, give, Some(context.identifier("recipe")?))),
        )
}

fn apply(
    context: &SteelCommandContext<CommandSource>,
    give: bool,
    key: Option<&Identifier>,
) -> Result<i32, CommandSyntaxError> {
    let targets = context.players("targets")?;

    let mut changed = 0;
    for target in &targets {
        changed += if give {
            give_recipes(target, key)
        } else {
            take_recipes(target, key)
        };
    }

    let action = if give { "Unlocked" } else { "Locked" };
    let message = TextComponent::plain(format!("{action} {changed} recipe(s)"));
    context.source().send_success(&message, true);
    Ok(changed)
}

fn give_recipes(target: &Arc<Player>, key: Option<&Identifier>) -> i32 {
    let resources = target.data_resources();
    let (newly_unlocked, packet) = {
        let mut book = target.recipe_book.lock();
        let newly_unlocked: Vec<Identifier> = if let Some(key) = key {
            if book.add_in(&resources.recipes, key).is_some() {
                vec![key.clone()]
            } else {
                Vec::new()
            }
        } else {
            let before: rustc_hash::FxHashSet<Identifier> = book.keys().cloned().collect();
            book.add_all_registered_in(&resources.recipes);
            book.keys()
                .filter(|key| !before.contains(key))
                .cloned()
                .collect()
        };
        let packet = book.added_packet_in(&resources.recipes, &newly_unlocked);
        (newly_unlocked, packet)
    };
    if let Some(packet) = packet {
        target.send_packet(packet);
    }
    // Vanilla `ServerPlayer.awardRecipes` fires `recipe_unlocked` per new recipe.
    for key in &newly_unlocked {
        target.trigger_recipe_unlocked(key);
    }
    i32::try_from(newly_unlocked.len()).unwrap_or(i32::MAX)
}

fn take_recipes(target: &Arc<Player>, key: Option<&Identifier>) -> i32 {
    let (removed, count) = {
        let mut book = target.recipe_book.lock();
        if let Some(key) = key {
            match book.remove(key) {
                Some(index) => (vec![index], 1),
                None => (Vec::new(), 0),
            }
        } else {
            let removed = book.display_indices();
            let count = i32::try_from(removed.len()).unwrap_or(i32::MAX);
            book.clear();
            (removed, count)
        }
    };
    if !removed.is_empty() {
        target.send_packet(ServerRecipeBook::remove_packet(removed));
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_builds() {
        let _ = registration();
    }
}
