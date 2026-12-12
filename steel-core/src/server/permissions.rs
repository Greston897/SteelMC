use std::collections::BTreeMap;
use std::io;

use steel_utils::Identifier;

use crate::permission::{PermissionMetadataValue, PermissionSubjectIndex};

use super::{
    Arc, FnServerJob, OP_GROUP, PermissionGroupManager, PermissionGroupManagerError,
    PermissionGroupUpdateError, PermissionGroupsConfig, PermissionSet, PermissionSubjectState,
    Player, PlayerPermissionUpdateError, Server, ServerJobContext, Uuid,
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
            .save_permission_subjects(&states)
            .await?;
        self.write_operator_list(&states).await?;

        *self.player_permission_states.write() = states;
        self.queue_player_permission_refresh(uuid);
        Ok((updated, result))
    }

    /// Reconciles the operator set in `oplist.json` with the permission state.
    ///
    /// An existing operator list is authoritative: `op` is granted exactly to the
    /// players it names, so deleting a line is how an administrator revokes an
    /// operator while the server is stopped. A missing file is the migration
    /// case — the operator entries already in `player_permissions.toml` are
    /// written out and nothing is revoked.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a file cannot be read or written.
    pub(super) async fn import_operator_list(&self) -> io::Result<()> {
        let mut states = self.player_permission_states.read().clone();
        let Some(operators) = self.player_data_storage.load_operator_list().await? else {
            return Ok(());
        };

        let mut changed = false;
        for (uuid, state) in operators.entries() {
            let merged = match states.get(uuid) {
                Some(existing) => merge_operator_groups(existing, state),
                None => state.clone(),
            };
            if states.get(uuid) == Some(&merged) {
                continue;
            }
            states.set(uuid, merged);
            changed = true;
        }

        let listed = operator_subset(&operators);
        let revoked: Vec<(Uuid, PermissionSubjectState)> = states
            .entries()
            .filter(|(uuid, state)| {
                state.groups().iter().any(|group| group == OP_GROUP)
                    && listed.get(*uuid).is_none()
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
        for (uuid, stripped) in &revoked {
            states.set(*uuid, stripped.clone());
        }
        changed |= !revoked.is_empty();

        if !changed {
            return Ok(());
        }
        self.player_data_storage
            .save_permission_subjects(&states)
            .await?;
        *self.player_permission_states.write() = states;
        if !revoked.is_empty() {
            log::info!(
                "Revoked operator from {} player(s) missing from oplist.json",
                revoked.len()
            );
        }
        Ok(())
    }

    /// Rewrites `oplist.json` from the current published permission state.
    ///
    /// # Errors
    ///
    /// Returns a storage or encoding error.
    pub(super) async fn refresh_operator_list_file(&self) -> io::Result<()> {
        let states = self.player_permission_states.read().clone();
        self.write_operator_list(&states).await
    }

    /// Persists the operator entries of `states` to `oplist.json`.
    ///
    /// # Errors
    ///
    /// Returns a storage or encoding error.
    pub(super) async fn write_operator_list(
        &self,
        states: &PermissionSubjectIndex,
    ) -> io::Result<()> {
        let names = self.known_player_names();
        self.player_data_storage
            .save_operator_list(&operator_subset(states), &names)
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
        self.queue_online_permission_group_refresh();
        Ok(result)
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

/// Returns only the entries that carry the built-in operator group.
fn operator_subset(states: &PermissionSubjectIndex) -> PermissionSubjectIndex {
    let mut operators = PermissionSubjectIndex::new();
    for (uuid, state) in states.entries() {
        if state.groups().iter().any(|group| group == OP_GROUP) {
            operators.set(uuid, state.clone());
        }
    }
    operators
}

/// Adds the operator group from `operator` to `existing` without discarding the
/// groups and rules the permission file already assigned.
fn merge_operator_groups(
    existing: &PermissionSubjectState,
    operator: &PermissionSubjectState,
) -> PermissionSubjectState {
    let mut groups = existing.groups().to_vec();
    for group in operator.groups() {
        if !groups.iter().any(|current| current == group) {
            groups.push(group.clone());
        }
    }
    let mut overrides = existing.overrides().clone();
    for entry in operator.overrides().entries() {
        overrides.push(entry.clone());
    }
    let mut metadata = existing.metadata_overrides().clone();
    for entry in operator.metadata_overrides().entries() {
        metadata.push(entry.clone());
    }
    PermissionSubjectState::new_with_metadata(groups, overrides, metadata)
}
