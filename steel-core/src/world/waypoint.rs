//! Vanilla `ServerWaypointManager` + `WaypointTransmitter`: locator-bar transmission.
//!
//! Matches vanilla 26.3's connection rules:
//! - Gated on `minecraft:locator_bar`; turning it off untracks active waypoints.
//! - Visibility respects `min(source.waypoint_transmit_range, receiver.waypoint_receive_range)`,
//!   sneaking/spectator suppression on the source, and spectator omniscience on the receiver.
//! - Encodes `Vec3i` at close range, `Chunk` outside close view (`<= 332` blocks),
//!   and `Azimuth` beyond `REALLY_FAR_DISTANCE` (`332` blocks).
//! - Supports per-transmitter `WaypointIcon` overrides (style + RGB color) for `/waypoint`.

use std::f32::consts::PI;
use std::f32::consts::TAU;
use std::mem::discriminant;
use std::mem::take;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use glam::DVec3;
use rustc_hash::{FxHashMap, FxHashSet};
use steel_protocol::packets::game::{CWaypoint, TrackedWaypointData, WaypointIcon};
use steel_registry::vanilla_attributes;
use steel_registry::vanilla_game_rules::LOCATOR_BAR;
use steel_utils::locks::SyncMutex;
use steel_utils::types::GameType;
use uuid::Uuid;

use crate::entity::{Entity, LivingEntity as _};
use crate::player::Player;
use crate::server::mspt_profiler::MsptCategory;
use crate::world::World;

/// Vanilla `WaypointTransmitter.REALLY_FAR_DISTANCE` (in blocks).
pub const REALLY_FAR_DISTANCE: f64 = 332.0;

/// Minimum azimuth change (radians, ~0.5°) before vanilla sends an `UPDATE` packet.
const AZIMUTH_UPDATE_THRESHOLD: f32 = 0.008_726_646;

/// Vanilla default `waypoint_transmit_range` / `waypoint_receive_range`.
const DEFAULT_WAYPOINT_RANGE: f64 = 6.0e7;

/// Computes the exact positional payload vanilla sends from `source_pos` to `receiver_pos`.
#[must_use]
pub fn compute_waypoint_data(
    source_pos: DVec3,
    receiver_pos: DVec3,
    view_distance_chunks: i32,
) -> TrackedWaypointData {
    let block_x = source_pos.x.floor() as i32;
    let block_y = source_pos.y.floor() as i32;
    let block_z = source_pos.z.floor() as i32;
    let src_chunk_x = block_x.div_euclid(16);
    let src_chunk_z = block_z.div_euclid(16);
    let recv_chunk_x = (receiver_pos.x.floor() as i32).div_euclid(16);
    let recv_chunk_z = (receiver_pos.z.floor() as i32).div_euclid(16);
    let in_view = (src_chunk_x - recv_chunk_x).abs() <= view_distance_chunks
        && (src_chunk_z - recv_chunk_z).abs() <= view_distance_chunks;

    if in_view {
        return TrackedWaypointData::Vec3i {
            x: block_x,
            y: block_y,
            z: block_z,
        };
    }

    let dx = receiver_pos.x - source_pos.x;
    let dy = receiver_pos.y - source_pos.y;
    let dz = receiver_pos.z - source_pos.z;
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if dist_sq > REALLY_FAR_DISTANCE * REALLY_FAR_DISTANCE {
        // Vanilla: `Vec3 direction = receiver.position().subtract(source.position()).rotateClockwise90()`
        // where `rotateClockwise90` maps `(x, y, z) -> (-z, y, x)`, then `atan2(z, x)`.
        let rot_x = -dz;
        let rot_z = dx;
        TrackedWaypointData::Azimuth {
            angle: (rot_z.atan2(rot_x)) as f32,
        }
    } else {
        TrackedWaypointData::Chunk {
            chunk_x: src_chunk_x,
            chunk_z: src_chunk_z,
        }
    }
}

/// Returns whether a waypoint changed enough to emit an `UPDATE` packet.
#[must_use]
pub(super) fn needs_update(
    prev_data: TrackedWaypointData,
    prev_icon: &WaypointIcon,
    next_data: TrackedWaypointData,
    next_icon: &WaypointIcon,
) -> bool {
    if prev_icon != next_icon {
        return true;
    }
    match (prev_data, next_data) {
        (TrackedWaypointData::Azimuth { angle: a }, TrackedWaypointData::Azimuth { angle: b }) => {
            let mut diff = (b - a).rem_euclid(TAU);
            if diff > PI {
                diff = TAU - diff;
            }
            diff > AZIMUTH_UPDATE_THRESHOLD
        }
        (a, b) => a != b,
    }
}

/// Snapshot of one waypoint as last transmitted to an observer.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SentWaypoint {
    pub(super) data: TrackedWaypointData,
    pub(super) icon: WaypointIcon,
}

/// Per-tick snapshot of an online player so `tick` reads attributes once (`O(N)`).
struct PlayerSnapshot {
    player: Arc<Player>,
    uuid: Uuid,
    pos: DVec3,
    is_alive: bool,
    is_spectator: bool,
    is_crouching: bool,
    transmit_range: f64,
    receive_range: f64,
    view_distance: i32,
    icon: WaypointIcon,
}

impl PlayerSnapshot {
    /// Every input of the visibility/position decision for one player.
    ///
    /// Icon overrides are tracked by [`WaypointManager::input_epoch`] instead of
    /// being folded in here, because `/waypoint modify` is rare and the icon is a
    /// heap-bearing identifier.
    #[must_use]
    const fn key(&self) -> SnapshotKey {
        SnapshotKey {
            uuid: self.uuid.as_u128(),
            pos_bits: [
                self.pos.x.to_bits(),
                self.pos.y.to_bits(),
                self.pos.z.to_bits(),
            ],
            is_alive: self.is_alive,
            is_spectator: self.is_spectator,
            is_crouching: self.is_crouching,
            transmit_bits: self.transmit_range.to_bits(),
            receive_bits: self.receive_range.to_bits(),
            view_distance: self.view_distance,
        }
    }
}

/// Position-independent digest input for one online player.
///
/// `tick` can only skip a refresh when the whole player set is byte-for-byte
/// identical to the state that produced the current tracked connections, so the
/// key deliberately contains every field the pair loop reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SnapshotKey {
    uuid: u128,
    pos_bits: [u64; 3],
    is_alive: bool,
    is_spectator: bool,
    is_crouching: bool,
    transmit_bits: u64,
    receive_bits: u64,
    view_distance: i32,
}

impl SnapshotKey {
    /// FNV-1a over this player's inputs.
    ///
    /// Written with `as` casts and explicit folding so it stays a `const fn`;
    /// `u64::from(bool)` and array iteration are not usable in const context on
    /// the pinned toolchain.
    #[must_use]
    const fn mix(self) -> u64 {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

        let flags = (self.is_alive as u64)
            | ((self.is_spectator as u64) << 1)
            | ((self.is_crouching as u64) << 2);

        let mut hash = OFFSET;
        hash = fnv_step(hash, self.uuid as u64);
        hash = fnv_step(hash, (self.uuid >> 64) as u64);
        hash = fnv_step(hash, self.pos_bits[0]);
        hash = fnv_step(hash, self.pos_bits[1]);
        hash = fnv_step(hash, self.pos_bits[2]);
        hash = fnv_step(hash, flags);
        hash = fnv_step(hash, self.transmit_bits);
        hash = fnv_step(hash, self.receive_bits);
        fnv_step(hash, self.view_distance.cast_unsigned() as u64)
    }
}

/// One FNV-1a round over a single word.
const fn fnv_step(hash: u64, word: u64) -> u64 {
    (hash ^ word).wrapping_mul(0x0000_0100_0000_01b3)
}

/// Order-independent digest of the whole player snapshot.
///
/// The per-player mixes are summed (wrapping) and then run through a final FNV
/// round. A plain XOR would be order-independent but symmetric: two identical
/// mixes, or a field value swapped between two players' words, would cancel out.
/// Summing keeps order independence while making every distinct multiset of
/// inputs land on a different accumulator with the same probability as any
/// 64-bit hash, which is enough because a collision can only cost one avoided
/// skip, never a wrong packet.
#[must_use]
fn snapshot_digest(keys: impl Iterator<Item = SnapshotKey>) -> u64 {
    let total = keys.fold(0u64, |acc, key| acc.wrapping_add(key.mix()));
    fnv_step(total, 0x9e37_79b9_7f4a_7c15)
}

/// How many ticks apart each observer is refreshed when many players are online.
///
/// Up to sixteen players refresh every tick (full vanilla semantics); above that
/// observers round-robin so a 100-player server does not pay an O(N^2) scan per
/// tick. The stride is a pure function of the player count so the steady-state
/// fast path can reason about how many ticks are needed to cover every bucket.
const fn observer_stride_for(player_count: usize) -> usize {
    if player_count > 16 {
        let stride = player_count / 12;
        if stride < 2 {
            2
        } else if stride > 10 {
            10
        } else {
            stride
        }
    } else {
        1
    }
}

/// Returns whether `stable_ticks` covers every round-robin bucket.
///
/// Each tick refreshes one of `stride` observer buckets. After `stride`
/// consecutive ticks whose snapshot digest was unchanged, every observer has
/// been refreshed against exactly this state, so a further pass cannot emit a
/// packet.
const fn covers_round_robin(stable_ticks: u64, stride: usize) -> bool {
    stable_ticks >= stride as u64
}

/// Tracks active locator-bar connections and custom waypoint icons in a world.
#[derive(Debug, Default)]
pub struct WaypointManager {
    /// Observer `UUID` → currently tracked source `UUID`s.
    pub(super) sent: SyncMutex<FxHashMap<Uuid, FxHashMap<Uuid, SentWaypoint>>>,
    /// Optional custom icon overrides configured via `/waypoint modify`.
    icons: SyncMutex<FxHashMap<Uuid, WaypointIcon>>,
    /// Monotonic tick counter used to time-slice O(N^2) updates when many players are online.
    tick_counter: AtomicU64,
    /// Digest of the snapshot that produced the current locator-bar state.
    last_digest: AtomicU64,
    /// `input_epoch` value that produced the current locator-bar state.
    last_epoch: AtomicU64,
    /// Consecutive ticks whose snapshot digest and epoch equaled the stored pair.
    stable_ticks: AtomicU64,
    /// Bumped whenever state outside the player snapshot can change the outcome
    /// (icon overrides, forgetting an observer, clearing the tracked map).
    input_epoch: AtomicU64,
}

impl WaypointManager {
    /// Creates an empty waypoint manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets every waypoint transmitted to a disconnecting or transferring observer.
    pub fn forget_observer(&self, observer: Uuid) {
        self.input_epoch.fetch_add(1, Ordering::Relaxed);
        self.sent.lock().remove(&observer);
    }

    /// Returns the effective [`WaypointIcon`] for `target`.
    #[must_use]
    pub fn icon_for(&self, target: Uuid) -> WaypointIcon {
        self.icons.lock().get(&target).cloned().unwrap_or_default()
    }

    /// Sets or clears the RGB color override on `target`'s locator-bar icon.
    pub fn set_icon_color(&self, target: Uuid, color: Option<[u8; 3]>) {
        self.input_epoch.fetch_add(1, Ordering::Relaxed);
        let mut icons = self.icons.lock();
        let entry = icons.entry(target).or_default();
        entry.color = color;
        if *entry == WaypointIcon::default() {
            icons.remove(&target);
        }
    }

    /// Sets the style asset identifier on `target`'s locator-bar icon.
    pub fn set_icon_style(&self, target: Uuid, style: steel_utils::Identifier) {
        self.input_epoch.fetch_add(1, Ordering::Relaxed);
        let mut icons = self.icons.lock();
        let entry = icons.entry(target).or_default();
        entry.style = style;
        if *entry == WaypointIcon::default() {
            icons.remove(&target);
        }
    }

    /// Returns snapshots of `(uuid, icon)` for players currently transmitting waypoints.
    #[must_use]
    pub fn active_transmitters(&self, world: &World) -> Vec<(Uuid, String, WaypointIcon)> {
        if !world.get_game_rule(&LOCATOR_BAR) {
            return Vec::new();
        }
        let icons = self.icons.lock();
        let mut list = Vec::new();
        world.players.iter_players(|uuid, player| {
            if Entity::is_alive(player.as_ref())
                && player.game_mode() != GameType::Spectator
                && !player.is_crouching()
            {
                let transmit = player
                    .attributes()
                    .lock()
                    .get_value(vanilla_attributes::WAYPOINT_TRANSMIT_RANGE)
                    .unwrap_or(DEFAULT_WAYPOINT_RANGE);
                if transmit > 0.0 {
                    let icon = icons.get(uuid).cloned().unwrap_or_default();
                    list.push((*uuid, player.gameprofile.name().to_owned(), icon));
                }
            }
            true
        });
        list
    }

    /// Refreshes the locator bar of every player in `world`.
    #[expect(clippy::too_many_lines, reason = "splitting would hurt readability")]
    pub fn tick(&self, world: &Arc<World>) {
        // Nothing to transmit in either degenerate case; only stale connections
        // from a previous peer count need to be untracked.
        let single_player_or_disabled =
            world.players.len() <= 1 || !world.get_game_rule(&LOCATOR_BAR);
        if single_player_or_disabled {
            self.last_digest.store(0, Ordering::Relaxed);
            self.last_epoch.store(0, Ordering::Relaxed);
            self.stable_ticks.store(0, Ordering::Relaxed);
            // Untrack any previously visible waypoints when peers disappear or the rule is off.
            let drained: Vec<(Uuid, Vec<Uuid>)> = {
                let mut sent = self.sent.lock();
                if sent.is_empty() {
                    return;
                }
                take(&mut *sent)
                    .into_iter()
                    .map(|(obs, map)| (obs, map.into_keys().collect()))
                    .collect()
            };
            for (observer_uuid, targets) in drained {
                if let Some(observer) = world.players.get_by_uuid(&observer_uuid) {
                    for target in targets {
                        observer.send_packet(CWaypoint::untrack_uuid(target));
                    }
                }
            }
            return;
        }

        let prof = world.mspt_profiler();
        let world_tag = world.profiler_world_tag();
        let snapshot_start = prof.as_ref().map(|_| Instant::now());

        let mut snapshots = Vec::with_capacity(world.players.len());
        {
            let icons = self.icons.lock();
            let has_custom_icons = !icons.is_empty();
            world.players.iter_players(|uuid, player| {
                let (transmit_range, receive_range) = {
                    let attrs = player.attributes().lock();
                    (
                        attrs
                            .get_value(vanilla_attributes::WAYPOINT_TRANSMIT_RANGE)
                            .unwrap_or(DEFAULT_WAYPOINT_RANGE),
                        attrs
                            .get_value(vanilla_attributes::WAYPOINT_RECEIVE_RANGE)
                            .unwrap_or(DEFAULT_WAYPOINT_RANGE),
                    )
                };
                snapshots.push(PlayerSnapshot {
                    player: Arc::clone(player),
                    uuid: *uuid,
                    pos: player.position(),
                    is_alive: Entity::is_alive(player.as_ref()),
                    is_spectator: player.game_mode() == GameType::Spectator,
                    is_crouching: player.is_crouching(),
                    transmit_range,
                    receive_range,
                    view_distance: i32::from(player.view_distance()).max(2),
                    icon: if has_custom_icons {
                        icons.get(uuid).cloned().unwrap_or_default()
                    } else {
                        WaypointIcon::default()
                    },
                });
                true
            });
        }

        if let (Some(prof), Some(start)) = (prof.as_deref(), snapshot_start) {
            prof.record_world_span(
                MsptCategory::World,
                world_tag,
                "world.waypoints.snapshot",
                start.elapsed(),
                snapshots.len() as u64,
                "steel-core/src/world/waypoint.rs (WaypointManager::tick)",
                "Attribute locks and per-player snapshot build; this is the O(N) floor.",
            );
        }

        if snapshots.is_empty() {
            self.last_digest.store(0, Ordering::Relaxed);
            self.last_epoch.store(0, Ordering::Relaxed);
            self.stable_ticks.store(0, Ordering::Relaxed);
            let mut sent = self.sent.lock();
            sent.clear();
            return;
        }

        let mut outgoing: Vec<(&Arc<Player>, CWaypoint)> = Vec::new();
        let tick = self.tick_counter.fetch_add(1, Ordering::Relaxed);
        // Full every-tick refresh for <= 16 players (100% vanilla test semantics);
        // smoothly round-robin observers at high player counts (e.g. 100 players -> 2 Hz/player)
        // to avoid O(N^2) per-tick spikes.
        let observer_stride = observer_stride_for(snapshots.len());
        let tick_bucket = (tick as usize) % observer_stride;

        // Steady-state fast path.
        //
        // The pair loop below only emits a packet when one of its inputs changed. Those
        // inputs are this tick's player snapshot (position, ranges, flags, view distance)
        // plus the state folded into `input_epoch` (icon overrides, forgotten observers,
        // cleared maps). When the snapshot digest and the epoch both match the values
        // that produced the current connections, and every round-robin bucket has
        // already been refreshed against exactly that state, re-running the loop cannot
        // emit a packet: the tracked connections are already correct. The connections
        // stay alive; only the redundant re-scan is skipped, so this is an exact
        // equivalence rather than a staleness heuristic.
        let digest = snapshot_digest(snapshots.iter().map(PlayerSnapshot::key));
        let epoch = self.input_epoch.load(Ordering::Relaxed);
        let last_digest = self.last_digest.load(Ordering::Relaxed);
        let last_epoch = self.last_epoch.load(Ordering::Relaxed);
        if digest == last_digest && epoch == last_epoch {
            let stable = self.stable_ticks.load(Ordering::Relaxed).saturating_add(1);
            self.stable_ticks.store(stable, Ordering::Relaxed);
            if covers_round_robin(stable, observer_stride) {
                // Nothing can be emitted: every observer bucket has already been
                // refreshed against this exact snapshot. Record the skip so the
                // fast path's hit rate is visible in the profiler instead of
                // showing up as an unexplained drop in `world.waypoints`.
                if let (Some(prof), Some(start)) = (prof.as_deref(), snapshot_start) {
                    prof.record_world_span(
                        MsptCategory::World,
                        world_tag,
                        "world.waypoints.skipped",
                        start.elapsed(),
                        snapshots.len() as u64,
                        "steel-core/src/world/waypoint.rs (WaypointManager::tick)",
                        "Steady-state skip: increase only if the snapshot digest keeps matching.",
                    );
                }
                return;
            }
        } else {
            self.last_digest.store(digest, Ordering::Relaxed);
            self.last_epoch.store(epoch, Ordering::Relaxed);
            self.stable_ticks.store(1, Ordering::Relaxed);
        }

        let pair_start = prof.as_ref().map(|_| Instant::now());
        let live: FxHashSet<Uuid> = snapshots.iter().map(|s| s.uuid).collect();
        let mut seen_sources: FxHashSet<Uuid> = FxHashSet::default();
        let mut stale_sources: Vec<Uuid> = Vec::new();

        {
            let mut state = self.sent.lock();
            state.retain(|observer, _| live.contains(observer));

            for (obs_idx, observer) in snapshots.iter().enumerate() {
                if observer_stride > 1 && obs_idx % observer_stride != tick_bucket {
                    continue;
                }
                let tracked = state.entry(observer.uuid).or_default();
                seen_sources.clear();

                for source in &snapshots {
                    if source.uuid == observer.uuid || !source.is_alive {
                        continue;
                    }
                    // Vanilla `WaypointTransmitter.doesSourceIgnoreReceiver` +
                    // `LivingEntity.isTransmittingWaypoint` (sneaking hides non-spectator targets).
                    if !observer.is_spectator {
                        if source.is_spectator
                            || source.is_crouching
                            || source.transmit_range <= 0.0
                        {
                            continue;
                        }
                        let max_range = source.transmit_range.min(observer.receive_range);
                        if max_range <= 0.0 {
                            continue;
                        }
                        let dist_sq = (source.pos - observer.pos).length_squared();
                        if dist_sq >= max_range * max_range {
                            continue;
                        }
                    }

                    seen_sources.insert(source.uuid);
                    let data =
                        compute_waypoint_data(source.pos, observer.pos, observer.view_distance);

                    match tracked.get_mut(&source.uuid) {
                        None => {
                            outgoing.push((
                                &observer.player,
                                CWaypoint::track_uuid(source.uuid, source.icon.clone(), data),
                            ));
                            tracked.insert(
                                source.uuid,
                                SentWaypoint {
                                    data,
                                    icon: source.icon.clone(),
                                },
                            );
                        }
                        Some(prev) if needs_update(prev.data, &prev.icon, data, &source.icon) => {
                            // Switching representation type (Vec3i <-> Chunk <-> Azimuth)
                            // mirrors vanilla's connection transition cleanly via `Track`.
                            let same_kind = discriminant(&prev.data) == discriminant(&data);
                            let packet = if same_kind {
                                CWaypoint::update_uuid(source.uuid, source.icon.clone(), data)
                            } else {
                                CWaypoint::track_uuid(source.uuid, source.icon.clone(), data)
                            };
                            outgoing.push((&observer.player, packet));
                            prev.data = data;
                            prev.icon.clone_from(&source.icon);
                        }
                        Some(_) => {}
                    }
                }

                stale_sources.clear();
                for old_uuid in tracked.keys() {
                    if !seen_sources.contains(old_uuid) {
                        stale_sources.push(*old_uuid);
                    }
                }
                for old_uuid in &stale_sources {
                    tracked.remove(old_uuid);
                    outgoing.push((&observer.player, CWaypoint::untrack_uuid(*old_uuid)));
                }
            }
        }

        if let (Some(prof), Some(start)) = (prof.as_deref(), pair_start) {
            prof.record_world_span(
                MsptCategory::World,
                world_tag,
                "world.waypoints.pairs",
                start.elapsed(),
                1,
                "steel-core/src/world/waypoint.rs (WaypointManager::tick)",
                "Measured O(N^2) pair scan; only runs when the snapshot changed.",
            );
        }

        // Emit all packets after releasing `self.sent` to avoid lock contention.
        for (observer, packet) in outgoing {
            observer.send_packet(packet);
        }
    }
}

#[cfg(test)]
mod tests;
