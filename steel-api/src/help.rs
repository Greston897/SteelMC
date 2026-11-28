//! Help-API — `org.bukkit.help.HelpMap` + `HelpTopic`.
//! `/help` в ванили, Paper добавляет `HelpTopicFactory`.

use rustc_hash::FxHashMap;
use steel_utils::locks::SyncRwLock;

#[derive(Debug, Clone)]
pub struct HelpTopic {
    pub name: String,
    pub short_text: String,
    pub full_text: String,
    pub permission: Option<String>,
}

impl HelpTopic {
    pub fn new(name: impl Into<String>, short: impl Into<String>, full: impl Into<String>) -> Self {
        Self { name: name.into(), short_text: short.into(), full_text: full.into(), permission: None }
    }
    pub fn permission(mut self, perm: impl Into<String>) -> Self { self.permission = Some(perm.into()); self }
    pub fn can_see(&self, has_perm: impl Fn(&str) -> bool) -> bool {
        if let Some(p) = &self.permission { has_perm(p) } else { true }
    }
}

pub struct HelpMap {
    topics: SyncRwLock<FxHashMap<String, HelpTopic>>,
}

impl Default for HelpMap { fn default() -> Self { Self::new() } }
impl HelpMap {
    pub fn new() -> Self { Self { topics: SyncRwLock::new(FxHashMap::default()) } }
    pub fn add(&self, topic: HelpTopic) { self.topics.write().insert(topic.name.clone(), topic); }
    pub fn get(&self, name: &str) -> Option<HelpTopic> { self.topics.read().get(name).cloned() }
    pub fn all(&self) -> Vec<HelpTopic> { self.topics.read().values().cloned().collect() }
    pub fn search(&self, query: &str) -> Vec<HelpTopic> {
        let q = query.to_lowercase();
        self.topics.read().values().filter(|t| t.name.to_lowercase().contains(&q) || t.short_text.to_lowercase().contains(&q)).cloned().collect()
    }
}
