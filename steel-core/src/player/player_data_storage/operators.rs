//! Vanilla-compatible `oplist.json`.
//!
//! Steel persists permissions in `global/player_permissions.toml`. This file
//! mirrors the operator-relevant part of that state into the flat list vanilla
//! Java servers use, so an operator entry survives a restart and installed
//! tooling that understands `ops.json` keeps working:
//!
//! ```json
//! [{"uuid":"…","name":"Steve","level":4,"bypassesPlayerLimit":false}]
//! ```
//!
//! Steel is more expressive than the vanilla list: groups and per-player
//! allow/deny/metadata rules have no vanilla equivalent. Those richer entries are
//! written with the extra fields below so the file is a complete, self-contained
//! backup of the operator set rather than a lossy export. Vanilla readers ignore
//! unknown fields, and omitting the extra fields on read restores the vanilla
//! defaults — every listed entry is an operator, so a line without `groups` is
//! read as the built-in `op` group. That is what makes hand-written vanilla
//! entries importable.
//!
//! ```json
//! [{"uuid":"…","name":"Steve","level":4,"bypassesPlayerLimit":false,
//!   "groups":["op","builder"],"allow":["steel.fly"],"deny":[],
//!   "metadata":[{"key":"plugin:max_homes{domain=survival}","value":5}]}]
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio::io;
use uuid::Uuid;

use crate::permission::{
    OP_GROUP, PermissionEntry, PermissionKey, PermissionMetadataEntry,
    PermissionMetadataExpression, PermissionMetadataSet, PermissionMetadataValue,
    PermissionRuleContext, PermissionRuleExpression, PermissionSegment, PermissionSet,
    PermissionState, PermissionSubjectIndex, PermissionSubjectState,
};

/// Vanilla `op-permission-level` default (`server.properties`).
const DEFAULT_OPERATOR_LEVEL: i32 = 4;

/// One entry of Steel's `oplist.json`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct OperatorEntryFile {
    /// Player identity.
    uuid: String,
    /// Last known player name.
    name: String,
    /// Vanilla operator permission level.
    level: i32,
    /// Vanilla kick-immunity flag.
    bypasses_player_limit: bool,
    /// Steel group memberships.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
    /// Steel direct allow rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allow: Vec<String>,
    /// Steel direct deny rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deny: Vec<String>,
    /// Steel direct metadata overrides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    metadata: Vec<OperatorMetadataEntryFile>,
}

/// One direct metadata override inside an `oplist.json` entry.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct OperatorMetadataEntryFile {
    key: String,
    value: PermissionMetadataValue,
}

impl OperatorEntryFile {
    fn from_subject_state(uuid: Uuid, name: &str, state: &PermissionSubjectState) -> Self {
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
        Self {
            uuid: uuid.to_string(),
            name: name.to_owned(),
            level: DEFAULT_OPERATOR_LEVEL,
            bypasses_player_limit: false,
            groups: state.groups().to_vec(),
            allow,
            deny,
            metadata: state
                .metadata_overrides()
                .entries()
                .iter()
                .map(|entry| OperatorMetadataEntryFile {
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

    fn into_subject_state(self) -> io::Result<PermissionSubjectState> {
        let uuid = parse_operator_uuid(&self.uuid)?;
        let mut overrides = PermissionSet::new();
        for expression in self.allow {
            let (key, context) = parse_permission_expression(uuid, &expression, "allow")?;
            overrides.push(PermissionEntry::allow_with_context(key, context));
        }
        for expression in self.deny {
            let (key, context) = parse_permission_expression(uuid, &expression, "deny")?;
            overrides.push(PermissionEntry::deny_with_context(key, context));
        }
        let mut metadata = PermissionMetadataSet::new();
        for entry in self.metadata {
            let expression = PermissionMetadataExpression::parse(entry.key).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid operator metadata key for {uuid}: {error}"),
                )
            })?;
            let (key, context) = expression.into_parts();
            metadata.push(PermissionMetadataEntry::new_with_context(
                key,
                context,
                entry.value,
            ));
        }
        // Every entry of an operator list is an operator by definition. A vanilla
        // or hand-written line omits `groups`, so the built-in operator group is
        // implied rather than lost on read.
        let mut groups = self.groups;
        if !groups.iter().any(|group| group == OP_GROUP) {
            groups.push(OP_GROUP.to_owned());
        }
        Ok(PermissionSubjectState::new_with_metadata(
            groups, overrides, metadata,
        ))
    }
}

/// Parses Steel's `oplist.json` into a UUID-keyed subject index.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidData`] when the JSON is malformed or an entry
/// carries a UUID, group, or permission expression that cannot be parsed.
pub(super) fn parse_operator_index(bytes: &[u8]) -> io::Result<PermissionSubjectIndex> {
    let entries: Vec<OperatorEntryFile> = serde_json::from_slice(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid operator list JSON: {error}"),
        )
    })?;
    let mut subjects = PermissionSubjectIndex::new();
    for entry in entries {
        let uuid = parse_operator_uuid(&entry.uuid)?;
        validate_groups(uuid, &entry.groups)?;
        if subjects.get(uuid).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate operator UUID '{uuid}'"),
            ));
        }
        subjects.set(uuid, entry.into_subject_state()?);
    }
    Ok(subjects)
}

/// Serializes an operator index into vanilla-shaped, one-entry-per-line JSON.
///
/// # Errors
///
/// Returns an error when the snapshot cannot be encoded as JSON.
pub(super) fn encode_operator_index(
    subjects: &PermissionSubjectIndex,
    names: &BTreeMap<Uuid, String>,
) -> io::Result<Vec<u8>> {
    let entries: Vec<OperatorEntryFile> = subjects
        .entries()
        .map(|(uuid, state)| {
            let name = names
                .get(&uuid)
                .cloned()
                .unwrap_or_else(|| uuid.to_string());
            OperatorEntryFile::from_subject_state(uuid, &name, state)
        })
        .collect();
    let mut output = String::new();
    if entries.is_empty() {
        output.push_str("[]\n");
    } else {
        output.push_str("[\n");
        for (index, entry) in entries.iter().enumerate() {
            if index > 0 {
                output.push_str(",\n");
            }
            let json = serde_json::to_string(entry).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("failed to serialize operator list: {error}"),
                )
            })?;
            output.push_str("  ");
            output.push_str(&json);
        }
        output.push_str("\n]\n");
    }
    Ok(output.into_bytes())
}

fn parse_operator_uuid(value: &str) -> io::Result<Uuid> {
    Uuid::parse_str(value).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid operator UUID '{value}': {error}"),
        )
    })
}

fn validate_groups(uuid: Uuid, groups: &[String]) -> io::Result<()> {
    for group in groups {
        PermissionSegment::parse(group.as_str()).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid permission group '{group}' for operator {uuid}: {error}"),
            )
        })?;
    }
    Ok(())
}

fn parse_permission_expression(
    uuid: Uuid,
    expression: &str,
    state: &str,
) -> io::Result<(PermissionKey, PermissionRuleContext)> {
    PermissionRuleExpression::parse(expression)
        .map(PermissionRuleExpression::into_parts)
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid operator {state} permission for {uuid}: {error}"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(value: &str) -> PermissionKey {
        match PermissionKey::parse(value) {
            Ok(key) => key,
            Err(error) => panic!("test permission key should parse: {error}"),
        }
    }

    fn round_trip(state: &PermissionSubjectState, name: &str) -> PermissionSubjectState {
        let uuid = Uuid::from_u128(7);
        let mut subjects = PermissionSubjectIndex::new();
        subjects.set(uuid, state.clone());
        let names = BTreeMap::from([(uuid, name.to_owned())]);
        let bytes = match encode_operator_index(&subjects, &names) {
            Ok(bytes) => bytes,
            Err(error) => panic!("operator list should encode: {error}"),
        };
        let parsed = match parse_operator_index(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => panic!("operator list should parse: {error}"),
        };
        match parsed.get(uuid) {
            Some(parsed) => parsed.clone(),
            None => panic!("round-tripped operator should exist"),
        }
    }

    #[test]
    fn vanilla_entry_uses_vanilla_fields_and_level_four() {
        let uuid = Uuid::from_u128(1);
        let mut subjects = PermissionSubjectIndex::new();
        subjects.set(
            uuid,
            PermissionSubjectState::new(vec!["op".to_owned()], PermissionSet::new()),
        );
        let names = BTreeMap::from([(uuid, "Steve".to_owned())]);

        let bytes = match encode_operator_index(&subjects, &names) {
            Ok(bytes) => bytes,
            Err(error) => panic!("operator list should encode: {error}"),
        };
        let text = String::from_utf8_lossy(&bytes);

        assert!(text.starts_with("[\n  {"), "one entry per line: {text}");
        assert!(text.contains("\"uuid\":\"00000000-0000-0000-0000-000000000001\""));
        assert!(text.contains("\"name\":\"Steve\""));
        assert!(text.contains("\"level\":4"));
        assert!(text.contains("\"bypassesPlayerLimit\":false"));
        assert!(text.contains("\"groups\":[\"op\"]"));
        assert!(!text.contains("\"allow\""));
        assert!(text.ends_with("\n]\n"));
    }

    #[test]
    fn empty_index_encodes_as_an_empty_json_array() {
        let bytes = match encode_operator_index(&PermissionSubjectIndex::new(), &BTreeMap::new()) {
            Ok(bytes) => bytes,
            Err(error) => panic!("empty operator list should encode: {error}"),
        };

        assert_eq!(String::from_utf8_lossy(&bytes), "[]\n");
    }

    #[test]
    fn unrecorded_name_falls_back_to_the_uuid() {
        let uuid = Uuid::from_u128(2);
        let mut subjects = PermissionSubjectIndex::new();
        subjects.set(
            uuid,
            PermissionSubjectState::new(vec!["op".to_owned()], PermissionSet::new()),
        );

        let bytes = match encode_operator_index(&subjects, &BTreeMap::new()) {
            Ok(bytes) => bytes,
            Err(error) => panic!("operator list should encode: {error}"),
        };

        assert!(
            String::from_utf8_lossy(&bytes)
                .contains("\"name\":\"00000000-0000-0000-0000-000000000002\"")
        );
    }

    #[test]
    fn round_trip_preserves_groups_contextual_rules_and_metadata() {
        let mut overrides = PermissionSet::new();
        overrides.allow(key("steel.fly"));
        overrides.deny_in(
            key("steel.build"),
            PermissionRuleContext::domain("survival")
                .unwrap_or_else(|error| panic!("test domain should parse: {error}")),
        );
        let metadata_key = PermissionMetadataExpression::parse("plugin:max_homes")
            .unwrap_or_else(|error| panic!("test metadata key should parse: {error}"))
            .into_parts()
            .0;
        let mut metadata = PermissionMetadataSet::new();
        metadata.set_in(
            metadata_key,
            PermissionRuleContext::domain("survival")
                .unwrap_or_else(|error| panic!("test domain should parse: {error}")),
            PermissionMetadataValue::Integer(5),
        );
        let state =
            PermissionSubjectState::new_with_metadata(vec!["op".to_owned()], overrides, metadata);

        assert_eq!(round_trip(&state, "Steve"), state);
    }

    #[test]
    fn plain_vanilla_entry_reads_back_as_the_operator_group() {
        let uuid = Uuid::from_u128(3);
        let text = format!(
            r#"[{{"uuid":"{uuid}","name":"flintmc_testbot","level":4,
                "bypassesPlayerLimit":false}}]"#
        );

        let parsed = match parse_operator_index(text.as_bytes()) {
            Ok(parsed) => parsed,
            Err(error) => panic!("vanilla operator list should parse: {error}"),
        };

        let Some(state) = parsed.get(uuid) else {
            panic!("vanilla operator should be loaded");
        };
        assert_eq!(state.groups(), ["op".to_owned()].as_slice());
        assert_eq!(state.overrides().entries(), []);
        assert_eq!(state.metadata_overrides().entries(), []);
    }

    #[test]
    fn vanilla_level_and_bypass_flag_do_not_invent_steel_state() {
        let uuid = Uuid::from_u128(4);
        let text = format!(
            r#"[{{"uuid":"{uuid}","name":"Builder","level":2,"bypassesPlayerLimit":true}}]"#
        );

        let parsed = match parse_operator_index(text.as_bytes()) {
            Ok(parsed) => parsed,
            Err(error) => panic!("vanilla operator list should parse: {error}"),
        };

        let Some(state) = parsed.get(uuid) else {
            panic!("vanilla operator should be loaded");
        };
        assert_eq!(state.groups(), ["op".to_owned()].as_slice());
        assert_eq!(state.metadata_overrides().entries(), []);
    }

    #[test]
    fn explicit_groups_without_op_gain_the_operator_group() {
        let uuid = Uuid::from_u128(6);
        let text = format!(
            r#"[{{"uuid":"{uuid}","name":"Helper","level":4,"bypassesPlayerLimit":false,
                "groups":["builder"]}}]"#
        );

        let parsed = match parse_operator_index(text.as_bytes()) {
            Ok(parsed) => parsed,
            Err(error) => panic!("operator list should parse: {error}"),
        };

        let Some(state) = parsed.get(uuid) else {
            panic!("operator should be loaded");
        };
        assert_eq!(
            state.groups(),
            ["builder".to_owned(), "op".to_owned()].as_slice()
        );
    }

    #[test]
    fn rejects_malformed_json_and_duplicate_entries() {
        let error = parse_operator_index(b"not json").expect_err("malformed JSON must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let uuid = Uuid::from_u128(5);
        let text = format!(
            r#"[{{"uuid":"{uuid}","name":"A","level":4,"bypassesPlayerLimit":false}},
               {{"uuid":"{uuid}","name":"B","level":4,"bypassesPlayerLimit":false}}]"#
        );
        let error = parse_operator_index(text.as_bytes())
            .expect_err("duplicate operator UUIDs must be rejected");
        assert!(error.to_string().contains("duplicate operator UUID"));
    }
}
