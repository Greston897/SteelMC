//! Crafter block entity.
//!
//! Mirrors Vanilla's nine-slot grid, redstone edge latch, delayed dispense and
//! six-tick crafting animation. The scheduled block tick performs the craft;
//! this block entity's ticker only counts down `crafting_ticks_remaining`.

use std::mem::replace;
use std::sync::{Arc, Weak};

use simdnbt::ToNbtTag;
use simdnbt::borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
use steel_registry::REGISTRY;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{
    BlockStateProperties, BoolProperty, Direction, FrontAndTop,
};
use steel_registry::data_components::{
    DataComponentMap, SeededContainerLoot, vanilla_components::CONTAINER_LOOT,
};
use steel_registry::item_stack::ItemStack;
use steel_registry::recipe::{CraftingInput, vanilla_recipe_types};
use steel_registry::vanilla_block_entity_types;
use steel_registry::vanilla_criteria_triggers::CRAFTER_RECIPE_CRAFTED;
use steel_utils::nbt::NbtNumeric;
use steel_utils::types::UpdateFlags;
use steel_utils::{
    BlockPos, BlockStateId, DowncastType, DowncastTypeKey, Identifier, locks::SyncMutex,
};

use crate::behavior::blocks::{container_target_at, spawn_dropped_item, try_insert_into_container};
use crate::behavior::items::FilledMapItem;
use crate::block_entity::randomizable_container::RandomizableContainer;
use crate::block_entity::{BlockEntity, BlockEntityBase, ImplicitComponentGetter};
use crate::entity::Entity as _;
use crate::inventory::container::{Container, load_all_items};
use crate::inventory::lock::{ContainerRef, SharedContainer};
use crate::inventory::recipe_manager;
use crate::player::advancement::predicate::TriggerContext;
use crate::world::World;

/// Number of slots in the crafter grid.
pub const CRAFTER_SLOTS: usize = 9;
/// Vanilla `CrafterBlock.CRAFTING_TICK_DELAY`.
pub const CRAFT_ACTIVATION_DELAY_TICKS: i32 = 4;
/// Vanilla `CrafterBlock.MAX_CRAFTING_TICKS`.
pub const CRAFTING_ANIMATION_TICKS: i32 = 6;

const CRAFTER_SLOT_MASK: u16 = (1 << CRAFTER_SLOTS) - 1;

fn mask_from_slot_indices(slots: impl IntoIterator<Item = i32>) -> u16 {
    slots.into_iter().fold(0_u16, |mask, slot| {
        if (0..CRAFTER_SLOTS as i32).contains(&slot) {
            mask | (1 << slot)
        } else {
            mask
        }
    })
}

fn disabled_slots_from_nbt(nbt: &NbtCompoundView<'_, '_>) -> u16 {
    if let Some(slots) = nbt.int_array("disabled_slots") {
        return mask_from_slot_indices(slots.iter().copied());
    }
    if let Some(list) = nbt.list("disabled_slots") {
        let tags = list.to_owned().as_nbt_tags();
        if let Some(slots) = tags
            .iter()
            .map(NbtNumeric::codec_i32)
            .collect::<Option<Vec<_>>>()
        {
            return mask_from_slot_indices(slots);
        }
    }
    // Steel snapshots before 26.3 stored the bitset as one Int. Keep those
    // worlds readable, but always write Vanilla's canonical slot-index array.
    nbt.int("disabled_slots")
        .map_or(0, |mask| mask as u16 & CRAFTER_SLOT_MASK)
}

fn disabled_slots_to_nbt(mask: u16) -> NbtTag {
    NbtTag::IntArray(
        (0..CRAFTER_SLOTS)
            .filter(|slot| mask & (1 << slot) != 0)
            .map(|slot| slot as i32)
            .collect(),
    )
}

/// Vanilla `CrafterBlock.CRAFTING` block-state property.
const CRAFTING: BoolProperty = BlockStateProperties::CRAFTING;
/// Vanilla `CrafterBlock.TRIGGERED` block-state property.
const TRIGGERED: BoolProperty = BlockStateProperties::TRIGGERED;

/// Crafter block entity.
pub struct CrafterBlockEntity {
    base: Arc<BlockEntityBase>,
    container: Arc<SyncMutex<CrafterContainer>>,
    container_ref: ContainerRef,
    /// Persistent redstone edge latch; it is not a craft countdown.
    triggered: SyncMutex<i32>,
    /// Remaining client crafting-animation ticks.
    crafting_ticks_remaining: SyncMutex<i32>,
    /// Loot state for crafters placed by a structure template.
    loot: SyncMutex<RandomizableContainer>,
}

pub(crate) struct CrafterContainer {
    items: Vec<ItemStack>,
    /// Bit `n` is set when empty slot `n` is disabled.
    disabled_slots: u16,
}

// SAFETY: This key is owned by Steel and uniquely identifies `CrafterBlockEntity`.
unsafe impl DowncastType for CrafterBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/crafter");
}

// SAFETY: This key is owned by Steel and uniquely identifies the independently
// lockable inventory data used by a crafter.
unsafe impl DowncastType for CrafterContainer {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:container/crafter");
}

impl CrafterBlockEntity {
    /// Creates a new crafter block entity.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        let base = Arc::new(BlockEntityBase::new(
            &vanilla_block_entity_types::CRAFTER,
            level,
            pos,
            state,
        ));
        let container = Arc::new(SyncMutex::new(CrafterContainer {
            items: vec![ItemStack::empty(); CRAFTER_SLOTS],
            disabled_slots: 0,
        }));
        let shared_container: SharedContainer =
            Arc::<SyncMutex<CrafterContainer>>::clone(&container);
        let triggered = i32::from(state.try_get_value(&TRIGGERED).unwrap_or(false));
        Self {
            container_ref: ContainerRef::owned_by_block_entity(shared_container, Arc::clone(&base)),
            base,
            container,
            triggered: SyncMutex::new(triggered),
            crafting_ticks_remaining: SyncMutex::new(0),
            loot: SyncMutex::new(RandomizableContainer::none()),
        }
    }

    /// Vanilla `RandomizableContainerBlockEntity.unpackLootTable`.
    /// Returns whether a pending table was rolled.
    pub fn unpack_loot(&self) -> bool {
        if !self.loot.lock().has_loot_table() {
            return false;
        }
        let Some(world) = self.get_level() else {
            return false;
        };
        // Lock order matches the save path: container first, loot state second.
        let mut container = self.container.lock();
        let mut loot = self.loot.lock();
        loot.unpack_loot_table(&mut container.items, &world)
    }

    /// Returns the disabled-slot bitmask.
    #[must_use]
    pub fn disabled_slots(&self) -> u16 {
        self.container.lock().disabled_slots()
    }

    /// Disables the requested empty slots, matching `slotCanBeDisabled`.
    pub fn set_disabled_slots(&self, mask: u16) {
        self.container.lock().set_disabled_slots(mask);
        self.base.set_changed();
    }

    /// Persistent `triggered` value stored in Vanilla's container data.
    #[must_use]
    pub fn triggered(&self) -> i32 {
        *self.triggered.lock()
    }

    /// Updates the redstone edge latch without changing the animation timer.
    pub fn set_triggered(&self, triggered: bool) {
        *self.triggered.lock() = i32::from(triggered);
    }

    /// Ticks remaining in Vanilla's six-tick crafting animation.
    #[must_use]
    pub fn crafting_ticks_remaining(&self) -> i32 {
        *self.crafting_ticks_remaining.lock()
    }

    /// Sets the remaining crafting-animation ticks published to the menu.
    pub fn set_crafting_ticks_remaining(&self, ticks: i32) {
        *self.crafting_ticks_remaining.lock() = ticks;
    }

    /// Vanilla `CrafterBlockEntity.getRedstoneSignal`: occupied or disabled slots.
    #[must_use]
    pub fn redstone_signal(&self) -> i32 {
        let container = self.container.lock();
        (0..CRAFTER_SLOTS)
            .filter(|&slot| {
                !container.items[slot].is_empty() || container.disabled_slots & (1 << slot) != 0
            })
            .count() as i32
    }
}

impl BlockEntity for CrafterBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.base
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        self.unpack_loot();
        let items = {
            let mut container = self.container.lock();
            replace(
                &mut container.items,
                vec![ItemStack::empty(); CRAFTER_SLOTS],
            )
        };
        let Some(world) = self.get_level() else {
            return;
        };
        for item in items {
            world.drop_item_stack(pos, item);
        }
    }

    fn load_additional(&self, nbt: &BorrowedNbtCompound<'_>) {
        let nbt_view: NbtCompoundView<'_, '_> = nbt.into();
        self.set_crafting_ticks_remaining(nbt_view.int("crafting_ticks_remaining").unwrap_or(0));
        {
            let mut container = self.container.lock();
            container.items.fill(ItemStack::empty());
            load_all_items(nbt_view, &mut container.items);
            let requested = disabled_slots_from_nbt(&nbt_view);
            container.disabled_slots = (0..CRAFTER_SLOTS).fold(0_u16, |mask, slot| {
                if requested & (1 << slot) != 0 && container.items[slot].is_empty() {
                    mask | (1 << slot)
                } else {
                    mask
                }
            });
        }
        *self.triggered.lock() = nbt_view.int("triggered").unwrap_or(0);
        RandomizableContainer::load_from_nbt(nbt_view, &self.loot);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        nbt.insert("crafting_ticks_remaining", self.crafting_ticks_remaining());
        let disabled_slots = {
            let container = self.container.lock();
            let mut items: Vec<NbtCompound> = Vec::new();
            for (slot, item) in container.items.iter().enumerate() {
                if !item.is_empty()
                    && let NbtTag::Compound(mut item_nbt) = item.clone().to_nbt_tag()
                {
                    item_nbt.insert("Slot", slot as i8);
                    items.push(item_nbt);
                }
            }
            nbt.insert("Items", NbtList::Compound(items));
            container.disabled_slots
        };
        nbt.insert("disabled_slots", disabled_slots_to_nbt(disabled_slots));
        nbt.insert("triggered", self.triggered());
        self.loot.lock().save_to_nbt(nbt);
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.container_ref.clone())
    }

    fn unpack_loot_table(&self) {
        self.unpack_loot();
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        if let Some(loot) = components.get(CONTAINER_LOOT) {
            self.loot
                .lock()
                .set_loot_table(Some(loot.loot_table().clone()), loot.seed());
        }
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        let loot = self.loot.lock();
        if let Some(table) = loot.loot_table() {
            components.set(
                CONTAINER_LOOT,
                Some(SeededContainerLoot::new(
                    table.clone(),
                    loot.loot_table_seed(),
                )),
            );
        }
    }

    fn tick(&self, world: &Arc<World>) {
        // Java computes `remaining - 1` before checking `>= 0`; wrapping also
        // preserves its behavior for malformed i32::MIN snapshots.
        let remaining = {
            let mut remaining = self.crafting_ticks_remaining.lock();
            let next = remaining.wrapping_sub(1);
            if next < 0 {
                return;
            }
            *remaining = next;
            next
        };
        if remaining == 0 {
            self.set_block_state_flag(world, CRAFTING, false, UpdateFlags::UPDATE_ALL);
        }
    }
}

impl CrafterBlockEntity {
    fn crafting_stacks(&self) -> Vec<ItemStack> {
        let container = self.container.lock();
        container
            .items
            .iter()
            .enumerate()
            .map(|(slot, stack)| {
                if container.disabled_slots & (1 << slot) != 0 {
                    ItemStack::empty()
                } else {
                    stack.copy_with_count(1)
                }
            })
            .collect()
    }

    #[cfg(test)]
    fn crafting_input(&self) -> CraftingInput {
        CraftingInput::positioned(3, 3, self.crafting_stacks()).input
    }

    /// Vanilla `CrafterBlock.dispenseFrom`, called by the four-tick block tick.
    pub(crate) fn dispense_from(&self, world: &Arc<World>) -> bool {
        let stacks = self.crafting_stacks();
        let input = CraftingInput::positioned(3, 3, stacks.clone()).input;
        let matched = REGISTRY
            .recipes
            .find_match(&vanilla_recipe_types::CRAFTING, &input);
        let Some(recipe) = matched else {
            world.level_event(1050, self.get_block_pos(), 0, None);
            return false;
        };
        let mut result = recipe_manager::assemble_recipe(recipe.clone(), &input);
        if result.is_empty() {
            world.level_event(1050, self.get_block_pos(), 0, None);
            return false;
        }
        // `CraftingContainer.asCraftInput` in Vanilla is the untrimmed 3x3
        // input, so remainders retain their original slot order. Steel matches
        // shaped recipes through the positioned view above, but must not use
        // that trimmed vector for `getRemainingItems`.
        let full_input = CraftingInput::new(3, 3, stacks);
        let remainders = recipe_manager::get_remaining_items_for_recipe(recipe, &full_input);
        let recipe_key = recipe.key();

        self.set_crafting_ticks_remaining(CRAFTING_ANIMATION_TICKS);
        self.set_block_state_flag(world, CRAFTING, true, UpdateFlags::UPDATE_CLIENTS);
        // Vanilla `ItemStack.onCraftedBySystem`: MapItem consumes its transient
        // post-processing marker here so crafters emit a freshly zoomed map.
        FilledMapItem::apply_post_processing(&mut result, world);
        self.dispense_item(world, result, recipe_key);
        for remainder in remainders {
            if !remainder.is_empty() {
                self.dispense_item(world, remainder, recipe_key);
            }
        }

        // Vanilla shrinks every non-empty physical slot after all outputs have
        // been dispatched, including malformed occupied disabled slots.
        {
            let mut container = self.container.lock();
            for stack in &mut container.items {
                if !stack.is_empty() {
                    stack.shrink(1);
                    if stack.count() <= 0 {
                        *stack = ItemStack::empty();
                    }
                }
            }
        }
        self.base.set_changed();
        true
    }

    /// Vanilla `CrafterBlock.dispenseItem`: main result first, then remainders.
    fn dispense_item(&self, world: &Arc<World>, stack: ItemStack, recipe_key: &Identifier) {
        let pos = self.get_block_pos();
        let facing = self.state_facing();
        let target_pos = pos.relative(facing);
        let target = container_target_at(world, target_pos);
        let mut remaining = stack;

        if let Some(target) = target {
            let one_at_a_time =
                target.is_crafter() || remaining.count() > target.max_stack_size(&remaining);
            let side = facing.opposite();
            if one_at_a_time {
                while !remaining.is_empty() {
                    let mut single = remaining.copy_with_count(1);
                    if !try_insert_into_container(&target, side, &mut single) || !single.is_empty()
                    {
                        break;
                    }
                    remaining.shrink(1);
                }
            } else {
                while !remaining.is_empty() {
                    let old_count = remaining.count();
                    let _ = try_insert_into_container(&target, side, &mut remaining);
                    if old_count == remaining.count() {
                        break;
                    }
                }
            }
        }

        if remaining.is_empty() {
            return;
        }
        spawn_dropped_item(world, pos, facing, remaining);

        // Vanilla credits every player whose bounding box intersects the
        // 17-block cube, before consumption mutates the nine grid stacks.
        let (center_x, center_y, center_z) = pos.get_center();
        let nearby = steel_utils::WorldAabb::new(
            center_x - 8.5,
            center_y - 8.5,
            center_z - 8.5,
            center_x + 8.5,
            center_y + 8.5,
            center_z + 8.5,
        );
        let grid_items = self.container.lock().items.clone();
        let context = TriggerContext {
            inventory: Some(grid_items),
            ..TriggerContext::recipe(recipe_key)
        };
        world.players.iter_players(|_uuid, player| {
            if player.bounding_box().intersects(nearby) {
                player.trigger_advancement_with_context(&CRAFTER_RECIPE_CRAFTED, &context);
            }
            true
        });
        world.level_event(1049, pos, 0, None);
        world.level_event(2010, pos, facing.get_3d_data_value(), None);
    }

    fn state_facing(&self) -> Direction {
        self.get_block_state()
            .try_get_value(&BlockStateProperties::ORIENTATION)
            .map_or(Direction::North, FrontAndTop::front)
    }

    fn set_block_state_flag(
        &self,
        world: &Arc<World>,
        property: BoolProperty,
        value: bool,
        flags: UpdateFlags,
    ) {
        let pos = self.get_block_pos();
        let state = world.get_block_state(pos);
        let Some(current) = state.try_get_value(&property) else {
            return;
        };
        if current != value {
            world.set_block(pos, state.set_value(&property, value), flags);
        }
    }

    /// Schedules Vanilla's rising-edge activation and latches both representations
    /// of `triggered` (the block state and the block entity's container data).
    pub(crate) fn start_crafting(&self, world: &Arc<World>) -> bool {
        let pos = self.get_block_pos();
        let state = world.get_block_state(pos);
        let Some(triggered) = state.try_get_value(&TRIGGERED) else {
            return false;
        };
        if triggered {
            return false;
        }
        world.schedule_block_tick_default(pos, state.get_block(), CRAFT_ACTIVATION_DELAY_TICKS);
        world.set_block(
            pos,
            state.set_value(&TRIGGERED, true),
            UpdateFlags::UPDATE_CLIENTS,
        );
        self.set_triggered(true);
        true
    }

    /// Whether the enabled slots currently form a valid recipe.
    #[cfg(test)]
    fn has_matching_recipe(&self) -> bool {
        let input = self.crafting_input();
        REGISTRY
            .recipes
            .find_match(&vanilla_recipe_types::CRAFTING, &input)
            .is_some()
    }
}

impl CrafterContainer {
    fn smaller_stack_exists(
        &self,
        base_size: i32,
        base_item: &ItemStack,
        base_slot: usize,
    ) -> bool {
        for slot in base_slot + 1..CRAFTER_SLOTS {
            if self.disabled_slots & (1 << slot) != 0 {
                continue;
            }
            let stack = &self.items[slot];
            if stack.is_empty()
                || stack.count() < base_size
                    && ItemStack::is_same_item_same_components(stack, base_item)
            {
                return true;
            }
        }
        false
    }

    /// Reads the mask while the caller already holds this container's lock.
    pub(crate) const fn disabled_slots(&self) -> u16 {
        self.disabled_slots
    }

    /// Updates the mask while the caller already holds this container's lock.
    pub(crate) fn set_disabled_slots(&mut self, mask: u16) {
        self.disabled_slots = (0..CRAFTER_SLOTS).fold(0_u16, |allowed, slot| {
            if mask & (1 << slot) != 0 && self.items[slot].is_empty() {
                allowed | (1 << slot)
            } else {
                allowed
            }
        });
    }
}

impl Container for CrafterContainer {
    fn items(&self) -> &[ItemStack] {
        &self.items
    }

    fn items_mut(&mut self) -> &mut [ItemStack] {
        &mut self.items
    }

    fn get_container_size(&self) -> usize {
        CRAFTER_SLOTS
    }

    fn can_place_item(&self, slot: usize, _stack: &ItemStack) -> bool {
        if slot >= CRAFTER_SLOTS || self.disabled_slots & (1 << slot) != 0 {
            return false;
        }
        let current = &self.items[slot];
        current.is_empty()
            || current.count() < current.max_stack_size()
                && !self.smaller_stack_exists(current.count(), current, slot)
    }

    fn set_item(&mut self, slot: usize, mut stack: ItemStack) {
        if slot < CRAFTER_SLOTS {
            // Direct placement re-enables a disabled slot before storing.
            self.disabled_slots &= !(1 << slot);
            let max_stack_size = self.get_max_stack_size_for_item(&stack);
            if !stack.is_empty() && stack.count() > max_stack_size {
                stack.set_count(max_stack_size);
            }
            self.items[slot] = stack;
        }
    }

    fn set_changed(&mut self) {}
}

#[cfg(test)]
mod tests {
    use steel_registry::vanilla_items::FLINT;
    use steel_registry::vanilla_items::IRON_INGOT;
    use steel_registry::vanilla_items::OAK_PLANKS;
    use steel_registry::vanilla_items::STICK;
    use steel_registry::{init_vanilla_registry, vanilla_blocks};

    use super::*;

    fn test_crafter() -> CrafterBlockEntity {
        init_vanilla_registry();
        CrafterBlockEntity::new(
            Weak::new(),
            BlockPos::new(0, 0, 0),
            vanilla_blocks::CRAFTER.default_state(),
        )
    }

    #[test]
    fn crafter_has_nine_slots() {
        assert_eq!(test_crafter().container.lock().items.len(), CRAFTER_SLOTS);
    }

    #[test]
    fn disabled_slot_mask_roundtrips() {
        let crafter = test_crafter();
        crafter.set_disabled_slots(0b101);
        assert_eq!(crafter.disabled_slots(), 0b101);
    }

    #[test]
    fn disabled_slots_use_vanilla_int_array_and_read_legacy_mask() {
        use std::io::Cursor;

        use simdnbt::borrow::read_compound;

        let crafter = test_crafter();
        let mut input = NbtCompound::new();
        input.insert(
            "disabled_slots",
            NbtTag::IntArray(vec![8, 0, 4, 4, -1, CRAFTER_SLOTS as i32]),
        );
        let mut bytes = Vec::new();
        input.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(bytes.as_slice())).expect("valid NBT");
        crafter.load_additional(&borrowed);
        assert_eq!(crafter.disabled_slots(), (1 << 0) | (1 << 4) | (1 << 8));
        let saved = crafter.save_with_full_metadata();
        assert_eq!(
            saved.get("disabled_slots"),
            Some(&NbtTag::IntArray(vec![0, 4, 8]))
        );

        let mut legacy = NbtCompound::new();
        legacy.insert("disabled_slots", 0b1_0010_i32);
        let mut bytes = Vec::new();
        legacy.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(bytes.as_slice())).expect("valid NBT");
        crafter.load_additional(&borrowed);
        assert_eq!(crafter.disabled_slots(), 0b1_0010);
    }

    #[test]
    fn craft_without_a_recipe_does_nothing() {
        let crafter = test_crafter();
        // A single stick cannot form a 3x3 recipe, so no craft starts and
        // nothing is consumed.
        crafter
            .container
            .lock()
            .set_item(0, ItemStack::with_count(&STICK, 1));
        assert!(!crafter.has_matching_recipe());
        assert_eq!(crafter.container.lock().get_item(0).count(), 1);
    }

    #[test]
    fn a_two_plank_column_matches_the_stick_recipe() {
        init_vanilla_registry();
        let crafter = test_crafter();
        {
            let mut container = crafter.container.lock();
            // Two planks stacked in the left column match the vanilla shaped `stick` recipe.
            container.set_item(0, ItemStack::with_count(&OAK_PLANKS, 3));
            container.set_item(3, ItemStack::with_count(&OAK_PLANKS, 3));
        }
        assert!(
            crafter.has_matching_recipe(),
            "two planks in a column craft sticks"
        );
        // Nothing is consumed until `craft` runs.
        assert_eq!(crafter.container.lock().get_item(0).count(), 3);
    }

    #[test]
    fn occupied_slots_cannot_be_disabled() {
        let crafter = test_crafter();
        {
            let mut container = crafter.container.lock();
            container.set_item(0, ItemStack::with_count(&IRON_INGOT, 1));
            container.set_item(1, ItemStack::with_count(&FLINT, 1));
        }
        crafter.set_disabled_slots((1 << 0) | (1 << 8));
        assert_eq!(crafter.disabled_slots(), 1 << 8);
        assert!(crafter.has_matching_recipe());
    }

    #[test]
    fn comparator_counts_occupied_and_disabled_slots() {
        let crafter = test_crafter();
        crafter.set_disabled_slots(1 << 8);
        crafter
            .container
            .lock()
            .set_item(0, ItemStack::with_count(&OAK_PLANKS, 3));
        assert_eq!(crafter.redstone_signal(), 2);
    }

    #[test]
    fn insertion_respects_vanilla_smaller_stack_rule_and_reenables_slots() {
        let crafter = test_crafter();
        {
            let mut container = crafter.container.lock();
            container.set_item(0, ItemStack::with_count(&OAK_PLANKS, 8));
            container.set_item(4, ItemStack::with_count(&OAK_PLANKS, 7));
            // Vanilla also treats every later empty slot as a zero-sized
            // smaller stack. Fill the rest of the tail so only slot 4 changes.
            for slot in 1..9 {
                if slot != 4 {
                    container.set_item(slot, ItemStack::with_count(&OAK_PLANKS, 8));
                }
            }
            assert!(!container.can_place_item(0, &ItemStack::new(&OAK_PLANKS)));
            container.set_item(4, ItemStack::empty());
            assert!(!container.can_place_item(0, &ItemStack::new(&OAK_PLANKS)));
            container.set_item(4, ItemStack::with_count(&STICK, 1));
            assert!(container.can_place_item(0, &ItemStack::new(&OAK_PLANKS)));
            container.set_item(2, ItemStack::empty());
        }
        crafter.set_disabled_slots(1 << 2);
        assert!(
            !crafter
                .container
                .lock()
                .can_place_item(2, &ItemStack::new(&OAK_PLANKS),)
        );
        crafter
            .container
            .lock()
            .set_item(2, ItemStack::new(&OAK_PLANKS));
        assert_eq!(crafter.disabled_slots() & (1 << 2), 0);
    }

    #[test]
    fn triggered_is_a_persistent_edge_latch_not_a_craft_countdown() {
        let crafter = test_crafter();
        assert!(!crafter.has_matching_recipe());
        crafter.set_triggered(true);
        assert_eq!(crafter.triggered(), 1);
        crafter.set_crafting_ticks_remaining(CRAFTING_ANIMATION_TICKS);
        assert_eq!(crafter.triggered(), 1);
        assert_eq!(crafter.crafting_ticks_remaining(), CRAFTING_ANIMATION_TICKS);
        crafter.set_triggered(false);
        assert_eq!(crafter.triggered(), 0);
    }

    #[test]
    fn the_front_face_follows_the_orientation_property() {
        init_vanilla_registry();
        let state = vanilla_blocks::CRAFTER.default_state().set_value(
            &BlockStateProperties::ORIENTATION,
            FrontAndTop::from_front_and_top(Direction::West),
        );
        assert_eq!(
            state.get_value(&BlockStateProperties::ORIENTATION).front(),
            Direction::West,
            "the crafter ejects out of its front face"
        );
    }

    #[test]
    fn the_trigger_counter_starts_at_zero() {
        assert_eq!(test_crafter().triggered(), 0);
    }
}
