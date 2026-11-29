//! Authoritative chunk ticket source storage.

use std::cmp::Ordering;
use std::ptr;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use steel_registry::{REGISTRY, RegistryExt, ticket_type::TicketTypeRef, vanilla_ticket_types};
use steel_utils::saved_data::{SavedDataManager, names as saved_data_names};
use steel_utils::{ChunkPos, Identifier};
use thiserror::Error;

use super::{chunk_ticket::ChunkTicket, chunk_ticket_manager::ChunkTicketLevel};

pub(crate) const PORTAL_TICKET_RADIUS: u8 = 3;
pub(crate) const ENDER_PEARL_TICKET_TIMEOUT_TICKS: i64 =
    vanilla_ticket_types::ENDER_PEARL.timeout();
const ENDER_PEARL_TICKET_RADIUS: u8 = 2;
/// Vanilla `EnderDragonFight` keeps the arena loaded with
/// `addTicketWithRadius(TicketType.DRAGON, new ChunkPos(0, 0), 9)`.
pub(crate) const DRAGON_TICKET_RADIUS: u8 = 9;

type StoredTickets = Vec<StoredChunkTicket>;

/// Persistent chunk ticket saved data.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PersistentChunkTickets {
    #[serde(default, deserialize_with = "deserialize_lenient_tickets")]
    tickets: Vec<PersistentChunkTicket>,
}

/// Decodes the saved ticket list one entry at a time and logs and skips invalid entries.
fn deserialize_lenient_tickets<'de, D>(
    deserializer: D,
) -> Result<Vec<PersistentChunkTicket>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw_entries = Vec::<toml::Value>::deserialize(deserializer)?;
    let mut tickets = Vec::with_capacity(raw_entries.len());
    for (index, raw_entry) in raw_entries.into_iter().enumerate() {
        match raw_entry.try_into::<PersistentChunkTicket>() {
            Ok(ticket) => tickets.push(ticket),
            Err(error) => {
                log::warn!("Ignoring invalid persistent chunk ticket at index {index}: {error}");
            }
        }
    }
    Ok(tickets)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistentChunkTicket {
    #[serde(rename = "type")]
    ticket_type: Identifier,
    chunk_x: i32,
    chunk_z: i32,
    level: u8,
    #[serde(default)]
    ticks_left: i64,
}

/// A persisted chunk ticket entry that cannot be restored and is dropped on load.
#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ChunkTicketStorageLoadError {
    #[error("unknown chunk ticket type `{0}`")]
    UnknownTicketType(Identifier),
    #[error("invalid chunk ticket level {level} for type `{ticket_type}`")]
    InvalidTicketLevel { ticket_type: Identifier, level: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StoredChunkTicket {
    ticket: ChunkTicket,
    timed_generation: Option<u64>,
}

impl StoredChunkTicket {
    const fn new(ticket: ChunkTicket, timed_generation: Option<u64>) -> Self {
        Self {
            ticket,
            timed_generation,
        }
    }

    fn to_persistent(self, pos: ChunkPos) -> Option<PersistentChunkTicket> {
        let ticket_type = self.ticket.ticket_type();
        ticket_type.persist().then(|| PersistentChunkTicket {
            // Saved data owns its registry identifier snapshot.
            ticket_type: ticket_type.key.clone(),
            chunk_x: pos.0.x,
            chunk_z: pos.0.y,
            level: self.ticket.ticket_level().raw(),
            ticks_left: self.ticket.ticks_left(),
        })
    }
}

/// One timed entry observed for the current world-tick expiration pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimedTicketExpiration {
    pos: ChunkPos,
    ticket: ChunkTicket,
    generation: u64,
}

impl TimedTicketExpiration {
    #[must_use]
    pub(crate) const fn pos(self) -> ChunkPos {
        self.pos
    }

    #[must_use]
    pub(crate) const fn can_expire_if_unloaded(self) -> bool {
        self.ticket.ticket_type().can_expire_if_unloaded()
    }
}

#[must_use]
const fn portal_ticket() -> ChunkTicket {
    ChunkTicket::for_full_chunk_radius(&vanilla_ticket_types::PORTAL, PORTAL_TICKET_RADIUS)
}

#[must_use]
/// Vanilla `/forceload`'s ticket: a full-chunk ticket with no timeout that
/// survives a restart.
fn forced_ticket() -> ChunkTicket {
    ChunkTicket::new(
        &vanilla_ticket_types::FORCED,
        ChunkTicketLevel::ENTITY_TICKING_CHUNK,
    )
}

#[must_use]
const fn dragon_ticket() -> ChunkTicket {
    ChunkTicket::for_full_chunk_radius(&vanilla_ticket_types::DRAGON, DRAGON_TICKET_RADIUS)
}

const fn ender_pearl_ticket() -> ChunkTicket {
    ChunkTicket::for_full_chunk_radius(
        &vanilla_ticket_types::ENDER_PEARL,
        ENDER_PEARL_TICKET_RADIUS,
    )
}

/// One materialized source level for a propagation domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceLevelUpdate {
    pub(crate) pos: ChunkPos,
    pub(crate) level: Option<ChunkTicketLevel>,
}

/// Source positions dirtied by one or more storage mutations.
///
/// Positions are present only when canonical source membership changed and may
/// repeat when several mutations are merged.
#[must_use = "dirty source positions must be forwarded to the propagation domains"]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SourceProjectionChanges {
    pub(crate) load_positions: Vec<ChunkPos>,
    pub(crate) simulation_positions: Vec<ChunkPos>,
}

impl SourceProjectionChanges {
    #[must_use]
    pub(crate) const fn is_empty(&self) -> bool {
        self.load_positions.is_empty() && self.simulation_positions.is_empty()
    }

    fn for_ticket(pos: ChunkPos, ticket: ChunkTicket) -> Self {
        let mut changes = Self::default();
        if ticket.loading_level().is_some() {
            changes.load_positions.push(pos);
        }
        if ticket.simulation_level().is_some() {
            changes.simulation_positions.push(pos);
        }
        changes
    }

    pub(crate) fn merge(&mut self, mut other: Self) {
        self.load_positions.append(&mut other.load_positions);
        self.simulation_positions
            .append(&mut other.simulation_positions);
    }
}

/// Owns one logical ticket for each canonical type identity and level.
#[derive(Debug, Default)]
pub(crate) struct ChunkTicketStorage {
    tickets: FxHashMap<ChunkPos, StoredTickets>,
    timed_generation: u64,
    timed_ticket_count: usize,
    keep_dimension_active_count: usize,
}

impl ChunkTicketStorage {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns whether any ticket here carries vanilla's
    /// `FLAG_KEEP_DIMENSION_ACTIVE`.
    ///
    /// Vanilla uses the flag to decide whether a dimension with no players
    /// still counts as active: `/forceload` and player tickets set it, and
    /// `MinecraftServer` skips the "no players, no force-loaded chunks" idle
    /// check for those dimensions.
    #[must_use]
    pub(crate) const fn keeps_dimension_active(&self) -> bool {
        self.keep_dimension_active_count > 0
    }

    /// Returns whether at least one timed ticket is currently tracked.
    #[must_use]
    pub(crate) const fn has_timed_tickets(&self) -> bool {
        self.timed_ticket_count > 0
    }

    /// Loads saved tickets, starting with none if the saved data cannot be read.
    pub(crate) async fn load(saved_data: &SavedDataManager, world: &Identifier) -> Self {
        let persistent = saved_data
            .load_or_default::<PersistentChunkTickets>(saved_data_names::CHUNK_TICKETS)
            .await
            .unwrap_or_else(|error| {
                log::warn!(
                    "Could not load chunk ticket data for world {world}; starting with none: {error}"
                );
                PersistentChunkTickets::default()
            });
        Self::from_persistent(persistent)
    }

    /// Restores registered ticket types from saved data and logs and skips entries that cannot be restored.
    pub(crate) fn from_persistent(persistent: PersistentChunkTickets) -> Self {
        let mut storage = Self::new();
        for persistent_ticket in persistent.tickets {
            let chunk_x = persistent_ticket.chunk_x;
            let chunk_z = persistent_ticket.chunk_z;
            if let Err(error) = storage.add_loaded_persistent_ticket(persistent_ticket) {
                log::warn!(
                    "Ignoring invalid persistent chunk ticket at ({chunk_x}, {chunk_z}): {error}"
                );
            }
        }
        storage
    }

    /// Adds one canonical ticket or refreshes an existing matching type and level.
    pub(crate) fn add_ticket(
        &mut self,
        pos: ChunkPos,
        ticket: ChunkTicket,
    ) -> SourceProjectionChanges {
        let timed_generation = self.generation_for(ticket.ticket_type());
        let tickets = self.tickets.entry(pos).or_default();

        if let Some(stored) = tickets.iter_mut().find(|stored| stored.ticket == ticket) {
            stored.ticket.reset_ticks_left();
            stored.timed_generation = timed_generation;
            return SourceProjectionChanges::default();
        }

        tickets.push(StoredChunkTicket::new(ticket, timed_generation));
        if timed_generation.is_some() {
            self.timed_ticket_count += 1;
        }
        if ticket.ticket_type().should_keep_dimension_active() {
            self.keep_dimension_active_count += 1;
        }
        SourceProjectionChanges::for_ticket(pos, ticket)
    }

    /// Removes the canonical ticket matching `ticket`'s type identity and level.
    pub(crate) fn remove_ticket(
        &mut self,
        pos: ChunkPos,
        ticket: ChunkTicket,
    ) -> SourceProjectionChanges {
        let Some(tickets) = self.tickets.get_mut(&pos) else {
            return SourceProjectionChanges::default();
        };
        let Some(index) = tickets.iter().position(|stored| stored.ticket == ticket) else {
            return SourceProjectionChanges::default();
        };

        let removed = tickets.swap_remove(index);
        if tickets.is_empty() {
            self.tickets.remove(&pos);
        }
        if removed.timed_generation.is_some() {
            self.timed_ticket_count -= 1;
        }
        if removed.ticket.ticket_type().should_keep_dimension_active() {
            self.keep_dimension_active_count -= 1;
        }
        SourceProjectionChanges::for_ticket(pos, removed.ticket)
    }

    /// Returns the strongest loading ticket at `pos`.
    #[must_use]
    pub(crate) fn load_source_level(&self, pos: ChunkPos) -> Option<ChunkTicketLevel> {
        self.tickets.get(&pos).and_then(|tickets| {
            tickets
                .iter()
                .filter_map(|stored| stored.ticket.loading_level())
                .min()
        })
    }

    /// Returns the strongest simulation ticket supported by Steel's tracker at `pos`.
    #[must_use]
    pub(crate) fn simulation_source_level(&self, pos: ChunkPos) -> Option<ChunkTicketLevel> {
        self.tickets.get(&pos).and_then(|tickets| {
            tickets
                .iter()
                .filter_map(|stored| stored.ticket.simulation_level())
                .filter(|level| level.is_block_ticking())
                .min()
        })
    }

    #[must_use]
    pub(crate) fn load_source_update(&self, pos: ChunkPos) -> SourceLevelUpdate {
        SourceLevelUpdate {
            pos,
            level: self.load_source_level(pos),
        }
    }

    #[must_use]
    pub(crate) fn simulation_source_update(&self, pos: ChunkPos) -> SourceLevelUpdate {
        SourceLevelUpdate {
            pos,
            level: self.simulation_source_level(pos),
        }
    }

    /// Enumerates the initial loading sources for propagation tracker seeding.
    #[must_use]
    pub(crate) fn initial_load_sources(&self) -> Vec<SourceLevelUpdate> {
        self.initial_sources(Self::load_source_update)
    }

    /// Enumerates the initial simulation sources for propagation tracker seeding.
    #[must_use]
    pub(crate) fn initial_simulation_sources(&self) -> Vec<SourceLevelUpdate> {
        self.initial_sources(Self::simulation_source_update)
    }

    fn initial_sources(
        &self,
        source_update: fn(&Self, ChunkPos) -> SourceLevelUpdate,
    ) -> Vec<SourceLevelUpdate> {
        let mut sources: Vec<_> = self
            .tickets
            .keys()
            .copied()
            .map(|pos| source_update(self, pos))
            .filter(|update| update.level.is_some())
            .collect();
        sources.sort_unstable_by_key(|update| (update.pos.0.x, update.pos.0.y));
        sources
    }

    /// Adds or refreshes Vanilla's post-portal ticket.
    pub(crate) fn add_or_refresh_portal_ticket(
        &mut self,
        pos: ChunkPos,
    ) -> SourceProjectionChanges {
        self.add_ticket(pos, portal_ticket())
    }

    /// Adds or refreshes Vanilla's in-flight ender pearl ticket.
    pub(crate) fn add_or_refresh_ender_pearl_ticket(
        &mut self,
        pos: ChunkPos,
    ) -> SourceProjectionChanges {
        self.add_ticket(pos, ender_pearl_ticket())
    }

    /// Adds or refreshes vanilla's ender dragon arena ticket.
    ///
    /// `EnderDragonFight.tick` adds this while the fight has players and removes it
    /// when the player list empties, which is what keeps the `-8..=8` arena loaded.
    pub(crate) fn add_or_refresh_dragon_ticket(
        &mut self,
        pos: ChunkPos,
    ) -> SourceProjectionChanges {
        self.add_ticket(pos, dragon_ticket())
    }

    /// Removes vanilla's ender dragon arena ticket.
    pub(crate) fn remove_dragon_ticket(&mut self, pos: ChunkPos) -> SourceProjectionChanges {
        self.remove_ticket(pos, dragon_ticket())
    }

    /// Adds Vanilla's persistent `FORCED` ticket, which is what `/forceload`
    /// uses to keep a chunk loaded across restarts.
    ///
    /// Vanilla `ChunkMap.FORCED_TICKET_LEVEL` is the entity-ticking boundary,
    /// not level zero (which would request a 128-chunk entity-ticking radius).
    pub(crate) fn add_forced_ticket(&mut self, pos: ChunkPos) -> SourceProjectionChanges {
        self.add_ticket(pos, forced_ticket())
    }

    /// Removes the `FORCED` ticket from `pos`, returning both whether a ticket
    /// was removed and the dirty source positions that must be propagated.
    pub(crate) fn remove_forced_ticket_with_changes(
        &mut self,
        pos: ChunkPos,
    ) -> (bool, SourceProjectionChanges) {
        let before = self.tickets.get(&pos).map_or(0, Vec::len);
        let changes = self.remove_ticket(pos, forced_ticket());
        let removed = self.tickets.get(&pos).map_or(0, Vec::len) != before;
        (removed, changes)
    }

    /// Removes the `FORCED` ticket from `pos`.
    ///
    /// Returns whether a ticket was actually removed, so `/forceload remove`
    /// can report the chunks it changed rather than every chunk it was given.
    #[cfg(test)]
    pub(crate) fn remove_forced_ticket(&mut self, pos: ChunkPos) -> bool {
        self.remove_forced_ticket_with_changes(pos).0
    }

    /// Returns whether `pos` carries a `FORCED` ticket.
    #[must_use]
    pub(crate) fn is_forced(&self, pos: ChunkPos) -> bool {
        self.tickets.get(&pos).is_some_and(|tickets| {
            tickets.iter().any(|stored| {
                ptr::eq(
                    stored.ticket.ticket_type(),
                    &raw const vanilla_ticket_types::FORCED,
                )
            })
        })
    }

    /// The number of chunks carrying a `FORCED` ticket.
    #[must_use]
    pub(crate) fn forced_count(&self) -> usize {
        self.tickets
            .values()
            .filter(|tickets| {
                tickets.iter().any(|stored| {
                    ptr::eq(
                        stored.ticket.ticket_type(),
                        &raw const vanilla_ticket_types::FORCED,
                    )
                })
            })
            .count()
    }

    /// Snapshots the exact timed entries eligible for this world-tick pass.
    #[must_use]
    pub(crate) fn timed_ticket_expirations(&self) -> Vec<TimedTicketExpiration> {
        let mut expirations = Vec::new();
        for (&pos, tickets) in &self.tickets {
            expirations.extend(tickets.iter().filter_map(|stored| {
                stored
                    .timed_generation
                    .map(|generation| TimedTicketExpiration {
                        pos,
                        ticket: stored.ticket,
                        generation,
                    })
            }));
        }
        expirations.sort_unstable_by(Self::compare_expirations);
        expirations
    }

    /// Ages unchanged timed entries selected by the current world-tick pass.
    pub(crate) fn tick_timed_tickets(
        &mut self,
        expirations: &[TimedTicketExpiration],
    ) -> SourceProjectionChanges {
        let mut changes = SourceProjectionChanges::default();

        for &expiration in expirations {
            let Some(tickets) = self.tickets.get_mut(&expiration.pos) else {
                continue;
            };
            let Some(index) = tickets.iter().position(|stored| {
                stored.ticket == expiration.ticket
                    && stored.timed_generation == Some(expiration.generation)
            }) else {
                continue;
            };

            tickets[index].ticket.decrease_ticks_left();
            if !tickets[index].ticket.is_timed_out() {
                continue;
            }

            let expired = tickets.swap_remove(index);
            if tickets.is_empty() {
                self.tickets.remove(&expiration.pos);
            }
            if expired.timed_generation.is_some() {
                self.timed_ticket_count -= 1;
            }
            if expired.ticket.ticket_type().should_keep_dimension_active() {
                self.keep_dimension_active_count -= 1;
            }
            changes.merge(SourceProjectionChanges::for_ticket(
                expiration.pos,
                expired.ticket,
            ));
        }

        changes
    }

    /// Converts every active ticket whose type has Vanilla's persist flag.
    #[must_use]
    pub(crate) fn to_persistent(&self) -> PersistentChunkTickets {
        let mut tickets = Vec::new();
        for (&pos, entries) in &self.tickets {
            tickets.extend(
                entries
                    .iter()
                    .filter_map(|stored| stored.to_persistent(pos)),
            );
        }
        tickets.sort_unstable_by(Self::compare_persistent_tickets);
        PersistentChunkTickets { tickets }
    }

    fn add_loaded_persistent_ticket(
        &mut self,
        persistent: PersistentChunkTicket,
    ) -> Result<(), ChunkTicketStorageLoadError> {
        let PersistentChunkTicket {
            ticket_type,
            chunk_x,
            chunk_z,
            level,
            ticks_left,
        } = persistent;
        let Some(ticket_type_ref) = REGISTRY.ticket_types.by_key(&ticket_type) else {
            return Err(ChunkTicketStorageLoadError::UnknownTicketType(ticket_type));
        };
        // Migrate the old Steel FORCED level-zero bug. Otherwise reopening a
        // world could request tens of thousands of chunks from one /forceload.
        let level =
            if ptr::eq(ticket_type_ref, &raw const vanilla_ticket_types::FORCED) && level == 0 {
                ChunkTicketLevel::ENTITY_TICKING_CHUNK.raw()
            } else {
                level
            };
        let Some(ticket_level) = ChunkTicketLevel::new(level) else {
            return Err(ChunkTicketStorageLoadError::InvalidTicketLevel { ticket_type, level });
        };

        let ticket = ChunkTicket::from_saved(ticket_type_ref, ticket_level, ticks_left);
        self.add_loaded_ticket(ChunkPos::new(chunk_x, chunk_z), ticket);
        Ok(())
    }

    fn add_loaded_ticket(&mut self, pos: ChunkPos, ticket: ChunkTicket) {
        let timed_generation = self.generation_for(ticket.ticket_type());
        let tickets = self.tickets.entry(pos).or_default();
        if let Some(stored) = tickets.iter_mut().find(|stored| stored.ticket == ticket) {
            stored.ticket.reset_ticks_left();
            stored.timed_generation = timed_generation;
            return;
        }

        tickets.push(StoredChunkTicket::new(ticket, timed_generation));
        if timed_generation.is_some() {
            self.timed_ticket_count += 1;
        }
        if ticket.ticket_type().should_keep_dimension_active() {
            self.keep_dimension_active_count += 1;
        }
    }

    fn generation_for(&mut self, ticket_type: TicketTypeRef) -> Option<u64> {
        ticket_type
            .has_timeout()
            .then(|| self.allocate_timed_generation())
    }

    fn allocate_timed_generation(&mut self) -> u64 {
        assert_ne!(
            self.timed_generation,
            u64::MAX,
            "timed ticket generation exhausted"
        );
        self.timed_generation += 1;
        self.timed_generation
    }

    fn compare_expirations(
        left: &TimedTicketExpiration,
        right: &TimedTicketExpiration,
    ) -> Ordering {
        (left.pos.0.x, left.pos.0.y)
            .cmp(&(right.pos.0.x, right.pos.0.y))
            .then_with(|| {
                left.ticket
                    .ticket_type()
                    .key
                    .cmp(&right.ticket.ticket_type().key)
            })
            .then_with(|| left.ticket.ticket_level().cmp(&right.ticket.ticket_level()))
    }

    fn compare_persistent_tickets(
        left: &PersistentChunkTicket,
        right: &PersistentChunkTicket,
    ) -> Ordering {
        (left.chunk_x, left.chunk_z)
            .cmp(&(right.chunk_x, right.chunk_z))
            .then_with(|| left.ticket_type.cmp(&right.ticket_type))
            .then_with(|| left.level.cmp(&right.level))
    }

    #[cfg(test)]
    fn ticket_count(&self) -> usize {
        self.tickets.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {

    use steel_registry::{init_vanilla_registry, steel_ticket_types};

    use super::*;

    fn init_registry() {
        let _ = init_vanilla_registry();
    }

    #[test]
    fn forced_ticket_uses_bounded_entity_ticking_level_and_migrates_legacy_zero() {
        init_registry();
        let pos = ChunkPos::new(3, -2);
        let mut storage = ChunkTicketStorage::new();
        let _ = storage.add_forced_ticket(pos);
        assert_eq!(
            storage.load_source_level(pos),
            Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK)
        );
        assert_eq!(
            storage.simulation_source_level(pos),
            Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK)
        );
        assert!(storage.remove_forced_ticket(pos));
        let legacy = PersistentChunkTickets {
            tickets: vec![PersistentChunkTicket {
                ticket_type: Identifier::vanilla_static("forced"),
                chunk_x: 3,
                chunk_z: -2,
                level: 0,
                ticks_left: 0,
            }],
        };
        let mut restored = ChunkTicketStorage::from_persistent(legacy);
        assert_eq!(
            restored.load_source_level(pos),
            Some(ChunkTicketLevel::ENTITY_TICKING_CHUNK)
        );
        assert!(restored.remove_forced_ticket(pos));
    }

    #[test]
    fn keep_dimension_active_follows_the_ticket_flag() {
        init_registry();
        let mut storage = ChunkTicketStorage::new();
        // No tickets at all: the dimension idles.
        assert!(!storage.keeps_dimension_active());

        // A portal ticket carries `FLAG_KEEP_DIMENSION_ACTIVE`, so it keeps the
        // dimension active without any player.
        let pos = ChunkPos::new(0, 0);
        let ticket = portal_ticket();
        let _ = storage.add_ticket(pos, ticket);
        assert!(storage.keeps_dimension_active());

        let _ = storage.remove_ticket(pos, ticket);
        assert!(!storage.keeps_dimension_active());
    }

    #[test]
    fn duplicate_add_refreshes_timeout_without_adding_multiplicity() {
        let mut storage = ChunkTicketStorage::new();
        let pos = ChunkPos::new(2, -3);
        let ticket = portal_ticket();

        let first = storage.add_ticket(pos, ticket);
        let stale_expirations = storage.timed_ticket_expirations();
        let _ = storage.tick_timed_tickets(&stale_expirations);
        let duplicate = storage.add_ticket(pos, ticket);

        assert_eq!(first.load_positions, vec![pos]);
        assert_eq!(first.simulation_positions, vec![pos]);
        assert_eq!(duplicate, SourceProjectionChanges::default());
        assert_eq!(storage.ticket_count(), 1);
        assert_eq!(storage.timed_ticket_expirations().len(), 1);

        let _ = storage.tick_timed_tickets(&stale_expirations);
        assert_eq!(
            storage.tickets[&pos][0].ticket.ticks_left(),
            vanilla_ticket_types::PORTAL.timeout()
        );

        let removal = storage.remove_ticket(pos, ticket);
        assert_eq!(removal.load_positions, vec![pos]);
        assert_eq!(removal.simulation_positions, vec![pos]);
        assert_eq!(storage.ticket_count(), 0);
    }

    #[test]
    fn type_flags_control_projections_persistence_and_expiration() {
        init_registry();
        let mut storage = ChunkTicketStorage::new();
        let load_pos = ChunkPos::new(0, 0);
        let simulation_pos = ChunkPos::new(1, 0);
        let unknown_pos = ChunkPos::new(2, 0);
        let level = ChunkTicketLevel::BLOCK_TICKING_CHUNK;

        let loading = ChunkTicket::new(&vanilla_ticket_types::PLAYER_LOADING, level);
        let simulation = ChunkTicket::new(&vanilla_ticket_types::PLAYER_SIMULATION, level);
        let forced = ChunkTicket::new(&vanilla_ticket_types::FORCED, level);
        let unknown = ChunkTicket::new(&vanilla_ticket_types::UNKNOWN, level);

        assert_eq!(
            storage.add_ticket(load_pos, loading).simulation_positions,
            Vec::new()
        );
        assert_eq!(storage.load_source_level(load_pos), Some(level));
        assert_eq!(storage.simulation_source_level(load_pos), None);

        assert_eq!(
            storage
                .add_ticket(simulation_pos, simulation)
                .load_positions,
            Vec::new()
        );
        assert_eq!(storage.load_source_level(simulation_pos), None);
        assert_eq!(storage.simulation_source_level(simulation_pos), Some(level));

        let _ = storage.add_ticket(load_pos, forced);
        let _ = storage.add_ticket(unknown_pos, unknown);
        assert_eq!(storage.to_persistent().tickets.len(), 1);

        let expirations = storage.timed_ticket_expirations();
        let unknown_expiration = expirations
            .iter()
            .find(|expiration| expiration.pos() == unknown_pos)
            .copied()
            .expect("unknown ticket should be timed");
        assert!(unknown_expiration.can_expire_if_unloaded());

        let portal_pos = ChunkPos::new(3, 0);
        let _ = storage.add_or_refresh_portal_ticket(portal_pos);
        let portal_expiration = storage
            .timed_ticket_expirations()
            .into_iter()
            .find(|expiration| expiration.pos() == portal_pos)
            .expect("portal ticket should be timed");
        assert!(!portal_expiration.can_expire_if_unloaded());

        let pearl_pos = ChunkPos::new(4, 0);
        let _ = storage.add_or_refresh_ender_pearl_ticket(pearl_pos);
        let pearl_expiration = storage
            .timed_ticket_expirations()
            .into_iter()
            .find(|expiration| expiration.pos() == pearl_pos)
            .expect("ender pearl ticket should be timed");
        assert!(!pearl_expiration.can_expire_if_unloaded());
    }

    #[test]
    fn persistence_resolves_registered_type_and_skips_invalid_entries() {
        init_registry();
        let pos = ChunkPos::new(-8, 12);
        let level = ChunkTicketLevel::BLOCK_TICKING_CHUNK;
        let mut storage = ChunkTicketStorage::new();
        let portal = ChunkTicket::from_saved(&vanilla_ticket_types::PORTAL, level, 123);
        let forced = ChunkTicket::new(&vanilla_ticket_types::FORCED, level);
        let internal = ChunkTicket::new(&steel_ticket_types::CHUNK_REQUEST, level);
        let _ = storage.add_ticket(pos, portal);
        let _ = storage.add_ticket(pos, forced);
        let _ = storage.add_ticket(pos, internal);

        let persistent = storage.to_persistent();
        assert_eq!(persistent.tickets.len(), 2);
        let restored = ChunkTicketStorage::from_persistent(persistent);
        assert_eq!(restored.ticket_count(), 2);
        let restored_tickets = &restored.tickets[&pos];
        let forced_ticks_left = restored_tickets
            .iter()
            .find(|stored| {
                ptr::eq(
                    stored.ticket.ticket_type(),
                    &raw const vanilla_ticket_types::FORCED,
                )
            })
            .map(|stored| stored.ticket.ticks_left());
        let portal_ticks_left = restored_tickets
            .iter()
            .find(|stored| {
                ptr::eq(
                    stored.ticket.ticket_type(),
                    &raw const vanilla_ticket_types::PORTAL,
                )
            })
            .map(|stored| stored.ticket.ticks_left());
        assert_eq!(forced_ticks_left, Some(0));
        assert_eq!(portal_ticks_left, Some(123));

        // An unknown ticket type is dropped; a valid entry beside it survives.
        let with_unknown_type = PersistentChunkTickets {
            tickets: vec![
                PersistentChunkTicket {
                    ticket_type: Identifier::new_static("test", "missing"),
                    chunk_x: 0,
                    chunk_z: 0,
                    level: level.raw(),
                    ticks_left: 0,
                },
                PersistentChunkTicket {
                    ticket_type: Identifier::vanilla_static("forced"),
                    chunk_x: 1,
                    chunk_z: 1,
                    level: level.raw(),
                    ticks_left: 0,
                },
            ],
        };
        assert_eq!(
            ChunkTicketStorage::from_persistent(with_unknown_type).ticket_count(),
            1
        );

        // An out-of-range level is dropped.
        let invalid_level = ChunkTicketLevel::MAX.raw() + 1;
        let with_invalid_level = PersistentChunkTickets {
            tickets: vec![PersistentChunkTicket {
                ticket_type: Identifier::vanilla_static("forced"),
                chunk_x: 0,
                chunk_z: 0,
                level: invalid_level,
                ticks_left: 0,
            }],
        };
        assert_eq!(
            ChunkTicketStorage::from_persistent(with_invalid_level).ticket_count(),
            0
        );
    }

    #[test]
    fn persistence_defaults_ticks_and_duplicate_activation_refreshes_timeout() {
        init_registry();
        let pos = ChunkPos::new(2, 3);
        let level = ChunkTicketLevel::FULL_CHUNK;
        let encoded = format!(
            "tickets = [{{ type = \"minecraft:portal\", chunk_x = 2, chunk_z = 3, level = {} }}]",
            level.raw()
        );
        let mut persistent: PersistentChunkTickets =
            toml::from_str(&encoded).expect("ticket data without ticks_left should decode");
        assert_eq!(persistent.tickets[0].ticks_left, 0);

        persistent.tickets.push(PersistentChunkTicket {
            ticket_type: Identifier::vanilla_static("portal"),
            chunk_x: pos.0.x,
            chunk_z: pos.0.y,
            level: level.raw(),
            ticks_left: 20,
        });
        let restored = ChunkTicketStorage::from_persistent(persistent);

        assert_eq!(restored.ticket_count(), 1);
        assert_eq!(
            restored.tickets[&pos][0].ticket.ticks_left(),
            vanilla_ticket_types::PORTAL.timeout()
        );
    }

    #[test]
    fn an_invalid_ticket_entry_is_skipped_without_dropping_the_valid_ones() {
        init_registry();
        let level = ChunkTicketLevel::FULL_CHUNK.raw();
        let document = format!(
            r#"
            [[tickets]]
            type = "minecraft:portal"
            chunk_x = 1
            chunk_z = 2
            level = {level}

            [[tickets]]
            type = "minecraft:portal"
            chunk_x = 3
            level = {level}

            [[tickets]]
            type = "minecraft:portal"
            chunk_x = 4
            chunk_z = 5
            level = {level}
            "#
        );

        let decoded: PersistentChunkTickets =
            toml::from_str(&document).expect("a bad entry must not fail the whole list");

        assert_eq!(decoded.tickets.len(), 2);
        assert_eq!(
            ChunkTicketStorage::from_persistent(decoded).ticket_count(),
            2
        );
    }

    #[test]
    fn a_document_that_is_not_a_ticket_list_fails_to_decode() {
        // The caller (`World::new_with_config_and_encoding_pool`) turns this into
        // empty ticket storage rather than failing the world load.
        assert!(toml::from_str::<PersistentChunkTickets>("tickets = 7").is_err());
        assert!(toml::from_str::<PersistentChunkTickets>("not valid toml").is_err());
    }

    #[test]
    fn timed_decrement_wraps_like_java_long() {
        init_registry();
        let pos = ChunkPos::new(4, 5);
        let persistent = PersistentChunkTickets {
            tickets: vec![PersistentChunkTicket {
                ticket_type: Identifier::vanilla_static("portal"),
                chunk_x: pos.0.x,
                chunk_z: pos.0.y,
                level: ChunkTicketLevel::FULL_CHUNK.raw(),
                ticks_left: i64::MIN,
            }],
        };
        let mut storage = ChunkTicketStorage::from_persistent(persistent);

        let expirations = storage.timed_ticket_expirations();
        let _ = storage.tick_timed_tickets(&expirations);

        assert_eq!(storage.tickets[&pos][0].ticket.ticks_left(), i64::MAX);
    }
}
