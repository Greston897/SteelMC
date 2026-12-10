//! Block callbacks, drops, and fire creation for server explosions.

use std::time::Instant;

use rustc_hash::{FxHashMap, FxHashSet};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::item_stack::ItemStack;
use steel_utils::BlockPos;
use steel_utils::Identifier;
use steel_utils::random::Random;
use steel_utils::types::UpdateFlags;

use crate::behavior::BLOCK_BEHAVIORS;
use crate::behavior::blocks::FireBlock;
use crate::chunk::gameplay_chunk_lookup_cache::LocalFullChunkHolderCache;
use crate::entity::entities::ItemEntity;

use super::ServerExplosion;

const FIRE_CHANCE_DENOMINATOR: i32 = 3;
const MAX_DROPS_PER_COMBINED_STACK: i32 = 16;

impl ServerExplosion<'_> {
    pub(super) fn interact_with_blocks(&self, affected: &mut [BlockPos], random: &mut impl Random) {
        let profiler = self.world.mspt_profiler();
        random.shuffle(affected);
        let mut stacks = StackMerger::new();
        let mut full_chunks = LocalFullChunkHolderCache::new();
        let mut hit_time = std::time::Duration::ZERO;
        let mut hit_calls = 0u64;

        for &pos in affected.iter() {
            let state = self
                .world
                .get_block_state_with_local_holder_cache(pos, &mut full_chunks);
            if state.is_air() {
                continue;
            }
            let hit_start = profiler.as_ref().map(|_| Instant::now());
            BLOCK_BEHAVIORS
                .get_behavior(state.get_block())
                .on_explosion_hit(state, self.world, pos, self, &mut |stack, stack_pos| {
                    stacks.add(stack, stack_pos);
                });
            if let Some(start) = hit_start {
                hit_time += start.elapsed();
                hit_calls += 1;
            }
        }

        let drop_start = profiler.as_ref().map(|_| Instant::now());
        let drop_calls = stacks.collectors.len() as u64;
        for stack in stacks.collectors {
            self.world.pop_resource(stack.pos, stack.stack);
        }
        if let Some(prof) = profiler.as_deref() {
            if hit_calls > 0 {
                prof.record_world_span(
                    crate::server::mspt_profiler::MsptCategory::World,
                    self.world.profiler_world_tag(),
                    "world.explosion.blocks.break",
                    hit_time,
                    hit_calls,
                    "steel-core/src/world/explosion/server/block_effects.rs (interact_with_blocks)",
                    "Per-block behavior callback: loot-table roll and neighbor/shape updates.",
                );
            }
            if let Some(start) = drop_start
                && drop_calls > 0
            {
                prof.record_world_span(
                    crate::server::mspt_profiler::MsptCategory::World,
                    self.world.profiler_world_tag(),
                    "world.explosion.blocks.drops",
                    start.elapsed(),
                    drop_calls,
                    "steel-core/src/world/explosion/server/block_effects.rs (interact_with_blocks)",
                    "Merged drop stacks spawning as item entities.",
                );
            }
        }
    }

    pub(super) fn create_fire(&self, affected: &[BlockPos], random: &mut impl Random) {
        self.create_fire_with(affected, || {
            random.next_i32_bounded(FIRE_CHANCE_DENOMINATOR)
        });
    }

    fn create_fire_with(&self, affected: &[BlockPos], mut next_int: impl FnMut() -> i32) {
        let mut full_chunks = LocalFullChunkHolderCache::new();
        for &pos in affected {
            if next_int() == 0
                && self
                    .world
                    .get_block_state_with_local_holder_cache(pos, &mut full_chunks)
                    .is_air()
                && self
                    .world
                    .get_block_state_with_local_holder_cache(pos.below(), &mut full_chunks)
                    .is_solid_render()
            {
                self.world.set_block(
                    pos,
                    FireBlock::get_state(self.world.as_ref(), pos),
                    UpdateFlags::UPDATE_ALL,
                );
            }
        }
    }
}

struct StackCollector {
    pos: BlockPos,
    stack: ItemStack,
}

struct StackMergeGroup {
    exemplar: ItemStack,
    collector_indices: Vec<usize>,
    first_available: usize,
}

/// Preserves Vanilla's first-compatible-stack ordering without rescanning drops of unrelated items.
/// For repeated stackable drops, saturated collectors are skipped permanently, keeping the common
/// large-explosion path linear in the number of emitted stacks rather than quadratic.
struct StackMerger {
    collectors: Vec<StackCollector>,
    groups: FxHashMap<Identifier, Vec<StackMergeGroup>>,
    unindexed_items: FxHashSet<Identifier>,
}

impl StackMerger {
    fn new() -> Self {
        Self {
            collectors: Vec::new(),
            groups: FxHashMap::default(),
            unindexed_items: FxHashSet::default(),
        }
    }

    fn add(&mut self, mut stack: ItemStack, pos: BlockPos) {
        let stackable_input = !stack.is_empty()
            && stack.count() > 0
            && stack.count() <= MAX_DROPS_PER_COMBINED_STACK
            && stack.max_stack_size() > 1
            && stack.is_stackable();
        if !stackable_input {
            let item_key = stack.item().key.clone();
            if stack.count() > 0 && stack.max_stack_size() == 1 {
                // Positive, single-capacity stacks can never merge with another positive stack.
                self.collectors.push(StackCollector { pos, stack });
            } else {
                self.unindexed_items.insert(item_key);
                add_or_append_stack(&mut self.collectors, stack, pos);
            }
            return;
        }

        let item_key = stack.item().key.clone();
        if self.unindexed_items.contains(&item_key) {
            add_or_append_stack(&mut self.collectors, stack, pos);
            return;
        }

        let groups = self.groups.entry(item_key).or_default();
        let group_index = groups
            .iter()
            .position(|group| ItemStack::is_same_item_same_components(&group.exemplar, &stack))
            .unwrap_or_else(|| {
                groups.push(StackMergeGroup {
                    exemplar: stack.copy_with_count(1),
                    collector_indices: Vec::new(),
                    first_available: 0,
                });
                groups.len() - 1
            });
        let group = &mut groups[group_index];
        let stack_limit = stack.max_stack_size().min(MAX_DROPS_PER_COMBINED_STACK);
        let mut collector_offset = group.first_available;

        while collector_offset < group.collector_indices.len() && !stack.is_empty() {
            let collector_index = group.collector_indices[collector_offset];
            let collector = &mut self.collectors[collector_index];
            if ItemEntity::are_mergeable(&collector.stack, &stack) {
                let available = stack_limit - collector.stack.count();
                let transferred = available.min(stack.count());
                collector.stack = collector
                    .stack
                    .copy_with_count(collector.stack.count() + transferred);
                stack.shrink(transferred);
            }
            collector_offset += 1;
        }

        while group.first_available < group.collector_indices.len() {
            let collector_index = group.collector_indices[group.first_available];
            if self.collectors[collector_index].stack.count() < stack_limit {
                break;
            }
            group.first_available += 1;
        }

        if !stack.is_empty() {
            let collector_index = self.collectors.len();
            self.collectors.push(StackCollector { pos, stack });
            group.collector_indices.push(collector_index);
        }
    }
}

fn add_or_append_stack(stacks: &mut Vec<StackCollector>, mut stack: ItemStack, pos: BlockPos) {
    for collector in stacks.iter_mut() {
        if ItemEntity::are_mergeable(&collector.stack, &stack) {
            let available = collector
                .stack
                .max_stack_size()
                .min(MAX_DROPS_PER_COMBINED_STACK)
                - collector.stack.count();
            let transferred = available.min(stack.count());
            collector.stack = collector
                .stack
                .copy_with_count(collector.stack.count() + transferred);
            stack.shrink(transferred);
            if stack.is_empty() {
                return;
            }
        }
    }
    stacks.push(StackCollector { pos, stack });
}

#[cfg(test)]
mod tests {
    use glam::DVec3;
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_items};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use crate::world::explosion::BlockInteraction;

    #[test]
    fn fire_creation_draws_before_testing_air_and_support() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("explosion_fire_order");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));
        let supported = BlockPos::new(1, 64, 1);
        let unsupported = supported.east();
        let occupied = unsupported.east();
        assert!(world.set_block(
            supported.below(),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE,
        ));
        assert!(world.set_block(
            occupied,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE,
        ));
        let explosion = ServerExplosion::new(
            world,
            None,
            None,
            None,
            None,
            DVec3::ZERO,
            1.0,
            true,
            BlockInteraction::Destroy,
        );
        let mut draws = 0;

        explosion.create_fire_with(&[unsupported, occupied, supported], || {
            draws += 1;
            0
        });

        assert_eq!(draws, 3);
        assert!(world.get_block_state(unsupported).is_air());
        assert_eq!(
            world.get_block_state(occupied).get_block(),
            &vanilla_blocks::STONE
        );
        assert!(!world.get_block_state(supported).is_air());
    }

    #[test]
    fn combined_explosion_drops_never_exceed_vanilla_stack_limit() {
        const INPUT_STACK_SIZE: i32 = 10;
        const EXPECTED_STACK_COUNT: usize = 2;

        init_vanilla_registry();
        let stack = ItemStack::with_count(&vanilla_items::STONE, INPUT_STACK_SIZE);
        let mut stacks = StackMerger::new();

        stacks.add(stack.clone(), BlockPos::ZERO);
        stacks.add(stack, BlockPos::ZERO);

        assert_eq!(stacks.collectors.len(), EXPECTED_STACK_COUNT);
        assert_eq!(
            stacks.collectors[0].stack.count(),
            MAX_DROPS_PER_COMBINED_STACK
        );
        assert_eq!(
            stacks.collectors[1].stack.count(),
            INPUT_STACK_SIZE * 2 - MAX_DROPS_PER_COMBINED_STACK
        );
    }

    #[test]
    fn indexed_drop_merging_matches_the_legacy_first_fit_order() {
        init_vanilla_registry();
        let mut expected = Vec::new();
        let mut actual = StackMerger::new();

        for index in 0..512_i32 {
            let item = match index % 3 {
                0 => &vanilla_items::STONE,
                1 => &vanilla_items::DIRT,
                _ => &vanilla_items::COBBLESTONE,
            };
            let count = index % 4 + 1;
            let pos = BlockPos::new(index, 64, -index);
            let stack = ItemStack::with_count(item, count);
            add_or_append_stack(&mut expected, stack.clone(), pos);
            actual.add(stack, pos);
        }

        let expected = expected
            .into_iter()
            .map(|collector| (collector.pos, collector.stack))
            .collect::<Vec<_>>();
        let actual = actual
            .collectors
            .into_iter()
            .map(|collector| (collector.pos, collector.stack))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn repeated_explosion_drops_keep_only_one_open_collector_per_stack_batch() {
        const EXPECTED_COLLECTOR_COUNT: usize = 625;

        init_vanilla_registry();
        let mut stacks = StackMerger::new();
        for index in 0_i32..10_000 {
            stacks.add(
                ItemStack::new(&vanilla_items::STONE),
                BlockPos::new(index, 64, 0),
            );
        }

        assert_eq!(stacks.collectors.len(), EXPECTED_COLLECTOR_COUNT);
        assert_eq!(
            stacks.collectors[0].pos,
            BlockPos::new(0, 64, 0),
            "the earliest compatible collector retains its original drop position"
        );
        assert_eq!(
            stacks
                .collectors
                .iter()
                .map(|collector| collector.stack.count())
                .sum::<i32>(),
            10_000
        );
    }
}
