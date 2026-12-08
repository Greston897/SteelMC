//! Entity tracking system for managing which players can see which entities.
//!
//! Keeps the vanilla visibility predicate in block space. Vanilla stores an
//! entity tracking range as client chunks, multiplies it by 16, caps it by the
//! player's view distance, and then checks horizontal squared distance.

use std::mem;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::Instant;

use glam::DVec3;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use steel_protocol::packets::game::CBossEvent;
use steel_protocol::packets::game::{
    AttributeSnapshot, CAddEntity, CRemoveEntities, CSetEntityData, CSetEntityLink,
    CSetEntityMotion, CSetEquipment, CSetPassengers, CUpdateAttributes, EquipmentSlotItem,
    to_angle_byte,
};
use steel_registry::entity_data::DataValue;
use steel_registry::{RegistryEntry, vanilla_entities};
use steel_utils::ChunkPos;
use steel_utils::locks::{SyncMutex, SyncRwLock};
use uuid::Uuid;

use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::entity::entities::mobs::bosses::WitherBossEntity;
use crate::entity::leash::Leashable;
use crate::entity::{
    Entity, EntityMovementSyncPacket, MobEffectSyncPacket, ServerEntityMovementSyncState,
    ServerEntityMovementSyncUpdate, SharedEntity, WeakEntity,
};
use crate::player::Player;
use crate::server::mspt_profiler::{MsptCategory, MsptProfiler};

const BLOCKS_PER_CHUNK: f64 = 16.0;

/// World-level entity tracker.
pub struct EntityTracker {
    /// Maps entity ID to its tracking data.
    entities: scc::HashMap<i32, TrackedEntity>,
    /// Compact index of `(entity_id, ear_sleeping)` for fast active-only scans without
    /// traversing sparse `scc::HashMap` buckets every tick.
    tracked_index: SyncMutex<Vec<(i32, Arc<AtomicBool>)>>,
    /// Reusable per-tick outbound batch buffers to avoid repeated heap churn.
    scratch: SyncMutex<SendChangesScratch>,
    /// Tick counter used to periodically sweep sleeping weak handles for dead entities.
    sweep_counter: AtomicU32,
}

#[derive(Default)]
struct SendChangesScratch {
    active_ids: Vec<i32>,
    dead_entities: Vec<i32>,
    entities_to_refresh: Vec<i32>,
    passenger_packets_to_send: Vec<(i32, CSetPassengers)>,
    packets_to_broadcast: Vec<(i32, EntityMovementSyncPacket)>,
    self_movement_packets: Vec<(i32, EntityMovementSyncPacket)>,
    entity_data_to_broadcast: Vec<(i32, Vec<DataValue>)>,
    attributes_to_broadcast: Vec<(i32, Vec<AttributeSnapshot>)>,
    mob_effect_packets_to_send: Vec<(i32, MobEffectSyncPacket)>,
    equipment_to_broadcast: Vec<(i32, Vec<EquipmentSlotItem>)>,
    entity_links_to_broadcast: Vec<(i32, CSetEntityLink)>,
}

impl SendChangesScratch {
    fn with_initial_capacities() -> Self {
        Self {
            active_ids: Vec::with_capacity(16),
            dead_entities: Vec::with_capacity(8),
            entities_to_refresh: Vec::with_capacity(8),
            passenger_packets_to_send: Vec::with_capacity(8),
            packets_to_broadcast: Vec::with_capacity(16),
            self_movement_packets: Vec::with_capacity(8),
            entity_data_to_broadcast: Vec::with_capacity(16),
            attributes_to_broadcast: Vec::with_capacity(8),
            mob_effect_packets_to_send: Vec::with_capacity(8),
            equipment_to_broadcast: Vec::with_capacity(8),
            entity_links_to_broadcast: Vec::with_capacity(8),
        }
    }

    fn clear(&mut self) {
        self.active_ids.clear();
        self.dead_entities.clear();
        self.entities_to_refresh.clear();
        self.passenger_packets_to_send.clear();
        self.packets_to_broadcast.clear();
        self.self_movement_packets.clear();
        self.entity_data_to_broadcast.clear();
        self.attributes_to_broadcast.clear();
        self.mob_effect_packets_to_send.clear();
        self.equipment_to_broadcast.clear();
        self.entity_links_to_broadcast.clear();
    }
}

/// Packet sinks used by [`EntityTracker::send_changes`].
pub struct EntityChangeSenders<
    Movement,
    SelfMovement,
    EntityData,
    Attributes,
    MobEffects,
    Equipment,
    Passengers,
    EntityLink,
> {
    /// Broadcasts movement and velocity sync packets.
    pub movement: Movement,
    /// Sends vanilla self-inclusive hurt motion sync to one player.
    pub self_movement: SelfMovement,
    /// Broadcasts entity data watcher changes.
    pub entity_data: EntityData,
    /// Broadcasts dirty syncable attributes.
    pub attributes: Attributes,
    /// Sends mob-effect add/remove packets to a specific player.
    pub mob_effects: MobEffects,
    /// Broadcasts dirty equipment slots.
    pub equipment: Equipment,
    /// Sends passenger updates to a specific player.
    pub passengers: Passengers,
    /// Broadcasts leash/link holder updates.
    pub entity_link: EntityLink,
}

/// Tracking data for a single entity.
struct TrackedEntity {
    /// Weak reference to the entity. When this fails to upgrade, entity is dead.
    entity: WeakEntity,
    /// Vanilla `ServerEntity` movement sync state owned by the tracker.
    server_entity: SyncMutex<ServerEntityMovementSyncState>,
    /// Last direct passenger ids sent to tracking clients.
    last_passenger_ids: SyncMutex<Vec<i32>>,
    /// Lock-free mirror of `!last_passenger_ids.is_empty()` for fast idle checks.
    had_passengers: AtomicBool,
    /// Whether this entity implements [`Leashable`].
    is_leashable: bool,
    /// Boss-bar UUID for tracker-scoped bosses (such as the Wither) so despawn
    /// always removes the bar even if the entity `Weak` handle has already dropped.
    boss_bar_uuid: Option<Uuid>,
    /// Last leash holder id sent to tracking clients.
    last_leash_holder_id: SyncMutex<Option<i32>>,
    /// Vanilla client tracking range converted to blocks.
    tracking_range: EntityTrackingRange,
    /// Current chunk used by the player-view predicate.
    registered_chunk: ChunkPos,
    /// Players currently tracking this entity (interior mutable for concurrent access).
    seen_by: SyncRwLock<FxHashSet<i32>>,
    /// Lock-free mirror of `seen_by.len()` so out-of-view checks skip lock acquisition.
    seen_count: AtomicU32,
    /// Shared lock-free EAR sleep flag from `EntityBase`, checked before `Weak::upgrade`.
    ear_sleeping: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy)]
struct EntityTrackingRange {
    block_radius: f64,
}

impl EntityTrackingRange {
    fn from_client_chunk_range(client_chunk_range: i32) -> Self {
        Self {
            block_radius: f64::from(client_chunk_range) * BLOCKS_PER_CHUNK,
        }
    }

    fn is_disabled(self) -> bool {
        self.block_radius <= 0.0
    }

    fn visible_radius(self, player_view_distance: u8) -> f64 {
        self.block_radius
            .min(f64::from(player_view_distance) * BLOCKS_PER_CHUNK)
    }
}

impl Default for EntityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityTracker {
    /// Creates a new empty entity tracker.
    ///
    /// RAM имба: пре-резерв 1024 энтити — без ре-аллока на каждом спавне мобов/итемов.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entities: scc::HashMap::with_capacity(1024),
            tracked_index: SyncMutex::new(Vec::with_capacity(64)),
            scratch: SyncMutex::new(SendChangesScratch::with_initial_capacities()),
            sweep_counter: AtomicU32::new(0),
        }
    }

    fn remove_from_tracked_index(&self, entity_id: i32) {
        let mut index = self.tracked_index.lock();
        if let Some(pos) = index.iter().position(|(id, _)| *id == entity_id) {
            index.swap_remove(pos);
        }
    }

    /// Returns whether no entities are currently tracked.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Starts tracking an entity.
    ///
    /// Sends spawn packets to players already watching the entity chunk and
    /// inside the vanilla tracking range.
    ///
    /// The `get_players_in_chunk` callback should return player IDs in a given chunk
    /// (typically from `PlayerAreaMap::get_tracking_players`).
    /// The `get_player` callback should resolve a player ID to a `Player` reference.
    ///
    /// # Panics
    /// Panics if the entity is removed or is already tracked.
    pub fn add(
        &self,
        entity: &SharedEntity,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
    ) {
        assert!(
            !entity.is_removed(),
            "cannot add removed entity {} to tracker",
            entity.id()
        );

        let entity_id = entity.id();
        let tracking_range = EntityTrackingRange::from_client_chunk_range(
            entity.entity_type().client_tracking_range,
        );
        if tracking_range.is_disabled() {
            return;
        }

        let pos = entity.position();
        let registered_chunk = ChunkPos::from_entity_pos(pos);

        let players_to_notify = Self::visible_players_for_entity(
            entity_id,
            entity.as_ref(),
            registered_chunk,
            tracking_range,
            &get_players_in_chunk,
            &get_player,
        );
        let player_ids_to_notify: Vec<i32> = players_to_notify.iter().copied().collect();

        let initial_passenger_ids = self.direct_tracked_passenger_ids(entity.as_ref());
        let had_passengers = AtomicBool::new(!initial_passenger_ids.is_empty());
        let is_leashable = entity.as_leashable().is_some();
        let boss_bar_uuid = if entity.entity_type() == &vanilla_entities::WITHER {
            Some(entity.uuid())
        } else {
            None
        };
        let tracked_entity = TrackedEntity {
            entity: Arc::downgrade(entity),
            server_entity: SyncMutex::new(ServerEntityMovementSyncState::new(
                pos,
                entity.velocity(),
                entity.on_ground(),
                entity.rotation(),
                entity.head_yaw(),
                entity.entity_type().update_interval,
                entity.entity_type().track_deltas,
            )),
            last_passenger_ids: SyncMutex::new(initial_passenger_ids),
            had_passengers,
            is_leashable,
            boss_bar_uuid,
            last_leash_holder_id: SyncMutex::new(if is_leashable {
                leash_holder_id(entity.as_ref())
            } else {
                None
            }),
            tracking_range,
            registered_chunk,
            seen_count: AtomicU32::new(players_to_notify.len() as u32),
            seen_by: SyncRwLock::new(players_to_notify),
            ear_sleeping: entity.base().ear_sleeping_flag(),
        };
        let ear_sleeping = Arc::clone(&tracked_entity.ear_sleeping);

        assert!(
            self.entities.insert_sync(entity_id, tracked_entity).is_ok(),
            "entity {entity_id} is already tracked"
        );
        self.tracked_index.lock().push((entity_id, ear_sleeping));

        // Send spawn packets to all nearby players
        for player_id in player_ids_to_notify {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(entity, &player);
            }
        }
    }

    /// Stops tracking an entity and sends despawn to all tracking players.
    pub fn remove(&self, entity_id: i32, get_player: impl Fn(i32) -> Option<Arc<Player>>) {
        if let Some((_, tracked)) = self.entities.remove_sync(&entity_id) {
            self.remove_from_tracked_index(entity_id);
            let entity = tracked.entity.upgrade();
            // Send despawn to all tracking players
            for player_id in tracked.seen_by.read().iter() {
                if let Some(player) = get_player(*player_id) {
                    if let Some(entity) = &entity
                        && let Some(packet) =
                            self.vehicle_passenger_packet_for_player(entity.as_ref(), *player_id)
                    {
                        player.send_packet(packet);
                    }
                    if let Some(uuid) = tracked.boss_bar_uuid {
                        player.send_packet(CBossEvent::remove(uuid));
                    }
                    player.send_packet(CRemoveEntities::single(entity_id));
                }
            }
        }
    }

    /// Refreshes the tracked-entity set for one player.
    ///
    /// Mirrors vanilla `TrackedEntity.updatePlayer`: each tracked entity checks
    /// whether the player tracks the entity chunk, passes the entity-specific
    /// broadcast predicate, and is inside the effective horizontal range.
    pub fn update_player(
        &self,
        player: &Player,
        view: &PlayerChunkView,
        is_chunk_sent: impl Fn(ChunkPos) -> bool,
    ) {
        let player_id = player.id();
        let player_pos = player.position();
        let player_view_distance = view.view_distance;

        // MSPT имба: пре-резерв 8 — 0 realloc на per-player entity tracking (100 онлайн)
        let mut entities_to_despawn = Vec::with_capacity(8);
        let mut entities_to_spawn = Vec::with_capacity(8);
        let mut dead_entities = Vec::with_capacity(4);

        self.entities.iter_sync(|entity_id, tracked| {
            let entity_id = *entity_id;
            if entity_id == player_id {
                return true;
            }

            // Fast path for entities outside this player's chunk view: avoid
            // upgrading the Weak<Entity> or taking a write lock when the player
            // was not already tracking this entity (the 99% case with 100 players).
            let in_view = view.contains(tracked.registered_chunk);
            if !in_view {
                if tracked.seen_count.load(Ordering::Relaxed) == 0 {
                    if tracked.entity.strong_count() == 0 {
                        dead_entities.push(entity_id);
                    }
                    return true;
                }
                if !tracked.seen_by.read().contains(&player_id) {
                    if tracked.entity.strong_count() == 0 {
                        dead_entities.push(entity_id);
                    }
                    return true;
                }
            }

            let Some(entity) = tracked.entity.upgrade() else {
                dead_entities.push(entity_id);
                return true;
            };

            let visible = in_view
                && !entity.is_removed()
                && is_chunk_sent(tracked.registered_chunk)
                && entity.broadcast_to_player(player)
                && is_within_tracking_distance(
                    entity.position(),
                    player_pos,
                    effective_tracking_range(entity.as_ref(), tracked.tracking_range),
                    player_view_distance,
                );

            // Read-first check avoids exclusive write-lock contention on every
            // movement step when visibility has not changed.
            let currently_seen = if tracked.seen_count.load(Ordering::Relaxed) == 0 {
                false
            } else {
                tracked.seen_by.read().contains(&player_id)
            };
            if visible == currently_seen {
                return true;
            }

            let mut despawn = false;
            {
                let mut seen_by = tracked.seen_by.write();
                if visible {
                    if seen_by.insert(player_id) {
                        tracked
                            .seen_count
                            .store(seen_by.len() as u32, Ordering::Relaxed);
                        entities_to_spawn.push(Arc::clone(&entity));
                    }
                } else if seen_by.remove(&player_id) {
                    tracked
                        .seen_count
                        .store(seen_by.len() as u32, Ordering::Relaxed);
                    despawn = true;
                }
            }

            if despawn {
                let vehicle_packet =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id);
                entities_to_despawn.push((entity_id, vehicle_packet));
            }

            true
        });

        for (entity_id, vehicle_packet) in entities_to_despawn {
            if let Some(packet) = vehicle_packet {
                player.send_packet(packet);
            }
            self.send_despawn_packets(entity_id, player);
        }

        for entity in entities_to_spawn {
            self.send_spawn_packets(&entity, player);
        }

        // Clean up dead entities we encountered
        for entity_id in dead_entities {
            self.remove_dead_entity(entity_id);
        }
    }

    /// Sends tracker-owned movement changes for all tracked entities.
    ///
    /// Mirrors vanilla `ChunkMap.tick` driving `ServerEntity.sendChanges`.
    pub fn send_changes<
        Movement,
        SelfMovement,
        EntityData,
        Attributes,
        MobEffects,
        Equipment,
        Passengers,
        EntityLink,
    >(
        &self,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
        senders: EntityChangeSenders<
            Movement,
            SelfMovement,
            EntityData,
            Attributes,
            MobEffects,
            Equipment,
            Passengers,
            EntityLink,
        >,
    ) where
        Movement: FnMut(i32, EntityMovementSyncPacket),
        SelfMovement: FnMut(i32, EntityMovementSyncPacket),
        EntityData: FnMut(i32, Vec<DataValue>),
        Attributes: FnMut(i32, Vec<AttributeSnapshot>),
        MobEffects: FnMut(i32, MobEffectSyncPacket),
        Equipment: FnMut(i32, CSetEquipment),
        Passengers: FnMut(i32, CSetPassengers),
        EntityLink: FnMut(i32, CSetEntityLink),
    {
        self.send_changes_profiled(get_players_in_chunk, get_player, senders, None, false);
    }

    /// Sends tracker-owned changes while optionally reporting phase timings to `MsptProfiler`.
    #[expect(
        clippy::too_many_lines,
        reason = "entity tracker fanout mirrors vanilla sendChanges ordering"
    )]
    pub(crate) fn send_changes_profiled<
        Movement,
        SelfMovement,
        EntityData,
        Attributes,
        MobEffects,
        Equipment,
        Passengers,
        EntityLink,
    >(
        &self,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
        mut senders: EntityChangeSenders<
            Movement,
            SelfMovement,
            EntityData,
            Attributes,
            MobEffects,
            Equipment,
            Passengers,
            EntityLink,
        >,
        profiler: Option<(&MsptProfiler, &Arc<str>)>,
        skip_unseen_broadcasts: bool,
        activation_snapshot: Option<&crate::world::activation::WorldActivationSnapshot>,
    ) where
        Movement: FnMut(i32, EntityMovementSyncPacket),
        SelfMovement: FnMut(i32, EntityMovementSyncPacket),
        EntityData: FnMut(i32, Vec<DataValue>),
        Attributes: FnMut(i32, Vec<AttributeSnapshot>),
        MobEffects: FnMut(i32, MobEffectSyncPacket),
        Equipment: FnMut(i32, CSetEquipment),
        Passengers: FnMut(i32, CSetPassengers),
        EntityLink: FnMut(i32, CSetEntityLink),
    {
        if self.entities.is_empty() {
            return;
        }

        let scan_start = profiler.map(|_| Instant::now());
        let mut scanned_entities = 0u64;
        let full_sweep = self
            .sweep_counter
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(256);
        let mut scratch = mem::take(&mut *self.scratch.lock());
        scratch.clear();
        let SendChangesScratch {
            active_ids,
            dead_entities,
            entities_to_refresh,
            passenger_packets_to_send,
            packets_to_broadcast,
            self_movement_packets,
            entity_data_to_broadcast,
            attributes_to_broadcast,
            mob_effect_packets_to_send,
            equipment_to_broadcast,
            entity_links_to_broadcast,
        } = &mut scratch;

        let mut inspect_tracked = |entity_id: i32, tracked: &TrackedEntity| {
            // Fast lock-free skip BEFORE `Weak::upgrade()` for EAR-sleeping entities:
            // any external impulse, hurt, passenger change, or removal clears `ear_sleeping`.
            if !full_sweep
                && tracked.ear_sleeping.load(Ordering::Relaxed)
                && !tracked.had_passengers.load(Ordering::Relaxed)
            {
                return;
            }

            let Some(entity) = tracked.entity.upgrade() else {
                dead_entities.push(entity_id);
                return;
            };

            if entity.is_removed() {
                return;
            }

            // Entities skipped by smart activation (EAR/DAB) did not tick on this
            // game tick; unless an external impulse or passenger change occurred,
            // skip all per-entity mutex locks regardless of observer count.
            if entity.base().is_ear_sleeping()
                && !entity.base().needs_velocity_sync()
                && !entity.base().hurt_marked()
                && !entity.has_passengers()
                && !tracked.had_passengers.load(Ordering::Relaxed)
            {
                return;
            }

            // Optimization: Use activation snapshot for spatial filtering.
            // Skip entities that are far from all players and not in predictive corridors.
            // This avoids Weak::upgrade() and lock acquisition for distant entities.
            if let Some(activation) = activation_snapshot
                && activation.is_active()
            {
                let pos = entity.position();
                let (direct_sq, moving_seg_sq) = activation.query_distances(pos.x, pos.z);
                let entity_type = entity.entity_type();
                let range_sq = activation.activation_range_sq(entity_type);
                
                // Skip if outside activation range and not in predictive corridor
                if direct_sq > range_sq && moving_seg_sq > activation.params().corridor_radius_sq {
                    // Still need to clear dirty flags for entities with viewers
                    let has_viewers =
                        !skip_unseen_broadcasts || tracked.seen_count.load(Ordering::Relaxed) > 0;
                    let is_player = entity_type == &vanilla_entities::PLAYER;
                    
                    if !has_viewers
                        && !is_player
                        && !entity.has_passengers()
                        && !tracked.had_passengers.load(Ordering::Relaxed)
                    {
                        if entity.needs_velocity_sync() {
                            entity.clear_velocity_sync();
                        }
                        if entity.hurt_marked() {
                            entity.clear_hurt_mark();
                        }
                        let _ = entity.pack_dirty_entity_data();
                        if let Some(living) = entity.as_living_entity() {
                            let _ = living.drain_dirty_syncable_attributes();
                            let _ = living.drain_dirty_mob_effects();
                            let _ = living.drain_dirty_equipment();
                        }
                        if tracked.is_leashable {
                            let leash_holder_id = leash_holder_id(entity.as_ref());
                            let mut last_leash_holder_id = tracked.last_leash_holder_id.lock();
                            *last_leash_holder_id = leash_holder_id;
                        }
                    }
                    return;
                }
            }

            let has_viewers =
                !skip_unseen_broadcasts || tracked.seen_count.load(Ordering::Relaxed) > 0;
            let is_player = entity.entity_type() == &vanilla_entities::PLAYER;

            // Fast path for entities with zero viewing players: clear dirty flags without
            // acquiring `server_entity` or queuing packets that broadcast fanout would discard.
            if !has_viewers
                && !is_player
                && !entity.has_passengers()
                && !tracked.had_passengers.load(Ordering::Relaxed)
            {
                if entity.needs_velocity_sync() {
                    entity.clear_velocity_sync();
                }
                if entity.hurt_marked() {
                    entity.clear_hurt_mark();
                }
                let _ = entity.pack_dirty_entity_data();
                if let Some(living) = entity.as_living_entity() {
                    let _ = living.drain_dirty_syncable_attributes();
                    let _ = living.drain_dirty_mob_effects();
                    let _ = living.drain_dirty_equipment();
                }
                if tracked.is_leashable {
                    let leash_holder_id = leash_holder_id(entity.as_ref());
                    let mut last_leash_holder_id = tracked.last_leash_holder_id.lock();
                    *last_leash_holder_id = leash_holder_id;
                }
                return;
            }

            entity.update_data_before_sync();

            if entity.has_passengers() || tracked.had_passengers.load(Ordering::Relaxed) {
                let passenger_ids = self.direct_tracked_passenger_ids(entity.as_ref());
                let mut last_passenger_ids = tracked.last_passenger_ids.lock();
                if *last_passenger_ids != passenger_ids {
                    let changed_player_passenger_ids = direct_player_passenger_delta(
                        &last_passenger_ids,
                        &passenger_ids,
                        &get_player,
                    );
                    if has_viewers {
                        let seen_by = tracked.seen_by.read();
                        for player_id in seen_by.iter() {
                            if changed_player_passenger_ids.contains(player_id) {
                                continue;
                            }
                            passenger_packets_to_send.push((
                                *player_id,
                                CSetPassengers::new(
                                    entity_id,
                                    self.direct_passenger_ids_seen_by_player(
                                        entity.as_ref(),
                                        *player_id,
                                    ),
                                ),
                            ));
                        }
                    }
                    tracked
                        .had_passengers
                        .store(!passenger_ids.is_empty(), Ordering::Relaxed);
                    *last_passenger_ids = passenger_ids;
                    entities_to_refresh.push(entity_id);
                }
            }

            let dirty_entity_data = entity.pack_dirty_entity_data();
            let has_dirty_entity_data = dirty_entity_data.is_some();
            let needs_velocity_sync = entity.needs_velocity_sync();

            // Optimization: Skip server_entity lock entirely when entity has no dirty state
            // and no velocity sync needed, even if it has viewers. The lock is expensive
            // and the lazy closure would return no packets anyway.
            let has_any_dirty = has_dirty_entity_data || needs_velocity_sync || entity.hurt_marked();

            if has_viewers && has_any_dirty {
                let result = tracked.server_entity.lock().record_send_changes_lazy(
                    needs_velocity_sync,
                    has_dirty_entity_data,
                    || {
                        let sync = entity.base().movement_sync_snapshot();
                        ServerEntityMovementSyncUpdate {
                            entity_type: entity.entity_type(),
                            vertical_collision: sync.vertical_collision,
                            horizontal_collision: sync.horizontal_collision,
                            requires_precise_position: sync.requires_precise_position,
                            entity_id,
                            is_passenger: entity.is_passenger(),
                            position: sync.position,
                            velocity: sync.velocity,
                            body_rotation: sync.rotation,
                            head_yaw: entity.head_yaw(),
                            on_ground: sync.on_ground,
                            needs_velocity_sync,
                            has_dirty_entity_data,
                            force_velocity_sync: entity.forces_fall_flying_velocity_sync(),
                        }
                    },
                );
                if result.should_clear_velocity_sync() {
                    entity.clear_velocity_sync();
                }
                result.for_each_packet(|packet| packets_to_broadcast.push((entity_id, packet)));
            } else if needs_velocity_sync {
                entity.clear_velocity_sync();
            } else if !has_any_dirty && has_viewers {
                // Entity has viewers but no dirty state - still need to update
                // server_entity's last known state for interpolation, but can skip
                // the full lock by just checking if position changed.
                // The server_entity lock is still needed for interpolation tracking.
                let result = tracked.server_entity.lock().record_send_changes_lazy(
                    false,
                    false,
                    || {
                        let sync = entity.base().movement_sync_snapshot();
                        ServerEntityMovementSyncUpdate {
                            entity_type: entity.entity_type(),
                            vertical_collision: sync.vertical_collision,
                            horizontal_collision: sync.horizontal_collision,
                            requires_precise_position: sync.requires_precise_position,
                            entity_id,
                            is_passenger: entity.is_passenger(),
                            position: sync.position,
                            velocity: sync.velocity,
                            body_rotation: sync.rotation,
                            head_yaw: entity.head_yaw(),
                            on_ground: sync.on_ground,
                            needs_velocity_sync: false,
                            has_dirty_entity_data: false,
                            force_velocity_sync: false,
                        }
                    },
                );
                result.for_each_packet(|packet| packets_to_broadcast.push((entity_id, packet)));
            }
            if entity.hurt_marked() {
                let velocity = entity.velocity();
                if has_viewers {
                    packets_to_broadcast.push((
                        entity_id,
                        EntityMovementSyncPacket::from(CSetEntityMotion::new(entity_id, velocity)),
                    ));
                }
                if is_player {
                    self_movement_packets.push((
                        entity_id,
                        EntityMovementSyncPacket::from(CSetEntityMotion::new(entity_id, velocity)),
                    ));
                }
                entity.clear_hurt_mark();
            }
            if let Some(dirty_entity_data) = dirty_entity_data
                && (has_viewers || is_player)
            {
                entity_data_to_broadcast.push((entity_id, dirty_entity_data));
            }
            if let Some(living) = entity.as_living_entity() {
                let dirty_attributes = living.drain_dirty_syncable_attributes();
                if !dirty_attributes.is_empty() && (has_viewers || is_player) {
                    attributes_to_broadcast.push((entity_id, dirty_attributes));
                }
                let dirty_mob_effects = living.drain_dirty_mob_effects();
                if !dirty_mob_effects.is_empty() {
                    if is_player && get_player(entity_id).is_some() {
                        for change in &dirty_mob_effects {
                            mob_effect_packets_to_send
                                .push((entity_id, change.packet(entity_id, true)));
                        }
                    }
                    if entity.has_passengers() {
                        for passenger in entity.passengers() {
                            let passenger_id = passenger.id();
                            if passenger_id != entity_id
                                && passenger.entity_type() == &vanilla_entities::PLAYER
                                && get_player(passenger_id).is_some()
                            {
                                for change in &dirty_mob_effects {
                                    mob_effect_packets_to_send
                                        .push((passenger_id, change.packet(entity_id, false)));
                                }
                            }
                        }
                    }
                }
                let dirty_equipment = living.drain_dirty_equipment();
                if !dirty_equipment.is_empty() && has_viewers {
                    equipment_to_broadcast.push((entity_id, dirty_equipment));
                }
            }

            if tracked.is_leashable {
                let leash_holder_id = leash_holder_id(entity.as_ref());
                let mut last_leash_holder_id = tracked.last_leash_holder_id.lock();
                if *last_leash_holder_id != leash_holder_id {
                    if has_viewers {
                        entity_links_to_broadcast.push((
                            entity_id,
                            CSetEntityLink::new(entity_id, leash_holder_id.unwrap_or_default()),
                        ));
                    }
                    *last_leash_holder_id = leash_holder_id;
                }
            }
        };

        // On non-sweep ticks, scan the dense `(entity_id, ear_sleeping)` index to avoid
        // walking 1024 sparse `scc::HashMap` slots when most entities are EAR-sleeping.
        let use_fast_index = !full_sweep && {
            let index = self.tracked_index.lock();
            if index.len() == self.entities.len() {
                scanned_entities = index.len() as u64;
                for (entity_id, sleeping) in index.as_slice() {
                    if !sleeping.load(Ordering::Relaxed) {
                        active_ids.push(*entity_id);
                    }
                }
                true
            } else {
                false
            }
        };

        if use_fast_index {
            for entity_id in active_ids.drain(..) {
                let _ = self.entities.read_sync(&entity_id, |_, tracked| {
                    inspect_tracked(entity_id, tracked);
                });
            }
        } else {
            self.entities.iter_sync(|entity_id, tracked| {
                scanned_entities += 1;
                inspect_tracked(*entity_id, tracked);
                true
            });
        }
        if let (Some((prof, world_tag)), Some(start)) = (profiler, scan_start) {
            prof.record_world_span(
                MsptCategory::Tracker,
                world_tag,
                "tracker.scan_and_collect",
                start.elapsed(),
                scanned_entities.max(1),
                "steel-core/src/entity/tracker/mod.rs (EntityTracker::send_changes_profiled)",
                "Skip clean/unseen entities without locking server_entity or packing dirty data.",
            );
        }

        for entity_id in dead_entities.drain(..) {
            self.remove_dead_entity(entity_id);
        }

        for (player_id, packet) in passenger_packets_to_send.drain(..) {
            (senders.passengers)(player_id, packet);
        }

        if !entities_to_refresh.is_empty() {
            let t0 = profiler.map(|_| Instant::now());
            let count = entities_to_refresh.len() as u64;
            for entity_id in entities_to_refresh.drain(..) {
                self.refresh_entity_players(entity_id, &get_players_in_chunk, &get_player);
            }
            if let (Some((prof, world_tag)), Some(start)) = (profiler, t0) {
                prof.record_world_span(
                    MsptCategory::Tracker,
                    world_tag,
                    "tracker.visibility_refresh",
                    start.elapsed(),
                    count,
                    "steel-core/src/entity/tracker/mod.rs (refresh_entity_players)",
                    "Cache chunk player lists to avoid repeated visibility recomputation.",
                );
            }
        }

        if !packets_to_broadcast.is_empty() || !self_movement_packets.is_empty() {
            let t0 = profiler.map(|_| Instant::now());
            let count = (packets_to_broadcast.len() + self_movement_packets.len()) as u64;
            for (entity_id, packet) in packets_to_broadcast.drain(..) {
                (senders.movement)(entity_id, packet);
            }
            for (player_id, packet) in self_movement_packets.drain(..) {
                (senders.self_movement)(player_id, packet);
            }
            if let (Some((prof, world_tag)), Some(start)) = (profiler, t0) {
                prof.record_world_span(
                    MsptCategory::Tracker,
                    world_tag,
                    "tracker.broadcast_movement",
                    start.elapsed(),
                    count,
                    "steel-core/src/world/broadcasts.rs (broadcast_movement_sync_to_entity_trackers)",
                    "Avoid encoding movement packets for entities with zero tracking players.",
                );
            }
        }

        if !entity_data_to_broadcast.is_empty() {
            let t0 = profiler.map(|_| Instant::now());
            let count = entity_data_to_broadcast.len() as u64;
            for (entity_id, dirty_entity_data) in entity_data_to_broadcast.drain(..) {
                (senders.entity_data)(entity_id, dirty_entity_data);
            }
            if let (Some((prof, world_tag)), Some(start)) = (profiler, t0) {
                prof.record_world_span(
                    MsptCategory::Tracker,
                    world_tag,
                    "tracker.broadcast_entity_data",
                    start.elapsed(),
                    count,
                    "steel-core/src/world/mod.rs (entity_data sender)",
                    "Avoid mutating entity metadata dirty flags every tick when values did not change.",
                );
            }
        }

        if !equipment_to_broadcast.is_empty() || !attributes_to_broadcast.is_empty() {
            let t0 = profiler.map(|_| Instant::now());
            let count = (equipment_to_broadcast.len() + attributes_to_broadcast.len()) as u64;
            for (entity_id, dirty_equipment) in equipment_to_broadcast.drain(..) {
                (senders.equipment)(entity_id, CSetEquipment::new(entity_id, dirty_equipment));
            }
            for (entity_id, dirty_attributes) in attributes_to_broadcast.drain(..) {
                (senders.attributes)(entity_id, dirty_attributes);
            }
            if let (Some((prof, world_tag)), Some(start)) = (profiler, t0) {
                prof.record_world_span(
                    MsptCategory::Tracker,
                    world_tag,
                    "tracker.broadcast_equipment_and_attrs",
                    start.elapsed(),
                    count,
                    "steel-core/src/world/mod.rs (equipment/attributes sender)",
                    "Avoid marking attributes or equipment dirty when unchanged.",
                );
            }
        }

        if !mob_effect_packets_to_send.is_empty() || !entity_links_to_broadcast.is_empty() {
            let t0 = profiler.map(|_| Instant::now());
            let count = (mob_effect_packets_to_send.len() + entity_links_to_broadcast.len()) as u64;
            for (player_id, packet) in mob_effect_packets_to_send.drain(..) {
                (senders.mob_effects)(player_id, packet);
            }
            for (entity_id, packet) in entity_links_to_broadcast.drain(..) {
                (senders.entity_link)(entity_id, packet);
            }
            if let (Some((prof, world_tag)), Some(start)) = (profiler, t0) {
                prof.record_world_span(
                    MsptCategory::Tracker,
                    world_tag,
                    "tracker.broadcast_effects_and_links",
                    start.elapsed(),
                    count,
                    "steel-core/src/world/mod.rs (mob_effects/entity_link sender)",
                    "Keep effect and leash sync sparse.",
                );
            }
        }

        *self.scratch.lock() = scratch;
    }

    /// Removes a player from every entity pairing and despawns those entities from their client.
    ///
    /// Mirrors vanilla `ChunkMap.removeEntity` calling `TrackedEntity.removePlayer` for each
    /// tracked entity before the player leaves the world.
    pub fn on_player_leave(&self, player: &Player) {
        let player_id = player.id();
        let mut entities_to_despawn = Vec::with_capacity(8);
        let mut dead_entities = Vec::with_capacity(4);

        self.entities.iter_sync(|entity_id, tracked| {
            if tracked.seen_count.load(Ordering::Relaxed) > 0 {
                let mut seen_by = tracked.seen_by.write();
                if seen_by.remove(&player_id) {
                    tracked
                        .seen_count
                        .store(seen_by.len() as u32, Ordering::Relaxed);
                    entities_to_despawn.push(*entity_id);
                }
            }
            if tracked.entity.strong_count() == 0 {
                dead_entities.push(*entity_id);
            }
            true
        });

        for entity_id in entities_to_despawn {
            self.send_despawn_packets(entity_id, player);
        }

        for entity_id in dead_entities {
            self.remove_dead_entity(entity_id);
        }
    }

    /// Updates an entity's current chunk and visible players after a section move.
    ///
    /// Vanilla refreshes tracked players when an entity's section position changes.
    /// The old and new chunks may be the same for purely vertical section moves.
    pub fn on_entity_section_change(
        &self,
        entity_id: i32,
        old_chunk: ChunkPos,
        new_chunk: ChunkPos,
        get_players_in_chunk: impl Fn(ChunkPos) -> Vec<i32>,
        get_player: impl Fn(i32) -> Option<Arc<Player>>,
    ) {
        // MSPT имба: пре-резерв 4 — без realloc на видимости игрока
        let mut players_to_remove = Vec::with_capacity(4);
        let mut players_to_add = Vec::with_capacity(4);
        let mut entity_to_spawn = None;

        self.entities.update_sync(&entity_id, |_, tracked| {
            if old_chunk != new_chunk {
                tracked.registered_chunk = new_chunk;
            }

            let Some(entity) = tracked.entity.upgrade() else {
                return;
            };

            let new_seen_by = Self::visible_players_for_entity(
                entity_id,
                entity.as_ref(),
                new_chunk,
                tracked.tracking_range,
                &get_players_in_chunk,
                &get_player,
            );

            let mut seen_by = tracked.seen_by.write();
            players_to_remove.extend(seen_by.difference(&new_seen_by).copied());
            players_to_add.extend(new_seen_by.difference(&seen_by).copied());
            tracked
                .seen_count
                .store(new_seen_by.len() as u32, Ordering::Relaxed);
            *seen_by = new_seen_by;
            entity_to_spawn = Some(entity);
        });

        let Some(entity) = entity_to_spawn else {
            return;
        };

        for player_id in players_to_remove {
            if let Some(player) = get_player(player_id) {
                if let Some(packet) =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id)
                {
                    player.send_packet(packet);
                }
                self.send_despawn_packets(entity_id, &player);
            }
        }

        for player_id in players_to_add {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(&entity, &player);
            }
        }
    }

    fn refresh_entity_players(
        &self,
        entity_id: i32,
        get_players_in_chunk: &impl Fn(ChunkPos) -> Vec<i32>,
        get_player: &impl Fn(i32) -> Option<Arc<Player>>,
    ) {
        // MSPT имба: пре-резерв 4 — без realloc на видимости игрока
        let mut players_to_remove = Vec::with_capacity(4);
        let mut players_to_add = Vec::with_capacity(4);
        let mut entity_to_spawn = None;

        self.entities.update_sync(&entity_id, |_, tracked| {
            let Some(entity) = tracked.entity.upgrade() else {
                return;
            };

            let new_seen_by = Self::visible_players_for_entity(
                entity_id,
                entity.as_ref(),
                tracked.registered_chunk,
                tracked.tracking_range,
                get_players_in_chunk,
                get_player,
            );

            let mut seen_by = tracked.seen_by.write();
            players_to_remove.extend(seen_by.difference(&new_seen_by).copied());
            players_to_add.extend(new_seen_by.difference(&seen_by).copied());
            tracked
                .seen_count
                .store(new_seen_by.len() as u32, Ordering::Relaxed);
            *seen_by = new_seen_by;
            entity_to_spawn = Some(entity);
        });

        let Some(entity) = entity_to_spawn else {
            return;
        };

        for player_id in players_to_remove {
            if let Some(player) = get_player(player_id) {
                if let Some(packet) =
                    self.vehicle_passenger_packet_for_player(entity.as_ref(), player_id)
                {
                    player.send_packet(packet);
                }
                self.send_despawn_packets(entity_id, &player);
            }
        }

        for player_id in players_to_add {
            if let Some(player) = get_player(player_id) {
                self.send_spawn_packets(&entity, &player);
            }
        }
    }

    /// Gets the number of tracked entities.
    #[must_use]
    pub fn count(&self) -> usize {
        self.entities.len()
    }

    /// Returns players currently tracking an entity.
    #[must_use]
    pub fn tracking_player_ids(&self, entity_id: i32) -> Vec<i32> {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                tracked.seen_by.read().iter().copied().collect()
            })
            .unwrap_or_default()
    }

    /// Returns whether at least one player is currently tracking `entity_id`.
    #[must_use]
    pub fn has_tracking_players(&self, entity_id: i32) -> bool {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                tracked.seen_count.load(Ordering::Relaxed) > 0
            })
            .unwrap_or(false)
    }

    /// Returns whether at least one player (other than `exclude`) is currently tracking `entity_id`.
    #[must_use]
    pub fn has_tracking_players_except(&self, entity_id: i32, exclude: Option<i32>) -> bool {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                let count = tracked.seen_count.load(Ordering::Relaxed);
                if count == 0 {
                    return false;
                }
                match exclude {
                    None => true,
                    Some(_) if count > 1 => true,
                    Some(excluded) => tracked
                        .seen_by
                        .read()
                        .iter()
                        .any(|player_id| *player_id != excluded),
                }
            })
            .unwrap_or(false)
    }

    /// Returns whether at least one player not in `excluded_player_ids` is tracking `entity_id`.
    #[must_use]
    pub fn has_tracking_players_except_many(
        &self,
        entity_id: i32,
        excluded_player_ids: &[i32],
    ) -> bool {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                let seen_by = tracked.seen_by.read();
                seen_by
                    .iter()
                    .any(|player_id| !excluded_player_ids.contains(player_id))
            })
            .unwrap_or(false)
    }

    /// Collects player IDs tracking `entity_id` (excluding `exclude`) into `out` in a single
    /// tracker lookup, returning whether at least one recipient was collected.
    pub fn collect_tracking_player_ids_except(
        &self,
        entity_id: i32,
        exclude: Option<i32>,
        out: &mut SmallVec<[i32; 8]>,
    ) -> bool {
        out.clear();
        let _ = self.entities.read_sync(&entity_id, |_, tracked| {
            if tracked.seen_count.load(Ordering::Relaxed) == 0 {
                return;
            }
            let seen_by = tracked.seen_by.read();
            for &player_id in seen_by.iter() {
                if Some(player_id) != exclude {
                    out.push(player_id);
                }
            }
        });
        !out.is_empty()
    }

    /// Collects player IDs tracking `entity_id` (excluding `excluded_player_ids`) into `out`
    /// in a single tracker lookup, returning whether at least one recipient was collected.
    pub fn collect_tracking_player_ids_except_many(
        &self,
        entity_id: i32,
        excluded_player_ids: &[i32],
        out: &mut SmallVec<[i32; 8]>,
    ) -> bool {
        out.clear();
        let _ = self.entities.read_sync(&entity_id, |_, tracked| {
            if tracked.seen_count.load(Ordering::Relaxed) == 0 {
                return;
            }
            let seen_by = tracked.seen_by.read();
            for &player_id in seen_by.iter() {
                if !excluded_player_ids.contains(&player_id) {
                    out.push(player_id);
                }
            }
        });
        !out.is_empty()
    }

    /// Invokes `f` for each player currently tracking `entity_id` after releasing
    /// the tracker locks, using a stack buffer to avoid heap allocation for common
    /// viewer counts.
    pub fn for_each_tracking_player_id(&self, entity_id: i32, mut f: impl FnMut(i32)) {
        const INLINE_CAP: usize = 16;
        let mut inline_buf = [0_i32; INLINE_CAP];
        let mut inline_len = 0_usize;
        let mut overflow = Vec::new();

        let _ = self.entities.read_sync(&entity_id, |_, tracked| {
            let seen_by = tracked.seen_by.read();
            if seen_by.len() <= INLINE_CAP {
                for &player_id in seen_by.iter() {
                    inline_buf[inline_len] = player_id;
                    inline_len += 1;
                }
            } else {
                overflow.reserve(seen_by.len());
                overflow.extend(seen_by.iter().copied());
            }
        });

        if overflow.is_empty() {
            for &player_id in &inline_buf[..inline_len] {
                f(player_id);
            }
        } else {
            for player_id in overflow {
                f(player_id);
            }
        }
    }

    fn remove_dead_entity(&self, entity_id: i32) {
        // Note: We don't send despawn packets here because the players
        // will get updated via player view changes or explicit removals.
        let _ = self.entities.remove_sync(&entity_id);
        self.remove_from_tracked_index(entity_id);
    }

    fn visible_players_for_entity(
        entity_id: i32,
        entity: &dyn Entity,
        entity_chunk: ChunkPos,
        tracking_range: EntityTrackingRange,
        get_players_in_chunk: &impl Fn(ChunkPos) -> Vec<i32>,
        get_player: &impl Fn(i32) -> Option<Arc<Player>>,
    ) -> FxHashSet<i32> {
        let entity_pos = entity.position();
        let tracking_range = effective_tracking_range(entity, tracking_range);
        let mut players = FxHashSet::default();
        if entity.is_removed() {
            return players;
        }

        for player_id in get_players_in_chunk(entity_chunk) {
            if player_id == entity_id {
                continue;
            }

            let Some(player) = get_player(player_id) else {
                continue;
            };

            if entity.broadcast_to_player(&player)
                && is_within_tracking_distance(
                    entity_pos,
                    player.position(),
                    tracking_range,
                    player.view_distance(),
                )
            {
                players.insert(player_id);
            }
        }

        players
    }

    fn send_spawn_packets(&self, entity: &SharedEntity, player: &Player) {
        use steel_utils::Downcast as _;

        let entity_id = entity.id();
        self.spawn_pairing(entity, player.id())
            .send_to(entity_id, player);
        if let Some(wither) = entity.downcast_ref::<WitherBossEntity>() {
            player.send_packet(wither.boss_bar_packet());
        }
    }

    fn send_despawn_packets(&self, entity_id: i32, player: &Player) {
        let boss = self
            .entities
            .read_sync(&entity_id, |_, tracked| tracked.boss_bar_uuid)
            .flatten();
        if let Some(uuid) = boss {
            player.send_packet(CBossEvent::remove(uuid));
        }
        player.send_packet(CRemoveEntities::single(entity_id));
    }

    fn spawn_pairing(&self, entity: &SharedEntity, player_id: i32) -> EntitySpawnPairing {
        EntitySpawnPairing::from_entity(
            entity,
            self.passenger_pairing_packets_for_player(entity.as_ref(), player_id),
        )
    }

    fn passenger_pairing_packets_for_player(
        &self,
        entity: &dyn Entity,
        player_id: i32,
    ) -> Vec<CSetPassengers> {
        let mut packets = Vec::with_capacity(4);
        let passenger_ids = self.direct_passenger_ids_seen_by_player(entity, player_id);
        if !passenger_ids.is_empty() {
            packets.push(CSetPassengers::new(entity.id(), passenger_ids));
        }

        if let Some(vehicle) = entity.vehicle()
            && self.entity_seen_by_player(vehicle.id(), player_id)
        {
            packets.push(CSetPassengers::new(
                vehicle.id(),
                self.direct_passenger_ids_seen_by_player(vehicle.as_ref(), player_id),
            ));
        }

        packets
    }

    fn vehicle_passenger_packet_for_player(
        &self,
        entity: &dyn Entity,
        player_id: i32,
    ) -> Option<CSetPassengers> {
        let vehicle = entity.vehicle()?;
        if !self.entity_seen_by_player(vehicle.id(), player_id) {
            return None;
        }
        Some(CSetPassengers::new(
            vehicle.id(),
            self.direct_passenger_ids_seen_by_player(vehicle.as_ref(), player_id),
        ))
    }

    fn direct_tracked_passenger_ids(&self, entity: &dyn Entity) -> Vec<i32> {
        entity
            .passengers()
            .into_iter()
            .filter(|passenger| self.is_entity_tracked(passenger.id()))
            .map(|passenger| passenger.id())
            .collect()
    }

    fn direct_passenger_ids_seen_by_player(&self, entity: &dyn Entity, player_id: i32) -> Vec<i32> {
        entity
            .passengers()
            .into_iter()
            .filter(|passenger| {
                passenger.id() == player_id || self.entity_seen_by_player(passenger.id(), player_id)
            })
            .map(|passenger| passenger.id())
            .collect()
    }

    fn is_entity_tracked(&self, entity_id: i32) -> bool {
        self.entities.read_sync(&entity_id, |_, _| ()).is_some()
    }

    fn entity_seen_by_player(&self, entity_id: i32, player_id: i32) -> bool {
        self.entities
            .read_sync(&entity_id, |_, tracked| {
                tracked.seen_by.read().contains(&player_id)
            })
            .unwrap_or(false)
    }
}

fn leash_holder_id(entity: &dyn Entity) -> Option<i32> {
    entity
        .as_leashable()
        .and_then(Leashable::leash_holder)
        .map(|holder| holder.id())
}

fn is_within_tracking_distance(
    entity_pos: DVec3,
    player_pos: DVec3,
    tracking_range: EntityTrackingRange,
    player_view_distance: u8,
) -> bool {
    let visible_radius = tracking_range.visible_radius(player_view_distance);
    let x = player_pos.x - entity_pos.x;
    let z = player_pos.z - entity_pos.z;
    x * x + z * z <= visible_radius * visible_radius
}

fn effective_tracking_range(
    entity: &dyn Entity,
    base_range: EntityTrackingRange,
) -> EntityTrackingRange {
    let mut range = base_range;
    let mut visited = FxHashSet::default();
    visited.insert(entity.id());
    add_passenger_tracking_ranges(entity, &mut range, &mut visited);
    range
}

fn add_passenger_tracking_ranges(
    entity: &dyn Entity,
    range: &mut EntityTrackingRange,
    visited: &mut FxHashSet<i32>,
) {
    for passenger in entity.passengers() {
        if !visited.insert(passenger.id()) {
            continue;
        }
        let passenger_range = EntityTrackingRange::from_client_chunk_range(
            passenger.entity_type().client_tracking_range,
        );
        range.block_radius = range.block_radius.max(passenger_range.block_radius);
        add_passenger_tracking_ranges(passenger.as_ref(), range, visited);
    }
}

struct EntitySpawnPairing {
    spawn_packet: CAddEntity,
    entity_data: Vec<DataValue>,
    attributes: Vec<AttributeSnapshot>,
    equipment: Vec<EquipmentSlotItem>,
    passenger_packets: Vec<CSetPassengers>,
    entity_link_packet: Option<CSetEntityLink>,
}

impl EntitySpawnPairing {
    fn from_entity(entity: &SharedEntity, passenger_packets: Vec<CSetPassengers>) -> Self {
        entity.update_data_before_sync();

        let pos = entity.spawn_position();
        let vel = entity.velocity();
        let (yaw, pitch) = entity.rotation();
        let head_yaw = entity.head_yaw();
        let entity_type_id = entity.entity_type().id() as i32;

        // Convert rotation from degrees to protocol byte format (256th of a full rotation)
        // Uses to_angle_byte which matches vanilla's Mth.packDegrees
        let x_rot = to_angle_byte(pitch);
        let y_rot = to_angle_byte(yaw);
        let head_y_rot = to_angle_byte(head_yaw);

        let (attributes, equipment) = entity.as_living_entity().map_or_else(
            || (Vec::new(), Vec::new()),
            |living| {
                (
                    living.pack_syncable_attributes(),
                    living.pack_all_equipment(),
                )
            },
        );

        Self {
            spawn_packet: CAddEntity {
                id: entity.id(),
                uuid: entity.uuid(),
                entity_type: entity_type_id,
                position: pos,
                velocity: vel,
                x_rot,
                y_rot,
                head_y_rot,
                data: entity.spawn_data(),
            },
            entity_data: entity.pack_all_entity_data(),
            attributes,
            equipment,
            passenger_packets,
            entity_link_packet: leash_holder_id(entity.as_ref())
                .map(|holder_id| CSetEntityLink::new(entity.id(), holder_id)),
        }
    }

    fn send_to(self, entity_id: i32, player: &Player) {
        player.send_bundle(|bundle| {
            bundle.add(self.spawn_packet);

            if !self.entity_data.is_empty() {
                bundle.add(CSetEntityData::new(entity_id, self.entity_data));
            }

            if !self.attributes.is_empty() {
                bundle.add(CUpdateAttributes::new(entity_id, self.attributes));
            }

            if !self.equipment.is_empty() {
                bundle.add(CSetEquipment::new(entity_id, self.equipment));
            }

            for packet in self.passenger_packets {
                bundle.add(packet);
            }

            if let Some(packet) = self.entity_link_packet {
                bundle.add(packet);
            }
        });
    }
}

fn direct_player_passenger_delta(
    old_passenger_ids: &[i32],
    new_passenger_ids: &[i32],
    get_player: &impl Fn(i32) -> Option<Arc<Player>>,
) -> Vec<i32> {
    let old_passenger_ids = old_passenger_ids.iter().copied().collect::<FxHashSet<_>>();
    let new_passenger_ids = new_passenger_ids.iter().copied().collect::<FxHashSet<_>>();
    old_passenger_ids
        .symmetric_difference(&new_passenger_ids)
        .copied()
        .filter(|entity_id| get_player(*entity_id).is_some())
        .collect()
}

#[cfg(test)]
mod tests;
