//! Datapack brewing recipes and potion-aware ingredients.

use steel_utils::{DowncastType, DowncastTypeKey, Identifier};

use crate::data_components::{PotionContents, vanilla_components::POTION_CONTENTS};
use crate::item_stack::ItemStack;
use crate::item_stack_template::ItemStackTemplate;
use crate::potion::PotionRef;

use super::{Ingredient, RecipeData, RecipeInput, RecipeMatches, RecipeProperties};

/// Vanilla `PotionsPredicate`: an exact potion, a potion tag, or an inline set.
#[derive(Debug)]
pub enum PotionsPredicate {
    /// One exact registered potion.
    Single(PotionRef),
    /// Any potion in a registry tag, without the leading `#`.
    Tag(Identifier),
    /// Any potion in an inline holder set.
    Choice(Box<[PotionRef]>),
}

impl PotionsPredicate {
    /// Tests the potion holder in `minecraft:potion_contents`.
    #[must_use]
    pub fn matches(&self, stack: &ItemStack) -> bool {
        let Some(potion) = stack
            .get(POTION_CONTENTS)
            .and_then(PotionContents::potion)
            .map(|holder| holder.value())
        else {
            return false;
        };
        match self {
            Self::Single(expected) => potion.key == expected.key,
            Self::Tag(tag) => potion.has_tag(tag),
            Self::Choice(potions) => potions.iter().any(|expected| potion.key == expected.key),
        }
    }
}

/// Vanilla 26.3 `PotionIngredient`: an item ingredient plus an optional potion predicate.
#[derive(Debug)]
pub struct PotionIngredient {
    /// Item or item-tag requirement.
    pub ingredient: Ingredient,
    /// Optional predicate on the stack's `minecraft:potion_contents`.
    pub potions: Option<PotionsPredicate>,
}

impl PotionIngredient {
    /// Vanilla `PotionIngredient.isPotionInput`: recipe inputs or the potion-input item tag.
    #[must_use]
    pub fn is_potion_input(stack: &ItemStack) -> bool {
        crate::REGISTRY.recipes.is_brewing_input(stack)
            || (!stack.is_empty()
                && stack
                    .item
                    .has_tag(&crate::vanilla_item_tags::ItemTag::BREWING_POTION_INPUTS))
    }

    /// Tests both the item ingredient and the optional potion predicate.
    #[must_use]
    pub fn test(&self, stack: &ItemStack) -> bool {
        self.ingredient.test(stack)
            && self
                .potions
                .as_ref()
                .is_none_or(|predicate| predicate.matches(stack))
    }
}

/// Operational `(input, reagent)` snapshot used by `minecraft:brewing`.
#[derive(Debug, Clone)]
pub struct BrewingInput {
    /// Bottle-stack snapshot.
    pub input: ItemStack,
    /// Reagent-stack snapshot.
    pub reagent: ItemStack,
}

impl BrewingInput {
    /// Creates an operational brewing snapshot.
    #[must_use]
    pub const fn new(input: ItemStack, reagent: ItemStack) -> Self {
        Self { input, reagent }
    }
}

// SAFETY: This Steel-owned key uniquely identifies a brewing matching snapshot.
unsafe impl DowncastType for BrewingInput {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:recipe_input/brewing");
}

impl RecipeInput for BrewingInput {
    fn is_empty(&self) -> bool {
        self.input.is_empty() && self.reagent.is_empty()
    }
}

/// One `minecraft:brewing` datapack recipe.
#[derive(Debug)]
pub struct BrewingRecipe {
    /// Brewing recipes are special, non-placeable and not recipe-book learnable.
    pub properties: RecipeProperties,
    /// Accepted bottle stack.
    pub input: PotionIngredient,
    /// Accepted reagent stack.
    pub reagent: PotionIngredient,
    /// Complete output template, including potion components.
    pub output: ItemStackTemplate,
}

impl BrewingRecipe {
    /// Vanilla `BrewingRecipe.assemble` creates the complete output template.
    #[must_use]
    pub fn assemble(&self) -> ItemStack {
        self.output.create()
    }
}

// SAFETY: This Steel-owned key uniquely identifies vanilla brewing recipe data.
unsafe impl DowncastType for BrewingRecipe {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:recipe_data/brewing");
}

impl RecipeData for BrewingRecipe {
    fn properties(&self) -> Option<&RecipeProperties> {
        Some(&self.properties)
    }
}

impl RecipeMatches<BrewingInput> for BrewingRecipe {
    fn matches(&self, input: &BrewingInput) -> bool {
        self.input.test(&input.input) && self.reagent.test(&input.reagent)
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::Identifier;

    use super::*;
    use crate::recipe::vanilla_recipe_types;
    use crate::{
        REGISTRY, TaggedRegistryExt as _, init_vanilla_registry, vanilla_items, vanilla_potions,
        vanilla_recipes,
    };

    #[test]
    fn brewing_matches_container_item_and_exact_potion() {
        init_vanilla_registry();
        let mut water = ItemStack::new(&vanilla_items::POTION);
        water.set_potion(&Identifier::vanilla_static("water"));
        let found = REGISTRY
            .recipes
            .find_match(
                &vanilla_recipe_types::BREWING,
                &BrewingInput::new(water, ItemStack::new(&vanilla_items::NETHER_WART)),
            )
            .expect("water + nether wart must be a brewing recipe");
        assert_eq!(
            found.key(),
            vanilla_recipes::BREWING_POTION_WATER_NETHER_WART.key()
        );
        let output = found.data().assemble();
        assert!(output.is(&vanilla_items::POTION));
        assert_eq!(
            output.potion_key(),
            Some(Identifier::vanilla_static("awkward"))
        );
    }

    #[test]
    fn gunpowder_and_dragons_breath_change_the_container_item() {
        init_vanilla_registry();
        let mut awkward = ItemStack::new(&vanilla_items::POTION);
        awkward.set_potion(&Identifier::vanilla_static("awkward"));
        let splash = REGISTRY
            .recipes
            .find_match(
                &vanilla_recipe_types::BREWING,
                &BrewingInput::new(awkward, ItemStack::new(&vanilla_items::GUNPOWDER)),
            )
            .expect("potion + gunpowder")
            .data()
            .assemble();
        assert!(splash.is(&vanilla_items::SPLASH_POTION));
        assert_eq!(
            splash.potion_key(),
            Some(Identifier::vanilla_static("awkward"))
        );

        let lingering = REGISTRY
            .recipes
            .find_match(
                &vanilla_recipe_types::BREWING,
                &BrewingInput::new(splash, ItemStack::new(&vanilla_items::DRAGON_BREATH)),
            )
            .expect("splash potion + dragon's breath")
            .data()
            .assemble();
        assert!(lingering.is(&vanilla_items::LINGERING_POTION));
        assert_eq!(
            lingering.potion_key(),
            Some(Identifier::vanilla_static("awkward"))
        );
    }

    #[test]
    fn wrong_container_or_missing_potion_predicate_does_not_match() {
        init_vanilla_registry();
        let plain_potion = ItemStack::new(&vanilla_items::POTION);
        let reagent = ItemStack::new(&vanilla_items::NETHER_WART);
        assert!(
            REGISTRY
                .recipes
                .find_match(
                    &vanilla_recipe_types::BREWING,
                    &BrewingInput::new(plain_potion, reagent.clone()),
                )
                .is_none()
        );
        let mut water_bottle = ItemStack::new(&vanilla_items::GLASS_BOTTLE);
        water_bottle.set_potion(&Identifier::vanilla_static("water"));
        assert!(
            REGISTRY
                .recipes
                .find_match(
                    &vanilla_recipe_types::BREWING,
                    &BrewingInput::new(water_bottle, reagent),
                )
                .is_none()
        );
    }

    #[test]
    fn potion_predicate_supports_exact_tag_and_choice() {
        init_vanilla_registry();
        let mut water = ItemStack::new(&vanilla_items::POTION);
        water.set_potion(&Identifier::vanilla_static("water"));
        assert!(PotionsPredicate::Single(&vanilla_potions::WATER).matches(&water));
        assert!(!PotionsPredicate::Single(&vanilla_potions::AWKWARD).matches(&water));
        const CHOICE: &[PotionRef] = &[&vanilla_potions::AWKWARD, &vanilla_potions::WATER];
        assert!(PotionsPredicate::Choice(CHOICE.into()).matches(&water));
        let tradeable = REGISTRY
            .potions
            .get_tag(&Identifier::vanilla_static("tradeable"))
            .expect("vanilla tradeable potion tag");
        let tagged = tradeable[0];
        let mut tagged_stack = ItemStack::new(&vanilla_items::POTION);
        tagged_stack.set_potion(&tagged.key);
        assert!(
            PotionsPredicate::Tag(Identifier::vanilla_static("tradeable")).matches(&tagged_stack)
        );
    }
}
