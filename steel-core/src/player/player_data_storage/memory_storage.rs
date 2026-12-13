use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use steel_utils::locks::SyncMutex;
use tokio::io;
use uuid::Uuid;

use super::GlobalPlayerData;
use super::ops::{encode_operator_entries, operators_from_file, parse_operator_entries};
use super::permissions_file::parse_permissions_file;
use crate::permission::{PermissionGroupsConfig, PermissionSubjectIndex};
use crate::player::player_data::PersistentPlayerData;
use crate::player::{KnownPlayers, Player};

/// Player data storage that keeps everything in RAM and never touches disk.
#[derive(Default)]
pub(crate) struct MemoryPlayerDataStorage {
    state: SyncMutex<MemoryState>,
}

#[derive(Default)]
struct MemoryState {
    domain_players: FxHashMap<String, FxHashMap<Uuid, PersistentPlayerData>>,
    global_players: FxHashMap<Uuid, GlobalPlayerData>,
    permissions_file: Option<Vec<u8>>,
    ops_file: Option<Vec<u8>>,
    known_players: KnownPlayers,
}

impl MemoryPlayerDataStorage {
    pub(crate) fn save_domain(&self, domain: &str, player: &Player) {
        let data = PersistentPlayerData::from_player(player);
        self.save_domain_data(domain, player.gameprofile.id(), &data);
    }

    pub(crate) fn save_domain_data(&self, domain: &str, uuid: Uuid, data: &PersistentPlayerData) {
        self.state
            .lock()
            .domain_players
            .entry(domain.to_owned())
            .or_default()
            .insert(uuid, data.clone());
    }

    pub(crate) fn load_domain(&self, domain: &str, uuid: Uuid) -> Option<PersistentPlayerData> {
        self.state
            .lock()
            .domain_players
            .get(domain)?
            .get(&uuid)
            .cloned()
    }

    pub(crate) fn save_global(&self, uuid: Uuid, data: &GlobalPlayerData) {
        self.state.lock().global_players.insert(uuid, data.clone());
    }

    pub(crate) fn load_global(&self, uuid: Uuid) -> Option<GlobalPlayerData> {
        self.state.lock().global_players.get(&uuid).cloned()
    }

    pub(crate) fn save_permissions_file(&self, bytes: &[u8]) {
        self.state.lock().permissions_file = Some(bytes.to_vec());
    }

    pub(crate) fn load_permissions_file(
        &self,
    ) -> io::Result<Option<(PermissionGroupsConfig, PermissionSubjectIndex)>> {
        let Some(bytes) = self.state.lock().permissions_file.clone() else {
            return Ok(None);
        };
        parse_permissions_file(&bytes).map(Some)
    }

    pub(crate) fn save_ops_file(&self, bytes: &[u8]) {
        self.state.lock().ops_file = Some(bytes.to_vec());
    }

    pub(crate) fn save_operator_list(
        &self,
        uuids: &[Uuid],
        names: &BTreeMap<Uuid, String>,
    ) -> io::Result<()> {
        let mut state = self.state.lock();
        let existing = match &state.ops_file {
            Some(bytes) => parse_operator_entries(bytes)?,
            None => Vec::new(),
        };
        let bytes = encode_operator_entries(uuids, names, &existing)?;
        state.ops_file = Some(bytes);
        Ok(())
    }

    pub(crate) fn load_ops_file(&self) -> io::Result<Option<Vec<Uuid>>> {
        let bytes = self.state.lock().ops_file.clone();
        operators_from_file(bytes)
    }

    /// Mirrors the file backend: the publication lock is held across `is_current`
    /// so a stale snapshot cannot overwrite a newer one.
    pub(crate) fn save_known_players_if_current(
        &self,
        players: &KnownPlayers,
        is_current: impl FnOnce() -> bool + Send,
    ) -> bool {
        let mut state = self.state.lock();
        if !is_current() {
            return false;
        }
        state.known_players = players.clone();
        true
    }

    pub(crate) fn load_known_players(&self) -> KnownPlayers {
        self.state.lock().known_players.clone()
    }
}
