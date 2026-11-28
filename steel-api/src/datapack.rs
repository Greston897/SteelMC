//! DataPack-API — `org.bukkit.packs.DataPack` + `io.papermc.paper.datapack.Datapack`.
//! Paper 1.20+ добавил `Server#getDataPackManager()`, Steel повторяет.

use steel_utils::Identifier;
use steel_utils::locks::SyncRwLock;
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataPackSource { BuiltIn, World, Server }

#[derive(Debug, Clone)]
pub struct DataPack {
    pub id: Identifier,
    pub title: String,
    pub description: String,
    pub source: DataPackSource,
    pub enabled: bool,
    pub required: bool,
}

impl DataPack {
    pub fn new(id: Identifier, title: impl Into<String>) -> Self {
        Self { id, title: title.into(), description: String::new(), source: DataPackSource::World, enabled: true, required: false }
    }
}

pub struct DataPackManager {
    packs: SyncRwLock<FxHashMap<Identifier, DataPack>>,
}

impl Default for DataPackManager { fn default() -> Self { Self::new() } }
impl DataPackManager {
    pub fn new() -> Self { Self { packs: SyncRwLock::new(FxHashMap::default()) } }
    pub fn register(&self, pack: DataPack) -> bool {
        let mut w = self.packs.write();
        if w.contains_key(&pack.id) { return false; }
        w.insert(pack.id.clone(), pack); true
    }
    pub fn get(&self, id: &Identifier) -> Option<DataPack> { self.packs.read().get(id).cloned() }
    pub fn all(&self) -> Vec<DataPack> { self.packs.read().values().cloned().collect() }
    pub fn enabled(&self) -> Vec<DataPack> { self.packs.read().values().filter(|p| p.enabled).cloned().collect() }
    pub fn set_enabled(&self, id: &Identifier, enabled: bool) -> bool {
        if let Some(p) = self.packs.write().get_mut(id) { p.enabled = enabled; true } else { false }
    }
}
