//! Server configuration types used at runtime.
//!
//! The full deserialization struct lives in the `steel` crate. Steel-core only
//! defines `RuntimeConfig` (the subset kept after startup) and the world/domain
//! configuration types that both crates share.

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Deserializer, de::Error as DeError};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};
pub use steel_protocol::packet_traits::CompressionInfo;
use steel_protocol::packets::config::{CServerLinks, Link, ServerLinksType};
use steel_protocol::packets::game::CResourcePackPush;
use steel_registry::vanilla_dimension_types;
use steel_utils::Identifier;
use steel_utils::codec::Or;
use steel_utils::threading::available_worker_threads;
use steel_utils::threading::effective_cores;
use steel_utils::types::{Difficulty, GameType};
use text_components::TextComponent;
use toml::map::Map;
use uuid::Uuid;

use crate::chunk_saver::registry::WorldStorageRegistry;
use crate::worldgen::registry::{ValidatedWorldGeneratorConfig, WorldGeneratorRegistry};

/// Error returned when online mode is configured without its authentication handshake.
pub const ONLINE_MODE_REQUIRES_ENCRYPTION: &str =
    "encryption must be true when online_mode is enabled";

/// Vanilla chat and command spam threshold window, in seconds.
pub const DEFAULT_SPAM_THRESHOLD_SECONDS: i32 = 10;

/// Default cap on queued neighbor-update tasks in one chained run.
pub const DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES: i32 = 1_000_000;

/// Validates the login settings that establish a player's authenticated identity.
///
/// # Errors
///
/// Returns an error when online mode could accept a client-supplied UUID without
/// completing the encryption-backed `hasJoined` flow.
pub const fn validate_login_security(
    online_mode: bool,
    encryption: bool,
) -> Result<(), &'static str> {
    if online_mode && !encryption {
        Err(ONLINE_MODE_REQUIRES_ENCRYPTION)
    } else {
        Ok(())
    }
}

/// Runtime server configuration — the subset of settings needed after startup.
///
/// Stored on `Server` and accessed by game logic at runtime.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// The maximum number of players that can be on the server at once.
    pub max_players: u32,
    /// The view distance of the server.
    pub view_distance: u8,
    /// The simulation distance of the server.
    pub simulation_distance: u8,
    /// Maximum queued neighbor-update tasks in one chained run; negative means unlimited.
    pub max_chained_neighbor_updates: i32,
    /// Whether the server is in online mode.
    pub online_mode: bool,
    /// Optional authentication endpoint for online-mode `hasJoined` checks.
    pub auth_server: Option<String>,
    /// Optional endpoint for online-mode player name-to-profile lookups.
    pub profile_server: Option<String>,
    /// Optional endpoint for Mojang-compatible service public keys.
    pub services_server: Option<String>,
    /// Whether the server should use encryption. Required in online mode.
    pub encryption: bool,
    /// Whether vanilla floating/flying movement checks permit unauthorized flight.
    pub allow_flight: bool,
    /// The message of the day.
    pub motd: String,
    /// Whether to use a favicon.
    pub use_favicon: bool,
    /// The path to the favicon.
    pub favicon: String,
    /// Whether to enforce secure chat.
    pub enforce_secure_chat: bool,
    /// Whether `defaultgamemode` forces the new mode onto every online player
    /// (vanilla `force-gamemode`).
    pub force_gamemode: bool,
    /// Vanilla chat spam threshold window in seconds
    pub chat_spam_threshold_seconds: i32,
    /// Vanilla command spam threshold window in seconds
    pub command_spam_threshold_seconds: i32,
    /// Vanilla `server.properties` `rate-limit`: the maximum number of inbound
    /// packets per second one connection may send before it is disconnected.
    ///
    /// `0` disables the limit, which is vanilla's default. Steel always keeps a
    /// slightly higher hard ceiling per connection so an unconfigured server is
    /// still protected from a single flooding client.
    pub rate_limit: i32,
    /// The compression settings for the server.
    pub compression: Option<CompressionInfo>,
    /// All settings and configurations for server links.
    pub server_links: Option<ServerLinks>,
    /// The resource pack every joining client is asked to download.
    ///
    /// Vanilla `server.properties` `resource-pack*`: absent means no pack.
    pub resource_pack: Option<ResourcePackConfig>,
    /// Number of CPU cores this server is allowed to use.
    ///
    /// This is the *effective* count: the smaller of the OS affinity mask and
    /// any cgroup CPU quota (Pterodactyl `--cpus=6`, Docker `--cpus`, a
    /// Kubernetes `cpu` limit). Pools that are not configured explicitly are
    /// sized from it, so a container never spawns threads for cores it will
    /// never be scheduled on.
    pub cores: usize,
    /// Optional count of persistent inter-tick gameplay packet workers.
    pub packet_workers: Option<usize>,
    /// Optional worker count for the Rayon chunk generation pool.
    pub chunk_generation_threads: Option<usize>,
    /// Optional worker count for the Rayon chunk encoding pool.
    pub chunk_encoding_threads: Option<usize>,
    /// Remote-console settings; disabled unless a password is configured.
    pub rcon: RconConfig,
    /// Smart proximity ticking, DAB, EAR, predictive wake-up, and high-player scaling.
    pub performance: PerformanceConfig,
    /// Bukkit/Paper-style misc behavior toggles.
    pub misc: MiscConfig,
}

/// Smart proximity ticking and predictive wake-up configuration (`[server.performance]`).
///
/// Keeps entities and chunks within each player's immediate area or predicted movement
/// corridor running at full vanilla 20 TPS while gracefully sleeping or throttling
/// distant unattended entities and chunks.
// `Eq` is not derivable while the spawn cap keeps a floating-point multiplier.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PerformanceConfig {
    /// Master switch for proximity-based EAR, DAB, predictive wake-up, and adaptive chunk ticking.
    pub smart_ticking: bool,
    /// Horizontal activation radius (blocks) around players for passive/animal mobs.
    pub activation_range_animals: u16,
    /// Horizontal activation radius (blocks) around players for hostile monsters.
    pub activation_range_monsters: u16,
    /// Horizontal activation radius (blocks) around players for raiders.
    pub activation_range_raiders: u16,
    /// Horizontal activation radius (blocks) around players for misc/item/decoration entities.
    pub activation_range_misc: u16,
    /// Tick interval for sleeping entities outside activation and predictive zones (`20` = 1 Hz).
    pub inactive_entity_tick_interval: u16,
    /// Distance (blocks) beyond which DAB begins throttling heavy mob AI steps.
    pub dab_start_distance: u16,
    /// Maximum DAB AI interval (ticks) for distant active mobs.
    pub dab_max_tick_freq: u16,
    /// Number of ticks ahead to project a moving player's velocity vector for predictive wake-up.
    pub predictive_lookahead_ticks: u16,
    /// Maximum distance (blocks) ahead of a fast-moving player to pre-warm entities and chunks.
    pub predictive_max_distance: u16,
    /// Half-width (blocks) of the predictive wake-up corridor along a moving player's trajectory.
    pub predictive_corridor_radius: u16,
    /// Radius (in chunks) around players and their predicted path that runs full-rate random ticks.
    pub active_chunk_tick_radius: u8,
    /// Random-tick interval divisor for loaded chunks outside active and predictive zones (`0` pauses distant random ticks).
    pub distant_chunk_tick_interval: u16,
    /// Automatically tighten distant activation/chunk radii when many players are online (e.g. 50-100)
    /// while preserving full responsiveness right next to every player and ahead of their movement.
    pub auto_scale_for_player_count: bool,
    /// Multiplier applied to vanilla's per-chunk mob cap (`0.0` stops natural spawning,
    /// `1.0` is vanilla, `2.0` doubles the cap).
    ///
    /// Vanilla allows 70 monsters per 289-chunk player area; a crowded server that
    /// keeps the vanilla cap spends most of its tick in mob AI. This scales the cap
    /// without touching any other spawning rule.
    pub mob_spawn_cap_multiplier: f64,
    /// Optional maximum distance in chunks from a player for natural spawning.
    /// Zero disables this additional filter and preserves the previous behavior.
    pub mob_spawn_range_chunks: u8,
    /// Interval (ticks) between natural-spawn passes. Vanilla runs one pass every
    /// 400 ticks; raising it linearly reduces spawn-related tick cost.
    pub mob_spawn_interval_ticks: u32,
    /// Maximum naturally spawned monsters of the same type in one chunk; 0 disables.
    pub natural_monster_type_limit_per_chunk: u16,
    /// Maximum naturally spawned animals of the same type in one chunk; 0 disables.
    pub natural_animal_type_limit_per_chunk: u16,
    /// Only re-check avoidance goals every `n` ticks instead of every tick (`1` = vanilla).
    ///
    /// `AvoidEntityGoal::can_use` runs a nearby-entity query plus targeting tests, and
    /// it is the most expensive single goal in a mob crowd. Vanilla re-runs it every
    /// tick for every mob that does not currently hold it. Raising this to `4` quarters
    /// that cost and only changes how fast a mob *notices* a threat: a running avoidance
    /// path keeps ticking every tick, so the reaction itself is unchanged.
    ///
    /// This is the same trade Leaf exposes as `perf.entity-goal.start-tick-chance`, and
    /// like Leaf it defaults to `1`, because noticing a creeper a fraction later is a
    /// gameplay change, not a free win.
    pub goal_recheck_interval_ticks: u16,
    /// Compute mob A* path searches on a dedicated worker pool instead of the
    /// tick thread (Petal/Leaf `0092` async pathfinding).
    ///
    /// The search itself is the unchanged vanilla-shaped A*; only its timing
    /// moves: a requested path lands one to two ticks later, and a mob that
    /// just started a walk goal stands still for that gap. In exchange every
    /// A* run leaves the tick critical path, which cuts the MSPT tail under mob
    /// pressure. `false` restores strictly synchronous, tick-of-request
    /// pathfinding.
    pub async_pathfinding: bool,
    /// Worker threads for async pathfinding (`0` = auto: one per four cores,
    /// clamped to `1..=4`).
    pub async_pathfinding_threads: u8,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            smart_ticking: true,
            activation_range_animals: 12,
            activation_range_monsters: 16,
            activation_range_raiders: 28,
            activation_range_misc: 10,
            inactive_entity_tick_interval: 40,
            dab_start_distance: 6,
            dab_max_tick_freq: 12,
            predictive_lookahead_ticks: 80,
            predictive_max_distance: 42,
            predictive_corridor_radius: 8,
            active_chunk_tick_radius: 1,
            distant_chunk_tick_interval: 0,
            auto_scale_for_player_count: true,
            mob_spawn_cap_multiplier: 1.0,
            mob_spawn_range_chunks: 0,
            mob_spawn_interval_ticks: 400,
            natural_monster_type_limit_per_chunk: 8,
            natural_animal_type_limit_per_chunk: 8,
            goal_recheck_interval_ticks: 1,
            async_pathfinding: true,
            async_pathfinding_threads: 0,
        }
    }
}

impl PerformanceConfig {
    /// Returns a configuration with smart proximity ticking disabled (100% vanilla ticking everywhere).
    #[must_use]
    pub const fn vanilla() -> Self {
        Self {
            smart_ticking: false,
            activation_range_animals: 12,
            activation_range_monsters: 16,
            activation_range_raiders: 28,
            activation_range_misc: 10,
            inactive_entity_tick_interval: 40,
            dab_start_distance: 6,
            dab_max_tick_freq: 12,
            predictive_lookahead_ticks: 80,
            predictive_max_distance: 42,
            predictive_corridor_radius: 8,
            active_chunk_tick_radius: 1,
            distant_chunk_tick_interval: 0,
            auto_scale_for_player_count: true,
            mob_spawn_cap_multiplier: 1.0,
            mob_spawn_range_chunks: 0,
            mob_spawn_interval_ticks: 400,
            natural_monster_type_limit_per_chunk: 0,
            natural_animal_type_limit_per_chunk: 0,
            goal_recheck_interval_ticks: 1,
            // `vanilla()` is byte-for-byte vanilla timing: paths must land on
            // the tick they were requested.
            async_pathfinding: false,
            async_pathfinding_threads: 0,
        }
    }
}

/// Bukkit/Paper-style miscellaneous behavior toggles (`[server.misc]`).
///
/// Unknown-command and shutdown-message settings are active. Shutdown delay
/// and broadcast settings are reserved and do not affect server behavior yet.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MiscConfig {
    /// Reply to an unknown command with the vanilla error instead of silently
    /// ignoring it (Bukkit `spam-exclusions`-adjacent `unknown-command` message).
    pub unknown_command_message: bool,
    /// Reply to unknown console commands instead of silently ignoring them.
    pub unknown_console_command_message: bool,
    /// Reserved; currently has no effect.
    pub shutdown_delay_ticks: u32,
    /// Custom shutdown disconnect message; an empty string uses the vanilla message.
    pub shutdown_message: String,
    /// Reserved; currently has no effect.
    pub shutdown_broadcast: bool,
}

impl Default for MiscConfig {
    fn default() -> Self {
        Self {
            unknown_command_message: true,
            unknown_console_command_message: true,
            shutdown_delay_ticks: 0,
            shutdown_message: String::new(),
            shutdown_broadcast: true,
        }
    }
}

/// Vanilla `server.properties` RCON settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RconConfig {
    /// TCP port the RCON listener binds; unused when `password` is empty.
    pub port: u16,
    /// Shared secret every client must authenticate with. Empty disables RCON.
    pub password: String,
}

impl Default for RconConfig {
    /// Vanilla `server.properties` defaults `rcon.port` to 25575.
    fn default() -> Self {
        Self {
            port: 25575,
            password: String::new(),
        }
    }
}

impl Default for RuntimeConfig {
    /// The settings a freshly packaged server ships, leaving the optional service
    /// endpoints and server links unset.
    fn default() -> Self {
        Self {
            max_players: 20,
            view_distance: 10,
            simulation_distance: 10,
            max_chained_neighbor_updates: DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES,
            online_mode: true,
            auth_server: None,
            profile_server: None,
            services_server: None,
            encryption: true,
            allow_flight: false,
            motd: "A Steel Server".to_owned(),
            use_favicon: true,
            favicon: "config/favicon.png".to_owned(),
            enforce_secure_chat: false,
            force_gamemode: false,
            chat_spam_threshold_seconds: DEFAULT_SPAM_THRESHOLD_SECONDS,
            command_spam_threshold_seconds: DEFAULT_SPAM_THRESHOLD_SECONDS,
            // Vanilla `server.properties` default: `rate-limit=0`, unlimited.
            rate_limit: 0,
            compression: Some(CompressionInfo::default()),
            server_links: None,
            resource_pack: None,
            // Auto-detected, not a hard `1`: a default-constructed config (tests,
            // embedders, `steel-flint`) must size its pools for the container's
            // real core budget, the same way the packaged `cores = 0` does. A
            // literal `1` silently pinned every derived pool to a single thread.
            cores: available_worker_threads(),
            packet_workers: None,
            chunk_generation_threads: None,
            chunk_encoding_threads: None,
            rcon: RconConfig::default(),
            performance: PerformanceConfig::default(),
            misc: MiscConfig::default(),
        }
    }
}

impl RuntimeConfig {
    /// Caps the configured core budget to what this container may actually use.
    ///
    /// The configured value is an upper bound, never a promotion: a server told
    /// to use 16 cores inside a Pterodactyl container limited to 600% CPU sizes
    /// its pools for 6, while a 4-core configuration on a 64-core host still
    /// uses only 4. `0` means "whatever the container allows".
    ///
    /// Every pool size in the server is derived from `cores`, so clamping here
    /// keeps one place responsible for it instead of relying on each
    /// constructor to remember.
    pub fn clamp_cores_to_available(&mut self, available: usize) {
        self.cores = effective_cores(Some(self.cores), available);
    }

    /// Minimum view distance the server accepts from a client.
    ///
    /// Vanilla never sends fewer than two chunks, because a one-chunk view
    /// leaves the client unable to render a full chunk column.
    pub const MIN_VIEW_DISTANCE: u8 = 2;

    /// Clamps a client-requested view distance to the server's configured range.
    ///
    /// This is the single place both the configuration-state handler and the
    /// play-state client-information handler apply the bound, so the two can
    /// never disagree about the effective distance.
    #[must_use]
    pub const fn clamp_view_distance(&self, requested: u8) -> u8 {
        // Both bounds are lifted to the floor first: a config that asks for one
        // chunk still yields a usable distance instead of propagating the value.
        let requested = if requested < Self::MIN_VIEW_DISTANCE {
            Self::MIN_VIEW_DISTANCE
        } else {
            requested
        };
        let ceiling = if self.view_distance < Self::MIN_VIEW_DISTANCE {
            Self::MIN_VIEW_DISTANCE
        } else {
            self.view_distance
        };
        if requested > ceiling {
            ceiling
        } else {
            requested
        }
    }

    /// Builds the `CResourcePackPush` packet from config, if a pack is configured.
    ///
    /// Vanilla `ServerResourcePackConfigurationTask.start` sends exactly one
    /// `ClientboundResourcePackPushPacket` with the server's pack, so this
    /// mirrors that: one packet, no batching.
    #[must_use]
    pub fn resource_pack_push_packet(&self) -> Option<CResourcePackPush> {
        let pack = self.resource_pack.as_ref()?;
        if pack.url.trim().is_empty() {
            return None;
        }
        Some(CResourcePackPush {
            // Vanilla derives the id from the URL the same way, so a changed
            // URL looks like a different pack to the client.
            id: Uuid::new_v3(&Uuid::NAMESPACE_URL, pack.url.as_bytes()),
            url: pack.url.clone(),
            hash: pack.hash.clone().unwrap_or_default(),
            required: pack.required,
            prompt: pack.prompt.clone(),
        })
    }

    /// Builds the `CServerLinks` packet from config, if server links are enabled.
    #[must_use]
    pub fn server_links_packet(&self) -> Option<CServerLinks> {
        let server_links = self.server_links.as_ref()?;

        if !server_links.enable || server_links.links.is_empty() {
            return None;
        }

        let links: Vec<Link> = server_links
            .links
            .iter()
            .map(|config_link| {
                let label = match &config_link.label {
                    ConfigLabel::BuiltIn(link_type) => Or::Left(*link_type),
                    ConfigLabel::Custom(text_component) => Or::Right(text_component.clone()),
                };
                Link::new(label, config_link.url.clone())
            })
            .collect();

        Some(CServerLinks { links })
    }
}

/// Label type for server links — either built-in string or custom `TextComponent`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
#[expect(
    clippy::large_enum_variant,
    reason = "TextComponent variant is common; boxing would add indirection for every use"
)]
pub enum ConfigLabel {
    /// Built-in server link type (e.g., "`bug_report`", "website")
    BuiltIn(ServerLinksType),
    /// Custom text component with formatting
    Custom(TextComponent),
}

/// A single server link configuration entry.
#[derive(Debug, Clone, Deserialize)]
pub struct ConfigLink {
    /// The label for this link (built-in type or custom `TextComponent`)
    pub label: ConfigLabel,
    /// The URL for this link
    pub url: String,
}

/// Vanilla `server.properties` `resource-pack*` settings.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ResourcePackConfig {
    /// Download URL of the pack zip.
    pub url: String,
    /// Lowercase hex SHA-1 of the zip; empty means the client does not verify it.
    pub hash: Option<String>,
    /// Vanilla `resource-pack-required`: declining the pack disconnects.
    pub required: bool,
    /// Vanilla `resource-pack-prompt`: the text shown in the download prompt.
    pub prompt: Option<TextComponent>,
}

/// Server links configuration.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ServerLinks {
    /// Enable the server links feature
    pub enable: bool,
    /// List of server links to display
    #[serde(default)]
    pub links: Vec<ConfigLink>,
}

/// Configuration for world storage.
#[derive(Debug, Clone)]
pub enum WorldStorageConfig {
    /// Standard disk persistence using region files.
    Disk {
        /// Path to the world directory (e.g., "world/overworld").
        path: String,
    },
    /// RAM-only storage with empty chunks created on demand.
    /// No data is persisted — useful for testing and minigames.
    RamOnly,
}

/// Parsed `worlds.toml` root.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldsConfig {
    /// Root directory for save data.
    #[serde(default = "default_save_path")]
    pub save_path: String,
    /// Root seed default. Empty or omitted means random.
    #[serde(default)]
    pub seed: Option<String>,
    /// Root default game mode for first-visit player data.
    #[serde(default, deserialize_with = "deserialize_optional_game_type")]
    pub default_gamemode: Option<GameType>,
    /// Root default difficulty for new level data.
    #[serde(default, deserialize_with = "deserialize_optional_difficulty")]
    pub difficulty: Option<Difficulty>,
    /// Root world storage default.
    #[serde(default)]
    pub storage: Option<StorageSelection>,
    /// Global player data storage selection.
    #[serde(default)]
    pub player_storage: Option<StorageSelection>,
    /// Domain declarations keyed by domain name.
    pub domains: BTreeMap<String, DomainConfig>,
}

/// Parsed domain config inside `worlds.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainConfig {
    /// Whether this is the server's default domain.
    #[serde(default)]
    pub default: bool,
    /// Domain seed override. Empty means random for this domain.
    #[serde(default)]
    pub seed: Option<String>,
    /// Domain default game mode override.
    #[serde(default, deserialize_with = "deserialize_optional_game_type")]
    pub default_gamemode: Option<GameType>,
    /// Domain difficulty override for new level data.
    #[serde(default, deserialize_with = "deserialize_optional_difficulty")]
    pub difficulty: Option<Difficulty>,
    /// Domain storage override.
    #[serde(default)]
    pub storage: Option<StorageSelection>,
    /// Worlds declared in this domain.
    #[serde(default)]
    pub worlds: Vec<WorldEntryConfig>,
}

/// Parsed world entry inside a domain.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldEntryConfig {
    /// Path part of the loaded world identifier. The domain table key supplies the namespace.
    pub name: String,
    /// Generator factory identifier.
    pub generator: Identifier,
    /// Whether this is the domain's default world.
    #[serde(default)]
    pub default: bool,
    /// World seed override. Empty means random for this world.
    #[serde(default)]
    pub seed: Option<String>,
    /// World default game mode override.
    #[serde(default, deserialize_with = "deserialize_optional_game_type")]
    pub default_gamemode: Option<GameType>,
    /// World difficulty override for new level data.
    #[serde(default, deserialize_with = "deserialize_optional_difficulty")]
    pub difficulty: Option<Difficulty>,
    /// World storage override.
    #[serde(default)]
    pub storage: Option<StorageSelection>,
    /// Same-domain world name used by Nether portals from this world.
    #[serde(default)]
    pub nether_portal_target: Option<String>,
    /// Same-domain world name used by End portals from non-End worlds.
    #[serde(default)]
    pub end_portal_target: Option<String>,
    /// Generator-specific config. The selected generator validates this strictly.
    #[serde(default)]
    pub config: Option<toml::Value>,
}

/// Registry-backed storage selection from config.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageSelection {
    /// Storage backend identifier.
    #[serde(rename = "type")]
    pub kind: Identifier,
    /// Storage-specific config. The selected storage backend validates this strictly.
    #[serde(default)]
    pub config: Option<toml::Value>,
}

impl StorageSelection {
    /// Default disk world storage.
    #[must_use]
    pub fn default_world_disk() -> Self {
        Self {
            kind: Identifier::from_steel("disk"),
            config: None,
        }
    }

    /// Default disk-backed player storage.
    #[must_use]
    pub fn default_player_disk() -> Self {
        Self {
            kind: Identifier::from_steel("disk"),
            config: None,
        }
    }

    /// Returns the config table or an empty table if omitted.
    #[must_use]
    pub fn config_value(&self) -> toml::Value {
        self.config
            .clone()
            .unwrap_or_else(|| toml::Value::Table(Map::new()))
    }
}

/// Fully validated and cascaded worlds config.
#[derive(Debug, Clone)]
pub struct ResolvedWorldsConfig {
    /// Root directory for save data.
    pub save_path: PathBuf,
    /// Default domain name.
    pub default_domain: String,
    /// Resolved domain configs.
    pub domains: Vec<ResolvedDomainConfig>,
    /// Resolved world configs in startup creation order.
    pub worlds: Vec<ResolvedWorldConfig>,
    /// Player data storage selection.
    pub player_storage: StorageSelection,
}

/// Validated domain config.
#[derive(Debug, Clone)]
pub struct ResolvedDomainConfig {
    /// Domain name.
    pub name: String,
    /// Default world identifier in this domain.
    pub default_world: Identifier,
    /// World identifiers in this domain.
    pub worlds: Vec<Identifier>,
}

/// Validated world startup config.
#[derive(Debug, Clone)]
pub struct ResolvedWorldConfig {
    /// Loaded world identifier (`domain:world`).
    pub key: Identifier,
    /// Domain name.
    pub domain: String,
    /// World path/name inside the domain.
    pub name: String,
    /// Generator factory identifier.
    pub generator: Identifier,
    /// Strictly validated generator config.
    pub generator_config: ValidatedWorldGeneratorConfig,
    /// Resolved world seed.
    pub seed: i64,
    /// Default game mode for first-visit player data in this world.
    pub default_gamemode: GameType,
    /// Difficulty for new level data in this world.
    pub difficulty: Difficulty,
    /// Resolved world storage selection.
    pub storage: StorageSelection,
    /// Explicit same-domain Nether portal target, if configured.
    pub nether_portal_target: Option<Identifier>,
    /// Explicit same-domain End portal entry target, if configured.
    pub end_portal_target: Option<Identifier>,
}

impl WorldsConfig {
    /// Validates `worlds.toml` and resolves cascaded defaults.
    ///
    /// # Errors
    /// Returns a human-readable startup error if any invariant is violated.
    pub fn validate_and_resolve(
        &self,
        generator_registry: &WorldGeneratorRegistry,
        storage_registry: &WorldStorageRegistry,
    ) -> Result<ResolvedWorldsConfig, String> {
        // Stays on validate_clean_path: an embedded server cannot chdir per world, so its
        // save root may be absolute.
        validate_clean_path(&self.save_path, "save_path")?;

        if self.domains.is_empty() {
            return Err("worlds.toml must declare at least one domain".to_owned());
        }

        let root_defaults = RootWorldDefaults {
            seed: seed_from_config(self.seed.as_deref().unwrap_or("")),
            gamemode: self.default_gamemode.unwrap_or(GameType::Survival),
            difficulty: self.difficulty.unwrap_or(Difficulty::Normal),
        };
        let root_storage = self
            .storage
            .clone()
            .unwrap_or_else(StorageSelection::default_world_disk);
        storage_registry.validate_selection(&root_storage)?;

        let player_storage = self
            .player_storage
            .clone()
            .unwrap_or_else(StorageSelection::default_player_disk);
        validate_player_storage_selection(&player_storage)?;

        let mut default_domain = None;
        let mut resolved_domains = Vec::with_capacity(self.domains.len());
        let mut resolved_worlds = Vec::new();

        for (domain_name, domain) in &self.domains {
            if domain.default && default_domain.replace(domain_name.clone()).is_some() {
                return Err("worlds.toml must declare exactly one default domain".to_owned());
            }
            let (resolved_domain, mut domain_worlds) = resolve_domain_config(
                domain_name,
                domain,
                root_defaults,
                &root_storage,
                generator_registry,
                storage_registry,
            )?;
            resolved_domains.push(resolved_domain);
            resolved_worlds.append(&mut domain_worlds);
        }

        if resolved_worlds.is_empty() {
            return Err("worlds.toml must declare at least one world".to_owned());
        }

        let Some(default_domain) = default_domain else {
            return Err("worlds.toml must declare exactly one default domain".to_owned());
        };

        Ok(ResolvedWorldsConfig {
            save_path: PathBuf::from(&self.save_path),
            default_domain,
            domains: resolved_domains,
            worlds: resolved_worlds,
            player_storage,
        })
    }
}

fn resolve_domain_config(
    domain_name: &str,
    domain: &DomainConfig,
    root_defaults: RootWorldDefaults,
    root_storage: &StorageSelection,
    generator_registry: &WorldGeneratorRegistry,
    storage_registry: &WorldStorageRegistry,
) -> Result<(ResolvedDomainConfig, Vec<ResolvedWorldConfig>), String> {
    validate_domain_name(domain_name)?;
    if domain.worlds.is_empty() {
        return Err(format!(
            "domain {domain_name} must declare at least one world"
        ));
    }

    let domain_defaults = DomainWorldDefaults::from_config(domain, root_defaults);
    let domain_storage = domain
        .storage
        .clone()
        .unwrap_or_else(|| root_storage.clone());
    storage_registry.validate_selection(&domain_storage)?;

    let mut seen_world_names = FxHashSet::default();
    let mut default_world = None;
    let mut domain_world_ids = Vec::with_capacity(domain.worlds.len());
    let mut resolved_worlds = Vec::with_capacity(domain.worlds.len());

    for world in &domain.worlds {
        let resolved_world = resolve_world_config(
            domain_name,
            world,
            domain_defaults,
            &domain_storage,
            generator_registry,
            storage_registry,
        )?;

        if !seen_world_names.insert(world.name.clone()) {
            return Err(format!(
                "domain {domain_name} declares duplicate world {}",
                world.name
            ));
        }
        if world.default && default_world.replace(resolved_world.key.clone()).is_some() {
            return Err(format!(
                "domain {domain_name} must declare exactly one default world"
            ));
        }

        domain_world_ids.push(resolved_world.key.clone());
        resolved_worlds.push(resolved_world);
    }

    validate_explicit_portal_targets(domain_name, &resolved_worlds, &seen_world_names)?;

    let Some(default_world) = default_world else {
        return Err(format!(
            "domain {domain_name} must declare exactly one default world"
        ));
    };

    Ok((
        ResolvedDomainConfig {
            name: domain_name.to_owned(),
            default_world,
            worlds: domain_world_ids,
        },
        resolved_worlds,
    ))
}

fn resolve_world_config(
    domain_name: &str,
    world: &WorldEntryConfig,
    domain_defaults: DomainWorldDefaults,
    domain_storage: &StorageSelection,
    generator_registry: &WorldGeneratorRegistry,
    storage_registry: &WorldStorageRegistry,
) -> Result<ResolvedWorldConfig, String> {
    validate_world_name(&world.name, domain_name)?;
    let world_key = Identifier::new(domain_name.to_owned(), world.name.clone());

    let raw_generator_config = world
        .config
        .clone()
        .unwrap_or_else(|| toml::Value::Table(Map::new()));
    let generator_config =
        generator_registry.validate_config(&world.generator, &raw_generator_config)?;

    let storage = world
        .storage
        .clone()
        .unwrap_or_else(|| domain_storage.clone());
    storage_registry.validate_selection(&storage)?;
    let nether_portal_target = resolve_explicit_portal_target(
        domain_name,
        &world.name,
        world.nether_portal_target.as_deref(),
        "nether_portal_target",
    )?;
    let end_portal_target = resolve_explicit_portal_target(
        domain_name,
        &world.name,
        world.end_portal_target.as_deref(),
        "end_portal_target",
    )?;
    validate_end_portal_target_dimension(
        domain_name,
        &world.name,
        end_portal_target.as_ref(),
        &generator_config,
    )?;

    Ok(ResolvedWorldConfig {
        key: world_key,
        domain: domain_name.to_owned(),
        name: world.name.clone(),
        generator: world.generator.clone(),
        generator_config,
        seed: world
            .seed
            .as_deref()
            .map_or(domain_defaults.seed, seed_from_config),
        default_gamemode: world.default_gamemode.unwrap_or(domain_defaults.gamemode),
        difficulty: world.difficulty.unwrap_or(domain_defaults.difficulty),
        storage,
        nether_portal_target,
        end_portal_target,
    })
}

fn resolve_explicit_portal_target(
    domain_name: &str,
    source_world_name: &str,
    target_world_name: Option<&str>,
    field: &str,
) -> Result<Option<Identifier>, String> {
    let Some(target_world_name) = target_world_name else {
        return Ok(None);
    };
    if target_world_name.is_empty()
        || target_world_name.contains('/')
        || !Identifier::validate_path(target_world_name)
    {
        return Err(format!(
            "invalid {field} {target_world_name} for world {domain_name}:{source_world_name}"
        ));
    }
    if target_world_name == source_world_name {
        return Err(format!(
            "world {domain_name}:{source_world_name} {field} must not target itself"
        ));
    }

    Ok(Some(Identifier::new(
        domain_name.to_owned(),
        target_world_name.to_owned(),
    )))
}

fn validate_end_portal_target_dimension(
    domain_name: &str,
    source_world_name: &str,
    end_portal_target: Option<&Identifier>,
    generator_config: &ValidatedWorldGeneratorConfig,
) -> Result<(), String> {
    if end_portal_target.is_some()
        && generator_config.dimension_type() == &vanilla_dimension_types::THE_END
    {
        return Err(format!(
            "world {domain_name}:{source_world_name} end_portal_target is invalid on End-dimension worlds; End portal returns use respawn data"
        ));
    }

    Ok(())
}

fn validate_explicit_portal_targets(
    domain_name: &str,
    worlds: &[ResolvedWorldConfig],
    world_names: &FxHashSet<String>,
) -> Result<(), String> {
    let worlds_by_name = worlds
        .iter()
        .map(|world| (world.name.as_str(), world))
        .collect::<FxHashMap<_, _>>();
    for world in worlds {
        validate_explicit_portal_target(
            domain_name,
            &world.key,
            world.nether_portal_target.as_ref(),
            "nether_portal_target",
            world_names,
        )?;
        validate_explicit_portal_target(
            domain_name,
            &world.key,
            world.end_portal_target.as_ref(),
            "end_portal_target",
            world_names,
        )?;
        validate_end_portal_target_target_dimension(domain_name, world, &worlds_by_name)?;
    }

    Ok(())
}

fn validate_explicit_portal_target(
    domain_name: &str,
    source_world: &Identifier,
    target: Option<&Identifier>,
    field: &str,
    world_names: &FxHashSet<String>,
) -> Result<(), String> {
    let Some(target) = target else {
        return Ok(());
    };
    if world_names.contains(target.path.as_ref()) {
        return Ok(());
    }

    Err(format!(
        "world {source_world} {field} target {} is not declared in domain {domain_name}",
        target.path
    ))
}

fn validate_end_portal_target_target_dimension(
    domain_name: &str,
    source_world: &ResolvedWorldConfig,
    worlds_by_name: &FxHashMap<&str, &ResolvedWorldConfig>,
) -> Result<(), String> {
    let Some(target) = &source_world.end_portal_target else {
        return Ok(());
    };
    let Some(target_world) = worlds_by_name.get(target.path.as_ref()) else {
        return Ok(());
    };

    if target_world.generator_config.dimension_type() == &vanilla_dimension_types::THE_END {
        return Ok(());
    }

    Err(format!(
        "world {domain_name}:{} end_portal_target {} must target an End-dimension world",
        source_world.name, target.path
    ))
}

#[derive(Clone, Copy)]
struct RootWorldDefaults {
    seed: i64,
    gamemode: GameType,
    difficulty: Difficulty,
}

#[derive(Clone, Copy)]
struct DomainWorldDefaults {
    seed: i64,
    gamemode: GameType,
    difficulty: Difficulty,
}

impl DomainWorldDefaults {
    fn from_config(domain: &DomainConfig, root: RootWorldDefaults) -> Self {
        Self {
            seed: domain.seed.as_deref().map_or(root.seed, seed_from_config),
            gamemode: domain.default_gamemode.unwrap_or(root.gamemode),
            difficulty: domain.difficulty.unwrap_or(root.difficulty),
        }
    }
}

fn default_save_path() -> String {
    "saves".to_owned()
}

fn validate_domain_name(name: &str) -> Result<(), String> {
    if name == "global" {
        return Err("domain name global is reserved".to_owned());
    }
    if name.is_empty() || !Identifier::validate_namespace(name) {
        return Err(format!("invalid domain name {name}"));
    }
    Ok(())
}

fn validate_world_name(name: &str, domain: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('/') || !Identifier::validate_path(name) {
        return Err(format!("invalid world name {name} in domain {domain}"));
    }
    Ok(())
}

/// Validates a config path, rejecting `.` and `..` components.
///
/// Absolute paths are accepted. Use [`validate_relative_path`] for paths that have to stay
/// under a Steel-owned root.
pub fn validate_clean_path(path: &str, field: &str) -> Result<(), String> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    let absolute = path.is_absolute();
    let clean = path.components().all(|component| match component {
        Component::Normal(_) => true,
        Component::RootDir | Component::Prefix(_) => absolute,
        Component::CurDir | Component::ParentDir => false,
    });
    if !clean {
        return Err(format!("{field} must be a clean path"));
    }
    Ok(())
}

/// Validates a config path as a relative path under a Steel-owned root.
pub fn validate_relative_path(path: &str, field: &str) -> Result<(), String> {
    if Path::new(path).is_absolute() {
        return Err(format!("{field} must be relative"));
    }
    validate_clean_path(path, field)
}

fn validate_player_storage_selection(selection: &StorageSelection) -> Result<(), String> {
    if selection.kind != Identifier::from_steel("disk")
        && selection.kind != Identifier::from_steel("ram")
    {
        return Err(format!("unknown player storage {}", selection.kind));
    }
    if selection.config.is_some() {
        return Err(format!(
            "{} player storage does not accept config yet",
            selection.kind
        ));
    }
    Ok(())
}

fn seed_from_config(seed: &str) -> i64 {
    if seed.is_empty() {
        rand::random()
    } else {
        seed.parse().unwrap_or_else(|_| {
            let mut hash: i64 = 0;
            for byte in seed.bytes() {
                hash = hash.wrapping_mul(31).wrapping_add(i64::from(byte));
            }
            hash
        })
    }
}

fn deserialize_optional_game_type<'de, D>(deserializer: D) -> Result<Option<GameType>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(value) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    parse_game_type(&value).map(Some).map_err(DeError::custom)
}

fn parse_game_type(value: &str) -> Result<GameType, String> {
    match value {
        "survival" => Ok(GameType::Survival),
        "creative" => Ok(GameType::Creative),
        "adventure" => Ok(GameType::Adventure),
        "spectator" => Ok(GameType::Spectator),
        _ => Err(format!("invalid gamemode {value}")),
    }
}

fn deserialize_optional_difficulty<'de, D>(deserializer: D) -> Result<Option<Difficulty>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(value) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    parse_difficulty(&value).map(Some).map_err(DeError::custom)
}

fn parse_difficulty(value: &str) -> Result<Difficulty, String> {
    match value {
        "peaceful" => Ok(Difficulty::Peaceful),
        "easy" => Ok(Difficulty::Easy),
        "normal" => Ok(Difficulty::Normal),
        "hard" => Ok(Difficulty::Hard),
        _ => Err(format!("invalid difficulty {value}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use steel_registry::init_vanilla_registry;
    use steel_utils::threading::available_worker_threads;

    #[test]
    fn a_container_quota_caps_the_configured_core_count() {
        // The operator asks for 16 cores, Pterodactyl gives 600% (= 6 cores).
        let mut config = RuntimeConfig {
            cores: 16,
            ..RuntimeConfig::default()
        };
        config.clamp_cores_to_available(6);
        assert_eq!(config.cores, 6, "the container quota wins over the config");
    }

    #[test]
    fn a_core_config_below_the_quota_is_kept() {
        // A 4-core configuration on a 64-core host must stay at 4 cores: the
        // setting is a budget, not a request to use everything available.
        let mut config = RuntimeConfig {
            cores: 4,
            ..RuntimeConfig::default()
        };
        config.clamp_cores_to_available(64);
        assert_eq!(config.cores, 4);
    }

    #[test]
    fn a_zero_core_config_detects_the_container_limit() {
        let mut config = RuntimeConfig {
            cores: 0,
            ..RuntimeConfig::default()
        };
        config.clamp_cores_to_available(6);
        assert_eq!(config.cores, 6, "0 means the container decides");
    }

    /// The operator's rule, stated directly: when the container allows at least
    /// as many cores as the config asks for, the config value is used as-is;
    /// when the container allows fewer, the count is reduced to the container.
    #[test]
    fn the_effective_core_count_is_min_of_config_and_container() {
        for configured in [1usize, 2, 4, 8, 16, 64] {
            for available in [1usize, 2, 3, 6, 16, 64, 128] {
                let mut config = RuntimeConfig {
                    cores: configured,
                    ..RuntimeConfig::default()
                };
                config.clamp_cores_to_available(available);
                assert_eq!(
                    config.cores,
                    configured.min(available),
                    "listed {configured} cores, container allows {available}"
                );
            }
        }
    }

    /// A default-constructed config must not pin the pools to a single thread.
    #[test]
    fn the_default_core_count_follows_detection() {
        assert_eq!(
            RuntimeConfig::default().cores,
            available_worker_threads().max(1)
        );
    }

    #[test]
    fn an_equally_sized_config_is_unchanged() {
        let mut config = RuntimeConfig {
            cores: 6,
            ..RuntimeConfig::default()
        };
        config.clamp_cores_to_available(6);
        assert_eq!(config.cores, 6);
    }

    #[test]
    fn a_report_of_zero_available_cores_still_yields_one() {
        let mut config = RuntimeConfig {
            cores: 8,
            ..RuntimeConfig::default()
        };
        config.clamp_cores_to_available(0);
        assert_eq!(config.cores, 1, "a server must never size zero pools");
    }

    #[test]
    fn online_mode_requires_the_authenticated_encryption_flow() {
        assert_eq!(validate_login_security(true, true), Ok(()));
        assert_eq!(
            validate_login_security(true, false),
            Err(ONLINE_MODE_REQUIRES_ENCRYPTION)
        );
        assert_eq!(validate_login_security(false, true), Ok(()));
        assert_eq!(validate_login_security(false, false), Ok(()));
    }

    fn registries() -> (WorldGeneratorRegistry, WorldStorageRegistry) {
        init_vanilla_registry();
        let generators = WorldGeneratorRegistry::new_with_builtins()
            .expect("built-in generator registry should initialize");
        let storage = WorldStorageRegistry::new_with_builtins()
            .expect("built-in storage registry should initialize");
        (generators, storage)
    }

    fn resolve(input: &str) -> Result<ResolvedWorldsConfig, String> {
        let config: WorldsConfig = toml::from_str(input).expect("worlds config should parse");
        let (generators, storage) = registries();
        config.validate_and_resolve(&generators, &storage)
    }

    #[test]
    fn resolves_cascaded_world_defaults() {
        let resolved = resolve(
            r#"
save_path = "saves"
seed = "1"
default_gamemode = "survival"
difficulty = "normal"

[storage]
type = "steel:disk"

[domains.minecraft]
default = true
seed = "2"
default_gamemode = "adventure"
difficulty = "peaceful"

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true

[[domains.minecraft.worlds]]
name = "the_nether"
generator = "minecraft:the_nether"
seed = "3"
default_gamemode = "creative"
difficulty = "hard"
"#,
        )
        .expect("valid worlds config should resolve");

        assert_eq!(resolved.default_domain, "minecraft");
        assert_eq!(resolved.worlds.len(), 2);
        let overworld = resolved
            .worlds
            .iter()
            .find(|world| world.name == "overworld")
            .expect("overworld should exist");
        assert_eq!(overworld.seed, 2);
        assert_eq!(overworld.default_gamemode, GameType::Adventure);
        assert_eq!(overworld.difficulty, Difficulty::Peaceful);

        let nether = resolved
            .worlds
            .iter()
            .find(|world| world.name == "the_nether")
            .expect("nether should exist");
        assert_eq!(nether.seed, 3);
        assert_eq!(nether.default_gamemode, GameType::Creative);
        assert_eq!(nether.difficulty, Difficulty::Hard);
    }

    #[test]
    fn resolves_selectable_player_storage_backends() {
        const WORLDS: &str = r#"
[player_storage]
type = "%KIND%"

[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
"#;

        for kind in ["steel:disk", "steel:ram"] {
            let resolved = resolve(&WORLDS.replace("%KIND%", kind))
                .unwrap_or_else(|error| panic!("{kind} player storage should resolve: {error}"));
            assert_eq!(resolved.player_storage.kind.to_string(), kind);
        }

        assert_eq!(
            resolve(&WORLDS.replace("%KIND%", "steel:elsewhere")).err(),
            Some("unknown player storage steel:elsewhere".to_owned())
        );
    }

    #[test]
    fn resolves_explicit_portal_targets() {
        let resolved = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld2"
generator = "minecraft:overworld"
default = true
nether_portal_target = "the_nether2"
end_portal_target = "the_end2"

[[domains.minecraft.worlds]]
name = "the_nether2"
generator = "minecraft:the_nether"
nether_portal_target = "overworld2"

[[domains.minecraft.worlds]]
name = "the_end2"
generator = "minecraft:the_end"
"#,
        )
        .expect("explicit portal targets should resolve");

        let overworld = resolved
            .worlds
            .iter()
            .find(|world| world.name == "overworld2")
            .expect("overworld2 should exist");
        assert_eq!(
            overworld.nether_portal_target,
            Some(Identifier::new("minecraft", "the_nether2"))
        );
        assert_eq!(
            overworld.end_portal_target,
            Some(Identifier::new("minecraft", "the_end2"))
        );

        let nether = resolved
            .worlds
            .iter()
            .find(|world| world.name == "the_nether2")
            .expect("the_nether2 should exist");
        assert_eq!(
            nether.nether_portal_target,
            Some(Identifier::new("minecraft", "overworld2"))
        );
        assert_eq!(nether.end_portal_target, None);
    }

    #[test]
    fn rejects_missing_explicit_portal_target() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
nether_portal_target = "missing"
"#,
        )
        .expect_err("missing explicit portal target should be rejected");
        assert!(error.contains("nether_portal_target"));
        assert!(error.contains("missing"));
    }

    #[test]
    fn rejects_self_explicit_portal_target() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
end_portal_target = "overworld"
"#,
        )
        .expect_err("self explicit portal target should be rejected");
        assert!(error.contains("end_portal_target"));
        assert!(error.contains("must not target itself"));
    }

    #[test]
    fn rejects_end_portal_target_on_end_dimension_world() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true

[[domains.minecraft.worlds]]
name = "the_end"
generator = "minecraft:the_end"
end_portal_target = "overworld"
"#,
        )
        .expect_err("End-dimension world end_portal_target should be rejected");
        assert!(error.contains("end_portal_target"));
        assert!(error.contains("End-dimension worlds"));
    }

    #[test]
    fn rejects_end_portal_target_on_flat_end_dimension_world() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true

[[domains.minecraft.worlds]]
name = "flat_end"
generator = "minecraft:flat"
end_portal_target = "overworld"

[domains.minecraft.worlds.config]
dimension_type = "minecraft:the_end"
"#,
        )
        .expect_err("flat End-dimension world end_portal_target should be rejected");
        assert!(error.contains("end_portal_target"));
        assert!(error.contains("End-dimension worlds"));
    }

    #[test]
    fn rejects_end_portal_target_to_non_end_dimension_world() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
end_portal_target = "other_overworld"

[[domains.minecraft.worlds]]
name = "other_overworld"
generator = "minecraft:overworld"
"#,
        )
        .expect_err("end_portal_target should require an End-dimension target");
        assert!(error.contains("end_portal_target"));
        assert!(error.contains("End-dimension world"));
    }

    #[test]
    fn accepts_end_portal_target_to_flat_end_dimension_world() {
        let resolved = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
end_portal_target = "flat_end"

[[domains.minecraft.worlds]]
name = "flat_end"
generator = "minecraft:flat"

[domains.minecraft.worlds.config]
dimension_type = "minecraft:the_end"
"#,
        )
        .expect("flat End-dimension end_portal_target should resolve");
        let overworld = resolved
            .worlds
            .iter()
            .find(|world| world.name == "overworld")
            .expect("overworld should exist");
        assert_eq!(
            overworld.end_portal_target,
            Some(Identifier::new("minecraft", "flat_end"))
        );
    }

    #[test]
    fn rejects_cross_domain_explicit_portal_target() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
nether_portal_target = "other:the_nether"
"#,
        )
        .expect_err("cross-domain-looking portal target should be rejected");
        assert!(error.contains("nether_portal_target"));
    }

    #[test]
    fn rejects_reserved_global_domain() {
        let error = resolve(
            r#"
[domains.global]
default = true

[[domains.global.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true
"#,
        )
        .expect_err("global domain should be rejected");
        assert!(error.contains("reserved"));
    }

    #[test]
    fn rejects_duplicate_world_names() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
"#,
        )
        .expect_err("duplicate world names should be rejected");
        assert!(error.contains("duplicate world"));
    }

    #[test]
    fn rejects_missing_default_world() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:overworld"
"#,
        )
        .expect_err("missing default world should be rejected");
        assert!(error.contains("default world"));
    }

    #[test]
    fn rejects_unknown_generator() {
        let error = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "example:unknown"
default = true
"#,
        )
        .expect_err("unknown generator should be rejected");
        assert!(error.contains("unknown world generator"));
    }

    #[test]
    fn flat_generator_config_is_optional() {
        let resolved = resolve(
            r#"
[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:flat"
default = true
"#,
        )
        .expect("flat generator should default its config");

        assert_eq!(
            resolved.worlds[0].generator,
            Identifier::vanilla_static("flat")
        );
    }

    fn worlds_config_with_save_path(save_path: &str) -> Result<ResolvedWorldsConfig, String> {
        resolve(&format!(
            r#"
save_path = '{save_path}'

[domains.minecraft]
default = true

[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:flat"
default = true
"#
        ))
    }

    #[test]
    fn resolves_an_absolute_save_path() {
        let root = temp_dir().join("steel-absolute-save-root");
        let resolved = worlds_config_with_save_path(&root.display().to_string())
            .expect("an absolute save path should resolve");

        assert_eq!(resolved.save_path, root);
    }

    #[test]
    fn rejects_traversal_in_a_save_path() {
        let relative = worlds_config_with_save_path("../saves")
            .expect_err("a relative save path with .. should be rejected");
        assert!(relative.contains("save_path must be a clean path"));

        let absolute = temp_dir().join("..").join("saves");
        let absolute = worlds_config_with_save_path(&absolute.display().to_string())
            .expect_err("an absolute save path with .. should be rejected");
        assert!(absolute.contains("save_path must be a clean path"));
    }

    #[test]
    fn rejects_an_empty_save_path() {
        let error = worlds_config_with_save_path("").expect_err("an empty save path is not a root");
        assert!(error.contains("save_path must not be empty"));
    }

    #[test]
    fn world_storage_paths_stay_relative_to_the_save_root() {
        let absolute = temp_dir().display().to_string();
        assert_eq!(
            validate_relative_path(&absolute, "storage.config.path"),
            Err("storage.config.path must be relative".to_owned())
        );
        assert_eq!(
            validate_relative_path("region", "storage.config.path"),
            Ok(())
        );
    }

    #[test]
    fn view_distance_clamp_lifts_the_floor_on_both_sides() {
        let mut config = RuntimeConfig {
            view_distance: 10,
            ..RuntimeConfig::default()
        };
        assert_eq!(config.clamp_view_distance(0), 2);
        assert_eq!(config.clamp_view_distance(1), 2);
        assert_eq!(config.clamp_view_distance(2), 2);
        assert_eq!(config.clamp_view_distance(7), 7);
        assert_eq!(config.clamp_view_distance(32), 10);

        // A server configured below vanilla's floor still yields a usable value.
        config.view_distance = 1;
        assert_eq!(config.clamp_view_distance(1), 2);
        assert_eq!(config.clamp_view_distance(8), 2);
    }
}

#[cfg(test)]
mod resource_pack_tests {
    use super::*;
    use steel_protocol::packets::game::MAX_RESOURCE_PACK_HASH_LENGTH;

    fn config_with_pack(pack: ResourcePackConfig) -> RuntimeConfig {
        RuntimeConfig {
            resource_pack: Some(pack),
            ..RuntimeConfig::default()
        }
    }

    #[test]
    fn no_pack_means_no_packet() {
        assert!(
            RuntimeConfig::default()
                .resource_pack_push_packet()
                .is_none()
        );
    }

    #[test]
    fn an_empty_url_is_treated_as_unconfigured() {
        let config = config_with_pack(ResourcePackConfig {
            url: "   ".to_owned(),
            ..ResourcePackConfig::default()
        });
        assert!(config.resource_pack_push_packet().is_none());
    }

    #[test]
    fn the_push_packet_carries_the_configured_fields() {
        let config = config_with_pack(ResourcePackConfig {
            url: "https://example.com/pack.zip".to_owned(),
            hash: Some("0000000000000000000000000000000000000000".to_owned()),
            required: true,
            prompt: None,
        });

        let packet = config
            .resource_pack_push_packet()
            .expect("configured pack produces a packet");
        assert_eq!(packet.url, "https://example.com/pack.zip");
        assert!(packet.required);
        assert_eq!(packet.hash.len(), MAX_RESOURCE_PACK_HASH_LENGTH);
        // Vanilla treats the URL as the pack's identity.
        assert_eq!(
            packet.id,
            Uuid::new_v3(&Uuid::NAMESPACE_URL, b"https://example.com/pack.zip")
        );
    }

    #[test]
    fn a_missing_hash_is_sent_empty() {
        let config = config_with_pack(ResourcePackConfig {
            url: "https://example.com/pack.zip".to_owned(),
            ..ResourcePackConfig::default()
        });
        let packet = config.resource_pack_push_packet().expect("packet");
        assert_eq!(packet.hash, "");
        assert!(!packet.required);
    }
}
