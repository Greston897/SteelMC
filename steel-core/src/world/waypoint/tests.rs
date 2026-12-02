//! Tests for locator-bar waypoint transmission.

use glam::DVec3;
use steel_protocol::packets::game::{TrackedWaypointData, WaypointIcon};
use steel_utils::Identifier;
use uuid::Uuid;

use rustc_hash::FxHashMap;

use super::{
    DEFAULT_WAYPOINT_RANGE, SentWaypoint, SnapshotKey, WaypointManager, compute_waypoint_data,
    covers_round_robin, needs_update, observer_stride_for, snapshot_digest,
};

#[test]
fn new_manager_tracks_nothing() {
    let manager = WaypointManager::new();
    assert!(manager.sent.lock().is_empty());
}

#[test]
fn forgetting_an_observer_drops_its_tracking_state() {
    let manager = WaypointManager::new();
    let observer = Uuid::from_u128(1);
    let target = Uuid::from_u128(2);

    manager.sent.lock().entry(observer).or_default().insert(
        target,
        SentWaypoint {
            data: TrackedWaypointData::Vec3i { x: 0, y: 64, z: 0 },
            icon: WaypointIcon::default(),
        },
    );

    manager.forget_observer(observer);
    assert!(!manager.sent.lock().contains_key(&observer));
}

#[test]
fn distance_tiers_select_vec3i_chunk_and_azimuth_with_floor_chunk_division() {
    // Nearby in view distance -> exact Vec3i
    assert_eq!(
        compute_waypoint_data(DVec3::new(10.8, 64.2, -3.2), DVec3::new(0.0, 64.0, 0.0), 8),
        TrackedWaypointData::Vec3i {
            x: 10,
            y: 64,
            z: -4
        }
    );

    // Outside 8-chunk view distance, <= 332 blocks, negative coords -> Euclidean chunk (-13, -1)
    assert_eq!(
        compute_waypoint_data(
            DVec3::new(-200.1, 64.0, -0.5),
            DVec3::new(0.0, 64.0, 0.0),
            8
        ),
        TrackedWaypointData::Chunk {
            chunk_x: -13,
            chunk_z: -1
        }
    );

    // Beyond 332 blocks -> Azimuth
    assert!(matches!(
        compute_waypoint_data(DVec3::new(500.0, 64.0, 0.0), DVec3::new(0.0, 64.0, 0.0), 8),
        TrackedWaypointData::Azimuth { .. }
    ));
}

#[test]
fn update_suppression_handles_block_azimuth_and_icon_changes() {
    let icon = WaypointIcon::default();
    let p = TrackedWaypointData::Vec3i { x: 1, y: 64, z: 2 };
    assert!(!needs_update(p, &icon, p, &icon));
    assert!(needs_update(
        p,
        &icon,
        TrackedWaypointData::Vec3i { x: 2, y: 64, z: 2 },
        &icon
    ));

    let tinted = WaypointIcon {
        style: Identifier::vanilla_static("bowtie"),
        color: Some([255, 0, 0]),
    };
    assert!(needs_update(p, &icon, p, &tinted));

    let a1 = TrackedWaypointData::Azimuth { angle: 1.0 };
    let a2 = TrackedWaypointData::Azimuth { angle: 1.001 };
    let a3 = TrackedWaypointData::Azimuth { angle: 1.1 };
    assert!(!needs_update(a1, &icon, a2, &icon));
    assert!(needs_update(a1, &icon, a3, &icon));
}

#[test]
fn icon_color_and_style_overrides_clean_up_default_entries() {
    let manager = WaypointManager::new();
    let id = Uuid::from_u128(99);
    assert_eq!(manager.icon_for(id), WaypointIcon::default());

    manager.set_icon_color(id, Some([10, 20, 30]));
    manager.set_icon_style(id, Identifier::vanilla_static("bowtie"));
    assert_eq!(
        manager.icon_for(id),
        WaypointIcon {
            style: Identifier::vanilla_static("bowtie"),
            color: Some([10, 20, 30]),
        }
    );

    manager.set_icon_color(id, None);
    manager.set_icon_style(id, Identifier::vanilla_static("default"));
    assert_eq!(manager.icon_for(id), WaypointIcon::default());
}

#[test]
fn tracked_state_keeps_every_observer_and_source() {
    let manager = WaypointManager::new();
    let observer = Uuid::from_u128(7);
    let mut tracked = FxHashMap::default();
    let sample = SentWaypoint {
        data: TrackedWaypointData::Vec3i { x: 1, y: 0, z: 2 },
        icon: WaypointIcon::default(),
    };
    tracked.insert(Uuid::from_u128(9), sample.clone());
    tracked.insert(Uuid::from_u128(8), sample);
    manager.sent.lock().insert(observer, tracked);

    let state = manager.sent.lock();
    assert_eq!(state[&observer].len(), 2);
    assert!(state[&observer].contains_key(&Uuid::from_u128(8)));
    assert!(state[&observer].contains_key(&Uuid::from_u128(9)));
}

/// Builds the digest input a live snapshot would produce, with every field the
/// pair loop reads defaulted except the ones the test varies.
fn snapshot_key(uuid: Uuid, x: f64, y: f64, z: f64) -> SnapshotKey {
    SnapshotKey {
        uuid: uuid.as_u128(),
        pos_bits: [x.to_bits(), y.to_bits(), z.to_bits()],
        is_alive: true,
        is_spectator: false,
        is_crouching: false,
        transmit_bits: DEFAULT_WAYPOINT_RANGE.to_bits(),
        receive_bits: DEFAULT_WAYPOINT_RANGE.to_bits(),
        view_distance: 10,
    }
}

#[test]
fn snapshot_digest_is_order_independent_and_field_sensitive() {
    let first = snapshot_key(Uuid::from_u128(1), 1.0, 64.0, 2.0);
    let second = snapshot_key(Uuid::from_u128(2), 3.0, 64.0, 4.0);

    let forward = snapshot_digest([first, second].into_iter());
    let reverse = snapshot_digest([second, first].into_iter());
    assert_eq!(
        forward, reverse,
        "iteration order must not change the digest"
    );

    let moved = snapshot_key(Uuid::from_u128(2), 3.0, 64.0, 5.0);
    assert_ne!(
        forward,
        snapshot_digest([first, moved].into_iter()),
        "a moved player must invalidate the steady-state fast path"
    );

    let hidden = SnapshotKey {
        is_crouching: true,
        ..second
    };
    assert_ne!(
        forward,
        snapshot_digest([first, hidden].into_iter()),
        "a sneaking player must invalidate the steady-state fast path"
    );
}

#[test]
fn snapshot_digest_separates_duplicate_and_swapped_inputs() {
    // A XOR-fold would let two identical players cancel each other out and would
    // let the same multiset produced by different players collide; the summed
    // fold must distinguish both.
    let a = snapshot_key(Uuid::from_u128(1), 1.0, 64.0, 2.0);
    let b = snapshot_key(Uuid::from_u128(2), 3.0, 64.0, 4.0);
    let swapped = snapshot_key(Uuid::from_u128(1), 3.0, 64.0, 2.0);
    let swapped_other = snapshot_key(Uuid::from_u128(2), 1.0, 64.0, 4.0);

    assert_ne!(snapshot_digest([a, a].into_iter()), 0);
    assert_ne!(
        snapshot_digest([a, b].into_iter()),
        snapshot_digest([swapped, swapped_other].into_iter()),
        "moving the same z between two players must change the digest"
    );
}

#[test]
fn round_robin_fast_path_needs_one_tick_per_bucket() {
    // Up to sixteen players refresh in full every tick, so one unchanged tick
    // already covers every bucket.
    assert!(covers_round_robin(1, observer_stride_for(16)));
    assert_eq!(observer_stride_for(16), 1);

    // At 100 players the stride is 8 buckets: the first 7 unchanged ticks still
    // have unrefreshed buckets, the 8th does not.
    let stride = observer_stride_for(100);
    assert_eq!(stride, 8);
    for stable in 1..stride as u64 {
        assert!(!covers_round_robin(stable, stride));
    }
    assert!(covers_round_robin(stride as u64, stride));
}
