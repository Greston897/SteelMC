//! Vanilla `ops.json`.
//!
//! Steel writes the exact list a vanilla Java server reads, so a Steel world is
//! compatible with vanilla tooling and a migrated world keeps its operators:
//!
//! ```json
//! [{"uuid":"…","name":"Steve","level":4,"bypassesPlayerLimit":false}]
//! ```
//!
//! Only operator state lives here. Groups, per-player rules and metadata live in
//! [`permissions.json`](super::permissions_file), which is the file a
//! LuckPerms-style plugin owns. Removing an entry here revokes that player's
//! operator status on the next start; the rest of their permission state is
//! untouched.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio::io;
use uuid::Uuid;

/// Vanilla `op-permission-level` default (`server.properties`).
const DEFAULT_OPERATOR_LEVEL: i32 = 4;

/// One entry of vanilla `ops.json`.
///
/// The field names are vanilla's, not Rust's: `bypassesPlayerLimit` is what a
/// Java server writes and what every vanilla tool expects, so the rename lives
/// on the field instead of in a hand-written serializer.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OperatorEntryFile {
    /// Player identity.
    uuid: String,
    /// Last known player name.
    name: String,
    /// Vanilla operator permission level.
    level: i32,
    /// Vanilla kick-immunity flag.
    #[serde(rename = "bypassesPlayerLimit")]
    bypasses_player_limit: bool,
}

impl OperatorEntryFile {
    fn new(uuid: Uuid, name: &str) -> Self {
        Self {
            uuid: uuid.to_string(),
            name: name.to_owned(),
            level: DEFAULT_OPERATOR_LEVEL,
            bypasses_player_limit: false,
        }
    }

    fn into_uuid(self) -> io::Result<Uuid> {
        Uuid::parse_str(&self.uuid).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid operator UUID '{}': {error}", self.uuid),
            )
        })
    }
}

/// Parses vanilla `ops.json`, returning the operators in file order.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidData`] for malformed JSON, an unknown field,
/// or an unparsable UUID.
pub(super) fn parse_operator_list(bytes: &[u8]) -> io::Result<Vec<Uuid>> {
    let entries: Vec<OperatorEntryFile> = serde_json::from_slice(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid ops.json: {error}"),
        )
    })?;
    let mut operators = Vec::with_capacity(entries.len());
    for entry in entries {
        let uuid = entry.into_uuid()?;
        if operators.contains(&uuid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate operator UUID '{uuid}'"),
            ));
        }
        operators.push(uuid);
    }
    Ok(operators)
}

/// Serializes the operator set as vanilla `ops.json`, one entry per line.
///
/// # Errors
///
/// Returns an error when an entry cannot be encoded as JSON.
pub(super) fn encode_operator_list(
    uuids: &[Uuid],
    names: &BTreeMap<Uuid, String>,
) -> io::Result<Vec<u8>> {
    let entries: Vec<OperatorEntryFile> = uuids
        .iter()
        .map(|&uuid| {
            let name = names
                .get(&uuid)
                .cloned()
                .unwrap_or_else(|| uuid.to_string());
            OperatorEntryFile::new(uuid, &name)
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
                    format!("failed to serialize ops.json: {error}"),
                )
            })?;
            output.push_str("  ");
            output.push_str(&json);
        }
        output.push_str("\n]\n");
    }
    Ok(output.into_bytes())
}

/// Returns the operators named in `ops.json`, in file order.
///
/// `None` stays `None` so a caller can tell a missing file from an empty list.
///
/// # Errors
///
/// Returns an encoding error when the bytes are not a vanilla operator list.
pub(super) fn operators_from_file(bytes: Option<Vec<u8>>) -> io::Result<Option<Vec<Uuid>>> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    parse_operator_list(&bytes).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_uses_exactly_the_vanilla_fields() {
        let uuid = Uuid::from_u128(1);
        let names = BTreeMap::from([(uuid, "Steve".to_owned())]);

        let bytes = match encode_operator_list(&[uuid], &names) {
            Ok(bytes) => bytes,
            Err(error) => panic!("ops.json should encode: {error}"),
        };
        let text = String::from_utf8_lossy(&bytes);

        assert!(text.starts_with("[\n  {"), "{text}");
        assert!(text.contains("\"uuid\":\"00000000-0000-0000-0000-000000000001\""));
        assert!(text.contains("\"name\":\"Steve\""));
        assert!(text.contains("\"level\":4"));
        assert!(text.contains("\"bypassesPlayerLimit\":false"));
        assert!(
            !text.contains("\"groups\""),
            "permissions must not leak: {text}"
        );
        assert!(
            !text.contains("\"allow\""),
            "permissions must not leak: {text}"
        );
        assert!(text.ends_with("\n]\n"));
    }

    #[test]
    fn a_written_file_parses_back_as_the_same_operators() {
        let first = Uuid::from_u128(11);
        let second = Uuid::from_u128(12);
        let names = BTreeMap::from([(first, "Steve".to_owned()), (second, "Alex".to_owned())]);

        let bytes = encode_operator_list(&[first, second], &names)
            .expect("ops.json should encode and parse back");
        let parsed = parse_operator_list(&bytes).expect("the written file must be vanilla-valid");
        assert_eq!(parsed, [first, second]);
    }

    #[test]
    fn empty_list_is_an_empty_json_array() {
        let bytes = match encode_operator_list(&[], &BTreeMap::new()) {
            Ok(bytes) => bytes,
            Err(error) => panic!("ops.json should encode: {error}"),
        };

        assert_eq!(String::from_utf8_lossy(&bytes), "[]\n");
    }

    #[test]
    fn unrecorded_name_falls_back_to_the_uuid() {
        let uuid = Uuid::from_u128(2);

        let bytes = match encode_operator_list(&[uuid], &BTreeMap::new()) {
            Ok(bytes) => bytes,
            Err(error) => panic!("ops.json should encode: {error}"),
        };

        assert!(
            String::from_utf8_lossy(&bytes)
                .contains("\"name\":\"00000000-0000-0000-0000-000000000002\"")
        );
    }

    #[test]
    fn vanilla_file_parses_to_operator_uuids() {
        let first = Uuid::from_u128(3);
        let second = Uuid::from_u128(4);
        let text = format!(
            "[{{\"uuid\":\"{first}\",\"name\":\"Steve\",\"level\":4,\
             \"bypassesPlayerLimit\":false}},\n \
             {{\"uuid\":\"{second}\",\"name\":\"Alex\",\"level\":2,\
             \"bypassesPlayerLimit\":true}}]"
        );

        let parsed = match parse_operator_list(text.as_bytes()) {
            Ok(parsed) => parsed,
            Err(error) => panic!("vanilla ops.json should parse: {error}"),
        };

        assert_eq!(parsed, [first, second]);
    }

    #[test]
    fn rejects_malformed_json_unknown_fields_and_duplicates() {
        let error = parse_operator_list(b"not json").expect_err("malformed JSON must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let extra = "[{\"uuid\":\"00000000-0000-0000-0000-000000000001\",\"name\":\"A\",\
                      \"level\":4,\"bypassesPlayerLimit\":false,\
                      \"groups\":[\"op\"]}]";
        assert!(
            parse_operator_list(extra.as_bytes()).is_err(),
            "ops.json must stay vanilla-only"
        );

        let uuid = Uuid::from_u128(5);
        let duplicate = format!(
            "[{{\"uuid\":\"{uuid}\",\"name\":\"A\",\"level\":4,\
             \"bypassesPlayerLimit\":false}},\n \
             {{\"uuid\":\"{uuid}\",\"name\":\"B\",\"level\":4,\
             \"bypassesPlayerLimit\":false}}]"
        );
        let error = parse_operator_list(duplicate.as_bytes())
            .expect_err("duplicate operator UUIDs must be rejected");
        assert!(error.to_string().contains("duplicate operator UUID"));
    }

    #[test]
    fn a_missing_file_is_reported_as_missing() {
        let missing = match operators_from_file(None) {
            Ok(missing) => missing,
            Err(error) => panic!("a missing ops.json is not an error: {error}"),
        };

        assert!(missing.is_none());
    }
}
