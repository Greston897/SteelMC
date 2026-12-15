//! Menus for the block entities whose slot layout is fixed and small.
//!
//! Vanilla has a dedicated menu class per block entity here. Steel keeps them in
//! one module because none of them has behaviour beyond the slot layout and the
//! placement rules:
//!
//! | Menu | Slots | Layout |
//! |---|---|---|
//! | [`dispenser`] (`generic_3x3`) | 45 | 9 grid + 27 main + 9 hotbar |
//! | [`hopper`] | 41 | 5 slots + 27 main + 9 hotbar |
//! | [`brewing_stand`] | 41 | 3 bottles + ingredient + fuel + 27 + 9 |
//! | [`lectern`] | 1 | 1 book slot |
//!
//! The lectern is the odd one out: vanilla shows a single book slot to the
//! player who opened it and the book itself is the block entity's only item, so
//! the menu has no player inventory at all.

use std::sync::Arc;

use steel_registry::data_components::vanilla_components::BREWING_FUEL;
use steel_registry::recipe::PotionIngredient;
use steel_registry::{REGISTRY, vanilla_items, vanilla_menu_types};

use crate::block_entity::entities::BrewingStandBlockEntity;
use crate::inventory::menu::kinds::BasicKind;
use crate::inventory::prelude::*;
use crate::inventory::slots::BrewingPotionSlot;
use crate::player::player_inventory::{PlayerInventory, Prediction};
use crate::world::World;
use steel_utils::Downcast as _;

/// Builds the dispenser/dropper grid menu.
///
/// Vanilla uses `generic_3x3` for both blocks: they differ by behaviour, not by
/// menu type. The layout is the 3x3 grid followed by the player inventory.
#[must_use]
pub fn dispenser(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    container: impl Into<ContainerRef>,
) -> Menu {
    let container = container.into();
    let mut builder = MenuBuilder::new(&vanilla_menu_types::GENERIC_3X3, container_id);
    let grid = builder.section(&container, 9);
    let player = builder.player_inventory(&inventory);

    builder.route(grid, player.all(), FillDirection::Backward);
    builder.route(player.all(), grid, FillDirection::Forward);
    builder.build(BasicKind)
}

/// Builds the hopper menu: five container slots above the player inventory.
///
/// Vanilla `HopperMenu` lays the five slots out in a single row, so the menu has
/// one row of five rather than a grid.
#[must_use]
pub fn hopper(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    container: impl Into<ContainerRef>,
) -> Menu {
    let container = container.into();
    let mut builder = MenuBuilder::new(&vanilla_menu_types::HOPPER, container_id);
    let slots = builder.section(&container, 5);
    let player = builder.player_inventory(&inventory);

    builder.route(slots, player.all(), FillDirection::Backward);
    builder.route(player.all(), slots, FillDirection::Forward);
    builder.build(BasicKind)
}

/// Builds the brewing stand menu.
///
/// Vanilla layout: three bottle slots (`0..=2`), the ingredient slot (`3`) and
/// the blaze-powder fuel slot (`4`), then the player inventory. The block
/// entity owns the container, so the menu only mirrors it.
#[must_use]
pub fn brewing_stand(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    container: impl Into<ContainerRef>,
    world: &Arc<World>,
) -> Menu {
    let container = container.into();
    let mut builder = MenuBuilder::new(&vanilla_menu_types::BREWING_STAND, container_id);
    let bottles = builder.section_at(
        container.clone(),
        [0, 1, 2],
        SectionKind::custom(|container, index| {
            Box::new(BrewingPotionSlot::new(container.clone(), index))
        }),
    );
    let weak_world = Arc::downgrade(world);
    let ingredient = builder.section_at(
        container.clone(),
        [3],
        SectionKind::restricted(move |_, stack| {
            weak_world
                .upgrade()
                .and_then(|world| world.data_resources())
                .map_or_else(
                    || REGISTRY.recipes.is_brewing_reagent(stack),
                    |resources| resources.recipes.is_brewing_reagent(stack),
                )
        }),
    );
    let fuel_slot = builder.section_at(
        container.clone(),
        [4],
        SectionKind::restricted(|_, stack| stack.get(BREWING_FUEL).is_some()),
    );
    let player = builder.player_inventory(&inventory);
    // Vanilla 26.3 publishes remaining/total brew ticks and fuel uses.
    let brew_time = builder.data_slot(0);
    let fuel = builder.data_slot(0);
    let total_brew_time = builder.data_slot(0);
    let total_fuel = builder.data_slot(0);

    builder.build(BrewingStandMenuKind {
        container,
        bottles,
        ingredient,
        fuel_slot,
        player,
        brew_time,
        fuel,
        total_brew_time,
        total_fuel,
    })
}

/// State handles for the brewing stand screen.
///
/// Vanilla 26.3 publishes four data slots through `BrewingStandMenu`.
pub struct BrewingStandMenuKind {
    /// The stand's container, used to find the block entity for its data slots.
    container: ContainerRef,
    bottles: Section,
    ingredient: Section,
    fuel_slot: Section,
    player: PlayerInventorySections,
    /// Remaining brew ticks, vanilla `DATA_BREW_TIME` (0).
    pub brew_time: DataSlot,
    /// Remaining fuel uses, vanilla `DATA_FUEL_USES` (1).
    pub fuel: DataSlot,
    /// Total ticks of the current brew, vanilla `DATA_TOTAL_BREW_TIME` (2).
    pub total_brew_time: DataSlot,
    /// Uses supplied by the current fuel item, vanilla `DATA_TOTAL_FUEL_USES` (3).
    pub total_fuel: DataSlot,
}

// SAFETY: This Steel-owned key uniquely identifies the concrete menu kind
// within the process.
unsafe impl steel_utils::DowncastType for BrewingStandMenuKind {
    const TYPE_KEY: steel_utils::DowncastTypeKey =
        steel_utils::DowncastTypeKey::new("steel:menu/brewing_stand");
}

impl BrewingStandMenuKind {
    /// Publishes the vanilla data slots.
    ///
    /// The values live on the block entity, so the menu reaches it through
    /// the container's owner: `ContainerRef::level` + `owner_pos` identify the
    /// block entity, and `Downcast::downcast_ref` gets the concrete stand.
    fn update_data(&self, behavior: &mut MenuBehavior, container: &ContainerRef) {
        let Some(level) = container.level() else {
            return;
        };
        let Some(pos) = container.owner_pos() else {
            return;
        };
        let Some(block_entity) = level.get_block_entity(pos) else {
            return;
        };
        let Some(stand) = block_entity
            .as_ref()
            .downcast_ref::<BrewingStandBlockEntity>()
        else {
            return;
        };
        let [brew_time, fuel, total_brew_time, total_fuel] = stand.menu_data();
        self.brew_time.set(behavior, brew_time);
        self.fuel.set(behavior, fuel);
        self.total_brew_time.set(behavior, total_brew_time);
        self.total_fuel.set(behavior, total_fuel);
    }
}

impl MenuKind for BrewingStandMenuKind {
    fn on_open(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        self.update_data(behavior, &self.container);
        let _ = guard;
    }

    fn on_tick(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        let _ = guard;
        self.update_data(behavior, &self.container);
    }

    fn quick_move(
        &mut self,
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        slot_index: usize,
        player: &Player,
    ) -> Option<ItemStack> {
        if slot_index >= behavior.slots().len() {
            return Some(ItemStack::empty());
        }
        let clicked = behavior.slots()[slot_index].get_item(guard).clone();
        if clicked.is_empty() {
            return Some(ItemStack::empty());
        }
        let mut remaining = clicked.clone();
        let is_reagent = player.data_resources().recipes.is_brewing_reagent(&clicked);
        let from_stand = self.bottles.contains(slot_index)
            || self.ingredient.contains(slot_index)
            || self.fuel_slot.contains(slot_index);

        let move_to = |guard: &mut ContainerLockGuard,
                       stack: &mut ItemStack,
                       target: Section,
                       direction: FillDirection| {
            behavior.move_item_stack_to(
                guard,
                slot_index,
                stack,
                target.start(),
                target.end(),
                direction,
            )
        };

        let moved = if !from_stand && clicked.get(BREWING_FUEL).is_some() {
            // Vanilla's fuel branch deliberately returns EMPTY after a
            // successful fuel transfer. `AbstractContainerMenu.doClick` treats
            // EMPTY as "stop repeating quickMoveStack", which prevents the
            // remainder of a partial fuel transfer from immediately spilling
            // into the reagent slot on a second internal pass.
            if move_to(
                guard,
                &mut remaining,
                self.fuel_slot,
                FillDirection::Forward,
            ) {
                // Java mutates the source ItemStack in place and returns before
                // `setByPlayer` / `setChanged` / `onTake`. Mirror that mutation
                // without running the tail callbacks that Steel normally uses
                // to publish a cloned working stack.
                *behavior.slots()[slot_index].get_item_mut(guard) = remaining;
                return Some(ItemStack::empty());
            }
            if !is_reagent {
                return Some(ItemStack::empty());
            }
            move_to(
                guard,
                &mut remaining,
                self.ingredient,
                FillDirection::Forward,
            )
        } else if from_stand {
            move_to(
                guard,
                &mut remaining,
                self.player.all(),
                FillDirection::Backward,
            )
        } else if is_reagent {
            move_to(
                guard,
                &mut remaining,
                self.ingredient,
                FillDirection::Forward,
            )
        } else if PotionIngredient::is_potion_input(&clicked) {
            move_to(guard, &mut remaining, self.bottles, FillDirection::Forward)
        } else if self.player.main().contains(slot_index) {
            move_to(
                guard,
                &mut remaining,
                self.player.hotbar(),
                FillDirection::Forward,
            )
        } else if self.player.hotbar().contains(slot_index) {
            move_to(
                guard,
                &mut remaining,
                self.player.main(),
                FillDirection::Forward,
            )
        } else {
            false
        };

        if !moved {
            return Some(ItemStack::empty());
        }
        behavior.update_quick_move_source(guard, slot_index, &remaining, &clicked);
        if remaining.count() == clicked.count() {
            return Some(ItemStack::empty());
        }
        if let Some(leftover) = behavior.slots()[slot_index].on_take(guard, &clicked, player) {
            player.add_item_or_drop_with_guard(guard, leftover, Prediction::Predicted);
        }
        Some(clicked)
    }
}

/// Builds the lectern menu.
///
/// Vanilla `LecternMenu` shows a single book slot and no player inventory: the
/// book is the block entity's item and is returned when the reader closes the
/// screen. The slot refuses anything that is not a written, writable or
/// knowledge book, matching `LecternMenu.canPlaceItem`.
#[must_use]
pub fn lectern(container_id: u8, container: impl Into<ContainerRef>) -> Menu {
    let container = container.into();
    let mut builder = MenuBuilder::new(&vanilla_menu_types::LECTERN, container_id);
    builder.section_with(
        &container,
        1,
        SectionKind::restricted(|_slot, stack| {
            stack.is(&vanilla_items::WRITABLE_BOOK)
                || stack.is(&vanilla_items::WRITTEN_BOOK)
                || stack.is(&vanilla_items::KNOWLEDGE_BOOK)
        }),
    );
    builder.build(BasicKind)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::test_support::TestWorld;

    #[test]
    fn slot_counts_match_the_vanilla_menu_types() {
        // The client builds its layout from the menu type, so a mismatch would
        // desynchronise the screen from what the server sends.
        assert_eq!(vanilla_menu_types::GENERIC_3X3.slot_count, 45);
        assert_eq!(vanilla_menu_types::HOPPER.slot_count, 41);
        assert_eq!(vanilla_menu_types::BREWING_STAND.slot_count, 41);
        assert_eq!(vanilla_menu_types::LECTERN.slot_count, 1);
    }

    #[test]
    fn the_dispenser_grid_holds_nine_slots() {
        let inventory = PlayerInventory::new().into_shared();
        let container = SimpleContainer::new(9).into_shared();
        let menu = dispenser(inventory, 0, container);
        // 9 grid + 27 main + 9 hotbar
        assert_eq!(menu.behavior().slot_count(), 45);
    }

    #[test]
    fn the_hopper_menu_holds_five_container_slots() {
        let inventory = PlayerInventory::new().into_shared();
        let container = SimpleContainer::new(5).into_shared();
        let menu = hopper(inventory, 0, container);
        assert_eq!(menu.behavior().slot_count(), 41);
    }

    #[test]
    fn the_lectern_menu_has_no_player_inventory() {
        let container = SimpleContainer::new(1).into_shared();
        let menu = lectern(0, container);
        assert_eq!(menu.behavior().slot_count(), 1);
    }

    fn brewing_fixture(name: &str) -> (TestWorld, Arc<Player>, Menu) {
        use crate::bootstrap::init_globals;
        use crate::test_support::{TestPlayerBuilder, fresh_test_world};

        init_globals();
        let world = fresh_test_world(name);
        let player = TestPlayerBuilder::new(Arc::clone(&world.world), "Brewer", 1).build();
        let container = SimpleContainer::new(5).into_shared();
        let menu = brewing_stand(Arc::clone(&player.inventory), 1, container, &world.world);
        (world, player, menu)
    }

    fn set_menu_item(menu: &Menu, slot: usize, stack: ItemStack) {
        let mut guard = menu.behavior().lock_all_containers();
        menu.behavior().slots()[slot].set_item(&mut guard, stack);
    }

    fn menu_item(menu: &Menu, slot: usize) -> ItemStack {
        let guard = menu.behavior().lock_all_containers();
        menu.behavior().slots()[slot].get_item(&guard).clone()
    }

    #[test]
    fn brewing_slots_enforce_vanilla_placement_and_single_bottle_stacks() {
        let (_world, _player, menu) = brewing_fixture("brewing_menu_slot_rules");
        let stone = ItemStack::new(&vanilla_items::STONE);
        let dirt = ItemStack::new(&vanilla_items::DIRT);
        let potion = ItemStack::new(&vanilla_items::POTION);
        let wart = ItemStack::new(&vanilla_items::NETHER_WART);
        let powder = ItemStack::new(&vanilla_items::BLAZE_POWDER);
        let slots = menu.behavior().slots();
        for (index, slot) in slots.iter().take(5).enumerate() {
            assert!(!slot.may_place(&dirt), "dirt entered brewing slot {index}");
        }
        for slot in &slots[..3] {
            assert!(slot.may_place(&potion));
            assert!(slot.may_place(&ItemStack::new(&vanilla_items::GLASS_BOTTLE)));
            assert!(!slot.may_place(&wart));
            let guard = menu.behavior().lock_all_containers();
            assert_eq!(slot.get_max_stack_size(&guard), 1);
        }
        assert!(slots[3].may_place(&wart));
        assert!(slots[3].may_place(&stone), "stone is the infested reagent");
        assert!(!slots[3].may_place(&potion));
        assert!(slots[4].may_place(&powder));
        assert!(!slots[4].may_place(&wart));
    }

    #[test]
    fn taking_a_brewed_bottle_fires_brewed_potion_but_a_glass_bottle_does_not() {
        use std::sync::Arc;

        use steel_registry::data_components::PotionContents;
        use steel_registry::vanilla_potions;
        use steel_utils::Identifier;

        let (_world, player, menu) = brewing_fixture("brewing_potion_advancement");
        let advancement_id = Identifier::vanilla("nether/brew_potion".to_owned());
        let advancement = REGISTRY
            .advancements
            .by_key(&advancement_id)
            .expect("vanilla brew_potion advancement");

        set_menu_item(&menu, 0, ItemStack::new(&vanilla_items::GLASS_BOTTLE));
        let mut guard = menu.behavior().lock_all_containers();
        let taken = menu.behavior().slots()[0].safe_take(&mut guard, 1, 1, &player);
        assert!(taken.is(&vanilla_items::GLASS_BOTTLE));
        assert!(
            !player
                .advancements
                .lock()
                .progress
                .has_progress(advancement.value())
        );
        drop(guard);

        let potion = PotionContents::create_item_stack(
            &vanilla_items::POTION,
            &vanilla_potions::STRONG_HEALING,
        );
        set_menu_item(&menu, 0, potion);
        let mut guard = menu.behavior().lock_all_containers();
        let taken = menu.behavior().slots()[0].safe_take(&mut guard, 1, 1, &player);
        assert!(!taken.is_empty());
        let progress = player.advancements.lock();
        let criterion = progress
            .progress
            .get_progress(advancement.value())
            .and_then(|progress| progress.criteria().get("potion"))
            .expect("brew_potion criterion progress");
        assert!(criterion.is_done());
    }

    #[test]
    fn brewing_quick_move_uses_fuel_reagent_potion_then_inventory_priority() {
        use crate::inventory::click::Click;

        let (_world, player, mut menu) = brewing_fixture("brewing_menu_quick_move_priority");
        let quick_move = |menu: &mut Menu, slot| {
            menu.clicked(Click::QuickMove { slot }, &player);
        };

        // Blaze powder is both fuel and a strength-potion reagent. Fuel wins.
        set_menu_item(
            &menu,
            5,
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 2),
        );
        quick_move(&mut menu, 5);
        assert_eq!(menu_item(&menu, 4).count(), 2);
        assert!(menu_item(&menu, 3).is_empty());
        assert!(menu_item(&menu, 5).is_empty());

        // Once fuel cannot accept the item, the same stack falls back to reagent.
        set_menu_item(
            &menu,
            4,
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 64),
        );
        set_menu_item(
            &menu,
            5,
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 2),
        );
        quick_move(&mut menu, 5);
        assert_eq!(menu_item(&menu, 3).count(), 2);
        assert!(menu_item(&menu, 5).is_empty());

        // A successful partial fuel move does not spill the remainder into the
        // reagent slot during the same shift-click.
        set_menu_item(&menu, 3, ItemStack::empty());
        set_menu_item(
            &menu,
            4,
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 63),
        );
        set_menu_item(
            &menu,
            5,
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 2),
        );
        quick_move(&mut menu, 5);
        assert_eq!(menu_item(&menu, 4).count(), 64);
        assert!(menu_item(&menu, 3).is_empty());
        assert_eq!(menu_item(&menu, 5).count(), 1);

        quick_move(&mut menu, 5); // fuel is full now, so the last powder becomes reagent
        assert_eq!(menu_item(&menu, 3).count(), 1);

        set_menu_item(&menu, 6, ItemStack::new(&vanilla_items::POTION));
        quick_move(&mut menu, 6);
        assert!(menu_item(&menu, 0).is(&vanilla_items::POTION));

        // Glass bottles are potion inputs, and PotionSlot caps each slot at
        // one. `doClick` repeats quickMoveStack while the source keeps the same
        // item, filling both remaining bottle slots and leaving one behind.
        set_menu_item(
            &menu,
            7,
            ItemStack::with_count(&vanilla_items::GLASS_BOTTLE, 3),
        );
        quick_move(&mut menu, 7);
        assert_eq!(menu_item(&menu, 1).count(), 1);
        assert_eq!(menu_item(&menu, 2).count(), 1);
        assert_eq!(menu_item(&menu, 7).count(), 1);

        // Stone is a 26.3 brewing reagent (infested/mundane), not a neutral item.
        set_menu_item(&menu, 3, ItemStack::empty());
        set_menu_item(&menu, 8, ItemStack::new(&vanilla_items::STONE));
        quick_move(&mut menu, 8);
        assert!(menu_item(&menu, 3).is(&vanilla_items::STONE));
        assert!(menu_item(&menu, 8).is_empty());

        // Ordinary main-inventory items move to the hotbar, not the stand.
        set_menu_item(&menu, 8, ItemStack::new(&vanilla_items::DIRT));
        quick_move(&mut menu, 8);
        assert!(menu_item(&menu, 32).is(&vanilla_items::DIRT));
        assert!(menu_item(&menu, 8).is_empty());
        assert!(
            (0..5).all(|slot| !menu_item(&menu, slot).is(&vanilla_items::DIRT)),
            "dirt must not enter any brewing slot"
        );
    }
}
