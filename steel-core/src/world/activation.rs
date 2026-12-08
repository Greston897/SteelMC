//! Smart player-proximity ticking, DAB, EAR, and predictive movement wake-up.
//!
//! Keeps chunks and entities near players — and along any moving player's
//! predicted trajectory — ticking at full vanilla 20 TPS, while smoothly
//! sleeping or throttling distant unattended entities and chunks.
//!
//! Scales cleanly from 1 player (<= 0.1 MSPT target in typical play) to 100+
//! players via an O(1) 32x32-block spatial grid and optional player-count
//! budget auto-scaling.

use std::cell::Cell;
use std::fmt;
use std::ptr;
use std::sync::{Arc, LazyLock};

use glam::DVec3;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use smallvec::SmallVec;
use steel_math::{DEG_TO_RAD_F64, fast_floor};
use steel_registry::entity_type::{EntityTypeRef, MobCategory};
use steel_registry::{
    REGISTRY, TaggedRegistryExt as _, vanilla_entities, vanilla_entity_type_tags::EntityTypeTag,
};
use steel_utils::ChunkPos;

use crate::config::PerformanceConfig;
use crate::entity::Entity;
use crate::player::Player;
use crate::world::PlayerMap;

/// Linear scan threshold before switching to the O(1) 32x32-block spatial grid.
const LINEAR_ANCHOR_THRESHOLD: usize = 8;
/// Spatial grid cell size shift (`1 << 5 = 32` blocks = `2 x 2` chunks).
const GRID_CELL_SHIFT: i32 = 5;
/// Squared horizontal displacement per tick above which a player is treated as teleporting.
const TELEPORT_DELTA_SQ: f64 = 256.0;
/// Squared horizontal speed (blocks/tick)^2 above which predictive movement wake-up activates.
const MOVING_SPEED_SQ_THRESHOLD: f64 = 0.0004;
/// Minimum lookahead distance (blocks) immediately projected when a player starts moving.
const MIN_MOVING_LOOKAHEAD_BLOCKS: f64 = 24.0;
/// Fresh entities get full vanilla ticks for their first second so spawning/tests settle cleanly.
const NEW_ENTITY_IMMUNITY_TICKS: i32 = 20;
/// Squared entity velocity above which a rapidly moving non-mob (minecart/boat) stays immune.
const MOVING_ENTITY_IMMUNITY_VEL_SQ: f64 = 0.06;
/// Squared velocity above which grounded mobs get impulse immunity (knockback/explosion/piston)
/// without letting normal strolling bypass EAR/DAB.
const MOB_IMPULSE_IMMUNITY_VEL_SQ: f64 = 0.25;
/// Look-direction chunk lead (in chunks) when a player is standing still and loading chunks.
const STATIONARY_LOOK_CHUNK_LEAD: f64 = 1.5;

thread_local! {
    static DAB_AI_SKIPPED: Cell<bool> = const { Cell::new(false) };
}

/// RAII guard enabling DAB heavy-AI throttling for the current entity tick on this thread.
pub(crate) struct DabAiSkipGuard {
    previous: bool,
}

impl DabAiSkipGuard {
    /// Marks the current thread as executing a DAB AI-throttled entity tick.
    #[inline]
    pub(crate) fn enter() -> Self {
        let previous = DAB_AI_SKIPPED.with(|flag| {
            let prev = flag.get();
            flag.set(true);
            prev
        });
        Self { previous }
    }
}

impl Drop for DabAiSkipGuard {
    #[inline]
    fn drop(&mut self) {
        let previous = self.previous;
        DAB_AI_SKIPPED.with(|flag| flag.set(previous));
    }
}

/// Returns whether the currently ticking mob on this thread should skip heavy AI steps (DAB).
#[inline]
#[must_use]
pub(crate) fn is_dab_ai_skipped() -> bool {
    DAB_AI_SKIPPED.with(Cell::get)
}

/// Per-entity activation outcome for the current tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntityTickDecision {
    /// Run a full vanilla tick (inside immediate radius, predictive corridor, or immune).
    Full,
    /// Run movement/physics normally, but throttle heavy mob AI (`mob_server_ai_step`) via DAB.
    DabAiSkipped,
    /// Skip this entity on this tick (distant unattended entity sleeping under EAR).
    InactiveSkip,
    /// Tick every 2 ticks (medium distance).
    Throttled2,
    /// Tick every 4 ticks (far distance).
    Throttled4,
    /// Tick every 8 ticks (very far distance).
    Throttled8,
}

#[derive(Clone, Copy, Debug)]
struct PlayerMotionSample {
    last_pos: DVec3,
    smoothed_vel_xz: (f64, f64),
    seen_tick: u64,
}

/// Tracks per-player smoothed velocity across ticks to drive predictive wake-up.
#[derive(Debug, Default)]
pub(crate) struct PlayerMotionTracker {
    samples: FxHashMap<i32, PlayerMotionSample>,
}

impl PlayerMotionTracker {
    /// Creates an empty motion tracker.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            samples: FxHashMap::with_capacity_and_hasher(16, FxBuildHasher),
        }
    }

    /// Rebuilds the lock-free [`WorldActivationSnapshot`] for this tick from live players.
    pub(crate) fn build_snapshot(
        &mut self,
        players: &PlayerMap,
        config: PerformanceConfig,
        tick_count: u64,
        adaptive_scale: f32,
    ) -> WorldActivationSnapshot {
        if !config.smart_ticking || players.is_empty() {
            if !self.samples.is_empty() {
                self.samples.clear();
            }
            return WorldActivationSnapshot::bypass();
        }

        let player_count = players.len();
        let mut anchors = Vec::with_capacity(player_count.max(4));
        let mut player_handles = Vec::with_capacity(player_count.max(4));
        let raw_max_pred = f64::from(config.predictive_max_distance);
        let max_pred_dist = if config.auto_scale_for_player_count && player_count >= 50 {
            raw_max_pred.min(28.0)
        } else {
            raw_max_pred
        };
        // Reduce predictive lookahead under load
        let lookahead_ticks = f64::from(config.predictive_lookahead_ticks) * adaptive_scale as f64;

        players.iter_players(|_, player| {
            let entity_id = player.id();
            let pos = player.position();
            let (yaw_deg, _) = player.rotation();
            let is_spectator = player.is_spectator();
            let mut anchor = self.sample_player(
                entity_id,
                pos,
                yaw_deg,
                tick_count,
                lookahead_ticks,
                max_pred_dist,
            );
            anchor.is_spectator = is_spectator;
            anchors.push(anchor);
            player_handles.push(Arc::clone(player));
            true
        });

        self.samples
            .retain(|_, sample| sample.seen_tick == tick_count);

        WorldActivationSnapshot::from_anchors_and_players(anchors, player_handles, config, adaptive_scale)
    }

    fn sample_player(
        &mut self,
        entity_id: i32,
        pos: DVec3,
        yaw_deg: f32,
        tick_count: u64,
        lookahead_ticks: f64,
        max_pred_dist: f64,
    ) -> PlayerAnchor {
        let smoothed_vel_xz = if let Some(prev) = self.samples.get_mut(&entity_id) {
            let dx = pos.x - prev.last_pos.x;
            let dz = pos.z - prev.last_pos.z;
            let delta_sq = dx * dx + dz * dz;
            let next_vel = if delta_sq > TELEPORT_DELTA_SQ {
                (0.0, 0.0)
            } else {
                (
                    prev.smoothed_vel_xz.0 * 0.5 + dx * 0.5,
                    prev.smoothed_vel_xz.1 * 0.5 + dz * 0.5,
                )
            };
            prev.last_pos = pos;
            prev.smoothed_vel_xz = next_vel;
            prev.seen_tick = tick_count;
            next_vel
        } else {
            self.samples.insert(
                entity_id,
                PlayerMotionSample {
                    last_pos: pos,
                    smoothed_vel_xz: (0.0, 0.0),
                    seen_tick: tick_count,
                },
            );
            (0.0, 0.0)
        };

        let speed_sq =
            smoothed_vel_xz.0 * smoothed_vel_xz.0 + smoothed_vel_xz.1 * smoothed_vel_xz.1;
        let (is_moving, pred_x, pred_z, chunk_lead_xz) =
            if speed_sq > MOVING_SPEED_SQ_THRESHOLD && max_pred_dist > 0.0 && lookahead_ticks > 0.0
            {
                let speed = speed_sq.sqrt();
                let dir_x = smoothed_vel_xz.0 / speed;
                let dir_z = smoothed_vel_xz.1 / speed;
                let min_look = MIN_MOVING_LOOKAHEAD_BLOCKS.min(max_pred_dist);
                let lookahead = (speed * lookahead_ticks).clamp(min_look, max_pred_dist);
                let lead_chunks = (lookahead / 16.0).clamp(1.0, 3.0);
                (
                    true,
                    pos.x + dir_x * lookahead,
                    pos.z + dir_z * lookahead,
                    (dir_x * lead_chunks, dir_z * lead_chunks),
                )
            } else {
                let yaw_rad = f64::from(yaw_deg) * DEG_TO_RAD_F64;
                let look_x = -yaw_rad.sin() * STATIONARY_LOOK_CHUNK_LEAD;
                let look_z = yaw_rad.cos() * STATIONARY_LOOK_CHUNK_LEAD;
                (false, pos.x, pos.z, (look_x, look_z))
            };

        PlayerAnchor {
            entity_id,
            x: pos.x,
            y: pos.y,
            z: pos.z,
            pred_x,
            pred_z,
            is_moving,
            is_spectator: false,
            chunk_lead_xz,
        }
    }
}

/// Snapshot of a single player's live position and predictive movement segment.
#[derive(Clone, Copy, Debug)]
struct PlayerAnchor {
    entity_id: i32,
    x: f64,
    y: f64,
    z: f64,
    pred_x: f64,
    pred_z: f64,
    is_moving: bool,
    is_spectator: bool,
    chunk_lead_xz: (f64, f64),
}

impl PlayerAnchor {
    #[inline]
    fn segment_dist_sq(self, x: f64, z: f64) -> f64 {
        point_to_segment_dist_sq(x, z, self.x, self.z, self.pred_x, self.pred_z)
    }
}

/// Effective activation thresholds after optional high-player-count auto-scaling.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EffectiveParams {
    pub(crate) animals_sq: f64,
    pub(crate) monsters_sq: f64,
    pub(crate) raiders_sq: f64,
    pub(crate) misc_sq: f64,
    pub(crate) inactive_interval: u64,
    pub(crate) dab_start_sq: f64,
    pub(crate) dab_max_freq: u64,
    pub(crate) corridor_radius_sq: f64,
    pub(crate) sleeping_chunk_skip_sq: f64,
    pub(crate) sleeping_chunk_corridor_sq: f64,
    pub(crate) active_chunk_radius_blocks_sq: f64,
    pub(crate) active_chunk_corridor_radius_sq: f64,
    pub(crate) distant_chunk_interval: u64,
    pub(crate) max_influence_radius: f64,
    /// Adaptive scale factor from MSPT-based overload guard (1.0 = normal, <1.0 = reduced under load)
    pub(crate) adaptive_scale: f32,
}

impl EffectiveParams {
    fn from_config(config: PerformanceConfig, player_count: usize) -> Self {
        Self::from_config_with_adaptive(config, player_count, 1.0)
    }

    /// Creates EffectiveParams with adaptive MSPT-based scaling.
    fn from_config_with_adaptive(config: PerformanceConfig, player_count: usize, adaptive_scale: f32) -> Self {
        let scale = if config.auto_scale_for_player_count && player_count > 16 {
            let excess = (player_count - 16).min(64) as f64;
            1.0 - 0.45 * (excess / 64.0)
        } else {
            1.0
        };

        // Combine player-count scaling with adaptive MSPT scaling
        let combined_scale = (scale * adaptive_scale as f64).max(0.25); // Floor at 25% to prevent total freeze

        let scale_range = |base: u16, floor: f64| -> f64 {
            let base_f = f64::from(base);
            if base_f <= floor {
                base_f
            } else {
                (base_f * combined_scale).max(floor)
            }
        };

        let animals = scale_range(config.activation_range_animals, 8.0);
        let monsters = scale_range(config.activation_range_monsters, 12.0);
        let raiders = scale_range(config.activation_range_raiders, 20.0);
        let misc = scale_range(config.activation_range_misc, 6.0);
        let max_entity_range = animals.max(monsters).max(raiders).max(misc);

        let dab_start = scale_range(config.dab_start_distance, 5.0);
        let dab_max_freq = if config.auto_scale_for_player_count && player_count > 16 {
            let bonus = ((player_count - 16) / 8) as u64;
            let base_freq = u64::from(config.dab_max_tick_freq).saturating_add(bonus).clamp(1, 16);
            // Increase DAB frequency under load (more aggressive throttling)
            ((base_freq as f32 / adaptive_scale) as u64).clamp(1, 32)
        } else {
            let base_freq = u64::from(config.dab_max_tick_freq).max(1);
            ((base_freq as f32 / adaptive_scale) as u64).clamp(1, 32)
        };

        let inactive_base = u64::from(config.inactive_entity_tick_interval).max(1);
        let inactive_interval = if config.auto_scale_for_player_count && player_count >= 50 {
            (inactive_base.saturating_mul(2)).min(80)
        } else {
            inactive_base
        };
        // Increase inactive interval under load (less frequent wakeups)
        let inactive_interval = ((inactive_interval as f32 / adaptive_scale) as u64).max(1).min(200);

        let auto_scale = config.auto_scale_for_player_count;
        let active_chunk_radius_blocks = if auto_scale && player_count >= 50 {
            (f64::from(config.active_chunk_tick_radius.min(1)) * 16.0).max(12.0)
        } else if auto_scale && player_count >= 25 {
            (f64::from(config.active_chunk_tick_radius.min(2)) * 16.0 + 4.0).max(12.0)
        } else {
            (f64::from(config.active_chunk_tick_radius) * 16.0 + 4.0).max(12.0)
        };
        // Reduce active chunk radius under load
        let active_chunk_radius_blocks = (active_chunk_radius_blocks * adaptive_scale as f64).max(8.0);

        let distant_chunk_interval = if config.distant_chunk_tick_interval == 0 {
            0
        } else if config.auto_scale_for_player_count && player_count >= 50 {
            u64::from(config.distant_chunk_tick_interval).max(8)
        } else {
            u64::from(config.distant_chunk_tick_interval)
        };
        // Increase distant chunk interval under load
        let distant_chunk_interval = if distant_chunk_interval > 0 {
            ((distant_chunk_interval as f32 / adaptive_scale) as u64).max(1).min(40)
        } else {
            0
        };

        let corridor_radius = f64::from(config.predictive_corridor_radius);
        let active_chunk_corridor_radius = if auto_scale && player_count >= 50 {
            corridor_radius.max(18.0)
        } else {
            corridor_radius.max(32.0)
        };
        // Reduce predictive corridor under load
        let active_chunk_corridor_radius = (active_chunk_corridor_radius * adaptive_scale as f64).max(16.0);

        // Half-chunk diagonal is sqrt(8^2 + 8^2) = 11.314 < 12.0 blocks, so any entity
        // inside a chunk whose center exceeds `radius + 12.0` is mathematically guaranteed
        // to be outside `radius` of every player anchor and predictive corridor.
        let sleeping_chunk_skip = max_entity_range.max(dab_start) + 12.0;
        let sleeping_chunk_corridor = corridor_radius + 12.0;
        let max_influence_radius = max_entity_range
            .max(active_chunk_radius_blocks)
            .max(active_chunk_corridor_radius)
            .max(sleeping_chunk_skip)
            .max(sleeping_chunk_corridor)
            + 16.0;

        Self {
            animals_sq: animals * animals,
            monsters_sq: monsters * monsters,
            raiders_sq: raiders * raiders,
            misc_sq: misc * misc,
            inactive_interval,
            dab_start_sq: dab_start * dab_start,
            dab_max_freq,
            corridor_radius_sq: corridor_radius * corridor_radius,
            sleeping_chunk_skip_sq: sleeping_chunk_skip * sleeping_chunk_skip,
            sleeping_chunk_corridor_sq: sleeping_chunk_corridor * sleeping_chunk_corridor,
            active_chunk_radius_blocks_sq: active_chunk_radius_blocks * active_chunk_radius_blocks,
            active_chunk_corridor_radius_sq: active_chunk_corridor_radius
                * active_chunk_corridor_radius,
            distant_chunk_interval,
            max_influence_radius,
            adaptive_scale,
        }
    }
}

/// 32x32-block spatial grid mapping grid cells to indices into `WorldActivationSnapshot::anchors`.
type ActivationSpatialGrid = FxHashMap<(i32, i32), SmallVec<[u16; 4]>>;

/// Lock-free per-tick snapshot of player proximity and predictive wake-up corridors.
pub(crate) struct WorldActivationSnapshot {
    enabled: bool,
    anchors: Vec<PlayerAnchor>,
    /// Live player handles parallel to `anchors` when built from a `PlayerMap`.
    players: Vec<Arc<Player>>,
    /// Populated only when `anchors.len() > LINEAR_ANCHOR_THRESHOLD` (O(1) lookup for 100 players).
    grid: Option<ActivationSpatialGrid>,
    params: EffectiveParams,
}

impl fmt::Debug for WorldActivationSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldActivationSnapshot")
            .field("enabled", &self.enabled)
            .field("anchors", &self.anchors)
            .field("player_handles", &self.players.len())
            .field("has_grid", &self.grid.is_some())
            .field("params", &self.params)
            .finish()
    }
}

impl WorldActivationSnapshot {
    /// Returns an inactive snapshot that keeps 100% vanilla ticking behavior.
    #[must_use]
    pub(crate) fn bypass() -> Self {
        Self {
            enabled: false,
            anchors: Vec::new(),
            players: Vec::new(),
            grid: None,
            params: EffectiveParams::from_config(PerformanceConfig::vanilla(), 0),
        }
    }

    #[cfg(test)]
    fn from_anchors(anchors: Vec<PlayerAnchor>, config: PerformanceConfig) -> Self {
        Self::from_anchors_and_players(anchors, Vec::new(), config)
    }

    fn from_anchors_and_players(
        anchors: Vec<PlayerAnchor>,
        players: Vec<Arc<Player>>,
        config: PerformanceConfig,
        adaptive_scale: f32,
    ) -> Self {
        if !config.smart_ticking || anchors.is_empty() {
            return Self::bypass();
        }
        let params = EffectiveParams::from_config_with_adaptive(config, anchors.len(), adaptive_scale);
        let grid = if anchors.len() > LINEAR_ANCHOR_THRESHOLD {
            Some(Self::build_grid(&anchors, params.max_influence_radius))
        } else {
            None
        };
        Self {
            enabled: true,
            anchors,
            players,
            grid,
            params,
        }
    }

    fn build_grid(anchors: &[PlayerAnchor], influence_radius: f64) -> ActivationSpatialGrid {
        let mut grid: ActivationSpatialGrid =
            FxHashMap::with_capacity_and_hasher(anchors.len() * 12, FxBuildHasher);
        for (idx, anchor) in anchors.iter().enumerate() {
            let Ok(anchor_idx) = u16::try_from(idx) else {
                break;
            };
            let min_x = anchor.x.min(anchor.pred_x) - influence_radius;
            let max_x = anchor.x.max(anchor.pred_x) + influence_radius;
            let min_z = anchor.z.min(anchor.pred_z) - influence_radius;
            let max_z = anchor.z.max(anchor.pred_z) + influence_radius;
            let cx0 = fast_floor(min_x) >> GRID_CELL_SHIFT;
            let cx1 = fast_floor(max_x) >> GRID_CELL_SHIFT;
            let cz0 = fast_floor(min_z) >> GRID_CELL_SHIFT;
            let cz1 = fast_floor(max_z) >> GRID_CELL_SHIFT;
            for cx in cx0..=cx1 {
                for cz in cz0..=cz1 {
                    // Each anchor visits every grid coordinate exactly once, so
                    // this index cannot already be in the bucket. Avoid scanning
                    // the bucket as player counts grow.
                    grid.entry((cx, cz)).or_default().push(anchor_idx);
                }
            }
        }
        grid
    }

    /// Returns whether proximity activation is active on this tick.
    #[inline]
    #[must_use]
    pub(crate) const fn is_active(&self) -> bool {
        self.enabled && !self.anchors.is_empty()
    }

    /// Returns the effective activation parameters for this snapshot.
    #[inline]
    #[must_use]
    pub(crate) const fn params(&self) -> EffectiveParams {
        self.params
    }

    /// Returns the number of player anchors captured in this snapshot.
    #[inline]
    #[must_use]
    pub(crate) const fn player_count(&self) -> usize {
        self.anchors.len()
    }

    /// Returns whether live `Arc<Player>` handles are attached to every anchor.
    #[inline]
    #[must_use]
    pub(crate) const fn has_player_handles(&self) -> bool {
        self.players.len() == self.anchors.len()
    }

    /// Computes exact 3D squared distance to the nearest non-spectator player using the O(1) grid.
    #[must_use]
    pub(crate) fn nearest_non_spectator_dist_sq_3d(&self, pos: DVec3) -> Option<f64> {
        if let Some(grid) = &self.grid {
            let gx = fast_floor(pos.x) >> GRID_CELL_SHIFT;
            let gz = fast_floor(pos.z) >> GRID_CELL_SHIFT;
            if let Some(indices) = grid.get(&(gx, gz)) {
                let mut best = f64::INFINITY;
                for &idx in indices {
                    let anchor = &self.anchors[usize::from(idx)];
                    if anchor.is_spectator {
                        continue;
                    }
                    let dx = pos.x - anchor.x;
                    let dy = pos.y - anchor.y;
                    let dz = pos.z - anchor.z;
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if d2 < best {
                        best = d2;
                    }
                }
                let safe_radius = self.params.max_influence_radius;
                if best <= safe_radius * safe_radius {
                    return Some(best);
                }
            }
        }

        let mut nearest: Option<f64> = None;
        for anchor in &self.anchors {
            if anchor.is_spectator {
                continue;
            }
            let dx = pos.x - anchor.x;
            let dy = pos.y - anchor.y;
            let dz = pos.z - anchor.z;
            let d2 = dx * dx + dy * dy + dz * dz;
            if nearest.is_none_or(|cur| d2 < cur) {
                nearest = Some(d2);
            }
        }
        nearest
    }

    /// Finds the nearest player matching `predicate` within `max_distance` using the O(1) grid.
    ///
    /// Caller must verify [`Self::has_player_handles`] before relying on this result.
    pub(crate) fn nearest_player_matching(
        &self,
        pos: DVec3,
        max_distance: f64,
        predicate: &mut impl FnMut(&Player) -> bool,
    ) -> Option<Arc<Player>> {
        let max_dist_sq = max_distance * max_distance;
        let mut best: Option<(Arc<Player>, f64)> = None;
        if max_distance >= 0.0
            && max_distance <= self.params.max_influence_radius
            && let Some(grid) = &self.grid
        {
            let gx = fast_floor(pos.x) >> GRID_CELL_SHIFT;
            let gz = fast_floor(pos.z) >> GRID_CELL_SHIFT;
            let indices = grid.get(&(gx, gz))?;
            for &idx in indices {
                let i = usize::from(idx);
                check_player_anchor(
                    &self.anchors[i],
                    &self.players[i],
                    pos,
                    max_distance,
                    max_dist_sq,
                    &mut best,
                    predicate,
                );
            }
            return best.map(|(player, _)| player);
        }

        for (anchor, player) in self.anchors.iter().zip(&self.players) {
            check_player_anchor(
                anchor,
                player,
                pos,
                max_distance,
                max_dist_sq,
                &mut best,
                predicate,
            );
        }
        best.map(|(player, _)| player)
    }

    /// Returns the predictive chunk lead `(lead_chunks_x, lead_chunks_z)` for a player.
    #[must_use]
    pub(crate) fn player_predictive_chunk_lead(&self, player_entity_id: i32) -> (f64, f64) {
        self.anchors
            .iter()
            .find(|anchor| anchor.entity_id == player_entity_id)
            .map_or((0.0, 0.0), |anchor| anchor.chunk_lead_xz)
    }

    /// Queries `(min_direct_dist_sq, min_moving_segment_dist_sq)` for point `(x, z)` in O(1).
    #[inline]
    pub(crate) fn query_distances(&self, x: f64, z: f64) -> (f64, f64) {
        let mut best_direct = f64::INFINITY;
        let mut best_moving_seg = f64::INFINITY;

        if let Some(grid) = &self.grid {
            let gx = fast_floor(x) >> GRID_CELL_SHIFT;
            let gz = fast_floor(z) >> GRID_CELL_SHIFT;
            let Some(indices) = grid.get(&(gx, gz)) else {
                return (best_direct, best_moving_seg);
            };
            for &idx in indices {
                let anchor = &self.anchors[usize::from(idx)];
                Self::accumulate_anchor(anchor, x, z, &mut best_direct, &mut best_moving_seg);
            }
        } else {
            for anchor in &self.anchors {
                Self::accumulate_anchor(anchor, x, z, &mut best_direct, &mut best_moving_seg);
            }
        }

        (best_direct, best_moving_seg)
    }

    #[inline]
    fn accumulate_anchor(
        anchor: &PlayerAnchor,
        x: f64,
        z: f64,
        best_direct: &mut f64,
        best_moving_seg: &mut f64,
    ) {
        let dx = x - anchor.x;
        let dz = z - anchor.z;
        let direct_sq = dx * dx + dz * dz;
        if direct_sq < *best_direct {
            *best_direct = direct_sq;
        }
        if anchor.is_moving {
            let seg_sq = anchor.segment_dist_sq(x, z);
            if seg_sq < *best_moving_seg {
                *best_moving_seg = seg_sq;
            }
        }
    }

    /// Returns whether a loaded chunk should run random ticks and precipitation this tick.
    ///
    /// Chunks near any player or inside a moving player's predictive corridor always
    /// tick at 100%; distant chunks are deterministically phase-staggered to avoid spikes.
    #[inline]
    #[must_use]
    pub(crate) fn should_tick_chunk_random(&self, chunk_pos: ChunkPos, tick_count: u64) -> bool {
        if !self.is_active() {
            return true;
        }
        let center_x = f64::from(chunk_pos.0.x * 16 + 8);
        let center_z = f64::from(chunk_pos.0.y * 16 + 8);
        let (direct_sq, moving_seg_sq) = self.query_distances(center_x, center_z);
        if direct_sq <= self.params.active_chunk_radius_blocks_sq
            || moving_seg_sq <= self.params.active_chunk_corridor_radius_sq
        {
            return true;
        }
        let interval = self.params.distant_chunk_interval;
        if interval == 0 {
            return false;
        }
        if interval == 1 {
            return true;
        }
        let phase = chunk_phase_hash(chunk_pos);
        tick_count.wrapping_add(phase).is_multiple_of(interval)
    }

    /// Fast lock-free pre-check for entities that were already EAR-sleeping on the previous tick.
    ///
    /// Returns `true` only when the entity's entire chunk is mathematically guaranteed to lie
    /// outside every activation radius and predictive wake-up corridor and this tick is not
    /// the entity's periodic housekeeping tick, avoiding `EntityBase` / `LivingEntityBase` locks.
    #[inline]
    #[must_use]
    pub(crate) fn can_skip_sleeping_entity_chunk(
        &self,
        chunk_pos: ChunkPos,
        entity_id: i32,
        tick_count: u64,
    ) -> bool {
        let phased_tick = tick_count.wrapping_add(u64::from(entity_id.cast_unsigned()));
        if phased_tick.is_multiple_of(self.params.inactive_interval) {
            return false;
        }
        let center_x = f64::from(chunk_pos.0.x * 16 + 8);
        let center_z = f64::from(chunk_pos.0.y * 16 + 8);
        let (direct_sq, moving_seg_sq) = self.query_distances(center_x, center_z);
        direct_sq > self.params.sleeping_chunk_skip_sq
            && moving_seg_sq > self.params.sleeping_chunk_corridor_sq
    }

    /// Computes the EAR/DAB/Predictive tick decision for an entity on `tick_count`.
    #[inline]
    #[must_use]
    pub(crate) fn entity_tick_decision(
        &self,
        entity: &dyn Entity,
        tick_count: u64,
    ) -> EntityTickDecision {
        if !self.is_active() {
            return EntityTickDecision::Full;
        }

        let entity_type = entity.entity_type();
        if entity_type == &vanilla_entities::PLAYER || is_always_active_entity_type(entity_type) {
            return EntityTickDecision::Full;
        }

        let (pos, on_ground, in_water, vel_sq, entity_tick_count) =
            entity.base().activation_snapshot();
        let (direct_sq, moving_seg_sq) = self.query_distances(pos.x, pos.z);

        // Fast path: inside immediate DAB-free radius or inside a moving player's
        // predictive wake-up corridor -> 100% full vanilla tick immediately.
        if direct_sq <= self.params.dab_start_sq || moving_seg_sq <= self.params.corridor_radius_sq
        {
            return EntityTickDecision::Full;
        }

        let range_sq = self.activation_range_sq(entity_type);
        let mob = entity.as_mob();
        let vel_immune = if mob.is_some() {
            vel_sq > MOB_IMPULSE_IMMUNITY_VEL_SQ
        } else {
            vel_sq > MOVING_ENTITY_IMMUNITY_VEL_SQ
        };

        // Optimization: Allow passive flying mobs (bees, parrots, bats) to sleep when far from players.
        // These mobs don't need complex AI - they can just hover/glide in place.
        // Check if entity is a passive flying mob that can safely sleep.
        let is_passive_flyer = mob.is_some_and(|m| {
            let cat = m.entity_type().mob_category;
            matches!(cat, MobCategory::Creature | MobCategory::Ambient | MobCategory::WaterCreature | MobCategory::WaterAmbient | MobCategory::Axolotls)
                && !on_ground
                && !in_water
        });

        // Dynamic gameplay immunities so player combat, falling, water, vehicles,
        // strong knockback impulses, and freshly spawned entities never appear frozen.
        // Ambient daylight fire and distant hurt ticks do not bypass DAB outside
        // `dab_start_distance`, while player-inflicted damage stays full 20 TPS.
        if (!on_ground && !is_passive_flyer)
            || in_water
            || vel_immune
            || entity.has_passengers()
            || entity.is_passenger()
            || entity_tick_count < NEW_ENTITY_IMMUNITY_TICKS
        {
            return EntityTickDecision::Full;
        }
        if let Some(living) = entity.as_living_entity() {
            if living.living_base().has_recent_player_hurt() {
                return EntityTickDecision::Full;
            }
            if (direct_sq <= range_sq || !entity.base().is_ear_sleeping())
                && living.is_dead_or_dying()
            {
                return EntityTickDecision::Full;
            }
        }

        let phased_tick = tick_count.wrapping_add(u64::from(entity.id().cast_unsigned()));

        if direct_sq > range_sq {
            let interval = self.params.inactive_interval;
            if phased_tick.is_multiple_of(interval) {
                // Periodic wakeup tick runs despawn & light housekeeping.
                return EntityTickDecision::DabAiSkipped;
            }
            return EntityTickDecision::InactiveSkip;
        }

        // Inside activation range but beyond `dab_start_distance`: smoothly throttle
        // heavy mob AI steps proportionally to squared distance (DAB). Pursuing mobs
        // cap their DAB divisor so pursuit stays responsive until entering `dab_start`.
        if let Some(mob) = mob
            && self.params.dab_max_freq > 1
        {
            let span = (range_sq - self.params.dab_start_sq).max(1.0);
            let frac = ((direct_sq - self.params.dab_start_sq) / span).clamp(0.0, 1.0);
            let max_freq = if mob.mob_base().has_target_hint() {
                self.params.dab_max_freq.min(6)
            } else {
                self.params.dab_max_freq
            };
            let freq = (1.0 + frac * ((max_freq - 1) as f64)).round() as u64;
            let freq = freq.clamp(1, max_freq);
            
            // OPTIMIZATION: Use tiered throttling for smoother distance scaling
            if freq > 1 && !phased_tick.is_multiple_of(freq) {
                if vel_sq <= 0.01 {
                    return EntityTickDecision::InactiveSkip;
                }
                // Map frequency to tiered decisions for better cache behavior
                match freq {
                    2 => EntityTickDecision::Throttled2,
                    3..=4 => EntityTickDecision::Throttled4,
                    _ => EntityTickDecision::Throttled8,
                }
            } else if freq == 1 {
                EntityTickDecision::Full
            } else {
                EntityTickDecision::DabAiSkipped
            }
        } else {
            EntityTickDecision::Full
        }
    }

    #[inline]
    pub(crate) fn activation_range_sq(&self, entity_type: EntityTypeRef) -> f64 {
        if RAIDER_ENTITY_TYPES.contains(&(ptr::from_ref(entity_type) as usize)) {
            return self.params.raiders_sq;
        }
        match entity_type.mob_category {
            MobCategory::Monster => self.params.monsters_sq,
            MobCategory::Creature
            | MobCategory::Ambient
            | MobCategory::Axolotls
            | MobCategory::UndergroundWaterCreature
            | MobCategory::WaterCreature
            | MobCategory::WaterAmbient => self.params.animals_sq,
            MobCategory::Misc => self.params.misc_sq,
        }
    }
}

/// Precomputed pointer set for `#minecraft:raiders` entity types.
static RAIDER_ENTITY_TYPES: LazyLock<FxHashSet<usize>> = LazyLock::new(|| {
    REGISTRY
        .entity_types
        .iter_tag(&EntityTypeTag::RAIDERS)
        .map(|entity_type| ptr::from_ref(entity_type) as usize)
        .collect()
});

/// Precomputed pointer set for always-active entity types (explicit bosses/hazards
/// plus `#minecraft:impact_projectiles`), avoiding repeated tag string hashing on
/// every entity snapshot tick.
static ALWAYS_ACTIVE_ENTITY_TYPES: LazyLock<FxHashSet<usize>> = LazyLock::new(|| {
    let mut active = FxHashSet::default();
    for entity_type in [
        &vanilla_entities::WITHER,
        &vanilla_entities::ENDER_DRAGON,
        &vanilla_entities::WARDEN,
        &vanilla_entities::ELDER_GUARDIAN,
        &vanilla_entities::TNT,
        &vanilla_entities::TNT_MINECART,
        &vanilla_entities::FALLING_BLOCK,
        &vanilla_entities::LIGHTNING_BOLT,
        &vanilla_entities::AREA_EFFECT_CLOUD,
        &vanilla_entities::EVOKER_FANGS,
        &vanilla_entities::ENDER_PEARL,
        &vanilla_entities::FISHING_BOBBER,
        &vanilla_entities::FIREWORK_ROCKET,
        &vanilla_entities::EYE_OF_ENDER,
        &vanilla_entities::EXPERIENCE_BOTTLE,
        &vanilla_entities::SHULKER_BULLET,
    ] {
        active.insert(ptr::from_ref(entity_type) as usize);
    }
    for entity_type in REGISTRY
        .entity_types
        .iter_tag(&EntityTypeTag::IMPACT_PROJECTILES)
    {
        active.insert(ptr::from_ref(entity_type) as usize);
    }
    active
});

/// Tests one player anchor against `(pos, max_distance, predicate)` and updates `best`.
#[inline]
fn check_player_anchor(
    anchor: &PlayerAnchor,
    player: &Arc<Player>,
    pos: DVec3,
    max_distance: f64,
    max_dist_sq: f64,
    best: &mut Option<(Arc<Player>, f64)>,
    predicate: &mut impl FnMut(&Player) -> bool,
) {
    let dx = pos.x - anchor.x;
    let dy = pos.y - anchor.y;
    let dz = pos.z - anchor.z;
    let d2 = dx * dx + dy * dy + dz * dz;
    if max_distance >= 0.0 && d2 >= max_dist_sq {
        return;
    }
    if best.as_ref().is_some_and(|(_, cur)| d2 >= *cur) {
        return;
    }
    if predicate(player) {
        *best = Some((Arc::clone(player), d2));
    }
}

/// Entity types that must always tick at full 20 TPS regardless of distance.
#[inline]
fn is_always_active_entity_type(entity_type: EntityTypeRef) -> bool {
    ALWAYS_ACTIVE_ENTITY_TYPES.contains(&(ptr::from_ref(entity_type) as usize))
}

/// Squared 2D Euclidean distance from point `(px, pz)` to line segment `(ax, az) -> (bx, bz)`.
#[inline]
fn point_to_segment_dist_sq(px: f64, pz: f64, ax: f64, az: f64, bx: f64, bz: f64) -> f64 {
    let abx = bx - ax;
    let abz = bz - az;
    let apx = px - ax;
    let apz = pz - az;
    let ab_len_sq = abx * abx + abz * abz;
    if ab_len_sq <= 1.0e-9 {
        return apx * apx + apz * apz;
    }
    let t = ((apx * abx + apz * abz) / ab_len_sq).clamp(0.0, 1.0);
    let cx = ax + abx * t;
    let cz = az + abz * t;
    let dx = px - cx;
    let dz = pz - cz;
    dx * dx + dz * dz
}

/// Deterministic chunk hash used to phase-stagger distant chunk ticks evenly across ticks.
#[inline]
const fn chunk_phase_hash(pos: ChunkPos) -> u64 {
    let x = pos.0.x.cast_unsigned() as u64;
    let z = pos.0.y.cast_unsigned() as u64;
    x.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(z.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        >> 32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predictive_corridor_wakes_distant_chunk_and_point_when_player_starts_moving() {
        let mut tracker = PlayerMotionTracker::new();
        let cfg = PerformanceConfig::default();

        // Tick 1: player standing at (0, 64, 0)
        let anchor_still = tracker.sample_player(
            1,
            DVec3::new(0.0, 64.0, 0.0),
            0.0,
            1,
            f64::from(cfg.predictive_lookahead_ticks),
            f64::from(cfg.predictive_max_distance),
        );
        assert!(!anchor_still.is_moving);
        let snap_still = WorldActivationSnapshot::from_anchors(vec![anchor_still], cfg);
        // Chunk (6, 0) is ~104 blocks east (> active_chunk_tick_radius = 1 chunk = 28 blocks)
        let ahead_chunk = ChunkPos::new(6, 0);
        // With default distant_chunk_tick_interval=0, unattended distant chunks pause completely.
        let active_count_still = (0..4)
            .filter(|&t| snap_still.should_tick_chunk_random(ahead_chunk, t))
            .count();
        assert_eq!(active_count_still, 0);

        // With distant_chunk_tick_interval=4, distant chunks tick on staggered 1-in-4 ticks.
        let staggered_cfg = PerformanceConfig {
            distant_chunk_tick_interval: 4,
            ..cfg
        };
        let snap_staggered =
            WorldActivationSnapshot::from_anchors(vec![anchor_still], staggered_cfg);
        let active_count_staggered = (0..4)
            .filter(|&t| snap_staggered.should_tick_chunk_random(ahead_chunk, t))
            .count();
        assert_eq!(active_count_staggered, 1);

        // Tick 2-4: player starts sprinting east (+0.5 blocks/tick on +X)
        let mut anchor_moving = anchor_still;
        for step in 1..=6u64 {
            anchor_moving = tracker.sample_player(
                1,
                DVec3::new(step as f64 * 0.5, 64.0, 0.0),
                -90.0,
                1 + step,
                f64::from(cfg.predictive_lookahead_ticks),
                f64::from(cfg.predictive_max_distance),
            );
        }
        assert!(anchor_moving.is_moving);
        assert!(anchor_moving.pred_x > 10.0);
        assert!(anchor_moving.chunk_lead_xz.0 > 0.5);

        // Target 45 blocks ahead is inside the predictive corridor -> wakes immediately.
        let snap_moving = WorldActivationSnapshot::from_anchors(vec![anchor_moving], cfg);
        let (_direct_sq, seg_sq) = snap_moving.query_distances(20.0, 0.0);
        assert!(seg_sq <= snap_moving.params.corridor_radius_sq);
        // Chunk at (3, 0) (~56 blocks) and (4, 0) (~72 blocks) wake up every tick ahead of movement.
        for t in 0..4 {
            assert!(snap_moving.should_tick_chunk_random(ChunkPos::new(4, 0), t));
        }
    }

    #[test]
    fn hundred_player_spatial_grid_matches_linear_scan() {
        let cfg = PerformanceConfig::default();
        let mut anchors = Vec::with_capacity(100);
        for i in 0..100i32 {
            let gx = (i % 10) * 160;
            let gz = (i / 10) * 160;
            anchors.push(PlayerAnchor {
                entity_id: i + 1,
                x: f64::from(gx),
                y: 65.0,
                z: f64::from(gz),
                pred_x: f64::from(gx) + 32.0,
                pred_z: f64::from(gz),
                is_moving: i % 2 == 0,
                is_spectator: false,
                chunk_lead_xz: (2.0, 0.0),
            });
        }
        let snap = WorldActivationSnapshot::from_anchors(anchors.clone(), cfg);
        assert!(snap.grid.is_some());

        // Points near player 42 (moving east) and far away from all players.
        let p42 = &anchors[42];
        let (d_near, seg_near) = snap.query_distances(p42.x + 28.0, p42.z + 3.0);
        assert!((d_near - (28.0 * 28.0 + 9.0)).abs() < 1e-6);
        assert!((seg_near - 9.0).abs() < 1e-6);

        let d3 = snap
            .nearest_non_spectator_dist_sq_3d(DVec3::new(p42.x + 3.0, 69.0, p42.z + 4.0))
            .expect("should find nearest player in 3D");
        assert!((d3 - (9.0 + 16.0 + 16.0)).abs() < 1e-6);

        let (d_far, seg_far) = snap.query_distances(10_000.0, 10_000.0);
        assert!(d_far.is_infinite());
        assert!(seg_far.is_infinite());
    }

    #[test]
    fn auto_scale_tightens_radii_for_100_players_while_keeping_predictive_corridor() {
        let cfg = PerformanceConfig::default();
        let p1 = EffectiveParams::from_config(cfg, 1);
        let p100 = EffectiveParams::from_config(cfg, 100);

        assert!(p100.monsters_sq < p1.monsters_sq);
        assert!(p100.animals_sq < p1.animals_sq);
        assert!(p100.active_chunk_radius_blocks_sq < p1.active_chunk_radius_blocks_sq);
        assert!(p100.inactive_interval >= p1.inactive_interval);
        // Predictive wake-up corridor remains full width so moving players never see stalls.
        assert!((p100.corridor_radius_sq - p1.corridor_radius_sq).abs() < f64::EPSILON);
    }

    #[test]
    fn dab_ai_skip_guard_restores_nested_state() {
        assert!(!is_dab_ai_skipped());
        {
            let _outer = DabAiSkipGuard::enter();
            assert!(is_dab_ai_skipped());
            {
                let _inner = DabAiSkipGuard::enter();
                assert!(is_dab_ai_skipped());
            }
            assert!(is_dab_ai_skipped());
        }
        assert!(!is_dab_ai_skipped());
    }

    #[test]
    fn sleeping_chunk_fast_path_wakes_on_predictive_corridor_and_housekeeping_tick() {
        let cfg = PerformanceConfig::default();
        let stationary = PlayerAnchor {
            entity_id: 1,
            x: 0.0,
            y: 65.0,
            z: 8.0,
            pred_x: 0.0,
            pred_z: 8.0,
            is_moving: false,
            is_spectator: false,
            chunk_lead_xz: (0.0, 0.0),
        };
        let snap_still = WorldActivationSnapshot::from_anchors(vec![stationary], cfg);
        let interval = snap_still.params.inactive_interval;

        // Nearby chunk (center x=24, dist=24 <= max_range+12=40) must never skip.
        assert!(!snap_still.can_skip_sleeping_entity_chunk(ChunkPos::new(1, 0), 7, 1));
        // Distant chunk (center x=56, dist=56 > 40) skips on non-housekeeping ticks.
        assert!(snap_still.can_skip_sleeping_entity_chunk(ChunkPos::new(3, 0), 7, 1));
        // On the entity's periodic housekeeping tick, it must wake to run despawn checks.
        let wake_tick = interval - 7;
        assert!(!snap_still.can_skip_sleeping_entity_chunk(ChunkPos::new(3, 0), 7, wake_tick));

        // Once the player starts moving east toward chunk (3, 0), the predictive corridor
        // immediately disables the sleeping skip so mobs warm up before arrival.
        let moving = PlayerAnchor {
            pred_x: 42.0,
            is_moving: true,
            chunk_lead_xz: (2.6, 0.0),
            ..stationary
        };
        let snap_moving = WorldActivationSnapshot::from_anchors(vec![moving], cfg);
        assert!(!snap_moving.can_skip_sleeping_entity_chunk(ChunkPos::new(3, 0), 7, 1));
    }
}
