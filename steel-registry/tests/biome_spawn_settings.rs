//! Exhaustive 26.3 biome spawn-schema regression coverage.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use steel_registry::{REGISTRY, RegistryExt as _, init_vanilla_registry};
use steel_utils::{Identifier, nbt::nbt_to_json};

const NATURAL_MOB_SPAWNS: &str = "minecraft:gameplay/natural_mob_spawns";
const CREATURE_PROBABILITY: &str = "minecraft:gameplay/creature_world_gen_spawn_probability";

fn biome_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../steel-utils/build_assets/builtin_datapacks/minecraft/worldgen/biome")
}

fn object<'a>(value: &'a Value, context: &str) -> &'a Map<String, Value> {
    value
        .as_object()
        .unwrap_or_else(|| panic!("{context} must be a JSON object"))
}

fn array<'a>(value: &'a Value, context: &str) -> &'a [Value] {
    value
        .as_array()
        .map_or_else(|| panic!("{context} must be a JSON array"), Vec::as_slice)
}

fn expected_count(count: &Value, context: &str) -> (i32, i32) {
    if let Some(value) = count.as_i64() {
        let value = i32::try_from(value).expect("26.3 spawn counts fit in i32");
        return (value, value);
    }

    let count = object(count, context);
    match count.get("type").and_then(Value::as_str) {
        Some("minecraft:uniform") => {
            let min = count
                .get("min_inclusive")
                .and_then(Value::as_i64)
                .expect("uniform count needs min_inclusive");
            let max = count
                .get("max_inclusive")
                .and_then(Value::as_i64)
                .expect("uniform count needs max_inclusive");
            (
                i32::try_from(min).expect("26.3 spawn counts fit in i32"),
                i32::try_from(max).expect("26.3 spawn counts fit in i32"),
            )
        }
        Some("minecraft:constant") => {
            let value = count
                .get("value")
                .and_then(Value::as_i64)
                .expect("constant count needs value");
            let value = i32::try_from(value).expect("26.3 spawn counts fit in i32");
            (value, value)
        }
        other => panic!("unsupported count IntProvider {other:?} in {context}"),
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one exhaustive pass keeps every datapack assertion tied to its biome context"
)]
fn all_vanilla_26_3_biome_spawn_settings_match_the_extracted_datapack() {
    init_vanilla_registry();
    let biome_dir = biome_dir();
    let version = fs::read_to_string(biome_dir.join("../../.version"))
        .expect("steel-utils must extract its pinned Vanilla datapack before this test");
    assert_eq!(version.trim(), "26.3");

    let mut paths: Vec<_> = fs::read_dir(&biome_dir)
        .expect("Vanilla biome directory must exist")
        .map(|entry| {
            entry
                .expect("biome directory entry must be readable")
                .path()
        })
        .filter(|path| path.extension().and_then(|extension| extension.to_str()) == Some("json"))
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 67, "the 26.3 Vanilla biome inventory changed");
    assert_eq!(REGISTRY.biomes.iter().count(), paths.len());

    let mut total_entries = 0usize;
    let mut constant_counts = 0usize;
    let mut uniform_counts = 0usize;
    let mut entity_types = BTreeSet::new();
    let mut explicit_probabilities = 0usize;

    for path in paths {
        let biome_name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .expect("biome filename must be UTF-8");
        let context = format!("minecraft:{biome_name}");
        let json: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("biome JSON must be readable"))
                .expect("biome JSON must be valid");
        let root = object(&json, &context);
        for legacy_key in ["spawners", "spawn_costs", "creature_spawn_probability"] {
            assert!(
                !root.contains_key(legacy_key),
                "{context} unexpectedly uses legacy {legacy_key}"
            );
        }

        let key = Identifier::vanilla(biome_name.to_owned());
        let biome = REGISTRY
            .biomes
            .by_key(&key)
            .unwrap_or_else(|| panic!("missing generated biome {context}"));
        let attributes = object(
            root.get("attributes").expect("26.3 biome needs attributes"),
            &context,
        );

        let expected_probability = attributes.get(CREATURE_PROBABILITY).map_or(0.1, |value| {
            explicit_probabilities += 1;
            value.as_f64().expect("probability must be numeric") as f32
        });
        assert_eq!(
            biome.creature_spawn_probability.to_bits(),
            expected_probability.to_bits(),
            "{context} creature worldgen probability"
        );

        let encoded_spawns = attributes
            .get(NATURAL_MOB_SPAWNS)
            .expect("every Vanilla 26.3 biome declares natural_mob_spawns");
        let settings = if let Some(argument) = encoded_spawns.get("argument") {
            assert_eq!(
                encoded_spawns.get("modifier").and_then(Value::as_str),
                Some("overlay")
            );
            argument
        } else {
            encoded_spawns
        };
        let expected_categories = object(
            settings
                .get("spawns_by_category")
                .expect("spawn settings need spawns_by_category"),
            &context,
        );
        assert_eq!(biome.spawners.len(), expected_categories.len(), "{context}");

        for (category, expected_list) in expected_categories {
            let expected_list = array(expected_list, &format!("{context}/{category}"));
            let actual_list = biome
                .spawners
                .get(category)
                .unwrap_or_else(|| panic!("{context} is missing category {category}"));
            assert_eq!(
                actual_list.len(),
                expected_list.len(),
                "{context}/{category}"
            );

            for (index, (expected, actual)) in expected_list.iter().zip(actual_list).enumerate() {
                let entry_context = format!("{context}/{category}[{index}]");
                let expected = object(expected, &entry_context);
                let entity_id = expected
                    .get("type")
                    .and_then(Value::as_str)
                    .expect("spawn entry needs type");
                assert_eq!(actual.entity_type.to_string(), entity_id, "{entry_context}");
                assert_eq!(
                    actual.weight,
                    expected
                        .get("weight")
                        .and_then(Value::as_i64)
                        .expect("spawn entry needs weight") as i32,
                    "{entry_context}"
                );
                let count = expected.get("count").expect("26.3 spawn entry needs count");
                let (min_count, max_count) = expected_count(count, &entry_context);
                assert_eq!(
                    (actual.min_count, actual.max_count),
                    (min_count, max_count),
                    "{entry_context}"
                );
                if count.is_i64() {
                    constant_counts += 1;
                } else {
                    uniform_counts += 1;
                }

                let entity_type = REGISTRY
                    .entity_types
                    .by_key(&actual.entity_type)
                    .unwrap_or_else(|| panic!("{entry_context} references unknown {entity_id}"));
                assert!(entity_type.summonable, "{entry_context}");
                // Do not equate the table key with `EntityType.mob_category`:
                // Vanilla 26.3 deliberately puts ocelots in the jungle and
                // bamboo_jungle `monster` tables despite their creature type.
                entity_types.insert(entity_id.to_owned());
                total_entries += 1;
            }
        }

        let expected_costs = object(
            settings
                .get("spawn_costs")
                .expect("spawn settings need spawn_costs"),
            &context,
        );
        assert_eq!(biome.spawn_costs.len(), expected_costs.len(), "{context}");
        for (entity_id, expected_cost) in expected_costs {
            let entity_id: Identifier = entity_id.parse().expect("spawn-cost key must be an ID");
            let actual = biome
                .spawn_costs
                .get(&entity_id)
                .unwrap_or_else(|| panic!("{context} is missing spawn cost {entity_id}"));
            let expected_cost = object(expected_cost, &context);
            assert_eq!(
                actual.charge.to_bits(),
                expected_cost
                    .get("charge")
                    .and_then(Value::as_f64)
                    .expect("spawn cost needs charge")
                    .to_bits(),
                "{context}/{entity_id} charge"
            );
            assert_eq!(
                actual.energy_budget.to_bits(),
                expected_cost
                    .get("energy_budget")
                    .and_then(Value::as_f64)
                    .expect("spawn cost needs energy_budget")
                    .to_bits(),
                "{context}/{entity_id} energy budget"
            );
        }

        let direct_json = nbt_to_json(&biome.to_direct_nbt_tag());
        let direct = object(&direct_json, &context);
        for legacy_key in ["spawners", "spawn_costs", "creature_spawn_probability"] {
            assert!(!direct.contains_key(legacy_key), "{context} direct codec");
        }
        let direct_attributes = object(
            direct
                .get("attributes")
                .expect("direct biome needs attributes"),
            &context,
        );
        assert_eq!(
            direct_attributes.get(NATURAL_MOB_SPAWNS),
            Some(encoded_spawns),
            "{context} direct-codec natural_mob_spawns"
        );
        if let Some(expected) = attributes.get(CREATURE_PROBABILITY) {
            let actual = direct_attributes
                .get(CREATURE_PROBABILITY)
                .and_then(Value::as_f64)
                .expect("explicit probability must survive the direct codec")
                as f32;
            let expected = expected.as_f64().expect("numeric") as f32;
            assert_eq!(actual.to_bits(), expected.to_bits(), "{context}");
        } else {
            assert!(
                !direct_attributes.contains_key(CREATURE_PROBABILITY),
                "{context}"
            );
        }

        let network_json = nbt_to_json(&biome.to_network_nbt());
        let network = object(&network_json, &context);
        if let Some(network_attributes) = network.get("attributes") {
            let network_attributes = object(network_attributes, &context);
            assert!(
                !network_attributes.contains_key(NATURAL_MOB_SPAWNS),
                "{context}"
            );
            assert!(
                !network_attributes.contains_key(CREATURE_PROBABILITY),
                "{context}"
            );
        }
    }

    assert_eq!(total_entries, 811);
    assert_eq!(constant_counts, 605);
    assert_eq!(uniform_counts, 206);
    assert_eq!(entity_types.len(), 52);
    assert_eq!(explicit_probabilities, 5);
}
