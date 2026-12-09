//! Incremental Full-neighborhood tracking for chunk ticking readiness.

use std::{
    mem,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use rustc_hash::{FxHashMap, FxHashSet};
use steel_utils::{ChunkPos, locks::SyncMutex};

use super::chunk_holder::{ChunkHolder, ChunkSaveDependency};

const BLOCK_TICKING_FULL_COUNT: u8 = 9;
const ENTITY_TICKING_FULL_COUNT: u8 = 25;

/// Queue receiving notifications after a holder publishes `ChunkStatus::Full`.
///
/// `ChunkMap` owns the queue strongly. Holders keep only a weak sink so an
/// unloading holder cannot retain its map.
#[derive(Default)]
pub(crate) struct FullPublicationQueue {
    pending: SyncMutex<Vec<FullPublication>>,
    has_pending: AtomicBool,
}

impl FullPublicationQueue {
    pub(crate) fn publish(&self, holder: &Arc<ChunkHolder>) {
        let mut pending = self.pending.lock();
        pending.push(FullPublication {
            pos: holder.get_pos(),
            holder: Arc::downgrade(holder),
        });
        self.has_pending.store(true, Ordering::Release);
    }

    pub(crate) fn drain(&self) -> Vec<FullPublication> {
        if !self.has_pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut pending = self.pending.lock();
        self.has_pending.store(false, Ordering::Release);
        mem::take(&mut *pending)
    }
}

pub(crate) struct FullPublication {
    pub(crate) pos: ChunkPos,
    pub(crate) holder: Weak<ChunkHolder>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FullNeighborhoodCounts {
    pub(crate) block_ticking: u8,
    pub(crate) entity_ticking: u8,
}

impl FullNeighborhoodCounts {
    #[must_use]
    pub(crate) const fn block_ticking_ready(self) -> bool {
        self.block_ticking == BLOCK_TICKING_FULL_COUNT
    }

    #[must_use]
    pub(crate) const fn entity_ticking_ready(self) -> bool {
        self.entity_ticking == ENTITY_TICKING_FULL_COUNT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FullNeighborhoodError {
    CounterOverflow {
        center: ChunkPos,
        radius: u8,
        count: u8,
    },
    CounterUnderflow {
        center: ChunkPos,
        radius: u8,
    },
    ContributorIdentityMismatch {
        pos: ChunkPos,
    },
}

struct PendingReadiness {
    holder: Weak<ChunkHolder>,
    _save_dependency: ChunkSaveDependency,
}

#[derive(Default)]
pub(crate) struct FullNeighborhoodIndex {
    contributors: FxHashMap<ChunkPos, Weak<ChunkHolder>>,
    counts: FxHashMap<ChunkPos, FullNeighborhoodCounts>,
    dirty_centers: FxHashSet<ChunkPos>,
    pending_readiness: FxHashMap<ChunkPos, PendingReadiness>,
}

impl FullNeighborhoodIndex {
    pub(crate) fn reconcile_contributor(
        &mut self,
        pos: ChunkPos,
        holder: Option<&Arc<ChunkHolder>>,
    ) -> Result<(), FullNeighborhoodError> {
        let unchanged = match (self.contributors.get(&pos), holder) {
            (Some(current), Some(holder)) => current.ptr_eq(&Arc::downgrade(holder)),
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        if unchanged {
            return Ok(());
        }

        if self.contributors.contains_key(&pos) {
            self.remove_contributor(pos)?;
        }
        if let Some(holder) = holder {
            self.add_contributor(pos, Arc::downgrade(holder))?;
        }
        Ok(())
    }

    pub(crate) fn remove_contributor_if_matches(
        &mut self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
    ) -> Result<(), FullNeighborhoodError> {
        let expected = Arc::downgrade(holder);
        match self.contributors.get(&pos) {
            None => Ok(()),
            Some(current) if current.ptr_eq(&expected) => self.remove_contributor(pos),
            Some(_) => Err(FullNeighborhoodError::ContributorIdentityMismatch { pos }),
        }
    }

    fn add_contributor(
        &mut self,
        pos: ChunkPos,
        holder: Weak<ChunkHolder>,
    ) -> Result<(), FullNeighborhoodError> {
        debug_assert!(!self.contributors.contains_key(&pos));
        self.change_counts(pos, true)?;
        self.contributors.insert(pos, holder);
        Ok(())
    }

    fn remove_contributor(&mut self, pos: ChunkPos) -> Result<(), FullNeighborhoodError> {
        debug_assert!(self.contributors.contains_key(&pos));
        self.change_counts(pos, false)?;
        self.contributors.remove(&pos);
        // Drop centers that no longer have a neighborhood, so the map stays as
        // small as the set of Full chunks rather than growing with history.
        let mut empty: [ChunkPos; 25] = [ChunkPos::new(0, 0); 25];
        let mut empty_len = 0usize;
        Self::for_each_center(pos, 2, |center, _| {
            if self
                .counts
                .get(&center)
                .is_some_and(|counts| counts.block_ticking == 0 && counts.entity_ticking == 0)
                && empty_len < empty.len()
            {
                empty[empty_len] = center;
                empty_len += 1;
            }
        });
        for center in &empty[..empty_len] {
            self.counts.remove(center);
        }
        Ok(())
    }

    /// Applies one contributor add/remove to both neighborhood radiuses.
    ///
    /// Every center is collected exactly once. The previous shape walked the
    /// radius-1 and radius-2 squares twice each — once to validate, once to
    /// adjust — so one contributor change cost four hash-heavy square walks with
    /// a `ChunkPos::new` and a hash per visited center. That is the operation
    /// that runs in bulk when a player joins or crosses a chunk boundary.
    ///
    /// Validation still covers every center before any counter moves, so a
    /// rejected change leaves the index untouched, exactly as before.
    fn change_counts(
        &mut self,
        pos: ChunkPos,
        increment: bool,
    ) -> Result<(), FullNeighborhoodError> {
        // 9 block-square centers plus the 16 remaining radius-2 centers.
        const CENTERS: usize = 25;
        let mut centers: [(ChunkPos, bool); CENTERS] = [(ChunkPos::new(0, 0), false); CENTERS];
        let mut len = 0usize;
        // Positions near the coordinate limits lose part of their square to
        // `checked_add`, which is why the length is tracked instead of assumed.
        Self::for_each_center(pos, 2, |center, in_block_square| {
            if len < CENTERS {
                centers[len] = (center, in_block_square);
                len += 1;
            }
        });
        let centers = &centers[..len];

        for (center, in_block_square) in centers {
            let counts = self.counts.get(center).copied().unwrap_or_default();
            if increment {
                if *in_block_square && counts.block_ticking >= BLOCK_TICKING_FULL_COUNT {
                    return Err(FullNeighborhoodError::CounterOverflow {
                        center: *center,
                        radius: 1,
                        count: counts.block_ticking,
                    });
                }
                if counts.entity_ticking >= ENTITY_TICKING_FULL_COUNT {
                    return Err(FullNeighborhoodError::CounterOverflow {
                        center: *center,
                        radius: 2,
                        count: counts.entity_ticking,
                    });
                }
            } else {
                if *in_block_square && counts.block_ticking == 0 {
                    return Err(FullNeighborhoodError::CounterUnderflow {
                        center: *center,
                        radius: 1,
                    });
                }
                if counts.entity_ticking == 0 {
                    return Err(FullNeighborhoodError::CounterUnderflow {
                        center: *center,
                        radius: 2,
                    });
                }
            }
        }

        for (center, in_block_square) in centers {
            let counts = self.counts.entry(*center).or_default();
            if *in_block_square {
                if increment {
                    counts.block_ticking += 1;
                } else {
                    counts.block_ticking -= 1;
                }
            }
            if increment {
                counts.entity_ticking += 1;
            } else {
                counts.entity_ticking -= 1;
            }
            self.dirty_centers.insert(*center);
        }
        Ok(())
    }

    /// Yields every center exactly once, flagging the radius-1 subset.
    ///
    /// Centers come out in the same row-major order as the original nested
    /// `dz`/`dx` loops, and offsets that leave the coordinate range are skipped,
    /// so this preserves the index's existing behaviour.
    fn for_each_center(pos: ChunkPos, radius: i32, mut f: impl FnMut(ChunkPos, bool)) {
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let Some(x) = pos.0.x.checked_add(dx) else {
                    continue;
                };
                let Some(z) = pos.0.y.checked_add(dz) else {
                    continue;
                };
                f(ChunkPos::new(x, z), dx.abs() <= 1 && dz.abs() <= 1);
            }
        }
    }

    pub(crate) fn mark_dirty(&mut self, pos: ChunkPos) {
        self.dirty_centers.insert(pos);
    }

    pub(crate) fn dirty_counts_snapshot(&self) -> Vec<(ChunkPos, FullNeighborhoodCounts)> {
        self.dirty_centers
            .iter()
            .copied()
            .map(|pos| (pos, self.counts.get(&pos).copied().unwrap_or_default()))
            .collect()
    }

    pub(crate) fn take_dirty_counts(&mut self) -> Vec<(ChunkPos, FullNeighborhoodCounts)> {
        self.dirty_centers
            .drain()
            .map(|pos| (pos, self.counts.get(&pos).copied().unwrap_or_default()))
            .collect()
    }

    pub(crate) fn ensure_pending_readiness(&mut self, pos: ChunkPos, holder: &Arc<ChunkHolder>) {
        let holder_weak = Arc::downgrade(holder);
        if self
            .pending_readiness
            .get(&pos)
            .is_some_and(|pending| pending.holder.ptr_eq(&holder_weak))
        {
            return;
        }

        self.pending_readiness.insert(
            pos,
            PendingReadiness {
                holder: holder_weak,
                _save_dependency: holder.add_save_dependency(),
            },
        );
    }

    pub(crate) fn clear_pending_readiness(&mut self, pos: ChunkPos) {
        self.pending_readiness.remove(&pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_square_counts_track_block_and_entity_neighborhoods() {
        let mut index = FullNeighborhoodIndex::default();
        for z in -2..=2 {
            for x in -2..=2 {
                index
                    .add_contributor(ChunkPos::new(x, z), Weak::new())
                    .expect("unique contributors stay within neighborhood bounds");
            }
        }

        assert_eq!(
            index.counts.get(&ChunkPos::new(0, 0)),
            Some(&FullNeighborhoodCounts {
                block_ticking: BLOCK_TICKING_FULL_COUNT,
                entity_ticking: ENTITY_TICKING_FULL_COUNT,
            })
        );

        index
            .remove_contributor(ChunkPos::new(-2, -2))
            .expect("existing contributor has matching counters");
        assert_eq!(
            index.counts.get(&ChunkPos::new(0, 0)),
            Some(&FullNeighborhoodCounts {
                block_ticking: BLOCK_TICKING_FULL_COUNT,
                entity_ticking: ENTITY_TICKING_FULL_COUNT - 1,
            })
        );
    }

    #[test]
    fn invalid_extreme_coordinates_do_not_overflow() {
        let mut index = FullNeighborhoodIndex::default();
        let pos = ChunkPos::new(i32::MAX, i32::MIN);

        index
            .add_contributor(pos, Weak::new())
            .expect("representable neighboring centers should be counted");
        index
            .remove_contributor(pos)
            .expect("the same representable centers should be decremented");

        assert!(index.counts.is_empty());
    }
}
