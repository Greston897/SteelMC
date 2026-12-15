use super::known_players::{
    KnownPlayersFile, decode_known_players_file, encode_known_players_file,
};
use super::ops::{encode_operator_entries, operators_from_file, parse_operator_entries};
use super::permissions_file::parse_permissions_file;
use super::stats::{PlayerStatsFile, serialize_player_stats_file};
use super::{
    GLOBAL_PLAYER_DATA_VERSION, GlobalPlayerData, GlobalPlayerDataFile, PlayerDataFile,
    decode_global_file, decode_player_file, encode_global_file, encode_player_file,
};
use crate::permission::{PermissionGroupsConfig, PermissionSubjectIndex};
use crate::player::advancement::PersistedAdvancements;
use crate::player::advancement::PersistedAdvancementsRef;
use crate::player::advancement::progress::AdvancementProgress;
use crate::player::player_data::{PersistentPlayerData, PersistentStat};
use crate::player::recipe_book::PersistentRecipeBook;
use crate::player::{KnownPlayers, Player};
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use steel_utils::Identifier;
use steel_utils::locks::{AsyncMutex, SyncMutex};
use tokio::io::AsyncWriteExt;
use tokio::sync::OwnedMutexGuard as OwnedAsyncMutexGuard;
use tokio::{fs, io};
use uuid::Uuid;

pub(crate) struct FilePlayerDataStorage {
    save_root: PathBuf,
    file_locks: SyncMutex<FxHashMap<PathBuf, Arc<AsyncMutex<()>>>>,
}

impl FilePlayerDataStorage {
    pub(crate) async fn new(save_root: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(save_root.join("global").join("players")).await?;
        Ok(Self {
            save_root,
            file_locks: SyncMutex::new(FxHashMap::default()),
        })
    }

    pub(crate) async fn save_domain(&self, domain: &str, player: &Player) -> io::Result<()> {
        let uuid = player.gameprofile.id();
        let data = PersistentPlayerData::from_player(player);
        self.save_domain_data(domain, uuid, &data).await
    }

    pub(crate) async fn save_domain_data(
        &self,
        domain: &str,
        uuid: Uuid,
        data: &PersistentPlayerData,
    ) -> io::Result<()> {
        self.save_domain_player_data(domain, uuid, data).await?;
        self.save_domain_player_stats(domain, uuid, data).await?;
        self.save_domain_player_advancements(domain, uuid, data)
            .await?;
        self.save_domain_player_recipe_book(domain, uuid, data)
            .await?;
        Ok(())
    }

    pub(crate) async fn save_domain_player_data(
        &self,
        domain: &str,
        uuid: Uuid,
        data: &PersistentPlayerData,
    ) -> io::Result<()> {
        let file = PlayerDataFile::from_persistent(data)?;
        let bytes = encode_player_file(&file)?;
        self.write_atomic_player_data(&self.domain_players_dir(domain), uuid, &bytes)
            .await?;
        log::debug!("Saved player data for {uuid} in domain {domain}");

        Ok(())
    }

    pub(crate) async fn save_domain_player_stats(
        &self,
        domain: &str,
        uuid: Uuid,
        data: &PersistentPlayerData,
    ) -> io::Result<()> {
        let player_stats_file = PlayerStatsFile::from_persistent_stats(&data.stats)?;
        let toml_string = serialize_player_stats_file(&player_stats_file);
        let final_path = Self::player_stats_file(&self.domain_players_dir(domain), uuid);
        let _guard = self.file_lock(&final_path).await;
        Self::write_atomic_path_locked(&final_path, toml_string.as_bytes()).await?;
        log::debug!("Saved player stats for {uuid} in domain {domain}");

        Ok(())
    }

    pub(crate) async fn save_domain_player_advancements(
        &self,
        domain: &str,
        uuid: Uuid,
        data: &PersistentPlayerData,
    ) -> io::Result<()> {
        let file = PersistedAdvancementsRef {
            entries: &data.advancements,
        };
        let json = serde_json::to_vec_pretty(&file)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let final_path = Self::player_advancements_file(&self.domain_players_dir(domain), uuid);
        let _guard = self.file_lock(&final_path).await;
        Self::write_atomic_path_locked(&final_path, &json).await?;
        log::debug!("Saved player advancements for {uuid} in domain {domain}");

        Ok(())
    }

    pub(crate) async fn save_domain_player_recipe_book(
        &self,
        domain: &str,
        uuid: Uuid,
        data: &PersistentPlayerData,
    ) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(&data.recipe_book)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let final_path = Self::player_recipe_book_file(&self.domain_players_dir(domain), uuid);
        let _guard = self.file_lock(&final_path).await;
        Self::write_atomic_path_locked(&final_path, &json).await?;
        log::debug!("Saved player recipe book for {uuid} in domain {domain}");
        Ok(())
    }

    pub(crate) async fn load_domain(
        &self,
        domain: &str,
        uuid: Uuid,
    ) -> io::Result<Option<PersistentPlayerData>> {
        let Some(mut data) = self.load_domain_player_data(domain, uuid).await? else {
            return Ok(None);
        };

        data.stats = match self.load_domain_player_stats(domain, uuid).await {
            Ok(Some(stats)) => stats,
            Ok(None) => {
                log::debug!("Using empty stats for {uuid} in domain {domain}");
                Vec::new()
            }
            Err(e) => {
                log::error!("Could not load stats for {uuid} in domain {domain}: {e}");
                Vec::new()
            }
        };

        data.advancements = match self.load_domain_player_advancements(domain, uuid).await {
            Ok(Some(advancements)) => advancements,
            Ok(None) => {
                log::debug!("Using empty advancements for {uuid} in domain {domain}");
                Vec::new()
            }
            Err(e) => {
                log::error!("Could not load advancements for {uuid} in domain {domain}: {e}");
                Vec::new()
            }
        };

        data.recipe_book = match self.load_domain_player_recipe_book(domain, uuid).await {
            Ok(Some(book)) => book,
            Ok(None) => PersistentRecipeBook::default(),
            Err(e) => {
                log::error!("Could not load recipe book for {uuid} in domain {domain}: {e}");
                PersistentRecipeBook::default()
            }
        };

        Ok(Some(data))
    }

    pub(crate) async fn load_domain_player_recipe_book(
        &self,
        domain: &str,
        uuid: Uuid,
    ) -> io::Result<Option<PersistentRecipeBook>> {
        let domain_dir = self.domain_players_dir(domain);
        let path = Self::player_recipe_book_file(&domain_dir, uuid);
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }
        let bytes = fs::read(&path).await?;
        serde_json::from_slice(&bytes).map(Some).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid player recipe book for {uuid} in domain {domain}: {e}"),
            )
        })
    }

    pub(crate) async fn load_domain_player_data(
        &self,
        domain: &str,
        uuid: Uuid,
    ) -> io::Result<Option<PersistentPlayerData>> {
        let domain_dir = self.domain_players_dir(domain);
        let path = Self::player_data_file(&domain_dir, uuid);
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }
        let bytes = fs::read(&path).await?;
        let file = decode_player_file(&bytes)?;
        let data = file.into_persistent()?;
        log::debug!("Loaded player data for {uuid} in domain {domain}");

        Ok(Some(data))
    }

    pub(crate) async fn load_domain_player_stats(
        &self,
        domain: &str,
        uuid: Uuid,
    ) -> io::Result<Option<Vec<PersistentStat>>> {
        let domain_dir = self.domain_players_dir(domain);
        let path = Self::player_stats_file(&domain_dir, uuid);
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }

        let string = fs::read_to_string(&path).await?;
        let stats_file: PlayerStatsFile = toml::from_str(&string).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid player stats for {uuid} in domain {domain}: {e}"),
            )
        })?;
        let persistent_stats = stats_file.into_persistent_stats();
        log::debug!("Loaded player stats for {uuid} in domain {domain}");

        Ok(Some(persistent_stats))
    }

    pub(crate) async fn load_domain_player_advancements(
        &self,
        domain: &str,
        uuid: Uuid,
    ) -> io::Result<Option<Vec<(Identifier, AdvancementProgress)>>> {
        let domain_dir = self.domain_players_dir(domain);
        let path = Self::player_advancements_file(&domain_dir, uuid);
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }

        let bytes = fs::read(&path).await?;
        let file: PersistedAdvancements = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid player advancements for {uuid} in domain {domain}: {e}"),
            )
        })?;
        log::debug!("Loaded player advancements for {uuid} in domain {domain}");

        Ok(Some(file.entries))
    }

    pub(crate) async fn load_global(&self, uuid: Uuid) -> io::Result<Option<GlobalPlayerData>> {
        let path = Self::player_data_file(&self.global_players_dir(), uuid);
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }
        let bytes = fs::read(&path).await?;
        let file = decode_global_file(&bytes)?;
        Ok(Some(GlobalPlayerData {
            last_active_domain: file.last_active_domain,
        }))
    }

    pub(crate) async fn load_known_players(&self) -> io::Result<KnownPlayers> {
        let path = self.known_players_file();
        let _guard = self.file_lock(&path).await;
        match Self::read_known_players_file_locked(&path).await {
            Ok(players) => Ok(players),
            Err(error) => {
                log::warn!(
                    "Failed to load known player cache from {}: {error}. Starting with an empty cache",
                    path.display()
                );
                Ok(KnownPlayers::new())
            }
        }
    }

    async fn read_known_players_file_locked(path: &Path) -> io::Result<KnownPlayers> {
        if !Self::recover_missing_atomic_path_locked(path).await? {
            return Ok(KnownPlayers::new());
        }
        let bytes = fs::read(path).await?;
        decode_known_players_file(&bytes)?.into_known_players()
    }

    pub(crate) async fn save_known_players_if_current(
        &self,
        players: &KnownPlayers,
        is_current: impl FnOnce() -> bool + Send,
    ) -> io::Result<bool> {
        let path = self.known_players_file();
        let _guard = self.file_lock(&path).await;
        if !is_current() {
            return Ok(false);
        }
        let bytes = encode_known_players_file(&KnownPlayersFile::from_known_players(players))?;
        Self::write_atomic_path_locked(&path, &bytes).await?;
        Ok(true)
    }

    pub(crate) async fn save_global(&self, uuid: Uuid, data: &GlobalPlayerData) -> io::Result<()> {
        let file = GlobalPlayerDataFile {
            data_version: GLOBAL_PLAYER_DATA_VERSION,
            last_active_domain: data.last_active_domain.clone(),
        };
        let bytes = encode_global_file(&file)?;
        self.write_atomic_player_data(&self.global_players_dir(), uuid, &bytes)
            .await
    }

    /// Reads `ops.json`, returning `None` when the file does not exist.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the file cannot be read, or an
    /// [`io::ErrorKind::InvalidData`] error when it is not a vanilla list.
    pub(crate) async fn load_ops_file(&self) -> io::Result<Option<Vec<Uuid>>> {
        let path = self.ops_file();
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }
        operators_from_file(Some(fs::read(path).await?))
    }

    /// Rewrites `ops.json` for `uuids`, keeping the vanilla `level` and
    /// `bypassesPlayerLimit` of entries that stay on the list.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the file cannot be read or written, or an
    /// [`io::ErrorKind::InvalidData`] error when the current file is rejected.
    pub(crate) async fn save_operator_list(
        &self,
        uuids: &[Uuid],
        names: &BTreeMap<Uuid, String>,
    ) -> io::Result<()> {
        let path = self.ops_file();
        let _guard = self.file_lock(&path).await;
        let existing = if Self::recover_missing_atomic_path_locked(&path).await? {
            parse_operator_entries(&fs::read(&path).await?)?
        } else {
            Vec::new()
        };
        let bytes = encode_operator_entries(uuids, names, &existing)?;
        Self::write_atomic_path_locked(&path, &bytes).await
    }

    /// Reads `permissions.json`, returning `None` when the file does not exist.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the file cannot be read, or an
    /// [`io::ErrorKind::InvalidData`] error when the document is rejected.
    pub(crate) async fn load_permissions_file(
        &self,
    ) -> io::Result<Option<(PermissionGroupsConfig, PermissionSubjectIndex)>> {
        let path = self.permissions_file();
        let _guard = self.file_lock(&path).await;
        if !Self::recover_missing_atomic_path_locked(&path).await? {
            return Ok(None);
        }
        let bytes = fs::read(path).await?;
        parse_permissions_file(&bytes).map(Some)
    }

    pub(crate) async fn save_permissions_file(&self, bytes: &[u8]) -> io::Result<()> {
        let path = self.permissions_file();
        let _guard = self.file_lock(&path).await;
        Self::write_atomic_path_locked(&path, bytes).await
    }

    pub(crate) fn global_dir(&self) -> PathBuf {
        self.save_root.join("global")
    }

    pub(crate) fn global_players_dir(&self) -> PathBuf {
        self.global_dir().join("players")
    }

    /// Vanilla `ops.json`: the operator list only.
    pub(crate) fn ops_file(&self) -> PathBuf {
        self.global_dir().join("ops.json")
    }

    /// Steel `permissions.json`: groups plus per-player permission state.
    pub(crate) fn permissions_file(&self) -> PathBuf {
        self.global_dir().join("permissions.json")
    }

    pub(crate) fn known_players_file(&self) -> PathBuf {
        self.global_dir().join("known_players.dat")
    }

    pub(crate) fn domain_players_dir(&self, domain: &str) -> PathBuf {
        self.save_root.join(domain).join("players")
    }

    pub(crate) fn player_data_file(players_dir: &Path, uuid: Uuid) -> PathBuf {
        players_dir.join(format!("data/{uuid}"))
    }

    pub(crate) fn player_stats_file(players_dir: &Path, uuid: Uuid) -> PathBuf {
        players_dir.join(format!("stats/{uuid}.toml"))
    }

    pub(crate) fn player_advancements_file(players_dir: &Path, uuid: Uuid) -> PathBuf {
        players_dir.join(format!("advancements/{uuid}.json"))
    }
    pub(crate) fn player_recipe_book_file(players_dir: &Path, uuid: Uuid) -> PathBuf {
        players_dir.join(format!("{uuid}.recipe_book.json"))
    }

    async fn file_lock(&self, path: &Path) -> OwnedAsyncMutexGuard<()> {
        let mutex = Arc::clone(
            self.file_locks
                .lock()
                .entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        );

        mutex.lock_owned().await
    }

    async fn write_atomic_player_data(
        &self,
        players_dir: &Path,
        uuid: Uuid,
        bytes: &[u8],
    ) -> io::Result<()> {
        let final_path = Self::player_data_file(players_dir, uuid);
        let _guard = self.file_lock(&final_path).await;
        Self::write_atomic_path_locked(&final_path, bytes).await
    }

    pub(crate) async fn write_atomic_path_locked(
        final_path: &Path,
        bytes: &[u8],
    ) -> io::Result<()> {
        let Some(parent) = final_path.parent() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "atomic write path has no parent",
            ));
        };
        fs::create_dir_all(parent).await?;
        let temp_path = Self::atomic_temp_path(final_path);
        let backup_path = Self::atomic_backup_path(final_path);
        let backup_temp_path = Self::atomic_temp_path(&backup_path);

        Self::write_synced_file(&temp_path, bytes).await?;
        if fs::try_exists(final_path).await? {
            Self::copy_synced_file(final_path, &backup_temp_path).await?;
            fs::rename(&backup_temp_path, &backup_path).await?;
        }
        fs::rename(&temp_path, final_path).await?;
        if let Err(error) = Self::sync_parent(parent).await {
            tracing::error!(
                %error,
                path = %final_path.display(),
                "Atomic data-file replacement committed, but directory sync failed; crash durability is uncertain"
            );
        }
        Ok(())
    }

    pub(crate) fn atomic_temp_path(path: &Path) -> PathBuf {
        let extension = path.extension().and_then(|value| value.to_str());
        path.with_extension(match extension {
            Some(extension) => format!("{extension}.tmp"),
            None => "tmp".to_owned(),
        })
    }

    pub(crate) fn atomic_backup_path(path: &Path) -> PathBuf {
        let extension = path.extension().and_then(|value| value.to_str());
        path.with_extension(match extension {
            Some(extension) => format!("{extension}_old"),
            None => "old".to_owned(),
        })
    }

    async fn recover_missing_atomic_path_locked(final_path: &Path) -> io::Result<bool> {
        if fs::try_exists(final_path).await? {
            return Ok(true);
        }

        let backup_path = Self::atomic_backup_path(final_path);
        if fs::try_exists(&backup_path).await? {
            fs::rename(&backup_path, final_path).await?;
            let Some(parent) = final_path.parent() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "atomic recovery path has no parent",
                ));
            };
            Self::sync_parent(parent).await?;
            let temp_path = Self::atomic_temp_path(final_path);
            if fs::try_exists(&temp_path).await?
                && let Err(error) = fs::remove_file(&temp_path).await
            {
                tracing::warn!(
                    %error,
                    path = %temp_path.display(),
                    "Failed to remove an uncommitted atomic-write temporary file"
                );
            }
            tracing::warn!(
                path = %final_path.display(),
                backup = %backup_path.display(),
                "Recovered a missing data file from its last committed backup"
            );
            return Ok(true);
        }

        let temp_path = Self::atomic_temp_path(final_path);
        if fs::try_exists(&temp_path).await? {
            if let Err(error) = fs::remove_file(&temp_path).await {
                tracing::warn!(
                    %error,
                    path = %temp_path.display(),
                    "Failed to remove an uncommitted atomic-write temporary file"
                );
            }
            tracing::warn!(
                path = %final_path.display(),
                temporary = %temp_path.display(),
                "Discarded an interrupted data-file publication with no committed generation"
            );
        }

        Ok(false)
    }

    async fn write_synced_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = fs::File::create(path).await?;
        file.write_all(bytes).await?;
        file.sync_all().await
    }

    async fn copy_synced_file(source: &Path, destination: &Path) -> io::Result<()> {
        let mut source = fs::File::open(source).await?;
        let mut destination = fs::File::create(destination).await?;
        io::copy(&mut source, &mut destination).await?;
        destination.sync_all().await
    }

    async fn sync_parent(parent: &Path) -> io::Result<()> {
        // Runtime check so the `.await`s stay present on all platforms for clippy;
        // on Windows the branch never runs (directory fsync is unix-only).
        if cfg!(unix) {
            fs::File::open(parent).await?.sync_all().await?;
        }
        Ok(())
    }
}
