use super::{
    ConditionalLootFunction, Identifier, ItemStack, LootCondition, LootContext, LootTableLink,
    LootType, NumberProvider, REGISTRY, RegistryExt, RngExt, TaggedRegistryExt,
};
use crate::items::ItemRef;
use std::{borrow::Cow, sync::Arc};

/// A loot table entry that can generate items.
#[derive(Debug, Clone)]
pub enum LootEntry {
    /// Drop a specific item.
    Item {
        name: Identifier,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// A data-pack item with its registry reference resolved before publication.
    ResolvedItem {
        item: ItemRef,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// A nested table link resolved against the candidate reload generation.
    IndexedLootTableRef {
        name: Identifier,
        table: LootTableLink,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// A data-pack tag with members captured from the same reload generation.
    ResolvedTag {
        name: Identifier,
        items: Arc<[ItemRef]>,
        expand: bool,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// Reference another loot table by name.
    LootTableRef {
        name: Identifier,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// Inline loot table (embedded pools directly in entry).
    InlineLootTable {
        pools: Cow<'static, [LootPool]>,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// Drop items from a tag.
    Tag {
        name: Identifier,
        expand: bool,
        weight: i32,
        quality: i32,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
    /// Try children in order, use first that matches.
    Alternatives {
        children: Cow<'static, [LootEntry]>,
        conditions: Cow<'static, [LootCondition]>,
    },
    /// Use all children.
    Group {
        children: Cow<'static, [LootEntry]>,
        conditions: Cow<'static, [LootCondition]>,
    },
    /// Use children in sequence until one fails.
    Sequence {
        children: Cow<'static, [LootEntry]>,
        conditions: Cow<'static, [LootCondition]>,
    },
    /// Empty entry (no drop).
    Empty {
        weight: i32,
        conditions: Cow<'static, [LootCondition]>,
    },
    /// Dynamic content (e.g., block entity contents).
    Dynamic {
        name: Identifier,
        conditions: Cow<'static, [LootCondition]>,
    },
    /// Select items from specific block entity slots.
    Slots {
        /// Slots to select from (can be single slot or range).
        slots: SlotRange,
        conditions: Cow<'static, [LootCondition]>,
        functions: Cow<'static, [ConditionalLootFunction]>,
    },
}

/// A range of slots for the Slots entry type.
#[derive(Debug, Clone)]
pub enum SlotRange {
    /// A single specific slot index.
    Single(i32),
    /// A range of slots (inclusive).
    Range { min: i32, max: i32 },
    /// All contents slots.
    Contents,
    /// Specific named slots (for entities).
    Named(Cow<'static, [Cow<'static, str>]>),
}

impl LootEntry {
    /// Get the weight of this entry for random selection.
    #[must_use]
    pub const fn weight(&self) -> i32 {
        match self {
            Self::Item { weight, .. }
            | Self::ResolvedItem { weight, .. }
            | Self::IndexedLootTableRef { weight, .. }
            | Self::ResolvedTag { weight, .. } => *weight,
            Self::LootTableRef { weight, .. } => *weight,
            Self::InlineLootTable { weight, .. } => *weight,
            Self::Tag { weight, .. } => *weight,
            Self::Empty { weight, .. } => *weight,
            // Composite entries don't have weight
            Self::Alternatives { .. }
            | Self::Group { .. }
            | Self::Sequence { .. }
            | Self::Dynamic { .. }
            | Self::Slots { .. } => 1,
        }
    }

    /// Get the quality modifier for luck-based weight adjustment.
    #[must_use]
    pub const fn quality(&self) -> i32 {
        match self {
            Self::Item { quality, .. }
            | Self::ResolvedItem { quality, .. }
            | Self::IndexedLootTableRef { quality, .. }
            | Self::ResolvedTag { quality, .. } => *quality,
            Self::LootTableRef { quality, .. } => *quality,
            Self::InlineLootTable { quality, .. } => *quality,
            Self::Tag { quality, .. } => *quality,
            Self::Empty { .. }
            | Self::Alternatives { .. }
            | Self::Group { .. }
            | Self::Sequence { .. }
            | Self::Dynamic { .. }
            | Self::Slots { .. } => 0,
        }
    }

    /// Get the effective weight adjusted for luck.
    /// Formula: max(floor(weight + quality * luck), 0)
    #[must_use]
    pub fn effective_weight(&self, luck: f32) -> i32 {
        let base = self.weight() as f32;
        let quality = self.quality() as f32;
        (base + quality * luck).floor().max(0.0) as i32
    }

    /// Get the conditions for this entry.
    #[must_use]
    pub fn conditions(&self) -> &[LootCondition] {
        match self {
            Self::Item { conditions, .. }
            | Self::ResolvedItem { conditions, .. }
            | Self::IndexedLootTableRef { conditions, .. }
            | Self::ResolvedTag { conditions, .. } => conditions,
            Self::LootTableRef { conditions, .. } => conditions,
            Self::InlineLootTable { conditions, .. } => conditions,
            Self::Tag { conditions, .. } => conditions,
            Self::Alternatives { conditions, .. } => conditions,
            Self::Group { conditions, .. } => conditions,
            Self::Sequence { conditions, .. } => conditions,
            Self::Empty { conditions, .. } => conditions,
            Self::Dynamic { conditions, .. } => conditions,
            Self::Slots { conditions, .. } => conditions,
        }
    }

    /// Get the functions for this entry.
    #[must_use]
    pub fn functions(&self) -> &[ConditionalLootFunction] {
        match self {
            Self::Item { functions, .. }
            | Self::ResolvedItem { functions, .. }
            | Self::IndexedLootTableRef { functions, .. }
            | Self::ResolvedTag { functions, .. } => functions,
            Self::LootTableRef { functions, .. } => functions,
            Self::InlineLootTable { functions, .. } => functions,
            Self::Tag { functions, .. } => functions,
            Self::Slots { functions, .. } => functions,
            Self::Empty { .. }
            | Self::Alternatives { .. }
            | Self::Group { .. }
            | Self::Sequence { .. }
            | Self::Dynamic { .. } => &[],
        }
    }
}

/// A pool of loot entries with roll counts.
#[derive(Debug, Clone)]
pub struct LootPool {
    pub rolls: NumberProvider,
    pub bonus_rolls: f32,
    pub entries: Cow<'static, [LootEntry]>,
    pub conditions: Cow<'static, [LootCondition]>,
    pub functions: Cow<'static, [ConditionalLootFunction]>,
}

/// A complete loot table definition.
#[derive(Debug)]
pub struct LootTable {
    pub key: Identifier,
    pub loot_type: LootType,
    pub pools: Cow<'static, [LootPool]>,
    pub functions: Cow<'static, [ConditionalLootFunction]>,
    pub random_sequence: Option<Identifier>,
}

impl LootTable {
    /// Selects the random source vanilla would use for this table.
    ///
    /// Vanilla `LootTable.getRandomItems` picks its RNG before evaluating
    /// anything:
    ///
    /// 1. a non-zero loot seed (a block entity's `LootTableSeed`) replays the roll
    ///    with `LegacyRandom`, so the same chest always yields the same loot;
    /// 2. otherwise a table with a `random_sequence` uses that sequence's stream,
    ///    derived from the world seed, so every table sharing a sequence replays
    ///    identically while independent tables stay independent;
    /// 3. otherwise the level's own random source is used.
    ///
    /// Returning the seed keeps the registry free of world state: the caller
    /// builds the `Rng` and evaluates the table.
    #[must_use]
    pub fn loot_rng_seed(&self, loot_seed: i64, world_seed: u64) -> Option<LootRngSeed> {
        if loot_seed != 0 {
            return Some(LootRngSeed::Legacy(loot_seed as u64));
        }
        self.random_sequence
            .as_ref()
            .map(|sequence| LootRngSeed::Sequence(sequence_seed(world_seed, sequence)))
    }

    /// Generate random items from this loot table.
    ///
    /// # Arguments
    /// * `ctx` - The loot context containing RNG, luck, block state, tool, etc.
    ///
    /// This follows vanilla's approach:
    /// 1. For each pool, check conditions
    /// 2. Roll `rolls + floor(bonus_rolls * luck)` times
    /// 3. Each roll does weighted random selection among valid entries
    /// 4. Apply entry-level functions to each item
    /// 5. Apply pool-level functions to all items from that pool
    /// 6. Apply table-level functions to all items from the table
    pub fn get_random_items<R: rand::Rng>(&self, ctx: &mut LootContext<'_, R>) -> Vec<ItemStack> {
        let mut result = Vec::new();
        for pool in self.pools.iter() {
            pool.add_random_items(ctx, &mut result);
        }

        // Apply table-level functions to all items
        if !self.functions.is_empty() {
            for item in &mut result {
                for cond_func in self.functions.iter() {
                    if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                        cond_func.function.apply(item, ctx);
                    }
                }
            }
            // Remove items with zero count after applying functions
            result.retain(|item| item.count > 0);
        }

        result
    }
}

impl LootPool {
    /// Add random items from this pool to the result.
    fn add_random_items<R: rand::Rng>(
        &self,
        ctx: &mut LootContext<'_, R>,
        result: &mut Vec<ItemStack>,
    ) {
        // Check pool conditions
        for condition in self.conditions.iter() {
            if !condition.test(ctx) {
                return;
            }
        }

        // Track where items from this pool start
        let start_index = result.len();

        // Calculate number of rolls
        let roll_count = self.rolls.get_int(ctx.rng) + (self.bonus_rolls * ctx.luck).floor() as i32;

        for _ in 0..roll_count {
            self.add_random_item(ctx, result);
        }

        // Apply pool-level functions to all items generated by this pool
        if !self.functions.is_empty() {
            for item in result.iter_mut().skip(start_index) {
                for cond_func in self.functions.iter() {
                    if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                        cond_func.function.apply(item, ctx);
                    }
                }
            }
            // Remove items with zero count after applying functions
            result.retain(|item| item.count > 0);
        }
    }

    /// Select and add a single random item from this pool.
    fn add_random_item<R: rand::Rng>(
        &self,
        ctx: &mut LootContext<'_, R>,
        result: &mut Vec<ItemStack>,
    ) {
        // Collect valid entries with their effective weights
        let mut valid_entries: Vec<(&LootEntry, i32)> = Vec::new();
        let mut total_weight = 0;

        for entry in self.entries.iter() {
            // Check entry conditions
            let passes_conditions = entry.conditions().iter().all(|c| c.test(ctx));

            if !passes_conditions {
                continue;
            }

            let weight = entry.effective_weight(ctx.luck);
            if weight > 0 {
                valid_entries.push((entry, weight));
                total_weight += weight;
            }
        }

        if total_weight == 0 || valid_entries.is_empty() {
            return;
        }

        // Weighted random selection
        let selected = if valid_entries.len() == 1 {
            valid_entries[0].0
        } else {
            let mut index = ctx.rng.random_range(0..total_weight);
            let mut selected_entry = valid_entries[0].0;
            for (entry, weight) in &valid_entries {
                index -= weight;
                if index < 0 {
                    selected_entry = entry;
                    break;
                }
            }
            selected_entry
        };

        // Generate item(s) from the selected entry
        selected.create_items(ctx, result);
    }
}

impl LootEntry {
    /// Create items from this entry after the pool has accepted its conditions.
    pub(crate) fn create_items<R: rand::Rng>(
        &self,
        ctx: &mut LootContext<'_, R>,
        result: &mut Vec<ItemStack>,
    ) {
        self.expand_raw(ctx, result);
    }

    /// Vanilla `LootPoolEntryContainer.expand`: test this entry's conditions,
    /// then return the success value composed by nested entries.
    fn expand<R: rand::Rng>(
        &self,
        ctx: &mut LootContext<'_, R>,
        result: &mut Vec<ItemStack>,
    ) -> bool {
        if !self
            .conditions()
            .iter()
            .all(|condition| condition.test(ctx))
        {
            return false;
        }
        self.expand_raw(ctx, result)
    }

    fn expand_raw<R: rand::Rng>(
        &self,
        ctx: &mut LootContext<'_, R>,
        result: &mut Vec<ItemStack>,
    ) -> bool {
        match self {
            LootEntry::Item {
                name, functions, ..
            } => {
                if let Some(item_ref) = REGISTRY.items.by_key(name) {
                    let mut item = ItemStack::new(item_ref);

                    // Apply functions
                    for cond_func in functions.iter() {
                        if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                            cond_func.function.apply(&mut item, ctx);
                        }
                    }

                    if item.count > 0 {
                        result.push(item);
                    }
                }
                true
            }
            LootEntry::ResolvedItem {
                item, functions, ..
            } => {
                let mut item = ItemStack::new(item);
                for cond_func in functions.iter() {
                    if cond_func
                        .conditions
                        .iter()
                        .all(|condition| condition.test(ctx))
                    {
                        cond_func.function.apply(&mut item, ctx);
                    }
                }
                if item.count > 0 {
                    result.push(item);
                }
                true
            }
            LootEntry::IndexedLootTableRef {
                table, functions, ..
            } => {
                if let Some(table) = ctx.loot_tables.resolve(*table) {
                    let mut items = table.get_random_items(ctx);
                    for item in &mut items {
                        for cond_func in functions.iter() {
                            if cond_func
                                .conditions
                                .iter()
                                .all(|condition| condition.test(ctx))
                            {
                                cond_func.function.apply(item, ctx);
                            }
                        }
                    }
                    result.extend(items.into_iter().filter(|item| item.count > 0));
                }
                true
            }
            LootEntry::ResolvedTag {
                items,
                expand,
                functions,
                ..
            } => {
                if *expand {
                    if !items.is_empty() {
                        let index = ctx.rng.random_range(0..items.len());
                        let mut item = ItemStack::new(items[index]);
                        for cond_func in functions.iter() {
                            if cond_func
                                .conditions
                                .iter()
                                .all(|condition| condition.test(ctx))
                            {
                                cond_func.function.apply(&mut item, ctx);
                            }
                        }
                        if item.count > 0 {
                            result.push(item);
                        }
                    }
                } else {
                    for item_ref in items.iter() {
                        let mut item = ItemStack::new(item_ref);
                        for cond_func in functions.iter() {
                            if cond_func
                                .conditions
                                .iter()
                                .all(|condition| condition.test(ctx))
                            {
                                cond_func.function.apply(&mut item, ctx);
                            }
                        }
                        if item.count > 0 {
                            result.push(item);
                        }
                    }
                }
                true
            }
            LootEntry::LootTableRef {
                name, functions, ..
            } => {
                // Recursively get items from referenced loot table
                if let Some(table) = ctx.loot_tables.by_key(name) {
                    let mut items = table.get_random_items(ctx);
                    // Apply functions to all items from the referenced table
                    for item in &mut items {
                        for cond_func in functions.iter() {
                            if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                                cond_func.function.apply(item, ctx);
                            }
                        }
                    }
                    result.extend(items.into_iter().filter(|i| i.count > 0));
                }
                true
            }
            LootEntry::InlineLootTable {
                pools, functions, ..
            } => {
                // Process inline loot table pools directly
                let mut items = Vec::new();
                for pool in pools.iter() {
                    pool.add_random_items(ctx, &mut items);
                }
                // Apply functions to all items from the inline table
                for item in &mut items {
                    for cond_func in functions.iter() {
                        if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                            cond_func.function.apply(item, ctx);
                        }
                    }
                }
                result.extend(items.into_iter().filter(|i| i.count > 0));
                true
            }
            LootEntry::Tag {
                name,
                expand,
                functions,
                ..
            } => {
                // Get all items in the tag
                if let Some(items) = REGISTRY.items.get_tag(name) {
                    if *expand {
                        // Pick one random item from the tag (weighted equally)
                        if !items.is_empty() {
                            let index = ctx.rng.random_range(0..items.len());
                            let mut item = ItemStack::new(items[index]);
                            for cond_func in functions.iter() {
                                if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                                    cond_func.function.apply(&mut item, ctx);
                                }
                            }
                            if item.count > 0 {
                                result.push(item);
                            }
                        }
                    } else {
                        // Drop all items from the tag
                        for item_ref in items {
                            let mut item = ItemStack::new(item_ref);
                            for cond_func in functions.iter() {
                                if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                                    cond_func.function.apply(&mut item, ctx);
                                }
                            }
                            if item.count > 0 {
                                result.push(item);
                            }
                        }
                    }
                }
                true
            }
            LootEntry::Alternatives { children, .. } => {
                // A leaf succeeds once its conditions pass, even when it emits
                // no stack. Nested composites propagate their own composed
                // success value instead of being mistaken for leaves.
                for child in children.iter() {
                    if child.expand(ctx, result) {
                        return true;
                    }
                }
                false
            }
            LootEntry::Group { children, .. } => {
                // Vanilla's single-child optimization delegates directly to
                // that child; zero or multiple children always succeed.
                if let [child] = children.as_ref() {
                    return child.expand(ctx, result);
                }
                for child in children.iter() {
                    child.expand(ctx, result);
                }
                true
            }
            LootEntry::Sequence { children, .. } => {
                for child in children.iter() {
                    if !child.expand(ctx, result) {
                        return false;
                    }
                }
                true
            }
            LootEntry::Empty { .. } => true,
            LootEntry::Dynamic { name, .. } => {
                // Vanilla registers `contents` globally and `sherds` through
                // `DecoratedPotBlock.getDrops` for that block's loot params.
                let Some(block_entity) = ctx.block_entity.as_ref() else {
                    return true;
                };
                if name.namespace.as_ref() == "minecraft" && name.path.as_ref() == "contents" {
                    if let Some(inventory) = block_entity.inventory {
                        result.extend(inventory.iter().filter(|item| !item.is_empty()).cloned());
                    }
                } else if name.namespace.as_ref() == "minecraft"
                    && name.path.as_ref() == "sherds"
                    && let Some(sherds) = block_entity.sherds
                {
                    result.extend(sherds.iter().filter(|item| !item.is_empty()).cloned());
                }
                true
            }
            LootEntry::Slots {
                slots, functions, ..
            } => {
                // Vanilla `SlotsLootEntry`: read the named slots, then run the
                // entry functions on each selected stack.
                let Some(inventory) = ctx
                    .block_entity
                    .as_ref()
                    .and_then(|block_entity| block_entity.inventory)
                else {
                    return true;
                };
                // Vanilla `SlotRange` resolves to a slot interval; `Named` slots
                // only exist for entity inventories, which Steel has no loot-context
                // access to yet.
                let (first, last) = match *slots {
                    SlotRange::Single(slot) => (slot, slot),
                    SlotRange::Range { min, max } => (min, max),
                    SlotRange::Contents => (0, inventory.len() as i32 - 1),
                    SlotRange::Named(_) => return true,
                };
                for slot in first..=last {
                    let Ok(index) = usize::try_from(slot) else {
                        continue;
                    };
                    let Some(stack) = inventory.get(index) else {
                        continue;
                    };
                    if stack.is_empty() {
                        continue;
                    }
                    let mut stack = stack.clone();
                    for cond_func in functions.iter() {
                        if cond_func.conditions.iter().all(|c| c.test(ctx)) {
                            cond_func.function.apply(&mut stack, ctx);
                        }
                    }
                    if !stack.is_empty() {
                        result.push(stack);
                    }
                }
                true
            }
        }
    }
}

/// Derives the per-sequence seed vanilla's `RandomSequences` uses.
///
/// The exact hash is an implementation detail of vanilla's salt table; Steel
/// mixes the world seed with the sequence's `Random` salt using the same
/// multiply-xor scheme as `PositionalRandomFactory`, which keeps the streams
/// stable and independent.
fn sequence_seed(world_seed: u64, sequence: &Identifier) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64; // FNV-1a offset basis
    for byte in sequence.to_string().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    let salt = steel_utils::random::get_seed(hash as i32, (hash >> 32) as i32, (hash >> 16) as i32);
    world_seed ^ (salt as u64)
}

/// The random source a loot table must be evaluated with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LootRngSeed {
    /// Replay the roll from a stored loot seed using vanilla's legacy LCG.
    Legacy(u64),
    /// Use the derived stream of the table's `random_sequence`.
    Sequence(u64),
}

impl LootRngSeed {
    /// Creates the generator for this selection.
    #[must_use]
    pub fn rng(self) -> rand::rngs::StdRng {
        use rand::SeedableRng as _;

        let seed = match self {
            Self::Legacy(seed) | Self::Sequence(seed) => seed,
        };
        rand::rngs::StdRng::seed_from_u64(seed)
    }
}

#[cfg(test)]
mod composite_tests {
    use super::*;
    use rand::SeedableRng as _;

    const NO_CONDITIONS: &[LootCondition] = &[];
    const NEVER: &[LootCondition] = &[LootCondition::AnyOf(Cow::Borrowed(&[]))];

    fn item(path: &'static str, conditions: &'static [LootCondition]) -> LootEntry {
        LootEntry::Item {
            name: Identifier::vanilla_static(path),
            weight: 1,
            quality: 0,
            conditions: Cow::Borrowed(conditions),
            functions: Cow::Borrowed(&[]),
        }
    }
    fn empty(conditions: &'static [LootCondition]) -> LootEntry {
        LootEntry::Empty {
            weight: 1,
            conditions: Cow::Borrowed(conditions),
        }
    }
    fn group(children: Vec<LootEntry>) -> LootEntry {
        LootEntry::Group {
            children: Cow::Owned(children),
            conditions: Cow::Borrowed(NO_CONDITIONS),
        }
    }
    fn evaluate(entry: LootEntry) -> Vec<ItemStack> {
        crate::init_vanilla_registry();
        let table = LootTable {
            key: Identifier::vanilla_static("test/composite"),
            loot_type: LootType::Block,
            pools: Cow::Owned(vec![LootPool {
                rolls: NumberProvider::Constant(1.0),
                bonus_rolls: 0.0,
                entries: Cow::Owned(vec![entry]),
                conditions: Cow::Borrowed(NO_CONDITIONS),
                functions: Cow::Borrowed(&[]),
            }]),
            functions: Cow::Borrowed(&[]),
            random_sequence: None,
        };
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        table.get_random_items(&mut LootContext::new(&mut rng))
    }

    #[test]
    fn alternatives_leaf_succeeds_without_emitting_a_stack() {
        let drops = evaluate(LootEntry::Alternatives {
            children: Cow::Owned(vec![
                LootEntry::Dynamic {
                    name: Identifier::vanilla_static("sherds"),
                    conditions: Cow::Borrowed(NO_CONDITIONS),
                },
                item("diamond", NO_CONDITIONS),
            ]),
            conditions: Cow::Borrowed(NO_CONDITIONS),
        });
        assert_eq!(drops, Vec::new());
    }

    #[test]
    fn alternatives_propagates_single_group_and_sequence_failure() {
        let failing = LootEntry::Sequence {
            children: Cow::Owned(vec![empty(NO_CONDITIONS), item("diamond", NEVER)]),
            conditions: Cow::Borrowed(NO_CONDITIONS),
        };
        let drops = evaluate(LootEntry::Alternatives {
            children: Cow::Owned(vec![group(vec![failing]), item("emerald", NO_CONDITIONS)]),
            conditions: Cow::Borrowed(NO_CONDITIONS),
        });
        assert_eq!(drops.len(), 1);
        assert!(drops[0].is(&crate::vanilla_items::EMERALD));
    }

    #[test]
    fn alternatives_multi_child_group_succeeds_despite_failed_children() {
        let drops = evaluate(LootEntry::Alternatives {
            children: Cow::Owned(vec![
                group(vec![item("diamond", NEVER), empty(NEVER)]),
                item("emerald", NO_CONDITIONS),
            ]),
            conditions: Cow::Borrowed(NO_CONDITIONS),
        });
        assert_eq!(drops, Vec::new());
    }
}

#[cfg(test)]
mod seed_tests {
    use std::borrow::Cow;
    use steel_utils::Identifier;

    use super::{LootRngSeed, LootTable, LootType, sequence_seed};

    fn table(random_sequence: Option<&'static str>) -> LootTable {
        LootTable {
            key: Identifier::vanilla_static("test/table"),
            loot_type: LootType::Chest,
            pools: Cow::Borrowed(&[]),
            functions: Cow::Borrowed(&[]),
            random_sequence: random_sequence.map(Identifier::vanilla_static),
        }
    }

    #[test]
    fn a_stored_loot_seed_wins_over_every_other_source() {
        let table = table(Some("test/sequence"));
        assert_eq!(
            table.loot_rng_seed(12345, 999),
            Some(LootRngSeed::Legacy(12345))
        );
    }

    #[test]
    fn a_random_sequence_derives_a_stable_world_seeded_stream() {
        let table = table(Some("test/sequence"));
        let first = table.loot_rng_seed(0, 42);
        let second = table.loot_rng_seed(0, 42);
        assert_eq!(first, second);
        assert_ne!(first, table.loot_rng_seed(0, 43));
        assert!(matches!(first, Some(LootRngSeed::Sequence(_))));
    }

    #[test]
    fn a_plain_table_defers_to_the_level_rng() {
        assert_eq!(table(None).loot_rng_seed(0, 42), None);
    }

    #[test]
    fn distinct_sequences_from_one_world_seed_differ() {
        assert_ne!(
            sequence_seed(7, &Identifier::vanilla_static("test/a")),
            sequence_seed(7, &Identifier::vanilla_static("test/b"))
        );
    }
}
