//! Deterministic O(N) region-wave parallel scheduler for chunk-keyed world phases.
//!
//! Partitions arbitrary chunk-centered tasks into conflict-free parallel waves
//! separated by a configurable Chebyshev conflict radius (`conflict_radius` chunks).
//!
//! # Algorithm
//!
//! Let `stride = conflict_radius.max(1)`. Each chunk `(cx, cz)` maps to a
//! macro-tile `(tx, tz) = (cx.div_euclid(stride), cz.div_euclid(stride))` and a
//! 4-color parity class `color = ((tx & 1) << 1) | (tz & 1)` in `0..4`.
//!
//! Any two distinct macro-tiles of the same color differ by at least 2 in `tx`
//! or `tz`, guaranteeing a minimum Chebyshev separation of `stride + 1 > conflict_radius`
//! across all positive, zero, and negative coordinates. Selecting at most one
//! task per tile within a single color produces a mathematically conflict-free
//! wave in `O(N)` time without `O(N^2)` pairwise overlap checks.

use std::collections::VecDeque;

use rustc_hash::{FxBuildHasher, FxHashMap};
use steel_utils::ChunkPos;

/// Partitions `(ChunkPos, T)` items into deterministic, conflict-free parallel waves.
///
/// Two items at centers `a` and `b` conflict if and only if
/// `|a.x - b.x| <= conflict_radius && |a.z - b.z| <= conflict_radius`.
/// Every wave returned by this function is guaranteed to contain zero conflicting pairs.
#[must_use]
pub(crate) fn partition_non_overlapping_waves<T>(
    items: Vec<(ChunkPos, T)>,
    conflict_radius: i32,
) -> Vec<Vec<(ChunkPos, T)>> {
    if items.is_empty() {
        return Vec::new();
    }
    if items.len() == 1 || conflict_radius < 0 {
        return vec![items];
    }

    let stride = conflict_radius.max(1);
    let mut color_buckets: [FxHashMap<(i32, i32), VecDeque<(ChunkPos, T)>>; 4] = [
        FxHashMap::with_capacity_and_hasher(8, FxBuildHasher),
        FxHashMap::with_capacity_and_hasher(8, FxBuildHasher),
        FxHashMap::with_capacity_and_hasher(8, FxBuildHasher),
        FxHashMap::with_capacity_and_hasher(8, FxBuildHasher),
    ];

    for (pos, item) in items {
        let tx = pos.0.x.div_euclid(stride);
        let tz = pos.0.y.div_euclid(stride);
        let color = (((tx & 1) << 1) | (tz & 1)) as usize;
        color_buckets[color]
            .entry((tx, tz))
            .or_default()
            .push_back((pos, item));
    }

    let mut waves = Vec::with_capacity(4);
    for bucket in color_buckets {
        if bucket.is_empty() {
            continue;
        }
        let mut tiles: Vec<((i32, i32), VecDeque<(ChunkPos, T)>)> = bucket.into_iter().collect();
        tiles.sort_unstable_by_key(|(tile, _)| *tile);

        loop {
            let mut wave = Vec::with_capacity(tiles.len());
            for (_, queue) in &mut tiles {
                if let Some(entry) = queue.pop_front() {
                    wave.push(entry);
                }
            }
            if wave.is_empty() {
                break;
            }
            waves.push(wave);
            tiles.retain(|(_, queue)| !queue.is_empty());
        }
    }

    waves
}

#[cfg(test)]
mod tests {
    use steel_utils::ChunkPos;

    use super::partition_non_overlapping_waves;

    #[test]
    fn waves_have_zero_conflicts_across_negative_and_positive_coords() {
        let conflict_radius = 4;
        let mut items = Vec::new();
        let mut id = 0usize;
        for x in -12..=12 {
            for z in -12..=12 {
                if (x + z) % 3 == 0 {
                    items.push((ChunkPos::new(x, z), id));
                    id += 1;
                }
            }
        }
        let total = items.len();
        let waves = partition_non_overlapping_waves(items, conflict_radius);

        let mut seen = 0usize;
        for wave in &waves {
            assert!(!wave.is_empty());
            for (i, (left, _)) in wave.iter().enumerate() {
                for (right, _) in wave.iter().skip(i + 1) {
                    let dx = left.0.x.abs_diff(right.0.x);
                    let dz = left.0.y.abs_diff(right.0.y);
                    assert!(
                        dx > conflict_radius as u32 || dz > conflict_radius as u32,
                        "wave conflict between {left:?} and {right:?} (dx={dx}, dz={dz})"
                    );
                }
            }
            seen += wave.len();
        }
        assert_eq!(seen, total);
    }

    #[test]
    fn well_separated_chunks_pack_into_single_parallel_wave() {
        let items = vec![
            (ChunkPos::new(0, 0), 1),
            (ChunkPos::new(8, 0), 2),
            (ChunkPos::new(0, 8), 3),
            (ChunkPos::new(-8, -8), 4),
        ];
        let waves = partition_non_overlapping_waves(items, 4);
        assert_eq!(waves.len(), 1);
        assert_eq!(waves[0].len(), 4);
    }
}
