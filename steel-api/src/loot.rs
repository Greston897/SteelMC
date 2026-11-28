//! Loot-API — `org.bukkit.loot.LootTable`, `LootContext`, `LootTableSeed`.
//! Ваниль datapack `loot_table/*.json`, Paper даёт `PlayerLootTableGenerateEvent`.

use steel_utils::Identifier;
use rustc_hash::FxHashMap;
use steel_utils::locks::SyncRwLock;

#[derive(Debug, Clone)]
pub struct LootContext {
    pub looted_entity: Option<i32>,
    pub killer: Option<uuid::Uuid>,
    pub location: Option<glam::DVec3>,
    pub luck: f32,
    pub looting_modifier: i32,
}

impl Default for LootContext { fn default() -> Self { Self { looted_entity: None, killer: None, location: None, luck: 0.0, looting_modifier: 0 } } }

#[derive(Debug, Clone)]
pub struct LootTable {
    pub key: Identifier,
    pub pools: Vec<LootPool>,
}

#[derive(Debug, Clone)]
pub struct LootPool {
    pub rolls: i32,
    pub entries: Vec<LootEntry>,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LootEntry {
    pub item: Identifier,
    pub weight: i32,
    pub count_range: (i32, i32),
    pub functions: Vec<String>,
}

impl LootTable {
    pub fn new(key: Identifier) -> Self { Self { key, pools: Vec::new() } }
    pub fn pool(mut self, pool: LootPool) -> Self { self.pools.push(pool); self }
    pub fn generate(&self, _ctx: &LootContext) -> Vec<(Identifier, i32)> {
        // упрощённо: отдаём первый entry каждого пула
        self.pools.iter().filter_map(|p| p.entries.first().map(|e| (e.item.clone(), e.count_range.0))).collect()
    }
}

pub struct LootManager {
    tables: SyncRwLock<FxHashMap<Identifier, LootTable>>,
}

impl Default for LootManager { fn default() -> Self { Self::new() } }
impl LootManager {
    pub fn new() -> Self { Self { tables: SyncRwLock::new(FxHashMap::default()) } }
    pub fn register(&self, table: LootTable) -> bool {
        let mut w = self.tables.write();
        if w.contains_key(&table.key) { return false; }
        w.insert(table.key.clone(), table); true
    }
    pub fn get(&self, key: &Identifier) -> Option<LootTable> { self.tables.read().get(key).cloned() }
    pub fn generate(&self, key: &Identifier, ctx: &LootContext) -> Vec<(Identifier, i32)> {
        self.tables.read().get(key).map(|t| t.generate(ctx)).unwrap_or_default()
    }
}
