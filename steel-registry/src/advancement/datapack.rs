//! Off-tick decoding for data-pack advancements and their typed reward links.

use std::{borrow::Cow, collections::BTreeMap};

use serde::Deserialize;
use serde_json::Value;
use steel_utils::Identifier;

use super::{
    Advancement, AdvancementRequirement, AdvancementRewards,
    criterion::{AnyCriterion, SimpleCriterion},
    display::{AdvancementType, DisplayInfo},
    registry::AdvancementRegistry,
};
use crate::{
    datapack::{decode_item_stack_template, decode_text_component},
    loot_table::LootTableRegistry,
    recipe::RecipeRegistry,
};

#[derive(Deserialize)]
struct AdvancementJson {
    #[serde(default)]
    parent: Option<Identifier>,
    criteria: BTreeMap<String, CriterionJson>,
    #[serde(default)]
    display: Option<DisplayJson>,
    #[serde(default)]
    sends_telemetry_event: bool,
    #[serde(default)]
    requirements: Option<Vec<Vec<String>>>,
    #[serde(default)]
    rewards: RewardsJson,
}

#[derive(Deserialize)]
struct CriterionJson {
    trigger: Identifier,
    #[serde(default = "empty_object")]
    conditions: Value,
}

#[derive(Deserialize)]
struct DisplayJson {
    title: Value,
    description: Value,
    icon: Value,
    #[serde(default)]
    frame: AdvancementType,
    #[serde(default)]
    background: Option<Identifier>,
    #[serde(default = "default_true")]
    show_toast: bool,
    #[serde(default = "default_true")]
    announce_to_chat: bool,
    #[serde(default)]
    hidden: bool,
}

#[derive(Default, Deserialize)]
struct RewardsJson {
    #[serde(default)]
    experience: i32,
    #[serde(default, alias = "loot")]
    loots: Vec<Identifier>,
    #[serde(default)]
    recipes: Vec<Identifier>,
    #[serde(default)]
    function: Option<Identifier>,
}

const fn default_true() -> bool {
    true
}

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Decodes pack-merged advancements and resolves every recipe/loot reward against
/// the same candidate generation. No live registry is mutated.
///
/// # Errors
/// Returns an advancement-local error for malformed criteria, requirements,
/// display data, or missing reward targets.
pub fn load_data_pack_advancements(
    base: &AdvancementRegistry,
    recipes: &RecipeRegistry,
    loot_tables: &LootTableRegistry,
    files: &BTreeMap<Identifier, String>,
    mut has_function: impl FnMut(&Identifier) -> bool,
) -> Result<AdvancementRegistry, String> {
    let mut overlay = Vec::with_capacity(files.len());
    for (key, source) in files {
        let value: Value =
            serde_json::from_str(source).map_err(|error| format!("advancement {key}: {error}"))?;
        let json: AdvancementJson =
            serde_json::from_value(value).map_err(|error| format!("advancement {key}: {error}"))?;
        if json.criteria.is_empty() {
            return Err(format!("advancement {key}: criteria must not be empty"));
        }
        let mut criteria: BTreeMap<String, Box<dyn AnyCriterion>> = BTreeMap::new();
        for (criterion_key, criterion) in json.criteria {
            if criterion_key.is_empty() {
                return Err(format!("advancement {key}: empty criterion key"));
            }
            if !crate::vanilla_criteria_triggers::is_known(&criterion.trigger) {
                return Err(format!(
                    "advancement {key}: unknown trigger {}",
                    criterion.trigger
                ));
            }
            if !criterion.conditions.is_object() {
                return Err(format!(
                    "advancement {key}: criterion {criterion_key} conditions must be an object"
                ));
            }
            criteria.insert(
                criterion_key,
                Box::new(SimpleCriterion::from_value(
                    criterion.trigger,
                    criterion.conditions,
                )),
            );
        }
        let requirements = match json.requirements {
            Some(requirements) => requirements,
            None => criteria.keys().map(|key| vec![key.clone()]).collect(),
        };
        if requirements.is_empty() || requirements.iter().any(Vec::is_empty) {
            return Err(format!("advancement {key}: requirements must not be empty"));
        }
        for requirement in requirements.iter().flatten() {
            if !criteria.contains_key(requirement) {
                return Err(format!(
                    "advancement {key}: unknown required criterion {requirement}"
                ));
            }
        }
        let display = json
            .display
            .map(|display| {
                Ok(DisplayInfo {
                    title: decode_text_component(&display.title)?,
                    description: decode_text_component(&display.description)?,
                    icon: decode_item_stack_template(&display.icon)?,
                    background: display.background,
                    frame_type: display.frame,
                    show_toast: display.show_toast,
                    announce_chat: display.announce_to_chat,
                    hidden: display.hidden,
                })
            })
            .transpose()
            .map_err(|error: String| format!("advancement {key}: {error}"))?;
        if json.parent.is_none() && display.is_none() {
            // Vanilla permits displayless roots technically, but tree positioning
            // cannot place them; report rather than publishing a broken tab.
            return Err(format!(
                "advancement {key}: root advancement requires display"
            ));
        }
        if json.rewards.experience < 0 {
            return Err(format!(
                "advancement {key}: reward experience must be non-negative"
            ));
        }
        let rewards = json.rewards;
        let loots = rewards
            .loots
            .iter()
            .map(|key| {
                loot_tables
                    .by_key(key)
                    .ok_or_else(|| format!("missing advancement loot reward {key}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let recipes = rewards
            .recipes
            .iter()
            .map(|key| {
                recipes
                    .by_key(key)
                    .ok_or_else(|| format!("missing advancement recipe reward {key}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(function) = &rewards.function
            && !has_function(function)
        {
            return Err(format!("missing advancement reward function {function}"));
        }
        overlay.push(Advancement {
            key: key.clone(),
            parent: json.parent,
            criteria,
            display,
            send_telemetry_event: json.sends_telemetry_event,
            requirements: AdvancementRequirement {
                requirements: requirements
                    .into_iter()
                    .map(|group| group.into_iter().map(Cow::Owned).collect())
                    .collect(),
            },
            rewards: AdvancementRewards {
                experience: rewards.experience,
                loots,
                recipes,
                function: rewards.function,
            },
        });
    }
    base.try_with_overlay(overlay)
}
