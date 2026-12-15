//! Brewing stand block entity.
//!
//! Vanilla `BrewingStandBlockEntity` owns five slots: three potion slots
//! (`0..=2`), the ingredient slot (`3`) and the fuel slot (`4`). One brew takes
//! `400 / speed_multiplier` ticks and consumes one ingredient; one fuel item is
//! worth `uses` brews, both sampled from the item's `minecraft:brewing_fuel`
//! component through the reloadable context-provider registries.

use std::{
    mem,
    sync::{Arc, Weak},
};

use simdnbt::ToNbtTag;
use simdnbt::borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, Direction};
use steel_registry::context_provider::ProviderEvalContext;
use steel_registry::data_components::components::BrewingFuel;
use steel_registry::data_components::vanilla_components;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::recipe::{
    BrewingInput, BrewingRecipe, CachedRecipeCheck, PotionIngredient, vanilla_recipe_types,
};
use steel_registry::vanilla_items::GLASS_BOTTLE;
use steel_registry::{REGISTRY, level_events, vanilla_block_entity_types};
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::random::{Random, legacy_random::LegacyRandom};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, locks::SyncMutex};

use crate::block_entity::{BlockEntity, BlockEntityBase};
use crate::inventory::container::{Container, load_all_items};
use crate::inventory::lock::{ContainerRef, SharedContainer};
use crate::world::World;
use steel_utils::types::UpdateFlags;

/// Number of slots in a brewing stand: three bottles, the ingredient and fuel.
///
/// Vanilla `BrewingStandBlockEntity` has five slots (`0..=2` bottles, `3`
/// ingredient, `4` fuel), not four. The four-slot layout kept the ingredient
/// outside the container, which made the brewing menu (41 slots: 5 container +
/// 36 player) disagree with the block entity it mirrors.
pub const BREWING_STAND_SLOTS: usize = 5;

/// Index of the fuel slot, matching vanilla's `BrewingStandBlockEntity.FUEL_SLOT`.
pub const FUEL_SLOT: usize = 4;

/// Index of the ingredient slot, matching vanilla's `INGREDIENT_SLOT`.
pub const INGREDIENT_SLOT: usize = 3;

/// Number of potion slots, matching `BrewingStandBlockEntity.BREWING_SLOTS`.
pub const POTION_SLOTS: usize = 3;

/// Ticks one brew takes, matching vanilla `BrewingStandBlockEntity.BREW_TIME`.
///
/// A single brew is 400 ticks (20 seconds); the old value of 20 made potions
/// brew twenty times too fast.
pub const BREW_TIME: i32 = 400;

/// Slots a hopper above the stand may fill (vanilla
/// `BrewingStandBlockEntity.SLOTS_FOR_UP`): the ingredient slot only.
const SLOTS_FOR_UP: &[usize] = &[INGREDIENT_SLOT];

/// Slots a hopper below the stand may drain (vanilla `SLOTS_FOR_DOWN`): the
/// three bottle slots plus the ingredient slot (glass-bottle remainders only).
const SLOTS_FOR_DOWN: &[usize] = &[0, 1, 2, INGREDIENT_SLOT];

/// Slots a sideways hopper may fill or drain (vanilla `SLOTS_FOR_SIDES`): the
/// bottles and the fuel.
const SLOTS_FOR_SIDES: &[usize] = &[0, 1, 2, FUEL_SLOT];

/// Vanilla `BrewingStandBlockEntity` default fuel uses.
///
/// `blaze_powder` names `minecraft:brewing/uses_default`, which resolves to 20
/// brews per item. Production code resolves the number through the registry, so
/// this constant only documents the expected value for tests.
#[cfg(test)]
pub const DEFAULT_BREWING_FUEL_USES: i32 = 20;

/// Vanilla `minecraft:brewing/speed_default` — no speed change.
pub const DEFAULT_BREWING_SPEED_MULTIPLIER: f32 = 1.0;

/// Brewing stand state persisted alongside the inventory.
struct BrewingState {
    /// Remaining ticks of the current brew, counting down to zero.
    brew_time: i32,
    /// Total ticks the current brew was started with (vanilla
    /// `totalBrewTime`), used to scale the progress bar.
    total_brew_time: i32,
    /// Remaining fuel units; one unit is one brew operation.
    fuel: i32,
    /// Total units the last fuel item provided (vanilla `totalFuel`).
    total_fuel: i32,
    /// Brewing-speed multiplier of the fuel in use (vanilla
    /// `speedMultiplier`); `<= 0.0` means "default" when a brew starts.
    speed_multiplier: f32,
    /// Item identity of the reagent when the active brew started. Vanilla does
    /// not persist this field; it reconstructs it when loading a positive time.
    ingredient: Option<ItemRef>,
}

/// Brewing stand block entity.
pub struct BrewingStandBlockEntity {
    base: Arc<BlockEntityBase>,
    container: Arc<SyncMutex<BrewingStandContainer>>,
    container_ref: ContainerRef,
    state: SyncMutex<BrewingState>,
    recipe_check: SyncMutex<CachedRecipeCheck<BrewingRecipe, BrewingInput>>,
}

pub(crate) struct BrewingStandContainer {
    items: Vec<ItemStack>,
    level: Weak<World>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `BrewingStandBlockEntity`.
unsafe impl DowncastType for BrewingStandBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/brewing_stand");
}

// SAFETY: This key is owned by Steel and uniquely identifies the independently
// lockable inventory data used by a brewing stand.
unsafe impl DowncastType for BrewingStandContainer {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:container/brewing_stand");
}

impl BrewingStandContainer {
    fn recipes(&self) -> Option<Arc<steel_registry::recipe::RecipeRegistry>> {
        self.level
            .upgrade()?
            .data_resources()
            .map(|resources| Arc::clone(&resources.recipes))
    }
}

impl BrewingStandBlockEntity {
    /// Creates a new brewing stand block entity.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        let base = Arc::new(BlockEntityBase::new(
            &vanilla_block_entity_types::BREWING_STAND,
            level.clone(),
            pos,
            state,
        ));
        let container = Arc::new(SyncMutex::new(BrewingStandContainer {
            items: vec![ItemStack::empty(); BREWING_STAND_SLOTS],
            level,
        }));
        let shared_container: SharedContainer =
            Arc::<SyncMutex<BrewingStandContainer>>::clone(&container);
        Self {
            container_ref: ContainerRef::owned_by_block_entity(shared_container, Arc::clone(&base)),
            base,
            container,
            state: SyncMutex::new(BrewingState {
                brew_time: 0,
                total_brew_time: 0,
                fuel: 0,
                total_fuel: 0,
                speed_multiplier: DEFAULT_BREWING_SPEED_MULTIPLIER,
                ingredient: None,
            }),
            recipe_check: SyncMutex::new(CachedRecipeCheck::new(&vanilla_recipe_types::BREWING)),
        }
    }

    /// Remaining fuel units, matching vanilla's `BrewingStandBlockEntity.fuel`.
    #[must_use]
    pub fn fuel(&self) -> i32 {
        self.state.lock().fuel
    }

    /// Remaining ticks of the current brew.
    #[must_use]
    pub fn brew_time(&self) -> i32 {
        self.state.lock().brew_time
    }

    /// The four values vanilla 26.3 `BrewingStandMenu` publishes as data slots.
    #[must_use]
    pub fn menu_data(&self) -> [i16; 4] {
        // `ClientboundContainerSetDataPacket` writes a Java short, which keeps
        // the low 16 bits rather than clamping datapack-provided values.
        const fn network_short(value: i32) -> i16 {
            value as i16
        }
        let state = self.state.lock();
        [
            network_short(state.brew_time),
            network_short(state.fuel),
            network_short(state.total_brew_time),
            network_short(state.total_fuel),
        ]
    }
}

impl BlockEntity for BrewingStandBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.base
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        let items = {
            let mut container = self.container.lock();
            mem::replace(
                &mut container.items,
                vec![ItemStack::empty(); BREWING_STAND_SLOTS],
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
        let loaded_ingredient = {
            let mut container = self.container.lock();
            container.items.fill(ItemStack::empty());
            load_all_items(nbt_view, &mut container.items);
            container.items[INGREDIENT_SLOT].item
        };
        let mut state = self.state.lock();
        state.brew_time = nbt_view.int("BrewTime").unwrap_or(0);
        state.fuel = nbt_view.int("Fuel").unwrap_or(0);
        state.total_brew_time = nbt_view.int("total_brew_time").unwrap_or(BREW_TIME);
        state.total_fuel = nbt_view.int("total_fuel").unwrap_or(20);
        state.speed_multiplier = nbt_view
            .float_value("speed_multiplier")
            .unwrap_or(DEFAULT_BREWING_SPEED_MULTIPLIER);
        state.ingredient = (state.brew_time > 0).then_some(loaded_ingredient);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        {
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
        }
        let state = self.state.lock();
        // Vanilla 26.3 persists the elapsed brew time and the totals it scales
        // against; `Fuel` stayed the remaining uses.
        nbt.insert("BrewTime", state.brew_time);
        nbt.insert("Fuel", state.fuel);
        nbt.insert("total_brew_time", state.total_brew_time);
        nbt.insert("total_fuel", state.total_fuel);
        nbt.insert("speed_multiplier", NbtTag::Float(state.speed_multiplier));
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.container_ref.clone())
    }

    fn tick(&self, world: &Arc<World>) {
        let pos = self.get_block_pos();
        let mut dropped_remainder = None;
        let needs_refuel = self.state.lock().fuel <= 0;
        if needs_refuel {
            let refueled = {
                let mut container = self.container.lock();
                let fuel_slot = &mut container.items[FUEL_SLOT];
                if Self::fuel_component(fuel_slot).is_some() {
                    // Vanilla samples both providers from the same loot-context
                    // random source. Steel has no persistent ServerLevel RNG yet,
                    // so seed a Java-compatible source at runtime and share it
                    // across the two draws instead of replaying seed 0 forever.
                    let mut random = LegacyRandom::from_seed(rand::random());
                    let uses = Self::fuel_uses_with_random(fuel_slot, &mut random);
                    let speed = Self::fuel_speed_multiplier_with_random(fuel_slot, &mut random);
                    let remainder = fuel_slot.item.get_crafting_remainder();
                    fuel_slot.shrink(1);
                    if !remainder.is_empty() {
                        if fuel_slot.is_empty() {
                            *fuel_slot = remainder;
                        } else {
                            dropped_remainder = Some(remainder);
                        }
                    } else if fuel_slot.is_empty() {
                        *fuel_slot = ItemStack::empty();
                    }
                    Some((uses, speed))
                } else {
                    None
                }
            };
            if let Some((uses, speed)) = refueled {
                let mut state = self.state.lock();
                state.fuel = uses;
                state.total_fuel = uses;
                state.speed_multiplier = speed;
                drop(state);
                self.container_ref.mark_changed();
            }
        }
        if let Some(remainder) = dropped_remainder {
            world.drop_item_stack(pos, remainder);
        }

        let brewable = self.can_brew();
        let ingredient = self.container.lock().items[INGREDIENT_SLOT].item;
        let mut state = self.state.lock();
        if state.brew_time > 0 {
            state.brew_time -= 1;
            let finished = state.brew_time == 0;
            if finished && brewable {
                drop(state);
                self.brew(world, pos);
            } else {
                if !brewable || state.ingredient != Some(ingredient) {
                    state.brew_time = 0;
                }
                drop(state);
                self.container_ref.mark_changed();
            }
        } else if brewable && state.fuel > 0 {
            state.fuel -= 1;
            let multiplier = if state.speed_multiplier > 0.0 {
                state.speed_multiplier
            } else {
                DEFAULT_BREWING_SPEED_MULTIPLIER
            };
            state.brew_time = ((BREW_TIME as f32) / multiplier).ceil() as i32;
            state.total_brew_time = state.brew_time;
            state.ingredient = Some(ingredient);
            drop(state);
            self.container_ref.mark_changed();
        } else {
            drop(state);
        }

        // Vanilla performs this after both the active-brew and idle branches.
        self.sync_bottle_properties(world, pos);
    }
}

impl BrewingStandBlockEntity {
    /// Vanilla `BrewingStandBlockEntity.isBrewable`: a known reagent and at
    /// least one nonempty bottle slot with an exact matching brewing recipe.
    fn can_brew(&self) -> bool {
        let container = self.container.lock();
        let snapshot = container.recipes();
        let recipes = snapshot.as_ref().map_or(&REGISTRY.recipes, Arc::as_ref);
        let reagent = &container.items[INGREDIENT_SLOT];
        if reagent.is_empty() || !recipes.is_brewing_reagent(reagent) {
            return false;
        }
        let mut recipe_check = self.recipe_check.lock();
        container.items[..POTION_SLOTS]
            .iter()
            .filter(|stack| !stack.is_empty())
            .any(|stack| {
                recipe_check
                    .find_match(recipes, &BrewingInput::new(stack.clone(), reagent.clone()))
                    .is_some()
            })
    }

    /// The `minecraft:brewing_fuel` component of a stack, if it carries one.
    ///
    /// Vanilla reads both fuel numbers out of this component and resolves them
    /// through the reloadable `context_int_provider` / `context_float_provider`
    /// registries (`minecraft:brewing/uses_default`,
    /// `minecraft:brewing/speed_default`).
    fn fuel_component(stack: &ItemStack) -> Option<&BrewingFuel> {
        if stack.is_empty() {
            return None;
        }
        stack.get(vanilla_components::BREWING_FUEL)
    }

    /// Vanilla `BrewingStandBlockEntity.getUses`: how many brews a fuel item
    /// provides.
    ///
    /// The value comes from the item's `minecraft:brewing_fuel` component, whose
    /// `uses` field is a resolvable number provider sampled against an empty
    /// context, as vanilla `BrewingStandBlockEntity.getUses` does. An item
    /// without the component, or a provider that cannot be resolved, yields
    /// zero so nothing unexpected burns.
    #[cfg(test)]
    fn fuel_uses(stack: &ItemStack) -> i32 {
        Self::fuel_uses_with_random(stack, &mut LegacyRandom::from_seed(rand::random()))
    }

    fn fuel_uses_with_random(stack: &ItemStack, random: &mut impl Random) -> i32 {
        let Some(fuel) = Self::fuel_component(stack) else {
            return 0;
        };
        let context: ProviderEvalContext<'_> = ProviderEvalContext::default();
        fuel.uses.sample(&context, random).unwrap_or(0)
    }

    /// Vanilla `BrewingStandBlockEntity.getSpeedMultiplier`.
    ///
    /// Resolved exactly like [`Self::fuel_uses`]. A missing provider value uses
    /// Vanilla's `1.0` fallback; non-positive values fall back when a brew starts.
    #[cfg(test)]
    fn fuel_speed_multiplier(stack: &ItemStack) -> f32 {
        Self::fuel_speed_multiplier_with_random(stack, &mut LegacyRandom::from_seed(rand::random()))
    }

    fn fuel_speed_multiplier_with_random(stack: &ItemStack, random: &mut impl Random) -> f32 {
        let Some(fuel) = Self::fuel_component(stack) else {
            return 0.0;
        };
        let context: ProviderEvalContext<'_> = ProviderEvalContext::default();
        fuel.speed_multiplier
            .sample(&context, random)
            .unwrap_or(DEFAULT_BREWING_SPEED_MULTIPLIER)
    }

    /// Mirrors the three bottle slots into the block's `has_bottle_*` states,
    /// as vanilla `BrewingStandBlockEntity.serverTick` does every tick.
    fn sync_bottle_properties(&self, world: &Arc<World>, pos: BlockPos) {
        let occupancy = {
            let container = self.container.lock();
            [
                !container.items[0].is_empty(),
                !container.items[1].is_empty(),
                !container.items[2].is_empty(),
            ]
        };
        let mut state = self.base.block_state();
        let mut changed = false;
        for (index, property) in [
            BlockStateProperties::HAS_BOTTLE_0,
            BlockStateProperties::HAS_BOTTLE_1,
            BlockStateProperties::HAS_BOTTLE_2,
        ]
        .into_iter()
        .enumerate()
        {
            if state.get_value(&property) != occupancy[index] {
                state = state.set_value(&property, occupancy[index]);
                changed = true;
            }
        }
        if changed {
            world.set_block(pos, state, UpdateFlags::UPDATE_CLIENTS);
        }
    }

    /// Vanilla `BrewingStandBlockEntity.doBrew`: assembles complete output
    /// templates, consumes one reagent (including its crafting remainder), and
    /// emits the brewing event. The caller has already established brewability.
    fn brew(&self, world: &Arc<World>, pos: BlockPos) {
        let resources = world.data_resources();
        let recipes = resources
            .as_ref()
            .map_or(&REGISTRY.recipes, |resources| resources.recipes.as_ref());
        let dropped_remainder = {
            let mut container = self.container.lock();
            let reagent = container.items[INGREDIENT_SLOT].clone();
            if reagent.is_empty() {
                return;
            }
            let mut recipe_check = self.recipe_check.lock();
            for bottle in container.items.iter_mut().take(POTION_SLOTS) {
                let input = BrewingInput::new(bottle.clone(), reagent.clone());
                if let Some(recipe) = recipe_check.find_match(recipes, &input) {
                    *bottle = recipe.data().assemble();
                }
            }
            drop(recipe_check);

            let ingredient = &mut container.items[INGREDIENT_SLOT];
            let remainder = ingredient.item.get_crafting_remainder();
            ingredient.shrink(1);
            if remainder.is_empty() {
                if ingredient.is_empty() {
                    *ingredient = ItemStack::empty();
                }
                None
            } else if ingredient.is_empty() {
                *ingredient = remainder;
                None
            } else {
                Some(remainder)
            }
        };
        if let Some(remainder) = dropped_remainder {
            world.drop_item_stack(pos, remainder);
        }
        self.container_ref.mark_changed();
        world.level_event(level_events::SOUND_BREWING_STAND_BREW, pos, 0, None);
    }
}

impl Container for BrewingStandContainer {
    fn items(&self) -> &[ItemStack] {
        &self.items
    }

    fn items_mut(&mut self) -> &mut [ItemStack] {
        &mut self.items
    }

    fn get_container_size(&self) -> usize {
        BREWING_STAND_SLOTS
    }

    fn set_item(&mut self, slot: usize, mut stack: ItemStack) {
        if slot < BREWING_STAND_SLOTS {
            let max_stack_size = self.get_max_stack_size_for_item(&stack);
            if !stack.is_empty() && stack.count() > max_stack_size {
                stack.set_count(max_stack_size);
            }
            self.items[slot] = stack;
        }
    }

    fn get_max_stack_size(&self) -> i32 {
        // Bottle stacks have item max-stack-size 1; reagents and fuel stack to 64.
        64
    }

    fn set_changed(&mut self) {}

    /// Vanilla `BrewingStandBlockEntity.canPlaceItem`.
    ///
    /// Fuel requires `minecraft:brewing_fuel`; reagents use the recipe property
    /// set; bottle slots accept potion inputs only while empty.
    fn can_place_item(&self, slot: usize, stack: &ItemStack) -> bool {
        let snapshot = self.recipes();
        let recipes = snapshot.as_ref().map_or(&REGISTRY.recipes, Arc::as_ref);
        match slot {
            FUEL_SLOT => stack.get(vanilla_components::BREWING_FUEL).is_some(),
            INGREDIENT_SLOT => recipes.is_brewing_reagent(stack),
            0..=2 => self.items[slot].is_empty() && PotionIngredient::is_potion_input(stack),
            _ => false,
        }
    }

    /// Vanilla `BrewingStandBlockEntity.getSlotsForFace`.
    ///
    /// Hoppers above may only insert into the ingredient slot, side hoppers feed
    /// the three bottle slots and the fuel slot, and a hopper below may pull from
    /// the bottles or a glass-bottle reagent remainder.
    fn slots_for_face(&self, direction: Direction) -> Option<&'static [usize]> {
        Some(match direction {
            Direction::Up => SLOTS_FOR_UP,
            Direction::Down => SLOTS_FOR_DOWN,
            _ => SLOTS_FOR_SIDES,
        })
    }

    fn can_place_item_through_face(
        &self,
        slot: usize,
        stack: &ItemStack,
        _direction: Direction,
    ) -> bool {
        self.can_place_item(slot, stack)
    }

    fn can_take_item_through_face(
        &self,
        slot: usize,
        stack: &ItemStack,
        _direction: Direction,
    ) -> bool {
        slot != INGREDIENT_SLOT || stack.is(&GLASS_BOTTLE)
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::context_provider::{ResolvableFloat, ResolvableInt};
    use steel_registry::vanilla_items::NETHER_WART;
    use steel_registry::vanilla_items::POTION;
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_items};
    use steel_utils::{Downcast as _, Identifier};

    use super::*;

    fn test_brewing_stand() -> BrewingStandBlockEntity {
        init_vanilla_registry();
        BrewingStandBlockEntity::new(
            Weak::new(),
            BlockPos::new(1, 2, 3),
            vanilla_blocks::BREWING_STAND.default_state(),
        )
    }

    #[test]
    fn brewing_stand_has_five_slots() {
        let brewing_stand = test_brewing_stand();
        assert_eq!(
            brewing_stand.container.lock().items.len(),
            BREWING_STAND_SLOTS
        );
        // Vanilla layout: 0..=2 bottles, 3 ingredient, 4 fuel.
        assert_eq!(BREWING_STAND_SLOTS, 5);
        assert_eq!(INGREDIENT_SLOT, 3);
        assert_eq!(FUEL_SLOT, 4);
    }

    #[test]
    fn the_fuel_slot_accepts_a_stack_and_the_sides_reach_it() {
        let brewing_stand = test_brewing_stand();
        brewing_stand.container.lock().set_item(
            FUEL_SLOT,
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 5),
        );
        assert_eq!(
            brewing_stand.container.lock().get_item(FUEL_SLOT).count(),
            5
        );
        // Vanilla exposes the fuel slot to side hoppers only.
        let container = brewing_stand.container.lock();
        let powder = ItemStack::new(&vanilla_items::BLAZE_POWDER);
        assert!(container.can_place_item_through_face(FUEL_SLOT, &powder, Direction::East));
        // Face predicates do not replace `slots_for_face` filtering in Vanilla.
        assert!(container.can_place_item_through_face(FUEL_SLOT, &powder, Direction::Up));
        assert!(container.can_take_item_through_face(FUEL_SLOT, &powder, Direction::Down));
        assert!(!container.can_place_item(FUEL_SLOT, &ItemStack::new(&vanilla_items::STONE)));
    }

    /// Vanilla `BrewingStandBlockEntity.getSlotsForFace`.
    #[test]
    fn face_slots_match_vanilla() {
        let brewing_stand = test_brewing_stand();
        let container = brewing_stand.container.lock();
        assert_eq!(
            container.slots_for_face(Direction::Up),
            Some(&[INGREDIENT_SLOT][..])
        );
        assert_eq!(
            container.slots_for_face(Direction::Down),
            Some(&[0, 1, 2, INGREDIENT_SLOT][..])
        );
        assert_eq!(
            container.slots_for_face(Direction::North),
            Some(&[0, 1, 2, FUEL_SLOT][..])
        );
    }

    #[test]
    fn state_defaults_to_idle() {
        let brewing_stand = test_brewing_stand();
        assert_eq!(brewing_stand.brew_time(), 0);
        assert_eq!(brewing_stand.fuel(), 0);
        assert_eq!(brewing_stand.menu_data(), [0, 0, 0, 0]);
        assert_eq!(
            brewing_stand.state.lock().speed_multiplier,
            DEFAULT_BREWING_SPEED_MULTIPLIER
        );
    }

    #[test]
    fn brew_time_and_fuel_round_trip() {
        let brewing_stand = test_brewing_stand();
        {
            let mut state = brewing_stand.state.lock();
            state.brew_time = 12;
            state.fuel = 7;
        }
        assert_eq!(brewing_stand.brew_time(), 12);
        assert_eq!(brewing_stand.fuel(), 7);
    }

    #[test]
    fn the_ingredient_slot_starts_empty() {
        let brewing_stand = test_brewing_stand();
        assert!(
            brewing_stand
                .container
                .lock()
                .get_item(INGREDIENT_SLOT)
                .is_empty()
        );
    }

    /// A single brew takes 400 ticks in vanilla; the old constant of 20 ran
    /// potions twenty times too fast.
    #[test]
    fn one_brew_takes_vanilla_400_ticks() {
        assert_eq!(BREW_TIME, 400);
    }

    /// Reagent and bottle placement come from recipe property sets plus the
    /// `brewing_potion_inputs` item tag, not from a static potion mix table.
    #[test]
    fn recipe_property_sets_drive_reagent_and_bottle_slots() {
        let stand = test_brewing_stand();
        let container = stand.container.lock();
        let mut water = ItemStack::new(&vanilla_items::POTION);
        water.set_potion(&Identifier::vanilla_static("water"));
        assert!(!REGISTRY.recipes.is_brewing_reagent(&water));
        assert!(
            !REGISTRY
                .recipes
                .is_brewing_reagent(&ItemStack::new(&vanilla_items::GLASS_BOTTLE))
        );
        for item in [
            &*vanilla_items::NETHER_WART,
            &*vanilla_items::REDSTONE,
            &*vanilla_items::GUNPOWDER,
            &*vanilla_items::DRAGON_BREATH,
        ] {
            assert!(container.can_place_item(INGREDIENT_SLOT, &ItemStack::new(item)));
        }
        assert!(container.can_place_item(0, &water));
        assert!(container.can_place_item(0, &ItemStack::new(&vanilla_items::GLASS_BOTTLE)));
    }

    #[test]
    fn brewing_requires_fuel_and_a_recipe() {
        let brewing_stand = test_brewing_stand();
        assert!(!brewing_stand.can_brew(), "an empty stand cannot brew");

        // Nether wart over a water bottle is a valid recipe, but without fuel the
        // ticker will not start a brew.
        let mut water = ItemStack::new(&POTION);
        water.set_potion(&steel_utils::Identifier::new("minecraft", "water"));
        brewing_stand.container.lock().set_item(0, water);
        brewing_stand
            .container
            .lock()
            .set_item(INGREDIENT_SLOT, ItemStack::with_count(&NETHER_WART, 1));
        assert!(brewing_stand.can_brew());
        assert_eq!(brewing_stand.fuel(), 0);
    }

    /// Vanilla derives fuel uses from the `minecraft:brewing_fuel` component, so
    /// blaze powder is fuel and anything without the component is not.
    #[test]
    fn fuel_uses_come_from_the_brewing_fuel_component() {
        init_vanilla_registry();
        assert_eq!(
            BrewingStandBlockEntity::fuel_uses(&ItemStack::new(&vanilla_items::BLAZE_POWDER)),
            DEFAULT_BREWING_FUEL_USES
        );
        assert_eq!(
            BrewingStandBlockEntity::fuel_uses(&ItemStack::new(&vanilla_items::STONE)),
            0
        );
        assert_eq!(BrewingStandBlockEntity::fuel_uses(&ItemStack::empty()), 0);
    }

    /// Vanilla resolves `brewing_fuel.uses` through the reloadable
    /// `context_int_provider` registry, so an inline constant and a component
    /// patch both change how long one fuel item lasts.
    #[test]
    fn fuel_uses_follow_the_resolved_component_values() {
        init_vanilla_registry();
        let mut powder = ItemStack::new(&vanilla_items::BLAZE_POWDER);
        powder.set(
            vanilla_components::BREWING_FUEL,
            BrewingFuel::new(
                ResolvableInt::constant(3),
                ResolvableFloat::constant(DEFAULT_BREWING_SPEED_MULTIPLIER),
            ),
        );
        assert_eq!(BrewingStandBlockEntity::fuel_uses(&powder), 3);

        // An unresolved provider produces zero uses. Vanilla still consumes the
        // component-bearing fuel item, but zero fuel cannot start a brew.
        let mut broken = ItemStack::new(&vanilla_items::BLAZE_POWDER);
        broken.set(
            vanilla_components::BREWING_FUEL,
            BrewingFuel::new(
                ResolvableInt::reference(Identifier::vanilla_static("brewing/not_a_provider")),
                ResolvableFloat::constant(DEFAULT_BREWING_SPEED_MULTIPLIER),
            ),
        );
        assert_eq!(BrewingStandBlockEntity::fuel_uses(&broken), 0);
    }

    /// Vanilla `BrewingStandBlockEntity.getSpeedMultiplier` divides the 400-tick
    /// brew time by the resolved component value.
    #[test]
    fn fuel_speed_multiplier_comes_from_the_resolved_component() {
        init_vanilla_registry();
        assert!(
            (BrewingStandBlockEntity::fuel_speed_multiplier(&ItemStack::new(
                &vanilla_items::BLAZE_POWDER
            )) - DEFAULT_BREWING_SPEED_MULTIPLIER)
                .abs()
                < f32::EPSILON
        );
        assert!(
            BrewingStandBlockEntity::fuel_speed_multiplier(&ItemStack::new(&vanilla_items::STONE))
                .abs()
                < f32::EPSILON
        );
        assert!(
            BrewingStandBlockEntity::fuel_speed_multiplier(&ItemStack::empty()).abs()
                < f32::EPSILON
        );

        let mut powder = ItemStack::new(&vanilla_items::BLAZE_POWDER);
        powder.set(
            vanilla_components::BREWING_FUEL,
            BrewingFuel::new(
                ResolvableInt::constant(DEFAULT_BREWING_FUEL_USES),
                ResolvableFloat::constant(4.0),
            ),
        );
        assert!(
            (BrewingStandBlockEntity::fuel_speed_multiplier(&powder) - 4.0).abs() < f32::EPSILON
        );
        // Vanilla `Math.ceil(400 / 4)`.
        assert_eq!(((BREW_TIME as f32) / 4.0).ceil() as i32, 100);
    }

    fn fill_stand_for_brew(
        stand: &BrewingStandBlockEntity,
        reagent: ItemStack,
        reagent_count: i32,
    ) {
        let mut water = ItemStack::new(&vanilla_items::POTION);
        water.set_potion(&Identifier::vanilla_static("water"));
        let mut reagent = reagent;
        reagent.set_count(reagent_count);
        let mut container = stand.container.lock();
        container.set_item(0, water);
        container.set_item(INGREDIENT_SLOT, reagent);
        container.set_item(FUEL_SLOT, ItemStack::new(&vanilla_items::BLAZE_POWDER));
    }

    #[test]
    fn live_brew_assembles_splash_and_lingering_container_transitions() {
        use crate::bootstrap::init_globals;
        use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
        use steel_utils::ChunkPos;

        init_globals();
        let fixture = fresh_test_world("brewing_datapack_container_transitions");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(1, 64, 1);
        world.set_block(
            pos,
            vanilla_blocks::BREWING_STAND.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let holder = world.get_block_entity(pos).expect("brewing stand entity");
        let stand = holder
            .downcast_ref::<BrewingStandBlockEntity>()
            .expect("brewing stand type");
        fill_stand_for_brew(stand, ItemStack::new(&vanilla_items::GUNPOWDER), 2);
        for _ in 0..=BREW_TIME {
            stand.tick(world);
        }
        {
            let container = stand.container.lock();
            let splash = container.get_item(0);
            assert!(splash.is(&vanilla_items::SPLASH_POTION));
            assert_eq!(
                splash.potion_key(),
                Some(Identifier::vanilla_static("water"))
            );
            assert_eq!(container.get_item(INGREDIENT_SLOT).count(), 1);
        }

        stand.container.lock().set_item(
            INGREDIENT_SLOT,
            ItemStack::new(&vanilla_items::DRAGON_BREATH),
        );
        for _ in 0..=BREW_TIME {
            stand.tick(world);
        }
        let container = stand.container.lock();
        let lingering = container.get_item(0);
        assert!(lingering.is(&vanilla_items::LINGERING_POTION));
        assert_eq!(
            lingering.potion_key(),
            Some(Identifier::vanilla_static("water"))
        );
        // `Items.DRAGON_BREATH` declares `craftRemainder(GLASS_BOTTLE)`;
        // Vanilla `doBrew` places it in the exhausted ingredient slot.
        let remainder = container.get_item(INGREDIENT_SLOT);
        assert!(remainder.is(&vanilla_items::GLASS_BOTTLE));
        assert_eq!(remainder.count(), 1);
        assert_eq!(stand.fuel(), 18);
    }

    #[test]
    fn active_brew_cancels_when_reagent_item_identity_changes() {
        use crate::bootstrap::init_globals;
        use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
        use steel_utils::ChunkPos;

        init_globals();
        let fixture = fresh_test_world("brewing_reagent_identity_cancellation");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let pos = BlockPos::new(1, 64, 1);
        world.set_block(
            pos,
            vanilla_blocks::BREWING_STAND.default_state(),
            UpdateFlags::UPDATE_ALL,
        );
        let holder = world.get_block_entity(pos).expect("brewing stand entity");
        let stand = holder
            .downcast_ref::<BrewingStandBlockEntity>()
            .expect("brewing stand type");
        fill_stand_for_brew(stand, ItemStack::new(&vanilla_items::NETHER_WART), 1);
        stand.tick(world);
        assert_eq!(stand.brew_time(), BREW_TIME);
        assert_eq!(stand.fuel(), 19);

        // Both reagents are valid over water, but Vanilla compares the item that
        // started the operation and cancels on the following tick.
        stand
            .container
            .lock()
            .set_item(INGREDIENT_SLOT, ItemStack::new(&vanilla_items::REDSTONE));
        stand.tick(world);
        assert_eq!(stand.brew_time(), 0);
        assert_eq!(stand.fuel(), 19);
        assert_eq!(
            stand.container.lock().get_item(0).potion_key(),
            Some(Identifier::vanilla_static("water"))
        );
    }
}
