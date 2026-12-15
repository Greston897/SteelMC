//! Per-player recipe book state.
//!
//! Vanilla keeps a `ServerRecipeBook` on every `ServerPlayer`: the set of recipe
//! keys the player has unlocked plus the four tab settings. The client mirrors the
//! same list, so every change has to produce a delta packet with the display index
//! the client knows that recipe by.
//!
//! `update_recipes` only carries the lookup tables and the stonecutter entries;
//! the displays themselves go out in `recipe_book_add`.

use std::collections::BTreeSet;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use steel_protocol::packets::game::{
    CRecipeBookAdd, CRecipeBookRemove, CRecipeBookSettings, CUpdateRecipes, RecipeBookAddEntry,
    RecipeBookTypeSettings, StonecutterEntry,
};
use steel_registry::items::ItemRef;
use steel_registry::recipe::{
    BrewingRecipe, CookingBookCategory, CookingRecipe, CraftingBookCategory, Ingredient,
    RecipeBookCategoryKind, RecipeRegistry, SmithingRecipe, StonecuttingRecipe, UntypedRecipeRef,
    display_for_recipe, vanilla_recipe_types,
};
use steel_registry::slot_display::{RecipeDisplay, SlotDisplay};
use steel_registry::{REGISTRY, RegistryEntry as _, RegistryExt as _};
use steel_utils::Identifier;

/// The four recipe book tabs, in packet order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RecipeBookType {
    /// Crafting table.
    Crafting,
    /// Furnace.
    Furnace,
    /// Blast furnace.
    BlastFurnace,
    /// Smoker.
    Smoker,
}

impl RecipeBookType {
    /// Resolves the vanilla `RecipeBookType` ordinal sent by the client.
    #[must_use]
    pub const fn from_ordinal(ordinal: i32) -> Option<Self> {
        match ordinal {
            0 => Some(Self::Crafting),
            1 => Some(Self::Furnace),
            2 => Some(Self::BlastFurnace),
            3 => Some(Self::Smoker),
            _ => None,
        }
    }
}

/// Open and filter state of one tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookTypeSettings {
    /// Whether the book is open in this tab.
    pub open: bool,
    /// Whether the book is filtered to craftable recipes.
    pub filtering: bool,
}

impl From<BookTypeSettings> for RecipeBookTypeSettings {
    fn from(settings: BookTypeSettings) -> Self {
        Self {
            open: settings.open,
            filtering: settings.filtering,
        }
    }
}

/// One recipe as it is shown in the book.
#[derive(Debug, Clone)]
pub struct RecipeBookEntry {
    /// The recipe key, used for persistence and lookups.
    pub key: Identifier,
    /// Group used to sort the book, if the recipe declares one.
    pub group: Option<String>,
    /// Recipe book category index.
    pub category: i32,
    /// Ingredients needed for ghost placement, if any.
    pub requirements: Option<Vec<Ingredient>>,
    /// Whether a fresh unlock shows the vanilla toast.
    pub show_notification: bool,
    /// Position in the client's display list.
    pub display_index: i32,
}

/// Stable on-disk representation of one player's recipe book.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PersistentRecipeBook {
    /// Unlocks in display order, so reconnect preserves client display ids.
    pub recipes: Vec<Identifier>,
    /// Unlocks whose new-recipe badge has not been dismissed.
    pub highlighted: Vec<Identifier>,
    /// Open/filter state for all four recipe-book tabs.
    pub settings: Vec<(RecipeBookType, BookTypeSettings)>,
}

/// A player's recipe book.
///
/// The display list is stable: entries are appended and only compacted on reset,
/// which keeps the indices in `recipe_book_add` and `recipe_book_remove` valid.
#[derive(Debug)]
pub struct ServerRecipeBook {
    /// Displays in the order the client knows them, indexed by display index.
    displays: Vec<Identifier>,
    /// Per key bookkeeping, so removals and dedup stay cheap.
    entries: FxHashMap<Identifier, RecipeBookEntry>,
    /// Recipes the client still shows as "new", vanilla `RecipeBook.highlight`.
    highlighted: FxHashSet<Identifier>,
    settings: FxHashMap<RecipeBookType, BookTypeSettings>,
    /// Group name to group index, assigned in first-seen order like vanilla.
    group_ids: FxHashMap<String, i32>,
}

impl Default for ServerRecipeBook {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerRecipeBook {
    /// Creates an empty book with every tab closed and unfiltered.
    #[must_use]
    pub fn new() -> Self {
        let mut settings = FxHashMap::default();
        for book_type in [
            RecipeBookType::Crafting,
            RecipeBookType::Furnace,
            RecipeBookType::BlastFurnace,
            RecipeBookType::Smoker,
        ] {
            settings.insert(book_type, BookTypeSettings::default());
        }
        Self {
            displays: Vec::new(),
            entries: FxHashMap::default(),
            highlighted: FxHashSet::default(),
            settings,
            group_ids: FxHashMap::default(),
        }
    }

    /// Returns the settings of one tab.
    #[must_use]
    pub fn settings(&self, book_type: RecipeBookType) -> BookTypeSettings {
        self.settings.get(&book_type).copied().unwrap_or_default()
    }

    /// Replaces the settings of one tab.
    pub fn set_settings(&mut self, book_type: RecipeBookType, settings: BookTypeSettings) {
        self.settings.insert(book_type, settings);
    }

    /// Number of recipes the player has unlocked.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the player has unlocked nothing yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolves a client display index back to its recipe key.
    ///
    /// The index is exactly the position in the display list vanilla numbers
    /// `recipe_book_add` entries with.
    #[must_use]
    pub fn recipe_at(&self, display_index: i32) -> Option<&Identifier> {
        usize::try_from(display_index)
            .ok()
            .and_then(|index| self.displays.get(index))
            .filter(|key| self.entries.contains_key(*key))
    }

    /// Whether the player has unlocked the recipe with this key.
    #[must_use]
    pub fn contains(&self, key: &Identifier) -> bool {
        self.entries.contains_key(key)
    }

    /// Returns every unlocked recipe key.
    pub fn keys(&self) -> impl Iterator<Item = &Identifier> + '_ {
        self.entries.keys()
    }

    /// Forgets every unlock and display, as when a datapack reload invalidates them.
    pub fn clear(&mut self) {
        self.displays.clear();
        self.entries.clear();
        self.highlighted.clear();
        self.group_ids.clear();
    }

    /// Unlocks one recipe.
    ///
    /// Returns `None` when the key is already known or the registry has no
    /// display for it, so the caller can decide whether to send a packet.
    pub fn add(&mut self, key: &Identifier) -> Option<i32> {
        self.add_in(&REGISTRY.recipes, key)
    }

    fn make_entry(
        &mut self,
        recipe: UntypedRecipeRef,
        display: RecipeDisplay,
        display_index: i32,
    ) -> RecipeBookEntry {
        let book = recipe.data().properties().and_then(|properties| {
            properties
                .recipe_book
                .as_ref()
                .map(|book| (book, recipe.recipe_type()))
        });
        let group = book.as_ref().and_then(|(book, _)| book.group.clone());
        if let Some(group) = &group {
            let next = i32::try_from(self.group_ids.len()).unwrap_or(i32::MAX);
            self.group_ids.entry(group.clone()).or_insert(next);
        }
        let category = book.as_ref().map_or(0, |(book, recipe_type)| {
            recipe_book_category_id(book.category, &recipe_type.key)
        });
        RecipeBookEntry {
            key: recipe.key().clone(),
            group,
            category,
            requirements: requirements_of(&display),
            show_notification: book.as_ref().is_none_or(|(book, _)| book.show_notification),
            display_index,
        }
    }

    /// Unlocks a recipe from one specific server resource generation.
    pub fn add_in(&mut self, recipes: &RecipeRegistry, key: &Identifier) -> Option<i32> {
        if self.entries.contains_key(key) {
            return None;
        }
        let recipe = recipes.by_key(key)?;
        let display = display_for_recipe(recipe.clone())?;

        let index = i32::try_from(self.displays.len()).ok()?;
        let entry = self.make_entry(recipe, display, index);
        self.displays.push(key.clone());
        self.entries.insert(key.clone(), entry);
        // Vanilla `ServerPlayer.awardRecipes` highlights every freshly unlocked
        // recipe, which is what lights up the "new recipe" badge on the client.
        self.highlighted.insert(key.clone());
        Some(index)
    }

    /// Unlocks every registered recipe the server can render.
    ///
    /// Vanilla does this from the recipe manager when a player joins a world
    /// that grants everything, and a knowledge book with a full recipe list ends
    /// up with the same contents. Recipes Steel has no display for are skipped.
    pub fn add_all_registered(&mut self) -> usize {
        self.add_all_registered_in(&REGISTRY.recipes)
    }

    /// Unlocks every renderable recipe in the supplied generation.
    pub fn add_all_registered_in(&mut self, recipes: &RecipeRegistry) -> usize {
        let keys: Vec<Identifier> = recipes.iter().map(|recipe| recipe.key().clone()).collect();
        let mut added = 0;
        for key in keys {
            if self.add_in(recipes, &key).is_some() {
                added += 1;
            }
        }
        added
    }

    /// Builds a delta packet for newly unlocked recipe keys.
    #[must_use]
    pub fn added_packet_in(
        &self,
        recipes: &RecipeRegistry,
        keys: &[Identifier],
    ) -> Option<CRecipeBookAdd> {
        let entries = keys
            .iter()
            .filter_map(|key| self.add_entry_in(recipes, key))
            .collect::<Vec<_>>();
        (!entries.is_empty()).then_some(CRecipeBookAdd {
            entries,
            replace: false,
        })
    }

    fn add_entry_in(
        &self,
        recipes: &RecipeRegistry,
        key: &Identifier,
    ) -> Option<RecipeBookAddEntry> {
        let entry = self.entries.get(key)?;
        let recipe = recipes.by_key(key)?;
        let display = display_for_recipe(recipe.clone())?;
        Some(RecipeBookAddEntry {
            id: entry.display_index,
            display,
            group: entry
                .group
                .as_ref()
                .and_then(|group| self.group_ids.get(group).copied()),
            category: entry.category,
            requirements: entry.requirements.clone(),
            flags: u8::from(entry.show_notification)
                | (u8::from(self.highlighted.contains(key)) << 1),
        })
    }

    /// Reconciles unlocks and compact display ids with a newly published recipe generation.
    ///
    /// The returned `replace` packet refreshes changed displays and drops deleted ones;
    /// sending only `CUpdateRecipes` would leave stale client recipe-book entries.
    pub fn reconcile_in(&mut self, recipes: &RecipeRegistry) -> RecipeBookPackets {
        let old_keys = std::mem::take(&mut self.displays);
        self.entries.clear();
        self.group_ids.clear();
        for key in old_keys {
            let Some(recipe) = recipes.by_key(&key) else {
                self.highlighted.remove(&key);
                continue;
            };
            let Some(display) = display_for_recipe(recipe.clone()) else {
                self.highlighted.remove(&key);
                continue;
            };
            let display_index = i32::try_from(self.displays.len()).unwrap_or(i32::MAX);
            let entry = self.make_entry(recipe, display, display_index);
            self.entries.insert(key.clone(), entry);
            self.displays.push(key);
        }
        self.highlighted
            .retain(|key| self.entries.contains_key(key));
        self.join_packets_in(recipes)
    }

    /// Locks one recipe again.
    ///
    /// The display index stays allocated so the client's numbering does not shift.
    pub fn remove(&mut self, key: &Identifier) -> Option<i32> {
        let entry = self.entries.remove(key)?;
        self.highlighted.remove(key);
        Some(entry.display_index)
    }

    /// Builds the packets that populate a freshly joined client.
    ///
    /// Vanilla sends them together, in this order, right after the player spawns:
    /// the displays first, then the lookup tables that the stonecutter menu needs.
    #[must_use]
    pub fn join_packets(&self) -> RecipeBookPackets {
        self.join_packets_in(&REGISTRY.recipes)
    }

    /// Builds join packets from the active server resource generation.
    #[must_use]
    pub fn join_packets_in(&self, recipes: &RecipeRegistry) -> RecipeBookPackets {
        let entries = self
            .displays
            .iter()
            .filter_map(|key| self.add_entry_in(recipes, key))
            .collect();

        RecipeBookPackets {
            settings: self.settings_packet(),
            add: CRecipeBookAdd {
                entries,
                replace: true,
            },
            update: update_recipes_packet_from(recipes),
        }
    }

    /// Returns whether this recipe still carries the "new" highlight.
    #[must_use]
    pub fn is_highlighted(&self, key: &Identifier) -> bool {
        self.highlighted.contains(key)
    }

    /// Vanilla `RecipeBook.removeHighlight`: clears the "new" badge after the
    /// client reports that the player looked at the recipe.
    pub fn remove_highlight(&mut self, key: &Identifier) {
        self.highlighted.remove(key);
    }

    /// Resolves a client-sent `RecipeDisplayId` and clears its highlight badge.
    pub fn remove_highlight_by_display(&mut self, display_id: i32) {
        let Ok(index) = usize::try_from(display_id) else {
            return;
        };
        if let Some(key) = self.displays.get(index) {
            self.highlighted.remove(key);
        }
    }

    /// Captures unlocks, highlights, and tab state in a deterministic save shape.
    #[must_use]
    pub fn persistent(&self) -> PersistentRecipeBook {
        let mut settings: Vec<_> = self
            .settings
            .iter()
            .map(|(book_type, settings)| (*book_type, *settings))
            .collect();
        settings.sort_by_key(|(book_type, _)| match book_type {
            RecipeBookType::Crafting => 0,
            RecipeBookType::Furnace => 1,
            RecipeBookType::BlastFurnace => 2,
            RecipeBookType::Smoker => 3,
        });
        let mut highlighted: Vec<_> = self.highlighted.iter().cloned().collect();
        highlighted.sort();
        PersistentRecipeBook {
            recipes: self.displays.clone(),
            highlighted,
            settings,
        }
    }

    /// Restores saved state against the active recipe generation.
    ///
    /// Deleted or displayless recipes are ignored without revoking them on disk;
    /// a subsequent save naturally forgets only entries rejected by this load.
    pub fn apply_persistent_in(
        &mut self,
        recipes: &RecipeRegistry,
        persistent: &PersistentRecipeBook,
    ) {
        self.clear();
        for key in &persistent.recipes {
            let _ = self.add_in(recipes, key);
        }
        self.highlighted = persistent
            .highlighted
            .iter()
            .filter(|key| self.entries.contains_key(*key))
            .cloned()
            .collect();
        for (book_type, settings) in &persistent.settings {
            self.settings.insert(*book_type, *settings);
        }
    }

    /// Builds the settings packet for all four tabs.
    #[must_use]
    pub fn settings_packet(&self) -> CRecipeBookSettings {
        CRecipeBookSettings {
            crafting: self.settings(RecipeBookType::Crafting).into(),
            furnace: self.settings(RecipeBookType::Furnace).into(),
            blast_furnace: self.settings(RecipeBookType::BlastFurnace).into(),
            smoker: self.settings(RecipeBookType::Smoker).into(),
        }
    }

    /// Allocated display indices for all currently unlocked recipes.
    pub(crate) fn display_indices(&self) -> Vec<i32> {
        self.entries
            .values()
            .map(|entry| entry.display_index)
            .collect()
    }

    /// Builds a removal packet for the given displays.
    #[must_use]
    pub const fn remove_packet(displays: Vec<i32>) -> CRecipeBookRemove {
        CRecipeBookRemove { recipes: displays }
    }
}

/// The packets that populate a client's recipe book on join.
#[derive(Debug, Clone)]
pub struct RecipeBookPackets {
    /// Tab open and filter state.
    pub settings: CRecipeBookSettings,
    /// Every display, replacing the client's book.
    pub add: CRecipeBookAdd,
    /// Lookup tables and the stonecutter menu.
    pub update: CUpdateRecipes,
}

impl RecipeBookPackets {
    /// Returns the packets in the order vanilla sends them.
    ///
    /// The display list has to reach the client before the lookup tables, because
    /// a stonecutter entry refers to a display the client already knows.
    #[must_use]
    pub const fn in_order(&self) -> (&CRecipeBookAdd, &CUpdateRecipes, &CRecipeBookSettings) {
        (&self.add, &self.update, &self.settings)
    }
}

/// Builds the `update_recipes` packet from the registry.
///
/// The property sets are the item sets vanilla uses to decide whether a stack is
/// a valid input for a menu: furnace fuel and the smelting, blasting and smoking
/// inputs. The stonecutter entries are one per registered stonecutting recipe,
/// which is the only source the client has for that menu.
#[must_use]
pub fn update_recipes_packet() -> CUpdateRecipes {
    update_recipes_packet_from(&REGISTRY.recipes)
}

/// Builds lookup tables from one immutable server recipe generation.
#[must_use]
pub fn update_recipes_packet_from(recipes: &RecipeRegistry) -> CUpdateRecipes {
    let mut stonecutter = Vec::new();
    for recipe in recipes.iter() {
        if recipe.recipe_type().key.path.as_ref() != "stonecutting" {
            continue;
        }
        let Some(data) = recipe.downcast_data::<StonecuttingRecipe>() else {
            continue;
        };
        stonecutter.push(StonecutterEntry {
            input: data.ingredient.clone(),
            display: SlotDisplay::ItemStack(data.result.clone()),
        });
    }

    CUpdateRecipes {
        property_sets: property_sets_from(recipes),
        stonecutter,
    }
}

/// Item sets the client uses to filter menu inputs (`RecipePropertySet`).
fn property_sets_from(recipes: &RecipeRegistry) -> Vec<(Identifier, Vec<i32>)> {
    let mut smithing_base = BTreeSet::new();
    let mut smithing_template = BTreeSet::new();
    let mut smithing_addition = BTreeSet::new();
    let mut furnace_input = BTreeSet::new();
    let mut blast_furnace_input = BTreeSet::new();
    let mut smoker_input = BTreeSet::new();
    let mut campfire_input = BTreeSet::new();
    let mut brewing_input = BTreeSet::new();
    let mut brewing_reagent = BTreeSet::new();

    for recipe in recipes.iter() {
        match recipe.recipe_type().key.path.as_ref() {
            "smelting" => insert_cooking_input(&mut furnace_input, recipe),
            "blasting" => insert_cooking_input(&mut blast_furnace_input, recipe),
            "smoking" => insert_cooking_input(&mut smoker_input, recipe),
            "campfire_cooking" => insert_cooking_input(&mut campfire_input, recipe),
            "brewing" => {
                if let Some(data) = recipe.downcast_data::<BrewingRecipe>() {
                    // Vanilla's property-set collector uses only the item
                    // ingredients, not their potion predicates.
                    insert_ingredient_items(&mut brewing_input, &data.input.ingredient);
                    insert_ingredient_items(&mut brewing_reagent, &data.reagent.ingredient);
                }
            }
            "smithing" => {
                if let Some(data) = recipe.downcast_data::<SmithingRecipe>() {
                    match data {
                        SmithingRecipe::Transform(transform) => {
                            insert_ingredient_items(&mut smithing_base, &transform.base);
                            if let Some(template) = &transform.template {
                                insert_ingredient_items(&mut smithing_template, template);
                            }
                            if let Some(addition) = &transform.addition {
                                insert_ingredient_items(&mut smithing_addition, addition);
                            }
                        }
                        SmithingRecipe::Trim(trim) => {
                            insert_ingredient_items(&mut smithing_base, &trim.base);
                            insert_ingredient_items(&mut smithing_template, &trim.template);
                            insert_ingredient_items(&mut smithing_addition, &trim.addition);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    [
        ("smithing_base", smithing_base),
        ("smithing_template", smithing_template),
        ("smithing_addition", smithing_addition),
        ("furnace_input", furnace_input),
        ("blast_furnace_input", blast_furnace_input),
        ("smoker_input", smoker_input),
        ("campfire_input", campfire_input),
        ("brewing_input", brewing_input),
        ("brewing_reagent", brewing_reagent),
    ]
    .into_iter()
    .map(|(path, items)| {
        (
            Identifier::vanilla_static(path),
            items.into_iter().collect(),
        )
    })
    .collect()
}

fn insert_cooking_input(target: &mut BTreeSet<i32>, recipe: UntypedRecipeRef) {
    if let Some(data) = recipe.downcast_data::<CookingRecipe>() {
        insert_ingredient_items(target, &data.ingredient);
    }
}

fn insert_item_id(target: &mut BTreeSet<i32>, item: ItemRef) {
    if let Some(id) = item.try_id().and_then(|id| i32::try_from(id).ok()) {
        target.insert(id);
    }
}

fn insert_ingredient_items(target: &mut BTreeSet<i32>, ingredient: &Ingredient) {
    for item in ingredient.get_items() {
        insert_item_id(target, item);
    }
}

/// Extracts the ingredients the client needs for ghost placement.
///
/// Only crafting displays carry them: a ghost recipe places items in a grid, and
/// the grid shape is exactly what `requirements` describes.
fn recipe_book_category_id(kind: RecipeBookCategoryKind, recipe_type: &Identifier) -> i32 {
    use RecipeBookCategoryKind::{Cooking, Crafting, Smithing, Stonecutter};
    use steel_registry::recipe::vanilla_recipe_book_categories as categories;
    let category = match kind {
        Crafting(CraftingBookCategory::Building) => &categories::CRAFTING_BUILDING_BLOCKS,
        Crafting(CraftingBookCategory::Redstone) => &categories::CRAFTING_REDSTONE,
        Crafting(CraftingBookCategory::Equipment) => &categories::CRAFTING_EQUIPMENT,
        Crafting(CraftingBookCategory::Misc) => &categories::CRAFTING_MISC,
        Cooking(_category) if recipe_type == vanilla_recipe_types::CAMPFIRE_COOKING.key() => {
            &categories::CAMPFIRE
        }
        Cooking(category) if recipe_type == vanilla_recipe_types::BLASTING.key() => {
            match category {
                CookingBookCategory::Food | CookingBookCategory::Misc => {
                    &categories::BLAST_FURNACE_MISC
                }
                CookingBookCategory::Blocks => &categories::BLAST_FURNACE_BLOCKS,
            }
        }
        Cooking(CookingBookCategory::Food)
            if recipe_type == vanilla_recipe_types::SMOKING.key() =>
        {
            &categories::SMOKER_FOOD
        }
        Cooking(CookingBookCategory::Food) => &categories::FURNACE_FOOD,
        Cooking(CookingBookCategory::Blocks) => &categories::FURNACE_BLOCKS,
        Cooking(CookingBookCategory::Misc) => &categories::FURNACE_MISC,
        Stonecutter => &categories::STONECUTTER,
        Smithing => &categories::SMITHING,
    };
    i32::try_from(
        REGISTRY
            .recipe_book_categories
            .id_from_key(&category.key)
            .unwrap_or(0),
    )
    .unwrap_or(0)
}

fn requirements_of(display: &RecipeDisplay) -> Option<Vec<Ingredient>> {
    match display {
        RecipeDisplay::CraftingShaped { ingredients, .. }
        | RecipeDisplay::CraftingShapeless { ingredients, .. } => Some(
            ingredients
                .iter()
                .filter_map(ingredient_of_display)
                .collect(),
        ),
        RecipeDisplay::Furnace { ingredient, .. }
        | RecipeDisplay::Stonecutter { ingredient, .. } => {
            Some(ingredient_of_display(ingredient).into_iter().collect())
        }
        RecipeDisplay::Smithing { .. } => None,
    }
}

/// Recovers an [`Ingredient`] from a slot display built by `from_ingredient`.
fn ingredient_of_display(display: &SlotDisplay) -> Option<Ingredient> {
    match display {
        SlotDisplay::Item(item) => Some(Ingredient::Item(item)),
        SlotDisplay::Tag(tag) => Some(Ingredient::Tag(tag.clone())),
        SlotDisplay::Composite(displays) => {
            let items: Vec<_> = displays
                .iter()
                .filter_map(|display| match display {
                    SlotDisplay::Item(item) => Some(*item),
                    _ => None,
                })
                .collect();
            if items.len() == displays.len() && !items.is_empty() {
                Some(Ingredient::Choice(items.into_boxed_slice()))
            } else {
                None
            }
        }
        SlotDisplay::Empty
        | SlotDisplay::AnyFuel
        | SlotDisplay::ItemStack(_)
        | SlotDisplay::Dyed { .. }
        | SlotDisplay::WithRemainder { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use steel_registry::item_stack_template::ItemStackTemplate;
    use steel_registry::{init_vanilla_registry, vanilla_items};
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{ReadFrom as _, WriteTo as _};

    use super::*;

    #[test]
    fn a_new_book_is_empty_and_closed() {
        let book = ServerRecipeBook::new();
        assert!(book.is_empty());
        assert_eq!(book.len(), 0);
        assert_eq!(
            book.settings(RecipeBookType::Crafting),
            BookTypeSettings::default()
        );
    }

    #[test]
    fn adding_a_known_recipe_allocates_a_display_index() {
        init_vanilla_registry();
        let mut book = ServerRecipeBook::new();
        let key = Identifier::vanilla_static("stick");
        assert_eq!(book.add(&key), Some(0));
        assert!(book.contains(&key));
        assert_eq!(book.add(&key), None, "adding twice is a no-op");
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn unknown_recipes_are_rejected() {
        init_vanilla_registry();
        let mut book = ServerRecipeBook::new();
        let key = Identifier::vanilla_static("not_a_recipe");
        assert_eq!(book.add(&key), None);
        assert!(book.is_empty());
    }

    #[test]
    fn removal_keeps_the_display_numbering_stable() {
        init_vanilla_registry();
        let mut book = ServerRecipeBook::new();
        let first = Identifier::vanilla_static("stick");
        let second = Identifier::vanilla_static("torch");
        assert_eq!(book.add(&first), Some(0));
        assert_eq!(book.add(&second), Some(1));
        assert_eq!(book.remove(&first), Some(0));
        assert!(!book.contains(&first), "removal drops the unlock");
        assert_eq!(
            book.add(&first),
            Some(2),
            "re-unlocking allocates a fresh display index so old indices stay valid"
        );
    }

    #[test]
    fn join_packets_carry_every_unlocked_display() {
        init_vanilla_registry();
        let mut book = ServerRecipeBook::new();
        book.add(&Identifier::vanilla_static("stick"));
        book.add(&Identifier::vanilla_static("torch"));
        let packets = book.join_packets();
        assert_eq!(packets.add.entries.len(), 2);
        assert!(packets.add.replace, "join replaces the client's book");
    }

    #[test]
    fn add_all_registered_unlocks_the_whole_registry() {
        init_vanilla_registry();
        let mut book = ServerRecipeBook::new();
        let added = book.add_all_registered();
        let expected = REGISTRY
            .recipes
            .iter()
            .filter(|recipe| display_for_recipe((*recipe).clone()).is_some())
            .count();
        assert_eq!(added, expected);
        assert_eq!(book.len(), expected);
        assert!(expected > 1000, "vanilla ships over a thousand recipes");
    }

    #[test]
    fn update_recipes_lists_every_stonecutter_recipe() {
        init_vanilla_registry();
        let packet = update_recipes_packet();
        let expected = REGISTRY
            .recipes
            .iter()
            .filter(|recipe| recipe.recipe_type().key.path.as_ref() == "stonecutting")
            .count();
        assert_eq!(packet.stonecutter.len(), expected);
        assert!(expected > 0, "vanilla has stonecutting recipes");
    }

    fn read_varint(cursor: &mut Cursor<&[u8]>) -> i32 {
        VarInt::read(cursor).expect("valid VarInt").0
    }

    fn read_valid_identifier(cursor: &mut Cursor<&[u8]>) -> Identifier {
        let raw = String::read(cursor).expect("valid string");
        let parsed: Identifier = raw
            .parse()
            .unwrap_or_else(|err| panic!("invalid wire identifier {raw:?}: {err}"));
        assert!(
            Identifier::validate(&parsed.namespace, &parsed.path),
            "identifier failed validation: {parsed}"
        );
        parsed
    }

    fn read_holder_set(cursor: &mut Cursor<&[u8]>) {
        let tag_or_len = read_varint(cursor);
        if tag_or_len == 0 {
            let _ = read_valid_identifier(cursor);
        } else {
            assert!(
                tag_or_len > 0,
                "negative HolderSet length prefix: {tag_or_len}"
            );
            for _ in 0..(tag_or_len - 1) {
                let item_id = read_varint(cursor);
                assert!(item_id >= 0, "negative item id in HolderSet: {item_id}");
            }
        }
    }

    fn read_slot_display(cursor: &mut Cursor<&[u8]>) {
        match read_varint(cursor) {
            0 | 1 => {}
            2 => read_slot_display(cursor),
            3 => {
                read_slot_display(cursor);
                let _ = read_varint(cursor);
            }
            4 => {
                let item_id = read_varint(cursor);
                assert!(item_id >= 0, "negative item id: {item_id}");
            }
            5 => {
                let _ = ItemStackTemplate::read(cursor).expect("valid ItemStackTemplate");
            }
            6 => read_holder_set(cursor),
            7 | 9 => {
                read_slot_display(cursor);
                read_slot_display(cursor);
            }
            10 => {
                let count = usize::try_from(read_varint(cursor)).expect("non-negative count");
                for _ in 0..count {
                    read_slot_display(cursor);
                }
            }
            other => panic!("unexpected SlotDisplay kind {other}"),
        }
    }

    fn read_recipe_display(cursor: &mut Cursor<&[u8]>) {
        match read_varint(cursor) {
            0 => {
                let count = usize::try_from(read_varint(cursor)).expect("non-negative count");
                for _ in 0..count {
                    read_slot_display(cursor);
                }
                read_slot_display(cursor);
                read_slot_display(cursor);
            }
            1 => {
                let width = usize::try_from(read_varint(cursor)).expect("non-negative width");
                let height = usize::try_from(read_varint(cursor)).expect("non-negative height");
                let count = usize::try_from(read_varint(cursor)).expect("non-negative count");
                assert_eq!(count, width * height);
                for _ in 0..count {
                    read_slot_display(cursor);
                }
                read_slot_display(cursor);
                read_slot_display(cursor);
            }
            2 => {
                read_slot_display(cursor);
                read_slot_display(cursor);
                read_slot_display(cursor);
                read_slot_display(cursor);
                let _duration = read_varint(cursor);
                let _experience = f32::read(cursor).expect("valid experience float");
            }
            3 => {
                read_slot_display(cursor);
                read_slot_display(cursor);
                read_slot_display(cursor);
            }
            4 => {
                read_slot_display(cursor);
                read_slot_display(cursor);
                read_slot_display(cursor);
                read_slot_display(cursor);
                read_slot_display(cursor);
            }
            other => panic!("unexpected RecipeDisplay kind {other}"),
        }
    }

    #[test]
    fn update_recipes_packet_wire_decodes_cleanly_for_26_3() {
        init_vanilla_registry();
        let packet = update_recipes_packet();

        let mut bytes = Vec::new();
        packet
            .write(&mut bytes)
            .expect("update_recipes should encode");
        let mut cursor = Cursor::new(bytes.as_slice());

        let set_count = usize::try_from(read_varint(&mut cursor)).expect("non-negative set count");
        assert_eq!(set_count, 9, "vanilla 26.3 defines nine property sets");
        let mut decoded_sets = FxHashMap::default();
        for _ in 0..set_count {
            let key = read_valid_identifier(&mut cursor);
            let item_count =
                usize::try_from(read_varint(&mut cursor)).expect("non-negative item count");
            let mut items = Vec::with_capacity(item_count);
            for _ in 0..item_count {
                items.push(read_varint(&mut cursor));
            }
            assert!(
                !items.is_empty(),
                "property set {key} should not be empty in vanilla"
            );
            decoded_sets.insert(key, items);
        }

        for expected_key in [
            "smithing_base",
            "smithing_template",
            "smithing_addition",
            "furnace_input",
            "blast_furnace_input",
            "smoker_input",
            "campfire_input",
            "brewing_input",
            "brewing_reagent",
        ] {
            assert!(
                decoded_sets.contains_key(&Identifier::vanilla_static(expected_key)),
                "missing vanilla property set minecraft:{expected_key}"
            );
        }

        let stonecutter_count =
            usize::try_from(read_varint(&mut cursor)).expect("non-negative stonecutter count");
        assert_eq!(stonecutter_count, packet.stonecutter.len());
        for _ in 0..stonecutter_count {
            read_holder_set(&mut cursor);
            read_slot_display(&mut cursor);
        }

        assert_eq!(
            cursor.position() as usize,
            bytes.len(),
            "update_recipes must have no unread trailing bytes"
        );
    }

    #[test]
    fn brewing_property_sets_come_from_all_registered_recipes() {
        init_vanilla_registry();
        let sets = property_sets_from(&REGISTRY.recipes);
        let inputs = &sets
            .iter()
            .find(|(key, _)| key.path.as_ref() == "brewing_input")
            .expect("brewing_input property set")
            .1;
        let reagents = &sets
            .iter()
            .find(|(key, _)| key.path.as_ref() == "brewing_reagent")
            .expect("brewing_reagent property set")
            .1;
        assert_eq!(inputs.len(), 3);
        assert!(!inputs.contains(&(vanilla_items::GLASS_BOTTLE.id() as i32)));
        for item in [
            &*vanilla_items::GUNPOWDER,
            &*vanilla_items::DRAGON_BREATH,
            &*vanilla_items::TURTLE_HELMET,
            &*vanilla_items::BREEZE_ROD,
            &*vanilla_items::SLIME_BLOCK,
            &*vanilla_items::STONE,
            &*vanilla_items::COBWEB,
        ] {
            assert!(
                reagents.contains(&(item.id() as i32)),
                "missing {}",
                item.key
            );
        }
    }

    #[test]
    fn recipe_book_add_wire_decodes_all_vanilla_recipes_for_26_3() {
        init_vanilla_registry();
        let mut book = ServerRecipeBook::new();
        let added = book.add_all_registered();
        assert!(added > 1000);

        let packets = book.join_packets();
        let mut bytes = Vec::new();
        packets
            .add
            .write(&mut bytes)
            .expect("recipe_book_add should encode");
        let mut cursor = Cursor::new(bytes.as_slice());

        let entry_count =
            usize::try_from(read_varint(&mut cursor)).expect("non-negative entry count");
        assert_eq!(entry_count, added);
        for _ in 0..entry_count {
            let _display_id = read_varint(&mut cursor);
            read_recipe_display(&mut cursor);
            let _opt_group = read_varint(&mut cursor);
            let category = read_varint(&mut cursor);
            assert!((0..=12).contains(&category), "invalid category {category}");
            let has_requirements = bool::read(&mut cursor).expect("requirements present bool");
            if has_requirements {
                let req_count =
                    usize::try_from(read_varint(&mut cursor)).expect("non-negative req count");
                for _ in 0..req_count {
                    read_holder_set(&mut cursor);
                }
            }
            let _flags = u8::read(&mut cursor).expect("flags byte");
        }
        let replace = bool::read(&mut cursor).expect("replace flag");
        assert!(replace);
        assert_eq!(
            cursor.position() as usize,
            bytes.len(),
            "recipe_book_add must have no unread trailing bytes"
        );
    }
}
