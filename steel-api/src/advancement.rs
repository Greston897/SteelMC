//! Advancement-API — `org.bukkit.advancement` + Paper `Advancement`.
//! Плагин создаёт/читает ачивки, прогресс, критерии, награды.
//! Ваниль хранит их в datapack `advancements/*.json`, Paper даёт `PlayerAdvancementDoneEvent`.
//! Steel повторяет 1:1, но без NMS, типобезопасно.

use steel_utils::Identifier;
use rustc_hash::FxHashMap;
use steel_utils::locks::SyncRwLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancementDisplay {
    pub title: String,
    pub description: String,
    pub icon: Identifier,
    pub frame: AdvancementFrame,
    pub show_toast: bool,
    pub announce: bool,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancementFrame { Task, Goal, Challenge }

#[derive(Debug, Clone)]
pub struct Advancement {
    pub key: Identifier,
    pub parent: Option<Identifier>,
    pub display: Option<AdvancementDisplay>,
    pub criteria: FxHashMap<String, String>,
    pub rewards: AdvancementRewards,
}

#[derive(Debug, Clone, Default)]
pub struct AdvancementRewards {
    pub recipes: Vec<Identifier>,
    pub loot: Vec<Identifier>,
    pub experience: i32,
    pub function: Option<Identifier>,
}

impl Advancement {
    pub fn new(key: Identifier) -> Self {
        Self { key, parent: None, display: None, criteria: FxHashMap::default(), rewards: AdvancementRewards::default() }
    }
    pub fn parent(mut self, p: Identifier) -> Self { self.parent = Some(p); self }
    pub fn display(mut self, d: AdvancementDisplay) -> Self { self.display = Some(d); self }
    pub fn criterion(mut self, name: impl Into<String>, trigger: impl Into<String>) -> Self {
        self.criteria.insert(name.into(), trigger.into()); self
    }
}

#[derive(Debug, Clone)]
pub struct AdvancementProgress {
    pub advancement: Identifier,
    pub criteria_progress: FxHashMap<String, bool>,
    pub done: bool,
}

impl AdvancementProgress {
    pub fn is_done(&self) -> bool { self.done }
    pub fn award(&mut self, criterion: &str) -> bool {
        if self.criteria_progress.contains_key(criterion) {
            self.criteria_progress.insert(criterion.to_string(), true);
            self.done = self.criteria_progress.values().all(|v| *v);
            true
        } else { false }
    }
    pub fn revoke(&mut self, criterion: &str) -> bool {
        if self.criteria_progress.contains_key(criterion) {
            self.criteria_progress.insert(criterion.to_string(), false);
            self.done = false;
            true
        } else { false }
    }
}

pub struct AdvancementManager {
    advancements: SyncRwLock<FxHashMap<Identifier, Advancement>>,
    progress: SyncRwLock<FxHashMap<(uuid::Uuid, Identifier), AdvancementProgress>>,
}

impl Default for AdvancementManager { fn default() -> Self { Self::new() } }
impl AdvancementManager {
    pub fn new() -> Self {
        Self { advancements: SyncRwLock::new(FxHashMap::default()), progress: SyncRwLock::new(FxHashMap::default()) }
    }
    pub fn register(&self, adv: Advancement) -> bool {
        let mut w = self.advancements.write();
        if w.contains_key(&adv.key) { return false; }
        w.insert(adv.key.clone(), adv); true
    }
    pub fn get(&self, key: &Identifier) -> Option<Advancement> { self.advancements.read().get(key).cloned() }
    pub fn all(&self) -> Vec<Advancement> { self.advancements.read().values().cloned().collect() }
    pub fn get_progress(&self, player: uuid::Uuid, adv: &Identifier) -> Option<AdvancementProgress> {
        self.progress.read().get(&(player, adv.clone())).cloned()
    }
    pub fn award(&self, player: uuid::Uuid, adv: &Identifier, criterion: &str) -> bool {
        let mut w = self.progress.write();
        if let Some(p) = w.get_mut(&(player, adv.clone())) { p.award(criterion) } else { false }
    }
}
