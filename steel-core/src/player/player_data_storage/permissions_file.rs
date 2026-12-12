//! Steel permission storage, the LuckPerms-shaped file plugins can drive.
//!
//! One document holds everything that is not a vanilla operator flag:
//! the group definitions and the per-player assignments, rules and metadata.
//! Operators are deliberately *not* duplicated here — `ops.json` is the vanilla
//! operator list, and the `op` group is granted exactly to the players named
//! there.
//!
//! ```json
//! {
//!   "version": 1,
//!   "defaultGroups": ["default"],
//!   "groups": {
//!     "default": {"priority": 0, "inherits": [], "allow": [], "deny": [], "metadata": []},
//!     "op": {"priority": 0, "inherits": [], "allow": ["*"], "deny": [], "metadata": []}
//!   },
//!   "players": [
//!     {"uuid": "…", "name": "Steve", "groups": ["builder"],
//!      "allow": ["steel.fly"], "deny": ["steel.build{domain=survival}"],
//!      "metadata": [{"key": "plugin:max_homes{domain=survival}", "value": 5}]}
//!   ]
//! }
//! ```
//!
//! The shape follows `LuckPerms`' mental model — ordered `players` entries, groups
//! with `inherits`/`priority`, allow/deny rule strings and typed metadata — so an
//! API or plugin can read and write it directly. Unknown fields are rejected so
//! a typo fails at startup instead of being silently ignored, and the `version`
//! field lets a future format change migrate instead of guess.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio::io;
use uuid::Uuid;

use crate::permission::{
    OP_GROUP, PermissionEntry, PermissionGroupConfig, PermissionGroupsConfig, PermissionKey,
    PermissionMetadataEntry, PermissionMetadataExpression, PermissionMetadataSet,
    PermissionMetadataValue, PermissionRuleContext, PermissionRuleExpression, PermissionSegment,
    PermissionSet, PermissionState, PermissionSubjectIndex, PermissionSubjectState,
};

/// Current `permissions.json` layout version.
const PERMISSIONS_FILE_VERSION: u32 = 1;

/// The complete permission document.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PermissionsFile {
    /// Layout version, so a future change can migrate instead of guess.
    version: u32,
    /// Groups every player receives.
    default_groups: Vec<String>,
    /// Named groups available for assignment, keyed by group name.
    groups: BTreeMap<String, PermissionGroupConfig>,
    /// Per-player assignments in a stable order.
    players: Vec<PermissionPlayerFile>,
}

/// One player's permission entry.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PermissionPlayerFile {
    /// Player identity.
    uuid: String,
    /// Last known player name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Assigned groups.
    #[serde(default)]
    groups: Vec<String>,
    /// Direct allow rules.
    #[serde(default)]
    allow: Vec<String>,
    /// Direct deny rules.
    #[serde(default)]
    deny: Vec<String>,
    /// Direct metadata overrides.
    #[serde(default)]
    metadata: Vec<PermissionMetadataEntryFile>,
}

/// One typed metadata override.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PermissionMetadataEntryFile {
    key: String,
    value: PermissionMetadataValue,
}

impl PermissionsFile {
    /// Builds the document from the runtime group config and player snapshots.
    ///
    /// The `op` group is implied by `ops.json` and is not written to a player's
    /// `groups`, so removing an operator from `ops.json` removes the group
    /// instead of leaving a stale copy behind in two files.
    fn from_snapshot(
        groups: &PermissionGroupsConfig,
        subjects: &PermissionSubjectIndex,
        names: &BTreeMap<Uuid, String>,
    ) -> Self {
        let players = subjects
            .entries()
            .map(|(uuid, state)| {
                PermissionPlayerFile::from_subject_state(uuid, names.get(&uuid), state)
            })
            .filter(|player| !player.is_empty())
            .collect();
        Self {
            version: PERMISSIONS_FILE_VERSION,
            default_groups: groups.default_groups.clone(),
            groups: groups.groups.clone(),
            players,
        }
    }

    fn into_snapshot(self) -> io::Result<(PermissionGroupsConfig, PermissionSubjectIndex)> {
        if self.version != PERMISSIONS_FILE_VERSION {
            let version = self.version;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported permissions.json version {version} \
                     (this build writes {PERMISSIONS_FILE_VERSION})"
                ),
            ));
        }
        let mut subjects = PermissionSubjectIndex::new();
        let mut seen: Vec<Uuid> = Vec::with_capacity(self.players.len());
        for player in self.players {
            let uuid = player.parse_uuid()?;
            if seen.contains(&uuid) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("duplicate player UUID '{uuid}' in permissions.json"),
                ));
            }
            seen.push(uuid);
            let state = player.into_subject_state(uuid)?;
            if !state.is_empty() {
                subjects.set(uuid, state);
            }
        }
        Ok((
            PermissionGroupsConfig {
                default_groups: self.default_groups,
                groups: self.groups,
            },
            subjects,
        ))
    }
}

impl PermissionPlayerFile {
    fn from_subject_state(
        uuid: Uuid,
        name: Option<&String>,
        state: &PermissionSubjectState,
    ) -> Self {
        let mut allow = Vec::new();
        let mut deny = Vec::new();
        for entry in state.overrides().entries() {
            let expression =
                PermissionRuleExpression::new(entry.key().clone(), entry.context().clone())
                    .to_string();
            match entry.state() {
                PermissionState::Allow => allow.push(expression),
                PermissionState::Deny => deny.push(expression),
            }
        }
        let groups: Vec<String> = state
            .groups()
            .iter()
            .filter(|group| group.as_str() != OP_GROUP)
            .cloned()
            .collect();
        Self {
            uuid: uuid.to_string(),
            name: name.cloned(),
            groups,
            allow,
            deny,
            metadata: state
                .metadata_overrides()
                .entries()
                .iter()
                .map(|entry| PermissionMetadataEntryFile {
                    key: PermissionMetadataExpression::new(
                        entry.key().clone(),
                        entry.context().clone(),
                    )
                    .to_string(),
                    value: entry.value().clone(),
                })
                .collect(),
        }
    }

    const fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.allow.is_empty() && self.deny.is_empty()
    }

    fn parse_uuid(&self) -> io::Result<Uuid> {
        Uuid::parse_str(&self.uuid).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid player UUID '{}': {error}", self.uuid),
            )
        })
    }

    fn into_subject_state(self, uuid: Uuid) -> io::Result<PermissionSubjectState> {
        for group in &self.groups {
            PermissionSegment::parse(group.as_str()).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid permission group '{group}' for {uuid}: {error}"),
                )
            })?;
        }
        let mut overrides = PermissionSet::new();
        for expression in self.allow {
            let (key, context) = parse_rule_expression(uuid, &expression, "allow")?;
            overrides.push(PermissionEntry::allow_with_context(key, context));
        }
        for expression in self.deny {
            let (key, context) = parse_rule_expression(uuid, &expression, "deny")?;
            overrides.push(PermissionEntry::deny_with_context(key, context));
        }
        let mut metadata = PermissionMetadataSet::new();
        for entry in self.metadata {
            let expression = PermissionMetadataExpression::parse(entry.key).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid permission metadata key for {uuid}: {error}"),
                )
            })?;
            let (key, context) = expression.into_parts();
            metadata.push(PermissionMetadataEntry::new_with_context(
                key,
                context,
                entry.value,
            ));
        }
        Ok(PermissionSubjectState::new_with_metadata(
            self.groups,
            overrides,
            metadata,
        ))
    }
}

fn parse_rule_expression(
    uuid: Uuid,
    expression: &str,
    state: &str,
) -> io::Result<(PermissionKey, PermissionRuleContext)> {
    PermissionRuleExpression::parse(expression)
        .map(PermissionRuleExpression::into_parts)
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid {state} permission for {uuid}: {error}"),
            )
        })
}

/// Parses `permissions.json` into the runtime group config and player snapshots.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidData`] for malformed JSON, an unsupported
/// version, or a UUID, group, or rule that cannot be parsed.
pub(super) fn parse_permissions_file(
    bytes: &[u8],
) -> io::Result<(PermissionGroupsConfig, PermissionSubjectIndex)> {
    let file: PermissionsFile = serde_json::from_slice(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid permissions.json: {error}"),
        )
    })?;
    file.into_snapshot()
}

/// Serializes the runtime state as `permissions.json`, one player per line.
///
/// # Errors
///
/// Returns an error when the document cannot be encoded as JSON.
pub(crate) fn encode_permissions_file(
    groups: &PermissionGroupsConfig,
    subjects: &PermissionSubjectIndex,
    names: &BTreeMap<Uuid, String>,
) -> io::Result<Vec<u8>> {
    let file = PermissionsFile::from_snapshot(groups, subjects, names);
    serde_json::to_vec_pretty(&file).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("failed to serialize permissions.json: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_round_trips_groups_players_rules_and_metadata() {
        let mut config = PermissionGroupsConfig::default();
        config.groups.insert(
            "builder".to_owned(),
            PermissionGroupConfig {
                priority: 10,
                inherits: vec!["default".to_owned()],
                allow: vec!["steel.build{domain=survival}".to_owned()],
                ..PermissionGroupConfig::default()
            },
        );
        let uuid = Uuid::from_u128(11);
        let mut overrides = PermissionSet::new();
        match PermissionKey::parse("steel.fly") {
            Ok(key) => overrides.allow(key),
            Err(error) => panic!("permission key should parse: {error}"),
        }
        let state = PermissionSubjectState::new_with_metadata(
            vec!["builder".to_owned(), OP_GROUP.to_owned()],
            overrides,
            PermissionMetadataSet::new(),
        );
        let mut subjects = PermissionSubjectIndex::new();
        subjects.set(uuid, state);
        let names = BTreeMap::from([(uuid, "Steve".to_owned())]);

        let bytes = match encode_permissions_file(&config, &subjects, &names) {
            Ok(bytes) => bytes,
            Err(error) => panic!("permissions.json should encode: {error}"),
        };
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\"version\": 1"), "{text}");
        assert!(text.contains("\"defaultGroups\""), "{text}");
        assert!(text.contains("\"Steve\""), "{text}");
        let players = text
            .split_once("\"players\"")
            .map_or("", |(_, players)| players);
        assert!(
            !players.contains("\"op\""),
            "ops.json owns the operator group: {text}"
        );

        let (parsed_config, parsed_subjects) = match parse_permissions_file(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => panic!("permissions.json should parse: {error}"),
        };
        assert_eq!(parsed_config.default_groups, config.default_groups);
        assert_eq!(
            parsed_config.groups.get("builder"),
            config.groups.get("builder")
        );
        let parsed = parsed_subjects.get(uuid).expect("player should load");
        assert_eq!(parsed.groups(), ["builder".to_owned()].as_slice());
        assert_eq!(parsed.overrides().entries().len(), 1);
    }

    #[test]
    fn empty_document_is_still_a_valid_file() {
        let bytes = match encode_permissions_file(
            &PermissionGroupsConfig::default(),
            &PermissionSubjectIndex::new(),
            &BTreeMap::new(),
        ) {
            Ok(bytes) => bytes,
            Err(error) => panic!("permissions.json should encode: {error}"),
        };

        let (config, subjects) = match parse_permissions_file(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => panic!("permissions.json should parse: {error}"),
        };
        assert_eq!(subjects.len(), 0);
        assert!(config.groups.contains_key(OP_GROUP));
    }

    #[test]
    fn rejects_unknown_version_unknown_fields_and_duplicates() {
        let wrong_version = br#"{"version":99,"defaultGroups":[],"groups":{},"players":[]}"#;
        let error = parse_permissions_file(wrong_version).expect_err("version must be checked");
        assert!(
            error
                .to_string()
                .contains("unsupported permissions.json version")
        );

        let unknown_field =
            br#"{"version":1,"defaultGroups":[],"groups":{},"players":[],"lucky":{}}"#;
        assert!(parse_permissions_file(unknown_field).is_err());

        let uuid = Uuid::from_u128(12);
        let duplicates = format!(
            r#"{{"version":1,"defaultGroups":[],"groups":{{}},"players":[
                {{"uuid":"{uuid}","groups":[]}},{{"uuid":"{uuid}","groups":[]}}]}}"#
        );
        let error = parse_permissions_file(duplicates.as_bytes())
            .expect_err("duplicate player UUIDs must be rejected");
        assert!(error.to_string().contains("duplicate player UUID"));
    }

    #[test]
    fn players_without_any_state_are_not_written() {
        let mut subjects = PermissionSubjectIndex::new();
        let uuid = Uuid::from_u128(13);
        subjects.set(
            uuid,
            PermissionSubjectState::new(vec![OP_GROUP.to_owned()], PermissionSet::new()),
        );

        let bytes = match encode_permissions_file(
            &PermissionGroupsConfig::default(),
            &subjects,
            &BTreeMap::new(),
        ) {
            Ok(bytes) => bytes,
            Err(error) => panic!("permissions.json should encode: {error}"),
        };

        assert!(
            !String::from_utf8_lossy(&bytes).contains(&uuid.to_string()),
            "an op-only player belongs to ops.json only"
        );
    }
}
