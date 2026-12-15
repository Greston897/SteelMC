//! Off-tick decoding and cross-reference validation for data-pack loot tables.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use rustc_hash::{FxHashMap, FxHashSet};
use steel_utils::Identifier;

use super::datapack_json::{
    ConditionRefJson, DamageSourcePredicateJson, EnchantedChanceJson, EnchantmentOptionsJson,
    EntityPredicateJson, EquipmentSlotJson, ItemFilterJson, LimitJson, LocationPredicateJson,
    LootConditionJson, LootEntryJson, LootFunctionJson, LootPoolJson, LootTableJson,
    LootTableValueJson, ModifierJson, NumberProviderJson, PredicateJson, PropertyValueJson,
    ToolPredicatesJson,
};
use super::{
    BlockPredicate, BonusFormula, ConditionNode, ConditionalLootFunction, CopySource,
    DamageSourcePredicate, DamageTagPredicate, DyeColor, EnchantedChance, EnchantmentOptions,
    EntityEquipment, EntityFlags, EntityPredicate, FunctionNode, InstrumentOptions, ItemPredicate,
    LocationPredicate, LootCondition, LootContextEntity, LootEntry, LootFunction, LootPool,
    LootTable, LootTableHandle, LootTableLink, LootTableRegistry, LootType, NameTarget,
    NumberProvider, PropertyCheck, RegistryExt, StewEffect, TaggedRegistryExt, ToolPredicate,
};
use crate::{
    REGISTRY,
    datapack::{decode_component_patch, decode_serde, decode_text_component, identifier},
    items::ItemRef,
};

/// Builds one coherent loot-table generation from pack-merged JSON resources.
///
/// Both maps must already follow selected-pack override order. Every table and
/// predicate is parsed before publication; missing/cyclic table and predicate
/// references reject the candidate without touching the live registry.
///
/// # Errors
/// Returns the resource key and codec/validation diagnostic on the first
/// invalid candidate resource.
pub fn load_data_pack_loot_tables(
    base: &LootTableRegistry,
    tables: &BTreeMap<Identifier, String>,
    predicates: &BTreeMap<Identifier, String>,
    mut resolve_item_tag: impl FnMut(&Identifier) -> Option<Vec<ItemRef>>,
) -> Result<LootTableRegistry, String> {
    let parsed_predicates = predicates
        .iter()
        .map(|(key, source)| {
            decode_serde::<LootConditionJson>(
                &serde_json::from_str(source)
                    .map_err(|error| format!("predicate {key}: {error}"))?,
                "predicate",
            )
            .map(|predicate| (key.clone(), predicate))
            .map_err(|error| format!("predicate {key}: {error}"))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let parsed_tables = tables
        .iter()
        .map(|(key, source)| {
            let json = serde_json::from_str(source)
                .map_err(|error| format!("loot table {key}: {error}"))?;
            decode_serde::<LootTableJson>(&json, "loot table")
                .map(|table| (key.clone(), table))
                .map_err(|error| format!("loot table {key}: {error}"))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;

    let runtime_ids: FxHashMap<Identifier, u32> = parsed_tables
        .keys()
        .enumerate()
        .map(|(index, key)| {
            u32::try_from(index)
                .map(|index| (key.clone(), index))
                .map_err(|_| "too many runtime loot tables".to_owned())
        })
        .collect::<Result<_, _>>()?;
    let context = DecodeContext {
        base,
        runtime_ids: &runtime_ids,
        predicates: &parsed_predicates,
    };

    let mut overlay = base.prepare_overlay();
    for (key, json) in &parsed_tables {
        let table = context
            .table(key.clone(), json, &mut resolve_item_tag)
            .map_err(|error| format!("loot table {key}: {error}"))?;
        overlay.insert_owned(Arc::new(table));
    }
    overlay.finish_overlay();
    validate_acyclic(&overlay)?;
    Ok(overlay)
}

struct DecodeContext<'a> {
    base: &'a LootTableRegistry,
    runtime_ids: &'a FxHashMap<Identifier, u32>,
    predicates: &'a BTreeMap<Identifier, LootConditionJson>,
}

type TagResolver<'a> = dyn FnMut(&Identifier) -> Option<Vec<ItemRef>> + 'a;

impl DecodeContext<'_> {
    fn table(
        &self,
        key: Identifier,
        json: &LootTableJson,
        tags: &mut TagResolver<'_>,
    ) -> Result<LootTable, String> {
        Ok(LootTable {
            key,
            loot_type: loot_type(json.loot_type.as_deref().unwrap_or("minecraft:empty"))?,
            pools: Cow::Owned(
                json.pools
                    .iter()
                    .map(|pool| self.pool(pool, tags))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            functions: Cow::Owned(self.modifiers(json.modifier.as_ref())?),
            random_sequence: json
                .random_sequence
                .as_deref()
                .map(identifier)
                .transpose()?,
        })
    }

    fn pool(&self, json: &LootPoolJson, tags: &mut TagResolver<'_>) -> Result<LootPool, String> {
        if json.entries.is_empty() {
            return Err("loot pool entries must not be empty".to_owned());
        }
        Ok(LootPool {
            rolls: number_provider(&json.rolls)?,
            bonus_rolls: finite(json.bonus_rolls, "bonus_rolls")?,
            entries: Cow::Owned(
                json.entries
                    .iter()
                    .map(|entry| self.entry(entry, tags))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            conditions: Cow::Owned(self.optional_condition(json.condition.as_ref())?),
            functions: Cow::Owned(self.modifiers(json.modifier.as_ref())?),
        })
    }

    fn entry(&self, json: &LootEntryJson, tags: &mut TagResolver<'_>) -> Result<LootEntry, String> {
        if json.weight < 0 {
            return Err("loot entry weight must be non-negative".to_owned());
        }
        let conditions = || self.optional_condition(json.condition.as_ref());
        let functions = || self.modifiers(json.modifier.as_ref());
        let kind = identifier(&json.entry_type)?;
        if kind.namespace.as_ref() != "minecraft" {
            return Err(format!("unknown loot entry type {kind}"));
        }
        match kind.path.as_ref() {
            "item" => {
                let item_key = identifier(
                    json.name
                        .as_deref()
                        .ok_or_else(|| "item entry is missing name".to_owned())?,
                )?;
                let item = REGISTRY
                    .items
                    .by_key(&item_key)
                    .filter(|item| *item != &*crate::vanilla_items::AIR)
                    .ok_or_else(|| format!("unknown or empty loot item {item_key}"))?;
                Ok(LootEntry::ResolvedItem {
                    item,
                    weight: json.weight,
                    quality: json.quality,
                    conditions: Cow::Owned(conditions()?),
                    functions: Cow::Owned(functions()?),
                })
            }
            "loot_table" => {
                if let Some(LootTableValueJson::Inline(inline)) = &json.value {
                    return Ok(LootEntry::InlineLootTable {
                        pools: Cow::Owned(
                            inline
                                .pools
                                .iter()
                                .map(|pool| self.pool(pool, tags))
                                .collect::<Result<Vec<_>, _>>()?,
                        ),
                        weight: json.weight,
                        quality: json.quality,
                        conditions: Cow::Owned(conditions()?),
                        functions: Cow::Owned(functions()?),
                    });
                }
                let raw_name = json.name.as_deref().or(match &json.value {
                    Some(LootTableValueJson::Reference(name)) => Some(name.as_str()),
                    _ => None,
                });
                let name = identifier(
                    raw_name.ok_or_else(|| "loot_table entry is missing its value".to_owned())?,
                )?;
                let table = self.table_link(&name)?;
                Ok(LootEntry::IndexedLootTableRef {
                    name,
                    table,
                    weight: json.weight,
                    quality: json.quality,
                    conditions: Cow::Owned(conditions()?),
                    functions: Cow::Owned(functions()?),
                })
            }
            "tag" => {
                let raw = json
                    .items
                    .as_deref()
                    .ok_or_else(|| "tag entry is missing items".to_owned())?;
                let name = identifier(
                    raw.strip_prefix('#')
                        .ok_or_else(|| "tag entry items must start with '#'".to_owned())?,
                )?;
                let items =
                    tags(&name).ok_or_else(|| format!("unknown required item tag #{name}"))?;
                Ok(LootEntry::ResolvedTag {
                    name,
                    items: Arc::from(items),
                    expand: json.expand,
                    weight: json.weight,
                    quality: json.quality,
                    conditions: Cow::Owned(conditions()?),
                    functions: Cow::Owned(functions()?),
                })
            }
            "alternatives" | "group" | "sequence" => {
                if json.modifier.is_some() {
                    return Err("composite loot entries cannot declare modifier".to_owned());
                }
                let children = Cow::Owned(
                    json.children
                        .iter()
                        .map(|child| self.entry(child, tags))
                        .collect::<Result<Vec<_>, _>>()?,
                );
                let conditions = Cow::Owned(conditions()?);
                Ok(match kind.path.as_ref() {
                    "alternatives" => LootEntry::Alternatives {
                        children,
                        conditions,
                    },
                    "group" => LootEntry::Group {
                        children,
                        conditions,
                    },
                    _ => LootEntry::Sequence {
                        children,
                        conditions,
                    },
                })
            }
            "empty" => Ok(LootEntry::Empty {
                weight: json.weight,
                conditions: Cow::Owned(conditions()?),
            }),
            "dynamic" => Ok(LootEntry::Dynamic {
                name: identifier(
                    json.name
                        .as_deref()
                        .ok_or_else(|| "dynamic entry is missing name".to_owned())?,
                )?,
                conditions: Cow::Owned(conditions()?),
            }),
            other => Err(format!("unsupported loot entry type minecraft:{other}")),
        }
    }

    fn table_link(&self, key: &Identifier) -> Result<LootTableLink, String> {
        if let Some(index) = self.runtime_ids.get(key) {
            return Ok(LootTableLink::Runtime(*index));
        }
        match self.base.handle_by_key(key) {
            Some(LootTableHandle::Static(table)) => Ok(LootTableLink::Baked(table)),
            Some(LootTableHandle::Shared(_)) => {
                Err("a reload base must not contain an earlier runtime overlay".to_owned())
            }
            None => Err(format!("missing referenced loot table {key}")),
        }
    }

    fn optional_condition(
        &self,
        condition: Option<&ConditionRefJson>,
    ) -> Result<Vec<LootCondition>, String> {
        match condition {
            Some(condition) => Ok(vec![self.condition(condition, &mut Vec::new())?]),
            None => Ok(Vec::new()),
        }
    }

    fn condition(
        &self,
        condition: &ConditionRefJson,
        visiting: &mut Vec<Identifier>,
    ) -> Result<LootCondition, String> {
        match condition {
            ConditionRefJson::Inline(condition) => self.condition_object(condition, visiting),
            ConditionRefJson::Reference(raw) => {
                let key = identifier(raw)?;
                if visiting.contains(&key) || visiting.len() >= 256 {
                    return Err(format!("cyclic predicate reference {key}"));
                }
                if let Some(predicate) = self.predicates.get(&key) {
                    visiting.push(key.clone());
                    let decoded = self.condition_object(predicate, visiting);
                    visiting.pop();
                    return decoded;
                }
                crate::vanilla_loot_tables::predicate_by_key(&key)
                    .cloned()
                    .ok_or_else(|| format!("missing referenced predicate {key}"))
            }
        }
    }

    fn condition_object(
        &self,
        json: &LootConditionJson,
        visiting: &mut Vec<Identifier>,
    ) -> Result<LootCondition, String> {
        let kind = identifier(&json.condition)?;
        match kind.path.as_ref() {
            "survives_explosion" => Ok(LootCondition::SurvivesExplosion),
            "match_block" => {
                let block = identifier(
                    json.blocks
                        .as_deref()
                        .ok_or_else(|| "match_block is missing blocks".to_owned())?,
                )?;
                if block.to_string().starts_with('#') {
                    return Err("match_block tag predicates are not modeled".to_owned());
                }
                if REGISTRY.blocks.by_key(&block).is_none() {
                    return Err(format!("unknown match_block block {block}"));
                }
                let mut properties = json
                    .properties
                    .iter()
                    .flatten()
                    .map(|(name, value)| {
                        let value = match value {
                            PropertyValueJson::Exact(value) => value.clone(),
                            PropertyValueJson::Range { min, max } => format!(
                                "{}..{}",
                                min.as_deref().unwrap_or(""),
                                max.as_deref().unwrap_or("")
                            ),
                        };
                        PropertyCheck {
                            name: Cow::Owned(name.clone()),
                            value: Cow::Owned(value),
                        }
                    })
                    .collect::<Vec<_>>();
                properties.sort_by(|left, right| left.name.cmp(&right.name));
                Ok(LootCondition::MatchBlock {
                    block,
                    properties: Cow::Owned(properties),
                })
            }
            "match_tool" => Ok(LootCondition::MatchTool(tool_predicate(
                json.predicate.as_ref(),
            )?)),
            "table_bonus" => Ok(LootCondition::TableBonus {
                enchantment: registry_identifier(
                    json.enchantment.as_deref().unwrap_or("minecraft:fortune"),
                    &REGISTRY.enchantments,
                )?,
                chances: Cow::Owned(json.chances.clone().unwrap_or_default()),
            }),
            "inverted" => Ok(LootCondition::Inverted(ConditionNode::Owned(Box::new(
                self.condition(
                    json.term
                        .as_ref()
                        .ok_or_else(|| "inverted condition is missing term".to_owned())?,
                    visiting,
                )?,
            )))),
            "any_of" | "all_of" => {
                let terms = Cow::Owned(
                    json.terms
                        .iter()
                        .flatten()
                        .map(|term| self.condition(term, visiting))
                        .collect::<Result<Vec<_>, _>>()?,
                );
                if kind.path.as_ref() == "any_of" {
                    Ok(LootCondition::AnyOf(terms))
                } else {
                    Ok(LootCondition::AllOf(terms))
                }
            }
            "random_chance" => Ok(LootCondition::RandomChance(probability(
                json.chance.unwrap_or(0.5),
            )?)),
            "random_chance_with_enchanted_bonus" => {
                let enchanted_chance = match &json.enchanted_chance {
                    Some(EnchantedChanceJson::Constant(value)) => {
                        EnchantedChance::Constant(probability(*value)?)
                    }
                    Some(EnchantedChanceJson::Formula {
                        formula_type,
                        value: Some(value),
                        ..
                    }) if formula_type == "minecraft:constant" => {
                        EnchantedChance::Constant(probability(*value)?)
                    }
                    Some(EnchantedChanceJson::Formula {
                        formula_type,
                        base,
                        per_level_above_first,
                        ..
                    }) if formula_type == "minecraft:linear" => EnchantedChance::Linear {
                        base: finite(base.unwrap_or(0.0), "enchanted_chance.base")?,
                        per_level_above_first: finite(
                            per_level_above_first.unwrap_or(0.0),
                            "enchanted_chance.per_level_above_first",
                        )?,
                    },
                    Some(_) => return Err("unknown enchanted_chance formula".to_owned()),
                    None => EnchantedChance::Constant(0.0),
                };
                Ok(LootCondition::RandomChanceWithEnchantedBonus {
                    enchantment: registry_identifier(
                        json.enchantment.as_deref().unwrap_or("minecraft:looting"),
                        &REGISTRY.enchantments,
                    )?,
                    unenchanted_chance: probability(json.unenchanted_chance.unwrap_or(0.0))?,
                    enchanted_chance,
                })
            }
            "killed_by_player" => Ok(LootCondition::KilledByPlayer),
            "entity_properties" => {
                let predicate = match &json.predicate {
                    Some(PredicateJson::Entity(predicate)) => entity_predicate(predicate)?,
                    Some(_) => {
                        return Err("entity_properties has a non-entity predicate".to_owned());
                    }
                    None => empty_entity_predicate(),
                };
                Ok(LootCondition::EntityProperties {
                    entity: context_entity(json.entity.as_deref().unwrap_or("this"))?,
                    predicate,
                })
            }
            "damage_source_properties" => {
                let predicate = match &json.predicate {
                    Some(PredicateJson::DamageSource(predicate)) => {
                        damage_source_predicate(predicate)?
                    }
                    Some(_) => {
                        return Err("damage_source_properties has the wrong predicate".to_owned());
                    }
                    None => DamageSourcePredicate {
                        tags: Cow::Owned(Vec::new()),
                        source_entity: None,
                        direct_entity: None,
                        is_direct: None,
                    },
                };
                Ok(LootCondition::DamageSourceProperties { predicate })
            }
            "location_check" => {
                let predicate = match &json.predicate {
                    Some(PredicateJson::Location(predicate)) => location_predicate(predicate)?,
                    Some(_) => LocationPredicate { block: None },
                    None => LocationPredicate { block: None },
                };
                Ok(LootCondition::LocationCheck {
                    offset_x: json.offset_x.unwrap_or(0),
                    offset_y: json.offset_y.unwrap_or(0),
                    offset_z: json.offset_z.unwrap_or(0),
                    predicate,
                })
            }
            _ => Err(format!("unsupported loot condition {kind}")),
        }
    }

    fn modifiers(
        &self,
        modifier: Option<&ModifierJson>,
    ) -> Result<Vec<ConditionalLootFunction>, String> {
        modifier.map_or_else(
            || Ok(Vec::new()),
            |modifier| {
                modifier
                    .functions()
                    .into_iter()
                    .map(|function| self.function(function))
                    .collect()
            },
        )
    }

    fn function(&self, json: &LootFunctionJson) -> Result<ConditionalLootFunction, String> {
        let kind = identifier(&json.function)?;
        let function = match kind.path.as_ref() {
            "set_count" => LootFunction::SetCount {
                count: json
                    .count
                    .as_ref()
                    .map_or_else(|| Ok(NumberProvider::Constant(1.0)), number_provider)?,
                add: json.add,
            },
            "explosion_decay" => LootFunction::ExplosionDecay,
            "apply_bonus" => {
                let formula = match json.formula.as_deref() {
                    Some("minecraft:ore_drops") => BonusFormula::OreDrops,
                    Some("minecraft:uniform_bonus_count") => BonusFormula::UniformBonusCount {
                        bonus_multiplier: json
                            .parameters
                            .as_ref()
                            .and_then(|parameters| parameters.bonus_multiplier)
                            .unwrap_or(1),
                    },
                    Some("minecraft:binomial_with_bonus_count") => {
                        BonusFormula::BinomialWithBonusCount {
                            extra: json
                                .parameters
                                .as_ref()
                                .and_then(|parameters| parameters.extra)
                                .unwrap_or(0),
                            probability: probability(
                                json.parameters
                                    .as_ref()
                                    .and_then(|parameters| parameters.probability)
                                    .unwrap_or(0.5),
                            )?,
                        }
                    }
                    _ => return Err("apply_bonus is missing a supported formula".to_owned()),
                };
                LootFunction::ApplyBonus {
                    enchantment: registry_identifier(
                        json.enchantment.as_deref().unwrap_or("minecraft:fortune"),
                        &REGISTRY.enchantments,
                    )?,
                    formula,
                }
            }
            "enchanted_count_increase" => LootFunction::EnchantedCountIncrease {
                enchantment: registry_identifier(
                    json.enchantment.as_deref().unwrap_or("minecraft:looting"),
                    &REGISTRY.enchantments,
                )?,
                count: json.count.as_ref().map_or_else(
                    || Ok(NumberProvider::Uniform { min: 0.0, max: 1.0 }),
                    number_provider,
                )?,
                limit: match &json.limit {
                    Some(LimitJson::Integer(value)) => *value,
                    Some(LimitJson::Object { max, .. }) => max.map_or(0, math_round),
                    None => 0,
                },
            },
            "limit_count" => {
                let (min, max) = limit_bounds(json.limit.as_ref())?;
                LootFunction::LimitCount { min, max }
            }
            "set_damage" => LootFunction::SetDamage {
                damage: json
                    .damage
                    .as_ref()
                    .map_or_else(|| Ok(NumberProvider::Constant(1.0)), number_provider)?,
                add: json.add,
            },
            "enchant_randomly" => LootFunction::EnchantRandomly {
                options: enchantment_options(json.options.as_ref())?,
            },
            "enchant_with_levels" => LootFunction::EnchantWithLevels {
                levels: json
                    .levels
                    .as_ref()
                    .map_or_else(|| Ok(NumberProvider::Constant(30.0)), number_provider)?,
                options: enchantment_options(json.options.as_ref())?,
            },
            "copy_components" => LootFunction::CopyComponents {
                source: copy_source(json.source.as_deref())?,
                include: Cow::Owned(
                    json.include
                        .iter()
                        .flatten()
                        .map(|raw| identifier(raw))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            },
            "copy_state" => {
                let block = registry_identifier(
                    json.block
                        .as_deref()
                        .ok_or_else(|| "copy_state is missing block".to_owned())?,
                    &REGISTRY.blocks,
                )?;
                LootFunction::CopyState {
                    block,
                    properties: Cow::Owned(
                        json.properties
                            .iter()
                            .flatten()
                            .map(|property| Cow::Owned(property.clone()))
                            .collect(),
                    ),
                }
            }
            "set_components" => LootFunction::SetResolvedComponents {
                patch: decode_component_patch(
                    json.components
                        .as_ref()
                        .ok_or_else(|| "set_components is missing components".to_owned())?,
                )?,
            },
            "furnace_smelt" => LootFunction::FurnaceSmelt {
                use_input_count: json.use_input_count.unwrap_or(true),
            },
            "exploration_map" => LootFunction::ExplorationMap {
                destination: identifier(
                    json.destination
                        .as_deref()
                        .unwrap_or("minecraft:buried_treasure"),
                )?,
                decoration: identifier(json.decoration.as_deref().unwrap_or("minecraft:red_x"))?,
                zoom: json.zoom.unwrap_or(2),
                skip_existing_chunks: json.skip_existing_chunks.unwrap_or(true),
            },
            "set_name" => LootFunction::SetResolvedName {
                name: Box::new(decode_text_component(
                    json.name
                        .as_ref()
                        .ok_or_else(|| "set_name is missing name".to_owned())?,
                )?),
                target: match json.target.as_deref().unwrap_or("custom_name") {
                    "custom_name" => NameTarget::CustomName,
                    "item_name" => NameTarget::ItemName,
                    other => return Err(format!("unknown set_name target {other}")),
                },
            },
            "set_ominous_bottle_amplifier" => LootFunction::SetOminousBottleAmplifier {
                amplifier: json
                    .amplifier
                    .as_ref()
                    .map_or_else(|| Ok(NumberProvider::Constant(0.0)), number_provider)?,
            },
            "set_potion" => LootFunction::SetPotion {
                id: registry_identifier(
                    json.id.as_deref().unwrap_or("minecraft:water"),
                    &REGISTRY.potions,
                )?,
            },
            "set_stew_effect" => LootFunction::SetStewEffect {
                effects: Cow::Owned(
                    json.effects
                        .iter()
                        .flatten()
                        .map(|effect| {
                            Ok(StewEffect {
                                effect_type: registry_identifier(
                                    &effect.effect_type,
                                    &REGISTRY.mob_effects,
                                )?,
                                duration: number_provider(&effect.duration)?,
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                ),
            },
            "set_instrument" => LootFunction::SetInstrument {
                options: instrument_options(json.options.as_ref())?,
            },
            "set_enchantments" => LootFunction::SetEnchantments {
                enchantments: Cow::Owned(
                    json.enchantments
                        .iter()
                        .flatten()
                        .map(|(name, level)| {
                            Ok((
                                registry_identifier(name, &REGISTRY.enchantments)?,
                                number_provider(level)?,
                            ))
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                ),
                add: json.add,
            },
            "discard" => LootFunction::Discard,
            "filtered" => LootFunction::Filtered {
                item_filter: item_filter(
                    json.item_filter
                        .as_ref()
                        .ok_or_else(|| "filtered is missing item_filter".to_owned())?,
                )?,
                on_pass: json
                    .on_pass
                    .as_deref()
                    .map(|function| {
                        self.function(function)
                            .map(|f| FunctionNode::Owned(Box::new(f)))
                    })
                    .transpose()?,
                on_fail: json
                    .on_fail
                    .as_deref()
                    .map(|function| {
                        self.function(function)
                            .map(|f| FunctionNode::Owned(Box::new(f)))
                    })
                    .transpose()?,
            },
            _ => return Err(format!("unsupported loot function {kind}")),
        };
        Ok(ConditionalLootFunction {
            function,
            conditions: Cow::Owned(self.optional_condition(json.condition.as_ref())?),
        })
    }
}

fn number_provider(json: &NumberProviderJson) -> Result<NumberProvider, String> {
    match json {
        NumberProviderJson::Constant(value) => {
            Ok(NumberProvider::Constant(finite(*value, "number")?))
        }
        NumberProviderJson::Object {
            provider_type,
            value,
            min,
            max,
            n,
            p,
        } => match provider_type.as_str() {
            "minecraft:constant" => Ok(NumberProvider::Constant(finite(
                value.unwrap_or(1.0),
                "constant.value",
            )?)),
            "minecraft:uniform" => {
                let min = finite(min.unwrap_or(0.0), "uniform.min")?;
                let max = finite(max.unwrap_or(1.0), "uniform.max")?;
                if min > max {
                    return Err("uniform min exceeds max".to_owned());
                }
                Ok(NumberProvider::Uniform { min, max })
            }
            "minecraft:binomial" => {
                let n = math_round(finite(n.unwrap_or(1.0), "binomial.n")?);
                if n < 0 {
                    return Err("binomial n must be non-negative".to_owned());
                }
                Ok(NumberProvider::Binomial {
                    n,
                    p: probability(p.unwrap_or(0.5))?,
                })
            }
            _ => Err(format!("unsupported number provider {provider_type}")),
        },
    }
}

fn loot_type(raw: &str) -> Result<LootType, String> {
    match raw {
        "minecraft:block" => Ok(LootType::Block),
        "minecraft:entity" => Ok(LootType::Entity),
        "minecraft:chest" | "minecraft:empty" => Ok(LootType::Chest),
        "minecraft:fishing" => Ok(LootType::Fishing),
        "minecraft:gift" => Ok(LootType::Gift),
        "minecraft:archaeology" => Ok(LootType::Archaeology),
        "minecraft:vault" => Ok(LootType::Vault),
        "minecraft:shearing" => Ok(LootType::Shearing),
        "minecraft:equipment" => Ok(LootType::Equipment),
        "minecraft:selector" => Ok(LootType::Selector),
        "minecraft:entity_interact" => Ok(LootType::EntityInteract),
        "minecraft:block_interact" => Ok(LootType::BlockInteract),
        "minecraft:barter" => Ok(LootType::Barter),
        _ => Err(format!("unknown loot table type {raw}")),
    }
}

fn context_entity(raw: &str) -> Result<LootContextEntity, String> {
    match raw {
        "this" => Ok(LootContextEntity::This),
        "killer" | "attacker" => Ok(LootContextEntity::Killer),
        "direct_killer" | "direct_attacker" => Ok(LootContextEntity::DirectKiller),
        "killer_player" | "last_damage_player" => Ok(LootContextEntity::KillerPlayer),
        "interacting_entity" => Ok(LootContextEntity::Interacting),
        _ => Err(format!("unknown loot context entity {raw}")),
    }
}

fn copy_source(raw: Option<&str>) -> Result<CopySource, String> {
    match raw.unwrap_or("block_entity") {
        "block_entity" => Ok(CopySource::BlockEntity),
        "this" => Ok(CopySource::This),
        "attacker" => Ok(CopySource::Attacker),
        "direct_attacker" => Ok(CopySource::DirectAttacker),
        other => Err(format!("unknown copy source {other}")),
    }
}

fn tool_predicate(predicate: Option<&PredicateJson>) -> Result<ToolPredicate, String> {
    let Some(PredicateJson::Tool(predicate)) = predicate else {
        return if predicate.is_none() {
            Ok(ToolPredicate::Any)
        } else {
            Err("match_tool has a non-tool predicate".to_owned())
        };
    };
    slot_tool_predicate(predicate.items.as_deref(), predicate.predicates.as_ref())
}

fn slot_tool_predicate(
    items: Option<&str>,
    predicates: Option<&ToolPredicatesJson>,
) -> Result<ToolPredicate, String> {
    if let Some(raw) = items {
        return if let Some(tag) = raw.strip_prefix('#') {
            let tag = identifier(tag)?;
            if REGISTRY.items.get_tag(&tag).is_none() {
                return Err(format!("unknown tool item tag #{tag}"));
            }
            Ok(ToolPredicate::Tag(tag))
        } else {
            registry_identifier(raw, &REGISTRY.items).map(ToolPredicate::Item)
        };
    }
    if let Some(first) = predicates
        .and_then(|predicates| predicates.enchantments.as_ref())
        .and_then(|enchantments| enchantments.first())
        && let Some(enchantment) = &first.enchantments
    {
        return Ok(ToolPredicate::HasEnchantment {
            enchantment: registry_identifier(
                enchantment.trim_start_matches('#'),
                &REGISTRY.enchantments,
            )?,
            min_level: first
                .levels
                .as_ref()
                .and_then(|levels| levels.min)
                .unwrap_or(1),
        });
    }
    Ok(ToolPredicate::Any)
}

fn enchantment_options(
    options: Option<&EnchantmentOptionsJson>,
) -> Result<EnchantmentOptions, String> {
    match options {
        Some(EnchantmentOptionsJson::Tag(raw)) if raw.starts_with('#') => Ok(
            EnchantmentOptions::Tag(identifier(raw.trim_start_matches('#'))?),
        ),
        Some(EnchantmentOptionsJson::Tag(raw)) => Ok(EnchantmentOptions::List(Cow::Owned(vec![
            registry_identifier(raw, &REGISTRY.enchantments)?,
        ]))),
        Some(EnchantmentOptionsJson::List(raw)) => Ok(EnchantmentOptions::List(Cow::Owned(
            raw.iter()
                .map(|raw| registry_identifier(raw, &REGISTRY.enchantments))
                .collect::<Result<Vec<_>, _>>()?,
        ))),
        None => Ok(EnchantmentOptions::Tag(Identifier::vanilla_static(
            "on_random_loot",
        ))),
    }
}

fn instrument_options(
    options: Option<&EnchantmentOptionsJson>,
) -> Result<InstrumentOptions, String> {
    match options {
        Some(EnchantmentOptionsJson::Tag(raw)) if raw.starts_with('#') => Ok(
            InstrumentOptions::Tag(identifier(raw.trim_start_matches('#'))?),
        ),
        Some(EnchantmentOptionsJson::Tag(raw)) => Ok(InstrumentOptions::Direct(Cow::Owned(vec![
            REGISTRY
                .instruments
                .by_key(&identifier(raw)?)
                .ok_or_else(|| format!("unknown instrument {raw}"))?,
        ]))),
        Some(EnchantmentOptionsJson::List(raw)) => Ok(InstrumentOptions::Direct(Cow::Owned(
            raw.iter()
                .map(|raw| {
                    REGISTRY
                        .instruments
                        .by_key(&identifier(raw)?)
                        .ok_or_else(|| format!("unknown instrument {raw}"))
                })
                .collect::<Result<Vec<_>, _>>()?,
        ))),
        None => Err("set_instrument is missing options".to_owned()),
    }
}

fn limit_bounds(limit: Option<&LimitJson>) -> Result<(Option<i32>, Option<i32>), String> {
    let bounds = match limit {
        Some(LimitJson::Integer(value)) => (Some(*value), Some(*value)),
        Some(LimitJson::Object { min, max }) => (min.map(math_round), max.map(math_round)),
        None => (None, None),
    };
    if let (Some(min), Some(max)) = bounds
        && min > max
    {
        return Err("limit min exceeds max".to_owned());
    }
    Ok(bounds)
}

fn item_filter(json: &ItemFilterJson) -> Result<ItemPredicate, String> {
    if json.items.is_some() {
        return Err("filtered item_filter.items is not modeled".to_owned());
    }
    let (count_min, count_max) = limit_bounds(json.count.as_ref())?;
    let mut has_components = Vec::with_capacity(json.predicates.len());
    for (key, value) in &json.predicates {
        if !value.as_object().is_some_and(serde_json::Map::is_empty) {
            return Err(format!("unsupported item_filter predicate {key}: {value}"));
        }
        has_components.push(identifier(key)?);
    }
    has_components.sort();
    Ok(ItemPredicate {
        count_min,
        count_max,
        has_components: Cow::Owned(has_components),
    })
}

const fn empty_entity_predicate() -> EntityPredicate {
    EntityPredicate {
        entity_type: None,
        flags: None,
        equipment: None,
        sheep_color: None,
        sheep_sheared: None,
        chicken_variant: None,
    }
}

fn entity_predicate(json: &EntityPredicateJson) -> Result<EntityPredicate, String> {
    let flags = json.flags.as_ref().map(|flags| EntityFlags {
        is_on_fire: flags.is_on_fire,
        is_sneaking: flags.is_sneaking,
        is_sprinting: flags.is_sprinting,
        is_swimming: flags.is_swimming,
        is_baby: flags.is_baby,
    });
    let equipment = json
        .equipment
        .as_ref()
        .map(|equipment| {
            let slot = |slot: &Option<EquipmentSlotJson>| {
                slot.as_ref().map_or(Ok(None), |slot| {
                    slot_tool_predicate(slot.items.as_deref(), slot.predicates.as_ref()).map(Some)
                })
            };
            Ok::<EntityEquipment, String>(EntityEquipment {
                mainhand: slot(&equipment.mainhand)?,
                offhand: slot(&equipment.offhand)?,
                head: slot(&equipment.head)?,
                chest: slot(&equipment.chest)?,
                legs: slot(&equipment.legs)?,
                feet: slot(&equipment.feet)?,
            })
        })
        .transpose()?;
    Ok(EntityPredicate {
        entity_type: json
            .entity_type
            .as_deref()
            .map(|raw| identifier(raw.trim_start_matches('#')))
            .transpose()?,
        flags,
        equipment,
        sheep_color: json
            .components
            .as_ref()
            .and_then(|components| components.sheep_color.as_deref())
            .map(dye_color)
            .transpose()?,
        sheep_sheared: json
            .sheep_type_specific
            .as_ref()
            .and_then(|sheep| sheep.sheared),
        chicken_variant: json
            .components
            .as_ref()
            .and_then(|components| components.chicken_variant.as_deref())
            .map(identifier)
            .transpose()?,
    })
}

fn damage_source_predicate(
    json: &DamageSourcePredicateJson,
) -> Result<DamageSourcePredicate, String> {
    Ok(DamageSourcePredicate {
        tags: Cow::Owned(
            json.tags
                .iter()
                .flatten()
                .map(|tag| {
                    Ok(DamageTagPredicate {
                        id: identifier(&tag.id)?,
                        expected: tag.expected,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?,
        ),
        source_entity: json
            .source_entity
            .as_ref()
            .map(entity_predicate)
            .transpose()?,
        direct_entity: json
            .direct_entity
            .as_ref()
            .map(entity_predicate)
            .transpose()?,
        is_direct: json.is_direct,
    })
}

fn location_predicate(json: &LocationPredicateJson) -> Result<LocationPredicate, String> {
    Ok(LocationPredicate {
        block: json
            .block
            .as_ref()
            .map(|block| {
                let mut state = block
                    .state
                    .iter()
                    .flatten()
                    .map(|(name, value)| {
                        (
                            Cow::<str>::Owned(name.clone()),
                            Cow::<str>::Owned(value.clone()),
                        )
                    })
                    .collect::<Vec<_>>();
                state.sort_by(|left, right| left.0.cmp(&right.0));
                Ok::<BlockPredicate, String>(BlockPredicate {
                    blocks: block.blocks.as_deref().map(identifier).transpose()?,
                    state: Cow::Owned(state),
                })
            })
            .transpose()?,
    })
}

fn dye_color(raw: &str) -> Result<DyeColor, String> {
    match raw {
        "white" => Ok(DyeColor::White),
        "orange" => Ok(DyeColor::Orange),
        "magenta" => Ok(DyeColor::Magenta),
        "light_blue" => Ok(DyeColor::LightBlue),
        "yellow" => Ok(DyeColor::Yellow),
        "lime" => Ok(DyeColor::Lime),
        "pink" => Ok(DyeColor::Pink),
        "gray" => Ok(DyeColor::Gray),
        "light_gray" => Ok(DyeColor::LightGray),
        "cyan" => Ok(DyeColor::Cyan),
        "purple" => Ok(DyeColor::Purple),
        "blue" => Ok(DyeColor::Blue),
        "brown" => Ok(DyeColor::Brown),
        "green" => Ok(DyeColor::Green),
        "red" => Ok(DyeColor::Red),
        "black" => Ok(DyeColor::Black),
        _ => Err(format!("unknown dye color {raw}")),
    }
}

fn registry_identifier<T: 'static>(
    raw: &str,
    registry: &impl RegistryExt<Entry = T>,
) -> Result<Identifier, String> {
    let key = identifier(raw)?;
    registry
        .by_key(&key)
        .map(|_| key.clone())
        .ok_or_else(|| format!("unknown registry entry {key}"))
}

fn finite(value: f32, name: &str) -> Result<f32, String> {
    value
        .is_finite()
        .then_some(value)
        .ok_or_else(|| format!("{name} must be finite"))
}

fn probability(value: f32) -> Result<f32, String> {
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(format!("probability {value} is outside 0..=1"))
    }
}

fn math_round(value: f32) -> i32 {
    (f64::from(value) + 0.5).floor() as i32
}

fn validate_acyclic(registry: &LootTableRegistry) -> Result<(), String> {
    fn visit_entry(entry: &LootEntry, edges: &mut Vec<Identifier>) {
        match entry {
            LootEntry::LootTableRef { name, .. } | LootEntry::IndexedLootTableRef { name, .. } => {
                edges.push(name.clone());
            }
            LootEntry::InlineLootTable { pools, .. } => {
                for pool in pools.iter() {
                    for entry in pool.entries.iter() {
                        visit_entry(entry, edges);
                    }
                }
            }
            LootEntry::Alternatives { children, .. }
            | LootEntry::Group { children, .. }
            | LootEntry::Sequence { children, .. } => {
                for child in children.iter() {
                    visit_entry(child, edges);
                }
            }
            _ => {}
        }
    }

    fn visit(
        key: &Identifier,
        registry: &LootTableRegistry,
        active: &mut BTreeSet<Identifier>,
        done: &mut FxHashSet<Identifier>,
        depth: usize,
    ) -> Result<(), String> {
        if done.contains(key) {
            return Ok(());
        }
        if depth > 256 || !active.insert(key.clone()) {
            return Err(format!("cyclic loot table reference involving {key}"));
        }
        if let Some(table) = registry.by_key(key) {
            let mut edges = Vec::new();
            for pool in table.pools.iter() {
                for entry in pool.entries.iter() {
                    visit_entry(entry, &mut edges);
                }
            }
            for edge in edges {
                visit(&edge, registry, active, done, depth + 1)?;
            }
        }
        active.remove(key);
        done.insert(key.clone());
        Ok(())
    }

    let mut done = FxHashSet::default();
    for key in registry.overlay.keys() {
        visit(key, registry, &mut BTreeSet::new(), &mut done, 0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::loot_table::LootContext;
    use rand::SeedableRng as _;
    use serde_json::json;

    use super::*;
    use crate::init_vanilla_registry;

    #[test]
    fn runtime_table_resolves_items_and_drops_without_leaking() {
        init_vanilla_registry();
        let key = Identifier::new_static("test", "chest");
        let source = json!({
            "type": "minecraft:chest",
            "pools": [{
                "rolls": 1,
                "entries": [{
                    "type": "minecraft:item",
                    "name": "minecraft:diamond",
                    "modifier": {"type": "minecraft:set_count", "count": 3}
                }]
            }]
        })
        .to_string();
        let registry = load_data_pack_loot_tables(
            &REGISTRY.loot_tables,
            &BTreeMap::from([(key.clone(), source)]),
            &BTreeMap::new(),
            |tag| REGISTRY.items.get_tag(tag),
        )
        .expect("valid loot table");
        let handle = registry.handle_by_key(&key).expect("table inserted");
        let LootTableHandle::Shared(table) = &handle else {
            panic!("runtime table must be shared");
        };
        let weak = Arc::downgrade(table);
        let registry = Arc::new(registry);
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        let drops = handle.get_random_items(
            &mut LootContext::new(&mut rng).with_loot_tables(Arc::clone(&registry)),
        );
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].count(), 3);
        drop(drops);
        drop(handle);
        drop(registry);
        assert!(weak.upgrade().is_none());
    }
}
