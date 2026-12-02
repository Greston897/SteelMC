//! Deterministic region-wave parallel scheduler for chunk-keyed world phases.
//!
//! Partitions arbitrary chunk-centered tasks into conflict-free parallel waves
//! separated by a configurable Chebyshev conflict radius (`conflict_radius` chunks).
//!
//! # Algorithm
//!
//! - For small bursts (`<= SMALL_BATCH_GREEDY_LIMIT`), greedy conflict packing
//!   maximizes wave parallelism even inside tight clusters (e.g. a 7x7 area
//!   around a farm or blast where opposite corners do not overlap).
//! - For larger bursts, `O(N)` 4-color macro-tile partitioning maps each chunk
//!   `(cx, cz)` to `(tx, tz) = (cx.div_euclid(stride), cz.div_euclid(stride))`
//!   with `stride = conflict_radius.max(1)` and parity color
//!   `((tx & 1) << 1) | (tz & 1)` in `0..4`. Any two distinct tiles of the same
//!   color differ by at least 2 in `tx` or `tz`, guaranteeing a minimum
//!   Chebyshev distance of `stride + 1 > conflict_radius` with zero pairwise scans.

use std::collections::VecDeque;

use rustc_hash::{FxBuildHasher, FxHashMap};
use steel_utils::ChunkPos;

const SMALL_BATCH_GREEDY_LIMIT: usize = 64;

type TileCoord = (i32, i32);
type TileQueue<T> = VecDeque<(ChunkPos, T)>;
type ColorBucket<T> = FxHashMap<TileCoord, TileQueue<T>>;

#[inline]
const fn chunks_conflict(left: ChunkPos, right: ChunkPos, conflict_radius: u32) -> bool {
    left.0.x.abs_diff(right.0.x) <= conflict_radius
        && left.0.y.abs_diff(right.0.y) <= conflict_radius
}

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

    if items.len() <= SMALL_BATCH_GREEDY_LIMIT {
        return partition_small_batch_greedy(items, conflict_radius.cast_unsigned());
    }

    partition_large_batch_four_color(items, conflict_radius.max(1))
}

fn partition_small_batch_greedy<T>(
    mut items: Vec<(ChunkPos, T)>,
    conflict_radius: u32,
) -> Vec<Vec<(ChunkPos, T)>> {
    items.sort_unstable_by_key(|(pos, _)| (pos.0.x, pos.0.y));
    let mut waves: Vec<Vec<(ChunkPos, T)>> = Vec::new();
    let mut remaining = items;

    while !remaining.is_empty() {
        let mut wave: Vec<(ChunkPos, T)> = Vec::new();
        let mut next_remaining = Vec::new();
        for (pos, item) in remaining {
            let conflicts = wave
                .iter()
                .any(|(active, _)| chunks_conflict(pos, *active, conflict_radius));
            if conflicts {
                next_remaining.push((pos, item));
            } else {
                wave.push((pos, item));
            }
        }
        waves.push(wave);
        remaining = next_remaining;
    }

    waves
}

fn partition_large_batch_four_color<T>(
    items: Vec<(ChunkPos, T)>,
    stride: i32,
) -> Vec<Vec<(ChunkPos, T)>> {
    let mut color_buckets: [ColorBucket<T>; 4] = [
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
        let mut tiles: Vec<(TileCoord, TileQueue<T>)> = bucket.into_iter().collect();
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

    fn assert_waves_valid(waves: &[Vec<(ChunkPos, usize)>], expected_total: usize, radius: u32) {
        let mut seen = 0usize;
        for wave in waves {
            assert_ne!(wave.as_slice(), []);
            for (i, (left, _)) in wave.iter().enumerate() {
                for (right, _) in wave.iter().skip(i + 1) {
                    let dx = left.0.x.abs_diff(right.0.x);
                    let dz = left.0.y.abs_diff(right.0.y);
                    assert!(
                        dx > radius || dz > radius,
                        "wave conflict between {left:?} and {right:?} (dx={dx}, dz={dz})"
                    );
                }
            }
            seen += wave.len();
        }
        assert_eq!(seen, expected_total);
    }

    #[test]
    fn large_batch_four_color_waves_have_zero_conflicts() {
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
        assert!(items.len() > 64);
        let total = items.len();
        let waves = partition_non_overlapping_waves(items, conflict_radius);
        assert_waves_valid(&waves, total, conflict_radius.cast_unsigned());
    }

    #[test]
    fn small_tight_grid_packs_non_conflicting_corners_in_parallel() {
        let conflict_radius = 4;
        let mut items = Vec::new();
        let mut id = 0usize;
        for x in -3..=3 {
            for z in -3..=3 {
                items.push((ChunkPos::new(x, z), id));
                id += 1;
            }
        }
        let total = items.len();
        let waves = partition_non_overlapping_waves(items, conflict_radius);
        assert_waves_valid(&waves, total, conflict_radius.cast_unsigned());
        assert!(waves.len() < total);
        assert!(waves[0].len() >= 4);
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
