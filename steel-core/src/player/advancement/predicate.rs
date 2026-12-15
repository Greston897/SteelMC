//! Predicate evaluation for advancement criteria.
//!
//! Vanilla parses each criterion's `conditions` object into a typed predicate
//! and only fires when it matches. Steel stores the raw JSON verbatim (see
//! [`steel_registry::advancement::criterion::SimpleCriterion`]), so this module
//! evaluates the subset of the predicate language that the vanilla advancement
//! data actually uses.
//!
//! An empty condition object (`{}`) matches an event that actually fired.
//! Unknown or malformed predicate fields fail closed: silently ignoring an
//! unsupported constraint could irreversibly grant an advancement the player
//! did not earn.

use std::{borrow::Cow, cmp::Ordering};

use glam::DVec3;
use serde_json::Value;
use steel_registry::{
    MobEffectInstance, REGISTRY, RegistryExt, TaggedRegistryExt, data_components::PotionContents,
    item_predicate::ItemPredicate, item_stack::ItemStack, potion::PotionRef,
};
use steel_utils::{BlockPos, BlockStateId, Identifier, nbt::json_to_nbt};

use crate::command::execution::registered_item_stack_matches;
use crate::world::World;

/// What happened, described in the terms the vanilla predicates use.
///
/// A trigger fires one of these; the matcher compares it against the criterion's
/// stored JSON. Keeping one struct instead of a type per trigger means a new
/// trigger can be wired up without touching the matcher.
#[derive(Clone, Debug, Default)]
pub struct TriggerContext {
    /// Item involved (placed block, destroyed block's item, consumed item, …).
    pub item: Option<Identifier>,
    /// The full event stack, when available, including count and components.
    pub item_stack: Option<ItemStack>,
    /// Inventory snapshot for inventory-changed criteria, including empty slots.
    pub inventory: Option<Vec<ItemStack>>,
    /// Potion component taken from a brewing-stand bottle slot.
    pub potion_contents: Option<PotionContents>,
    /// Block involved, when the predicate distinguishes it from the item.
    pub block: Option<Identifier>,
    /// Exact block state involved in a block criterion.
    pub block_state: Option<BlockStateId>,
    /// Entity type involved, as a `minecraft:` identifier.
    pub entity_type: Option<Identifier>,
    /// Block position, for `location` and distance predicates.
    pub position: Option<(f64, f64, f64)>,
    /// Whether the player was sneaking, for the `player` sub-predicate.
    pub player_sneaking: Option<bool>,
    /// Whether the item was the main hand, for `item`/`tool` predicates.
    pub main_hand: Option<bool>,
    /// Dimension the player left, for `changed_dimension`.
    pub from_dimension: Option<Identifier>,
    /// Dimension the player entered, for `changed_dimension`.
    pub to_dimension: Option<Identifier>,
    /// Distance traveled, for legacy distance-trigger contexts.
    pub distance: Option<f64>,
    /// Start and end positions for the Nether travel distance predicate.
    pub nether_route: Option<(DVec3, DVec3)>,
    /// Duration in ticks, for `levitation`.
    pub duration: Option<i32>,
    /// Recipe key, for `recipe_unlocked`.
    pub recipe: Option<Identifier>,
    /// Number of occupants remaining after a nest is destroyed.
    pub bees_inside: Option<i32>,
    /// Pyramid level of a constructed beacon, for `construct_beacon`.
    pub dimension_level: Option<i32>,
}

impl TriggerContext {
    /// A context that only carries an item identifier.
    #[must_use]
    pub fn item(item: &Identifier) -> Self {
        Self {
            item: Some(item.clone()),
            ..Self::default()
        }
    }

    /// A context for a block event, carrying both the block and its item form.
    #[must_use]
    pub fn block(block: &Identifier, item: Option<&Identifier>) -> Self {
        Self {
            block: Some(block.clone()),
            item: item.cloned(),
            ..Self::default()
        }
    }

    /// Adds the exact state for block property predicates.
    #[must_use]
    pub const fn with_block_state(mut self, state: BlockStateId) -> Self {
        self.block_state = Some(state);
        self
    }

    /// A context for an entity event, carrying the entity type.
    ///
    /// `player_killed_entity`, `tame_animal` and `villager_trade` all key their
    /// predicates on the entity type, so one constructor serves them.
    #[must_use]
    pub fn entity(entity_type: &Identifier) -> Self {
        Self {
            entity_type: Some(entity_type.clone()),
            ..Self::default()
        }
    }

    /// Adds the entity type to an existing context.
    ///
    /// Triggers that key on both an item and an entity (`killed_by_crossbow`
    /// carries the weapon and the victim) need both halves at once.
    #[must_use]
    pub fn with_entity_type(mut self, entity_type: &Identifier) -> Self {
        self.entity_type = Some(entity_type.clone());
        self
    }

    /// Captures a block event's current state and vanilla block-center origin.
    #[must_use]
    pub fn block_at(world: &World, pos: BlockPos) -> Self {
        let state = world.get_block_state(pos);
        let block = REGISTRY
            .blocks
            .by_state_id(state)
            .map(|block| block.key.clone());
        let (x, y, z) = pos.get_center();
        Self {
            block,
            block_state: Some(state),
            position: Some((x, y, z)),
            ..Self::default()
        }
    }

    /// Adds the potion component involved in `brewed_potion`.
    #[must_use]
    pub fn with_potion_contents(mut self, contents: &PotionContents) -> Self {
        self.potion_contents = Some(contents.clone());
        self
    }

    /// A context for `recipe_unlocked`.
    #[must_use]
    pub fn recipe(recipe: &Identifier) -> Self {
        Self {
            recipe: Some(recipe.clone()),
            ..Self::default()
        }
    }

    /// Adds the held item to an existing context.
    #[must_use]
    pub fn with_item(mut self, item: &Identifier) -> Self {
        self.item = Some(item.clone());
        self.item_stack = None;
        self
    }

    /// Adds the actual stack for count and component predicates.
    #[must_use]
    pub fn with_item_stack(mut self, stack: &ItemStack) -> Self {
        self.item = (!stack.is_empty()).then(|| stack.item().key.clone());
        self.item_stack = Some(stack.clone());
        self
    }

    /// A context for `changed_dimension`, carrying both dimension keys.
    ///
    /// Vanilla `ChangeDimensionTrigger.TriggerInstance` matches on `from`/`to`,
    /// usually to tell the Nether apart from the End.
    #[must_use]
    pub fn dimension(from: &Identifier, to: &Identifier) -> Self {
        Self {
            from_dimension: Some(from.clone()),
            to_dimension: Some(to.clone()),
            ..Self::default()
        }
    }

    /// A context for Nether travel, measured between positions in the Overworld.
    #[must_use]
    pub fn nether_route(start: DVec3, end: DVec3) -> Self {
        Self {
            nether_route: Some((start, end)),
            ..Self::default()
        }
    }

    /// A context for legacy scalar distance events.
    #[must_use]
    pub fn nether_travel(distance_traveled: f64) -> Self {
        Self {
            distance: Some(distance_traveled),
            ..Self::default()
        }
    }

    /// A context for a position-only trigger such as `location`.
    #[must_use]
    pub fn at(world: &World, pos: DVec3) -> Self {
        let _ = world;
        Self {
            position: Some((pos.x, pos.y, pos.z)),
            ..Self::default()
        }
    }
}

/// A criterion instance already decoded during resource preparation.
/// `str` support exists only for unit fixtures; production passes `Value`.
pub trait CriterionInstance {
    /// Borrows the predecoded value, or decodes a test-only string fixture.
    fn decoded(&self) -> Option<Cow<'_, Value>>;
}

impl CriterionInstance for Value {
    fn decoded(&self) -> Option<Cow<'_, Value>> {
        Some(Cow::Borrowed(self))
    }
}

impl<T: CriterionInstance + ?Sized> CriterionInstance for &T {
    fn decoded(&self) -> Option<Cow<'_, Value>> {
        (*self).decoded()
    }
}

#[cfg(test)]
impl CriterionInstance for str {
    fn decoded(&self) -> Option<Cow<'_, Value>> {
        serde_json::from_str(self).ok().map(Cow::Owned)
    }
}

#[cfg(test)]
impl CriterionInstance for String {
    fn decoded(&self) -> Option<Cow<'_, Value>> {
        self.as_str().decoded()
    }
}

/// Matches a player-only trigger without a player predicate.
#[must_use]
pub fn matches_unconditional_player_trigger(instance: impl CriterionInstance) -> bool {
    let Some(value) = instance.decoded() else {
        return false;
    };
    value
        .get("conditions")
        .unwrap_or(&value)
        .as_object()
        .is_some_and(serde_json::Map::is_empty)
}

/// Matches dimension keys, rejecting player predicates until their loot context is supported.
#[must_use]
pub fn matches_changed_dimension(
    instance: impl CriterionInstance,
    context: &TriggerContext,
) -> bool {
    let (Some(from), Some(to)) = (&context.from_dimension, &context.to_dimension) else {
        return false;
    };
    let Some(value) = instance.decoded() else {
        return false;
    };
    let Some(conditions) = value.get("conditions").unwrap_or(&value).as_object() else {
        return false;
    };
    if conditions.keys().any(|key| key != "from" && key != "to") {
        return false;
    }
    [("from", from), ("to", to)]
        .into_iter()
        .all(|(key, actual)| {
            conditions.get(key).is_none_or(|expected| {
                expected
                    .as_str()
                    .and_then(|id| id.parse::<Identifier>().ok())
                    .is_some_and(|id| id == *actual)
            })
        })
}

/// Matches Nether travel distance and start-position coordinate conditions.
/// Player and other location predicates remain unsupported and fail closed.
#[must_use]
pub fn matches_nether_route(instance: impl CriterionInstance, context: &TriggerContext) -> bool {
    let Some((start, end)) = context.nether_route else {
        return false;
    };
    let Some(value) = instance.decoded() else {
        return false;
    };
    let Some(conditions) = value.get("conditions").unwrap_or(&value).as_object() else {
        return false;
    };
    if conditions
        .keys()
        .any(|key| key != "distance" && key != "start_position")
    {
        return false;
    }
    if let Some(location) = conditions.get("start_position") {
        let Some(location) = location.as_object() else {
            return false;
        };
        if location.keys().any(|key| key != "position") {
            return false;
        }
        if let Some(position) = location.get("position") {
            let Some(bounds) = position.as_object() else {
                return false;
            };
            if bounds
                .keys()
                .any(|axis| !matches!(axis.as_str(), "x" | "y" | "z"))
                || [("x", start.x), ("y", start.y), ("z", start.z)]
                    .into_iter()
                    .any(|(axis, value)| {
                        bounds
                            .get(axis)
                            .is_some_and(|range| !matches_distance_bounds(range, value, false))
                    })
            {
                return false;
            }
        }
    }
    let Some(distance) = conditions.get("distance") else {
        return true;
    };
    let Some(fields) = distance.as_object() else {
        return false;
    };
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "x" | "y" | "z" | "horizontal" | "absolute"))
    {
        return false;
    }
    // Vanilla casts each coordinate delta to float before evaluating distances.
    let x = (start.x - end.x) as f32;
    let y = (start.y - end.y) as f32;
    let z = (start.z - end.z) as f32;
    [
        ("x", f64::from(x.abs()), false),
        ("y", f64::from(y.abs()), false),
        ("z", f64::from(z.abs()), false),
        ("horizontal", f64::from(x * x + z * z), true),
        ("absolute", f64::from(x * x + y * y + z * z), true),
    ]
    .into_iter()
    .all(|(key, value, squared)| {
        fields
            .get(key)
            .is_none_or(|range| matches_distance_bounds(range, value, squared))
    })
}

fn matches_distance_bounds(range: &Value, value: f64, squared: bool) -> bool {
    let parse = |number: &Value| number.as_f64().filter(|value| value.is_finite());
    let (min, max) = if let Some(number) = parse(range) {
        (Some(number), Some(number))
    } else if let Some(bounds) = range.as_object() {
        if bounds.keys().any(|key| key != "min" && key != "max") {
            return false;
        }
        let min = match bounds.get("min") {
            Some(value) => match parse(value) {
                Some(value) => Some(value),
                None => return false,
            },
            None => None,
        };
        let max = match bounds.get("max") {
            Some(value) => match parse(value) {
                Some(value) => Some(value),
                None => return false,
            },
            None => None,
        };
        (min, max)
    } else {
        return false;
    };
    if min.zip(max).is_some_and(|(min, max)| min > max) {
        return false;
    }
    let transform = |bound: f64| if squared { bound * bound } else { bound };
    min.is_none_or(|min| value >= transform(min)) && max.is_none_or(|max| value <= transform(max))
}

/// Conservative matcher for block-use and block-placement location triggers.
/// Player loot predicates and named condition references are not yet supported;
/// do not award irreversible progress when their result is unknown.
#[must_use]
pub fn matches_block_location(instance: impl CriterionInstance, context: &TriggerContext) -> bool {
    let Some(value) = instance.decoded() else {
        return false;
    };
    let Some(conditions) = value.get("conditions").unwrap_or(&value).as_object() else {
        return false;
    };
    if conditions.keys().any(|key| key != "location") {
        return false;
    }
    conditions
        .get("location")
        .is_none_or(|location| matches_location_loot_condition(location, context, 0) == Some(true))
}

/// Conservative matcher for triggers whose only event-specific field is `item`.
/// Player loot predicates remain unsupported and cannot grant progress.
#[must_use]
pub fn matches_used_item(instance: impl CriterionInstance, context: &TriggerContext) -> bool {
    let Some(value) = instance.decoded() else {
        return false;
    };
    let Some(conditions) = value.get("conditions").unwrap_or(&value).as_object() else {
        return false;
    };
    if conditions.keys().any(|key| key != "item") || context.item_stack.is_none() {
        return false;
    }
    conditions.get("item").is_none_or(|item| {
        let Some(fields) = item.as_object() else {
            return false;
        };
        // Nested component codecs are not yet fully strict; limit irreversible
        // grants to holder sets and well-formed integer count bounds for now.
        if fields.keys().any(|key| key != "items" && key != "count") {
            return false;
        }
        if let Some(count) = fields.get("count") {
            let valid_integer = |v: &Value| v.as_i64().is_some_and(|n| i32::try_from(n).is_ok());
            let valid = valid_integer(count)
                || count.as_object().is_some_and(|bounds| {
                    bounds
                        .iter()
                        .all(|(key, value)| (key == "min" || key == "max") && valid_integer(value))
                });
            if !valid {
                return false;
            }
        }
        matches_item_predicate(item, context)
    })
}

/// Matches `minecraft:brewed_potion` against the taken bottle's potion component.
///
/// Vanilla's `player` loot condition is still unsupported and therefore fails
/// closed. Both halves of 26.3 `PotionsPredicate` are supported: `potions`
/// holder sets and `effects` collection predicates.
#[must_use]
pub fn matches_brewed_potion(instance: impl CriterionInstance, context: &TriggerContext) -> bool {
    let Some(contents) = &context.potion_contents else {
        return false;
    };
    let Some(value) = instance.decoded() else {
        return false;
    };
    let Some(conditions) = value.get("conditions").unwrap_or(&value).as_object() else {
        return false;
    };
    if conditions
        .keys()
        .any(|key| key != "player" && key != "potion")
        || conditions.contains_key("player")
    {
        return false;
    }
    conditions
        .get("potion")
        .is_none_or(|potion| matches_potions_predicate(potion, contents))
}

fn matches_potions_predicate(expected: &Value, contents: &PotionContents) -> bool {
    let Some(fields) = expected.as_object() else {
        return false;
    };
    if fields
        .keys()
        .any(|key| key != "potions" && key != "effects")
    {
        return false;
    }
    if let Some(holders) = fields.get("potions") {
        let Some(actual) = contents.potion().map(|holder| holder.value()) else {
            return false;
        };
        if !matches_potion_holders(holders, actual) {
            return false;
        }
    }
    fields
        .get("effects")
        .is_none_or(|effects| matches_effect_collection(effects, &contents.all_effects()))
}

fn matches_potion_holders(expected: &Value, actual: PotionRef) -> bool {
    let matches_key = |key: &str| {
        key.parse::<Identifier>()
            .is_ok_and(|id| actual.key == id && REGISTRY.potions.by_key(&id).is_some())
    };
    match expected {
        Value::String(holder) => {
            if let Some(tag) = holder.strip_prefix('#') {
                tag.parse::<Identifier>()
                    .is_ok_and(|tag| actual.has_tag(&tag))
            } else {
                matches_key(holder)
            }
        }
        Value::Array(holders) => {
            !holders.is_empty()
                && holders.iter().all(|holder| {
                    holder
                        .as_str()
                        .is_some_and(|holder| !holder.starts_with('#'))
                })
                && holders
                    .iter()
                    .any(|holder| holder.as_str().is_some_and(matches_key))
        }
        _ => false,
    }
}

fn matches_effect_collection(expected: &Value, effects: &[MobEffectInstance]) -> bool {
    let Some(fields) = expected.as_object() else {
        return false;
    };
    if fields
        .keys()
        .any(|key| key != "contains" && key != "count" && key != "size")
    {
        return false;
    }
    if let Some(size) = fields.get("size")
        && !matches_int_bounds(size, effects.len() as i32)
    {
        return false;
    }
    if let Some(contains) = fields.get("contains") {
        let Some(required) = contains.as_array() else {
            return false;
        };
        // CollectionContentsPredicate.Multiple removes every predicate matched
        // by each element, so one effect may satisfy several required entries.
        let mut unmatched: Vec<&Value> = required.iter().collect();
        for effect in effects {
            unmatched.retain(|predicate| !matches_effect_predicate(predicate, effect));
        }
        if !unmatched.is_empty() {
            return false;
        }
    }
    fields.get("count").is_none_or(|counts| {
        let Some(entries) = counts.as_array() else {
            return false;
        };
        entries.iter().all(|entry| {
            let Some(entry) = entry.as_object() else {
                return false;
            };
            if entry.len() != 2 {
                return false;
            }
            let (Some(test), Some(bounds)) = (entry.get("test"), entry.get("count")) else {
                return false;
            };
            let count = effects
                .iter()
                .filter(|effect| matches_effect_predicate(test, effect))
                .count() as i32;
            matches_int_bounds(bounds, count)
        })
    })
}

fn matches_effect_predicate(expected: &Value, effect: &MobEffectInstance) -> bool {
    let Some(entries) = expected.as_object() else {
        return false;
    };
    entries.iter().any(|(key, predicate)| {
        key.parse::<Identifier>().is_ok_and(|id| {
            effect.effect().key == id
                && REGISTRY.mob_effects.by_key(&id).is_some()
                && matches_effect_instance(predicate, effect)
        })
    })
}

fn matches_effect_instance(expected: &Value, effect: &MobEffectInstance) -> bool {
    let Some(fields) = expected.as_object() else {
        return false;
    };
    if fields
        .keys()
        .any(|key| key != "amplifier" && key != "duration" && key != "ambient" && key != "visible")
    {
        return false;
    }
    fields
        .get("amplifier")
        .is_none_or(|bounds| matches_int_bounds(bounds, effect.amplifier()))
        && fields
            .get("duration")
            .is_none_or(|bounds| matches_int_bounds(bounds, effect.duration()))
        && fields
            .get("ambient")
            .is_none_or(|value| value.as_bool() == Some(effect.ambient()))
        && fields
            .get("visible")
            .is_none_or(|value| value.as_bool() == Some(effect.show_particles()))
}

fn matches_int_bounds(expected: &Value, value: i32) -> bool {
    let valid = |bound: &Value| {
        bound
            .as_i64()
            .is_some_and(|bound| i32::try_from(bound).is_ok())
    };
    match expected {
        Value::Number(_) if valid(expected) => expected.as_i64() == Some(i64::from(value)),
        Value::Object(bounds)
            if bounds
                .iter()
                .all(|(key, bound)| (key == "min" || key == "max") && valid(bound)) =>
        {
            let min = bounds
                .get("min")
                .and_then(Value::as_i64)
                .is_none_or(|min| i64::from(value) >= min);
            let max = bounds
                .get("max")
                .and_then(Value::as_i64)
                .is_none_or(|max| i64::from(value) <= max);
            min && max
        }
        _ => false,
    }
}

/// Returns whether `criterion_instance` accepts `context`.
///
/// `instance` was decoded while the resource generation was prepared; an empty
/// object matches everything.
#[must_use]
pub fn matches(instance: impl CriterionInstance, context: &TriggerContext) -> bool {
    let Some(value) = instance.decoded() else {
        return false;
    };
    if value.as_object().is_some_and(serde_json::Map::is_empty) {
        return true;
    }
    // Vanilla wraps every trigger's conditions in a `conditions` key for the
    // typed instances but generated data may already be the inner object.
    let conditions = value.get("conditions").unwrap_or(&value);
    let Value::Object(conditions) = conditions else {
        return false;
    };

    for (key, expected) in conditions {
        if !matches_key(key, expected, context) {
            return false;
        }
    }
    true
}

/// Evaluates one predicate key.
fn matches_key(key: &str, expected: &Value, context: &TriggerContext) -> bool {
    match key {
        // Block/item identity, used by `placed_block`, `destroyed_block`,
        // `consume_item`, `using_item`, `item_used_on_block` and friends.
        "item" => matches_item_predicate(expected, context),
        "items" => matches_inventory_items(expected, context),
        "slots" => matches_inventory_slots(expected, context.inventory.as_deref()),
        "block" => matches_id_predicate(expected, context.block.as_ref()),
        // Enter-block, slide-down-block and bee-nest triggers use a holder set.
        "blocks" => context
            .block
            .as_ref()
            .is_some_and(|block| contains_holder_set(expected, block, || &REGISTRY.blocks)),
        "state" => context
            .block_state
            .is_some_and(|state| matches_block_state(expected, state)),
        "entity" | "entity_type" => matches_entity_predicate(expected, context),
        // `location` and distance checks.
        "location" => {
            if expected.get("type").is_some() || expected.get("condition").is_some() {
                matches_location_loot_condition(expected, context, 0) == Some(true)
            } else {
                matches_location(expected, context.position)
            }
        }
        // `player` sub-predicate: Steel models sneaking, the only flag the
        // vanilla advancement data in 26.3 relies on for these triggers.
        "player" => matches_player(expected, context.player_sneaking),
        // `changed_dimension`: `{"from": "minecraft:overworld", "to": "minecraft:the_nether"}`.
        "from" => matches_dimension(expected, context.from_dimension.as_ref()),
        "to" => matches_dimension(expected, context.to_dimension.as_ref()),
        // `nether_travel` and `levitation` measure how far the player moved.
        "distance" => matches_distance(expected, context.distance),
        "num_bees_inside" => context
            .bees_inside
            .is_some_and(|count| matches_number_range(expected, f64::from(count))),
        // `construct_beacon` reports the pyramid level that was built.
        "level" => context
            .dimension_level
            .is_some_and(|level| matches_number_range(expected, f64::from(level))),
        // `recipe_unlocked` names the recipe the player just learned.
        "recipe" => context
            .recipe
            .as_ref()
            .is_some_and(|recipe| contains_id(expected, recipe)),
        // `levitation` also carries how long the effect has been running.
        "duration" => context
            .duration
            .is_some_and(|duration| matches_number_range(expected, f64::from(duration))),
        // A trigger constraint Steel cannot evaluate must never grant progress.
        _ => false,
    }
}

/// Matches vanilla's exact and inclusive ranged state property predicates.
fn matches_block_state(expected: &Value, state: BlockStateId) -> bool {
    let Some(predicates) = expected.as_object() else {
        return false;
    };
    let Some(block) = REGISTRY.blocks.by_state_id(state) else {
        return false;
    };
    predicates.iter().all(|(name, expected)| {
        let Some(property) = block
            .properties
            .iter()
            .find(|property| property.get_name() == name.as_str())
        else {
            return false;
        };
        let Some(actual) = REGISTRY.blocks.get_property_str(state, name) else {
            return false;
        };
        if let Some(exact) = expected.as_str() {
            return property.compare_value_names(actual, exact) == Some(Ordering::Equal);
        }
        let Some(range) = expected.as_object() else {
            return false;
        };
        range.get("min").is_none_or(|min| {
            min.as_str()
                .and_then(|min| property.compare_value_names(actual, min))
                .is_some_and(|order| order != Ordering::Less)
        }) && range.get("max").is_none_or(|max| {
            max.as_str()
                .and_then(|max| property.compare_value_names(actual, max))
                .is_some_and(|order| order != Ordering::Greater)
        })
    })
}

/// Vanilla dimension predicate: a plain key or `{"dimension": "..."}`.
fn matches_dimension(expected: &Value, actual: Option<&Identifier>) -> bool {
    let Some(actual) = actual else {
        return is_unconstrained(expected);
    };
    match expected {
        Value::String(value) => id_matches(value, actual),
        Value::Object(map) => map
            .get("dimension")
            .is_none_or(|value| contains_id(value, actual)),
        _ => true,
    }
}

/// Vanilla `DistancePredicate`: bare number, `{"min": ..}`, or the full
/// `horizontal`/`x`/`y`/`z`/`absolute` breakdown.
///
/// Only the `absolute` (and bare) form is modelled, which is what the vanilla
/// `nether_travel` advancement uses.
fn matches_distance(expected: &Value, distance: Option<f64>) -> bool {
    let Some(distance) = distance else {
        return true;
    };
    match expected {
        Value::Number(_) => matches_number_range(expected, distance),
        Value::Object(map) => {
            if map.is_empty() {
                return true;
            }
            map.get("absolute")
                .or_else(|| map.get("horizontal"))
                .is_none_or(|range| matches_number_range(range, distance))
        }
        _ => true,
    }
}

/// Vanilla item identity, count and registered component matchers.
fn matches_item_predicate(expected: &Value, context: &TriggerContext) -> bool {
    matches_item_view(expected, context.item.as_ref(), context.item_stack.as_ref())
}

fn matches_item_view(
    expected: &Value,
    item: Option<&Identifier>,
    stack: Option<&ItemStack>,
) -> bool {
    let Some(map) = expected.as_object() else {
        return false;
    };
    if map.keys().any(|key| {
        !matches!(
            key.as_str(),
            "items" | "count" | "components" | "predicates"
        )
    }) {
        return false;
    }
    if let Some(items) = map.get("items")
        && !item.is_some_and(|item| contains_holder_set(items, item, || &REGISTRY.items))
    {
        return false;
    }
    if !map.contains_key("count")
        && !map.contains_key("components")
        && !map.contains_key("predicates")
    {
        return item.is_some() || is_unconstrained(expected);
    }
    let Some(stack) = stack else {
        return false;
    };
    // The shared command matcher implements the registered typed component
    // predicates. Identity is already checked above, so decode the remaining
    // fields without re-resolving holder sets.
    let mut fields = map.clone();
    fields.remove("items");
    let Ok(tag) = json_to_nbt(&Value::Object(fields)) else {
        return false;
    };
    ItemPredicate::from_owned_nbt(&tag)
        .is_some_and(|predicate| registered_item_stack_matches(&predicate, stack))
}

/// Inventory predicates use the changed stack for a single condition; when
/// there are several, every predicate must match at least one occupied slot.
fn matches_inventory_items(expected: &Value, context: &TriggerContext) -> bool {
    let Some(predicates) = expected.as_array() else {
        return false;
    };
    if predicates.is_empty() {
        return true;
    }
    if predicates.len() == 1 {
        return context.item_stack.as_ref().is_some_and(|stack| {
            !stack.is_empty()
                && matches_item_view(&predicates[0], Some(&stack.item().key), Some(stack))
        });
    }
    context.inventory.as_ref().is_some_and(|inventory| {
        predicates.iter().all(|predicate| {
            inventory.iter().any(|stack| {
                !stack.is_empty()
                    && matches_item_view(predicate, Some(&stack.item().key), Some(stack))
            })
        })
    })
}

fn matches_inventory_slots(expected: &Value, inventory: Option<&[ItemStack]>) -> bool {
    let Some(bounds) = expected.as_object() else {
        return false;
    };
    if bounds.is_empty() {
        return true;
    }
    let Some(inventory) = inventory else {
        return false;
    };
    let occupied = inventory.iter().filter(|stack| !stack.is_empty()).count();
    let full = inventory
        .iter()
        .filter(|stack| !stack.is_empty() && stack.count() >= stack.max_stack_size())
        .count();
    let empty = inventory.len() - occupied;
    [("occupied", occupied), ("full", full), ("empty", empty)]
        .into_iter()
        .all(|(key, count)| {
            bounds.get(key).is_none_or(|range| {
                i32::try_from(count)
                    .is_ok_and(|count| matches_number_range(range, f64::from(count)))
            })
        })
}

/// Vanilla block predicate: `{"blocks": "minecraft:stone"}` or a plain string.
fn matches_id_predicate(expected: &Value, id: Option<&Identifier>) -> bool {
    let Some(id) = id else {
        return false;
    };
    match expected {
        Value::Object(map) => map
            .get("blocks")
            .is_none_or(|blocks| contains_holder_set(blocks, id, || &REGISTRY.blocks)),
        Value::String(value) => id_matches(value, id),
        _ => false,
    }
}

/// Vanilla entity predicate: `{"type": "minecraft:pig"}`.
fn matches_entity_predicate(expected: &Value, context: &TriggerContext) -> bool {
    let Some(entity) = context.entity_type.as_ref() else {
        return false;
    };
    match expected {
        Value::Object(map) => map
            .get("type")
            .is_none_or(|value| contains_holder_set(value, entity, || &REGISTRY.entity_types)),
        Value::String(value) => id_matches(value, entity),
        _ => false,
    }
}

/// Vanilla `LocationPredicate`: `position`, `biome`, `dimension`, `smokey`, …
///
/// Only `position` is modelled; anything else is ignored.
fn matches_location(expected: &Value, position: Option<(f64, f64, f64)>) -> bool {
    let Value::Object(map) = expected else {
        return false;
    };
    if map.keys().any(|key| key != "position") {
        return false;
    }
    let Some(position_value) = map.get("position") else {
        return true;
    };
    let Some((x, y, z)) = position else {
        return false;
    };
    let Some(bounds) = position_value.as_object() else {
        return false;
    };
    if bounds
        .keys()
        .any(|axis| !matches!(axis.as_str(), "x" | "y" | "z"))
    {
        return false;
    }
    for (axis, value) in [("x", x), ("y", y), ("z", z)] {
        if let Some(range) = bounds.get(axis)
            && !matches_number_range(range, value)
        {
            return false;
        }
    }
    true
}

/// Evaluates the supported location-loot conditions with the captured event data.
/// `None` means unsupported or unavailable context; keeping it distinct from
/// false prevents an inverted unknown predicate from granting an advancement.
fn matches_location_loot_condition(
    expected: &Value,
    context: &TriggerContext,
    depth: usize,
) -> Option<bool> {
    if depth >= 64 {
        return None;
    }
    let map = expected.as_object()?;
    let name = map.get("type").or_else(|| map.get("condition"))?.as_str()?;
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    match name {
        "all_of" | "any_of" => {
            let terms = map.get("terms")?.as_array()?;
            let mut unknown = false;
            for term in terms {
                match matches_location_loot_condition(term, context, depth + 1) {
                    Some(value) if value == (name == "any_of") => return Some(value),
                    Some(_) => {}
                    None => unknown = true,
                }
            }
            if unknown {
                None
            } else {
                Some(name == "all_of")
            }
        }
        "inverted" => matches_location_loot_condition(map.get("term")?, context, depth + 1)
            .map(|result| !result),
        "match_tool" => {
            let stack = context.item_stack.as_ref()?;
            Some(map.get("predicate").is_none_or(|predicate| {
                matches_item_view(
                    predicate,
                    (!stack.is_empty()).then_some(&stack.item().key),
                    Some(stack),
                )
            }))
        }
        "match_block" => matches_event_block(expected, context),
        "location_check" => {
            let (mut x, mut y, mut z) = context.position?;
            let mut has_offset = false;
            for (key, value) in [
                ("offsetX", &mut x),
                ("offsetY", &mut y),
                ("offsetZ", &mut z),
            ] {
                if let Some(offset) = map.get(key) {
                    let offset = i32::try_from(offset.as_i64()?).ok()?;
                    has_offset |= offset != 0;
                    *value += f64::from(offset);
                }
            }
            let Some(predicate) = map.get("predicate") else {
                return Some(true);
            };
            let predicate = predicate.as_object()?;
            if predicate
                .keys()
                .any(|key| key != "position" && key != "block")
            {
                return None;
            }
            if let Some(position) = predicate.get("position") {
                let bounds = position.as_object()?;
                for (axis, value) in [("x", x), ("y", y), ("z", z)] {
                    if bounds
                        .get(axis)
                        .is_some_and(|range| !matches_number_range(range, value))
                    {
                        return Some(false);
                    }
                }
            }
            if let Some(block) = predicate.get("block") {
                // Only the event block was captured; other offsets need a world lookup.
                if has_offset {
                    return None;
                }
                return matches_event_block(block, context);
            }
            Some(true)
        }
        _ => None,
    }
}

fn matches_event_block(expected: &Value, context: &TriggerContext) -> Option<bool> {
    let map = expected.as_object()?;
    let state = context.block_state?;
    if map.contains_key("nbt") || map.contains_key("components") || map.contains_key("predicates") {
        return None;
    }
    if let Some(blocks) = map.get("blocks") {
        let block = REGISTRY.blocks.by_state_id(state)?;
        if !contains_holder_set(blocks, &block.key, || &REGISTRY.blocks) {
            return Some(false);
        }
    }
    Some(
        map.get("state")
            .is_none_or(|value| matches_block_state(value, state)),
    )
}

/// Vanilla `Range<f64>`: `{"min": .., "max": ..}` or a bare number.
#[expect(clippy::float_cmp, reason = "a point bound is exact, as in vanilla")]
fn matches_number_range(expected: &Value, value: f64) -> bool {
    match expected {
        Value::Number(number) => number.as_f64().is_some_and(|n| value == n),
        Value::Object(map) => {
            let min_ok = map
                .get("min")
                .and_then(Value::as_f64)
                .is_none_or(|min| value >= min);
            let max_ok = map
                .get("max")
                .and_then(Value::as_f64)
                .is_none_or(|max| value <= max);
            min_ok && max_ok
        }
        _ => true,
    }
}

/// Vanilla `PlayerPredicate`: only the `flags` array is honoured.
fn matches_player(expected: &Value, sneaking: Option<bool>) -> bool {
    let Value::Object(map) = expected else {
        return false;
    };
    if map.keys().any(|key| key != "flags") {
        return false;
    }
    let Some(Value::Array(flags)) = map.get("flags") else {
        return map.is_empty();
    };
    for flag in flags {
        let Value::Object(flag) = flag else {
            return false;
        };
        if flag.keys().any(|key| key != "is_sneaking") {
            return false;
        }
        if let Some(Value::Bool(required)) = flag.get("is_sneaking") {
            let Some(sneaking) = sneaking else {
                return false;
            };
            if *required != sneaking {
                return false;
            }
        } else if !flag.is_empty() {
            return false;
        }
    }
    true
}

/// Whether a predicate object constrains nothing, so an absent id still matches.
fn is_unconstrained(expected: &Value) -> bool {
    match expected {
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// Evaluate a registry holder set: one entry, a tag, or a list of entries.
fn contains_holder_set<R: TaggedRegistryExt + 'static>(
    expected: &Value,
    id: &Identifier,
    registry: impl FnOnce() -> &'static R,
) -> bool {
    match expected {
        Value::String(value) => {
            if let Some(tag) = value.strip_prefix('#') {
                let Ok(tag) = tag.parse::<Identifier>() else {
                    return false;
                };
                let registry = registry();
                registry
                    .by_key(id)
                    .is_some_and(|entry| registry.is_in_tag(entry, &tag))
            } else {
                id_matches(value, id)
            }
        }
        Value::Array(values) => values
            .iter()
            .any(|value| value.as_str().is_some_and(|value| id_matches(value, id))),
        _ => false,
    }
}

/// Whether a vanilla id-or-list JSON value refers to `id`.
///
/// Vanilla writes the full `minecraft:` id, which is exactly what
/// [`Identifier`] compares, so the string is parsed and compared directly.
fn contains_id(expected: &Value, id: &Identifier) -> bool {
    match expected {
        Value::String(value) => id_matches(value, id),
        Value::Array(values) => values
            .iter()
            .any(|value| value.as_str().is_some_and(|value| id_matches(value, id))),
        _ => true,
    }
}

/// Compares a JSON id string against an [`Identifier`], tolerating the
/// namespace-less shorthand the data pack occasionally uses.
fn id_matches(value: &str, id: &Identifier) -> bool {
    let (namespace, path) = value
        .split_once(':')
        .unwrap_or((Identifier::VANILLA_NAMESPACE, value));
    let namespace = if namespace.is_empty() {
        Identifier::VANILLA_NAMESPACE
    } else {
        namespace
    };
    id.namespace == namespace && id.path == path && Identifier::validate(namespace, path)
}

/// Convenience for call sites that hold an [`ItemStack`].
#[must_use]
pub fn context_for_stack(stack: &ItemStack) -> TriggerContext {
    TriggerContext::default().with_item_stack(stack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_registry::items::ItemRegistry;

    fn id(path: &str) -> Identifier {
        Identifier::vanilla(path.to_owned())
    }

    #[test]
    fn brewed_potion_requires_contents_and_matches_holder_sets() {
        use steel_registry::{init_vanilla_registry, vanilla_mob_effects, vanilla_potions};

        init_vanilla_registry();
        let contents = PotionContents::of(&vanilla_potions::LONG_SWIFTNESS);
        let context = TriggerContext::default().with_potion_contents(&contents);
        assert!(!matches_brewed_potion("{}", &TriggerContext::default()));
        assert!(matches_brewed_potion("{}", &context));
        assert!(matches_brewed_potion(
            r#"{"conditions":{"potion":{"potions":"minecraft:long_swiftness"}}}"#,
            &context,
        ));
        assert!(matches_brewed_potion(
            r##"{"conditions":{"potion":{"potions":"#minecraft:tradeable"}}}"##,
            &context,
        ));
        assert!(matches_brewed_potion(
            r#"{"conditions":{"potion":{"potions":["minecraft:water","minecraft:long_swiftness"]}}}"#,
            &context,
        ));
        assert!(!matches_brewed_potion(
            r#"{"conditions":{"potion":{"potions":"minecraft:strong_healing"}}}"#,
            &context,
        ));
        let custom_only = PotionContents::new(
            None,
            None,
            vec![MobEffectInstance::simple(vanilla_mob_effects::SPEED, 20, 0)],
            None,
        );
        let custom_context = TriggerContext::default().with_potion_contents(&custom_only);
        assert!(!matches_brewed_potion(
            r#"{"potion":{"potions":"minecraft:long_swiftness"}}"#,
            &custom_context,
        ));
    }

    #[test]
    fn brewed_potion_matches_complete_effect_collection_predicates() {
        use steel_registry::{
            RegistryReference, init_vanilla_registry, vanilla_mob_effects, vanilla_potions,
        };

        init_vanilla_registry();
        let custom =
            MobEffectInstance::new(vanilla_mob_effects::SPEED, 200, 1, true, false, true, None);
        let contents = PotionContents::new(
            Some(RegistryReference::new(&vanilla_potions::LONG_SWIFTNESS)),
            None,
            vec![custom],
            None,
        );
        let context = TriggerContext::default().with_potion_contents(&contents);
        let instance = r#"{"conditions":{"potion":{"effects":{
            "contains":[
                {"minecraft:speed":{"amplifier":1}},
                {"minecraft:speed":{"duration":{"min":100},"ambient":true,"visible":false}}
            ],
            "count":[{"test":{"minecraft:speed":{}},"count":2}],
            "size":{"min":2,"max":2}
        }}}}"#;
        assert!(matches_brewed_potion(instance, &context));
        assert!(!matches_brewed_potion(
            &instance.replace(r#""visible":false"#, r#""visible":true"#),
            &context,
        ));
        assert!(!matches_brewed_potion(
            r#"{"potion":{"effects":{"count":[{"test":{"minecraft:speed":{}},"count":1}]}}}"#,
            &context,
        ));
        assert!(!matches_brewed_potion(
            r#"{"potion":{"effects":{"size":1}}}"#,
            &context,
        ));
        assert!(
            !matches_brewed_potion(r#"{"player":{}}"#, &context),
            "unsupported player loot predicates must fail closed",
        );
    }

    #[test]
    fn nether_route_uses_horizontal_vertical_and_absolute_components() {
        let context =
            TriggerContext::nether_route(DVec3::new(0.0, 0.0, 0.0), DVec3::new(3.0, 12.0, 4.0));
        assert!(matches_nether_route(
            r#"{"distance":{"horizontal":5,"absolute":13,"x":3,"y":12,"z":4}}"#,
            &context
        ));
        assert!(!matches_nether_route(
            r#"{"distance":{"horizontal":{"min":6}}}"#,
            &context
        ));
        assert!(!matches_nether_route(
            r#"{"distance":{"absolute":{"max":12}}}"#,
            &context
        ));
        assert!(!matches_nether_route(
            r#"{"distance":{"y":{"min":13}}}"#,
            &context
        ));
        assert!(!matches_nether_route(
            r#"{"distance":{"horizontal":{"min":9,"max":2}}}"#,
            &context
        ));
        assert!(!matches_nether_route(
            r#"{"distance":{"horizontal":{"min":"bad"}}}"#,
            &context
        ));
        assert!(matches_nether_route(r#"{"start_position":{}}"#, &context));
        assert!(!matches_nether_route(r#"{"player":{}}"#, &context));
        assert!(!matches_nether_route("{}", &TriggerContext::default()));
    }

    #[test]
    fn nether_route_start_position_checks_coordinates_and_rejects_unknown_conditions() {
        let context = TriggerContext::nether_route(
            DVec3::new(-12.5, 64.0, 8.0),
            DVec3::new(7000.0, 5.0, -8.0),
        );
        assert!(matches_nether_route(
            r#"{"start_position":{"position":{"x":{"min":-12.5,"max":-12.5},"y":64,"z":{"max":8}}},"distance":{"horizontal":{"min":7000}}}"#,
            &context,
        ));
        assert!(!matches_nether_route(
            r#"{"start_position":{"position":{"x":{"min":-12}}}}"#,
            &context,
        ));
        assert!(!matches_nether_route(
            r#"{"start_position":{"position":{"y":5}}}"#,
            &context,
        ));
        assert!(!matches_nether_route(
            r#"{"start_position":{"position":{"x":{"min":"bad"}}}}"#,
            &context,
        ));
        assert!(!matches_nether_route(
            r#"{"start_position":{"position":{"other":0}}}"#,
            &context,
        ));
        assert!(!matches_nether_route(
            r#"{"start_position":{"dimension":"minecraft:overworld"}}"#,
            &context,
        ));
        assert!(!matches_nether_route(
            r#"{"start_position":null}"#,
            &context
        ));
    }

    #[test]
    fn unconditional_player_trigger_rejects_unevaluated_predicates() {
        assert!(matches_unconditional_player_trigger("{}"));
        assert!(matches_unconditional_player_trigger(r#"{"conditions":{}}"#));
        assert!(!matches_unconditional_player_trigger(r#"{"player":{}}"#));
        assert!(!matches_unconditional_player_trigger(
            r#"{"unexpected":true}"#
        ));
        assert!(!matches_unconditional_player_trigger("[]"));
        assert!(!matches_unconditional_player_trigger("invalid"));
    }

    #[test]
    fn dimension_change_requires_matching_keys_and_rejects_unknown_player_predicates() {
        let context = TriggerContext::dimension(&id("overworld"), &id("the_nether"));
        assert!(matches_changed_dimension("{}", &context));
        assert!(matches_changed_dimension(
            r#"{"from":"minecraft:overworld","to":"the_nether"}"#,
            &context
        ));
        assert!(!matches_changed_dimension(
            r#"{"to":"minecraft:the_end"}"#,
            &context
        ));
        assert!(!matches_changed_dimension(
            r#"{"from":"minecraft:the_end"}"#,
            &context
        ));
        assert!(!matches_changed_dimension(r#"{"to":5}"#, &context));
        assert!(!matches_changed_dimension(r#"{"player":{}}"#, &context));
        assert!(!matches_changed_dimension("{}", &TriggerContext::default()));
        assert!(!matches_changed_dimension("invalid", &context));
    }

    #[test]
    fn an_empty_instance_matches_everything() {
        assert!(matches("", &TriggerContext::default()));
        assert!(matches("{}", &TriggerContext::default()));
    }

    #[test]
    fn item_predicate_accepts_the_listed_item() {
        let context = TriggerContext::item(&id("stone"));
        assert!(matches(r#"{"item":{"items":"minecraft:stone"}}"#, &context));
        assert!(!matches(r#"{"item":{"items":"minecraft:dirt"}}"#, &context));
        // A list of items matches any member.
        assert!(matches(
            r#"{"item":{"items":["minecraft:dirt","minecraft:stone"]}}"#,
            &context
        ));
    }

    #[test]
    fn direct_holder_sets_do_not_access_registry() {
        let stone = id("stone");
        assert!(contains_holder_set::<ItemRegistry>(
            &serde_json::json!("minecraft:stone"),
            &stone,
            || panic!("direct holder set should not access the registry")
        ));
    }

    #[test]
    fn item_predicate_resolves_holder_set_tags() {
        steel_registry::init_vanilla_registry();
        let sword = TriggerContext::item(&id("iron_sword"));
        let stone = TriggerContext::item(&id("stone"));
        let swords = r##"{"item":{"items":"#minecraft:swords"}}"##;
        assert!(matches(swords, &sword));
        assert!(!matches(swords, &stone));
        assert!(!matches(
            r##"{"item":{"items":"#minecraft:missing_tag"}}"##,
            &sword
        ));
    }

    #[test]
    fn block_holder_sets_match_actual_block_not_just_any_event() {
        steel_registry::init_vanilla_registry();
        let log = TriggerContext::block(&id("oak_log"), None);
        let stone = TriggerContext::block(&id("stone"), None);
        let tag = r##"{"blocks":"#minecraft:logs"}"##;
        assert!(matches(tag, &log));
        assert!(!matches(tag, &stone));
        assert!(!matches(tag, &TriggerContext::default()));
        assert!(matches(
            r#"{"blocks":["minecraft:stone","minecraft:oak_log"]}"#,
            &log
        ));
        assert!(!matches(r#"{"blocks":"minecraft:stone"}"#, &log));
        assert!(matches(r##"{"block":{"blocks":"#minecraft:logs"}}"##, &log));
    }

    #[test]
    fn block_state_properties_require_exact_or_typed_range_matches() {
        use steel_registry::blocks::block_state_ext::BlockStateExt as _;
        use steel_registry::blocks::properties::BlockStateProperties;
        use steel_registry::vanilla_blocks;

        steel_registry::init_vanilla_registry();
        let state = vanilla_blocks::BEE_NEST
            .default_state()
            .set_value(&BlockStateProperties::LEVEL_HONEY, 3);
        let context = TriggerContext::block(&id("bee_nest"), None).with_block_state(state);
        assert!(matches(r#"{"state":{"honey_level":"3"}}"#, &context));
        assert!(!matches(r#"{"state":{"honey_level":"2"}}"#, &context));
        assert!(matches(
            r#"{"state":{"honey_level":{"min":"2","max":"3"}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"state":{"honey_level":{"min":"4"}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"state":{"honey_level":{"max":"99"}}}"#,
            &context
        ));
        assert!(!matches(r#"{"state":{"missing":"3"}}"#, &context));
        assert!(!matches(r#"{"state":{"honey_level":3}}"#, &context));
        assert!(!matches(r#"{"state":{}}"#, &TriggerContext::default()));

        let campfire = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(&BlockStateProperties::LIT, true);
        let context = TriggerContext::block(&id("campfire"), None).with_block_state(campfire);
        assert!(matches(r#"{"state":{"lit":{"min":"false"}}}"#, &context));
        assert!(!matches(r#"{"state":{"lit":{"max":"false"}}}"#, &context));
    }

    #[test]
    fn entity_type_holder_set_resolves_tags() {
        steel_registry::init_vanilla_registry();
        let bee = TriggerContext::entity(&id("bee"));
        let cow = TriggerContext::entity(&id("cow"));
        let arthropods = r##"{"entity":{"type":"#minecraft:arthropod"}}"##;
        assert!(matches(arthropods, &bee));
        assert!(!matches(arthropods, &cow));
    }

    #[test]
    fn unqualified_ids_only_match_the_minecraft_namespace() {
        let modded = TriggerContext::item(&Identifier::new("example", "stone"));
        let vanilla = TriggerContext::item(&id("stone"));
        let predicate = r#"{"item":{"items":"stone"}}"#;
        assert!(!matches(predicate, &modded));
        assert!(matches(predicate, &vanilla));
        assert!(matches(r#"{"item":{"items":"example:stone"}}"#, &modded));
        assert!(matches(r#"{"item":{"items":":stone"}}"#, &vanilla));
        assert!(!matches(
            r#"{"item":{"items":"example:stone:bad"}}"#,
            &modded
        ));
    }

    #[test]
    fn item_predicates_use_live_stack_count_and_components() {
        use steel_registry::data_components::vanilla_components::DAMAGE;
        use steel_registry::vanilla_items;

        steel_registry::init_vanilla_registry();
        let mut stack = ItemStack::with_count(&vanilla_items::IRON_PICKAXE, 2);
        stack.set(DAMAGE, 5);
        let context = context_for_stack(&stack);
        assert!(matches(
            r#"{"item":{"items":"minecraft:iron_pickaxe","count":{"min":2},"components":{"minecraft:damage":5}}}"#,
            &context
        ));
        assert!(!matches(r#"{"item":{"count":{"min":3}}}"#, &context));
        assert!(!matches(
            r#"{"item":{"components":{"minecraft:damage":4}}}"#,
            &context
        ));
        assert!(matches(
            r#"{"item":{"predicates":{"minecraft:damage":{"damage":{"min":5}}}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"item":{"predicates":{"minecraft:damage":{"damage":{"max":4}}}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"item":{"count":2}}"#,
            &TriggerContext::item(&id("iron_pickaxe"))
        ));
    }

    #[test]
    fn used_item_conditions_require_stack_and_reject_unsupported_player_predicates() {
        use steel_registry::vanilla_items;

        steel_registry::init_vanilla_registry();
        let apple = context_for_stack(&ItemStack::with_count(&vanilla_items::APPLE, 2));
        assert!(matches_used_item("{}", &apple));
        assert!(matches_used_item(
            r#"{"item":{"items":"minecraft:apple","count":{"min":2}}}"#,
            &apple
        ));
        assert!(!matches_used_item(
            r#"{"item":{"items":"minecraft:carrot"}}"#,
            &apple
        ));
        assert!(!matches_used_item(
            r#"{"player":{"type":"minecraft:entity_properties"}}"#,
            &apple
        ));
        assert!(!matches_used_item(
            r#"{"item":{"items":"minecraft:apple","unknown":true}}"#,
            &apple
        ));
        assert!(!matches_used_item("{}", &TriggerContext::default()));
    }

    #[test]
    fn inventory_change_requires_changed_item_or_all_requested_slots() {
        use steel_registry::vanilla_items;

        steel_registry::init_vanilla_registry();
        let stone = ItemStack::with_count(&vanilla_items::STONE, 64);
        let dirt = ItemStack::new(&vanilla_items::DIRT);
        let mut context = context_for_stack(&stone);
        context.inventory = Some(vec![stone, dirt, ItemStack::empty()]);
        assert!(matches(
            r#"{"items":[{"items":"minecraft:stone"}]}"#,
            &context
        ));
        assert!(!matches(
            r#"{"items":[{"items":"minecraft:dirt"}]}"#,
            &context
        ));
        assert!(matches(
            r#"{"items":[{"items":"minecraft:stone"},{"items":"minecraft:dirt"}]}"#,
            &context
        ));
        assert!(!matches(
            r#"{"items":[{"items":"minecraft:stone"},{"items":"minecraft:diamond"}]}"#,
            &context
        ));
        assert!(matches(
            r#"{"slots":{"full":1,"occupied":2,"empty":1}}"#,
            &context
        ));
        assert!(!matches(r#"{"slots":{"full":2}}"#, &context));
        assert!(!matches(
            r#"{"items":[{"items":"minecraft:stone"}]}"#,
            &TriggerContext::default()
        ));
    }

    #[test]
    fn item_predicate_rejects_a_missing_item() {
        let context = TriggerContext::default();
        assert!(!matches(
            r#"{"item":{"items":"minecraft:stone"}}"#,
            &context
        ));
        // …but an unconstrained predicate still matches.
        assert!(matches(r#"{"item":{}}"#, &context));
    }

    #[test]
    fn location_predicate_checks_each_axis() {
        let context = TriggerContext {
            position: Some((10.0, 64.0, -3.0)),
            ..TriggerContext::default()
        };
        assert!(matches(
            r#"{"location":{"position":{"x":{"min":0,"max":20}}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"location":{"position":{"x":{"min":0,"max":5}}}}"#,
            &context
        ));
        assert!(matches(r#"{"location":{"position":{"y":64}}}"#, &context));
    }

    #[test]
    fn location_loot_conditions_check_block_tool_and_offsets() {
        use steel_registry::{vanilla_blocks, vanilla_items};

        steel_registry::init_vanilla_registry();
        let stack = ItemStack::new(&vanilla_items::HONEYCOMB);
        let context = TriggerContext {
            block_state: Some(vanilla_blocks::COPPER_BLOCK.default_state()),
            position: Some((8.5, 64.5, 8.5)),
            ..context_for_stack(&stack)
        };
        let condition = r#"{"location":{"type":"minecraft:all_of","terms":[{"type":"minecraft:location_check","predicate":{"block":{"blocks":"minecraft:copper_block"},"position":{"y":{"min":64}}}},{"type":"minecraft:match_tool","predicate":{"items":"minecraft:honeycomb"}}]}}"#;
        assert!(matches(condition, &context));
        let wrong_tool = context
            .clone()
            .with_item_stack(&ItemStack::new(&vanilla_items::STICK));
        assert!(!matches(condition, &wrong_tool));
        let wrong_block = TriggerContext {
            block_state: Some(vanilla_blocks::STONE.default_state()),
            ..context.clone()
        };
        assert!(!matches(condition, &wrong_block));
        assert!(matches(
            r#"{"location":{"type":"minecraft:location_check","offsetY":1,"predicate":{"position":{"y":65.5}}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"location":{"type":"minecraft:location_check","offsetY":1,"predicate":{"block":{"blocks":"minecraft:copper_block"}}}}"#,
            &context
        ));
        assert!(!matches(
            r#"{"location":{"type":"minecraft:inverted","term":{"type":"minecraft:weather_check"}}}"#,
            &context
        ));
        assert!(!matches(condition, &TriggerContext::default()));
        assert!(matches_block_location(condition, &context));
        assert!(matches_block_location(
            r#"{"location":{"type":"minecraft:any_of","terms":[{"type":"minecraft:match_block","blocks":"minecraft:stone"},{"type":"minecraft:match_block","blocks":"minecraft:copper_block"}]}}"#,
            &context
        ));
        assert!(!matches_block_location(
            r#"{"location":{"type":"minecraft:match_block","blocks":"minecraft:stone"}}"#,
            &context
        ));
        assert!(!matches_block_location(
            r#"{"player":{"type":"minecraft:entity_properties"}}"#,
            &context
        ));
        assert!(!matches_block_location(
            r#"{"location":"minecraft:external_predicate"}"#,
            &context
        ));
    }

    #[test]
    fn exact_number_ranges_do_not_accept_nearby_values() {
        assert!(matches_number_range(&serde_json::json!(1.0), 1.0));
        assert!(!matches_number_range(&serde_json::json!(1.0), 1.000_000_1));
        assert!(matches_number_range(
            &serde_json::json!({"min": 1.0, "max": 2.0}),
            2.0
        ));
    }

    #[test]
    fn bee_nest_count_obeys_exact_and_bounded_ranges() {
        let mut context = TriggerContext {
            bees_inside: Some(3),
            ..TriggerContext::default()
        };
        assert!(matches(r#"{"num_bees_inside":{"min":3}}"#, &context));
        assert!(!matches(r#"{"num_bees_inside":2}"#, &context));
        context.bees_inside = Some(0);
        assert!(!matches(r#"{"num_bees_inside":{"min":3}}"#, &context));
        assert!(matches(r#"{"num_bees_inside":{"max":0}}"#, &context));
        context.bees_inside = None;
        assert!(!matches(r#"{"num_bees_inside":0}"#, &context));
    }

    #[test]
    fn player_sneaking_flag_is_honoured() {
        let sneaking = TriggerContext {
            player_sneaking: Some(true),
            ..TriggerContext::default()
        };
        assert!(matches(
            r#"{"player":{"flags":[{"is_sneaking":true}]}}"#,
            &sneaking
        ));
        assert!(!matches(
            r#"{"player":{"flags":[{"is_sneaking":false}]}}"#,
            &sneaking
        ));
    }

    #[test]
    fn unknown_predicates_do_not_block_the_criterion() {
        let context = TriggerContext::item(&id("stone"));
        assert!(matches(
            r#"{"item":{"items":"minecraft:stone"},"future_field":42}"#,
            &context
        ));
    }

    #[test]
    fn unparseable_instances_fail_open() {
        // A malformed data-pack predicate must not permanently hide an
        // advancement; vanilla would reject the file at load time instead.
        assert!(matches("[not an object", &TriggerContext::default()));
    }
}
