//! Off-tick codecs shared by server-owned data-pack resources.
//!
//! All functions return fully typed/validated values. Gameplay code must never
//! call them from recipe matching, block-entity ticks, or loot generation.

use std::str::FromStr;

use serde::{Deserialize as _, de::DeserializeOwned};
use serde_json::{Map, Value};
use steel_utils::{Identifier, nbt::json_to_nbt};
use text_components::{Modifier as _, TextComponent};

use crate::{ItemStackTemplate, REGISTRY, RegistryExt as _, data_components::DataComponentPatch};

/// Decodes a Mojang text component (string, array, primitive, or object).
pub fn decode_text_component(value: &Value) -> Result<TextComponent, String> {
    match value {
        Value::String(text) => Ok(TextComponent::plain(text.clone())),
        Value::Number(number) => Ok(TextComponent::plain(number.to_string())),
        Value::Bool(value) => Ok(TextComponent::plain(value.to_string())),
        Value::Array(values) => {
            let (first, siblings) = values
                .split_first()
                .ok_or_else(|| "text component array must not be empty".to_owned())?;
            let mut component = decode_text_component(first)?;
            for sibling in siblings {
                component = component.add_child(decode_text_component(sibling)?);
            }
            Ok(component)
        }
        Value::Object(_) => decode_serde(value, "text component"),
        Value::Null => Err("text component must not be null".to_owned()),
    }
}

/// Deserializes one typed JSON value with a resource-local diagnostic.
pub fn decode_serde<T: DeserializeOwned>(value: &Value, kind: &str) -> Result<T, String> {
    T::deserialize(value).map_err(|error| format!("invalid {kind}: {error}"))
}

/// Decodes and validates a data-component patch through persistent codecs.
pub fn decode_component_patch(value: &Value) -> Result<DataComponentPatch, String> {
    let components = value
        .as_object()
        .ok_or_else(|| "item components must be an object".to_owned())?;
    decode_component_patch_map(components)
}

/// Map form of [`decode_component_patch`].
pub fn decode_component_patch_map(
    components: &Map<String, Value>,
) -> Result<DataComponentPatch, String> {
    let mut patch = DataComponentPatch::new();
    for (raw_key, json) in components {
        if let Some(raw_key) = raw_key.strip_prefix('!') {
            if !json.as_object().is_some_and(Map::is_empty) {
                return Err(format!(
                    "removed component {raw_key} must have an empty object value"
                ));
            }
            patch.remove_raw(identifier(raw_key)?);
            continue;
        }
        let component_key = identifier(raw_key)?;
        let entry = REGISTRY
            .data_components
            .by_key(&component_key)
            .filter(|entry| entry.is_persistent())
            .ok_or_else(|| format!("unknown persistent component {component_key}"))?;
        let tag = json_to_nbt(json).map_err(|error| format!("{component_key}: {error}"))?;
        let component = entry
            .read_nbt_owned(&tag)
            .ok_or_else(|| format!("{component_key} does not match its persistent codec"))?;
        if !patch.set_raw(component_key.clone(), component) {
            return Err(format!(
                "{component_key} decoded to the wrong component type"
            ));
        }
    }
    // Validates recursive stack limits and persistent component invariants now,
    // rather than failing later while a menu or loot packet is encoded.
    patch
        .try_to_nbt_tag_ref()
        .map_err(|error| format!("invalid component patch: {error}"))?;
    Ok(patch)
}

/// Decodes a non-empty item stack template using persistent component codecs.
pub fn decode_item_stack_template(value: &Value) -> Result<ItemStackTemplate, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "item stack must be an object".to_owned())?;
    let item_key = identifier(
        object
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "item stack id must be a string".to_owned())?,
    )?;
    let item = REGISTRY
        .items
        .by_key(&item_key)
        .ok_or_else(|| format!("unknown item {item_key}"))?;
    let count = match object.get("count") {
        Some(value) => i32::try_from(
            value
                .as_i64()
                .ok_or_else(|| "item stack count must be an integer".to_owned())?,
        )
        .map_err(|_| "item stack count is outside i32".to_owned())?,
        None => 1,
    };
    let patch = object
        .get("components")
        .map(decode_component_patch)
        .transpose()?
        .unwrap_or_default();
    ItemStackTemplate::try_with_count_and_patch(item, count, patch)
        .map_err(|error| format!("invalid item stack template: {error}"))
}

/// Parses an identifier using Vanilla's default `minecraft` namespace.
pub fn identifier(raw: &str) -> Result<Identifier, String> {
    Identifier::from_str(raw).map_err(|error| format!("invalid identifier {raw:?}: {error}"))
}
