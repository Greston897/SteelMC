//! This module is responsible for sending chunks to the client.
//!
//! Chunk sending runs on its own independent tick loop, separate from the game
//! tick. The three-phase design (prepare → encode → commit) minimizes lock hold
//! time on the per-player `ChunkSender` mutex so that game-tick operations like
//! `mark_chunk_pending_to_send` and `drop_chunk` are never blocked for long.
use rayon::{ThreadPool, prelude::*};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::{
    cell::RefCell,
    collections::VecDeque,
    mem,
    sync::{Arc, Weak},
};

use steel_protocol::packet_traits::{ClientPacket, CompressionInfo, EncodedPacket};
use steel_protocol::packets::game::{
    CChunkBatchFinished, CChunkBatchStart, CForgetLevelChunk, CLevelChunkWithLight,
};
use steel_protocol::utils::ConnectionProtocol;
use steel_utils::locks::{SyncMutex, SyncRwLock};
use steel_utils::{ChunkPos, PackedChunkPos};

use crate::{
    chunk::{
        chunk_holder::{ChunkHolder, TickingReadinessSnapshot},
        status::ChunkStatus,
    },
    player::PlayerConnection,
    player::connection::NetworkConnection,
    world::World,
};

/// Vanilla 26.3 minimum client-requested chunk rate.
const MIN_CHUNKS_PER_TICK: f32 = 0.01;
/// Vanilla 26.3 maximum client-requested chunk rate.
const MAX_CHUNKS_PER_TICK: f32 = 64.0;
/// Starting chunks per tick (vanilla: 9.0)
const START_CHUNKS_PER_TICK: f32 = 9.0;
/// Maximum unacknowledged batches after first ack (vanilla: 10)
const MAX_UNACKNOWLEDGED_BATCHES: u16 = 10;
/// Maximum number of encoded full-chunk packets retained in a world's bounded
/// cross-tick cache (~6-10 MB worst-case RAM cap while covering busy spawn hubs
/// and back-and-forth movement).
const DEFAULT_ENCODED_CHUNK_CACHE_CAPACITY: usize = 512;

thread_local! {
    /// Per-thread cached `CChunkBatchStart` packet keyed by connection compression.
    /// The packet carries zero payload fields, so its wire frame is identical across batches.
    static CACHED_BATCH_START: RefCell<Option<(Option<CompressionInfo>, EncodedPacket)>> =
        const { RefCell::new(None) };
}

fn encoded_chunk_batch_start(compression: Option<CompressionInfo>) -> EncodedPacket {
    CACHED_BATCH_START.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some((cached_compression, packet)) = slot.as_ref()
            && *cached_compression == compression
        {
            return packet.clone();
        }
        let encoded =
            EncodedPacket::from_bare(CChunkBatchStart {}, compression, ConnectionProtocol::Play)
                .expect("Failed to encode chunk batch start packet");
        *slot = Some((compression, encoded.clone()));
        encoded
    })
}

/// Cache key for a serialized full-chunk packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EncodedChunkCacheKey {
    /// Chunk coordinates.
    pub pos: ChunkPos,
    /// Whether the dimension includes a skylight layer.
    pub has_skylight: bool,
    /// Compression settings used to frame the packet.
    pub compression: Option<CompressionInfo>,
}

struct EncodedChunkCacheInner {
    entries: FxHashMap<EncodedChunkCacheKey, EncodedChunk>,
    order: VecDeque<EncodedChunkCacheKey>,
    capacity: usize,
}

/// Bounded, revision-validated cross-tick cache of encoded `CLevelChunkWithLight` packets.
///
/// Entries are validated against the holder's identity (`Arc::ptr_eq`), ticking readiness,
/// and `packet_content_revision()`. Any block, light, or block-entity change bumps
/// `packet_content_revision()` and immediately invalidates the cached bytes without extra
/// write-path bookkeeping.
pub struct EncodedChunkCache {
    inner: SyncRwLock<EncodedChunkCacheInner>,
}

impl Default for EncodedChunkCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_ENCODED_CHUNK_CACHE_CAPACITY)
    }
}

impl EncodedChunkCache {
    /// Creates a new bounded cache holding at most `capacity` encoded chunks.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: SyncRwLock::new(EncodedChunkCacheInner {
                entries: FxHashMap::with_capacity_and_hasher(capacity.min(1024), FxBuildHasher),
                order: VecDeque::with_capacity(capacity.min(1024)),
                capacity,
            }),
        }
    }

    /// Returns a cached encoded chunk if it is still current for `prepared`.
    #[must_use]
    pub fn get_current(
        &self,
        prepared: &PreparedChunk,
        has_skylight: bool,
        compression: Option<CompressionInfo>,
    ) -> Option<EncodedChunk> {
        let key = EncodedChunkCacheKey {
            pos: prepared.pos,
            has_skylight,
            compression,
        };
        let guard = self.inner.read();
        let cached = guard.entries.get(&key)?;
        cached.is_current_for(prepared).then(|| cached.clone())
    }

    /// Inserts a batch of newly encoded chunks under a single write lock,
    /// evicting oldest entries once capacity is exceeded.
    pub fn insert_batch(&self, entries: &[(EncodedChunkCacheKey, EncodedChunk)]) {
        if entries.is_empty() {
            return;
        }
        let mut guard = self.inner.write();
        let EncodedChunkCacheInner {
            entries: cache_entries,
            order,
            capacity,
        } = &mut *guard;
        let capacity = *capacity;
        if capacity == 0 {
            return;
        }
        for (key, encoded) in entries {
            if cache_entries.insert(*key, encoded.clone()).is_none() {
                order.push_back(*key);
            }
        }
        while cache_entries.len() > capacity {
            let Some(evict_key) = order.pop_front() else {
                break;
            };
            cache_entries.remove(&evict_key);
        }
        if order.len() > capacity.saturating_mul(2) {
            order.retain(|key| cache_entries.contains_key(key));
        }
    }

    /// Removes all cached variants for an unloaded chunk position.
    pub fn evict_chunk(&self, pos: ChunkPos) {
        let mut guard = self.inner.write();
        guard.entries.retain(|key, _| key.pos != pos);
    }
}

/// Connection-wide pacing, shared across world changes and player replacements.
///
/// Unlike vanilla's single-threaded sender, Steel unlocks the sender while encoding.
/// ACKs are queued until the next prepare so they cannot reset an in-flight batch's quota.
#[derive(Debug)]
struct ChunkBatchPacing {
    /// Committed batches whose ACK feedback has not yet been applied.
    unacknowledged_batches: u16,
    /// Client-reported rate, including fractional chunks of credit per sending tick.
    desired_chunks_per_tick: f32,
    /// Accumulated credit; preparation floors this to select whole chunks only.
    batch_quota: f32,
    /// Starts at one batch; the first ACK opens the full send window.
    max_unacknowledged_batches: u16,
    /// Accepted ACK rates in arrival order, bounded by the outstanding batch count.
    accepted_feedback: SmallVec<[f32; MAX_UNACKNOWLEDGED_BATCHES as usize]>,
}

impl ChunkBatchPacing {
    fn begin_prepare(&mut self) -> Option<usize> {
        self.drain_feedback();

        if self.unacknowledged_batches >= self.max_unacknowledged_batches {
            return None;
        }

        let max_batch_size = self.desired_chunks_per_tick.max(1.0);
        self.batch_quota = (self.batch_quota + self.desired_chunks_per_tick).min(max_batch_size);
        Some(self.batch_quota.floor() as usize)
    }

    fn needs_tick(&self) -> bool {
        if !self.accepted_feedback.is_empty() {
            return true;
        }
        if self.unacknowledged_batches >= self.max_unacknowledged_batches {
            return false;
        }
        let max_batch_size = self.desired_chunks_per_tick.max(1.0);
        self.batch_quota < max_batch_size
    }

    fn commit_batch(&mut self, batch_size: usize) {
        debug_assert!(batch_size > 0);
        debug_assert!(batch_size as f32 <= self.batch_quota);
        self.unacknowledged_batches += 1;
        self.batch_quota -= batch_size as f32;
    }

    fn record_feedback(&mut self, desired_chunks_per_tick: f32) -> bool {
        let outstanding_batch_count = usize::from(self.unacknowledged_batches);
        if self.accepted_feedback.len() >= outstanding_batch_count
            || self.accepted_feedback.len() >= usize::from(MAX_UNACKNOWLEDGED_BATCHES)
        {
            return false;
        }

        self.accepted_feedback.push(desired_chunks_per_tick);
        true
    }

    fn drain_feedback(&mut self) {
        // Acceptance reserves at most one ACK per outstanding batch. Commits can
        // only increase that count, so it reaches zero only on the final queued ACK.
        debug_assert!(self.accepted_feedback.len() <= usize::from(self.unacknowledged_batches));
        for desired_chunks_per_tick in mem::take(&mut self.accepted_feedback) {
            self.unacknowledged_batches = self.unacknowledged_batches.saturating_sub(1);
            self.desired_chunks_per_tick = if desired_chunks_per_tick.is_nan() {
                MIN_CHUNKS_PER_TICK
            } else {
                desired_chunks_per_tick.clamp(MIN_CHUNKS_PER_TICK, MAX_CHUNKS_PER_TICK)
            };

            if self.unacknowledged_batches == 0 {
                self.batch_quota = 1.0;
            }

            self.max_unacknowledged_batches = MAX_UNACKNOWLEDGED_BATCHES;
        }
    }
}

impl Default for ChunkBatchPacing {
    fn default() -> Self {
        Self {
            unacknowledged_batches: 0,
            desired_chunks_per_tick: START_CHUNKS_PER_TICK,
            batch_quota: 0.0,
            max_unacknowledged_batches: 1,
            accepted_feedback: SmallVec::new(),
        }
    }
}

/// One chunk selected during the prepare phase.
pub struct PreparedChunk {
    /// Chunk position.
    pub pos: ChunkPos,
    /// Chunk holder to encode.
    pub holder: Arc<ChunkHolder>,
    /// Exact readiness generation observed while selecting the holder.
    readiness: TickingReadinessSnapshot,
}

/// Data collected during the prepare phase, used to encode and then commit.
pub struct PreparedBatch {
    /// Chunk holders to encode.
    pub chunks: Vec<PreparedChunk>,
    /// Whether the world dimension has a vanilla sky-light layer.
    pub has_skylight: bool,
    /// Snapshot of the player's generation counter at prepare time.
    pub epoch_snapshot: u32,
}

/// Encoded chunk packet plus the holder and readiness generation it was built from.
#[derive(Clone)]
pub struct EncodedChunk {
    pos: ChunkPos,
    packet: EncodedPacket,
    content_revision: u64,
    holder: Weak<ChunkHolder>,
    readiness: TickingReadinessSnapshot,
}

impl EncodedChunk {
    fn is_current_for(&self, prepared: &PreparedChunk) -> bool {
        let Some(encoded_holder) = self.holder.upgrade() else {
            return false;
        };

        self.pos == prepared.pos
            && Arc::ptr_eq(&encoded_holder, &prepared.holder)
            && self.readiness == prepared.readiness
            && prepared.readiness.is_block_ticking()
            && prepared.holder.ticking_readiness_snapshot() == prepared.readiness
            && prepared.holder.packet_content_revision() == self.content_revision
    }
}

/// This struct is responsible for sending chunks to the client.
#[derive(Debug, Default)]
pub struct ChunkSender {
    /// A list of chunks that are waiting to be sent to the client.
    pub pending_chunks: FxHashSet<ChunkPos>,
    /// Chunks whose initial chunk packet has been queued for this client.
    sent_chunks: FxHashSet<ChunkPos>,
    /// Cached shared snapshot of `sent_chunks`, invalidated on mutation so
    /// movement updates avoid cloning hundreds of `ChunkPos` entries per tick.
    cached_sent_snapshot: Option<Arc<FxHashSet<ChunkPos>>>,
    pacing: ChunkBatchPacing,
    /// Reusable candidate buffer for collect_candidates to avoid per-tick allocation.
    candidate_scratch: Option<Vec<ChunkPos>>,
}

/// Thread-local scratch buffers for chunk sending hot path
thread_local! {
    static CHUNK_CANDIDATES: RefCell<Vec<ChunkPos>> = RefCell::new(Vec::with_capacity(256));
    static PREPARED_CHUNKS: RefCell<Vec<PreparedChunk>> = RefCell::new(Vec::with_capacity(128));
    static CHUNK_DISTANCE_KEYS: RefCell<Vec<(u64, ChunkPos)>> = RefCell::new(Vec::with_capacity(256));
}

impl ChunkSender {
    /// Returns whether this sender has pending chunks, unapplied client ACKs,
    /// or pacing credit that still needs to accrue on this sending tick.
    #[must_use]
    pub fn needs_tick(&self) -> bool {
        !self.pending_chunks.is_empty() || self.pacing.needs_tick()
    }

    /// Clears chunk membership from the previous world while preserving connection pacing.
    pub(crate) fn clear_world_chunks(&mut self) {
        self.pending_chunks.clear();
        self.sent_chunks.clear();
        self.cached_sent_snapshot = None;
        self.candidate_scratch = None;
    }

    /// Marks a chunk as pending to be sent to the client.
    pub fn mark_chunk_pending_to_send(&mut self, pos: ChunkPos) {
        if self.sent_chunks.remove(&pos) {
            self.cached_sent_snapshot = None;
        }
        self.pending_chunks.insert(pos);
    }

    /// Drops a chunk from the client's view.
    pub fn drop_chunk(&mut self, connection: &PlayerConnection, pos: ChunkPos) {
        self.pending_chunks.remove(&pos);
        if self.sent_chunks.remove(&pos) {
            self.cached_sent_snapshot = None;
            if !connection.closed() {
                Self::send_packet(
                    connection,
                    CForgetLevelChunk {
                        pos: PackedChunkPos::from(pos),
                    },
                );
            }
        }
    }

    fn send_packet<P: ClientPacket>(connection: &PlayerConnection, packet: P) {
        let encoded =
            EncodedPacket::from_bare(packet, connection.compression(), ConnectionProtocol::Play)
                .expect("Failed to encode packet");
        connection.send_encoded(encoded);
    }

    /// Phase 1: Lock briefly to drain pending chunks and snapshot state.
    ///
    /// Returns `None` if there is nothing to send this tick.
    /// The caller must complete or discard the returned batch before preparing
    /// another one for this sender; the server's sending pass enforces this.
    pub fn prepare_batch(
        &mut self,
        world: &Arc<World>,
        player_chunk_pos: ChunkPos,
        chunk_send_epoch: &SyncMutex<u32>,
    ) -> Option<PreparedBatch> {
        self.prepare_batch_predictive(world, player_chunk_pos, (0.0, 0.0), chunk_send_epoch)
    }

    /// Predictive variant of [`Self::prepare_batch`] that prioritizes pending chunks
    /// along the player's horizontal movement lead offset `(lead_chunks_x, lead_chunks_z)`
    /// once the immediate 2-chunk ring around the player is filled.
    pub fn prepare_batch_predictive(
        &mut self,
        world: &Arc<World>,
        player_chunk_pos: ChunkPos,
        predictive_lead_chunks: (f64, f64),
        chunk_send_epoch: &SyncMutex<u32>,
    ) -> Option<PreparedBatch> {
        let max_batch_size = self.pacing.begin_prepare()?;
        if max_batch_size == 0 || self.pending_chunks.is_empty() {
            return None;
        }

        let holders = self.collect_candidates(
            world,
            player_chunk_pos,
            predictive_lead_chunks,
            max_batch_size,
        );
        if holders.is_empty() {
            return None;
        }

        let epoch_snapshot = *chunk_send_epoch.lock();

        Some(PreparedBatch {
            chunks: holders,
            has_skylight: world.dimension_type.has_skylight,
            epoch_snapshot,
        })
    }

    fn encode_single_chunk(
        prepared: &PreparedChunk,
        has_skylight: bool,
        cached_chunks: &FxHashMap<ChunkPos, EncodedChunk>,
        shared_cache: Option<&EncodedChunkCache>,
        compression: Option<CompressionInfo>,
    ) -> Option<EncodedChunk> {
        let pos = prepared.pos;

        if let Some(cached) = cached_chunks.get(&pos)
            && cached.is_current_for(prepared)
        {
            return Some(cached.clone());
        }

        if let Some(shared) = shared_cache
            && let Some(cached) = shared.get_current(prepared, has_skylight, compression)
        {
            return Some(cached);
        }

        Self::encode_fresh_chunk(prepared, has_skylight, compression)
    }

    fn encode_fresh_chunk(
        prepared: &PreparedChunk,
        has_skylight: bool,
        compression: Option<CompressionInfo>,
    ) -> Option<EncodedChunk> {
        let holder = &prepared.holder;
        let pos = prepared.pos;

        if !prepared.readiness.is_block_ticking()
            || holder.ticking_readiness_snapshot() != prepared.readiness
        {
            return None;
        }
        let revision_before = holder.packet_content_revision();
        let chunk = holder.try_full_chunk()?;

        let chunk_data = chunk.extract_chunk_data();
        let light_data = chunk.extract_light_data(has_skylight);
        let capacity_hint = chunk_data
            .data
            .len()
            .saturating_add(light_data.sky_updates.len().saturating_mul(2048))
            .saturating_add(light_data.block_updates.len().saturating_mul(2048))
            .saturating_add(512);
        let packet = EncodedPacket::from_bare_with_capacity(
            CLevelChunkWithLight {
                x: pos.0.x,
                z: pos.0.y,
                chunk_data,
                light_data,
            },
            capacity_hint,
            compression,
            ConnectionProtocol::Play,
        )
        .expect("Failed to encode chunk packet");
        let revision_after = holder.packet_content_revision();
        if revision_before != revision_after
            || holder.ticking_readiness_snapshot() != prepared.readiness
        {
            return None;
        }

        Some(EncodedChunk {
            pos,
            packet,
            content_revision: revision_after,
            holder: Arc::downgrade(holder),
            readiness: prepared.readiness,
        })
    }

    /// Phase 2: Encode chunks without holding any lock. Called between prepare and commit.
    ///
    /// Uses the dedicated encoding pool to encode chunks in parallel. A per-tick
    /// local cache prevents multiple players sharing the same chunks from
    /// re-encoding them within the same sending tick.
    ///
    /// # Panics
    /// Panics if a chunk packet fails to encode.
    pub fn encode_batch(
        batch: &PreparedBatch,
        cache: &mut FxHashMap<ChunkPos, EncodedChunk>,
        compression: Option<CompressionInfo>,
        encoding_pool: &ThreadPool,
    ) -> Vec<EncodedChunk> {
        Self::encode_batch_with_shared_cache(batch, cache, None, compression, encoding_pool)
    }

    /// Encodes a single player's batch while consulting and populating the world's
    /// bounded cross-tick [`EncodedChunkCache`].
    ///
    /// # Panics
    /// Panics if a chunk packet fails to encode.
    pub(crate) fn encode_batch_with_shared_cache(
        batch: &PreparedBatch,
        cache: &mut FxHashMap<ChunkPos, EncodedChunk>,
        shared_cache: Option<&EncodedChunkCache>,
        compression: Option<CompressionInfo>,
        encoding_pool: &ThreadPool,
    ) -> Vec<EncodedChunk> {
        let cached_chunks = &*cache;
        let encoded_chunks: Vec<EncodedChunk> =
            if batch.chunks.len() <= 1 || encoding_pool.current_num_threads() <= 1 {
                batch
                    .chunks
                    .iter()
                    .filter_map(|prepared| {
                        Self::encode_single_chunk(
                            prepared,
                            batch.has_skylight,
                            cached_chunks,
                            shared_cache,
                            compression,
                        )
                    })
                    .collect()
            } else {
                encoding_pool.install(|| {
                    batch
                        .chunks
                        .par_iter()
                        .filter_map(|prepared| {
                            Self::encode_single_chunk(
                                prepared,
                                batch.has_skylight,
                                cached_chunks,
                                shared_cache,
                                compression,
                            )
                        })
                        .collect()
                })
            };

        if let Some(shared) = shared_cache {
            let mut newly_cached = Vec::with_capacity(encoded_chunks.len());
            for encoded in &encoded_chunks {
                cache.insert(encoded.pos, encoded.clone());
                newly_cached.push((
                    EncodedChunkCacheKey {
                        pos: encoded.pos,
                        has_skylight: batch.has_skylight,
                        compression,
                    },
                    encoded.clone(),
                ));
            }
            shared.insert_batch(&newly_cached);
        } else {
            for encoded in &encoded_chunks {
                cache.insert(encoded.pos, encoded.clone());
            }
        }

        encoded_chunks
    }

    /// Deduplicates and encodes unique chunk misses across multiple players' prepared
    /// batches in parallel, populating both `shared_cache` and `encode_cache`.
    ///
    /// When 100 players share chunks around spawn or a busy hub, each unique chunk
    /// is serialized and compressed only once per content revision instead of once
    /// per player.
    pub(crate) fn encode_unique_for_batches<'a>(
        batches: &[(&'a PreparedBatch, Option<CompressionInfo>)],
        shared_cache: &EncodedChunkCache,
        encode_cache: &mut FxHashMap<EncodedChunkCacheKey, EncodedChunk>,
        encoding_pool: &ThreadPool,
    ) {
        let mut misses: Vec<(EncodedChunkCacheKey, &'a PreparedChunk)> = Vec::new();
        let mut queued_keys: FxHashSet<EncodedChunkCacheKey> =
            FxHashSet::with_capacity_and_hasher(64, FxBuildHasher);

        for (batch, compression) in batches {
            for prepared in &batch.chunks {
                let key = EncodedChunkCacheKey {
                    pos: prepared.pos,
                    has_skylight: batch.has_skylight,
                    compression: *compression,
                };
                if let Some(existing) = encode_cache.get(&key)
                    && existing.is_current_for(prepared)
                {
                    continue;
                }
                if let Some(cached) =
                    shared_cache.get_current(prepared, batch.has_skylight, *compression)
                {
                    encode_cache.insert(key, cached);
                    continue;
                }
                if queued_keys.insert(key) {
                    misses.push((key, prepared));
                }
            }
        }

        if misses.is_empty() {
            return;
        }

        let newly_encoded: Vec<(EncodedChunkCacheKey, EncodedChunk)> =
            if misses.len() <= 1 || encoding_pool.current_num_threads() <= 1 {
                misses
                    .iter()
                    .filter_map(|(key, prepared)| {
                        Self::encode_fresh_chunk(prepared, key.has_skylight, key.compression)
                            .map(|encoded| (*key, encoded))
                    })
                    .collect()
            } else {
                encoding_pool.install(|| {
                    misses
                        .par_iter()
                        .filter_map(|(key, prepared)| {
                            Self::encode_fresh_chunk(prepared, key.has_skylight, key.compression)
                                .map(|encoded| (*key, encoded))
                        })
                        .collect()
                })
            };

        shared_cache.insert_batch(&newly_encoded);
        for (key, encoded) in newly_encoded {
            encode_cache.insert(key, encoded);
        }
    }

    /// Resolves a player's batch against an already-populated multi-player `encode_cache`.
    #[must_use]
    pub(crate) fn resolve_batch_from_cache(
        batch: &PreparedBatch,
        compression: Option<CompressionInfo>,
        encode_cache: &FxHashMap<EncodedChunkCacheKey, EncodedChunk>,
    ) -> Vec<EncodedChunk> {
        let mut result = Vec::with_capacity(batch.chunks.len());
        for prepared in &batch.chunks {
            let key = EncodedChunkCacheKey {
                pos: prepared.pos,
                has_skylight: batch.has_skylight,
                compression,
            };
            if let Some(encoded) = encode_cache.get(&key)
                && encoded.is_current_for(prepared)
            {
                result.push(encoded.clone());
            }
        }
        result
    }

    /// Phase 3: Lock briefly to verify generation counter and send the batch.
    ///
    /// If the player teleported between prepare and commit (generation counter
    /// changed), the batch is discarded.
    pub fn commit_batch(
        &mut self,
        batch: &PreparedBatch,
        encoded_chunks: Vec<EncodedChunk>,
        connection: &PlayerConnection,
        chunk_send_epoch: &SyncMutex<u32>,
    ) -> Vec<ChunkPos> {
        let epoch = chunk_send_epoch.lock();
        if *epoch != batch.epoch_snapshot {
            return Vec::new();
        }
        drop(epoch);

        let valid_chunks =
            Self::resolve_valid_chunks(&batch.chunks, encoded_chunks, &self.pending_chunks);

        if valid_chunks.is_empty() {
            return Vec::new();
        }

        self.pacing.commit_batch(valid_chunks.len());

        connection.send_encoded(encoded_chunk_batch_start(connection.compression()));

        let batch_size = valid_chunks.len();
        for encoded in &valid_chunks {
            connection.send_encoded(encoded.packet.clone());
        }

        Self::send_packet(
            connection,
            CChunkBatchFinished {
                batch_size: batch_size as i32,
            },
        );

        let mut sent_chunks = Vec::with_capacity(valid_chunks.len());
        for encoded in valid_chunks {
            self.pending_chunks.remove(&encoded.pos);
            self.sent_chunks.insert(encoded.pos);
            sent_chunks.push(encoded.pos);
        }
        if !sent_chunks.is_empty() {
            self.cached_sent_snapshot = None;
        }
        sent_chunks
    }

    /// Keeps the encoded chunks that are still pending and still match their prepared source.
    ///
    /// `encoded_chunks` is a subsequence of `prepared` in the same relative order:
    /// [`Self::encode_batch`] maps over `prepared` with an order-preserving parallel
    /// iterator and only drops entries. A single forward cursor over `prepared` therefore
    /// resolves every encoded chunk in one pass, instead of restarting the scan per chunk.
    fn resolve_valid_chunks(
        prepared: &[PreparedChunk],
        encoded_chunks: Vec<EncodedChunk>,
        pending: &FxHashSet<ChunkPos>,
    ) -> Vec<EncodedChunk> {
        let mut prepared_chunks = prepared.iter();
        let mut valid_chunks = Vec::with_capacity(encoded_chunks.len());

        for encoded in encoded_chunks {
            if !pending.contains(&encoded.pos) {
                continue;
            }
            let Some(prepared) = prepared_chunks.find(|prepared| prepared.pos == encoded.pos)
            else {
                continue;
            };
            if encoded.is_current_for(prepared) {
                valid_chunks.push(encoded);
            }
        }

        valid_chunks
    }

    fn collect_candidates(
        &mut self,
        world: &Arc<World>,
        player_chunk_pos: ChunkPos,
        predictive_lead_chunks: (f64, f64),
        max_batch_size: usize,
    ) -> Vec<PreparedChunk> {
        // OPTIMIZATION: Use thread-local scratch buffer to avoid allocation
        let mut candidates = CHUNK_CANDIDATES.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.clear();
            buf.extend(self.pending_chunks.iter().copied());
            std::mem::take(&mut *buf)
        });
        let candidates_len = candidates.len();
        
        let lead_len_sq = predictive_lead_chunks.0 * predictive_lead_chunks.0
            + predictive_lead_chunks.1 * predictive_lead_chunks.1;
        let use_predictive = lead_len_sq > 0.04;

        // Use thread-local buffer for output
        let mut chunks_to_send = PREPARED_CHUNKS.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.clear();
            std::mem::take(&mut *buf)
        });
        
        let probe_limit = max_batch_size.saturating_mul(4).min(candidates_len);

        // When many chunks are pending (e.g. login, teleport, fast flight), partition
        // the closest `probe_limit` candidates in O(N) instead of sorting the entire set.
        if probe_limit > 0 && candidates_len > probe_limit {
            if use_predictive {
                candidates.select_nth_unstable_by_key(probe_limit - 1, |pos| {
                    Self::predictive_chunk_sort_key(*pos, player_chunk_pos, predictive_lead_chunks)
                });
                candidates[..probe_limit].sort_by_key(|pos| {
                    Self::predictive_chunk_sort_key(*pos, player_chunk_pos, predictive_lead_chunks)
                });
            } else {
                candidates.select_nth_unstable_by_key(probe_limit - 1, |pos| {
                    Self::chunk_distance_squared(*pos, player_chunk_pos)
                });
                candidates[..probe_limit]
                    .sort_by_key(|pos| Self::chunk_distance_squared(*pos, player_chunk_pos));
            }
            Self::push_ready_candidates(
                world,
                &candidates[..probe_limit],
                max_batch_size,
                &mut chunks_to_send,
            );
            if chunks_to_send.len() >= max_batch_size {
                // Return buffers to thread-local
                CHUNK_CANDIDATES.with(|cell| *cell.borrow_mut() = candidates);
                PREPARED_CHUNKS.with(|cell| *cell.borrow_mut() = chunks_to_send);
                return chunks_to_send;
            }
            if use_predictive {
                candidates[probe_limit..].sort_by_key(|pos| {
                    Self::predictive_chunk_sort_key(*pos, player_chunk_pos, predictive_lead_chunks)
                });
            } else {
                candidates[probe_limit..]
                    .sort_by_key(|pos| Self::chunk_distance_squared(*pos, player_chunk_pos));
            }
            Self::push_ready_candidates(
                world,
                &candidates[probe_limit..],
                max_batch_size,
                &mut chunks_to_send,
            );
            CHUNK_CANDIDATES.with(|cell| *cell.borrow_mut() = candidates);
            PREPARED_CHUNKS.with(|cell| *cell.borrow_mut() = chunks_to_send);
            return chunks_to_send;
        }

        if use_predictive {
            candidates.sort_by_key(|pos| {
                Self::predictive_chunk_sort_key(*pos, player_chunk_pos, predictive_lead_chunks)
            });
        } else {
            candidates.sort_by_key(|pos| Self::chunk_distance_squared(*pos, player_chunk_pos));
        }

        Self::push_ready_candidates(world, &candidates, max_batch_size, &mut chunks_to_send);
        CHUNK_CANDIDATES.with(|cell| *cell.borrow_mut() = candidates);
        PREPARED_CHUNKS.with(|cell| *cell.borrow_mut() = chunks_to_send);
        chunks_to_send
    }

    fn push_ready_candidates(
        world: &Arc<World>,
        candidates: &[ChunkPos],
        max_batch_size: usize,
        out: &mut Vec<PreparedChunk>,
    ) {
        for &pos in candidates {
            if out.len() >= max_batch_size {
                break;
            }

            if let Some(holder) = world
                .chunk_map
                .chunks
                .read_sync(&pos, |_, chunk| Arc::clone(chunk))
                && holder.published_status() == Some(ChunkStatus::Full)
            {
                let readiness = holder.ticking_readiness_snapshot();
                if readiness.is_block_ticking() {
                    out.push(PreparedChunk {
                        pos,
                        holder,
                        readiness,
                    });
                }
            }
        }
    }

    fn chunk_distance_squared(pos: ChunkPos, player_chunk_pos: ChunkPos) -> u64 {
        let dx = u64::from(pos.0.x.abs_diff(player_chunk_pos.0.x));
        let dz = u64::from(pos.0.y.abs_diff(player_chunk_pos.0.y));
        dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz))
    }

    /// Predictive chunk priority key: always keeps the immediate 2-chunk ring around
    /// the player highest priority, then prefers chunks ahead along the player's
    /// predicted travel vector so terrain and entities warm up before arrival.
    pub(crate) fn predictive_chunk_sort_key(
        pos: ChunkPos,
        player_chunk_pos: ChunkPos,
        lead_chunks: (f64, f64),
    ) -> (u8, u64) {
        let base_dist_sq = Self::chunk_distance_squared(pos, player_chunk_pos);
        if base_dist_sq <= 4 {
            return (0, base_dist_sq);
        }
        let pdx = f64::from(pos.0.x - player_chunk_pos.0.x) - lead_chunks.0;
        let pdz = f64::from(pos.0.y - player_chunk_pos.0.y) - lead_chunks.1;
        let pred_dist_sq = pdx * pdx + pdz * pdz;
        // Scale by 16 for deterministic fixed-point integer ordering.
        let weighted = (pred_dist_sq * 16.0).clamp(0.0, u64::MAX as f64) as u64;
        (1, weighted)
    }

    /// Queues accepted client rate feedback for the next prepare boundary.
    pub fn on_chunk_batch_received_by_client(&mut self, desired_chunks_per_tick: f32) -> bool {
        self.pacing.record_feedback(desired_chunks_per_tick)
    }

    /// Returns whether the client has been queued the initial chunk packet.
    #[must_use]
    pub fn is_chunk_sent(&self, pos: ChunkPos) -> bool {
        self.sent_chunks.contains(&pos)
    }

    /// Returns a cached shared snapshot of all sent chunks for this player.
    ///
    /// Reuses an `Arc` across movement updates whenever `sent_chunks` has not changed,
    /// avoiding per-step `FxHashSet` clones under high player counts.
    #[must_use]
    pub fn sent_chunks_shared(&mut self) -> Arc<FxHashSet<ChunkPos>> {
        if let Some(cached) = &self.cached_sent_snapshot {
            return Arc::clone(cached);
        }
        let snapshot = Arc::new(self.sent_chunks.clone());
        self.cached_sent_snapshot = Some(Arc::clone(&snapshot));
        snapshot
    }

    /// Returns a snapshot of all sent chunks for this player.
    #[must_use]
    pub fn sent_chunks_snapshot(&self) -> FxHashSet<ChunkPos> {
        self.sent_chunks.clone()
    }

    #[cfg(test)]
    pub(crate) fn mark_chunk_sent_for_test(&mut self, pos: ChunkPos) {
        self.pending_chunks.remove(&pos);
        self.sent_chunks.insert(pos);
        self.cached_sent_snapshot = None;
    }

    #[cfg(test)]
    pub(crate) const fn unacknowledged_batch_count_for_test(&self) -> u16 {
        self.pacing.unacknowledged_batches
    }
}

#[cfg(any(test, feature = "benchmark-support"))]
/// Fixtures and direct entry points shared by unit tests and Criterion benchmarks.
///
/// The commit phase needs a [`PlayerConnection`] and cannot be driven from a
/// benchmark, so this exposes the pure batch-resolution step that runs inside it
/// along with the pieces needed to build a realistic batch.
pub mod benchmark_support {
    use std::sync::{Arc, Weak};

    use rustc_hash::FxHashSet;
    use steel_utils::ChunkPos;

    use super::{ChunkSender, EncodedChunk, PreparedChunk};
    use crate::chunk::{
        Chunk,
        chunk_holder::{ChunkHolder, TickingReadiness},
        chunk_ticket_manager::ChunkTicketLevel,
        heightmap::ChunkHeightmaps,
        light::ChunkLightData,
        section::{ChunkSection, Sections},
        status::ChunkStatus,
    };
    use crate::world::tick_scheduler::{BlockTickList, FluidTickList};
    use steel_worldgen::structure::{StructureReferenceMap, StructureStartMap};
    /// Builds a block-ticking prepared chunk backed by a real empty full chunk.
    ///
    /// The holder is the same shape the prepare phase produces, so an encoded
    /// chunk built from it passes every [`EncodedChunk::is_current_for`] check.
    #[must_use]
    pub fn prepared_full_chunk(pos: ChunkPos) -> PreparedChunk {
        let chunk = Chunk::from_full_disk(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            pos,
            0,
            16,
            Weak::new(),
            BlockTickList::new(),
            FluidTickList::new(),
            ChunkHeightmaps::new(0, 16),
            Vec::new(),
            StructureStartMap::default(),
            StructureReferenceMap::default(),
            ChunkLightData::for_valid_world_height(0, 16),
        );
        let holder = Arc::new(ChunkHolder::new(
            pos,
            ChunkTicketLevel::FULL_CHUNK,
            Some(ChunkTicketLevel::FULL_CHUNK),
            0,
            16,
        ));
        holder.insert_chunk(chunk, ChunkStatus::Full);
        holder.transition_ticking_readiness(TickingReadiness::BlockTicking);
        let readiness = holder.ticking_readiness_snapshot();
        PreparedChunk {
            pos,
            holder,
            readiness,
        }
    }

    /// Position the encoded chunk was built for.
    #[must_use]
    pub const fn encoded_pos(encoded: &EncodedChunk) -> ChunkPos {
        encoded.pos
    }

    /// Whether an encoded chunk still matches the prepared chunk it came from.
    ///
    /// Exposed so a benchmark can drive an alternative resolution strategy through
    /// the exact validity check the commit phase uses.
    #[must_use]
    pub fn encoded_is_current_for(encoded: &EncodedChunk, prepared: &PreparedChunk) -> bool {
        encoded.is_current_for(prepared)
    }

    /// Runs the batch-resolution step of [`ChunkSender::commit_batch`].
    #[must_use]
    #[expect(
        clippy::implicit_hasher,
        reason = "mirrors the FxHashSet the commit phase actually passes"
    )]
    pub fn resolve_valid_chunks(
        prepared: &[PreparedChunk],
        encoded_chunks: Vec<EncodedChunk>,
        pending: &FxHashSet<ChunkPos>,
    ) -> Vec<EncodedChunk> {
        ChunkSender::resolve_valid_chunks(prepared, encoded_chunks, pending)
    }
}

#[cfg(test)]
mod tests;
