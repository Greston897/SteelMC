//! Structure-API — `org.bukkit.structure.Structure` + `StructureManager`.
//! Paper даёт `Server#getStructureManager()`, Steel повторяет 1:1.

use steel_utils::{BlockPos, Identifier};
use steel_utils::locks::SyncRwLock;
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureRotation { None, Clockwise90, Clockwise180, Counterclockwise90 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirror { None, LeftRight, FrontBack }

#[derive(Debug, Clone)]
pub struct Structure {
    pub key: Identifier,
    pub size: (i32, i32, i32),
    pub blocks: Vec<(BlockPos, Identifier)>,
    pub palette: Vec<Identifier>,
}

impl Structure {
    pub fn new(key: Identifier, size: (i32,i32,i32)) -> Self { Self { key, size, blocks: Vec::new(), palette: Vec::new() } }
    pub fn set_block(&mut self, pos: BlockPos, block: Identifier) { self.blocks.push((pos, block)); }
    pub fn place(&self, world: &str, origin: BlockPos, rotation: StructureRotation, mirror: Mirror) -> usize {
        let _ = (world, origin, rotation, mirror); self.blocks.len()
    }
}

pub struct StructureManager {
    structures: SyncRwLock<FxHashMap<Identifier, Structure>>,
}

impl Default for StructureManager { fn default() -> Self { Self::new() } }
impl StructureManager {
    pub fn new() -> Self { Self { structures: SyncRwLock::new(FxHashMap::default()) } }
    pub fn register(&self, s: Structure) -> bool {
        let mut w = self.structures.write();
        if w.contains_key(&s.key) { return false; }
        w.insert(s.key.clone(), s); true
    }
    pub fn get(&self, key: &Identifier) -> Option<Structure> { self.structures.read().get(key).cloned() }
    pub fn all(&self) -> Vec<Structure> { self.structures.read().values().cloned().collect() }
    pub fn remove(&self, key: &Identifier) -> bool { self.structures.write().remove(key).is_some() }
}
