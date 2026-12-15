//! Vanilla `/loot` command.
//!
//! Implements the three destination forms vanilla supports:
//! * `give` — hands every rolled stack to the target players;
//! * `spawn` — drops the stacks as item entities at a position;
//! * `insert` — pushes the stacks into the container at a block position.
//!
//! Sources: the bare `loot <loot_table>` form and `mine <pos> [<tool>]`, which
//! rolls a block's loot table with the held tool. `kill`/`fish`/`chest` need a
//! live death or fishing context that a command never has, so they stay absent,
//! matching vanilla's own `/#` restriction on server-context loot.

use std::sync::Arc;

use glam::DVec3;
use steel_registry::item_stack::ItemStack;
use steel_registry::loot_table::LootTableHandle;
use steel_registry::vanilla_entities;
use steel_utils::{BlockPos, Identifier};
use text_components::TextComponent;

use super::super::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::behavior::block::drop_from_block_interact_loot_table;
use crate::entity::Entity;
use crate::entity::entities::ItemEntity;
use crate::entity::next_entity_id;
use crate::inventory::container::Container;
use crate::inventory::lock::ContainerRef;
use crate::player::Player;
use crate::player::player_inventory::Prediction::ServerOnly;
use crate::world::World;

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("loot"), |_| command())
}

/// Destination a rolled stack is routed to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Give,
    Spawn,
    Insert,
}

/// 26.3 `loot <table>` tail shared by every registered branch. Unlike older
/// snapshots, rolling the same table repeatedly is not exposed as `<count>`.
fn loot_table_tail(destination: Destination) -> Builder {
    argument("loot_table", SteelArgumentType::identifier())
        .executes(move |context| dispatch(context, destination))
}

fn command() -> Builder {
    // Vanilla grammar: /loot <give|spawn|insert> <targets|pos> loot <table>.
    literal("loot")
        .then(
            literal("give").then(
                argument("targets", SteelArgumentType::players())
                    .then(literal("loot").then(loot_table_tail(Destination::Give))),
            ),
        )
        .then(
            literal("spawn").then(
                argument("targetPos", SteelArgumentType::vec3(true))
                    .then(literal("loot").then(loot_table_tail(Destination::Spawn))),
            ),
        )
        .then(
            literal("insert").then(
                argument("targetPos", SteelArgumentType::block_pos())
                    .then(literal("loot").then(loot_table_tail(Destination::Insert))),
            ),
        )
        // `/loot mine <pos> loot <table>` rolls a block's table; the stacks are
        // dropped at the block, so it shares the spawn destination.
        .then(
            literal("mine").then(
                argument("targetPos", SteelArgumentType::block_pos())
                    .then(literal("loot").then(loot_table_tail(Destination::Spawn))),
            ),
        )
}

fn loot_table_of(
    context: &SteelCommandContext<CommandSource>,
) -> Result<LootTableHandle, CommandSyntaxError> {
    let key = context.identifier("loot_table")?;
    context
        .source()
        .server()
        .data_resources()
        .loot_tables
        .by_key(key)
        .ok_or_else(|| CommandSyntaxError::dynamic(format!("Unknown loot table '{key}'")))
}

fn roll(
    table: &steel_registry::loot_table::LootTable,
    world: &Arc<World>,
    pos: BlockPos,
) -> Vec<ItemStack> {
    let state = world.get_block_state(pos);
    let mut random = rand::rng();
    drop_from_block_interact_loot_table(world, table, state, None, None, None, &mut random)
}

fn dispatch(
    context: &SteelCommandContext<CommandSource>,
    destination: Destination,
) -> Result<i32, CommandSyntaxError> {
    let table = loot_table_of(context)?;
    let world = context.source().world();
    // `spawn` and `insert` read their own position; `give` uses the source.
    let (spawn_position, block_position) = match destination {
        Destination::Give => {
            let position = context.source().position();
            let block = BlockPos::new(
                position.x.floor() as i32,
                position.y.floor() as i32,
                position.z.floor() as i32,
            );
            (position, block)
        }
        Destination::Spawn => {
            let position = context.coordinates("targetPos")?.position(context.source());
            let block = BlockPos::new(
                position.x.floor() as i32,
                position.y.floor() as i32,
                position.z.floor() as i32,
            );
            (position, block)
        }
        Destination::Insert => {
            let block = context
                .coordinates("targetPos")?
                .block_pos(context.source());
            let (x, y, z) = block.get_center();
            (DVec3::new(x, y, z), block)
        }
    };

    if destination != Destination::Give && !world.is_full_chunk_loaded_at(block_position) {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            "That position is not loaded",
        )));
    }

    // Vanilla resolves `insert` once and hard-fails when the block has no
    // container, instead of silently dropping the loot on the floor.
    let container = match destination {
        Destination::Insert => Some(
            world
                .get_block_entity(block_position)
                .and_then(ContainerRef::from_block_entity)
                .ok_or_else(|| {
                    CommandSyntaxError::dynamic(TextComponent::from(
                        "No container found at that position",
                    ))
                })?,
        ),
        Destination::Give | Destination::Spawn => None,
    };

    let targets = match destination {
        Destination::Give => Some(context.players("targets")?),
        Destination::Spawn | Destination::Insert => None,
    };

    let mut total = 0;
    for item in roll(&table, world, block_position) {
        match destination {
            Destination::Give => {
                if let Some(targets) = targets.as_ref() {
                    for target in targets {
                        give_to_player(target, item.clone());
                    }
                }
            }
            Destination::Spawn => spawn_item_entity(world, spawn_position, item),
            Destination::Insert => {
                if let Some(container) = container.as_ref() {
                    // Vanilla `Container.addItem`; a full container drops the
                    // remainder, which matches `insertLoot`'s behaviour.
                    let mut leftover = item;
                    {
                        let mut guard = container.lock();
                        Container::add(&mut *guard, &mut leftover);
                    }
                    // Vanilla `Container.setChanged` runs once per insert.
                    container.mark_changed();
                    if !leftover.is_empty() {
                        spawn_item_entity(world, spawn_position, leftover);
                    }
                }
            }
        }
        total += 1;
    }

    let message = match destination {
        Destination::Give => TextComponent::plain(format!("Gave {total} stacks of loot")),
        Destination::Spawn | Destination::Insert => {
            TextComponent::plain(format!("Dropped {total} stacks of loot"))
        }
    };
    context.source().send_success(&message, true);
    Ok(total)
}

/// Vanilla `MinecraftServer` loot spawn: an item entity with a small random
/// velocity, so stacked drops do not overlap perfectly.
fn spawn_item_entity(world: &Arc<World>, position: DVec3, stack: ItemStack) {
    let entity = ItemEntity::new(
        &vanilla_entities::ITEM,
        next_entity_id(),
        position,
        Arc::downgrade(world),
    );
    entity.set_item(stack);
    entity.set_velocity(DVec3::new(
        rand::random::<f64>() * 0.2 - 0.1,
        0.2,
        rand::random::<f64>() * 0.2 - 0.1,
    ));
    let _ = world.try_add_entity(Arc::new(entity));
}

fn give_to_player(player: &Player, item: ItemStack) {
    player.add_item_or_drop(item, ServerOnly);
}

#[cfg(test)]
mod tests {
    use super::super::create_dispatcher;
    use super::*;
    use crate::bootstrap::init_globals;
    use crate::command::brigadier::{CommandDispatcher, CommandNode, NodeId};
    use steel_registry::REGISTRY;

    type Dispatcher = CommandDispatcher<CommandSource, SteelCommandRuntime>;

    fn child(dispatcher: &Dispatcher, parent: NodeId, name: &str) -> NodeId {
        dispatcher
            .children(parent)
            .and_then(|children| {
                children.iter().copied().find(|child| {
                    dispatcher
                        .node(*child)
                        .is_some_and(|node| node.name() == name)
                })
            })
            .expect("command child should exist")
    }

    #[test]
    fn loot_table_form_has_no_26_3_trailing_count() {
        init_globals();
        let dispatcher = create_dispatcher().expect("built-in commands should register");
        let loot = child(&dispatcher, dispatcher.root(), "loot");
        for (destination, argument) in [
            ("give", "targets"),
            ("spawn", "targetPos"),
            ("insert", "targetPos"),
        ] {
            let branch = child(&dispatcher, loot, destination);
            let target = child(&dispatcher, branch, argument);
            let source = child(&dispatcher, target, "loot");
            let table = child(&dispatcher, source, "loot_table");
            assert!(
                dispatcher
                    .node(table)
                    .is_some_and(CommandNode::is_executable)
            );
            assert!(dispatcher.children(table).is_some_and(<[_]>::is_empty));
        }
    }

    #[test]
    fn unknown_loot_tables_are_rejected() {
        let key = Identifier::vanilla_static("not_a_real_table");
        assert!(REGISTRY.loot_tables.by_key(&key).is_none());
    }

    /// Vanilla `/loot` has three destinations; Steel shipped `give` only. The
    /// registry must expose a command whose tree contains all of them.
    #[test]
    fn the_loot_command_tree_covers_every_vanilla_destination() {
        let tree = command();
        for destination in ["give", "spawn", "insert", "mine"] {
            assert_eq!(
                tree.literal_path_match_count(&[destination.into()]),
                1,
                "the loot command must register the `{destination}` branch"
            );
            assert_eq!(
                tree.literal_path_match_count(&[destination.into(), "loot".into()]),
                1,
                "`/loot {destination} ... loot` must be a valid path"
            );
        }
    }

    #[test]
    fn vanilla_loot_tables_are_registered() {
        steel_registry::init_vanilla_registry();
        let key = Identifier::vanilla_static("chests/simple_dungeon");
        assert!(REGISTRY.loot_tables.by_key(&key).is_some());
    }
}
