//! Enchantment-API — `org.bukkit.enchantments.Enchantment` + `EnchantmentOffer` + `EnchantmentTarget`.
//! Ваниль registry `minecraft:enchantment`, Paper добавляет `Enchantment#displayName()`.
//! Steel повторяет 1:1, но без `UnsafeEnchant`.

use steel_utils::Identifier;
use rustc_hash::FxHashMap;
use steel_utils::locks::SyncRwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnchantmentTarget {
    Armor, ArmorFeet, ArmorLegs, ArmorTorso, ArmorHead, Weapon, Tool, Bow, FishingRod, Breakable, Wearable, Trident, Crossbow, Vanishable,
}

#[derive(Debug, Clone)]
pub struct Enchantment {
    pub key: Identifier,
    pub max_level: i32,
    pub start_level: i32,
    pub target: EnchantmentTarget,
    pub treasure: bool,
    pub cursed: bool,
    pub conflicts: Vec<Identifier>,
    pub tradeable: bool,
    pub discoverable: bool,
}

impl Enchantment {
    pub fn new(key: Identifier, target: EnchantmentTarget, max_level: i32) -> Self {
        Self { key, max_level, start_level: 1, target, treasure: false, cursed: false, conflicts: Vec::new(), tradeable: true, discoverable: true }
    }
    pub fn treasure(mut self, v: bool) -> Self { self.treasure = v; self }
    pub fn cursed(mut self, v: bool) -> Self { self.cursed = v; self }
}

pub struct EnchantmentRegistry {
    map: SyncRwLock<FxHashMap<Identifier, Enchantment>>,
}

impl Default for EnchantmentRegistry { fn default() -> Self { Self::new() } }
impl EnchantmentRegistry {
    pub fn new() -> Self { Self { map: SyncRwLock::new(FxHashMap::default()) } }
    pub fn register(&self, e: Enchantment) -> bool {
        let mut w = self.map.write();
        if w.contains_key(&e.key) { return false; }
        w.insert(e.key.clone(), e); true
    }
    pub fn get(&self, key: &Identifier) -> Option<Enchantment> { self.map.read().get(key).cloned() }
    pub fn all(&self) -> Vec<Enchantment> { self.map.read().values().cloned().collect() }
    pub fn can_enchant(&self, item: &str, ench: &Identifier) -> bool {
        let _ = (item, ench); true
    }
}

#[derive(Debug, Clone)]
pub struct EnchantmentOffer {
    pub enchantment: Identifier,
    pub level: i32,
    pub cost: i32,
}
