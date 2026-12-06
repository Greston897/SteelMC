//! Per-tick holder cache handle for flowing-fluid work.

use crate::chunk::gameplay_chunk_lookup_cache::LocalFullChunkHolderCache;

/// Reusable Full-chunk holder cache for one flowing-fluid tick.
///
/// A scheduled fluid tick reads the same handful of chunk columns several times:
/// `getNewLiquid` looks at six neighbouring blocks, the spread re-reads the same
/// column for the block below and the four sides, and the slope search walks up
/// to `slope_find_distance` blocks outward. Creating a fresh cache for each of
/// those steps threw the warm holder entries away every time, so one instance is
/// created per tick and threaded through by mutable reference.
///
/// The cache itself never widens what a read may see: every lookup re-checks the
/// holder's live Full permission and publication, and entries are only usable
/// inside the gameplay lookup scope that populated them.
pub struct FluidTickCache {
    cache: LocalFullChunkHolderCache,
}

impl FluidTickCache {
    /// Creates an empty cache. Entries are populated lazily on the first read.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cache: LocalFullChunkHolderCache::new(),
        }
    }

    /// Returns the underlying holder cache.
    pub(crate) const fn inner(&mut self) -> &mut LocalFullChunkHolderCache {
        &mut self.cache
    }
}

impl Default for FluidTickCache {
    fn default() -> Self {
        Self::new()
    }
}
