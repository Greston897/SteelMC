//! Heterogeneous recipe storage with typed per-type views.

use std::sync::atomic::{AtomicU64, Ordering};
use std::{marker::PhantomData, sync::Arc};

use rustc_hash::FxHashMap;
use steel_utils::{Downcast as _, DowncastType, Identifier};

use super::{
    ErasedRecipe, Recipe, RecipeData, RecipeInput, RecipeMatches, RecipeType, RecipeTypeEntryRef,
    RecipeTypeRegistry, vanilla_recipe_types,
};

/// Type-erased recipe handle returned by all-recipe and key lookup APIs.
///
/// Baked recipes borrow their immutable static declaration. Data-pack recipes
/// retain an `Arc`, so a player recipe book or an in-progress craft may finish
/// using its old generation without leaking every `/reload` generation.
#[derive(Clone)]
pub struct UntypedRecipeRef(pub(crate) RecipeHandle);

#[derive(Clone)]
pub(crate) enum RecipeHandle {
    Static(&'static dyn ErasedRecipe),
    Shared(Arc<dyn ErasedRecipe>),
}

impl UntypedRecipeRef {
    /// Wraps a compiled recipe without allocation.
    #[must_use]
    pub fn from_static<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        recipe: &'static Recipe<D, I>,
    ) -> Self {
        Self(RecipeHandle::Static(recipe))
    }

    pub(crate) fn from_shared(recipe: Arc<dyn ErasedRecipe>) -> Self {
        Self(RecipeHandle::Shared(recipe))
    }

    fn erased(&self) -> &dyn ErasedRecipe {
        match &self.0 {
            RecipeHandle::Static(recipe) => *recipe,
            RecipeHandle::Shared(recipe) => recipe.as_ref(),
        }
    }

    #[must_use]
    pub fn key(&self) -> &Identifier {
        self.erased().key()
    }

    #[must_use]
    pub fn recipe_type(&self) -> RecipeTypeEntryRef {
        self.erased().recipe_type()
    }

    #[must_use]
    pub fn data(&self) -> &dyn RecipeData {
        self.erased().data()
    }

    /// Recovers concrete data after an untyped key or all-recipe lookup.
    #[must_use]
    pub fn downcast_data<D: RecipeData + DowncastType>(&self) -> Option<&D> {
        self.erased().data().downcast_ref::<D>()
    }

    fn typed<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &self,
        recipe_type: &'static RecipeType<D, I>,
    ) -> Option<TypedRecipeRef<D, I>> {
        if !std::ptr::eq(self.recipe_type(), recipe_type.entry()) {
            return None;
        }
        self.downcast_data::<D>()?;
        Some(TypedRecipeRef {
            recipe: self.clone(),
            recipe_type,
            _marker: PhantomData,
        })
    }
}

impl std::fmt::Debug for UntypedRecipeRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UntypedRecipeRef")
            .field("key", &self.key())
            .field("recipe_type", &self.recipe_type().key)
            .field("data", &self.data())
            .finish()
    }
}

/// Recipe handle with its concrete data and input types restored.
pub struct TypedRecipeRef<D: RecipeMatches<I> + DowncastType, I: RecipeInput> {
    recipe: UntypedRecipeRef,
    recipe_type: &'static RecipeType<D, I>,
    _marker: PhantomData<fn() -> (D, I)>,
}

impl<D: RecipeMatches<I> + DowncastType, I: RecipeInput> Clone for TypedRecipeRef<D, I> {
    fn clone(&self) -> Self {
        Self {
            recipe: self.recipe.clone(),
            recipe_type: self.recipe_type,
            _marker: PhantomData,
        }
    }
}

impl<D: RecipeMatches<I> + DowncastType, I: RecipeInput> TypedRecipeRef<D, I> {
    #[must_use]
    pub fn key(&self) -> &Identifier {
        self.recipe.key()
    }

    #[must_use]
    pub fn data(&self) -> &D {
        self.recipe
            .downcast_data()
            .expect("typed recipe handle validated its data type")
    }

    #[must_use]
    pub const fn recipe_type(&self) -> &'static RecipeType<D, I> {
        self.recipe_type
    }
}

impl<D: RecipeMatches<I> + DowncastType, I: RecipeInput> std::fmt::Debug for TypedRecipeRef<D, I> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TypedRecipeRef")
            .field("key", &self.key())
            .field("recipe_type", &self.recipe_type.key())
            .field("data", &self.data())
            .finish()
    }
}

/// Caches the last successful recipe for one operational recipe type.
///
/// This mirrors Vanilla's `RecipeManager.CachedCheck`: the cached recipe is
/// tested first, then matching falls back to the registry's deterministic scan.
pub struct CachedRecipeCheck<D: RecipeMatches<I> + DowncastType, I: RecipeInput> {
    recipe_type: &'static RecipeType<D, I>,
    last_recipe: Option<TypedRecipeRef<D, I>>,
    last_generation: u64,
}

impl<D: RecipeMatches<I> + DowncastType, I: RecipeInput> CachedRecipeCheck<D, I> {
    /// Creates an empty cache for one recipe type.
    #[must_use]
    pub const fn new(recipe_type: &'static RecipeType<D, I>) -> Self {
        Self {
            recipe_type,
            last_recipe: None,
            last_generation: u64::MAX,
        }
    }

    /// Finds a matching recipe, testing the last successful recipe first.
    pub fn find_match(
        &mut self,
        registry: &RecipeRegistry,
        input: &I,
    ) -> Option<TypedRecipeRef<D, I>> {
        if input.is_empty() {
            return None;
        }
        if self.last_generation == registry.generation()
            && let Some(recipe) = &self.last_recipe
            && recipe.data().matches(input)
        {
            return Some(recipe.clone());
        }
        let recipe = registry.find_match(self.recipe_type, input)?;
        self.last_recipe = Some(recipe.clone());
        self.last_generation = registry.generation();
        Some(recipe)
    }
}

/// Typed recipes belonging to one operational recipe type.
pub struct TypedRecipeSet<'a, D: RecipeMatches<I> + DowncastType, I: RecipeInput> {
    registry: &'a RecipeRegistry,
    recipe_type: &'static RecipeType<D, I>,
    indices: &'a [usize],
}

impl<D: RecipeMatches<I> + DowncastType, I: RecipeInput> TypedRecipeSet<'_, D, I> {
    pub fn iter(&self) -> impl Iterator<Item = TypedRecipeRef<D, I>> + '_ {
        self.indices.iter().filter_map(|index| {
            self.registry
                .recipes
                .get(*index)
                .and_then(|recipe| recipe.typed(self.recipe_type))
        })
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.indices.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }
}

/// Selects the recipe namespace captured by an operation or loot context.
#[derive(Clone, Default)]
pub enum RecipeLookup {
    /// Compatibility view over the compiled vanilla registry.
    #[default]
    Baked,
    /// One coherent server reload generation.
    Snapshot(Arc<RecipeRegistry>),
}

impl RecipeLookup {
    /// Collects all matches from one coherent namespace.
    #[must_use]
    pub fn matching<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &self,
        recipe_type: &'static RecipeType<D, I>,
        input: &I,
    ) -> Vec<TypedRecipeRef<D, I>> {
        match self {
            Self::Baked => crate::REGISTRY
                .recipes
                .matching(recipe_type, input)
                .collect(),
            Self::Snapshot(registry) => registry.matching(recipe_type, input).collect(),
        }
    }

    /// Finds a match without consulting a different reload generation.
    #[must_use]
    pub fn find_match<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &self,
        recipe_type: &'static RecipeType<D, I>,
        input: &I,
    ) -> Option<TypedRecipeRef<D, I>> {
        match self {
            Self::Baked => crate::REGISTRY.recipes.find_match(recipe_type, input),
            Self::Snapshot(registry) => registry.find_match(recipe_type, input),
        }
    }
}

/// Central storage for recipes of every registered concrete type.
#[derive(Clone)]
pub struct RecipeRegistry {
    generation: u64,
    recipes: Vec<UntypedRecipeRef>,
    by_key: FxHashMap<Identifier, usize>,
    by_type: FxHashMap<Identifier, Vec<usize>>,
    allows_registering: bool,
}

impl RecipeRegistry {
    #[must_use]
    pub fn new() -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        Self {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            recipes: Vec::new(),
            by_key: FxHashMap::default(),
            by_type: FxHashMap::default(),
            allows_registering: true,
        }
    }

    /// Registers a concrete static recipe.
    pub fn register<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &mut self,
        recipe: &'static Recipe<D, I>,
    ) {
        assert!(
            self.allows_registering,
            "Cannot register recipes after the registry has been frozen"
        );
        assert!(
            !self.by_key.contains_key(recipe.key()),
            "Cannot register duplicate recipe key: {}",
            recipe.key()
        );
        let index = self.recipes.len();
        let erased = UntypedRecipeRef::from_static(recipe);
        self.recipes.push(erased);
        self.by_key.insert(recipe.key().clone(), index);
        self.by_type
            .entry(recipe.recipe_type().key().clone())
            .or_default()
            .push(index);
    }

    /// Replaces an entry with the same persistent key before freeze.
    pub fn replace<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &mut self,
        recipe: &'static Recipe<D, I>,
    ) -> Option<UntypedRecipeRef> {
        assert!(
            self.allows_registering,
            "Cannot replace recipes after the registry has been frozen"
        );
        let index = self.by_key.get(recipe.key()).copied()?;
        let replacement = UntypedRecipeRef::from_static(recipe);
        let previous = std::mem::replace(&mut self.recipes[index], replacement);
        if let Some(indices) = self.by_type.get_mut(&previous.recipe_type().key) {
            indices.retain(|stored| *stored != index);
        }
        self.by_type
            .entry(recipe.recipe_type().key().clone())
            .or_default()
            .push(index);
        Some(previous)
    }

    /// Inserts or replaces an owned recipe while preparing an unfrozen registry.
    ///
    /// Unlike [`Self::replace`], a new key is appended. The caller must still
    /// [`Self::freeze`] the registry before publishing it, which validates the
    /// canonical recipe type and restores deterministic identifier order.
    pub fn register_or_replace_owned<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &mut self,
        recipe: Arc<Recipe<D, I>>,
    ) -> Option<UntypedRecipeRef> {
        assert!(
            self.allows_registering,
            "Cannot replace recipes after the registry has been frozen"
        );
        let replacement = UntypedRecipeRef::from_shared(recipe);
        if let Some(index) = self.by_key.get(replacement.key()).copied() {
            let previous = std::mem::replace(&mut self.recipes[index], replacement);
            if let Some(indices) = self.by_type.get_mut(&previous.recipe_type().key) {
                indices.retain(|stored| *stored != index);
            }
            let type_key = self.recipes[index].recipe_type().key.clone();
            self.by_type.entry(type_key).or_default().push(index);
            Some(previous)
        } else {
            let index = self.recipes.len();
            let key = replacement.key().clone();
            let type_key = replacement.recipe_type().key.clone();
            self.recipes.push(replacement);
            self.by_key.insert(key, index);
            self.by_type.entry(type_key).or_default().push(index);
            None
        }
    }

    /// Identity of this immutable recipe generation, used to invalidate quick-check caches.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Starts a mutable reload generation from the immutable baked recipes.
    #[must_use]
    pub fn prepare_overlay(&self) -> Self {
        // Always rebuild from compiled entries. Cloning an active overlay would
        // retain deleted datapack recipes and their `Arc` allocations forever.
        let mut overlay = Self::new();
        for recipe in self
            .recipes
            .iter()
            .filter(|recipe| matches!(recipe.0, RecipeHandle::Static(_)))
            .cloned()
        {
            let index = overlay.recipes.len();
            overlay.by_key.insert(recipe.key().clone(), index);
            overlay
                .by_type
                .entry(recipe.recipe_type().key().clone())
                .or_default()
                .push(index);
            overlay.recipes.push(recipe);
        }
        overlay
    }

    /// Freezes and sorts recipe lookup order by full identifier, matching
    /// Vanilla's sorted resource loading before `RecipeMap` construction.
    pub fn freeze(&mut self, recipe_types: &RecipeTypeRegistry) {
        for recipe in &self.recipes {
            let Some(registered_type) = recipe_types.by_key(&recipe.recipe_type().key) else {
                panic!(
                    "Recipe {} uses unregistered recipe type {}",
                    recipe.key(),
                    recipe.recipe_type().key
                );
            };
            assert!(
                std::ptr::eq(registered_type, recipe.recipe_type()),
                "Recipe {} does not use the canonical recipe type {}",
                recipe.key(),
                recipe.recipe_type().key
            );
            assert_eq!(
                recipe.data().downcast_type_key(),
                registered_type.data_type_key(),
                "Recipe {} data does not match recipe type {}",
                recipe.key(),
                recipe.recipe_type().key
            );
        }

        self.recipes
            .sort_by(|left, right| left.key().cmp(right.key()));
        self.by_key.clear();
        self.by_type.clear();
        for (index, recipe) in self.recipes.iter().cloned().enumerate() {
            self.by_key.insert(recipe.key().clone(), index);
            self.by_type
                .entry(recipe.recipe_type().key().clone())
                .or_default()
                .push(index);
        }
        self.allows_registering = false;
    }

    #[must_use]
    pub fn by_key(&self, key: &Identifier) -> Option<UntypedRecipeRef> {
        self.by_key
            .get(key)
            .and_then(|index| self.recipes.get(*index))
            .cloned()
    }

    pub fn iter(&self) -> impl Iterator<Item = UntypedRecipeRef> + '_ {
        self.recipes.iter().cloned()
    }

    #[must_use]
    pub fn by_type<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &self,
        recipe_type: &'static RecipeType<D, I>,
    ) -> TypedRecipeSet<'_, D, I> {
        TypedRecipeSet {
            registry: self,
            recipe_type,
            indices: self
                .by_type
                .get(recipe_type.key())
                .map_or(&[], Vec::as_slice),
        }
    }

    /// Iterates every matching recipe in deterministic key order.
    pub fn matching<'registry, D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &'registry self,
        recipe_type: &'static RecipeType<D, I>,
        input: &'registry I,
    ) -> impl Iterator<Item = TypedRecipeRef<D, I>> + 'registry {
        let indices = self
            .by_type
            .get(recipe_type.key())
            .map_or(&[][..], Vec::as_slice);
        indices.iter().filter_map(move |index| {
            let recipe = self.recipes.get(*index)?.typed(recipe_type)?;
            (!input.is_empty() && recipe.data().matches(input)).then_some(recipe)
        })
    }

    /// Finds the first matching recipe in deterministic registry order.
    #[must_use]
    pub fn find_match<D: RecipeMatches<I> + DowncastType, I: RecipeInput>(
        &self,
        recipe_type: &'static RecipeType<D, I>,
        input: &I,
    ) -> Option<TypedRecipeRef<D, I>> {
        if input.is_empty() {
            return None;
        }
        self.matching(recipe_type, input).next()
    }

    /// Tests Vanilla's `BREWING_INPUTS` item-only property set. Potion predicates
    /// are checked later by `BrewingRecipe::matches`, not by the item property set.
    #[must_use]
    pub fn is_brewing_input(&self, stack: &crate::item_stack::ItemStack) -> bool {
        !stack.is_empty()
            && self
                .by_type(&vanilla_recipe_types::BREWING)
                .iter()
                .any(|recipe| recipe.data().input.ingredient.test(stack))
    }

    /// Tests Vanilla's `BREWING_REAGENTS` item-only property set.
    #[must_use]
    pub fn is_brewing_reagent(&self, stack: &crate::item_stack::ItemStack) -> bool {
        !stack.is_empty()
            && self
                .by_type(&vanilla_recipe_types::BREWING)
                .iter()
                .any(|recipe| recipe.data().reagent.ingredient.test(stack))
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.recipes.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.recipes.is_empty()
    }
}

impl Default for RecipeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use steel_utils::{DowncastType, DowncastTypeKey, Identifier};

    use crate::item_stack::ItemStack;
    use crate::recipe::{
        CachedRecipeCheck, CraftingInput, CraftingRecipe, Ingredient, Recipe, RecipeData,
        RecipeInput, RecipeMatches, RecipeRegistry, RecipeType, RecipeTypeRegistry,
        vanilla_recipe_types,
    };
    use crate::{REGISTRY, init_vanilla_registry, vanilla_items, vanilla_recipes};

    #[test]
    fn generated_static_and_registry_lookup_share_the_same_recipe_data() {
        init_vanilla_registry();

        let direct = &*vanilla_recipes::IRON_PICKAXE;
        let Some(registered) = REGISTRY.recipes.by_key(direct.key()) else {
            panic!("generated iron pickaxe recipe was not registered");
        };
        let Some(registered_data) = registered.downcast_data::<CraftingRecipe>() else {
            panic!("registered iron pickaxe did not retain crafting data");
        };

        assert!(std::ptr::eq(registered_data, direct.data()));
        let CraftingRecipe::Shaped(shaped) = direct.data() else {
            panic!("iron pickaxe must remain a shaped recipe");
        };
        assert_eq!((shaped.width, shaped.height), (3, 3));
    }

    #[test]
    fn generated_recipe_result_preserves_extracted_component_patch() {
        use crate::data_components::vanilla_components::SUSPICIOUS_STEW_EFFECTS;

        init_vanilla_registry();
        let CraftingRecipe::Shapeless(recipe) = vanilla_recipes::SUSPICIOUS_STEW_FROM_ALLIUM.data()
        else {
            panic!("allium suspicious stew must remain shapeless");
        };

        let result = recipe.result.create();
        let Some(effects) = result.get(SUSPICIOUS_STEW_EFFECTS) else {
            panic!("suspicious stew result lost its extracted effects");
        };
        assert_eq!(effects.effects().len(), 1);
        assert_eq!(effects.effects()[0].duration(), 60);
    }

    #[test]
    fn typed_matching_finds_the_generated_iron_pickaxe_recipe() {
        init_vanilla_registry();
        let empty = ItemStack::empty;
        let input = CraftingInput::new(
            3,
            3,
            vec![
                ItemStack::new(&vanilla_items::IRON_INGOT),
                ItemStack::new(&vanilla_items::IRON_INGOT),
                ItemStack::new(&vanilla_items::IRON_INGOT),
                empty(),
                ItemStack::new(&vanilla_items::STICK),
                empty(),
                empty(),
                ItemStack::new(&vanilla_items::STICK),
                empty(),
            ],
        );

        let Some(found) = REGISTRY
            .recipes
            .find_match(&vanilla_recipe_types::CRAFTING, &input)
        else {
            panic!("iron pickaxe input should match a crafting recipe");
        };

        assert_eq!(found.key(), vanilla_recipes::IRON_PICKAXE.key());
    }

    #[test]
    fn every_extracted_recipe_is_present_in_its_operational_type_bucket() {
        init_vanilla_registry();

        assert_eq!(REGISTRY.recipe_types.len(), 8);
        assert_eq!(REGISTRY.recipes.len(), 2_042);
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::BREWING)
                .len(),
            279
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::CRAFTING)
                .len(),
            1_266
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::SMELTING)
                .len(),
            73
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::BLASTING)
                .len(),
            25
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::SMOKING)
                .len(),
            9
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::CAMPFIRE_COOKING)
                .len(),
            9
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::STONECUTTING)
                .len(),
            351
        );
        assert_eq!(
            REGISTRY
                .recipes
                .by_type(&vanilla_recipe_types::SMITHING)
                .len(),
            30
        );
    }

    #[derive(Debug)]
    struct PluginData {
        required: i32,
    }

    // SAFETY: This test-only key uniquely identifies the plugin-like recipe data.
    unsafe impl DowncastType for PluginData {
        const TYPE_KEY: DowncastTypeKey =
            DowncastTypeKey::new("steel:test/recipe_data/plugin_machine");
    }

    impl RecipeData for PluginData {}

    #[derive(Debug)]
    struct PluginInput(i32);

    // SAFETY: This test-only key uniquely identifies the plugin-like input snapshot.
    unsafe impl DowncastType for PluginInput {
        const TYPE_KEY: DowncastTypeKey =
            DowncastTypeKey::new("steel:test/recipe_input/plugin_machine");
    }

    impl RecipeInput for PluginInput {
        fn is_empty(&self) -> bool {
            false
        }
    }

    impl RecipeMatches<PluginInput> for PluginData {
        fn matches(&self, input: &PluginInput) -> bool {
            self.required == input.0
        }
    }

    static PLUGIN_TYPE: RecipeType<PluginData, PluginInput> =
        RecipeType::new(Identifier::new_static("test_plugin", "pulverizing"));
    static PLUGIN_RECIPE: LazyLock<Recipe<PluginData, PluginInput>> = LazyLock::new(|| {
        Recipe::new(
            Identifier::new_static("test_plugin", "pulverize_ore"),
            &PLUGIN_TYPE,
            PluginData { required: 7 },
        )
    });

    #[test]
    fn plugin_type_keeps_custom_data_typed_through_matching_and_key_lookup() {
        let mut types = RecipeTypeRegistry::new();
        types.register(&PLUGIN_TYPE);
        types.freeze();
        let mut recipes = RecipeRegistry::new();
        recipes.register(&PLUGIN_RECIPE);
        recipes.freeze(&types);

        let Some(found) = recipes.find_match(&PLUGIN_TYPE, &PluginInput(7)) else {
            panic!("plugin recipe should match its custom input");
        };
        assert_eq!(found.data().required, 7);

        let Some(untyped) = recipes.by_key(PLUGIN_RECIPE.key()) else {
            panic!("plugin recipe should be available by persistent key");
        };
        assert_eq!(
            untyped
                .downcast_data::<PluginData>()
                .map(|data| data.required),
            Some(7)
        );
    }

    static CACHE_MATCH_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Debug)]
    struct CacheData {
        required: i32,
    }

    // SAFETY: This test-only key uniquely identifies cached recipe data.
    unsafe impl DowncastType for CacheData {
        const TYPE_KEY: DowncastTypeKey =
            DowncastTypeKey::new("steel:test/recipe_data/cached_check");
    }

    impl RecipeData for CacheData {}

    #[derive(Debug)]
    struct CacheInput(i32);

    // SAFETY: This test-only key uniquely identifies cached recipe input.
    unsafe impl DowncastType for CacheInput {
        const TYPE_KEY: DowncastTypeKey =
            DowncastTypeKey::new("steel:test/recipe_input/cached_check");
    }

    impl RecipeInput for CacheInput {
        fn is_empty(&self) -> bool {
            false
        }
    }

    impl RecipeMatches<CacheInput> for CacheData {
        fn matches(&self, input: &CacheInput) -> bool {
            CACHE_MATCH_CALLS.fetch_add(1, Ordering::Relaxed);
            self.required == input.0
        }
    }

    static CACHE_TYPE: RecipeType<CacheData, CacheInput> =
        RecipeType::new(Identifier::new_static("test_plugin", "cached_machine"));
    static CACHE_NON_MATCH: LazyLock<Recipe<CacheData, CacheInput>> = LazyLock::new(|| {
        Recipe::new(
            Identifier::new_static("test_plugin", "a_non_match"),
            &CACHE_TYPE,
            CacheData { required: 3 },
        )
    });
    static CACHE_MATCH: LazyLock<Recipe<CacheData, CacheInput>> = LazyLock::new(|| {
        Recipe::new(
            Identifier::new_static("test_plugin", "b_match"),
            &CACHE_TYPE,
            CacheData { required: 7 },
        )
    });

    #[test]
    fn cached_check_tests_the_last_successful_recipe_before_scanning() {
        let mut types = RecipeTypeRegistry::new();
        types.register(&CACHE_TYPE);
        types.freeze();
        let mut recipes = RecipeRegistry::new();
        recipes.register(&CACHE_NON_MATCH);
        recipes.register(&CACHE_MATCH);
        recipes.freeze(&types);
        let mut cache = CachedRecipeCheck::new(&CACHE_TYPE);
        CACHE_MATCH_CALLS.store(0, Ordering::Relaxed);

        assert_eq!(
            cache
                .find_match(&recipes, &CacheInput(7))
                .as_ref()
                .map(super::TypedRecipeRef::key),
            Some(CACHE_MATCH.key())
        );
        assert_eq!(CACHE_MATCH_CALLS.load(Ordering::Relaxed), 2);

        assert_eq!(
            cache
                .find_match(&recipes, &CacheInput(7))
                .as_ref()
                .map(super::TypedRecipeRef::key),
            Some(CACHE_MATCH.key())
        );
        assert_eq!(CACHE_MATCH_CALLS.load(Ordering::Relaxed), 3);

        assert!(cache.find_match(&recipes, &CacheInput(9)).is_none());
        assert_eq!(CACHE_MATCH_CALLS.load(Ordering::Relaxed), 6);
        assert_eq!(
            cache
                .find_match(&recipes, &CacheInput(7))
                .as_ref()
                .map(super::TypedRecipeRef::key),
            Some(CACHE_MATCH.key())
        );
        assert_eq!(CACHE_MATCH_CALLS.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn shapeless_matching_backtracks_when_ingredients_overlap() {
        init_vanilla_registry();
        let choice = Ingredient::Choice(
            vec![&*vanilla_items::RED_DYE, &*vanilla_items::BLUE_DYE].into_boxed_slice(),
        );
        let exact_red = Ingredient::Item(&vanilla_items::RED_DYE);
        let input = CraftingInput::new(
            2,
            1,
            vec![
                ItemStack::new(&vanilla_items::RED_DYE),
                ItemStack::new(&vanilla_items::BLUE_DYE),
            ],
        );
        let recipe = CraftingRecipe::Shapeless(crate::recipe::ShapelessRecipe::new(
            crate::recipe::RecipeProperties::special(),
            vec![choice, exact_red].into_boxed_slice(),
            crate::item_stack_template::ItemStackTemplate::new(&vanilla_items::PURPLE_DYE),
        ));

        assert!(recipe.matches(&input));
    }
}
