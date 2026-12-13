use std::collections::BTreeMap;
use std::io;

use steel_utils::Identifier;

use crate::permission::{
    OP_GROUP, PermissionGroupStoreError, PermissionGroupsConfig, PermissionMetadataValue,
    PermissionSubjectIndex,
};

use super::{
    Arc, FnServerJob, PermissionGroupManager, PermissionGroupManagerError,
    PermissionGroupUpdateError, PermissionSet, PermissionSubjectState, Player,
    PlayerPermissionUpdateError, Server, ServerJobContext, Uuid,
};

const BYPASSES_PLAYER_LIMIT: Identifier =
    Identifier::new_static(Identifier::STEEL_NAMESPACE, "bypasses_player_limit");

pub(super) fn validate_player_permission_group_update<E>(
    manager: &PermissionGroupManager,
    previous_groups: &[String],
    updated_groups: &[String],
) -> Result<(), PlayerPermissionUpdateError<E>> {
    for group in updated_groups {
        let already_assigned = previous_groups.iter().any(|current| current == group);
        if !already_assigned && !manager.contains_group(group) {
            return Err(PlayerPermissionUpdateError::UnknownGroup(group.clone()));
        }
    }
    Ok(())
}

impl Server {
    /// Resolves vanilla's `bypassesPlayerLimit` flag from global boolean metadata
    /// `steel:bypasses_player_limit`, including inherited groups. Operator membership
    /// alone does not grant it.
    #[must_use]
    pub(crate) fn can_bypass_player_limit(&self, uuid: Uuid) -> bool {
        let subject = self.player_permission_state(uuid).unwrap_or_default();
        self.permission_groups
            .effective_metadata(subject.groups(), subject.metadata_overrides())
            .resolve(&BYPASSES_PLAYER_LIMIT)
            .and_then(PermissionMetadataValue::as_bool)
            == Some(true)
    }

    pub(super) fn apply_cached_or_default_permission_state(&self, player: &Player) -> u64 {
        let state = self
            .player_permission_states
            .read()
            .get(player.gameprofile.id())
            .cloned()
            .unwrap_or_default();
        self.apply_player_permission_state(player, state)
    }

    fn apply_player_permission_state(&self, player: &Player, state: PermissionSubjectState) -> u64 {
        let (groups, overrides, metadata_overrides) = state.into_parts();
        for group in &groups {
            if !self.permission_groups.contains_group(group) {
                log::warn!(
                    "Player {} has unknown permission group {group}",
                    player.gameprofile.name()
                );
            }
        }
        let effective = self
            .permission_groups
            .effective_permissions(&groups, &overrides);
        let effective_metadata = self
            .permission_groups
            .effective_metadata(&groups, &metadata_overrides);
        player.set_permission_state(
            groups,
            overrides,
            metadata_overrides,
            effective,
            effective_metadata,
        )
    }

    /// Returns one player's cached persisted permission state.
    #[must_use]
    pub fn player_permission_state(&self, uuid: Uuid) -> Option<PermissionSubjectState> {
        self.player_permission_states.read().get(uuid).cloned()
    }

    /// Returns whether the latest published subject state assigns the operator group.
    #[must_use]
    pub(crate) fn is_operator(&self, uuid: Uuid) -> bool {
        self.player_permission_states
            .read()
            .get(uuid)
            .is_some_and(|state| state.groups().iter().any(|group| group == OP_GROUP))
    }

    /// Captures effective command permissions from the latest published subject and group state.
    #[must_use]
    pub(crate) fn command_permission_snapshot(&self, uuid: Uuid) -> PermissionSet {
        let subject = self.player_permission_state(uuid).unwrap_or_default();
        self.permission_groups
            .effective_permissions(subject.groups(), subject.overrides())
    }

    /// Atomically edits one player's persisted permission state.
    ///
    /// Persistence completes before the cache is published. An online player is
    /// refreshed from the latest cached snapshot at the server job tick stage.
    ///
    /// # Errors
    ///
    /// Returns an edit error, an unknown newly assigned group, or a storage error.
    pub async fn try_update_player_permissions<T, E>(
        self: &Arc<Self>,
        uuid: Uuid,
        update: impl FnOnce(PermissionSubjectState) -> Result<(PermissionSubjectState, T), E> + Send,
    ) -> Result<(PermissionSubjectState, T), PlayerPermissionUpdateError<E>>
    where
        T: Send,
        E: Send,
    {
        let _guard = self.player_permission_updates.lock().await;
        let mut states = self.player_permission_states.read().clone();
        let current = states.get(uuid).cloned().unwrap_or_default();
        let previous_groups = current.groups().to_vec();
        let (updated, result) = update(current).map_err(PlayerPermissionUpdateError::Edit)?;
        validate_player_permission_group_update(
            &self.permission_groups,
            &previous_groups,
            updated.groups(),
        )?;

        if updated.is_empty() {
            states.remove(uuid);
        } else {
            states.set(uuid, updated.clone());
        }
        self.player_data_storage
            .save_permissions_file(
                &self.permission_groups.config_snapshot(),
                &states,
                &self.known_player_names(),
            )
            .await?;
        let operators: Vec<Uuid> = states
            .entries()
            .filter(|(_, state)| state.groups().iter().any(|group| group == OP_GROUP))
            .map(|(uuid, _)| uuid)
            .collect();
        self.player_data_storage
            .save_operator_list(&operators, &self.known_player_names())
            .await?;

        *self.player_permission_states.write() = states;
        self.queue_player_permission_refresh(uuid);
        Ok((updated, result))
    }

    /// Reconciles vanilla `ops.json` and Steel `permissions.json` at startup.
    ///
    /// `permissions.json` owns groups and per-player rules. `ops.json` is the
    /// vanilla source of truth for operators and is rewritten from the `op` group
    /// after every load, so the two never disagree: a player listed there gains
    /// `op`, and a player whose line was deleted loses `op` while keeping their
    /// other groups and rules.
    ///
    /// A missing `ops.json` grants nothing. `op` is deliberately not written to
    /// `permissions.json`, so there is nothing in that file to seed from; vanilla
    /// behaves the same way, where deleting `ops.json` leaves the server with no
    /// operators. Re-adding a line is how an operator is restored.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a file cannot be read or written.
    pub(super) async fn load_permission_state(&self) -> io::Result<()> {
        if let Some((groups, subjects)) = self.player_data_storage.load_permissions_file().await? {
            self.permission_groups
                .replace_config(groups)
                .await
                .map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid groups in permissions.json: {error}"),
                    )
                })?;
            *self.player_permission_states.write() = subjects;
        }

        let mut states = self.player_permission_states.read().clone();
        let listed = match self.player_data_storage.load_operator_list().await? {
            Some(operators) => {
                let revoked = strip_operators(&mut states, &operators);
                if revoked > 0 {
                    log::info!("Revoked operator from {revoked} player(s) missing from ops.json");
                }
                operators
            }
            // No file: nobody is an operator, as in vanilla. Any `op` still in
            // memory is stale and is stripped so the rewritten file matches.
            None => {
                let revoked = strip_operators(&mut states, &[]);
                if revoked > 0 {
                    log::info!("Revoked operator from {revoked} player(s): ops.json is missing");
                }
                Vec::new()
            }
        };
        for uuid in &listed {
            let state = states.get(*uuid).cloned().unwrap_or_default();
            if !state.groups().iter().any(|group| group == OP_GROUP) {
                let state = grant_operator_group(&state);
                states.set(*uuid, state);
            }
        }

        *self.player_permission_states.write() = states;
        self.write_permission_files().await
    }

    /// Writes both permission files from the current published state.
    ///
    /// # Errors
    ///
    /// Returns a storage or encoding error.
    pub(super) async fn write_permission_files(&self) -> io::Result<()> {
        let names = self.known_player_names();
        let states = self.player_permission_states.read().clone();
        self.player_data_storage
            .save_permissions_file(&self.permission_groups.config_snapshot(), &states, &names)
            .await?;
        let operators: Vec<Uuid> = states
            .entries()
            .filter(|(_, state)| state.groups().iter().any(|group| group == OP_GROUP))
            .map(|(uuid, _)| uuid)
            .collect();
        self.player_data_storage
            .save_operator_list(&operators, &names)
            .await
    }

    /// Last known name for each cached player identity.
    fn known_player_names(&self) -> BTreeMap<Uuid, String> {
        let known = self.known_players.lock();
        known
            .snapshot()
            .0
            .entries()
            .iter()
            .map(|player| (player.uuid(), player.last_known_name().to_owned()))
            .collect()
    }

    /// Persists both group configs after a group edit, which changes
    /// `permissions.json` but never the operator set.
    ///
    /// # Errors
    ///
    /// Returns a storage or encoding error.
    pub(super) async fn write_groups_file(&self) -> io::Result<()> {
        let names = self.known_player_names();
        let states = self.player_permission_states.read().clone();
        self.player_data_storage
            .save_permissions_file(&self.permission_groups.config_snapshot(), &states, &names)
            .await
    }

    /// Replaces the complete permission group config and refreshes online players.
    ///
    /// # Errors
    ///
    /// Returns an error when validation or persistence fails.
    pub async fn replace_permission_groups(
        self: &Arc<Self>,
        config: PermissionGroupsConfig,
    ) -> Result<(), PermissionGroupManagerError> {
        self.permission_groups.replace_config(config).await?;
        self.persist_groups_after_edit().await?;
        self.queue_online_permission_group_refresh();
        Ok(())
    }

    /// Edits the latest permission group config and refreshes online players.
    ///
    /// # Errors
    ///
    /// Returns an error when validation or persistence fails.
    pub async fn update_permission_groups(
        self: &Arc<Self>,
        update: impl FnOnce(&mut PermissionGroupsConfig) + Send,
    ) -> Result<(), PermissionGroupManagerError> {
        self.permission_groups.update_config(update).await?;
        self.persist_groups_after_edit().await?;
        self.queue_online_permission_group_refresh();
        Ok(())
    }

    /// Applies a fallible permission group edit and refreshes online players.
    ///
    /// # Errors
    ///
    /// Returns the caller edit error or a validation/persistence error.
    pub async fn try_update_permission_groups<T, E>(
        self: &Arc<Self>,
        update: impl FnOnce(&mut PermissionGroupsConfig) -> Result<T, E> + Send,
    ) -> Result<T, PermissionGroupUpdateError<E>>
    where
        T: Send,
        E: Send,
    {
        let result = self.permission_groups.try_update_config(update).await?;
        self.persist_groups_after_edit().await?;
        self.queue_online_permission_group_refresh();
        Ok(result)
    }

    /// Mirrors a group edit into `permissions.json`, which owns group
    /// definitions; `ops.json` never changes from a group edit.
    async fn persist_groups_after_edit(&self) -> Result<(), PermissionGroupManagerError> {
        self.write_groups_file().await.map_err(|error| {
            PermissionGroupManagerError::Store(PermissionGroupStoreError::new(format!(
                "failed to write permissions.json: {error}"
            )))
        })
    }

    fn queue_player_permission_refresh(self: &Arc<Self>, uuid: Uuid) {
        self.jobs
            .spawn(FnServerJob::new(move |context: &mut ServerJobContext| {
                if let Some(server) = context.server() {
                    server.refresh_player_permission_state(uuid);
                }
            }));
    }

    pub(crate) fn refresh_player_permission_state(self: &Arc<Self>, uuid: Uuid) {
        let Some(player) = self.online_players.get_by_uuid(&uuid) else {
            return;
        };
        let state = self.player_permission_state(uuid).unwrap_or_default();
        self.apply_player_permission_state(&player, state);
        self.resend_player_permission_context(&player);
    }

    fn queue_online_permission_group_refresh(self: &Arc<Self>) {
        self.jobs
            .spawn(FnServerJob::new(|context: &mut ServerJobContext| {
                if let Some(server) = context.server() {
                    server.refresh_online_permission_groups();
                }
            }));
    }

    fn refresh_online_permission_groups(self: &Arc<Self>) {
        for player in self.get_players() {
            let state = self
                .player_permission_state(player.gameprofile.id())
                .unwrap_or_default();
            self.apply_player_permission_state(&player, state);
            self.resend_player_permission_context(&player);
        }
    }
}

/// Removes the built-in operator group from every player `ops.json` does not
/// name, keeping their other groups, rules and metadata intact.
///
/// Returns how many players lost the group.
fn strip_operators(states: &mut PermissionSubjectIndex, operators: &[Uuid]) -> usize {
    let stripped: Vec<(Uuid, PermissionSubjectState)> = states
        .entries()
        .filter(|(uuid, state)| {
            state.groups().iter().any(|group| group == OP_GROUP) && !operators.contains(uuid)
        })
        .map(|(uuid, state)| {
            let mut groups = state.groups().to_vec();
            groups.retain(|group| group != OP_GROUP);
            (
                uuid,
                PermissionSubjectState::new_with_metadata(
                    groups,
                    state.overrides().clone(),
                    state.metadata_overrides().clone(),
                ),
            )
        })
        .collect();
    let count = stripped.len();
    for (uuid, state) in stripped {
        states.set(uuid, state);
    }
    count
}

/// Adds the built-in operator group to an existing state without touching the
/// groups and rules the permission file already assigned.
fn grant_operator_group(state: &PermissionSubjectState) -> PermissionSubjectState {
    let mut groups = state.groups().to_vec();
    if !groups.iter().any(|group| group == OP_GROUP) {
        groups.push(OP_GROUP.to_owned());
    }
    PermissionSubjectState::new_with_metadata(
        groups,
        state.overrides().clone(),
        state.metadata_overrides().clone(),
    )
}
