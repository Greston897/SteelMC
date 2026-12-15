//! Serde boundary shared by vanilla loot codegen and off-tick runtime decoding.
//!
//! This file deliberately contains no gameplay code or codegen dependencies, so
//! `build/build.rs` includes the exact same 26.3 JSON schema as the server.

use rustc_hash::FxHashMap;
use serde::Deserialize;

/// A number provider can be a constant number or an object with type.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum NumberProviderJson {
    Constant(f32),
    Object {
        #[serde(rename = "type")]
        provider_type: String,
        #[serde(default)]
        value: Option<f32>,
        #[serde(default)]
        min: Option<f32>,
        #[serde(default)]
        max: Option<f32>,
        #[serde(default)]
        n: Option<f32>, // Can be float in JSON, convert to i32 later
        #[serde(default)]
        p: Option<f32>,
    },
}

impl Default for NumberProviderJson {
    fn default() -> Self {
        Self::Constant(1.0)
    }
}

/// Enchantment options can be a tag string or list of enchantment IDs.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum EnchantmentOptionsJson {
    Tag(String),
    List(Vec<String>),
}

/// Loot table value can be a string reference or inline loot table.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum LootTableValueJson {
    Reference(String),
    Inline(Box<InlineLootTableJson>),
}

/// A `modifier` field can be a single function object, or (via
/// `SequenceFunction.INLINE_CODEC`) a bare array of function objects applied in order.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum ModifierJson {
    Single(Box<LootFunctionJson>),
    Sequence(Vec<LootFunctionJson>),
}

impl ModifierJson {
    pub(crate) fn functions(&self) -> Vec<&LootFunctionJson> {
        match self {
            Self::Single(function) => vec![function.as_ref()],
            Self::Sequence(functions) => functions.iter().collect(),
        }
    }
}

/// A `condition`/`term`/`terms` entry can be an inline condition object, or (via
/// `RegistryCodecs.holder`) a bare string referencing a `minecraft:predicate` by id.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum ConditionRefJson {
    Reference(String),
    Inline(Box<LootConditionJson>),
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct InlineLootTableJson {
    #[serde(default)]
    pub(crate) pools: Vec<LootPoolJson>,
}

/// Enchanted chance can be a constant or linear formula.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum EnchantedChanceJson {
    Constant(f32),
    Formula {
        #[serde(rename = "type")]
        formula_type: String,
        #[serde(default)]
        value: Option<f32>,
        #[serde(default)]
        base: Option<f32>,
        #[serde(default)]
        per_level_above_first: Option<f32>,
    },
}

/// Limit count can be an integer or object with min/max.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum LimitJson {
    Integer(i32),
    Object {
        #[serde(default)]
        min: Option<f32>,
        #[serde(default)]
        max: Option<f32>,
    },
}

/// Block state property value can be string or object with min/max.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
pub(crate) enum PropertyValueJson {
    Exact(String),
    Range {
        min: Option<String>,
        max: Option<String>,
    },
}

/// Stew effect entry.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct StewEffectJson {
    #[serde(rename = "type")]
    pub(crate) effect_type: String,
    #[serde(default)]
    pub(crate) duration: NumberProviderJson,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LootTableJson {
    #[serde(rename = "type")]
    pub(crate) loot_type: Option<String>,
    #[serde(default)]
    pub(crate) pools: Vec<LootPoolJson>,
    #[serde(default)]
    pub(crate) modifier: Option<ModifierJson>,
    #[serde(default)]
    pub(crate) random_sequence: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LootPoolJson {
    #[serde(default)]
    pub(crate) rolls: NumberProviderJson,
    #[serde(default)]
    pub(crate) bonus_rolls: f32,
    #[serde(default)]
    pub(crate) entries: Vec<LootEntryJson>,
    #[serde(default)]
    pub(crate) condition: Option<ConditionRefJson>,
    #[serde(default)]
    pub(crate) modifier: Option<ModifierJson>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LootEntryJson {
    #[serde(rename = "type")]
    pub(crate) entry_type: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
    /// `minecraft:tag` entries reference a holder set via `items` instead of `name`.
    #[serde(default)]
    pub(crate) items: Option<String>,
    #[serde(default)]
    pub(crate) value: Option<LootTableValueJson>,
    #[serde(default = "default_weight")]
    pub(crate) weight: i32,
    #[serde(default)]
    pub(crate) quality: i32,
    #[serde(default)]
    pub(crate) expand: bool,
    #[serde(default)]
    pub(crate) condition: Option<ConditionRefJson>,
    #[serde(default)]
    pub(crate) modifier: Option<ModifierJson>,
    #[serde(default)]
    pub(crate) children: Vec<LootEntryJson>,
}

const fn default_weight() -> i32 {
    1
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LootConditionJson {
    #[serde(rename = "type")]
    pub(crate) condition: String,
    // match_block (vanilla `BlockPredicate`)
    #[serde(default)]
    pub(crate) blocks: Option<String>,
    #[serde(default, rename = "state")]
    pub(crate) properties: Option<FxHashMap<String, PropertyValueJson>>,
    // match_tool / entity_properties predicate
    #[serde(default)]
    pub(crate) predicate: Option<PredicateJson>,
    // table_bonus / random_chance_with_enchanted_bonus
    #[serde(default)]
    pub(crate) enchantment: Option<String>,
    #[serde(default)]
    pub(crate) chances: Option<Vec<f32>>,
    // inverted
    #[serde(default)]
    pub(crate) term: Option<ConditionRefJson>,
    // any_of / all_of
    #[serde(default)]
    pub(crate) terms: Option<Vec<ConditionRefJson>>,
    // random_chance
    #[serde(default)]
    pub(crate) chance: Option<f32>,
    // random_chance_with_enchanted_bonus
    #[serde(default)]
    pub(crate) unenchanted_chance: Option<f32>,
    #[serde(default)]
    pub(crate) enchanted_chance: Option<EnchantedChanceJson>,
    // entity_properties / damage_source_properties
    #[serde(default)]
    pub(crate) entity: Option<String>,
    // location_check
    #[serde(default, rename = "offsetX")]
    pub(crate) offset_x: Option<i32>,
    #[serde(default, rename = "offsetY")]
    pub(crate) offset_y: Option<i32>,
    #[serde(default, rename = "offsetZ")]
    pub(crate) offset_z: Option<i32>,
}

/// Predicate can be a tool predicate (`match_tool`), location predicate (`location_check`),
/// entity predicate (`entity_properties`), or damage source predicate. We parse these specifically.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged)]
#[expect(clippy::large_enum_variant)]
pub(crate) enum PredicateJson {
    Tool(ToolPredicateJson),
    Location(LocationPredicateJson),
    DamageSource(DamageSourcePredicateJson),
    Entity(EntityPredicateJson),
}

/// Damage source predicate for `damage_source_properties` condition.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct DamageSourcePredicateJson {
    #[serde(default)]
    pub(crate) tags: Option<Vec<DamageTagPredicateJson>>,
    #[serde(default)]
    pub(crate) source_entity: Option<EntityPredicateJson>,
    #[serde(default)]
    pub(crate) direct_entity: Option<EntityPredicateJson>,
    #[serde(default)]
    pub(crate) is_direct: Option<bool>,
}

/// A tag check for damage source.
#[derive(Deserialize, Debug, Clone)]
pub(crate) struct DamageTagPredicateJson {
    pub(crate) id: String,
    #[serde(default = "default_true")]
    pub(crate) expected: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocationPredicateJson {
    #[serde(default)]
    pub(crate) block: Option<BlockPredicateJson>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct BlockPredicateJson {
    #[serde(default)]
    pub(crate) blocks: Option<String>,
    #[serde(default)]
    pub(crate) state: Option<FxHashMap<String, String>>,
}

/// Entity predicate - can have many fields
#[derive(Deserialize, Debug, Clone)]
pub(crate) struct EntityPredicateJson {
    #[serde(rename = "type", alias = "minecraft:entity_type", default)]
    pub(crate) entity_type: Option<String>,
    #[serde(alias = "minecraft:flags", default)]
    pub(crate) flags: Option<EntityFlagsJson>,
    #[serde(alias = "minecraft:equipment", default)]
    pub(crate) equipment: Option<EntityEquipmentJson>,
    /// Entity data components (`minecraft:components`). Only `sheep/color` and
    /// `chicken/variant` are modeled.
    #[serde(rename = "minecraft:components", default)]
    pub(crate) components: Option<EntityComponentsJson>,
    /// Type-specific predicates. `minecraft:type_specific/sheep` is a single
    /// registry-style flat key, not a nested object.
    #[serde(rename = "minecraft:type_specific/sheep", default)]
    pub(crate) sheep_type_specific: Option<SheepTypeSpecificJson>,
}

/// Entity data-component predicates (`minecraft:components`).
#[derive(Deserialize, Debug, Clone)]
pub(crate) struct EntityComponentsJson {
    #[serde(rename = "minecraft:sheep/color", default)]
    pub(crate) sheep_color: Option<String>,
    #[serde(rename = "minecraft:chicken/variant", default)]
    pub(crate) chicken_variant: Option<String>,
}

/// Type-specific entity predicates (`minecraft:type_specific/sheep`).
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct SheepTypeSpecificJson {
    #[serde(default)]
    pub(crate) sheared: Option<bool>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntityFlagsJson {
    #[serde(default)]
    pub(crate) is_on_fire: Option<bool>,
    #[serde(default)]
    pub(crate) is_sneaking: Option<bool>,
    #[serde(default)]
    pub(crate) is_sprinting: Option<bool>,
    #[serde(default)]
    pub(crate) is_swimming: Option<bool>,
    #[serde(default)]
    pub(crate) is_baby: Option<bool>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntityEquipmentJson {
    #[serde(default)]
    pub(crate) mainhand: Option<EquipmentSlotJson>,
    #[serde(default)]
    pub(crate) offhand: Option<EquipmentSlotJson>,
    #[serde(default)]
    pub(crate) head: Option<EquipmentSlotJson>,
    #[serde(default)]
    pub(crate) chest: Option<EquipmentSlotJson>,
    #[serde(default)]
    pub(crate) legs: Option<EquipmentSlotJson>,
    #[serde(default)]
    pub(crate) feet: Option<EquipmentSlotJson>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct EquipmentSlotJson {
    #[serde(default)]
    pub(crate) items: Option<String>,
    #[serde(default)]
    pub(crate) predicates: Option<ToolPredicatesJson>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolPredicateJson {
    #[serde(default)]
    pub(crate) items: Option<String>,
    #[serde(default)]
    pub(crate) predicates: Option<ToolPredicatesJson>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolPredicatesJson {
    #[serde(rename = "minecraft:enchantments", default)]
    pub(crate) enchantments: Option<Vec<EnchantmentPredicateJson>>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnchantmentPredicateJson {
    #[serde(default)]
    pub(crate) enchantments: Option<String>,
    #[serde(default)]
    pub(crate) levels: Option<LevelRangeJson>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LevelRangeJson {
    #[serde(default)]
    pub(crate) min: Option<i32>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct LootFunctionJson {
    #[serde(rename = "type")]
    pub(crate) function: String,
    #[serde(default)]
    pub(crate) count: Option<NumberProviderJson>,
    #[serde(default)]
    pub(crate) add: bool,
    // apply_bonus
    #[serde(default)]
    pub(crate) enchantment: Option<String>,
    #[serde(default)]
    pub(crate) formula: Option<String>,
    #[serde(default)]
    pub(crate) parameters: Option<BonusParametersJson>,
    // limit_count / enchanted_count_increase limit
    #[serde(default)]
    pub(crate) limit: Option<LimitJson>,
    // set_damage
    #[serde(default)]
    pub(crate) damage: Option<NumberProviderJson>,
    // enchant_randomly / enchant_with_levels / set_instrument
    #[serde(default)]
    pub(crate) options: Option<EnchantmentOptionsJson>,
    // enchant_with_levels
    #[serde(default)]
    pub(crate) levels: Option<NumberProviderJson>,
    // copy_components
    #[serde(default)]
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) include: Option<Vec<String>>,
    // copy_state
    #[serde(default)]
    pub(crate) block: Option<String>,
    // copy_state properties
    #[serde(default)]
    pub(crate) properties: Option<Vec<String>>,
    // set_components (keep as raw value since it's complex NBT)
    #[serde(default)]
    pub(crate) components: Option<serde_json::Value>,
    // furnace_smelt
    #[serde(default)]
    pub(crate) use_input_count: Option<bool>,
    // exploration_map
    #[serde(default)]
    pub(crate) destination: Option<String>,
    #[serde(default)]
    pub(crate) decoration: Option<String>,
    #[serde(default)]
    pub(crate) zoom: Option<i32>,
    #[serde(default)]
    pub(crate) skip_existing_chunks: Option<bool>,
    // set_name (keep as raw value for text component)
    #[serde(default)]
    pub(crate) name: Option<serde_json::Value>,
    #[serde(default)]
    pub(crate) target: Option<String>,
    // set_ominous_bottle_amplifier
    #[serde(default)]
    pub(crate) amplifier: Option<NumberProviderJson>,
    // set_potion
    #[serde(default)]
    pub(crate) id: Option<String>,
    // set_stew_effect
    #[serde(default)]
    pub(crate) effects: Option<Vec<StewEffectJson>>,
    // set_enchantments
    #[serde(default)]
    pub(crate) enchantments: Option<FxHashMap<String, NumberProviderJson>>,
    // condition for conditional functions (LootItemConditionalFunction.commonFields)
    #[serde(default)]
    pub(crate) condition: Option<ConditionRefJson>,
    // filtered
    #[serde(default)]
    pub(crate) item_filter: Option<ItemFilterJson>,
    #[serde(default)]
    pub(crate) on_pass: Option<Box<LootFunctionJson>>,
    #[serde(default)]
    pub(crate) on_fail: Option<Box<LootFunctionJson>>,
}

/// `ItemPredicate`'s JSON shape (`net.minecraft.advancements.predicates.ItemPredicate`).
///
/// `items` and `count` never appear in the extracted data, so they are parsed
/// (via `deny_unknown_fields`, to fail loudly if that ever changes) but not
/// otherwise handled beyond `count`'s trivial min/max range.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemFilterJson {
    #[serde(default)]
    pub(crate) items: Option<serde_json::Value>,
    #[serde(default)]
    pub(crate) count: Option<LimitJson>,
    /// Data-component-predicate map (`DataComponentMatchers.predicates`), keyed by
    /// predicate/component type identifier. Only the `AnyValueType` fallback shape
    /// (an empty object, meaning "component is present") is currently used by any
    /// extracted loot table, so any other shape panics instead of being dropped.
    #[serde(default)]
    pub(crate) predicates: FxHashMap<String, serde_json::Value>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct BonusParametersJson {
    #[serde(rename = "bonusMultiplier", default)]
    pub(crate) bonus_multiplier: Option<i32>,
    #[serde(default)]
    pub(crate) extra: Option<i32>,
    #[serde(default)]
    pub(crate) probability: Option<f32>,
}

