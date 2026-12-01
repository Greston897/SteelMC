use super::benchmark_support::prepared_full_chunk;
use super::*;
use crate::behavior::init_behaviors;
use crate::chunk::chunk_holder::TickingReadiness;
use crate::test_support::{fresh_test_world, insert_ready_full_chunk, test_world};
use steel_registry::init_vanilla_registry;
use text_components::TextComponent;

// CChunkBatchStart and CChunkBatchFinished wrap every nonempty batch.
const BATCH_BOUNDARY_PACKETS: usize = 2;

struct RecordingConnection {
    packets: Arc<SyncMutex<Vec<EncodedPacket>>>,
}

impl NetworkConnection for RecordingConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        None
    }

    fn send_encoded(&self, packet: EncodedPacket) {
        self.packets.lock().push(packet);
    }

    fn send_encoded_bundle(&self, packets: Vec<EncodedPacket>) {
        self.packets.lock().extend(packets);
    }

    fn disconnect_with_reason(&self, _reason: TextComponent) {}

    fn tick(&self) {}

    fn latency(&self) -> i32 {
        0
    }

    fn close(&self) {}

    fn closed(&self) -> bool {
        false
    }
}

fn pacing_with_outstanding_batches(batch_count: u16) -> ChunkBatchPacing {
    ChunkBatchPacing {
        unacknowledged_batches: batch_count,
        max_unacknowledged_batches: MAX_UNACKNOWLEDGED_BATCHES,
        ..ChunkBatchPacing::default()
    }
}

fn encode_positions(positions: &[ChunkPos]) -> (PreparedBatch, Vec<EncodedChunk>) {
    init_vanilla_registry();
    init_behaviors();
    let batch = PreparedBatch {
        chunks: positions.iter().copied().map(prepared_full_chunk).collect(),
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let encoding_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .expect("test chunk encoding pool should initialize");
    let mut cache = FxHashMap::default();
    let encoded = ChunkSender::encode_batch(&batch, &mut cache, None, &encoding_pool);
    (batch, encoded)
}

#[test]
fn batch_resolution_keeps_every_still_pending_chunk_in_batch_order() {
    let positions = [
        ChunkPos::new(3, -2),
        ChunkPos::new(-1, 4),
        ChunkPos::new(8, 5),
        ChunkPos::new(0, 0),
    ];
    let (batch, encoded) = encode_positions(&positions);
    let pending = positions.iter().copied().collect::<FxHashSet<_>>();

    let valid = ChunkSender::resolve_valid_chunks(&batch.chunks, encoded, &pending);

    assert_eq!(
        valid.iter().map(|chunk| chunk.pos).collect::<Vec<_>>(),
        positions
    );
}

#[test]
fn batch_resolution_walks_past_prepared_chunks_that_failed_to_encode() {
    let positions = [
        ChunkPos::new(0, 0),
        ChunkPos::new(1, 0),
        ChunkPos::new(2, 0),
        ChunkPos::new(3, 0),
        ChunkPos::new(4, 0),
    ];
    let (batch, encoded) = encode_positions(&positions);
    let kept = [ChunkPos::new(1, 0), ChunkPos::new(4, 0)];
    let encoded = encoded
        .into_iter()
        .filter(|chunk| kept.contains(&chunk.pos))
        .collect::<Vec<_>>();
    let pending = positions.iter().copied().collect::<FxHashSet<_>>();

    let valid = ChunkSender::resolve_valid_chunks(&batch.chunks, encoded, &pending);

    assert_eq!(
        valid.iter().map(|chunk| chunk.pos).collect::<Vec<_>>(),
        kept
    );
}

#[test]
fn batch_resolution_drops_chunks_no_longer_pending() {
    let positions = [
        ChunkPos::new(0, 0),
        ChunkPos::new(1, 0),
        ChunkPos::new(2, 0),
    ];
    let (batch, encoded) = encode_positions(&positions);
    let mut pending = positions.iter().copied().collect::<FxHashSet<_>>();
    pending.remove(&ChunkPos::new(1, 0));

    let valid = ChunkSender::resolve_valid_chunks(&batch.chunks, encoded, &pending);

    assert_eq!(
        valid.iter().map(|chunk| chunk.pos).collect::<Vec<_>>(),
        [ChunkPos::new(0, 0), ChunkPos::new(2, 0)]
    );
}

#[test]
fn batch_resolution_drops_chunks_demoted_after_encoding() {
    let positions = [
        ChunkPos::new(0, 0),
        ChunkPos::new(1, 0),
        ChunkPos::new(2, 0),
    ];
    let (batch, encoded) = encode_positions(&positions);
    batch.chunks[1]
        .holder
        .transition_ticking_readiness(TickingReadiness::Unready);
    let pending = positions.iter().copied().collect::<FxHashSet<_>>();

    let valid = ChunkSender::resolve_valid_chunks(&batch.chunks, encoded, &pending);

    assert_eq!(
        valid.iter().map(|chunk| chunk.pos).collect::<Vec<_>>(),
        [ChunkPos::new(0, 0), ChunkPos::new(2, 0)]
    );
}

#[test]
fn parallel_chunk_encoding_preserves_batch_order_and_cache_entries() {
    init_vanilla_registry();
    init_behaviors();
    let positions = [
        ChunkPos::new(3, -2),
        ChunkPos::new(-1, 4),
        ChunkPos::new(8, 5),
        ChunkPos::new(0, 0),
    ];
    let batch = PreparedBatch {
        chunks: positions.into_iter().map(prepared_full_chunk).collect(),
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let encoding_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .expect("test chunk encoding pool should initialize");
    let mut cache = FxHashMap::default();

    let encoded = ChunkSender::encode_batch(&batch, &mut cache, None, &encoding_pool);

    assert_eq!(
        encoded.iter().map(|chunk| chunk.pos).collect::<Vec<_>>(),
        positions
    );
    assert_eq!(cache.len(), positions.len());
    for chunk in &encoded {
        let cached = cache
            .get(&chunk.pos)
            .expect("every encoded chunk should be cached");
        assert!(Arc::ptr_eq(
            &cached.packet.encoded_data,
            &chunk.packet.encoded_data
        ));
    }

    let encoded_again = ChunkSender::encode_batch(&batch, &mut cache, None, &encoding_pool);
    for (first, second) in encoded.iter().zip(&encoded_again) {
        assert_eq!(first.pos, second.pos);
        assert!(Arc::ptr_eq(
            &first.packet.encoded_data,
            &second.packet.encoded_data
        ));
    }
}

#[test]
fn readiness_demotion_invalidates_prepared_chunk_encoding() {
    init_vanilla_registry();
    init_behaviors();
    let prepared = prepared_full_chunk(ChunkPos::new(4, -7));
    prepared
        .holder
        .transition_ticking_readiness(TickingReadiness::Unready);
    let batch = PreparedBatch {
        chunks: vec![prepared],
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let encoding_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .expect("test chunk encoding pool should initialize");
    let mut cache = FxHashMap::default();

    assert!(ChunkSender::encode_batch(&batch, &mut cache, None, &encoding_pool).is_empty());
    assert!(cache.is_empty());
}

#[test]
fn encoding_cache_requires_holder_identity_and_exact_readiness_generation() {
    init_vanilla_registry();
    init_behaviors();
    let pos = ChunkPos::new(-5, 9);
    let first_batch = PreparedBatch {
        chunks: vec![prepared_full_chunk(pos)],
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let encoding_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .expect("test chunk encoding pool should initialize");
    let mut cache = FxHashMap::default();

    let first = ChunkSender::encode_batch(&first_batch, &mut cache, None, &encoding_pool);
    assert_eq!(first.len(), 1);

    let replacement_batch = PreparedBatch {
        chunks: vec![prepared_full_chunk(pos)],
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let replacement =
        ChunkSender::encode_batch(&replacement_batch, &mut cache, None, &encoding_pool);
    assert_eq!(replacement.len(), 1);
    assert!(!Arc::ptr_eq(
        &first[0].packet.encoded_data,
        &replacement[0].packet.encoded_data
    ));

    let holder = Arc::clone(&replacement_batch.chunks[0].holder);
    holder.transition_ticking_readiness(TickingReadiness::Unready);
    holder.transition_ticking_readiness(TickingReadiness::BlockTicking);
    let rebound_batch = PreparedBatch {
        chunks: vec![PreparedChunk {
            pos,
            readiness: holder.ticking_readiness_snapshot(),
            holder,
        }],
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let rebound = ChunkSender::encode_batch(&rebound_batch, &mut cache, None, &encoding_pool);
    assert_eq!(rebound.len(), 1);
    assert!(!Arc::ptr_eq(
        &replacement[0].packet.encoded_data,
        &rebound[0].packet.encoded_data
    ));
}

#[test]
fn chunk_batch_ack_updates_pacing_at_the_next_prepare_boundary() {
    let mut sender = ChunkSender::default();
    sender.pacing.unacknowledged_batches = 1;

    assert!(sender.on_chunk_batch_received_by_client(f32::NAN));
    assert_eq!(sender.pacing.unacknowledged_batches, 1);
    assert_eq!(
        sender.pacing.desired_chunks_per_tick.to_bits(),
        START_CHUNKS_PER_TICK.to_bits()
    );
    assert_eq!(sender.pacing.batch_quota.to_bits(), 0.0_f32.to_bits());

    let epoch = SyncMutex::new(0);
    assert!(
        sender
            .prepare_batch(test_world(), ChunkPos::new(0, 0), &epoch)
            .is_none()
    );
    assert_eq!(sender.pacing.unacknowledged_batches, 0);
    assert_eq!(
        sender.pacing.desired_chunks_per_tick.to_bits(),
        MIN_CHUNKS_PER_TICK.to_bits()
    );
    assert_eq!(sender.pacing.batch_quota.to_bits(), 1.0_f32.to_bits());
    assert_eq!(
        sender.pacing.max_unacknowledged_batches,
        MAX_UNACKNOWLEDGED_BATCHES
    );
    assert!(sender.pacing.accepted_feedback.is_empty());
}

#[test]
fn ack_between_prepare_and_commit_cannot_overwrite_the_current_batch() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("chunk_batch_ack_prepare_commit_race");
    let world = &world_fixture.world;
    let positions = [ChunkPos::new(0, 0), ChunkPos::new(1, 0)];
    for pos in positions {
        insert_ready_full_chunk(world, pos);
    }

    let mut sender = ChunkSender {
        pacing: ChunkBatchPacing {
            unacknowledged_batches: 1,
            desired_chunks_per_tick: positions.len() as f32,
            batch_quota: 0.0,
            max_unacknowledged_batches: MAX_UNACKNOWLEDGED_BATCHES,
            accepted_feedback: SmallVec::new(),
        },
        ..ChunkSender::default()
    };
    sender.pending_chunks.extend(positions);
    let epoch = SyncMutex::new(0);
    let batch = sender
        .prepare_batch(world, positions[0], &epoch)
        .expect("two ready chunks should prepare");
    assert_eq!(batch.chunks.len(), positions.len());

    let encoding_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .expect("test chunk encoding pool should initialize");
    let mut cache = FxHashMap::default();
    let encoded = ChunkSender::encode_batch(&batch, &mut cache, None, &encoding_pool);
    assert_eq!(encoded.len(), positions.len());

    assert!(sender.on_chunk_batch_received_by_client(0.5));
    assert_eq!(sender.pacing.unacknowledged_batches, 1);
    assert_eq!(
        sender.pacing.batch_quota.to_bits(),
        (positions.len() as f32).to_bits()
    );

    let packets = Arc::new(SyncMutex::new(Vec::new()));
    let connection = PlayerConnection::Other(Box::new(RecordingConnection {
        packets: Arc::clone(&packets),
    }));
    let sent = sender.commit_batch(&batch, encoded, &connection, &epoch);

    assert_eq!(sent.len(), positions.len());
    assert_eq!(
        packets.lock().len(),
        positions.len() + BATCH_BOUNDARY_PACKETS
    );
    assert!(sender.pending_chunks.is_empty());
    for pos in positions {
        assert!(sender.is_chunk_sent(pos));
    }
    assert_eq!(sender.pacing.unacknowledged_batches, 2);
    assert_eq!(sender.pacing.batch_quota.to_bits(), 0.0_f32.to_bits());

    assert!(sender.prepare_batch(world, positions[0], &epoch).is_none());
    assert_eq!(sender.pacing.unacknowledged_batches, 1);
    assert_eq!(
        sender.pacing.desired_chunks_per_tick.to_bits(),
        0.5_f32.to_bits()
    );
    assert_eq!(sender.pacing.batch_quota.to_bits(), 0.5_f32.to_bits());
}

#[test]
fn feedback_queue_rejects_unsolicited_and_duplicate_acks() {
    for outstanding in [0, 1, MAX_UNACKNOWLEDGED_BATCHES] {
        let mut pacing = pacing_with_outstanding_batches(outstanding);
        for _ in 0..outstanding {
            assert!(pacing.record_feedback(1.0));
        }
        assert!(!pacing.record_feedback(1.0));
        assert_eq!(pacing.accepted_feedback.len(), usize::from(outstanding));
        assert!(!pacing.accepted_feedback.spilled());
        assert_eq!(pacing.unacknowledged_batches, outstanding);
        assert_eq!(
            pacing.desired_chunks_per_tick.to_bits(),
            START_CHUNKS_PER_TICK.to_bits()
        );
    }
}

#[test]
fn feedback_drains_in_arrival_order_and_handles_nan() {
    let mut pacing = pacing_with_outstanding_batches(3);
    assert!(pacing.record_feedback(MAX_CHUNKS_PER_TICK + 1.0));
    assert!(pacing.record_feedback(2.5));
    assert!(pacing.record_feedback(f32::NAN));

    assert_eq!(pacing.begin_prepare(), Some(1));
    assert_eq!(pacing.unacknowledged_batches, 0);
    assert_eq!(
        pacing.desired_chunks_per_tick.to_bits(),
        MIN_CHUNKS_PER_TICK.to_bits()
    );
    assert_eq!(pacing.batch_quota.to_bits(), 1.0_f32.to_bits());
    assert!(pacing.accepted_feedback.is_empty());
}

#[test]
fn first_ack_expands_the_send_window_and_full_window_resumes_after_feedback() {
    let mut pacing = ChunkBatchPacing::default();
    assert_eq!(pacing.begin_prepare(), Some(START_CHUNKS_PER_TICK as usize));
    pacing.commit_batch(1);
    assert_eq!(pacing.begin_prepare(), None);

    assert!(pacing.record_feedback(2.0));
    for _ in 0..MAX_UNACKNOWLEDGED_BATCHES {
        assert_eq!(pacing.begin_prepare(), Some(2));
        pacing.commit_batch(2);
    }
    assert_eq!(pacing.begin_prepare(), None);

    assert!(pacing.record_feedback(2.0));
    assert_eq!(pacing.begin_prepare(), Some(2));
    pacing.commit_batch(2);
    assert_eq!(pacing.begin_prepare(), None);
}

#[test]
fn fractional_feedback_accumulates_credit_until_a_whole_chunk_can_be_sent() {
    let mut pacing = pacing_with_outstanding_batches(2);
    let ticks_per_chunk = 4;
    assert!(pacing.record_feedback(1.0 / ticks_per_chunk as f32));

    for _ in 0..2 {
        for _ in 1..ticks_per_chunk {
            assert_eq!(pacing.begin_prepare(), Some(0));
        }
        assert_eq!(pacing.begin_prepare(), Some(1));
        pacing.commit_batch(1);
        assert_eq!(pacing.batch_quota.to_bits(), 0.0_f32.to_bits());
    }
}

#[test]
fn feedback_clamps_nonfinite_and_out_of_range_rates_before_preparing() {
    for (feedback, expected_rate) in [
        (f32::NAN, MIN_CHUNKS_PER_TICK),
        (f32::NEG_INFINITY, MIN_CHUNKS_PER_TICK),
        (-1.0, MIN_CHUNKS_PER_TICK),
        (0.0, MIN_CHUNKS_PER_TICK),
        (2.5, 2.5),
        (MAX_CHUNKS_PER_TICK + 1.0, MAX_CHUNKS_PER_TICK),
        (f32::INFINITY, MAX_CHUNKS_PER_TICK),
    ] {
        let mut pacing = pacing_with_outstanding_batches(2);
        assert!(pacing.record_feedback(feedback));
        assert!(pacing.begin_prepare().is_some());
        assert_eq!(
            pacing.desired_chunks_per_tick.to_bits(),
            expected_rate.to_bits()
        );
    }
}

#[test]
fn filtered_commit_charges_only_sent_chunks_and_keeps_feedback_until_next_prepare() {
    let positions = [ChunkPos::new(0, 0), ChunkPos::new(1, 0)];
    for retained in 0..positions.len() {
        let (batch, encoded) = encode_positions(&positions);
        let mut sender = ChunkSender {
            pacing: ChunkBatchPacing {
                desired_chunks_per_tick: positions.len() as f32,
                ..pacing_with_outstanding_batches(1)
            },
            ..ChunkSender::default()
        };
        sender.pending_chunks.extend(positions);
        assert_eq!(sender.pacing.begin_prepare(), Some(positions.len()));
        assert!(sender.on_chunk_batch_received_by_client(0.5));
        for prepared in &batch.chunks[retained..] {
            prepared
                .holder
                .transition_ticking_readiness(TickingReadiness::Unready);
        }

        let packets = Arc::new(SyncMutex::new(Vec::new()));
        let connection = PlayerConnection::Other(Box::new(RecordingConnection {
            packets: Arc::clone(&packets),
        }));
        let sent = sender.commit_batch(&batch, encoded, &connection, &SyncMutex::new(0));

        assert_eq!(sent, positions[..retained]);
        assert_eq!(
            sender.pacing.unacknowledged_batches,
            if retained == 0 { 1 } else { 2 }
        );
        assert_eq!(
            sender.pacing.batch_quota.to_bits(),
            (positions.len() as f32 - retained as f32).to_bits()
        );
        assert_eq!(sender.pacing.accepted_feedback.as_slice(), &[0.5]);
        assert_eq!(
            packets.lock().len(),
            if retained == 0 {
                0
            } else {
                retained + BATCH_BOUNDARY_PACKETS
            }
        );

        assert_eq!(sender.pacing.begin_prepare(), Some(1));
        assert_eq!(
            sender.pacing.unacknowledged_batches,
            u16::from(retained != 0)
        );
    }
}

#[test]
fn invalidated_epoch_discards_batch_without_consuming_quota_or_accepted_feedback() {
    let positions = [ChunkPos::new(0, 0), ChunkPos::new(1, 0)];
    let (batch, encoded) = encode_positions(&positions);
    let mut sender = ChunkSender {
        pacing: ChunkBatchPacing {
            desired_chunks_per_tick: positions.len() as f32,
            ..pacing_with_outstanding_batches(1)
        },
        ..ChunkSender::default()
    };
    sender.pending_chunks.extend(positions);
    assert_eq!(sender.pacing.begin_prepare(), Some(positions.len()));
    assert!(sender.on_chunk_batch_received_by_client(0.5));

    let packets = Arc::new(SyncMutex::new(Vec::new()));
    let connection = PlayerConnection::Other(Box::new(RecordingConnection {
        packets: Arc::clone(&packets),
    }));
    assert_eq!(
        sender.commit_batch(
            &batch,
            encoded,
            &connection,
            &SyncMutex::new(batch.epoch_snapshot.wrapping_add(1))
        ),
        Vec::<ChunkPos>::new()
    );
    assert!(packets.lock().is_empty());
    assert_eq!(sender.pending_chunks.len(), positions.len());
    assert_eq!(sender.pacing.unacknowledged_batches, 1);
    assert_eq!(
        sender.pacing.batch_quota.to_bits(),
        (positions.len() as f32).to_bits()
    );
    assert_eq!(sender.pacing.accepted_feedback.as_slice(), &[0.5]);
    assert_eq!(sender.pacing.begin_prepare(), Some(1));
    assert_eq!(sender.pacing.unacknowledged_batches, 0);
}

#[test]
fn chunk_distance_squared_handles_far_chunk_coordinates() {
    let distance = ChunkSender::chunk_distance_squared(
        ChunkPos::new(1_250_000, -1_250_000),
        ChunkPos::new(0, 0),
    );

    assert_eq!(distance, 3_125_000_000_000);
}

#[test]
fn chunk_distance_squared_handles_valid_world_extremes() {
    let max = ChunkPos::MAX_COORDINATE_VALUE;
    let delta = u64::from(max.abs_diff(-max));
    let expected = delta * delta * 2;

    let distance =
        ChunkSender::chunk_distance_squared(ChunkPos::new(max, max), ChunkPos::new(-max, -max));

    assert_eq!(distance, expected);
}

#[test]
fn chunk_distance_squared_saturates_for_invalid_i32_extremes() {
    let distance = ChunkSender::chunk_distance_squared(
        ChunkPos::new(i32::MIN, i32::MIN),
        ChunkPos::new(i32::MAX, i32::MAX),
    );

    assert_eq!(distance, u64::MAX);
}

#[test]
fn feedback_limits_match_vanilla_literals_not_local_constants() {
    for (feedback, expected) in [
        (f32::NAN, 0.01_f32),
        (0.001, 0.01),
        (100.0, 64.0),
        (f32::INFINITY, 64.0),
    ] {
        let mut pacing = pacing_with_outstanding_batches(2);
        assert!(pacing.record_feedback(feedback));
        pacing.drain_feedback();
        assert_eq!(pacing.desired_chunks_per_tick.to_bits(), expected.to_bits());
    }
}

#[test]
fn encoded_chunk_cache_reuses_current_entries_evicts_and_invalidates_on_change() {
    init_vanilla_registry();
    init_behaviors();
    let prepared_a = prepared_full_chunk(ChunkPos::new(0, 0));
    let prepared_b = prepared_full_chunk(ChunkPos::new(1, 0));
    let prepared_c = prepared_full_chunk(ChunkPos::new(2, 0));

    let cache = EncodedChunkCache::with_capacity(2);
    let key_a = EncodedChunkCacheKey {
        pos: prepared_a.pos,
        has_skylight: true,
        compression: None,
    };
    let key_b = EncodedChunkCacheKey {
        pos: prepared_b.pos,
        has_skylight: true,
        compression: None,
    };
    let key_c = EncodedChunkCacheKey {
        pos: prepared_c.pos,
        has_skylight: true,
        compression: None,
    };

    let enc_a =
        ChunkSender::encode_fresh_chunk(&prepared_a, true, None).expect("chunk A should encode");
    let enc_b =
        ChunkSender::encode_fresh_chunk(&prepared_b, true, None).expect("chunk B should encode");
    let enc_c =
        ChunkSender::encode_fresh_chunk(&prepared_c, true, None).expect("chunk C should encode");

    cache.insert_batch(&[(key_a, enc_a), (key_b, enc_b)]);
    assert!(cache.get_current(&prepared_a, true, None).is_some());
    assert!(cache.get_current(&prepared_b, true, None).is_some());

    // Bounded capacity (2) evicts the oldest entry (key_a) when key_c is inserted.
    cache.insert_batch(&[(key_c, enc_c)]);
    assert!(cache.get_current(&prepared_a, true, None).is_none());
    assert!(cache.get_current(&prepared_b, true, None).is_some());
    assert!(cache.get_current(&prepared_c, true, None).is_some());

    // Explicit chunk unload eviction clears all entries at that ChunkPos.
    cache.evict_chunk(prepared_b.pos);
    assert!(cache.get_current(&prepared_b, true, None).is_none());
    assert!(cache.get_current(&prepared_c, true, None).is_some());

    // Bumping the chunk's content revision invalidates the cached bytes.
    prepared_c.holder.mark_packet_content_changed();
    assert!(cache.get_current(&prepared_c, true, None).is_none());
}

#[test]
fn multi_player_batch_encoding_deduplicates_shared_chunks_via_shared_cache() {
    use rayon::ThreadPoolBuilder;

    init_vanilla_registry();
    init_behaviors();
    let shared_chunk = prepared_full_chunk(ChunkPos::new(4, -3));
    let other_chunk = prepared_full_chunk(ChunkPos::new(5, -3));

    let batch_one = PreparedBatch {
        chunks: vec![
            PreparedChunk {
                pos: shared_chunk.pos,
                holder: Arc::clone(&shared_chunk.holder),
                readiness: shared_chunk.readiness,
            },
            PreparedChunk {
                pos: other_chunk.pos,
                holder: Arc::clone(&other_chunk.holder),
                readiness: other_chunk.readiness,
            },
        ],
        has_skylight: true,
        epoch_snapshot: 0,
    };
    let batch_two = PreparedBatch {
        chunks: vec![PreparedChunk {
            pos: shared_chunk.pos,
            holder: Arc::clone(&shared_chunk.holder),
            readiness: shared_chunk.readiness,
        }],
        has_skylight: true,
        epoch_snapshot: 0,
    };

    let encoding_pool = ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .expect("test chunk encoding pool should initialize");
    let shared_cache = EncodedChunkCache::default();
    let mut encode_cache = FxHashMap::default();
    let batches = [(&batch_one, None), (&batch_two, None)];

    ChunkSender::encode_unique_for_batches(
        &batches,
        &shared_cache,
        &mut encode_cache,
        &encoding_pool,
    );

    assert_eq!(encode_cache.len(), 2);
    let resolved_one = ChunkSender::resolve_batch_from_cache(&batch_one, None, &encode_cache);
    let resolved_two = ChunkSender::resolve_batch_from_cache(&batch_two, None, &encode_cache);
    assert_eq!(resolved_one.len(), 2);
    assert_eq!(resolved_two.len(), 1);
    assert_eq!(resolved_one[0].pos, shared_chunk.pos);
    assert_eq!(resolved_two[0].pos, shared_chunk.pos);
}

