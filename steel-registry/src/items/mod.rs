use std::sync::OnceLock;

use rustc_hash::FxHashMap;

use steel_utils::{DowncastType, DowncastTypeKey, Identifier};
use text_components::TextComponent;

pub mod item;

use crate::{
    REGISTRY, RegistryExt, RegistryTags, TaggedRegistryExt,
    blocks::BlockRef,
    data_components::{
        DataComponentMap,
        vanilla_components::{ITEM_MODEL, ITEM_NAME},
    },
    item_stack::ItemStack,
    vanilla_items,
};

/// A Minecraft item type.
pub struct Item {
    pub key: Identifier,
    pub components: DataComponentMap,
    /// The block held by vanilla `BlockItem`
    pub block: Option<BlockRef>,
    /// The item key returned when this item is used in crafting (e.g., "bucket" from `milk_bucket`).
    /// Stored as an Identifier to avoid circular reference issues during initialization.
    pub craft_remainder: Option<Identifier>,
    /// Cached registry ID, set during registration for O(1) lookup on hot paths.
    pub id: OnceLock<usize>,
}

impl std::fmt::Debug for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Item").field("key", &self.key).finish()
    }
}

impl Item {
    /// Creates an item with Vanilla's mandatory name and default model components.
    #[must_use]
    pub fn new(
        key: Identifier,
        item_name: TextComponent,
        craft_remainder: Option<Identifier>,
    ) -> Self {
        let mut components = DataComponentMap::common_item_components();
        components.set(ITEM_NAME, Some(item_name));
        components.set(ITEM_MODEL, Some(key.clone()));
        Self {
            key,
            components,
            block: None,
            craft_remainder,
            id: OnceLock::new(),
        }
    }

    #[must_use]
    pub fn from_block(block: BlockRef, item_name: TextComponent) -> Self {
        let mut item = Self::new(block.key.clone(), item_name, None);
        item.block = Some(block);
        item
    }

    #[must_use]
    pub fn from_block_custom_name(
        block: BlockRef,
        name: &'static str,
        item_name: TextComponent,
    ) -> Self {
        let mut item = Self::new(Identifier::vanilla_static(name), item_name, None);
        item.block = Some(block);
        item
    }

    /// Builder method to set a component on this item. Used during static initialization.
    #[must_use]
    pub fn builder_set<T: crate::data_components::Component + DowncastType>(
        mut self,
        component: crate::data_components::DataComponentType<T>,
        value: Option<T>,
    ) -> Self {
        self.components.set(component, value);
        self
    }

    /// Returns the item stack that remains after this item is used in crafting.
    /// For example, `milk_bucket` returns an empty bucket.
    #[must_use]
    pub fn get_crafting_remainder(&self) -> ItemStack {
        match &self.craft_remainder {
            Some(remainder_key) => {
                if let Some(remainder_item) = REGISTRY.items.by_key(remainder_key) {
                    ItemStack::new(remainder_item)
                } else {
                    ItemStack::empty()
                }
            }
            None => ItemStack::empty(),
        }
    }

    /// Returns `true` if this item is tagged with the given tag.
    pub fn has_tag(&'static self, tag: &Identifier) -> bool {
        REGISTRY.items.is_in_tag(self, tag)
    }
}

pub type ItemRef = &'static Item;

pub struct ItemRegistry {
    items_by_id: Vec<ItemRef>,
    items_by_key: FxHashMap<Identifier, usize>,
    items_by_block: FxHashMap<Identifier, usize>,
    tags: RegistryTags,
    allows_registering: bool,
}

// SAFETY: This Steel-owned key uniquely identifies the item registry.
unsafe impl DowncastType for ItemRegistry {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:registry/item");
}

impl Default for ItemRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ItemRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            items_by_id: Vec::new(),
            items_by_key: FxHashMap::default(),
            items_by_block: FxHashMap::default(),
            tags: RegistryTags::default(),
            allows_registering: true,
        }
    }

    pub fn register(&mut self, item: ItemRef) -> usize {
        assert!(
            self.allows_registering,
            "Cannot register items after the registry has been frozen"
        );

        let id = self.items_by_id.len();
        let cached = item.id.get_or_init(|| id);
        assert_eq!(*cached, id, "item registered with conflicting id");
        self.items_by_key.insert(item.key.clone(), id);
        self.items_by_id.push(item);

        id
    }

    /// Registers the vanilla `BlockItem` association used by `Block.asItem()`.
    pub fn register_block_item(&mut self, block: BlockRef, item: ItemRef) {
        assert!(
            self.allows_registering,
            "Cannot register block items after the registry has been frozen"
        );
        let Some(&item_id) = self.items_by_key.get(&item.key) else {
            panic!("Cannot associate an unregistered item with a block");
        };
        self.items_by_block.insert(block.key.clone(), item_id);
    }

    /// Returns whether this item is Vanilla's `BlockItem` or one of its subclasses.
    ///
    /// The extracted blockItem target identifies the class capability
    #[must_use]
    pub const fn is_block_item(&self, item: ItemRef) -> bool {
        item.block.is_some()
    }

    /// Returns the item associated with this block, or air when it has no block item.
    ///
    /// Vanilla equivalent: `Item.byBlock(Block)` / `Block.asItem()`.
    #[must_use]
    pub fn by_block(&self, block: BlockRef) -> ItemRef {
        self.items_by_block
            .get(&block.key)
            .map_or(&*vanilla_items::AIR, |&item_id| self.items_by_id[item_id])
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, ItemRef)> + '_ {
        self.items_by_id
            .iter()
            .enumerate()
            .map(|(id, &item)| (id, item))
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::Identifier;
    use text_components::TextComponent;

    use super::Item;
    use crate::{
        REGISTRY, TaggedRegistryExt as _,
        data_components::vanilla_components::{ITEM_MODEL, ITEM_NAME, TOOL},
        init_vanilla_registry, vanilla_blocks, vanilla_items,
    };

    #[test]
    fn new_item_uses_its_key_as_the_default_model() {
        let key = Identifier::new_static("steel", "test_item");
        let name = TextComponent::plain("Test Item");
        let item = Item::new(key.clone(), name.clone(), None);

        assert_eq!(item.components.get_ref(ITEM_MODEL), Some(&key));
        assert_eq!(item.components.get_ref(ITEM_NAME), Some(&name));
    }

    #[test]
    fn extracted_block_item_associations_match_vanilla() {
        init_vanilla_registry();

        assert_eq!(
            REGISTRY.items.by_block(&vanilla_blocks::LEAF_LITTER),
            &*vanilla_items::LEAF_LITTER
        );
        assert_eq!(
            REGISTRY.items.by_block(&vanilla_blocks::REDSTONE_WIRE),
            &*vanilla_items::REDSTONE
        );
        assert_eq!(
            REGISTRY.items.by_block(&vanilla_blocks::WALL_TORCH),
            &*vanilla_items::TORCH
        );
        assert_eq!(
            REGISTRY.items.by_block(&vanilla_blocks::BIG_DRIPLEAF_STEM),
            &*vanilla_items::BIG_DRIPLEAF
        );
        assert_eq!(
            REGISTRY.items.by_block(&vanilla_blocks::FIRE),
            &*vanilla_items::AIR
        );
    }

    #[test]
    fn block_item_capability_includes_extracted_vanilla_subclasses() {
        init_vanilla_registry();

        for item in [
            &*vanilla_items::STONE,
            &*vanilla_items::OAK_DOOR,
            &*vanilla_items::OAK_SIGN,
            &*vanilla_items::OAK_HANGING_SIGN,
            &*vanilla_items::WHITE_BED,
            &*vanilla_items::WHITE_BANNER,
            &*vanilla_items::SCAFFOLDING,
            &*vanilla_items::LILY_PAD,
            &*vanilla_items::STRUCTURE_BLOCK,
            &*vanilla_items::POWDER_SNOW_BUCKET,
        ] {
            assert!(REGISTRY.items.is_block_item(item));
        }
        assert!(
            !REGISTRY
                .items
                .is_block_item(&vanilla_items::DIAMOND_PICKAXE)
        );
    }

    /// Vanilla mining speed and drop rules live in the `mineable/*` and
    /// `incorrect_for_*_tool` block tags. A build that drops them makes every
    /// tool mine at hand speed and drop nothing, so the tag contents are pinned
    /// here against the vanilla 26.3 fixture.
    #[test]
    fn vanilla_tool_tags_are_loaded_with_their_vanilla_membership() {
        init_vanilla_registry();

        let fixture = include_str!("../../../steel-core/test_assets/26_3_synced_tags.json");
        let synced_tags: serde_json::Value =
            serde_json::from_str(fixture).expect("vanilla tag fixture parses");
        let blocks = synced_tags["registries"]["minecraft:block"]
            .as_object()
            .expect("fixture carries the block registry");

        for path in [
            "mineable/pickaxe",
            "mineable/axe",
            "mineable/shovel",
            "mineable/hoe",
            "needs_stone_tool",
            "needs_iron_tool",
            "needs_diamond_tool",
            "incorrect_for_wooden_tool",
            "incorrect_for_stone_tool",
            "incorrect_for_iron_tool",
            "incorrect_for_diamond_tool",
            "incorrect_for_netherite_tool",
            "incorrect_for_gold_tool",
            "incorrect_for_copper_tool",
            "shears_extreme_breaking_speed",
            "shears_major_breaking_speed",
            "shears_minor_breaking_speed",
            "sword_efficient",
            "sword_instantly_mines",
        ] {
            let tag = Identifier::vanilla_static(path);
            let expected = blocks
                .get(&format!("minecraft:{path}"))
                .and_then(|values| values.as_array())
                .expect("fixture lists every vanilla tool tag");
            let actual: Vec<String> = REGISTRY
                .blocks
                .iter_tag(&tag)
                .map(|block| format!("minecraft:{}", block.key.path))
                .collect();
            assert_eq!(
                actual.len(),
                expected.len(),
                "#{path} has {} members, vanilla has {}",
                actual.len(),
                expected.len()
            );
            assert_eq!(
                actual,
                expected
                    .iter()
                    .map(|value| value.as_str().expect("tag entries are strings").to_owned())
                    .collect::<Vec<_>>(),
                "#{path} membership drifted from vanilla"
            );
        }
    }

    /// Bedrock is the canonical unbreakable block: a positive destroy time here
    /// would let survival players mine it.
    #[test]
    fn bedrock_stays_unbreakable() {
        init_vanilla_registry();

        let bedrock = &*vanilla_blocks::BEDROCK;
        assert!(
            bedrock.config.destroy_time < 0.0,
            "bedrock must keep a negative destroy time, got {}",
            bedrock.config.destroy_time
        );
        assert!(bedrock.config.requires_correct_tool_for_drops);
    }

    /// A pickaxe must actually be fast on stone and a shovel must not be, which
    /// only holds when the `mineable/*` tags are populated.
    #[test]
    fn tool_speeds_follow_the_vanilla_tags() {
        init_vanilla_registry();

        let stone = vanilla_blocks::STONE.default_state();
        let dirt = vanilla_blocks::DIRT.default_state();
        let pickaxe = vanilla_items::IRON_PICKAXE
            .components
            .get_ref(TOOL)
            .expect("pickaxe tool");
        let shovel = vanilla_items::IRON_SHOVEL
            .components
            .get_ref(TOOL)
            .expect("shovel tool");

        assert_eq!(pickaxe.get_mining_speed(stone), 6.0);
        assert!(pickaxe.is_correct_for_drops(stone));
        assert_eq!(pickaxe.get_mining_speed(dirt), 1.0);
        assert_eq!(shovel.get_mining_speed(dirt), 6.0);
        assert!(shovel.is_correct_for_drops(dirt));
        assert_eq!(shovel.get_mining_speed(stone), 1.0);
    }
}

crate::impl_registry_ext!(ItemRegistry, Item, items_by_id, items_by_key);
crate::impl_tagged_registry!(ItemRegistry, items_by_key, "item");

crate::impl_registry_entry_eq!(Item);

impl crate::RegistryEntry for Item {
    fn key(&self) -> &Identifier {
        &self.key
    }

    fn try_id(&self) -> Option<usize> {
        self.id.get().copied()
    }
}
