//! Crafting containers and related types.

use std::sync::Arc;
use steel_registry::vanilla_items::FILLED_MAP;
use steel_registry::{
    item_stack::ItemStack,
    recipe::{CraftingInput, MapRecipeData, PositionedCraftingInput, RecipeLookup, RecipeRegistry},
};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::inventory::container::Container;

/// A container for crafting grid items.
///
/// Holds items in a crafting grid pattern (2x2 for player inventory,
/// 3x3 for crafting table).
pub struct CraftingContainer {
    width: usize,
    height: usize,
    items: Vec<ItemStack>,
    recipes: RecipeLookup,
}

// SAFETY: This key is owned by Steel and uniquely identifies `CraftingContainer`.
unsafe impl DowncastType for CraftingContainer {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:container/crafting");
}

impl CraftingContainer {
    /// Creates a new crafting container with the given dimensions.
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self {
        let size = width * height;
        Self {
            width,
            height,
            items: vec![ItemStack::empty(); size],
            recipes: RecipeLookup::Baked,
        }
    }

    /// Pins this grid to a server recipe generation while a menu is open.
    pub fn set_recipes(&mut self, recipes: Arc<RecipeRegistry>) {
        self.recipes = RecipeLookup::Snapshot(recipes);
    }

    /// Recipe namespace captured by this crafting menu.
    #[must_use]
    pub const fn recipes(&self) -> &RecipeLookup {
        &self.recipes
    }

    /// Returns the width of the crafting grid.
    #[must_use]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Returns the height of the crafting grid.
    #[must_use]
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Creates a positioned `CraftingInput` representing the current state of the grid.
    ///
    /// The positioned input contains a trimmed version of the grid (only the
    /// bounding box of non-empty items) along with the offset from the original
    /// grid origin. This is used for recipe matching and when consuming
    /// ingredients to correctly map recipe slots back to the original crafting
    /// grid slots.
    #[must_use]
    pub fn as_positioned_input(&self) -> PositionedCraftingInput {
        let mut positioned = CraftingInput::positioned(self.width, self.height, self.items.clone());
        // Vanilla `MapExtendingRecipe.matches` reads the centre map's saved data:
        // only a non-exploration map below the maximum scale may be extended.
        // Steel has no saved map data yet, so the facts come from the stack's
        // components instead: a filled map carries `minecraft:map_id`, and the
        // created map is never an exploration map, so it stays extendable.
        for (slot, stack) in self.items.iter().enumerate() {
            if !stack.is(&FILLED_MAP) {
                continue;
            }
            // A crafted map tree starts at scale 0 and is never an exploration
            // map, which is exactly the state the extending recipe accepts.
            positioned.input = positioned.input.with_map_data(
                slot,
                MapRecipeData {
                    exploration_map: false,
                    scale: 0,
                },
            );
        }
        positioned
    }

    /// Returns a reference to the items in the grid.
    #[must_use]
    pub fn items(&self) -> &[ItemStack] {
        &self.items
    }
}

impl Container for CraftingContainer {
    fn items(&self) -> &[ItemStack] {
        &self.items
    }

    fn items_mut(&mut self) -> &mut [ItemStack] {
        &mut self.items
    }

    fn set_changed(&mut self) {
        // Crafting container doesn't track dirty state itself;
        // the menu handles recipe recalculation on changes.
    }
}
