//! InventoryMeta-API — `org.bukkit.inventory.meta.ItemMeta` + Paper `ItemMeta` + `Damageable`, `Enchantable`, `SkullMeta`, `BookMeta`, `PotionMeta`.
//! Steel повторяет 1:1, данные хранятся в `PersistentDataContainer`.

use steel_utils::Identifier;
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Default)]
pub struct ItemMeta {
    pub display_name: Option<String>,
    pub lore: Vec<String>,
    pub custom_model_data: Option<i32>,
    pub enchantments: FxHashMap<Identifier, i32>,
    pub flags: Vec<String>,
    pub unbreakable: bool,
    pub damage: Option<i32>,
    pub repair_cost: Option<i32>,
    pub attributes: Vec<String>,
    pub pdc: FxHashMap<String, String>,
    pub skull_owner: Option<String>,
    pub book_title: Option<String>,
    pub book_author: Option<String>,
    pub book_pages: Vec<String>,
    pub potion_effects: Vec<String>,
}

impl ItemMeta {
    pub fn new() -> Self { Self::default() }
    pub fn display_name(mut self, name: impl Into<String>) -> Self { self.display_name = Some(name.into()); self }
    pub fn lore(mut self, lore: Vec<String>) -> Self { self.lore = lore; self }
    pub fn enchant(mut self, ench: Identifier, level: i32) -> Self { self.enchantments.insert(ench, level); self }
    pub fn unbreakable(mut self, v: bool) -> Self { self.unbreakable = v; self }
    pub fn has_enchant(&self, ench: &Identifier) -> bool { self.enchantments.contains_key(ench) }
    pub fn level(&self, ench: &Identifier) -> Option<i32> { self.enchantments.get(ench).copied() }
    pub fn add_flag(mut self, flag: impl Into<String>) -> Self { self.flags.push(flag.into()); self }
}
