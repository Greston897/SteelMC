//! This module contains the `Server` struct, which is the main entry point for the server.
pub mod bans;
pub mod boss_bars;
pub(crate) mod broadcasting;
pub mod datapacks;
/// Tick-polled server jobs.
pub mod jobs;
pub mod mspt_profiler;
mod packet_processor;
mod pregen;
pub mod rcon;
/// The registry cache for the server.
pub mod registry_cache;
mod run_loop;
pub mod schedule;
pub mod scoreboard_sync;
mod service_keys;
mod tick_overload;
/// The tick rate manager for the server.
pub mod tick_rate_manager;
mod tps_bar;
pub mod whitelist;
mod world_tick_workers;
/// Domain-aware loaded world map.
pub mod worlds;

use crate::bootstrap::init_globals;
use crate::chunk::{
    chunk_request::{ChunkRequest, ChunkRequestHandle, ChunkRequestState, ChunkTicketKind},
    status::ChunkStatus,
};
use crate::command::BackgroundCommandResult;
use crate::command::brigadier::CommandSyntaxError;
use crate::command::brigadier::{StringReader, SuggestionError, Suggestions};
use crate::command::execution::SteelContextChain;
use crate::command::execution::{
    CommandExecutionContext, CommandResultCallback, CommandSource, ExecutionCommandSource,
    ExecutionStop,
};
use crate::command::sender::CommandBlockOutput;
use crate::command::sender::{CommandExecutionOwner, CommandSender};
use crate::command::storage::DomainCommandStorage;
use crate::command::{
    COMMAND_REQUESTS_PER_TICK, COMMAND_RESUMPTIONS_PER_TICK, CommandCompletion, CommandDispatcher,
    CommandQueueFull, CommandRegistry, CommandRequest, CommandRequestQueue,
    PendingCommandExecutionQueue, client_permission_event, command_suggestions_packet,
    command_tree_packet, create_registered_dispatcher,
};
#[cfg(any(test, feature = "test-framework"))]
use crate::config::ResolvedDomainConfig;
use crate::config::{ResolvedWorldConfig, RuntimeConfig, WorldsConfig, validate_login_security};
use crate::entity::damage::DamageHistory;
use crate::entity::{
    Entity, EntityBase, PendingWorldChangeToken, RemovalReason, SharedEntity, change_entity_world,
};

use crate::chunk_saver::{ChunkStorage, PersistentEntity, registry::WorldStorageRegistry};
use crate::level_data::{
    DataPackSelection, GameTimeSource, LevelDataManager, RespawnData, WorldGenerationSettings,
};
#[cfg(any(test, feature = "test-framework"))]
use crate::permission::PermissionGroupsConfig;
use crate::permission::{
    PermissionGroupManager, PermissionGroupManagerError, PermissionGroupUpdateError,
    PermissionMetadataExpression, PermissionRuleExpression, PermissionSet, PermissionSubjectIndex,
    PermissionSubjectState,
};
use crate::player::chunk_sender::{ChunkSender, EncodedChunk};
use crate::player::connection::NetworkConnection;
use crate::player::connection::ScheduledPlayPacket;
use crate::player::player_data::{
    PersistentEnderPearl, PersistentPlayerData, PersistentRootVehicle,
};
use crate::player::player_data_storage::{GlobalPlayerData, PlayerDataStorage};
use crate::player::player_inventory::MenuRemovalStatus;
use crate::player::{
    DomainResidenceToken, GameProfile, KnownPlayer, KnownPlayerNameLookup, KnownPlayers, Player,
    ProfileLookupError, ResetReason, is_valid_player_name, lookup_online_profile, offline_uuid,
};
use crate::portal::{
    PortalKind, TeleportPostTransition, TeleportTransition, WorldChangeRequest, WorldSelection,
    end_gateway, end_portal, nether_portal,
};
pub use crate::portal::{PreparedSpawn, WorldEntry};
use crate::scoreboard::DomainScoreboards;
use crate::server::jobs::{FnServerJob, ServerJobContext, ServerJobQueue};
use crate::server::packet_processor::PacketProcessor;
pub(crate) use crate::server::packet_processor::PlayerPacketTransition;
use crate::server::registry_cache::RegistryCache;
use crate::server::service_keys::ServiceKeyStore;
use crate::server::worlds::WorldMap;
use crate::world::player_spawn_finder::{PlayerSpawnSearch, PlayerSpawnSearchPoll};
use crate::world::{PlayerMap, World, WorldConfig};
use crate::worldgen::WorldGeneratorRegistry;
use crate::worldgen::registry::GeneratorOutput;
use crossbeam::queue::SegQueue;
use glam::DVec3;
use rayon::{ThreadPool, ThreadPoolBuilder};
use rustc_hash::{FxHashMap, FxHashSet};
use std::fs::read;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32};
use std::{
    collections::BTreeSet,
    io, mem,
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use steel_crypto::{key_store::KeyStore, signature::ProfileKeyValidator};
use steel_protocol::packet_traits::{ClientPacket, EncodedPacket};
use steel_protocol::packets::game::ReportDetail;
use steel_protocol::packets::game::{
    CCommandSuggestions, CDebugSample, CEntityEvent, CLogin, CLowDiskSpaceWarning,
    CPlayerInfoUpdate, CRemovePlayerInfo, CSetDefaultSpawnPosition, CSystemChat, CTabList,
    CTickingState, CTickingStep, CommonPlayerSpawnInfo, PLAYER_INFO_INIT_ACTIONS, PlayerInfoEntry,
    RelativeMovement,
};
use steel_protocol::utils::ConnectionProtocol;
use steel_registry::vanilla_game_rules::{
    ALLOW_ENTERING_NETHER_USING_PORTALS, IMMEDIATE_RESPAWN, LIMITED_CRAFTING, REDUCED_DEBUG_INFO,
};
use steel_registry::{
    RegistryEntry, dimension_type::DimensionTypeRef, vanilla_dimension_types, vanilla_entities,
};
use steel_utils::{
    BlockPos, ChunkPos, Identifier,
    locks::{AsyncMutex, SyncMutex, SyncRwLock},
    saved_data::names as saved_data_names,
    text::DisplayResolutor,
    threading::{DEBUG_STACK_SIZE, available_worker_threads, pool_sizes_for_available},
    translations,
};
use text_components::{Modifier, TextComponent, format::Color};
use tick_rate_manager::{SprintReport, TickRateManager};
use tokio::sync::oneshot::Receiver;
use tokio::sync::oneshot::channel;
use tokio::{
    runtime::Runtime,
    sync::Notify,
    task::{JoinSet, spawn_blocking},
    time::sleep,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Interval in ticks between tab list updates (20 ticks = 1 second).
const TAB_LIST_UPDATE_INTERVAL: u64 = 20;
/// Interval in ticks between player info broadcasts (600 ticks = 30 seconds).
const SEND_PLAYER_INFO_INTERVAL: u64 = 600;
/// Wall-clock interval between saves of command-owned persistent server data.
/// Matches vanilla's intended five-minute autosave cadence.
const COMMAND_DATA_AUTOSAVE_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
struct TabListTickStats {
    tps: f32,
    /// Duration of the tick that just finished: what the server is doing *now*.
    current_mspt: f32,
    /// Vanilla-style 80/20 exponential average, the number meant for trends.
    recent_mspt: f32,
    average_mspt: f32,
    p95_mspt: f32,
}

impl TabListTickStats {
    fn capture(tick_manager: &TickRateManager) -> Self {
        Self {
            tps: tick_manager.get_tps(),
            current_mspt: tick_manager.get_last_mspt(),
            recent_mspt: tick_manager.get_smoothed_mspt(),
            average_mspt: tick_manager.get_average_mspt(),
            p95_mspt: tick_manager.get_p95(),
        }
    }
}

/// Results from saving every command-owned persistent data set.
pub struct CommandDataSaveResults {
    /// Number of dirty chunks written, or the save error.
    pub chunks: io::Result<usize>,
    /// Number of dirty domain scoreboards written, or the save error.
    pub scoreboards: io::Result<usize>,
    /// Number of dirty domain command-storage values written, or the save error.
    pub storage: io::Result<usize>,
    /// Whether the whitelist was written, or the save error.
    pub whitelist: io::Result<bool>,
    /// Whether the ban lists were written, or the save error.
    pub bans: io::Result<bool>,
}

mod known_players;

use known_players::KnownPlayerCacheState;

/// Tick rate for the chunk sending loop.
const CHUNK_SENDING_TPS: u64 = 20;

/// Work duration at which background chunk work is considered slow.
const SLOW_CHUNK_TICK_THRESHOLD: Duration = Duration::from_millis(50);

/// Pool sizes for one world's Rayon workers, derived from the effective core
/// count so a container is never sized for cores it cannot use.
///
/// An explicit per-pool setting always wins, but it is still capped to the
/// effective core count: spawning more threads than the cgroup quota allows only
/// adds context switches.
fn configured_chunk_generation_threads(
    configured_threads: Option<usize>,
    cores: usize,
) -> Option<usize> {
    cap_positive_thread_count(configured_threads, cores)
}

fn configured_chunk_encoding_threads(
    configured_threads: Option<usize>,
    cores: usize,
) -> Option<usize> {
    cap_positive_thread_count(configured_threads, cores)
}

fn cap_positive_thread_count(configured_threads: Option<usize>, cores: usize) -> Option<usize> {
    let configured_threads = configured_threads.filter(|&threads| threads > 0)?;
    Some(configured_threads.min(cores.max(1)))
}

#[cfg(test)]
mod tests;

/// Builds a server around already loaded worlds without starting any server loops.
///
/// Used by Steel tests and by the Flint test adapter.
#[cfg(any(test, feature = "test-framework"))]
pub async fn test_server_with_worlds_and_config(
    default_domain: String,
    domains: &[ResolvedDomainConfig],
    loaded_worlds: &[Arc<World>],
    player_permission_states: PermissionSubjectIndex,
    config: Arc<RuntimeConfig>,
) -> Result<Arc<Server>, String> {
    let mut worlds = WorldMap::new(default_domain, domains, &[]);
    for world in loaded_worlds {
        worlds.insert(world.key.clone(), Arc::clone(world));
    }
    worlds.validate_game_times()?;
    let scoreboards = DomainScoreboards::load(&worlds)
        .await
        .map_err(|error| format!("test scoreboards should load: {error}"))?;
    let command_storage = DomainCommandStorage::load(&worlds)
        .await
        .map_err(|error| format!("test command storage should load: {error}"))?;
    let player_data_storage = PlayerDataStorage::in_memory();
    let registered_commands = create_registered_dispatcher(CommandRegistry::new())
        .map_err(|error| format!("test commands should register: {error}"))?;
    let command_permission_keys = registered_commands
        .permissions
        .iter()
        .map(|permission| permission.as_str().to_owned())
        .collect();
    let permission_groups = PermissionGroupManager::transient(PermissionGroupsConfig::default())
        .map_err(|error| format!("test permission groups should resolve: {error}"))?;
    let registry_cache = RegistryCache::new(config.compression);
    let chunk_encoding_pool = ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .map_err(|error| format!("test chunk encoding pool should initialize: {error}"))?;
    let service_keys = ServiceKeyStore::new(None)
        .map_err(|error| format!("test services key store should initialize: {error}"))?;
    let damage_history = loaded_worlds
        .first()
        .and_then(|world| world.damage_history.upgrade())
        .ok_or("test worlds must have a live damage history owner")?;
    let shares_history = loaded_worlds.iter().all(|world| {
        world
            .damage_history
            .upgrade()
            .is_some_and(|history| Arc::ptr_eq(&history, &damage_history))
    });
    if !shares_history {
        return Err("test worlds must share the server's history owner".to_owned());
    }

    let server = Arc::new(Server {
        damage_history,
        config,
        permission_groups,
        cancel_token: CancellationToken::new(),
        auto_save_enabled: AtomicBool::new(true),
        key_store: KeyStore::create(),
        registry_cache,
        worlds,
        online_players: PlayerMap::new(),
        player_admissions: SyncMutex::new(FxHashMap::default()),
        player_admission_changed: Notify::new(),
        server_tick_changed: Notify::new(),
        tick_rate_manager: SyncRwLock::new(TickRateManager::new()),
        mspt_profiler: Arc::new(mspt_profiler::MsptProfiler::new()),
        is_overloaded: AtomicBool::new(false),
        overload_tick_count: AtomicU32::new(0),
        tps_bar_enabled: AtomicBool::new(false),
        tps_bar_shown: SyncMutex::new(FxHashSet::default()),
        scoreboards,
        command_storage,
        command_dispatcher: SyncRwLock::new(registered_commands.dispatcher),
        command_permission_keys,
        command_requests: CommandRequestQueue::new(),
        schedules: Arc::new(schedule::ScheduleRegistry::new()),
        function_packs: datapacks::FunctionPacks::default(),
        data_reload_lock: AsyncMutex::new(()),
        whitelist: Arc::new(whitelist::Whitelist::new()),
        bans: Arc::new(bans::BanList::new()),
        boss_bars: Arc::new(boss_bars::BossBarRegistry::new()),
        packet_processor: PacketProcessor::new(),
        chunk_encoding_pool: Arc::new(chunk_encoding_pool),
        jobs: ServerJobQueue::new(),
        player_data_storage,
        player_permission_states: SyncRwLock::new(player_permission_states),
        player_permission_updates: AsyncMutex::new(()),
        known_players: SyncMutex::new(KnownPlayerCacheState::new(KnownPlayers::new())),
        known_player_save_idle: Notify::new(),
        profile_lookup_client: reqwest::Client::new(),
        service_keys: Arc::new(service_keys),
        pending_player_joins: PlayerJoinQueue::new(),
        pending_player_disconnects: PlayerDisconnectQueue::new(),
        pending_world_changes: SyncMutex::new(Vec::new()),
        pending_domain_switches: SyncMutex::new(Vec::new()),
        favicon_cache: OnceLock::new(),
        code_of_conduct: SyncMutex::new(None),
        custom_report_details: SyncMutex::new(Vec::new()),
        player_idle_timeout: AtomicI32::new(0),
    });
    attach_server_to_worlds(&server);
    Ok(server)
}

/// Links every already loaded world back to the server that owns it.
///
/// Worlds are fields of the server, so the `Weak` back-reference can only be
/// filled once the `Arc` exists; startup and the test constructor share this.
pub fn attach_server_to_worlds(server: &Arc<Server>) {
    for world in server.worlds.values() {
        world.attach_server(server);
    }
}

fn apply_default_spawn(player: &Arc<Player>, world: &Arc<World>, spawn: PreparedSpawn) {
    player.base().set_position_local(spawn.position);
    player.set_rotation(spawn.rotation);
    player.restore_game_modes(world.default_gamemode(), None);
    player
        .abilities
        .lock()
        .update_for_game_mode(world.default_gamemode());
}

fn is_allowed_to_enter_portal(source_world: &World, target_world: &World) -> bool {
    is_allowed_to_enter_portal_target(
        is_nether_dimension_type(target_world),
        source_world.get_game_rule(&ALLOW_ENTERING_NETHER_USING_PORTALS),
    )
}

const fn is_allowed_to_enter_portal_target(
    target_is_nether: bool,
    allow_entering_nether_using_portals: bool,
) -> bool {
    if !target_is_nether {
        return true;
    }

    allow_entering_nether_using_portals
}

fn can_teleport_between_worlds(
    entity: &dyn Entity,
    source_world: &World,
    target_world: &World,
    projectile_owner_seen_credits: impl Fn(&uuid::Uuid) -> Option<bool>,
) -> bool {
    if is_end_return_transition(source_world.dimension_type, target_world.dimension_type) {
        return can_entity_return_from_end_to_overworld(entity, projectile_owner_seen_credits);
    }

    true
}

fn is_end_return_transition(
    source_dimension_type: DimensionTypeRef,
    target_dimension_type: DimensionTypeRef,
) -> bool {
    source_dimension_type == &vanilla_dimension_types::THE_END
        && target_dimension_type == &vanilla_dimension_types::OVERWORLD
}

fn is_nether_dimension_type(world: &World) -> bool {
    world.dimension_type == &vanilla_dimension_types::THE_NETHER
}

fn can_entity_return_from_end_to_overworld(
    entity: &dyn Entity,
    projectile_owner_seen_credits: impl Fn(&uuid::Uuid) -> Option<bool>,
) -> bool {
    if entity.entity_type() == &vanilla_entities::ENDER_PEARL
        && entity
            .projectile_owner_uuid()
            .and_then(|uuid| projectile_owner_seen_credits(&uuid))
            == Some(false)
    {
        return false;
    }

    direct_passengers_allow_end_return(entity)
}

fn direct_passengers_allow_end_return(entity: &dyn Entity) -> bool {
    for passenger in entity.passengers() {
        if passenger
            .as_player()
            .is_some_and(|player| !player.has_seen_credits())
        {
            return false;
        }
    }

    true
}

pub(crate) fn local_respawn_data_for_world(world: &World) -> RespawnData {
    let level_data = world.level_data.read();
    let data = level_data.data();
    RespawnData::of(world.key.clone(), data.spawn_pos(), data.spawn.angle, 0.0)
}

fn generation_settings_for_world(
    world_entry: &ResolvedWorldConfig,
    generator_output: &GeneratorOutput,
) -> WorldGenerationSettings {
    WorldGenerationSettings::from_generator_config(
        world_entry.generator_config.generator().clone(),
        &generator_output.config,
        generator_output.dimension_type.key.clone(),
        generator_output.dimension_type.min_y,
        generator_output.dimension_type.height,
    )
}

fn world_config_registries() -> Result<(WorldGeneratorRegistry, WorldStorageRegistry), String> {
    let generator_registry = WorldGeneratorRegistry::new_with_builtins()
        .map_err(|e| format!("failed to initialize world generator registry: {e}"))?;
    let storage_registry = WorldStorageRegistry::new_with_builtins()
        .map_err(|e| format!("failed to initialize world storage registry: {e}"))?;
    Ok((generator_registry, storage_registry))
}

struct DomainPlayerState {
    world: Arc<World>,
    data: DomainPlayerData,
    spawn_chunk_request: ChunkRequestHandle,
}

struct UnpreparedDomainPlayerState {
    world: Arc<World>,
    explicit_target: bool,
    data: UnpreparedDomainPlayerData,
}

enum UnpreparedDomainPlayerData {
    SavedRestored { data: Box<PersistentPlayerData> },
    SavedWithoutLocation { data: Box<PersistentPlayerData> },
    FirstVisit,
}

enum DomainPlayerData {
    SavedRestored {
        data: Box<PersistentPlayerData>,
    },
    SavedWithoutLocation {
        data: Box<PersistentPlayerData>,
        spawn: PreparedSpawn,
    },
    FirstVisit {
        spawn: PreparedSpawn,
    },
}

struct DomainSwitchRequest {
    player: Arc<Player>,
    target_domain: String,
    target_world: Option<Arc<World>>,
    entry: WorldEntry,
    pending_token: PendingWorldChangeToken,
}

/// Failure while atomically editing one player's persisted permission state.
#[derive(Debug, thiserror::Error)]
pub enum PlayerPermissionUpdateError<E> {
    /// The caller rejected the proposed edit.
    #[error("{0}")]
    Edit(E),
    /// The edit assigns a group that is not configured.
    #[error("unknown permission group '{0}'")]
    UnknownGroup(String),
    /// The permission snapshot could not be persisted.
    #[error("failed to update player permissions: {0}")]
    Storage(io::Error),
}

impl<E> From<io::Error> for PlayerPermissionUpdateError<E> {
    fn from(value: io::Error) -> Self {
        Self::Storage(value)
    }
}

mod permissions;

#[cfg(test)]
use permissions::validate_player_permission_group_update;

mod player_admission;
mod player_lifecycle;

pub use player_admission::{DuplicatePlayerWaitError, PlayerJoinReservation};
use player_admission::{PlayerAdmissionState, PlayerDisconnectQueue, PlayerJoinQueue};

mod world_changes;

use jobs::domain_switch::DomainSwitchJob;
use jobs::teleport::{
    EndGatewayTeleportJob, EndPortalTeleportJob, EnderPearlRestoreJob, NetherPortalTeleportJob,
    RootVehicleRestoreJob, WorldSpawnTeleportJob, clear_pending_world_change,
    portal_entity_still_valid,
};

/// The main server struct.
pub struct Server {
    pub(crate) damage_history: Arc<DamageHistory>,
    /// Runtime configuration (view distance, compression, etc.).
    pub config: Arc<RuntimeConfig>,
    /// Runtime permission groups and their persistence boundary.
    pub permission_groups: PermissionGroupManager,
    /// The cancellation token for graceful shutdown.
    pub cancel_token: CancellationToken,
    /// Whether periodic saves run. Vanilla `MinecraftServer.saveEverything`
    /// consults the same flag, toggled by `/save-off` and `/save-on`.
    auto_save_enabled: AtomicBool,
    /// The key store for the server.
    pub key_store: KeyStore,
    /// The registry cache for the server.
    pub registry_cache: RegistryCache,
    /// A list of all the worlds on the server.
    pub worlds: WorldMap,
    /// Players currently connected to the server, independent of world membership.
    pub(crate) online_players: PlayerMap,
    /// UUIDs reserved by a join or disconnect/save lifecycle transition.
    player_admissions: SyncMutex<FxHashMap<Uuid, PlayerAdmissionState>>,
    /// Wakes verified logins waiting for an older session with the same UUID to leave.
    player_admission_changed: Notify,
    /// Wakes connection lifecycle work waiting for a specific server tick.
    server_tick_changed: Notify,
    /// The tick rate manager for the server.
    pub tick_rate_manager: SyncRwLock<TickRateManager>,
    /// Continuous low-overhead MSPT profiler backing `/msptcheck`.
    pub mspt_profiler: Arc<mspt_profiler::MsptProfiler>,
    /// Whether the server is currently overloaded (non-critical work should be deferred).
    /// Set each tick by the run loop; subsystems read this lock-free.
    pub is_overloaded: AtomicBool,
    /// How many consecutive ticks have been overloaded.
    pub overload_tick_count: AtomicU32,
    /// Whether the `/tpsbar` boss bar is enabled server-wide.
    pub tps_bar_enabled: AtomicBool,
    /// Players that already received the `add` action of the `/tpsbar` bar.
    tps_bar_shown: SyncMutex<FxHashSet<Uuid>>,
    /// The number of minutes required for a player to be idle for them to be kicked (timed out) from the server.
    /// If this is equal to 0, no kicking will happen.
    pub player_idle_timeout: AtomicI32,
    /// Command scoreboards isolated by Steel domain.
    pub scoreboards: DomainScoreboards,
    /// Command NBT storage isolated by Steel domain.
    pub(crate) command_storage: DomainCommandStorage,
    /// Saves and dispatches commands to appropriate handlers.
    pub(crate) command_dispatcher: SyncRwLock<CommandDispatcher>,
    /// Steel-owned permission keys exposed for command autocomplete.
    command_permission_keys: Vec<String>,
    /// Command work submitted from connection and console tasks.
    command_requests: CommandRequestQueue,
    /// Commands waiting for their tick, backing `/schedule`.
    pub schedules: Arc<schedule::ScheduleRegistry>,
    /// Runtime directory- and ZIP-pack function resources.
    pub function_packs: datapacks::FunctionPacks,
    /// Serializes preparation and publication across concurrent server reloads.
    data_reload_lock: AsyncMutex<()>,
    /// Login whitelist, backing `/whitelist`.
    pub whitelist: Arc<whitelist::Whitelist>,
    /// Player and address bans, backing `/ban`, `/banip`, `/pardon` and `/banlist`.
    pub bans: Arc<bans::BanList>,
    /// Custom boss bars, backing `/bossbar`.
    pub boss_bars: Arc<boss_bars::BossBarRegistry>,
    /// Decoded serverbound play packets handled during the inter-tick phase.
    packet_processor: PacketProcessor,
    /// Dedicated worker pool for CPU-heavy chunk persistence and packet encoding.
    chunk_encoding_pool: Arc<ThreadPool>,
    /// Jobs resumed from a known point in the server game tick.
    pub jobs: ServerJobQueue,
    /// Player data storage for saving/loading player state.
    pub player_data_storage: PlayerDataStorage,
    /// Persisted permission state indexed by player UUID.
    player_permission_states: SyncRwLock<PermissionSubjectIndex>,
    /// Serializes persistence and cache publication for player permission edits.
    player_permission_updates: AsyncMutex<()>,
    /// Player identities and coalesced persistence state.
    known_players: SyncMutex<KnownPlayerCacheState>,
    /// Wakes shutdown when the single known-player save worker becomes idle.
    known_player_save_idle: Notify,
    /// HTTP client used by online-mode name-to-profile lookups.
    profile_lookup_client: reqwest::Client,
    /// Cached Mojang service keys used to validate player-key certificates.
    service_keys: Arc<ServiceKeyStore>,
    /// Player joins prepared by async I/O and finalized at the game tick safe point.
    pending_player_joins: PlayerJoinQueue,
    /// Disconnected players waiting to be detached at the next game tick safe point.
    pending_player_disconnects: PlayerDisconnectQueue,
    /// Queued world changes to process after the tick.
    pub pending_world_changes: SyncMutex<Vec<(SharedEntity, WorldChangeRequest)>>,
    /// Queued domain switches to process after world ticks.
    pending_domain_switches: SyncMutex<Vec<DomainSwitchRequest>>,
    /// Cached raw PNG favicon bytes loaded once on first request.
    favicon_cache: OnceLock<Option<Arc<[u8]>>>,
    /// Optional MC 26.3 server code of conduct presented during Configuration.
    code_of_conduct: SyncMutex<Option<String>>,
    /// Custom key/value pairs attached to client crash & chat reports.
    custom_report_details: SyncMutex<Vec<ReportDetail>>,
}

struct GameTickTaskGuard {
    server: Arc<Server>,
    cancel_token: CancellationToken,
}

impl GameTickTaskGuard {
    const fn new(server: Arc<Server>, cancel_token: CancellationToken) -> Self {
        Self {
            server,
            cancel_token,
        }
    }
}

impl Drop for GameTickTaskGuard {
    fn drop(&mut self) {
        self.server.packet_processor.stop();
        self.cancel_token.cancel();
    }
}

fn prepared_resources_summary(resources: &datapacks::DataResourceSnapshot) -> String {
    format!(
        "{} recipes, {} loot tables ({} runtime), {} advancements",
        resources.recipes.len(),
        resources.loot_tables.len(),
        resources.loot_tables.overlay_len(),
        resources.advancements.advancements().len(),
    )
}

impl Server {
    /// The worker pool used for chunk encoding and persistence.
    ///
    /// Exposed so the chunk-sending tick can fan a whole wave of per-player
    /// batches across every encoding worker instead of encoding players one
    /// after another on the tick thread.
    #[must_use]
    pub const fn chunk_encoding_pool(&self) -> &Arc<ThreadPool> {
        &self.chunk_encoding_pool
    }

    /// Returns the server's raw PNG favicon bytes, reading from disk at most once.
    #[must_use]
    pub fn cached_favicon_png(&self) -> Option<&Arc<[u8]>> {
        self.favicon_cache
            .get_or_init(|| {
                if !self.config.use_favicon {
                    return None;
                }
                read(&self.config.favicon)
                    .ok()
                    .filter(|png| !png.is_empty())
                    .map(Arc::from)
            })
            .as_ref()
    }

    /// The online player with `uuid`, if any.
    #[must_use]
    pub fn player_by_uuid(&self, uuid: Uuid) -> Option<Arc<Player>> {
        self.online_players.get_by_uuid(&uuid)
    }

    /// Captures live runtime context (players, overload state, per-world
    /// chunk/entity counts) for `/msptcheck` diagnostic exports.
    #[must_use]
    pub fn mspt_server_context(&self) -> mspt_profiler::MsptServerContext {
        let mut worlds = Vec::with_capacity(self.worlds.len());
        for world in self.worlds.values() {
            worlds.push((
                world.key.to_string(),
                world.chunk_map.loaded_chunk_count(),
                world.entity_manager().ticking_entity_count(),
                world.players.len(),
            ));
        }
        worlds.sort_by(|a, b| a.0.cmp(&b.0));
        mspt_profiler::MsptServerContext {
            online_players: self.online_players.len(),
            is_overloaded: self.is_overloaded.load(Relaxed),
            overload_ticks: self.overload_tick_count.load(Relaxed),
            worlds,
        }
    }

    /// Reloads the data-driven server state that can change at runtime.
    ///
    /// Vanilla `/reload` rebuilds its reloadable registry layer and updates
    /// tags, functions and connected players. Reload publishes function
    /// snapshots atomically via `ArcSwap`; runtime registries (recipes, loot
    /// tables, advancements, tags) are also swapped atomically so the tick
    /// thread never blocks and never observes a partially-written registry.
    /// All pack discovery and parsing happens off the tick thread via
    /// `spawn_blocking`.
    ///
    /// # Errors
    ///
    /// Returns the underlying validation error when the reloaded files are
    /// invalid. Each function-resource snapshot is published atomically, but
    /// permission groups and per-world rules are separate reload participants;
    /// this is not yet vanilla's transactional reload of all data registries.
    pub async fn reload_data_driven_state(self: &Arc<Self>) -> Result<String, String> {
        let _reload = self.data_reload_lock.lock().await;
        let mut reloaded = Vec::new();
        let prepared_functions = self.function_packs.prepare_reload().await?;

        // Steel also reloads level.toml game rules. Copy paths briefly under
        // the level-data locks, then perform all I/O and parsing off-thread.
        let worlds: Vec<Arc<World>> = self
            .worlds
            .iter()
            .map(|(_, world)| Arc::clone(world))
            .collect();
        let paths: Vec<_> = worlds
            .iter()
            .map(|world| {
                let path = world
                    .level_data
                    .read()
                    .game_rules_path()
                    .map(Path::to_path_buf);
                (Arc::clone(world), path)
            })
            .collect();
        let prepared = spawn_blocking(move || {
            paths
                .into_iter()
                .map(|(world, path)| {
                    let rules = path
                        .as_deref()
                        .map(LevelDataManager::prepare_game_rules)
                        .transpose()
                        .map_err(|error| format!("game rules for {}: {error}", world.key))?
                        .flatten();
                    Ok((world, rules))
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .await
        .map_err(|error| format!("game-rule loading task: {error}"))??;

        // This Steel-specific participant validates and swaps itself; no
        // function or game-rule changes are applied if it fails.
        match self.permission_groups.reload_from_store().await {
            Ok(true) => reloaded.push(format!(
                "{} permission group(s)",
                self.permission_groups.group_names().len()
            )),
            Ok(false) => reloaded.push("permission groups (no store)".to_owned()),
            Err(error) => return Err(format!("permission groups: {error}")),
        }
        // Vanilla `ReloadCommand` finishes by pushing the rebuilt tag list to
        // every connected client (`ClientboundUpdateTagsPacket`), because a
        // tag the client already resolved (tool tiers, enchantment lists) would
        // otherwise stay stale until the next reconfiguration.
        let resources = prepared_functions
            .as_ref()
            .map(|prepared| prepared_resources_summary(&prepared.resources));
        let functions =
            prepared_functions.map_or(0, |prepared| self.function_packs.publish_prepared(prepared));
        if let Some(resources) = resources {
            reloaded.push(resources);
        }
        let resources = self.data_resources();
        let advancements = Arc::clone(&resources.advancements);
        let tags_packet = self.registry_cache.reload_tags_packet();
        self.online_players.iter_players(|_, player| {
            player.connection.send_encoded((*tags_packet).clone());
            player.advancements.lock().reconcile(&advancements);
            player.install_recipe_generation(&resources.recipes);
            player.refresh_recipe_results();
            let recipe_packets = player.recipe_book.lock().reconcile_in(&resources.recipes);
            let (add, update, settings) = recipe_packets.in_order();
            player.send_packet(add.clone());
            player.send_packet(update.clone());
            player.send_packet(settings.clone());
            self.resend_player_permission_context(player);
            true
        });
        // Vanilla writes the selected pack ids back into the primary level data
        // during a reload; keep Steel's persisted selection in step.
        self.persist_pack_selection(&self.function_packs.selection());
        reloaded.push(format!(
            "{functions} data-pack function(s) and function tags"
        ));
        let mut changed_rules = 0_usize;
        for (world, rules) in prepared {
            if let Some(rules) = rules {
                let changed = world.level_data.write().apply_game_rules(rules);
                changed_rules += changed;
                if changed > 0 {
                    world.sync_client_game_rules();
                }
            }
        }
        reloaded.push(format!(
            "{changed_rules} game rule(s) across {} world(s)",
            worlds.len()
        ));

        reloaded.push(format!(
            "registry tags pushed to {} client(s)",
            self.online_players.len()
        ));
        Ok(format!("Reloaded: {}", reloaded.join(", ")))
    }

    /// Loads one coherent generation of typed recipes, loot tables, and advancements.
    #[must_use]
    pub fn data_resources(&self) -> Arc<datapacks::DataResourceSnapshot> {
        self.function_packs.data_resources()
    }

    /// The names of every registered top-level command, sorted.
    ///
    /// `/help` lists these; the list lives behind the dispatcher's lock, so it
    /// is copied rather than borrowed.
    #[must_use]
    pub fn command_names(&self) -> Vec<String> {
        self.command_dispatcher.read().command_names()
    }

    /// Returns the current server tick number.
    pub fn current_tick(&self) -> u64 {
        self.tick_rate_manager.read().tick_count
    }

    /// Waits until the server reaches `target_tick`.
    pub async fn wait_until_tick(&self, target_tick: u64) {
        loop {
            let tick_changed = self.server_tick_changed.notified();
            tokio::pin!(tick_changed);
            tick_changed.as_mut().enable();

            if self.current_tick() >= target_tick {
                return;
            }

            tick_changed.await;
        }
    }

    pub(crate) fn permission_rule_suggestions(&self) -> Vec<String> {
        let mut suggestions = self
            .command_permission_keys
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        let config = self.permission_groups.config_snapshot();
        for group in config.groups.values() {
            suggestions.extend(group.allow.iter().cloned());
            suggestions.extend(group.deny.iter().cloned());
        }
        for (_, state) in self.player_permission_states.read().entries() {
            suggestions.extend(state.overrides().entries().iter().map(|entry| {
                PermissionRuleExpression::new(entry.key().clone(), entry.context().clone())
                    .to_string()
            }));
        }
        suggestions.into_iter().collect()
    }

    pub(crate) fn permission_metadata_suggestions(&self) -> Vec<String> {
        let mut suggestions = BTreeSet::new();
        let config = self.permission_groups.config_snapshot();
        for group in config.groups.values() {
            suggestions.extend(group.metadata.iter().map(|rule| rule.key.clone()));
        }
        for (_, state) in self.player_permission_states.read().entries() {
            suggestions.extend(state.metadata_overrides().entries().iter().map(|entry| {
                PermissionMetadataExpression::new(entry.key().clone(), entry.context().clone())
                    .to_string()
            }));
        }
        suggestions.into_iter().collect()
    }

    /// Creates a new server with only Steel's built-in commands.
    pub async fn new(
        chunk_runtime: Arc<Runtime>,
        cancel_token: CancellationToken,
        config: RuntimeConfig,
        worlds_config: WorldsConfig,
        permission_groups: PermissionGroupManager,
    ) -> Result<Self, String> {
        Self::new_with_commands(
            chunk_runtime,
            cancel_token,
            config,
            worlds_config,
            permission_groups,
            CommandRegistry::new(),
        )
        .await
    }

    /// Creates a new server and atomically merges startup command extensions after built-ins.
    #[expect(
        clippy::too_many_lines,
        reason = "server initialization is a single cohesive flow"
    )]
    pub async fn new_with_commands(
        chunk_runtime: Arc<Runtime>,
        cancel_token: CancellationToken,
        config: RuntimeConfig,
        worlds_config: WorldsConfig,
        permission_groups: PermissionGroupManager,
        command_registry: CommandRegistry,
    ) -> Result<Self, String> {
        validate_login_security(config.online_mode, config.encryption).map_err(str::to_owned)?;
        let config = Arc::new(config);
        init_globals();
        log::info!(
            "SteelMC is not affiliated with Mojang or Microsoft. Use is subject to the Minecraft EULA: https://aka.ms/MinecraftEULA"
        );

        // Authlib starts this fetch alongside server initialization and waits on first use.
        // It runs whatever the login mode, because `handle_chat_session_update` reads these
        // keys with no online-mode gate, as vanilla does.
        let service_keys = Arc::new(
            ServiceKeyStore::new(config.services_server.as_deref())
                .map_err(|error| format!("failed to configure Minecraft services keys: {error}"))?,
        );
        let service_keys_ready = service_keys.start(cancel_token.clone());

        let registry_cache = RegistryCache::new(config.compression);

        let (generator_registry, storage_registry) = world_config_registries()?;
        let resolved_worlds = worlds_config
            .validate_and_resolve(&generator_registry, &storage_registry)
            .map_err(|e| format!("failed to validate worlds.toml: {e}"))?;

        let mut world_storage = storage_registry.resolve_worlds(&resolved_worlds)?;

        // The configured core count is an upper bound: inside a cgroup-limited
        // container the pools must shrink to the quota even when the config asks
        // for more, otherwise every CPU-bound pool oversubscribes the quota.
        // `config` arrives behind an `Arc`, so clamp a copy rather than the shared value.
        let mut clamped = RuntimeConfig::clone(&config);
        clamped.clamp_cores_to_available(available_worker_threads());
        let config = Arc::new(clamped);

        let pools = pool_sizes_for_available(config.cores);
        let generation_pool: Arc<ThreadPool> = Arc::new({
            let mut builder = ThreadPoolBuilder::new().thread_name(|i| format!("rayon-gen-{i}"));
            let generation_threads =
                configured_chunk_generation_threads(config.chunk_generation_threads, config.cores)
                    .unwrap_or(pools.chunk_generation);
            builder = builder.num_threads(generation_threads);
            // Debug builds have deep call chains in density functions that overflow the default 2 MB stack
            if cfg!(debug_assertions) {
                builder = builder.stack_size(DEBUG_STACK_SIZE);
            }
            builder
                .build()
                .map_err(|e| format!("failed to create generation thread pool: {e}"))?
        });
        let chunk_encoding_pool = Arc::new({
            let mut builder =
                ThreadPoolBuilder::new().thread_name(|i| format!("rayon-chunk-encode-{i}"));
            let encoding_threads =
                configured_chunk_encoding_threads(config.chunk_encoding_threads, config.cores)
                    .unwrap_or(pools.chunk_encoding);
            builder = builder.num_threads(encoding_threads);
            builder
                .build()
                .map_err(|e| format!("failed to create chunk encoding thread pool: {e}"))?
        });

        let player_data_storage = PlayerDataStorage::from_selection(
            resolved_worlds.save_path.clone(),
            &resolved_worlds.player_storage,
        )
        .await
        .map_err(|e| format!("failed to create player data storage: {e}"))?;
        // Groups and per-player rules load from `permissions.json`, operators from
        // vanilla `ops.json`. Both are reconciled once the server handle exists,
        // before any player can join.
        let player_permission_states = PermissionSubjectIndex::new();
        let known_players = player_data_storage
            .load_known_players()
            .await
            .map_err(|error| format!("failed to load known players: {error}"))?;
        let mut worlds = WorldMap::new(
            resolved_worlds.default_domain.clone(),
            &resolved_worlds.domains,
            &resolved_worlds.worlds,
        );

        let damage_history = Arc::new(DamageHistory::default());
        let mut construct_world = async |world_entry: &ResolvedWorldConfig,
                                         game_time_source: GameTimeSource|
               -> Result<Arc<World>, String> {
            let storage_output = world_storage
                .remove(&world_entry.key)
                .ok_or_else(|| format!("world {} has no resolved storage", world_entry.key))?;
            let world_seed = LevelDataManager::load_seed_or_default(
                storage_output.level_data_path.as_deref(),
                world_entry.seed,
            )
            .await
            .map_err(|e| {
                format!(
                    "failed to load level data seed for {}: {e}",
                    world_entry.key
                )
            })?;
            let generator_output = generator_registry
                .create(
                    storage_output.level_data_path.as_deref(),
                    &world_entry.generator_config,
                    world_seed,
                    Arc::clone(&generation_pool),
                )
                .map_err(|e| format!("failed to create generator for {}: {e}", world_entry.key))?;
            let generation_settings = generation_settings_for_world(world_entry, &generator_output);
            let world = World::new_with_config_and_encoding_pool(
                Arc::clone(&chunk_runtime),
                world_entry.key.clone(),
                generator_output.dimension_type,
                world_seed,
                WorldConfig {
                    server: OnceLock::new(),
                    damage_history: Arc::clone(&damage_history),
                    game_time_source,
                    storage: storage_output.storage,
                    level_data_path: storage_output
                        .level_data_path
                        .map(|path| path.to_string_lossy().into_owned()),
                    generator: Arc::new(generator_output.generator),
                    generation_settings,
                    view_distance: config.view_distance,
                    simulation_distance: config.simulation_distance,
                    max_chained_neighbor_updates: config.max_chained_neighbor_updates,
                    compression: config.compression,
                    is_flat: generator_output.is_flat,
                    sea_level: generator_output.sea_level,
                    default_gamemode: world_entry.default_gamemode,
                    difficulty: world_entry.difficulty,
                },
                Arc::clone(&generation_pool),
                Arc::clone(&chunk_encoding_pool),
            )
            .await
            .map_err(|e| format!("failed to create world {}: {e}", world_entry.key))?;
            world
                .initialize_spawn_if_needed()
                .await
                .map_err(|e| format!("failed to initialize spawn for {}: {e}", world_entry.key))?;
            world.set_performance_config(config.performance);
            Ok(world)
        };
        for domain in &resolved_worlds.domains {
            let primary_config = resolved_worlds
                .worlds
                .iter()
                .find(|world| world.key == domain.default_world && world.domain == domain.name)
                .ok_or_else(|| {
                    format!(
                        "domain {} has no configured primary {}",
                        domain.name, domain.default_world
                    )
                })?;
            let primary = construct_world(primary_config, GameTimeSource::Primary).await?;
            let clock = Arc::clone(&primary.game_time);
            // Vanilla shares one `GameRules` instance across all dimensions in a domain;
            // seed derived dimensions (Nether, End) from the domain primary world on load.
            let primary_game_rules = primary.level_data.read().data().game_rules_values.clone();
            worlds.insert(primary_config.key.clone(), primary);
            for world_entry in resolved_worlds
                .worlds
                .iter()
                .filter(|world| world.domain == domain.name && world.key != domain.default_world)
            {
                let world =
                    construct_world(world_entry, GameTimeSource::Derived(Arc::clone(&clock)))
                        .await?;
                world.level_data.write().data_mut().game_rules_values = primary_game_rules.clone();
                worlds.insert(world_entry.key.clone(), world);
            }
        }
        worlds.validate_game_times()?;

        let scoreboards = DomainScoreboards::load(&worlds)
            .await
            .map_err(|error| format!("failed to load domain scoreboards: {error}"))?;
        let command_storage = DomainCommandStorage::load(&worlds)
            .await
            .map_err(|error| format!("failed to load domain command storage: {error}"))?;
        let registered_commands = create_registered_dispatcher(command_registry)
            .map_err(|error| format!("failed to register commands: {error}"))?;
        let command_permission_keys = registered_commands
            .permissions
            .into_iter()
            .map(|permission| permission.as_str().to_owned())
            .collect();

        // Steel finishes the initial attempt before opening its listener, except offline,
        // where `enforces_secure_chat` needs online mode so nothing acts on the result.
        if config.online_mode && service_keys_ready.await.is_err() {
            log::error!("Minecraft services key fetch task stopped before its initial attempt");
        }

        // Vanilla keeps the pack selection in the primary world's `level.dat`;
        // Steel's analogue is the primary world's `level.toml`.
        let pack_selection = worlds
            .server_default_world()
            .map_or_else(DataPackSelection::default, |world| {
                world.level_data.read().data().data_packs.clone()
            });

        let server = Arc::new(Server {
            damage_history,
            config,
            permission_groups,
            cancel_token,
            auto_save_enabled: AtomicBool::new(true),
            key_store: KeyStore::create(),
            worlds,
            online_players: PlayerMap::new(),
            player_admissions: SyncMutex::new(FxHashMap::default()),
            player_admission_changed: Notify::new(),
            server_tick_changed: Notify::new(),
            registry_cache,
            tick_rate_manager: SyncRwLock::new(TickRateManager::new()),
            mspt_profiler: Arc::new(mspt_profiler::MsptProfiler::new()),
            is_overloaded: AtomicBool::new(false),
            overload_tick_count: AtomicU32::new(0),
            tps_bar_enabled: AtomicBool::new(false),
            tps_bar_shown: SyncMutex::new(FxHashSet::default()),
            player_idle_timeout: AtomicI32::new(0),
            scoreboards,
            command_storage,
            schedules: Arc::new(schedule::ScheduleRegistry::new()),
            function_packs: datapacks::FunctionPacks::from_root(
                &resolved_worlds.save_path.join("datapacks"),
                pack_selection,
            ),
            data_reload_lock: AsyncMutex::new(()),
            whitelist: Arc::new(whitelist::Whitelist::new()),
            bans: Arc::new(bans::BanList::new()),
            boss_bars: Arc::new(boss_bars::BossBarRegistry::new()),
            command_dispatcher: SyncRwLock::new(registered_commands.dispatcher),
            command_permission_keys,
            command_requests: CommandRequestQueue::new(),
            packet_processor: PacketProcessor::new(),
            chunk_encoding_pool,
            jobs: ServerJobQueue::new(),
            player_data_storage,
            player_permission_states: SyncRwLock::new(player_permission_states),
            player_permission_updates: AsyncMutex::new(()),
            known_players: SyncMutex::new(KnownPlayerCacheState::new(known_players)),
            known_player_save_idle: Notify::new(),
            profile_lookup_client: reqwest::Client::new(),
            service_keys,
            pending_player_joins: PlayerJoinQueue::new(),
            pending_player_disconnects: PlayerDisconnectQueue::new(),
            pending_world_changes: SyncMutex::new(vec![]),
            pending_domain_switches: SyncMutex::new(vec![]),
            favicon_cache: OnceLock::new(),
            code_of_conduct: SyncMutex::new(None),
            custom_report_details: SyncMutex::new(vec![]),
        });
        // Whitelist and bans live in world saved data, so they are read once the
        // server handle exists and its worlds are reachable.
        server
            .load_access_lists()
            .await
            .map_err(|error| format!("failed to load whitelist and bans: {error}"))?;
        // `permissions.json` wins over the packaged defaults when it exists, and
        // `ops.json` decides who is an operator. Publishing both files here keeps
        // a restart from silently revoking an operator.
        server
            .load_permission_state()
            .await
            .map_err(|error| format!("failed to load permissions.json/ops.json: {error}"))?;
        // The caller wraps the returned server in `Arc` and only then links it
        // into the worlds, so this stays a plain `Server` and the `Arc` built
        // for the startup-only work above is unwrapped here.
        Arc::try_unwrap(server).map_err(|_| "server Arc was cloned during startup".to_owned())
    }

    /// Returns the current player-certificate validator, if service keys are available.
    pub fn profile_key_signature_validator(&self) -> Option<Arc<ProfileKeyValidator>> {
        self.service_keys.profile_key_validator()
    }

    /// Returns whether secure chat can currently be enforced.
    #[must_use]
    pub fn enforces_secure_chat(&self) -> bool {
        self.config.enforce_secure_chat
            && self.config.online_mode
            && self.profile_key_signature_validator().is_some()
    }

    /// Saves all dirty domain command storage through domain default worlds.
    pub async fn save_command_storage(&self) -> io::Result<usize> {
        self.command_storage.save(&self.worlds).await
    }

    /// Vanilla `MinecraftServer.sampleDebug`: sends one `debug_sample` tick
    /// sample to every operator that subscribed to it.
    ///
    /// The subscription ids come straight from the client (`0` tick time, `1`
    /// chunk task time, …). Vanilla samples only the tick-time id itself, so a
    /// client that opened the debug chart gets a moving graph instead of an
    /// empty one; the other ids have no sampler in Steel and are skipped rather
    /// than sent as zeroes.
    pub fn send_debug_samples(&self, tick_duration_nanos: u64) {
        /// Vanilla `DebugSampleType.TICK_TIME.ordinal()`.
        const TICK_TIME_SAMPLE: i32 = 0;

        let mut subscribers: Vec<Arc<Player>> = Vec::new();
        self.online_players.iter_players(|_, player| {
            if player.has_debug_subscription(TICK_TIME_SAMPLE) {
                subscribers.push(Arc::clone(player));
            }
            true
        });

        if subscribers.is_empty() {
            return;
        }

        let packet = CDebugSample {
            // A tick cannot run longer than `i64::MAX` nanoseconds (292 years);
            // the saturating cast keeps the encoding total.
            sample: vec![tick_duration_nanos.min(i64::MAX as u64) as i64],
            debug_sample_type: TICK_TIME_SAMPLE,
        };
        for player in subscribers {
            player.send_packet(packet.clone());
        }
    }

    /// Vanilla `DedicatedServer.sendLowDiskSpaceWarning`.
    ///
    /// A client that receives `low_disk_space_warning` shows the
    /// `SystemToast.onLowDiskSpace` toast, so this is the only way an operator
    /// learns that the world directory is filling up before the writes start
    /// failing for good.
    ///
    /// Vanilla gates it on `LevelStorageAccess.checkForLowDiskSpace`, i.e. the
    /// free space of the save root. Rust's `io::Error` cannot name that without
    /// a `statvfs` binding (adding one is impossible here: the sandbox has no
    /// crates.io), so Steel checks the error the OS actually returned —
    /// `ErrorKind::StorageFull` is set from `ENOSPC` on every unix and from
    /// `ERROR_DISK_FULL`/`ERROR_HANDLE_DISK_FULL` on Windows.
    pub fn send_low_disk_space_warning(&self, error: &io::Error) {
        if error.kind() != io::ErrorKind::StorageFull {
            return;
        }

        let mut warned = 0usize;
        self.online_players.iter_players(|_, player| {
            if player.is_operator() {
                player.send_packet(CLowDiskSpaceWarning {});
                warned += 1;
            }
            true
        });
        log::warn!(
            "The world directory is out of space; warned {warned} operator(s). \
             Free disk space to avoid losing world data."
        );
    }

    /// Saves every loaded world (vanilla `ServerLevel.save`).
    ///
    /// Returns the number of written chunks and the first error, so `/save-all`
    /// and the autosave can report a failing disk instead of silently claiming
    /// success.
    pub async fn save_world_chunks(&self) -> io::Result<usize> {
        let mut saved = 0usize;
        for world in self.worlds.values() {
            match world.save().await {
                Ok(count) => saved = saved.saturating_add(count),
                Err(error) => {
                    // Vanilla `MinecraftServer.reportChunkSaveFailure` warns the
                    // operators before the error reaches the command output.
                    self.send_low_disk_space_warning(&error);
                    return Err(error);
                }
            }
        }
        Ok(saved)
    }

    /// Saves all command-owned persistent data while allowing each data set to fail independently.
    ///
    /// Vanilla `MinecraftServer.saveEverything` writes the loaded chunks *and*
    /// the command-owned data. Steel used to reach the chunk half only through
    /// `World::cleanup` at shutdown, so everything built since the last restart
    /// survived `/save-all` and the autosave only in memory.
    pub async fn save_command_data(&self) -> CommandDataSaveResults {
        CommandDataSaveResults {
            chunks: self.save_world_chunks().await,
            scoreboards: self.scoreboards.save(&self.worlds).await,
            storage: self.save_command_storage().await,
            whitelist: self.save_whitelist().await,
            bans: self.save_bans().await,
        }
    }

    /// Whether automatic saves are currently enabled.
    #[must_use]
    pub fn is_auto_save_enabled(&self) -> bool {
        self.auto_save_enabled.load(Relaxed)
    }

    /// Enables or disables automatic saves, as `/save-on` and `/save-off` do.
    pub fn set_auto_save_enabled(&self, enabled: bool) {
        self.auto_save_enabled.store(enabled, Relaxed);
    }

    /// Writes the whitelist through the overworld's saved data.
    ///
    /// Vanilla keeps `whitelist.json` beside the server jar; Steel writes it with
    /// the other world-owned data so one world directory is self-contained.
    pub async fn save_whitelist(&self) -> io::Result<bool> {
        let Some(world) = self.worlds.server_default_world() else {
            return Ok(false);
        };
        world
            .saved_data
            .save(saved_data_names::WHITELIST, &self.whitelist.to_saved())
            .await?;
        Ok(true)
    }

    /// Writes the ban lists through the overworld's saved data.
    pub async fn save_bans(&self) -> io::Result<bool> {
        let Some(world) = self.worlds.server_default_world() else {
            return Ok(false);
        };
        world
            .saved_data
            .save(saved_data_names::BANS, &self.bans.to_saved())
            .await?;
        Ok(true)
    }

    /// Loads the whitelist and ban lists that a previous run persisted.
    pub async fn load_access_lists(&self) -> io::Result<()> {
        let Some(world) = self.worlds.server_default_world() else {
            return Ok(());
        };
        let whitelist = world
            .saved_data
            .load_or_default(saved_data_names::WHITELIST)
            .await?;
        self.whitelist.apply_saved(whitelist);
        let bans = world
            .saved_data
            .load_or_default(saved_data_names::BANS)
            .await?;
        self.bans.apply_saved(bans);
        Ok(())
    }

    /// Resolve runtime function overrides before the generated vanilla registry.
    pub(crate) fn function_commands(&self, id: &steel_utils::Identifier) -> Option<Arc<[String]>> {
        self.function_packs.commands(id)
    }

    /// Persists the data-pack selection on the primary level data, the analogue
    /// of vanilla writing `Data.DataPacks` into the primary `level.dat`.
    ///
    /// The next `/save-all`, autosave, or shutdown writes it; a server killed
    /// before one of those loses the change, exactly as vanilla does.
    pub(crate) fn persist_pack_selection(&self, selection: &DataPackSelection) {
        let Some(world) = self.worlds.server_default_world() else {
            return;
        };
        let mut level_data = world.level_data.write();
        if level_data.data().data_packs != *selection {
            level_data.data_mut().data_packs = selection.clone();
            level_data.mark_dirty();
        }
    }

    /// Parse a function line without discarding execute's source transformations.
    pub(crate) fn parse_function_command(
        &self,
        command: &str,
        source: &CommandSource,
    ) -> Result<SteelContextChain<CommandSource>, CommandSyntaxError> {
        let dispatcher = self.command_dispatcher.read();
        dispatcher.context_chain(dispatcher.parse(command, source.clone()))
    }

    /// Queues a command for execution at the start of the next game tick.
    pub fn submit_command(
        &self,
        sender: CommandSender,
        command: String,
    ) -> Result<(), CommandQueueFull> {
        self.command_requests.submit(CommandRequest::Execute {
            owner: CommandExecutionOwner::capture(sender, self),
            command,
        })
    }

    /// Runs a command block command and returns its outcome to the caller.
    ///
    /// Vanilla executes a command block on `ServerLevel`'s tick and stores the
    /// last output on the block entity. Steel routes the execution through the
    /// same tick-owned queue as every other command, so a command block can
    /// never re-enter the world from inside the block entity tick; the result
    /// comes back on the reply channel the caller polls.
    pub fn execute_command_for_block(
        &self,
        world: Arc<World>,
        command: String,
    ) -> Result<Receiver<BackgroundCommandResult>, CommandQueueFull> {
        let (reply, receiver) = channel();
        let output = CommandBlockOutput::new(world);
        self.command_requests.submit(CommandRequest::Background {
            owner: CommandExecutionOwner::capture(CommandSender::CommandBlock(output), self),
            command,
            reply,
        })?;
        Ok(receiver)
    }

    pub(crate) fn submit_command_suggestions(
        &self,
        player: Arc<Player>,
        transaction_id: i32,
        input: String,
    ) -> Result<(), CommandQueueFull> {
        self.command_requests.submit(CommandRequest::Suggestions {
            owner: CommandExecutionOwner::capture(CommandSender::Player(player), self),
            transaction_id,
            input,
        })
    }

    /// Schedules a decoded play packet for the inter-tick packet phase.
    pub(crate) fn schedule_play_packet(
        &self,
        player: Arc<Player>,
        packet: ScheduledPlayPacket,
        payload_bytes: usize,
    ) {
        self.packet_processor
            .schedule(player, packet, payload_bytes);
    }

    /// Pauses later packets while `player` is replaced by a new incarnation.
    pub(crate) fn begin_player_packet_transition(
        &self,
        player: &Arc<Player>,
    ) -> Option<PlayerPacketTransition> {
        if player.connection.closed() || !player.session.is_current_player(player) {
            return None;
        }
        self.packet_processor.pause_player_session(&player.session)
    }

    /// Resumes packets retained by an exact player-replacement transition.
    pub(crate) fn finish_player_packet_transition(
        &self,
        transition: PlayerPacketTransition,
    ) -> bool {
        self.packet_processor.resume_player_session(transition)
    }

    /// Discards all pending packet work for a closed player session.
    pub(crate) fn discard_player_packets(&self, player: &Player) {
        self.packet_processor
            .discard_player_session(&player.session);
    }

    /// Returns Brigadier completions visible to a command sender.
    pub fn command_completions(
        self: &Arc<Self>,
        sender: CommandSender,
        input: &str,
    ) -> Vec<CommandCompletion> {
        if !CommandExecutionOwner::capture(sender.clone(), self).is_current(self) {
            return Vec::new();
        }
        match self.build_command_suggestions(sender, input) {
            Ok(suggestions) => {
                let range = suggestions.range();
                suggestions
                    .list()
                    .iter()
                    .map(|suggestion| {
                        CommandCompletion::new(
                            range.start(),
                            range.len(),
                            suggestion.text().to_owned(),
                        )
                    })
                    .collect()
            }
            Err(error) => {
                tracing::warn!(%error, "failed to build command suggestions");
                Vec::new()
            }
        }
    }
}
