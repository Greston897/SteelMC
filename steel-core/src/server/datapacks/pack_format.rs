//! Vanilla 26.3 `PackFormat` and `PackMetadataSection` format handling.

use serde_json::{Map, Value, json};
use steel_utils::version;
use text_components::TextComponent;

/// Last server-data pack major version without minor format numbers.
const LAST_PRE_MINOR_VERSION: i32 = 81;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PackFormat {
    major: i32,
    minor: i32,
}

impl PackFormat {
    const fn new(major: i32, minor: i32) -> Self {
        Self { major, minor }
    }

    pub(super) const fn current() -> Self {
        Self::new(
            version::DATA_PACK_VERSION_MAJOR,
            version::DATA_PACK_VERSION_MINOR,
        )
    }

    const fn minor_range(self) -> SupportedPackFormats {
        SupportedPackFormats {
            min: self,
            max: Self::new(self.major, i32::MAX),
        }
    }

    fn decode(value: &Value, default_minor: i32) -> Result<Self, String> {
        if let Some(major) = value.as_i64() {
            return non_negative_i32(major).map(|major| Self::new(major, default_minor));
        }
        let values = value
            .as_array()
            .ok_or_else(|| "pack format must be an integer or an integer array".to_owned())?;
        if !(1..=256).contains(&values.len()) {
            return Err("pack format array must contain 1 to 256 integers".to_owned());
        }
        let values = values
            .iter()
            .map(|value| {
                value
                    .as_i64()
                    .ok_or_else(|| "pack format entry must be an integer".to_owned())
                    .and_then(non_negative_i32)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let major = values[0];
        let minor = values.get(1).copied().unwrap_or(default_minor);
        Ok(Self::new(major, minor))
    }

    fn encode(self, default_minor: i32) -> Value {
        if self.minor == default_minor {
            Value::from(self.major)
        } else {
            json!([self.major, self.minor])
        }
    }
}

fn non_negative_i32(value: i64) -> Result<i32, String> {
    i32::try_from(value)
        .ok()
        .filter(|value| *value >= 0)
        .ok_or_else(|| "pack format must be a non-negative 32-bit integer".to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SupportedPackFormats {
    min: PackFormat,
    max: PackFormat,
}

impl SupportedPackFormats {
    const fn unknown() -> Self {
        let version = PackFormat::new(i32::MAX, 0);
        Self {
            min: version,
            max: version,
        }
    }

    pub(super) fn decode(pack: &Map<String, Value>) -> Result<Self, String> {
        let min = pack
            .get("min_format")
            .map(|value| PackFormat::decode(value, 0))
            .transpose()?;
        let max = pack
            .get("max_format")
            .map(|value| PackFormat::decode(value, i32::MAX))
            .transpose()?;
        let format = pack
            .get("pack_format")
            .map(|value| {
                value
                    .as_i64()
                    .and_then(|value| i32::try_from(value).ok())
                    .ok_or_else(|| "pack_format must be a 32-bit integer".to_owned())
            })
            .transpose()?;
        let supported = pack
            .get("supported_formats")
            .map(decode_int_range)
            .transpose()?;

        if min.is_some() != max.is_some() {
            return Err("Pack must declare both min_format and max_format".to_owned());
        }
        if let (Some(min), Some(max)) = (min, max) {
            return Self::validate_new_format(min, max, format, supported);
        }
        if let Some((min, max)) = supported {
            return Self::validate_old_format(min, max, format);
        }
        if let Some(format) = format {
            if format > LAST_PRE_MINOR_VERSION {
                return Err(
                    "Pack format newer than 81 requires min_format and max_format".to_owned(),
                );
            }
            let version = PackFormat::new(format, 0);
            return Ok(Self {
                min: version,
                max: version,
            });
        }
        Err("Pack is missing format version information".to_owned())
    }

    fn validate_new_format(
        min: PackFormat,
        max: PackFormat,
        format: Option<i32>,
        supported: Option<(i32, i32)>,
    ) -> Result<Self, String> {
        if min > max {
            return Err("Pack min_format is greater than max_format".to_owned());
        }
        if min.major > LAST_PRE_MINOR_VERSION {
            if supported.is_some() {
                return Err(
                    "supported_formats is deprecated for server-data formats above 81".to_owned(),
                );
            }
            if let Some(format) = format {
                validate_pack_format_for_range(format, min.major, max.major)?;
            }
        } else {
            let Some((old_min, old_max)) = supported else {
                return Err("Pack formats up to 81 require a supported_formats field".to_owned());
            };
            if old_min != min.major || (old_max != max.major && old_max != LAST_PRE_MINOR_VERSION) {
                return Err("supported_formats does not match min_format and max_format".to_owned());
            }
            let format = format
                .ok_or_else(|| "Pack formats up to 81 require a pack_format field".to_owned())?;
            validate_pack_format_for_range(format, min.major, max.major)?;
        }
        Ok(Self { min, max })
    }

    fn validate_old_format(min: i32, max: i32, format: Option<i32>) -> Result<Self, String> {
        if max > LAST_PRE_MINOR_VERSION {
            return Err("supported_formats above 81 requires min_format and max_format".to_owned());
        }
        let format =
            format.ok_or_else(|| "supported_formats requires a pack_format field".to_owned())?;
        validate_pack_format_for_range(format, min, max)?;
        Ok(Self {
            min: PackFormat::new(min, 0),
            max: PackFormat::new(max, 0),
        })
    }

    pub(super) fn decode_or_unknown(pack: &Map<String, Value>) -> Self {
        Self::decode(pack).unwrap_or_else(|error| {
            log::warn!("Invalid pack format metadata: {error}");
            Self::unknown()
        })
    }

    pub(super) fn is_compatible_with_current(self) -> bool {
        let current = PackFormat::current();
        self.min.major != i32::MAX && self.min <= current && current <= self.max
    }

    /// Encodes `PackMetadataSection.SERVER_TYPE` for `/datapack create`.
    pub(super) fn encode_created(description: &TextComponent) -> Result<Value, serde_json::Error> {
        let range = PackFormat::current().minor_range();
        let mut pack = Map::new();
        pack.insert("description".to_owned(), serde_json::to_value(description)?);
        if range.min.major <= LAST_PRE_MINOR_VERSION && range.max.major >= LAST_PRE_MINOR_VERSION {
            pack.insert("pack_format".to_owned(), Value::from(range.min.major));
            pack.insert(
                "supported_formats".to_owned(),
                encode_int_range(range.min.major, range.max.major),
            );
        }
        pack.insert("min_format".to_owned(), range.min.encode(0));
        pack.insert("max_format".to_owned(), range.max.encode(i32::MAX));
        let mut root = Map::new();
        root.insert("pack".to_owned(), Value::Object(pack));
        Ok(Value::Object(root))
    }
}

fn validate_pack_format_for_range(format: i32, min: i32, max: i32) -> Result<(), String> {
    if format < min || format > max {
        return Err(format!(
            "Pack declared support for versions {min} to {max} but main format is {format}"
        ));
    }
    if format < 15 {
        return Err("Multi-version packs cannot support a main format below 15".to_owned());
    }
    Ok(())
}

fn decode_int_range(value: &Value) -> Result<(i32, i32), String> {
    let decode_point = |value: &Value| {
        value
            .as_i64()
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| "format range entry must be a 32-bit integer".to_owned())
    };
    let (min, max) = if value.is_i64() || value.is_u64() {
        let value = decode_point(value)?;
        (value, value)
    } else if let Some(values) = value.as_array() {
        if values.len() != 2 {
            return Err("format range array must contain exactly two integers".to_owned());
        }
        (decode_point(&values[0])?, decode_point(&values[1])?)
    } else if let Some(object) = value.as_object() {
        let min = object
            .get("min_inclusive")
            .ok_or_else(|| "format range is missing min_inclusive".to_owned())?;
        let max = object
            .get("max_inclusive")
            .ok_or_else(|| "format range is missing max_inclusive".to_owned())?;
        (decode_point(min)?, decode_point(max)?)
    } else {
        return Err("format range must be an integer, pair, or object".to_owned());
    };
    if min > max {
        return Err("format range minimum is greater than its maximum".to_owned());
    }
    Ok((min, max))
}

fn encode_int_range(min: i32, max: i32) -> Value {
    if min == max {
        Value::from(min)
    } else {
        json!([min, max])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use text_components::{Modifier, format::Color};

    #[test]
    fn created_metadata_uses_compact_current_minor_range() {
        let description = TextComponent::plain("Описание").color(Color::Gold);
        let encoded = SupportedPackFormats::encode_created(&description)
            .expect("text component metadata should encode");
        assert_eq!(
            encoded,
            json!({
                "pack": {
                    "description": {"text": "Описание", "color": "gold"},
                    "min_format": 121,
                    "max_format": 121,
                }
            })
        );
        let pack = encoded["pack"].as_object().expect("pack object");
        let decoded = SupportedPackFormats::decode(pack).expect("created metadata should decode");
        assert_eq!(decoded.min, PackFormat::new(121, 0));
        assert_eq!(decoded.max, PackFormat::new(121, i32::MAX));
        assert!(decoded.is_compatible_with_current());
    }

    #[test]
    fn official_26_3_metadata_and_minor_compatibility_match_vanilla() {
        let official = json!({
            "description": "The default data for Minecraft",
            "pack_format": 121,
            "min_format": [121, 0],
            "max_format": [121, 0],
        });
        let official = SupportedPackFormats::decode(official.as_object().expect("object"))
            .expect("official 26.3 metadata");
        assert!(official.is_compatible_with_current());

        let future_minor = json!({"min_format": [121, 1], "max_format": [121, 1]});
        let future_minor = SupportedPackFormats::decode(future_minor.as_object().expect("object"))
            .expect("future minor metadata");
        assert!(!future_minor.is_compatible_with_current());

        let broad = json!({"min_format": 121, "max_format": [121, 7]});
        let broad = SupportedPackFormats::decode(broad.as_object().expect("object"))
            .expect("minor range metadata");
        assert!(broad.is_compatible_with_current());
    }

    #[test]
    fn malformed_format_falls_back_to_unknown_without_hiding_the_pack() {
        let broken = json!({"pack_format": 122});
        let decoded = SupportedPackFormats::decode_or_unknown(broken.as_object().expect("object"));
        assert_eq!(decoded, SupportedPackFormats::unknown());
        assert!(!decoded.is_compatible_with_current());

        let legacy_sentinel = json!({
            "pack_format": 15,
            "supported_formats": [15, 81],
            "min_format": [15, 0],
            "max_format": [80, 0],
        });
        assert!(SupportedPackFormats::decode(legacy_sentinel.as_object().expect("object")).is_ok());
        let mismatched = json!({
            "pack_format": 15,
            "supported_formats": [15, 79],
            "min_format": [15, 0],
            "max_format": [80, 0],
        });
        assert!(SupportedPackFormats::decode(mismatched.as_object().expect("object")).is_err());

        // Vanilla's guard checks the declared main format, not range.min: a
        // pack whose main format is modern may retain an older range minimum.
        let old_minimum = json!({
            "pack_format": 20,
            "supported_formats": [10, 81],
            "min_format": 10,
            "max_format": 81,
        });
        assert!(SupportedPackFormats::decode(old_minimum.as_object().expect("object")).is_ok());
        let old_main = json!({
            "pack_format": 10,
            "supported_formats": [10, 81],
            "min_format": 10,
            "max_format": 81,
        });
        assert!(SupportedPackFormats::decode(old_main.as_object().expect("object")).is_err());
    }
}
