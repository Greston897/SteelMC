//! Per-mob sensing caches.

use rustc_hash::FxHashMap;

/// Vanilla `Sensing` line-of-sight cache.
/// Uses a generation counter to avoid clearing the entire map each tick.
#[derive(Debug, Default)]
pub(crate) struct Sensing {
    visibility: FxHashMap<i32, (bool, u32)>,
    generation: u32,
}

impl Sensing {
    /// Creates an empty sensing cache.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Advances the generation counter for the new tick.
    /// Entries with stale generation are treated as absent.
    pub(crate) fn tick(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        // Periodically shrink the map to prevent unbounded growth from dead entities
        if self.generation % 64 == 0 && self.visibility.len() > 256 {
            self.visibility.retain(|_, (_, cached_gen)| *cached_gen == self.generation);
        }
    }

    /// Returns cached line-of-sight for `target_id`, computing it on first use this tick.
    pub(crate) fn has_line_of_sight(
        &mut self,
        target_id: i32,
        test: impl FnOnce() -> bool,
    ) -> bool {
        match self.visibility.entry(target_id) {
            rustc_hash::FxHashMap::Entry::Occupied(mut entry) => {
                let (value, cached_gen) = entry.get_mut();
                if *cached_gen == self.generation {
                    *value
                } else {
                    *value = test();
                    *cached_gen = self.generation;
                    *value
                }
            }
            rustc_hash::FxHashMap::Entry::Vacant(entry) => {
                let value = test();
                entry.insert((value, self.generation));
                value
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn sensing_caches_seen_targets_until_tick() {
        let calls = AtomicUsize::new(0);
        let mut sensing = Sensing::new();

        assert!(sensing.has_line_of_sight(1, || {
            calls.fetch_add(1, Ordering::Relaxed);
            true
        }));
        assert!(sensing.has_line_of_sight(1, || {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        }));
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        sensing.tick();
        assert!(!sensing.has_line_of_sight(1, || {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        }));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn sensing_keeps_independent_targets_and_clears_both_outcomes() {
        let mut sensing = Sensing::new();
        assert!(sensing.has_line_of_sight(1, || true));
        assert!(!sensing.has_line_of_sight(2, || false));
        assert!(sensing.has_line_of_sight(1, || false));
        assert!(!sensing.has_line_of_sight(2, || true));
        sensing.tick();
        assert!(!sensing.has_line_of_sight(1, || false));
        assert!(sensing.has_line_of_sight(2, || true));
    }

    #[test]
    fn sensing_caches_unseen_targets_until_tick() {
        let calls = AtomicUsize::new(0);
        let mut sensing = Sensing::new();

        assert!(!sensing.has_line_of_sight(1, || {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        }));
        assert!(!sensing.has_line_of_sight(1, || {
            calls.fetch_add(1, Ordering::Relaxed);
            true
        }));

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
