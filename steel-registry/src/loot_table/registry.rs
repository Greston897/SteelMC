use std::{collections::BTreeMap, ops::Deref, sync::Arc};

use super::{FxHashMap, Identifier, LootTable};

/// Immutable compiled loot-table reference used by static block/entity config.
pub type LootTableRef = &'static LootTable;

/// A loot table borrowed from the baked registry or owned by one reload generation.
#[derive(Debug, Clone)]
pub enum LootTableHandle {
    /// Compiled vanilla/plugin data with process lifetime.
    Static(LootTableRef),
    /// Validated data-pack data, dropped after its last reader finishes.
    Shared(Arc<LootTable>),
}

impl Deref for LootTableHandle {
    type Target = LootTable;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(table) => table,
            Self::Shared(table) => table,
        }
    }
}

impl From<LootTableRef> for LootTableHandle {
    fn from(table: LootTableRef) -> Self {
        Self::Static(table)
    }
}

impl From<Arc<LootTable>> for LootTableHandle {
    fn from(table: Arc<LootTable>) -> Self {
        Self::Shared(table)
    }
}

/// Prevalidated nested loot-table target; no identifier lookup is needed on ticks.
#[derive(Debug, Clone, Copy)]
pub enum LootTableLink {
    /// An unoverridden compiled table.
    Baked(LootTableRef),
    /// Dense index into the runtime layer of the same prepared registry.
    Runtime(u32),
}

/// Selects the coherent loot-table namespace used by nested table entries.
#[derive(Debug, Clone, Default)]
pub enum LootTableLookup {
    /// Compatibility view over the process-wide baked registry.
    #[default]
    Baked,
    /// A fully prepared server resource generation.
    Snapshot(Arc<LootTableRegistry>),
}

impl LootTableLookup {
    /// Resolves a table without escaping the active reload generation.
    #[must_use]
    pub fn by_key(&self, key: &Identifier) -> Option<LootTableHandle> {
        match self {
            Self::Baked => crate::REGISTRY.loot_tables.handle_by_key(key),
            Self::Snapshot(registry) => registry.handle_by_key(key),
        }
    }

    /// Follows a reference resolved during reload preparation.
    #[must_use]
    pub fn resolve(&self, link: LootTableLink) -> Option<LootTableHandle> {
        match link {
            LootTableLink::Baked(table) => Some(LootTableHandle::Static(table)),
            LootTableLink::Runtime(index) => match self {
                Self::Baked => None,
                Self::Snapshot(registry) => registry.by_runtime_index(index),
            },
        }
    }
}

/// Registry for baked loot tables plus an optional reload overlay.
///
/// `tables_by_id` remains exclusively baked/static. Consequently `RegistryExt`
/// numeric IDs and `RegistryEntry` plugin identity never change on `/reload`.
/// Runtime-only tables deliberately have no synchronized numeric registry ID:
/// loot tables are referenced by `Identifier` in both NBT and commands.
#[derive(Clone)]
pub struct LootTableRegistry {
    tables_by_id: Vec<LootTableRef>,
    tables_by_key: FxHashMap<Identifier, usize>,
    pub(crate) overlay: BTreeMap<Identifier, LootTableHandle>,
    runtime_index: FxHashMap<Identifier, u32>,
    runtime_tables: Vec<LootTableHandle>,
    allows_registering: bool,
}

impl LootTableRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            tables_by_id: Vec::new(),
            tables_by_key: FxHashMap::default(),
            overlay: BTreeMap::new(),
            runtime_index: FxHashMap::default(),
            runtime_tables: Vec::new(),
            allows_registering: true,
        }
    }

    /// Registers immutable compiled data and assigns its stable baked ID.
    pub fn register(&mut self, table: LootTableRef) -> usize {
        assert!(
            self.allows_registering,
            "Cannot register loot tables after the registry has been frozen"
        );
        let id = self.tables_by_id.len();
        self.tables_by_key.insert(table.key.clone(), id);
        self.tables_by_id.push(table);
        id
    }

    /// Starts an isolated runtime generation over the compiled base.
    #[must_use]
    pub fn prepare_overlay(&self) -> Self {
        let mut next = self.clone();
        next.allows_registering = false;
        next.overlay.clear();
        next.runtime_index.clear();
        next.runtime_tables.clear();
        next
    }

    /// Adds or replaces one already validated runtime table.
    pub fn insert_owned(&mut self, table: Arc<LootTable>) -> Option<LootTableHandle> {
        self.overlay
            .insert(table.key.clone(), LootTableHandle::Shared(table))
    }

    /// Rebuilds dense runtime indices after every candidate table was inserted.
    pub fn finish_overlay(&mut self) {
        self.runtime_index.clear();
        self.runtime_tables.clear();
        for (index, (key, table)) in self.overlay.iter().enumerate() {
            if let Ok(index) = u32::try_from(index) {
                self.runtime_index.insert(key.clone(), index);
                self.runtime_tables.push(table.clone());
            }
        }
    }

    /// Resolves a candidate reference to a baked handle or dense runtime index.
    #[must_use]
    pub fn resolve_link(&self, key: &Identifier) -> Option<LootTableLink> {
        if let Some(index) = self.runtime_index.get(key) {
            return Some(LootTableLink::Runtime(*index));
        }
        self.tables_by_key
            .get(key)
            .and_then(|id| self.tables_by_id.get(*id))
            .copied()
            .map(LootTableLink::Baked)
    }

    fn by_runtime_index(&self, index: u32) -> Option<LootTableHandle> {
        self.runtime_tables.get(index as usize).cloned()
    }

    /// Looks up the effective table in this generation.
    #[must_use]
    pub fn by_key(&self, key: &Identifier) -> Option<&LootTable> {
        if let Some(table) = self.overlay.get(key) {
            return Some(table);
        }
        self.tables_by_key
            .get(key)
            .and_then(|id| self.tables_by_id.get(*id))
            .copied()
    }

    /// Clones a handle when a caller must retain a table beyond the registry borrow.
    #[must_use]
    pub fn handle_by_key(&self, key: &Identifier) -> Option<LootTableHandle> {
        if let Some(table) = self.overlay.get(key) {
            return Some(table.clone());
        }
        self.by_key(key).map(LootTableHandle::Static)
    }

    /// Iterates effective tables in deterministic identifier order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, LootTableHandle)> + '_ {
        let mut tables: BTreeMap<&Identifier, LootTableHandle> = self
            .tables_by_id
            .iter()
            .map(|table| (&table.key, LootTableHandle::Static(table)))
            .collect();
        for (key, table) in &self.overlay {
            tables.insert(key, table.clone());
        }
        tables
            .into_iter()
            .enumerate()
            .map(|(index, (_, table))| (index, table))
    }

    /// Number of effective tables, including runtime-only keys.
    #[must_use]
    pub fn len(&self) -> usize {
        let additions = self
            .overlay
            .keys()
            .filter(|key| !self.tables_by_key.contains_key(*key))
            .count();
        self.tables_by_id.len() + additions
    }

    /// Returns whether neither baked nor runtime tables are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tables_by_id.is_empty() && self.overlay.is_empty()
    }

    /// Number of runtime files in this overlay, including baked-key overrides.
    #[must_use]
    pub fn overlay_len(&self) -> usize {
        self.overlay.len()
    }
}

impl Default for LootTableRegistry {
    fn default() -> Self {
        Self::new()
    }
}

crate::impl_registry!(
    LootTableRegistry,
    LootTable,
    tables_by_id,
    tables_by_key,
    loot_tables
);

impl std::fmt::Debug for LootTableRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LootTableRegistry")
            .field("baked", &self.tables_by_id.len())
            .field("runtime", &self.overlay.len())
            .finish()
    }
}
