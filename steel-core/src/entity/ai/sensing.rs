//! Per-mob sensing caches.

use rustc_hash::FxHashMap;

/// Vanilla `Sensing` line-of-sight cache.
#[derive(Debug, Default)]
pub(crate) struct Sensing {
    visibility: FxHashMap<i32, bool>,
}

impl Sensing {
    /// Creates an empty sensing cache.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Clears per-tick sensing results.
    ///
    /// A mob that never asked for a line-of-sight verdict last tick leaves this
    /// map empty, which is the common case for a calm mob with no target.
    /// `HashMap::clear` is a no-op on an empty map but the branch makes that
    /// explicit for the caller's benefit.
    pub(crate) fn tick(&mut self) {
        if !self.visibility.is_empty() {
            self.visibility.clear();
        }
    }

    /// Returns cached line-of-sight for `target_id`, computing it on first use.
    pub(crate) fn has_line_of_sight(
        &mut self,
        target_id: i32,
        test: impl FnOnce() -> bool,
    ) -> bool {
        *self.visibility.entry(target_id).or_insert_with(test)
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
