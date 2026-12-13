use crate::entity::DEFAULT_MAX_AIR_SUPPLY;
use crate::permission::{PermissionGroupsConfig, PermissionSet};
use crate::player::KnownPlayer;
use crate::player::advancement::progress::AdvancementProgress;
use crate::player::player_data::PersistentStat;
use crate::player::player_data_storage::file_storage::FilePlayerDataStorage;
use crate::player::player_data_storage::known_players::{
    KnownPlayersFile, decode_known_players_file, encode_known_players_file,
};
use crate::player::player_data_storage::ops::{
    encode_operator_list, parse_operator_entries,
};
use crate::player::player_data_storage::stats::PlayerStatsFile;
use crate::player::player_data_storage::*;
use std::collections::BTreeMap;
use std::{
    env,
    time::{SystemTime, UNIX_EPOCH},
};
use steel_registry::stat::vanilla_stat_types;
use steel_registry::{
    REGISTRY, init_vanilla_registry, vanilla_blocks, vanilla_custom_stats, vanilla_items,
};
use tokio::fs;

fn temp_storage_root(name: &str) -> PathBuf {
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after unix epoch")
        .as_nanos();
    env::temp_dir().join(format!("steelmc-player-storage-{name}-{suffix}"))
}

fn encode_permissions(
    groups: &PermissionGroupsConfig,
    subjects: &PermissionSubjectIndex,
    names: &BTreeMap<Uuid, String>,
) -> Vec<u8> {
    encode_permissions_file(groups, subjects, names).expect("permission state should serialize")
}

fn sample_player_file(data_version: i32) -> PlayerDataFile {
    PlayerDataFile {
        data_version,
        pos: [1.0, 2.0, 3.0],
        motion: [0.0, 0.0, 0.0],
        rotation: [90.0, 10.0],
        on_ground: true,
        fall_flying: false,
        remaining_fire_ticks: 0,
        ticks_frozen: 0,
        is_in_powder_snow: false,
        was_in_powder_snow: false,
        has_visual_fire: false,
        health: 20.0,
        game_mode: 2,
        prev_game_mode: Some(0),
        abilities: AbilitiesFile {
            invulnerable: false,
            flying: false,
            may_fly: false,
            instabuild: false,
            may_build: true,
            flying_speed: 0.05,
            walking_speed: 0.1,
        },
        inventory: Vec::new(),
        selected_slot: 4,
        world: "lobby:void".to_owned(),
        food_level: 20,
        food_saturation_level: 5.0,
        food_exhaustion_level: 0.0,
        food_tick_timer: 0,
        experience_level: 7,
        experience_progress: 0.5,
        experience_total: 32,
        enchantment_seed: 1234,
        score: 9,
        seen_credits: true,
        root_vehicle: None,
        respawn_config: None,
        ender_pearls: Vec::new(),
        ender_items: Vec::new(),
        warden_spawn_tracker: WardenSpawnTrackerFile {
            ticks_since_last_warning: 12,
            warning_level: 2,
            cooldown_ticks: 40,
        },
        post_effects: vec!["minecraft:invert".to_owned(), "minecraft:blur".to_owned()],
        raid_omen_position: Some([-31, 64, 128]),
        entered_nether_position: Some([-1024.25, 72.0, 391.5]),
    }
}

fn sample_persistent_entity() -> PersistentEntity {
    PersistentEntity {
        entity_type: Identifier::vanilla_static("minecart"),
        uuid: [7; 16],
        pos: [4.0, 65.0, 6.0],
        motion: [0.0, 0.0, 0.0],
        rotation: [45.0, 0.0],
        fall_distance: 0.0,
        remaining_fire_ticks: 0,
        ticks_frozen: 0,
        is_in_powder_snow: false,
        was_in_powder_snow: false,
        has_visual_fire: false,
        on_ground: true,
        no_gravity: false,
        invulnerable: false,
        air_supply: DEFAULT_MAX_AIR_SUPPLY,
        portal_cooldown: 0,
        custom_name_nbt: Vec::new(),
        custom_name_visible: false,
        silent: false,
        glowing: false,
        tags: Vec::new(),
        custom_data_nbt: Vec::new(),
        nbt_data: Vec::new(),
        passengers: Vec::new(),
    }
}

fn sample_player_stats_file() -> PlayerStatsFile {
    let mut custom_stats = BTreeMap::new();
    custom_stats.insert(vanilla_custom_stats::JUMP.key.clone(), 14);
    custom_stats.insert(vanilla_custom_stats::WALK_ONE_CM.key.clone(), 3);
    custom_stats.insert(vanilla_custom_stats::TOTAL_WORLD_TIME.key.clone(), 5555);

    let mut broken_stats = BTreeMap::new();
    broken_stats.insert(vanilla_blocks::DIAMOND_BLOCK.key.clone(), 5);
    broken_stats.insert(vanilla_blocks::REINFORCED_DEEPSLATE.key.clone(), 1);

    let mut stats = BTreeMap::new();
    stats.insert(vanilla_stat_types::CUSTOM.key.clone(), custom_stats);
    stats.insert(vanilla_stat_types::BLOCK_MINED.key.clone(), broken_stats);

    PlayerStatsFile { stats }
}

#[tokio::test]
async fn atomic_path_replacement_retains_the_last_committed_generation() {
    let root = temp_storage_root("atomic-replacement");
    let path = root.join("state.dat");

    FilePlayerDataStorage::write_atomic_path_locked(&path, b"first".as_slice())
        .await
        .expect("first generation should publish");
    FilePlayerDataStorage::write_atomic_path_locked(&path, b"second".as_slice())
        .await
        .expect("second generation should publish");

    assert_eq!(
        fs::read(&path).await.expect("live file should be readable"),
        b"second"
    );
    assert_eq!(
        fs::read(FilePlayerDataStorage::atomic_backup_path(&path))
            .await
            .expect("backup should be readable"),
        b"first"
    );

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn interrupted_permissions_publication_recovers_before_the_next_update() {
    let root = temp_storage_root("permission-recovery");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let mut subjects = PermissionSubjectIndex::new();
    for (uuid, group) in [
        (Uuid::from_u128(10), "builder"),
        (Uuid::from_u128(20), "moderator"),
    ] {
        subjects.set(
            uuid,
            PermissionSubjectState::new(vec![group.to_owned()], PermissionSet::new()),
        );
    }
    let groups = PermissionGroupsConfig::default();
    let names = BTreeMap::new();
    storage
        .save_permissions_file(&encode_permissions(&groups, &subjects, &names))
        .await
        .expect("permissions.json should persist");

    let path = storage.permissions_file();
    let backup = FilePlayerDataStorage::atomic_backup_path(&path);
    let temporary = FilePlayerDataStorage::atomic_temp_path(&path);
    fs::rename(&path, &backup)
        .await
        .expect("legacy publication should reach its interrupted state");
    fs::write(&temporary, b"uncommitted replacement")
        .await
        .expect("uncommitted replacement should be staged");

    let (recovered_groups, mut recovered) = match storage.load_permissions_file().await {
        Ok(Some(loaded)) => loaded,
        Ok(None) => panic!("the last committed permissions.json should recover"),
        Err(error) => panic!("recovery should succeed: {error}"),
    };
    assert_eq!(recovered_groups, groups);
    assert_eq!(recovered.len(), 2);
    assert_eq!(
        recovered
            .get(Uuid::from_u128(10))
            .map(PermissionSubjectState::groups),
        Some(["builder".to_owned()].as_slice())
    );
    assert!(!temporary.exists());

    recovered.set(
        Uuid::from_u128(30),
        PermissionSubjectState::new(vec!["operator".to_owned()], PermissionSet::new()),
    );
    storage
        .save_permissions_file(&encode_permissions(&groups, &recovered, &names))
        .await
        .expect("an update after recovery should preserve existing subjects");
    let (_, updated) = match storage.load_permissions_file().await {
        Ok(Some(loaded)) => loaded,
        Ok(None) => panic!("updated permissions.json should load"),
        Err(error) => panic!("updated permissions should load: {error}"),
    };
    assert_eq!(updated.len(), 3);

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn corrupt_live_permissions_file_does_not_fall_back_to_its_backup() {
    let root = temp_storage_root("corrupt-live-permissions");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let mut subjects = PermissionSubjectIndex::new();
    subjects.set(
        Uuid::from_u128(42),
        PermissionSubjectState::new(vec!["op".to_owned()], PermissionSet::new()),
    );
    let groups = PermissionGroupsConfig::default();
    storage
        .save_permissions_file(&encode_permissions(&groups, &subjects, &BTreeMap::new()))
        .await
        .expect("permissions.json should persist");
    let path = storage.permissions_file();
    let backup = FilePlayerDataStorage::atomic_backup_path(&path);
    fs::copy(&path, &backup)
        .await
        .expect("valid backup should be staged");
    fs::write(&path, b"not valid permissions JSON")
        .await
        .expect("live permissions file should be corrupted for the test");

    let error = storage
        .load_permissions_file()
        .await
        .expect_err("a corrupt live permissions file must remain startup-fatal");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        fs::read_to_string(&path)
            .await
            .expect("corrupt live file should remain in place"),
        "not valid permissions JSON"
    );

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn interrupted_first_known_player_publication_discards_its_temporary_file() {
    let root = temp_storage_root("known-player-interrupted-first-write");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let uuid = Uuid::from_u128(42);
    let players =
        KnownPlayers::from_entries([KnownPlayer::with_expiration(uuid, "Steve", 1_234_567)]);
    let path = storage.known_players_file();
    let temporary = FilePlayerDataStorage::atomic_temp_path(&path);
    let bytes = encode_known_players_file(&KnownPlayersFile::from_known_players(&players))
        .expect("known players should encode");
    fs::write(&temporary, bytes)
        .await
        .expect("first publication should reach its interrupted state");

    let loaded = storage
        .load_known_players()
        .await
        .expect("uncommitted known-player state should be ignored");
    assert_eq!(loaded.entries(), []);
    assert!(!path.exists());
    assert!(!temporary.exists());

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn corrupt_known_player_cache_loads_as_empty() {
    let root = temp_storage_root("corrupt-known-players");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let path = storage.known_players_file();
    fs::write(&path, b"not a known-player cache")
        .await
        .expect("known-player cache should be corrupted for the test");

    let loaded = storage
        .load_known_players()
        .await
        .expect("a corrupt optional cache should not prevent startup");
    assert_eq!(loaded.entries(), []);
    assert_eq!(
        fs::read(&path)
            .await
            .expect("the corrupt cache should remain available for diagnosis"),
        b"not a known-player cache"
    );

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn incompatible_known_player_cache_version_loads_as_empty() {
    let root = temp_storage_root("incompatible-known-player-version");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let uuid = Uuid::from_u128(42);
    let players = KnownPlayers::from_entries([KnownPlayer::new(uuid, "Steve")]);
    let mut bytes = encode_known_players_file(&KnownPlayersFile::from_known_players(&players))
        .expect("known-player cache should encode");
    bytes[4..6].copy_from_slice(&u16::MAX.to_le_bytes());
    fs::write(storage.known_players_file(), bytes)
        .await
        .expect("incompatible known-player cache should be seeded");

    let loaded = storage
        .load_known_players()
        .await
        .expect("an incompatible optional cache should not prevent startup");
    assert_eq!(loaded.entries(), []);
    assert!(loaded.by_uuid(uuid).is_none());

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn interrupted_first_permissions_publication_does_not_apply_uncommitted_access() {
    let root = temp_storage_root("permission-interrupted-first-write");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let path = storage.permissions_file();
    let temporary = FilePlayerDataStorage::atomic_temp_path(&path);
    let mut subjects = PermissionSubjectIndex::new();
    subjects.set(
        Uuid::from_u128(42),
        PermissionSubjectState::new(vec!["op".to_owned()], PermissionSet::new()),
    );
    let contents = encode_permissions_file(
        &PermissionGroupsConfig::default(),
        &subjects,
        &BTreeMap::new(),
    )
    .expect("uncommitted permissions should serialize");
    fs::write(&temporary, contents)
        .await
        .expect("uncommitted permissions should be staged");

    let loaded = storage
        .load_permissions_file()
        .await
        .expect("uncommitted permissions should be ignored");
    assert!(loaded.is_none());
    assert!(!path.exists());
    assert!(!temporary.exists());

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn known_player_cache_round_trips_and_rejects_stale_writes() {
    let root = temp_storage_root("known-players");
    let storage = match FilePlayerDataStorage::new(root.clone()).await {
        Ok(storage) => storage,
        Err(error) => panic!("test storage should initialize: {error}"),
    };
    let uuid = Uuid::from_u128(42);
    let players =
        KnownPlayers::from_entries([KnownPlayer::with_expiration(uuid, "Steve", 1_234_567)]);

    let stale = storage
        .save_known_players_if_current(&players, || false)
        .await;
    assert!(matches!(stale, Ok(false)));
    assert!(!storage.known_players_file().exists());

    let saved = storage
        .save_known_players_if_current(&players, || true)
        .await;
    assert!(matches!(saved, Ok(true)));
    let loaded = storage.load_known_players().await;
    let Ok(loaded) = loaded else {
        panic!("known players should load");
    };
    assert_eq!(
        loaded.by_uuid(uuid).map(KnownPlayer::last_known_name),
        Some("Steve")
    );
    assert_eq!(
        loaded.by_uuid(uuid).map(KnownPlayer::expires_at_millis),
        Some(1_234_567)
    );

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[test]
fn known_player_cache_persists_vanillas_mru_limit() {
    let players = KnownPlayers::from_entries((0_u128..=1_000).map(|value| {
        KnownPlayer::with_expiration(Uuid::from_u128(value), format!("Player{value}"), 1_234_567)
    }));
    let encoded = encode_known_players_file(&KnownPlayersFile::from_known_players(&players));
    let Ok(encoded) = encoded else {
        panic!("known player cache should encode");
    };
    let decoded =
        decode_known_players_file(&encoded).and_then(KnownPlayersFile::into_known_players);
    let Ok(decoded) = decoded else {
        panic!("known player cache should decode");
    };

    assert_eq!(decoded.entries().len(), 1_000);
    assert!(decoded.by_uuid(Uuid::from_u128(999)).is_some());
    assert!(decoded.by_uuid(Uuid::from_u128(1_000)).is_none());
}

/// Builds the version 10 payload for the same player the roundtrip test uses.
fn sample_player_file_v10(current: &PlayerDataFile) -> PlayerDataFileV10 {
    PlayerDataFileV10 {
        data_version: 7,
        pos: current.pos,
        motion: current.motion,
        rotation: current.rotation,
        on_ground: current.on_ground,
        fall_flying: current.fall_flying,
        remaining_fire_ticks: current.remaining_fire_ticks,
        ticks_frozen: current.ticks_frozen,
        is_in_powder_snow: current.is_in_powder_snow,
        was_in_powder_snow: current.was_in_powder_snow,
        has_visual_fire: current.has_visual_fire,
        health: current.health,
        game_mode: current.game_mode,
        prev_game_mode: current.prev_game_mode,
        abilities: AbilitiesFile {
            invulnerable: current.abilities.invulnerable,
            flying: current.abilities.flying,
            may_fly: current.abilities.may_fly,
            instabuild: current.abilities.instabuild,
            may_build: current.abilities.may_build,
            flying_speed: current.abilities.flying_speed,
            walking_speed: current.abilities.walking_speed,
        },
        inventory: Vec::new(),
        selected_slot: current.selected_slot,
        world: current.world.clone(),
        food_level: current.food_level,
        food_saturation_level: current.food_saturation_level,
        food_exhaustion_level: current.food_exhaustion_level,
        food_tick_timer: current.food_tick_timer,
        experience_level: current.experience_level,
        experience_progress: current.experience_progress,
        experience_total: current.experience_total,
        enchantment_seed: current.enchantment_seed,
        score: current.score,
        seen_credits: current.seen_credits,
        root_vehicle: None,
        respawn_config: None,
        ender_pearls: Vec::new(),
        ender_items: Vec::new(),
    }
}

#[test]
fn a_version_10_player_file_still_loads() {
    // The warden spawn tracker was added in version 11. A save written before
    // it must not be rejected: the missing tracker gets vanilla defaults.
    let current = sample_player_file(PLAYER_DATA_VERSION);
    let old = sample_player_file_v10(&current);
    let encoded = encode_file(PLAYER_MAGIC, 10, wincode::serialize(&old))
        .expect("version 10 player file should encode");

    let decoded = decode_player_file(&encoded).expect("version 10 player file should decode");
    assert_eq!(decoded.world, current.world);
    assert_eq!(decoded.experience_level, current.experience_level);
    assert_eq!(decoded.warden_spawn_tracker.warning_level, 0);
    assert_eq!(decoded.warden_spawn_tracker.cooldown_ticks, 0);
    assert_eq!(decoded.warden_spawn_tracker.ticks_since_last_warning, 0);
}

#[test]
fn a_version_11_player_file_still_loads() {
    // `post_effects` was appended in version 12. A save written before it must
    // decode as an empty list, which is vanilla's "no screen effect" default.
    let current = sample_player_file(PLAYER_DATA_VERSION);
    let old = PlayerDataFileV11 {
        data_version: 11,
        pos: current.pos,
        motion: current.motion,
        rotation: current.rotation,
        on_ground: current.on_ground,
        fall_flying: current.fall_flying,
        remaining_fire_ticks: current.remaining_fire_ticks,
        ticks_frozen: current.ticks_frozen,
        is_in_powder_snow: current.is_in_powder_snow,
        was_in_powder_snow: current.was_in_powder_snow,
        has_visual_fire: current.has_visual_fire,
        health: current.health,
        game_mode: current.game_mode,
        prev_game_mode: current.prev_game_mode,
        abilities: current.abilities,
        inventory: current.inventory,
        selected_slot: current.selected_slot,
        world: current.world,
        food_level: current.food_level,
        food_saturation_level: current.food_saturation_level,
        food_exhaustion_level: current.food_exhaustion_level,
        food_tick_timer: current.food_tick_timer,
        experience_level: current.experience_level,
        experience_progress: current.experience_progress,
        experience_total: current.experience_total,
        enchantment_seed: current.enchantment_seed,
        score: current.score,
        seen_credits: current.seen_credits,
        root_vehicle: current.root_vehicle,
        respawn_config: current.respawn_config,
        ender_pearls: current.ender_pearls,
        ender_items: current.ender_items,
        warden_spawn_tracker: current.warden_spawn_tracker,
    };
    let encoded = encode_file(PLAYER_MAGIC, 11, wincode::serialize(&old))
        .expect("version 11 player file should encode");

    let decoded = decode_player_file(&encoded).expect("version 11 player file should decode");
    assert_eq!(decoded.post_effects, [] as [String; 0]);
    assert_eq!(decoded.warden_spawn_tracker.warning_level, 2);
}

#[test]
fn an_unknown_player_storage_version_is_rejected() {
    let current = sample_player_file(PLAYER_DATA_VERSION);
    let encoded = encode_file(PLAYER_MAGIC, 3, wincode::serialize(&current))
        .expect("player file should encode");
    let error = decode_player_file(&encoded).expect_err("version 3 must not be read");
    assert!(
        error
            .to_string()
            .contains("unsupported player data storage version")
    );
}

#[test]
fn a_newer_payload_data_version_is_rejected() {
    // A save from a future build must not be silently downgraded.
    let future = sample_player_file(PLAYER_DATA_VERSION + 1);
    let error = future
        .into_persistent()
        .expect_err("a newer payload version must be rejected");
    assert!(
        error
            .to_string()
            .contains("unsupported player data payload version")
    );
}

#[test]
fn player_file_roundtrip_preserves_domain_world_data() {
    let file = sample_player_file(PLAYER_DATA_VERSION);

    let encoded = encode_player_file(&file).expect("player file should encode");
    let decoded = decode_player_file(&encoded).expect("player file should decode");

    assert_eq!(
        u16::from_le_bytes([encoded[4], encoded[5]]),
        PLAYER_STORAGE_VERSION
    );
    assert_eq!(decoded.raid_omen_position, Some([-31, 64, 128]));
    assert_eq!(
        decoded.entered_nether_position,
        Some([-1024.25, 72.0, 391.5])
    );
    assert_eq!(decoded.world, "lobby:void");
    assert_eq!(decoded.game_mode, 2);
    assert_eq!(decoded.selected_slot, 4);
    assert_eq!(decoded.experience_level, 7);
    assert_eq!(decoded.experience_progress.to_bits(), 0.5_f32.to_bits());
    assert_eq!(decoded.experience_total, 32);
    assert_eq!(decoded.enchantment_seed, 1234);
    assert_eq!(decoded.score, 9);
    assert!(decoded.seen_credits);
    assert_eq!(decoded.warden_spawn_tracker.warning_level, 2);
    assert_eq!(decoded.warden_spawn_tracker.cooldown_ticks, 40);
    assert_eq!(decoded.warden_spawn_tracker.ticks_since_last_warning, 12);
    assert_eq!(
        decoded.post_effects,
        ["minecraft:invert".to_owned(), "minecraft:blur".to_owned()]
    );
    let persistent = decoded
        .into_persistent()
        .expect("player file should convert to persistent data");
    assert_eq!(persistent.raid_omen_position, Some([-31, 64, 128]));
    assert_eq!(
        persistent.entered_nether_position,
        Some([-1024.25, 72.0, 391.5])
    );
    assert_eq!(
        persistent.post_effects,
        [
            Identifier::vanilla_static("invert"),
            Identifier::vanilla_static("blur")
        ]
    );
}

#[test]
fn player_file_roundtrip_preserves_absent_previous_game_mode() {
    let mut file = sample_player_file(PLAYER_DATA_VERSION);
    file.prev_game_mode = None;

    let encoded = encode_player_file(&file).expect("player file should encode");
    let decoded = decode_player_file(&encoded).expect("player file should decode");
    let persistent = decoded
        .into_persistent()
        .expect("player file should convert");

    assert_eq!(persistent.prev_game_mode, None);
}

#[test]
fn global_file_roundtrip_preserves_last_active_domain() {
    let file = GlobalPlayerDataFile {
        data_version: GLOBAL_PLAYER_DATA_VERSION,
        last_active_domain: "minecraft".to_owned(),
    };

    let encoded = encode_global_file(&file).expect("global file should encode");
    let decoded = decode_global_file(&encoded).expect("global file should decode");

    assert_eq!(
        u16::from_le_bytes([encoded[4], encoded[5]]),
        GLOBAL_STORAGE_VERSION
    );
    assert_eq!(decoded.last_active_domain, "minecraft");
}

#[tokio::test]
async fn ops_file_distinguishes_missing_from_empty() {
    let root = temp_storage_root("ops-missing-empty");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let uuid = Uuid::from_u128(7);
    let names = BTreeMap::from([(uuid, "Steve".to_owned())]);

    assert!(
        storage
            .load_ops_file()
            .await
            .expect("a missing ops.json should not fail")
            .is_none(),
        "no file must be distinguishable from an empty list"
    );

    storage
        .save_ops_file(b"[]\n")
        .await
        .expect("empty ops.json should persist");
    assert_eq!(
        storage
            .load_ops_file()
            .await
            .expect("empty ops.json should read"),
        Some(vec![])
    );

    let bytes = encode_operator_list(&[uuid], &names).expect("ops.json should encode");
    storage
        .save_ops_file(&bytes)
        .await
        .expect("ops.json should persist");
    assert_eq!(
        storage.load_ops_file().await.expect("ops.json should load"),
        Some(vec![uuid])
    );
    let persisted = fs::read_to_string(storage.ops_file())
        .await
        .expect("ops.json should exist at its documented path");
    assert!(persisted.contains("\"name\":\"Steve\""), "{persisted}");
    assert!(
        !persisted.contains("\"groups\""),
        "ops.json must stay vanilla-only"
    );

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn saving_the_operator_list_keeps_vanilla_levels_and_the_bypass_flag() {
    let root = temp_storage_root("ops-preserve-flags");
    let storage = FilePlayerDataStorage::new(root.clone())
        .await
        .expect("test storage should initialize");
    let admin_uuid = Uuid::from_u128(21);
    let builder_uuid = Uuid::from_u128(22);
    let newcomer_uuid = Uuid::from_u128(23);
    // An administrator (or a vanilla tool) raised the level and granted the
    // bypass; a rewrite must not silently normalize those back to the defaults.
    let hand_edited = format!(
        r#"[{{"uuid":"{admin_uuid}","name":"Admin","level":3,"bypassesPlayerLimit":true}}]"#
    );
    fs::write(storage.ops_file(), hand_edited)
        .await
        .expect("hand-edited ops.json should be written");

    let names = BTreeMap::from([
        (admin_uuid, "Admin".to_owned()),
        (builder_uuid, "Builder".to_owned()),
        (newcomer_uuid, "Newcomer".to_owned()),
    ]);
    storage
        .save_operator_list(&[admin_uuid, newcomer_uuid], &names)
        .await
        .expect("ops.json should be rewritten");

    let entries = parse_operator_entries(
        &fs::read(storage.ops_file())
            .await
            .expect("rewritten ops.json should be readable"),
    )
    .expect("rewritten ops.json should stay vanilla-valid");
    let admin = entries
        .iter()
        .find(|entry| entry.uuid == admin_uuid.to_string())
        .expect("a retained operator must stay listed");
    assert_eq!(admin.level, 3, "an edited level must survive a rewrite");
    assert!(
        admin.bypasses_player_limit,
        "an edited bypass flag must survive a rewrite"
    );
    let newcomer = entries
        .iter()
        .find(|entry| entry.uuid == newcomer_uuid.to_string())
        .expect("a newly listed operator must be written");
    assert_eq!(newcomer.level, 4, "a new entry uses the vanilla default");
    assert!(
        !newcomer.bypasses_player_limit,
        "a new entry does not bypass the player limit"
    );
    assert!(
        entries.iter().all(|entry| entry.uuid != builder_uuid.to_string()),
        "an operator removed from the list must not be written"
    );

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn permissions_file_snapshot_uses_canonical_uuid_keys() {
    let root = temp_storage_root("permission-uuid-key");
    let storage = match FilePlayerDataStorage::new(root.clone()).await {
        Ok(storage) => storage,
        Err(error) => panic!("test storage should initialize: {error}"),
    };
    let target_uuid = Uuid::from_u128(42);
    let control_uuid = Uuid::from_u128(84);
    let mut seed = PermissionSubjectIndex::new();
    seed.set(
        target_uuid,
        PermissionSubjectState::new(vec!["builder".to_owned()], PermissionSet::new()),
    );
    seed.set(
        control_uuid,
        PermissionSubjectState::new(vec!["builder".to_owned()], PermissionSet::new()),
    );
    let groups = PermissionGroupsConfig::default();
    let names = BTreeMap::new();
    let canonical = target_uuid.to_string();
    let noncanonical = target_uuid.simple().to_string();
    let contents = String::from_utf8(
        encode_permissions_file(&groups, &seed, &names)
            .expect("permission subjects should serialize"),
    )
    .expect("permissions.json is UTF-8")
    .replace(&canonical, &noncanonical);
    fs::write(storage.permissions_file(), contents)
        .await
        .expect("noncanonical permission UUID should be seeded");

    let (_, mut subjects) = match storage.load_permissions_file().await {
        Ok(Some(loaded)) => loaded,
        Ok(None) => panic!("seeded permissions.json should load"),
        Err(error) => panic!("valid UUID spellings should load: {error}"),
    };
    assert_eq!(subjects.len(), 2);
    let removed = subjects
        .remove(target_uuid)
        .expect("target should be indexed by UUID");
    assert_eq!(removed.groups(), ["builder"]);
    storage
        .save_permissions_file(&encode_permissions(&groups, &subjects, &names))
        .await
        .expect("updated permission state should persist");

    let (_, reloaded) = match storage.load_permissions_file().await {
        Ok(Some(loaded)) => loaded,
        Ok(None) => panic!("updated permissions.json should load"),
        Err(error) => panic!("updated permission subjects should load: {error}"),
    };
    assert!(reloaded.get(target_uuid).is_none());
    assert_eq!(
        reloaded
            .get(control_uuid)
            .map(PermissionSubjectState::groups),
        Some(["builder".to_owned()].as_slice())
    );
    let persisted = fs::read_to_string(storage.permissions_file())
        .await
        .expect("updated permissions should be readable");
    assert!(!persisted.contains(&canonical));
    assert!(!persisted.contains(&noncanonical));

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[test]
fn player_file_roundtrip_preserves_root_vehicle() {
    let mut file = sample_player_file(PLAYER_DATA_VERSION);
    file.root_vehicle = Some(RootVehicleFile {
        attach: [3; 16],
        entity: sample_persistent_entity(),
    });

    let encoded = encode_player_file(&file).expect("player file should encode");
    let decoded = decode_player_file(&encoded).expect("player file should decode");
    let persistent = decoded
        .into_persistent()
        .expect("player file should convert");

    let Some(root_vehicle) = persistent.root_vehicle else {
        panic!("root vehicle should survive roundtrip");
    };
    assert_eq!(root_vehicle.attach, [3; 16]);
    assert_eq!(root_vehicle.entity.uuid, [7; 16]);
    assert_eq!(
        root_vehicle.entity.entity_type,
        Identifier::vanilla_static("minecart")
    );
    assert_eq!(
        root_vehicle.entity.pos.map(f64::to_bits),
        [4.0_f64.to_bits(), 65.0_f64.to_bits(), 6.0_f64.to_bits()]
    );
}

#[test]
fn player_file_roundtrip_preserves_respawn_config() {
    let mut file = sample_player_file(PLAYER_DATA_VERSION);
    file.respawn_config = Some(RespawnConfigFile {
        dimension: "minecraft:overworld".to_owned(),
        pos: [10, 64, -3],
        yaw: 181.0,
        pitch: -120.0,
        forced: false,
    });
    file.ender_pearls = vec![
        EnderPearlFile {
            world: "minecraft:overworld".to_owned(),
            entity: sample_persistent_entity(),
        },
        EnderPearlFile {
            world: "minecraft:the_nether".to_owned(),
            entity: sample_persistent_entity(),
        },
    ];

    let encoded = encode_player_file(&file).expect("player file should encode");
    let decoded = decode_player_file(&encoded).expect("player file should decode");
    let persistent = decoded
        .into_persistent()
        .expect("player file should convert");

    let Some(respawn_config) = persistent.respawn_config else {
        panic!("respawn config should survive roundtrip");
    };
    assert_eq!(
        respawn_config.respawn_data.dimension(),
        &Identifier::vanilla_static("overworld")
    );
    assert_eq!(respawn_config.respawn_data.pos(), BlockPos::new(10, 64, -3));
    assert_eq!(
        respawn_config.respawn_data.yaw.to_bits(),
        (-179.0_f32).to_bits()
    );
    assert_eq!(
        respawn_config.respawn_data.pitch.to_bits(),
        (-90.0_f32).to_bits()
    );
    assert!(!respawn_config.forced);

    assert_eq!(persistent.ender_pearls.len(), 2);
    assert_eq!(persistent.ender_pearls[0].world, "minecraft:overworld");
    assert_eq!(persistent.ender_pearls[1].world, "minecraft:the_nether");
    assert_eq!(persistent.ender_pearls[0].entity.uuid, [7; 16]);
    assert_eq!(
        persistent.ender_pearls[0].entity.pos.map(f64::to_bits),
        [4.0_f64.to_bits(), 65.0_f64.to_bits(), 6.0_f64.to_bits()]
    );
}

#[test]
fn stale_player_payload_version_is_rejected() {
    let file = sample_player_file(PLAYER_DATA_VERSION + 1);

    let error = file
        .into_persistent()
        .expect_err("newer unsupported payload version should fail");

    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn player_stats_file_roundtrips() {
    init_vanilla_registry();

    let file = sample_player_stats_file();

    let mut stats = file.into_persistent_stats();

    assert_eq!(stats.len(), 5);

    stats.push(PersistentStat {
        stat: vanilla_stat_types::ITEM_PICKED_UP.get(&*vanilla_items::DIAMOND),
        count: 934,
    });
    stats.push(PersistentStat {
        stat: vanilla_stat_types::BLOCK_MINED.get(&vanilla_blocks::EMERALD_BLOCK),
        count: 111,
    });

    let file =
        PlayerStatsFile::from_persistent_stats(&stats).expect("conversion should not have failed");
    assert_eq!(file.stats.len(), 3); // We added a new stat type to serialize

    let block_stats = &file.stats[&Identifier::vanilla_static("mined")];
    let expected = [
        ("minecraft:diamond_block", 5),
        ("minecraft:emerald_block", 111),
        ("minecraft:reinforced_deepslate", 1),
    ];

    for (i, (block, &count)) in block_stats.iter().enumerate() {
        assert_eq!(block.to_string(), expected[i].0);
        assert_eq!(count, expected[i].1);
    }
}

#[test]
fn duplicate_stat_fails_conversion() {
    init_vanilla_registry();

    let stats = vec![
        PersistentStat {
            stat: vanilla_stat_types::ITEM_PICKED_UP.get(&*vanilla_items::DIAMOND),
            count: 123,
        },
        PersistentStat {
            stat: vanilla_stat_types::ITEM_PICKED_UP.get(&*vanilla_items::DIAMOND),
            count: 456,
        },
    ];

    PlayerStatsFile::from_persistent_stats(&stats)
        .expect_err("conversion should have failed with duplicate stat");
}

#[tokio::test]
async fn in_memory_player_data_round_trips_per_domain() {
    let storage = PlayerDataStorage::in_memory();
    let uuid = Uuid::from_u128(7);
    let data = sample_player_file(PLAYER_DATA_VERSION)
        .into_persistent()
        .expect("player file should convert");

    storage
        .save_domain_data("lobby", uuid, &data)
        .await
        .expect("player data should be stored");

    let loaded = storage
        .load_domain("lobby", uuid)
        .await
        .expect("player data should load")
        .expect("player data should be present");
    assert_eq!(loaded.pos, data.pos);
    assert_eq!(loaded.game_mode, data.game_mode);

    assert!(
        storage
            .load_domain("other", uuid)
            .await
            .expect("player data should load")
            .is_none(),
        "domains must not share player data"
    );
    assert!(
        storage
            .load_domain("lobby", Uuid::from_u128(8))
            .await
            .expect("player data should load")
            .is_none(),
        "an unsaved player must have no data"
    );

    storage
        .save_global(
            uuid,
            &GlobalPlayerData {
                last_active_domain: "lobby".to_owned(),
            },
        )
        .await
        .expect("global data should be stored");
    assert_eq!(
        storage
            .load_global(uuid)
            .await
            .expect("global data should load")
            .map(|data| data.last_active_domain),
        Some("lobby".to_owned())
    );
}

#[tokio::test]
async fn disk_player_data_advancements_round_trip() {
    init_vanilla_registry();

    let root = temp_storage_root("advancements");
    let storage = match FilePlayerDataStorage::new(root.clone()).await {
        Ok(storage) => storage,
        Err(error) => panic!("test storage should initialize: {error}"),
    };
    let uuid = Uuid::from_u128(7);

    let advancement = REGISTRY
        .advancements
        .advancements()
        .iter()
        .copied()
        .find(|advancement| !advancement.requirements().names().is_empty())
        .expect("vanilla registry should contain an advancement with criteria");
    let criterion = advancement
        .requirements()
        .names()
        .into_iter()
        .next()
        .expect("advancement should have a criterion");
    let mut progress = AdvancementProgress::default();
    progress.update(advancement.requirements());
    progress.grant_progress(&criterion);

    let mut data = sample_player_file(PLAYER_DATA_VERSION)
        .into_persistent()
        .expect("player file should convert");
    data.advancements = vec![(advancement.key().clone(), progress)];

    storage
        .save_domain_data("lobby", uuid, &data)
        .await
        .expect("player data should be stored");
    let loaded = storage
        .load_domain("lobby", uuid)
        .await
        .expect("player data should load")
        .expect("player data should be present");

    assert_eq!(loaded.advancements.len(), 1);
    let (advancement_id, progress) = &loaded.advancements[0];
    assert_eq!(advancement_id, advancement.key());
    assert!(progress.has_progress());

    fs::remove_dir_all(root)
        .await
        .expect("temporary storage should be removable");
}

#[tokio::test]
async fn in_memory_known_player_cache_rejects_stale_writes() {
    let storage = PlayerDataStorage::in_memory();
    let uuid = Uuid::from_u128(42);
    let players =
        KnownPlayers::from_entries([KnownPlayer::with_expiration(uuid, "Steve", 1_234_567)]);

    let stale = storage
        .save_known_players_if_current(&players, || false)
        .await;
    assert!(matches!(stale, Ok(false)));
    assert_eq!(
        storage
            .load_known_players()
            .await
            .expect("known players should load")
            .by_uuid(uuid)
            .map(KnownPlayer::last_known_name),
        None
    );

    let saved = storage
        .save_known_players_if_current(&players, || true)
        .await;
    assert!(matches!(saved, Ok(true)));
    assert_eq!(
        storage
            .load_known_players()
            .await
            .expect("known players should load")
            .by_uuid(uuid)
            .map(KnownPlayer::last_known_name),
        Some("Steve")
    );
}

#[tokio::test]
async fn in_memory_permission_files_round_trip() {
    let storage = PlayerDataStorage::in_memory();
    let uuid = Uuid::from_u128(3);
    let mut subjects = PermissionSubjectIndex::new();
    subjects.set(
        uuid,
        PermissionSubjectState::new(vec!["builder".to_owned()], PermissionSet::new()),
    );
    let groups = PermissionGroupsConfig::default();
    let names = BTreeMap::new();

    assert!(
        storage
            .load_permissions_file()
            .await
            .expect("a fresh storage must not fail")
            .is_none(),
        "a fresh storage must hold no permissions file"
    );

    storage
        .save_permissions_file(&groups, &subjects, &names)
        .await
        .expect("permissions.json should be stored");
    let (stored_groups, stored_subjects) = match storage.load_permissions_file().await {
        Ok(Some(loaded)) => loaded,
        Ok(None) => panic!("stored permissions.json should load"),
        Err(error) => panic!("stored permissions.json should load: {error}"),
    };
    assert_eq!(stored_groups, groups);
    assert_eq!(stored_subjects, subjects);

    storage
        .save_operator_list(&[uuid], &names)
        .await
        .expect("ops.json should be stored");
    assert_eq!(
        storage
            .load_operator_list()
            .await
            .expect("ops.json should load"),
        Some(vec![uuid])
    );
}

#[test]
fn version_12_player_save_migrates_without_inventing_raid_origin() {
    let current = sample_player_file(10);
    let old = PlayerDataFileV12 {
        data_version: current.data_version,
        pos: current.pos,
        motion: current.motion,
        rotation: current.rotation,
        on_ground: current.on_ground,
        fall_flying: current.fall_flying,
        remaining_fire_ticks: current.remaining_fire_ticks,
        ticks_frozen: current.ticks_frozen,
        is_in_powder_snow: current.is_in_powder_snow,
        was_in_powder_snow: current.was_in_powder_snow,
        has_visual_fire: current.has_visual_fire,
        health: current.health,
        game_mode: current.game_mode,
        prev_game_mode: current.prev_game_mode,
        abilities: current.abilities,
        inventory: current.inventory,
        selected_slot: current.selected_slot,
        world: current.world,
        food_level: current.food_level,
        food_saturation_level: current.food_saturation_level,
        food_exhaustion_level: current.food_exhaustion_level,
        food_tick_timer: current.food_tick_timer,
        experience_level: current.experience_level,
        experience_progress: current.experience_progress,
        experience_total: current.experience_total,
        enchantment_seed: current.enchantment_seed,
        score: current.score,
        seen_credits: current.seen_credits,
        root_vehicle: current.root_vehicle,
        respawn_config: current.respawn_config,
        ender_pearls: current.ender_pearls,
        ender_items: current.ender_items,
        warden_spawn_tracker: current.warden_spawn_tracker,
        post_effects: current.post_effects,
    };
    let bytes = encode_file(PLAYER_MAGIC, 12, wincode::serialize(&old))
        .expect("the player data should serialize");
    let decoded = decode_player_file(&bytes).expect("the player file should decode");
    assert!(decoded.raid_omen_position.is_none());
    assert!(decoded.entered_nether_position.is_none());
    assert_eq!(decoded.post_effects.len(), 2);

    let old_v13 = PlayerDataFileV13 {
        base: old,
        raid_omen_position: Some([-31, 64, 128]),
    };
    let old_payload = wincode::serialize(&old_v13).expect("version 13 payload");
    let mut new_without_entry = sample_player_file(10);
    new_without_entry.entered_nether_position = None;
    let mut expected_current = old_payload;
    expected_current.extend(wincode::serialize(&None::<[f64; 3]>).expect("absent entry"));
    assert_eq!(
        wincode::serialize(&new_without_entry).expect("current payload"),
        expected_current
    );
    let bytes = encode_file(PLAYER_MAGIC, 13, wincode::serialize(&old_v13))
        .expect("version 13 player data should serialize");
    let decoded = decode_player_file(&bytes).expect("version 13 player data should decode");
    assert_eq!(decoded.raid_omen_position, Some([-31, 64, 128]));
    assert!(decoded.entered_nether_position.is_none());
    assert_eq!(decoded.post_effects.len(), 2);
}
