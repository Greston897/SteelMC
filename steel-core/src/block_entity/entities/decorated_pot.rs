//! Decorated pot block entity.
//!
//! Vanilla `DecoratedPotBlockEntity` is a one-slot `ContainerSingleItem` with
//! independent face decorations, a wobble block event, and structure-loot state.

use std::mem::take;
use std::sync::{Arc, Weak};

use simdnbt::borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::{NbtCompound, NbtTag};
use simdnbt::{FromNbtTag as _, ToNbtTag as _};
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::data_components::vanilla_components::{CONTAINER, POT_DECORATIONS};
use steel_registry::data_components::{
    DataComponentMap, ItemContainerContents, components::PotDecorations,
};
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::{ItemStackTemplate, vanilla_block_entity_types};
use steel_utils::locks::{IntoShared as _, Shared};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, locks::SyncMutex};

use crate::block_entity::randomizable_container::RandomizableContainer;
use crate::block_entity::{BlockEntity, BlockEntityBase, ImplicitComponentGetter};
use crate::inventory::container::Container;
use crate::inventory::lock::{ContainerRef, SharedContainer};
use crate::world::World;

/// Number of faces on a decorated pot.
pub const DECORATED_POT_SIDES: usize = 4;
/// Vanilla `DecoratedPotBlockEntity.EVENT_POT_WOBBLES`.
pub const EVENT_POT_WOBBLES: i32 = 1;

/// Client wobble animation selected by block event `1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WobbleStyle {
    /// Successful insertion; animates for seven ticks.
    Positive = 0,
    /// Empty-hand or rejected insertion; animates for ten ticks.
    Negative = 1,
}

impl WobbleStyle {
    /// Duration of the corresponding client animation in game ticks.
    #[must_use]
    pub const fn duration_ticks(self) -> i32 {
        match self {
            Self::Positive => 7,
            Self::Negative => 10,
        }
    }

    const fn from_event_data(data: i32) -> Option<Self> {
        match data {
            0 => Some(Self::Positive),
            1 => Some(Self::Negative),
            _ => None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct WobbleState {
    started_at_tick: i64,
    last_style: Option<WobbleStyle>,
}

/// Independently lockable storage for the pot's single content stack.
struct DecoratedPotContainer {
    items: [ItemStack; 1],
}

// SAFETY: This key is owned by Steel and uniquely identifies pot storage.
unsafe impl DowncastType for DecoratedPotContainer {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:container/decorated_pot");
}

/// Decorated pot block entity.
pub struct DecoratedPotBlockEntity {
    base: Arc<BlockEntityBase>,
    decorations: SyncMutex<PotDecorations>,
    container: Shared<DecoratedPotContainer>,
    container_ref: ContainerRef,
    loot: SyncMutex<RandomizableContainer>,
    wobble: SyncMutex<WobbleState>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `DecoratedPotBlockEntity`.
unsafe impl DowncastType for DecoratedPotBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/decorated_pot");
}

impl DecoratedPotBlockEntity {
    /// Creates a new decorated pot block entity.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        let base = Arc::new(BlockEntityBase::new(
            &vanilla_block_entity_types::DECORATED_POT,
            level,
            pos,
            state,
        ));
        let container = DecoratedPotContainer {
            items: [ItemStack::empty()],
        }
        .into_shared();
        let shared_container: SharedContainer =
            Arc::<SyncMutex<DecoratedPotContainer>>::clone(&container);
        Self {
            container_ref: ContainerRef::owned_by_block_entity(shared_container, Arc::clone(&base)),
            base,
            decorations: SyncMutex::new(PotDecorations::EMPTY),
            container,
            loot: SyncMutex::new(RandomizableContainer::none()),
            wobble: SyncMutex::new(WobbleState::default()),
        }
    }

    /// Vanilla `DecoratedPotBlockEntity.getDecorations`.
    #[must_use]
    pub fn decorations(&self) -> PotDecorations {
        self.decorations.lock().clone()
    }

    /// Replaces all four face decorations and marks the entity changed.
    pub fn set_decorations(&self, decorations: PotDecorations) {
        *self.decorations.lock() = decorations;
        self.set_changed();
    }

    /// Compatibility accessor in Vanilla NBT order: back, left, right, front.
    #[must_use]
    pub fn item_on_side(&self, side: usize) -> ItemStack {
        let decorations = self.decorations.lock();
        let template = match side {
            0 => decorations.back(),
            1 => decorations.left(),
            2 => decorations.right(),
            3 => decorations.front(),
            _ => None,
        };
        template.map_or_else(ItemStack::empty, ItemStackTemplate::create)
    }

    /// Compatibility setter in Vanilla NBT order: back, left, right, front.
    pub fn set_item_on_side(&self, side: usize, item: ItemStack) {
        if side >= DECORATED_POT_SIDES {
            return;
        }
        let template = if item.is_empty() {
            None
        } else {
            let Ok(template) = ItemStackTemplate::from_stack(&item.copy_with_count(1)) else {
                return;
            };
            Some(template)
        };
        let mut decorations = self.decorations.lock();
        let mut sides = [
            decorations.back().cloned(),
            decorations.left().cloned(),
            decorations.right().cloned(),
            decorations.front().cloned(),
        ];
        sides[side] = template;
        let [back, left, right, front] = sides;
        *decorations = PotDecorations::new(back, left, right, front);
        drop(decorations);
        self.set_changed();
    }

    /// Dynamic sherd drops in Vanilla's left, back, front, right order.
    #[must_use]
    pub fn dynamic_sherds(&self) -> [ItemStack; DECORATED_POT_SIDES] {
        let decorations = self.decorations.lock();
        [
            decorations.left(),
            decorations.back(),
            decorations.front(),
            decorations.right(),
        ]
        .map(|template| template.map_or_else(ItemStack::empty, ItemStackTemplate::create))
    }

    /// Loot table key assigned at generation, if any.
    #[must_use]
    pub fn loot_table(&self) -> Option<String> {
        self.loot.lock().loot_table().map(ToString::to_string)
    }

    /// Vanilla `RandomizableContainer.unpackLootTable`.
    pub fn unpack_loot(&self) -> bool {
        if !self.loot.lock().has_loot_table() {
            return false;
        }
        let Some(world) = self.get_level() else {
            return false;
        };
        // Keep the container -> loot lock order used by save and unpack paths.
        let mut container = self.container.lock();
        let mut loot = self.loot.lock();
        loot.unpack_loot_table(&mut container.items, &world)
    }

    /// Returns a copy of the contained stack, unpacking structure loot first.
    #[must_use]
    pub fn the_item(&self) -> ItemStack {
        self.unpack_loot();
        self.container.lock().items[0].clone()
    }

    /// Replaces the contained stack, unpacking structure loot first.
    pub fn set_the_item(&self, item: ItemStack) {
        self.unpack_loot();
        self.container.lock().items[0] = item;
        self.container_ref.mark_changed();
    }

    /// Atomically consumes one matching held item into the pot.
    ///
    /// Returns the used item and the resulting `(count, max_stack_size)` used
    /// by Vanilla's insert-stat and pitch formulas.
    pub fn insert_one(
        &self,
        held: &mut ItemStack,
        has_infinite_materials: bool,
    ) -> Option<(ItemRef, i32, i32)> {
        if held.is_empty() {
            return None;
        }
        self.unpack_loot();
        let inserted = {
            let mut container = self.container.lock();
            let pot_item = &mut container.items[0];
            if !pot_item.is_empty()
                && (!ItemStack::is_same_item_same_components(pot_item, held)
                    || pot_item.count() >= pot_item.max_stack_size())
            {
                return None;
            }

            let used_item = held.item();
            let awarded = held.consume_and_return(1, has_infinite_materials);
            if pot_item.is_empty() {
                let max_stack_size = awarded.max_stack_size();
                *pot_item = awarded;
                (used_item, 1, max_stack_size)
            } else {
                pot_item.grow(1);
                (used_item, pot_item.count(), pot_item.max_stack_size())
            }
        };
        self.container_ref.mark_changed();
        Some(inserted)
    }

    /// Starts the client wobble through Vanilla block event `(1, ordinal)`.
    pub fn wobble(&self, style: WobbleStyle) {
        let Some(world) = self.get_level() else {
            return;
        };
        world.block_event(
            self.get_block_pos(),
            self.get_block_state().get_block(),
            EVENT_POT_WOBBLES,
            style as i32,
        );
    }

    /// Last server-observed wobble tick and style, if a valid event arrived.
    #[must_use]
    pub fn wobble_state(&self) -> Option<(i64, WobbleStyle)> {
        let state = *self.wobble.lock();
        state.last_style.map(|style| (state.started_at_tick, style))
    }

    fn container_contents(&self) -> ItemContainerContents {
        let container = self.container.lock();
        let Ok(template) = ItemStackTemplate::from_stack(&container.items[0]) else {
            return ItemContainerContents::empty();
        };
        ItemContainerContents::new(vec![Some(template)])
            .expect("a decorated pot's single slot is within the component limit")
    }
}

impl BlockEntity for DecoratedPotBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.base
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        // Vanilla's default BlockEntity.preRemoveSideEffects spills only the
        // Container contents. Sherds come exclusively from cracked block loot.
        self.unpack_loot();
        let item = take(&mut self.container.lock().items[0]);
        if !item.is_empty()
            && let Some(world) = self.get_level()
        {
            world.drop_item_stack(pos, item);
        }
    }

    fn trigger_event(&self, event: i32, data: i32) -> bool {
        let Some(world) = self.get_level() else {
            return false;
        };
        if event != EVENT_POT_WOBBLES {
            return false;
        }
        let Some(style) = WobbleStyle::from_event_data(data) else {
            return false;
        };
        *self.wobble.lock() = WobbleState {
            started_at_tick: world.game_time(),
            last_style: Some(style),
        };
        true
    }

    fn load_additional(&self, nbt: &BorrowedNbtCompound<'_>) {
        let view: NbtCompoundView<'_, '_> = nbt.into();
        *self.decorations.lock() = view
            .get("sherds")
            .and_then(PotDecorations::from_nbt_tag)
            .unwrap_or(PotDecorations::EMPTY);

        RandomizableContainer::load_from_nbt(view, &self.loot);
        let item = if self.loot.lock().has_loot_table() {
            ItemStack::empty()
        } else {
            view.compound("item")
                .and_then(|item| ItemStack::from_borrowed_compound(&item))
                .unwrap_or_else(ItemStack::empty)
        };
        self.container.lock().items[0] = item;
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        let decorations = self.decorations.lock().clone();
        if decorations != PotDecorations::EMPTY {
            nbt.insert("sherds", decorations.to_nbt_tag());
        }

        let container = self.container.lock();
        let loot = self.loot.lock();
        if loot.has_loot_table() {
            loot.save_to_nbt(nbt);
        } else if !container.items[0].is_empty()
            && let NbtTag::Compound(item) = container.items[0].clone().to_nbt_tag()
        {
            nbt.insert("item", item);
        }
    }

    fn remove_components_from_tag(&self, nbt: &mut NbtCompound) {
        nbt.remove("sherds");
        nbt.remove("item");
    }

    fn get_update_tag(&self) -> Option<NbtCompound> {
        Some(self.save_custom_only())
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.container_ref.clone())
    }

    fn unpack_loot_table(&self) {
        self.unpack_loot();
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        *self.decorations.lock() =
            components.get_or_default(POT_DECORATIONS, PotDecorations::EMPTY);
        let contents = components.get_or_default(CONTAINER, ItemContainerContents::empty());
        self.container.lock().items[0] = contents
            .items()
            .first()
            .and_then(Option::as_ref)
            .map_or_else(ItemStack::empty, ItemStackTemplate::create);
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        components.set(POT_DECORATIONS, Some(self.decorations()));
        components.set(CONTAINER, Some(self.container_contents()));
    }
}

impl Container for DecoratedPotContainer {
    fn items(&self) -> &[ItemStack] {
        &self.items
    }

    fn items_mut(&mut self) -> &mut [ItemStack] {
        &mut self.items
    }

    fn get_container_size(&self) -> usize {
        1
    }

    fn set_item(&mut self, slot: usize, mut stack: ItemStack) {
        if slot == 0 {
            let max_stack_size = self.get_max_stack_size_for_item(&stack);
            if !stack.is_empty() && stack.count() > max_stack_size {
                stack.set_count(max_stack_size);
            }
            self.items[0] = stack;
        }
    }

    fn remove_item(&mut self, slot: usize, count: i32) -> ItemStack {
        if slot == 0 && count > 0 {
            self.items[0].split(count)
        } else {
            ItemStack::empty()
        }
    }

    fn remove_item_no_update(&mut self, slot: usize) -> ItemStack {
        self.remove_item(slot, self.get_max_stack_size())
    }

    fn set_changed(&mut self) {}
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use steel_registry::data_components::components::{BlockEntityData, CustomData};
    use steel_registry::data_components::vanilla_components::{
        BLOCK_ENTITY_DATA, MAX_STACK_SIZE, REPAIR_COST,
    };
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_items};
    use steel_utils::Identifier;

    use super::*;

    fn empty_pot() -> DecoratedPotBlockEntity {
        init_vanilla_registry();
        DecoratedPotBlockEntity::new(
            Weak::new(),
            BlockPos::new(0, 0, 0),
            vanilla_blocks::DECORATED_POT.default_state(),
        )
    }

    fn four_decorations() -> PotDecorations {
        PotDecorations::new(
            Some(ItemStackTemplate::new(&vanilla_items::BRICK)),
            Some(ItemStackTemplate::new(&vanilla_items::ANGLER_POTTERY_SHERD)),
            Some(ItemStackTemplate::new(&vanilla_items::ARCHER_POTTERY_SHERD)),
            Some(ItemStackTemplate::new(
                &vanilla_items::ARMS_UP_POTTERY_SHERD,
            )),
        )
    }

    #[test]
    fn decorated_pot_starts_with_empty_decorations_and_one_slot() {
        let pot = empty_pot();
        assert_eq!(pot.decorations(), PotDecorations::EMPTY);
        assert!(pot.the_item().is_empty());
        assert_eq!(pot.container_ref().unwrap().lock().get_container_size(), 1);
        assert!(!pot.save_custom_only().contains("sherds"));
    }

    #[test]
    fn insertion_consumes_one_and_enforces_item_components_and_limit() {
        let pot = empty_pot();
        let mut held = ItemStack::with_count(&vanilla_items::DIAMOND, 64);
        for expected in 1..=17 {
            let (_, count, max) = pot.insert_one(&mut held, false).unwrap();
            assert_eq!(count, expected);
            assert_eq!(max, 64);
        }
        assert_eq!(held.count(), 47);
        assert_eq!(pot.the_item().count(), 17);

        let mut emerald = ItemStack::new(&vanilla_items::EMERALD);
        assert!(pot.insert_one(&mut emerald, false).is_none());
        assert_eq!(emerald.count(), 1);

        let mut renamed = held.copy_with_count(1);
        renamed.set(MAX_STACK_SIZE, 16_i32);
        assert!(pot.insert_one(&mut renamed, false).is_none());
    }

    #[test]
    fn insertion_honours_custom_stack_limit_and_creative_inventory() {
        let pot = empty_pot();
        let mut limited = ItemStack::with_count(&vanilla_items::DIAMOND, 16);
        limited.set(MAX_STACK_SIZE, 16_i32);
        for _ in 0..16 {
            assert!(pot.insert_one(&mut limited, true).is_some());
        }
        assert_eq!(limited.count(), 16);
        assert_eq!(pot.the_item().count(), 16);
        assert!(pot.insert_one(&mut limited, true).is_none());
    }

    #[test]
    fn item_and_all_sherds_roundtrip_through_vanilla_nbt() {
        let pot = empty_pot();
        pot.set_decorations(four_decorations());
        let mut contents = ItemStack::with_count(&vanilla_items::DIAMOND, 17);
        contents.set(MAX_STACK_SIZE, 32_i32);
        pot.set_the_item(contents.clone());

        let restored = empty_pot();
        restored
            .load_with_owned_components(&pot.save_custom_only())
            .unwrap();
        assert_eq!(restored.decorations(), four_decorations());
        assert_eq!(restored.the_item(), contents);
        assert_eq!(restored.get_update_tag(), Some(restored.save_custom_only()));
    }

    #[test]
    fn pending_loot_suppresses_saved_and_loaded_item_until_unpack() {
        let pot = empty_pot();
        pot.set_the_item(ItemStack::new(&vanilla_items::DIAMOND));
        let key = Identifier::from_str("minecraft:chests/simple_dungeon").unwrap();
        pot.loot.lock().set_loot_table(Some(key.clone()), 1234);
        let saved = pot.save_custom_only();
        assert!(!saved.contains("item"));
        assert_eq!(
            pot.loot_table().as_deref(),
            Some("minecraft:chests/simple_dungeon")
        );

        let mut with_both = saved;
        with_both.insert("item", ItemStack::new(&vanilla_items::EMERALD).to_nbt_tag());
        let restored = empty_pot();
        restored.load_with_owned_components(&with_both).unwrap();
        assert!(restored.container.lock().items[0].is_empty());
        assert_eq!(restored.loot.lock().loot_table(), Some(&key));
        assert_eq!(restored.loot.lock().loot_table_seed(), 1234);
    }

    #[test]
    fn implicit_components_roundtrip_without_becoming_stored_components() {
        let pot = empty_pot();
        let mut stack = ItemStack::new(&vanilla_items::DECORATED_POT);
        stack.set(POT_DECORATIONS, four_decorations());
        let contents = ItemContainerContents::new(vec![Some(ItemStackTemplate::with_count(
            &vanilla_items::DIAMOND,
            9,
        ))])
        .unwrap();
        stack.set(CONTAINER, contents.clone());
        pot.apply_components_from_item_stack(&stack);

        assert_eq!(pot.decorations(), four_decorations());
        assert_eq!(pot.the_item().count(), 9);
        assert!(!pot.base().stored_components().has(POT_DECORATIONS));
        assert!(!pot.base().stored_components().has(CONTAINER));
        let collected = pot.collect_components();
        assert_eq!(collected.get(POT_DECORATIONS), Some(four_decorations()));
        assert_eq!(collected.get(CONTAINER), Some(contents));
        assert!(pot.save_custom_only().contains("sherds"));
    }

    #[test]
    fn custom_data_merges_recursively_without_replacing_stored_components() {
        let pot = empty_pot();
        let decorations = four_decorations();
        pot.set_decorations(decorations.clone());
        let mut placed_from = ItemStack::new(&vanilla_items::DECORATED_POT);
        placed_from.set(REPAIR_COST, 3_i32);
        // Applying an item stack intentionally resets implicit components from
        // that stack's prototype. Supply the existing values so this test
        // isolates custom-only loading and stored-component preservation.
        placed_from.set(POT_DECORATIONS, decorations);
        placed_from.set(CONTAINER, ItemContainerContents::empty());
        pot.apply_components_from_item_stack(&placed_from);

        let mut sherds = NbtCompound::new();
        sherds.insert(
            "front",
            ItemStackTemplate::new(&vanilla_items::BLADE_POTTERY_SHERD).to_nbt_tag(),
        );
        let mut payload = NbtCompound::new();
        payload.insert("sherds", sherds.clone());
        assert!(pot.load_custom_data(&payload));

        assert_eq!(
            pot.decorations(),
            PotDecorations::new(
                Some(ItemStackTemplate::new(&vanilla_items::BRICK)),
                Some(ItemStackTemplate::new(&vanilla_items::ANGLER_POTTERY_SHERD)),
                Some(ItemStackTemplate::new(&vanilla_items::ARCHER_POTTERY_SHERD)),
                Some(ItemStackTemplate::new(&vanilla_items::BLADE_POTTERY_SHERD)),
            )
        );
        assert_eq!(pot.collect_components().get(REPAIR_COST), Some(3));

        let mut unchanged = NbtCompound::new();
        unchanged.insert("sherds", sherds);
        assert!(!pot.load_custom_data(&unchanged));
    }

    #[test]
    fn creative_clone_strips_component_fields_and_collects_contents() {
        let pot = empty_pot();
        pot.set_decorations(four_decorations());
        pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 5));

        let mut payload = pot.save_custom_only();
        assert!(payload.contains("sherds"));
        assert!(payload.contains("item"));
        pot.remove_components_from_tag(&mut payload);
        assert!(payload.is_empty());

        let custom_data = CustomData::try_from_compound(payload).unwrap();
        let mut clone = ItemStack::new(&vanilla_items::DECORATED_POT);
        clone.set(
            BLOCK_ENTITY_DATA,
            BlockEntityData::new(&vanilla_block_entity_types::DECORATED_POT, custom_data),
        );
        clone.apply_components(&pot.collect_components());

        let data = clone.get(BLOCK_ENTITY_DATA).unwrap();
        assert!(!data.data().as_compound().contains("sherds"));
        assert!(!data.data().as_compound().contains("item"));
        assert_eq!(clone.get(POT_DECORATIONS), Some(&four_decorations()));
        let contents = clone.get(CONTAINER).unwrap();
        let stored = contents.items()[0].as_ref().unwrap().create();
        assert!(stored.is(&vanilla_items::DIAMOND));
        assert_eq!(stored.count(), 5);
    }

    #[test]
    fn dynamic_sherds_use_left_back_front_right_order() {
        let pot = empty_pot();
        pot.set_decorations(four_decorations());
        let drops = pot.dynamic_sherds();
        assert!(drops[0].is(&vanilla_items::ANGLER_POTTERY_SHERD));
        assert!(drops[1].is(&vanilla_items::BRICK));
        assert!(drops[2].is(&vanilla_items::ARMS_UP_POTTERY_SHERD));
        assert!(drops[3].is(&vanilla_items::ARCHER_POTTERY_SHERD));
    }

    #[test]
    fn removal_takes_contents_but_never_drops_decorations_directly() {
        let pot = empty_pot();
        pot.set_decorations(four_decorations());
        pot.set_the_item(ItemStack::with_count(&vanilla_items::DIAMOND, 3));
        pot.pre_remove_side_effects(BlockPos::new(0, 0, 0), pot.get_block_state());
        assert!(pot.container.lock().items[0].is_empty());
        assert_eq!(pot.decorations(), four_decorations());
    }

    #[test]
    fn wobble_event_values_match_vanilla_durations() {
        assert_eq!(WobbleStyle::from_event_data(0), Some(WobbleStyle::Positive));
        assert_eq!(WobbleStyle::from_event_data(1), Some(WobbleStyle::Negative));
        assert_eq!(WobbleStyle::from_event_data(2), None);
        assert_eq!(WobbleStyle::Positive.duration_ticks(), 7);
        assert_eq!(WobbleStyle::Negative.duration_ticks(), 10);
    }
}
