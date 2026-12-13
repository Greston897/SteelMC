#!/usr/bin/env python3
"""Build the deterministic 26.3 headless parity inventory from extracted assets.

Nothing in this module guesses registry values. Block IDs and property constants
come from SteelExtractor output; property domains come from the same typed Rust
property declarations used by the server. Datapack IDs come from pinned mcmeta.
"""
from __future__ import annotations

from collections import Counter
from dataclasses import dataclass
import itertools
import json
import math
from pathlib import Path
import re
from typing import Any, Iterator

MCMETA_COMMIT = "538b2b167248c648b2198f2c0d56eced10dfc0cf"
SUMMARY_COMMIT = "d96c75fec200c4580dd75e033a76341521165461"
EXPECTED_COUNTS = {
    "blocks": 1286,
    "block_states": 35723,
    "items": 1658,
    "entities": 161,
    "summonable_entities": 159,
    "recipes": 2042,
    "brewing_recipes": 279,
    "loot_tables": 1447,
    "game_rules": 59,
    "mob_effects": 40,
    "potions": 46,
    "data_components": 122,
    "biomes": 67,
}


@dataclass(frozen=True)
class PropertyDomain:
    constant: str
    name: str
    values: tuple[str, ...]


def load_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def _enum_spellings(source: str, extra_sources: tuple[str, ...] = ()) -> dict[tuple[str, str], str]:
    result: dict[tuple[str, str], str] = {}
    for text in (source, *extra_sources):
        for enum_name, body in re.findall(
            r"impl\s+(?:PropertyEnum\s+for\s+)?(\w+)\s*\{(.*?)\n\}", text, re.S
        ):
            for variant, spelling in re.findall(
                rf"\b{enum_name}::(\w+)\s*=>\s*\"([a-z0-9_]+)\"", body
            ):
                result[(enum_name, variant)] = spelling
    return result


def parse_property_domains(repo: Path) -> dict[str, PropertyDomain]:
    source = (repo / "steel-registry/src/blocks/properties.rs").read_text(encoding="utf-8")
    extras = (
        (repo / "steel-utils/src/direction.rs").read_text(encoding="utf-8"),
        (repo / "steel-utils/src/axis.rs").read_text(encoding="utf-8"),
    )
    spellings = _enum_spellings(source, extras)
    impl_body = source.split("impl BlockStateProperties {", 1)[1]
    declarations = re.findall(r"pub const\s+(\w+)\s*:\s*([^=]+?)\s*=\s*(.*?);", impl_body, re.S)
    domains: dict[str, PropertyDomain] = {}
    for constant, rust_type, expression in declarations:
        bool_match = re.search(r'BoolProperty::new\(\s*"([a-z0-9_]+)"\s*\)', expression)
        int_match = re.search(
            r'IntProperty::new\(\s*"([a-z0-9_]+)"\s*,\s*(\d+)\s*,\s*(\d+)\s*\)', expression
        )
        enum_match = re.search(r'EnumProperty::(?:new|with_comparison_order)\(\s*"([a-z0-9_]+)"', expression)
        if bool_match:
            domains[constant] = PropertyDomain(constant, bool_match.group(1), ("false", "true"))
            continue
        if int_match:
            name, low, high = int_match.group(1), int(int_match.group(2)), int(int_match.group(3))
            domains[constant] = PropertyDomain(
                constant, name, tuple(str(value) for value in range(low, high + 1))
            )
            continue
        if enum_match:
            type_match = re.search(r"EnumProperty<(\w+)>", rust_type)
            array_match = re.search(r"&\[(.*?)\]", expression, re.S)
            if not type_match or not array_match:
                raise ValueError(f"Cannot parse enum property {constant}: {rust_type} {expression[:160]}")
            enum_type = type_match.group(1)
            variants = re.findall(rf"\b{enum_type}::(\w+)", array_match.group(1))
            try:
                values = tuple(spellings[(enum_type, variant)] for variant in variants)
            except KeyError as error:
                raise ValueError(f"Missing serialized enum spelling {error} for {constant}") from error
            if not values or len(values) != len(set(values)):
                raise ValueError(f"Empty or duplicate domain for {constant}: {values}")
            domains[constant] = PropertyDomain(constant, enum_match.group(1), values)
            continue
        raise ValueError(f"Unsupported property declaration {constant}: {expression[:160]}")
    return domains


def serialized_default(value: str) -> str:
    if value.startswith(("bool_", "int_")):
        return value.split("_", 1)[1]
    if value.startswith("enum_"):
        return value[len("enum_"):].split("_", 1)[1]
    raise ValueError(f"Unknown extracted property default {value!r}")


def block_state_spec(block: dict[str, Any]) -> str:
    properties = block["properties"]
    defaults = block["default_properties"]
    if not properties:
        return f"minecraft:{block['name']}"
    assert len(properties) == len(defaults)
    entries = sorted(
        (domain_name, serialized_default(default))
        for domain_name, default in zip(properties, defaults)
    )
    # This fast default helper is replaced by block_states for property lookup;
    # keeping it separate makes malformed extractor cardinality visible.
    return f"minecraft:{block['name']}[" + ",".join(f"{k}={v}" for k, v in entries) + "]"


def iter_block_states(
    blocks: list[dict[str, Any]], domains: dict[str, PropertyDomain]
) -> Iterator[tuple[int, str, str, str]]:
    state_ordinal = 0
    for block in blocks:
        constants = block["properties"]
        defaults = block["default_properties"]
        if len(constants) != len(defaults):
            raise ValueError(f"Property/default mismatch for {block['name']}")
        selected = [domains[constant] for constant in constants]
        default_values = [serialized_default(value) for value in defaults]
        for domain, default in zip(selected, default_values):
            if default not in domain.values:
                raise ValueError(
                    f"Default {default!r} is outside {domain.constant} domain for {block['name']}"
                )
        if not selected:
            state_ordinal += 1
            yield state_ordinal, block["name"], f"minecraft:{block['name']}", ""
            continue
        for values in itertools.product(*(domain.values for domain in selected)):
            state_ordinal += 1
            entries = sorted((domain.name, value) for domain, value in zip(selected, values))
            suffix = "[" + ",".join(f"{key}={value}" for key, value in entries) + "]"
            # Always spell every property explicitly: a bare block predicate
            # matches any state and would not prove the default state itself.
            spec = f"minecraft:{block['name']}" + suffix
            yield state_ordinal, block["name"], spec, suffix


def datapack_ids(root: Path, folder: str) -> list[str]:
    base = root / folder
    if not base.is_dir():
        raise FileNotFoundError(base)
    return sorted(
        "minecraft:" + path.relative_to(base).with_suffix("").as_posix()
        for path in base.rglob("*.json")
    )


class IngredientResolver:
    """Resolve 26.3 item ingredients/tags to deterministic concrete item IDs."""

    def __init__(self, datapack: Path, valid_items: set[str]):
        self.valid_items = valid_items
        self.tags: dict[str, list[Any]] = {}
        tag_root = datapack / "tags/item"
        for path in tag_root.rglob("*.json"):
            key = "minecraft:" + path.relative_to(tag_root).with_suffix("").as_posix()
            self.tags[key] = load_json(path)["values"]
        self.cache: dict[str, list[str]] = {}

    def tag(self, key: str, stack: tuple[str, ...] = ()) -> list[str]:
        if key in self.cache:
            return self.cache[key]
        if key in stack:
            raise ValueError(f"Cyclic item tag: {' -> '.join((*stack, key))}")
        if key not in self.tags:
            raise KeyError(f"Missing vanilla item tag {key}")
        result: list[str] = []
        for raw in self.tags[key]:
            required = True
            entry = raw
            if isinstance(raw, dict):
                entry = raw["id"]
                required = raw.get("required", True)
            if not isinstance(entry, str):
                raise TypeError(f"Invalid item tag entry in {key}: {raw!r}")
            if not entry.startswith("#") and ":" not in entry:
                entry = "minecraft:" + entry
            try:
                values = self.tag(entry[1:], (*stack, key)) if entry.startswith("#") else [entry]
            except KeyError:
                if required:
                    raise
                continue
            for item in values:
                if item not in self.valid_items:
                    if required:
                        raise KeyError(f"Unknown required item {item} in tag {key}")
                    continue
                if item not in result:
                    result.append(item)
        self.cache[key] = result
        return result

    def choices(self, ingredient: Any) -> list[str]:
        if isinstance(ingredient, list):
            result: list[str] = []
            for option in ingredient:
                for item in self.choices(option):
                    if item not in result:
                        result.append(item)
            return result
        if isinstance(ingredient, dict):
            if "item" in ingredient:
                ingredient = ingredient["item"]
            elif "tag" in ingredient:
                ingredient = "#" + ingredient["tag"].removeprefix("minecraft:")
            else:
                raise ValueError(f"Unsupported ingredient object: {ingredient}")
        if not isinstance(ingredient, str):
            raise TypeError(f"Ingredient is not a string/list: {ingredient!r}")
        if ingredient.startswith("#"):
            tag = ingredient[1:]
            if not tag.startswith("minecraft:"):
                tag = "minecraft:" + tag
            values = self.tag(tag)
            if not values:
                raise ValueError(f"Tag has no concrete items: {ingredient}")
            return values
        key = ingredient if ingredient.startswith("minecraft:") else "minecraft:" + ingredient
        if key not in self.valid_items:
            raise KeyError(f"Unknown recipe ingredient {key}")
        return [key]

    def first(self, ingredient: Any, prefer: str | None = None) -> str:
        choices = self.choices(ingredient)
        if prefer:
            preferred = prefer if prefer.startswith("minecraft:") else "minecraft:" + prefer
            if preferred in choices:
                return preferred
        return choices[0]


def json_to_snbt(value: Any) -> str:
    """Encode extracted component JSON in Minecraft's quoted-SNBT subset."""
    if value is None:
        raise ValueError("Data components cannot have a null SNBT value")
    if isinstance(value, bool):
        return "1b" if value else "0b"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        return repr(value)
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, list):
        return "[" + ",".join(json_to_snbt(entry) for entry in value) + "]"
    if isinstance(value, dict):
        return "{" + ",".join(
            f"{json.dumps(str(key), ensure_ascii=False)}:{json_to_snbt(entry)}"
            for key, entry in value.items()
        ) + "}"
    raise TypeError(type(value))


def component_carriers(
    items: list[dict[str, Any]], expected_components: set[str]
) -> tuple[list[dict[str, str]], list[str]]:
    """Pick the shortest valid explicit default-component fixture per component."""
    best: dict[str, tuple[int, dict[str, str]]] = {}
    for item in items:
        item_id = "minecraft:" + item["name"]
        for component, value in item["components"].items():
            try:
                encoded = json_to_snbt(value)
            except (TypeError, ValueError):
                continue
            candidate = {
                "component": component,
                "item": item_id,
                "value": encoded,
                "stack": f"{item_id}[{component}={encoded}]",
            }
            # RCON implementations have small command/response envelopes. Keep
            # exhaustive carriers bounded; large recursive defaults get focused
            # fixtures instead of silently truncating a packet.
            if len(candidate["stack"]) > 1100:
                continue
            score = len(candidate["stack"])
            if component not in best or score < best[component][0]:
                best[component] = (score, candidate)
    missing = expected_components - best.keys()
    return [best[key][1] for key in sorted(best)], sorted(missing)


def validate_against_summary(
    repo: Path, summary: Path, steel_states: list[tuple[int, str, str, str]]
) -> dict[str, Any]:
    """Independently cross-check SteelExtractor against vanilla 26.3-summary."""
    import hashlib

    block_summary = load_json(summary / "blocks/data.json")
    blocks = load_json(repo / "steel-registry/build_assets/blocks.json")["blocks"]
    domains = parse_property_domains(repo)
    domain_errors: list[str] = []
    official_states: set[str] = set()
    for block in blocks:
        name = block["name"]
        raw_domains, raw_default = block_summary[name]
        expected_domains = {domains[c].name: set(domains[c].values) for c in block["properties"]}
        expected_default = {
            domains[c].name: serialized_default(d)
            for c, d in zip(block["properties"], block["default_properties"])
        }
        if set(raw_domains) != set(expected_domains) or any(
            set(raw_domains[key]) != expected_domains[key] for key in raw_domains
        ):
            domain_errors.append(name + ":domains")
        if raw_default != expected_default:
            domain_errors.append(name + ":default")
        keys = sorted(raw_domains)
        for values in itertools.product(*(raw_domains[key] for key in keys)):
            suffix = (
                "[" + ",".join(f"{key}={value}" for key, value in zip(keys, values)) + "]"
                if keys
                else ""
            )
            official_states.add("minecraft:" + name + suffix)
    steel_state_names = {row[2] for row in steel_states}
    if domain_errors or official_states != steel_state_names:
        raise AssertionError(
            {
                "summary_domain_errors": domain_errors[:20],
                "missing_in_steel": sorted(official_states - steel_state_names)[:10],
                "extra_in_steel": sorted(steel_state_names - official_states)[:10],
            }
        )
    item_summary = load_json(summary / "item_components/data.json")
    items = load_json(repo / "steel-registry/build_assets/items.json")["items"]
    item_mismatches = []
    for item in items:
        expected = item_summary[item["name"]]
        if item["components"] != expected:
            changed = sorted(
                key
                for key in set(item["components"]) | set(expected)
                if item["components"].get(key) != expected.get(key)
            )
            item_mismatches.append({"item": item["name"], "components": changed})
    digest = hashlib.sha256("\n".join(sorted(official_states)).encode()).hexdigest()
    return {
        "summary_blocks": len(block_summary),
        "summary_block_states": len(official_states),
        "block_state_sha256": digest,
        "block_domain_mismatches": 0,
        "summary_items": len(item_summary),
        "item_default_mismatches": item_mismatches,
    }


def optional_component_fixtures(repo: Path) -> dict[str, Any]:
    """Non-default, non-transient component values from the typed 26.3 codecs."""
    variants = load_json(repo / "steel-registry/build_assets/entity_variant_registries.json")
    first = lambda key: variants[key][0]["key"]
    color = "red"
    return {
        "minecraft:axolotl/variant": "blue",
        "minecraft:base_color": color,
        "minecraft:block_entity_data": {"id": "minecraft:chest", "CustomName": "Steel CI"},
        "minecraft:can_break": {
            "blocks": "minecraft:oak_log",
            "state": {"axis": "y"},
            "nbt": {"steel_fixture": True},
        },
        "minecraft:can_place_on": {
            "blocks": "minecraft:oak_log",
            "state": {"axis": "y"},
            "nbt": {"steel_fixture": True},
        },
        "minecraft:cat/collar": color,
        "minecraft:cat/sound_variant": first("cat_sound_variant"),
        "minecraft:cat/variant": first("cat_variant"),
        "minecraft:chicken/sound_variant": first("chicken_sound_variant"),
        "minecraft:container_loot": {
            "loot_table": "minecraft:chests/simple_dungeon",
            "seed": 424242,
        },
        "minecraft:cow/sound_variant": first("cow_sound_variant"),
        "minecraft:cow/variant": first("cow_variant"),
        "minecraft:custom_data": {"steel": {"fixture": 26, "nested": [1, 2, 3]}},
        "minecraft:custom_model_data": {
            "floats": [1.25],
            "flags": [True],
            "strings": ["steel26"],
            "colors": [0x123456],
        },
        "minecraft:custom_name": {"text": "Steel 26.3"},
        "minecraft:dyed_color": 0x123456,
        "minecraft:firework_explosion": {
            "shape": "star",
            "colors": [0xFF0000, 0x00FF00],
            "fade_colors": [0x0000FF],
            "has_trail": True,
            "has_twinkle": True,
        },
        "minecraft:fox/variant": "snow",
        "minecraft:frog/variant": first("frog_variant"),
        "minecraft:horse/variant": "dark_brown",
        "minecraft:intangible_projectile": {},
        "minecraft:llama/variant": "gray",
        "minecraft:lock": {"items": "minecraft:tripwire_hook", "count": {"min": 1}},
        "minecraft:lodestone_tracker": {
            "target": {"dimension": "minecraft:overworld", "pos": [1, 64, -3]},
            "tracked": True,
        },
        "minecraft:map_id": 26,
        "minecraft:mooshroom/variant": "brown",
        "minecraft:note_block_sound": "minecraft:block.note_block.harp",
        "minecraft:painting/variant": first("painting_variant"),
        "minecraft:parrot/variant": "gray",
        "minecraft:pig/sound_variant": first("pig_sound_variant"),
        "minecraft:pig/variant": first("pig_variant"),
        "minecraft:profile": {"name": "SteelHead"},
        "minecraft:rabbit/variant": "evil",
        "minecraft:salmon/size": "large",
        "minecraft:sheep/color": color,
        "minecraft:shulker/color": color,
        "minecraft:sulfur_cube_content": {"id": "minecraft:stone", "count": 1},
        "minecraft:tooltip_style": "minecraft:steel_fixture",
        "minecraft:trim": {
            "material": "minecraft:iron",
            "pattern": "minecraft:sentry",
        },
        "minecraft:tropical_fish/base_color": color,
        "minecraft:tropical_fish/pattern": "clayfish",
        "minecraft:tropical_fish/pattern_color": color,
        "minecraft:unbreakable": {},
        "minecraft:villager/variant": "minecraft:plains",
        "minecraft:waxed": {},
        "minecraft:wolf/collar": color,
        "minecraft:wolf/sound_variant": first("wolf_sound_variant"),
        "minecraft:wolf/variant": first("wolf_variant"),
        "minecraft:written_book_content": {
            "title": {"raw": "Steel 26.3"},
            "author": "Headless CI",
            "generation": 0,
            "pages": [{"raw": {"text": "Persistent page"}}],
            "resolved": True,
        },
        "minecraft:zombie_nautilus/variant": first("zombie_nautilus_variant"),
    }


def component_cases(repo: Path, items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    components = load_json(repo / "steel-registry/build_assets/data_components.json")["components"]
    carriers, _ = component_carriers(items, {entry["key"] for entry in components})
    carrier_by_key = {entry["component"]: entry for entry in carriers}
    fixtures = optional_component_fixtures(repo)
    cases: list[dict[str, Any]] = []
    for entry in components:
        key = entry["key"]
        case: dict[str, Any] = {
            "id": "component/" + key.split(":", 1)[1],
            "group": "components",
            "component": key,
            "persistent": entry["persistent"],
        }
        if not entry["persistent"]:
            case.update(
                {
                    "method": "rust_network_codec",
                    "rust_test": "steel-registry::data_components::vanilla_components::tests",
                }
            )
        elif key in carrier_by_key:
            carrier = carrier_by_key[key]
            case.update(
                {
                    "method": "barrel_item",
                    "item": carrier["item"].removeprefix("minecraft:"),
                    "value": items_by_name(items)[carrier["item"].removeprefix("minecraft:")][
                        "components"
                    ][key],
                    "source": "explicit_default_component_patch",
                }
            )
        elif key in fixtures:
            carrier = "minecraft:netherite_chestplate" if key == "minecraft:trim" else "minecraft:stick"
            case.update(
                {
                    "method": "barrel_item",
                    "item": carrier,
                    "value": fixtures[key],
                    "source": "typed_codec_fixture",
                }
            )
        else:
            case.update({"method": "MISSING_FIXTURE"})
        cases.append(case)
    return cases


def items_by_name(items: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    return {item["name"]: item for item in items}


def recipe_inventory(datapack: Path) -> list[dict[str, Any]]:
    base = datapack / "recipe"
    recipes = []
    for path in sorted(base.rglob("*.json")):
        value = load_json(path)
        value["_id"] = "minecraft:" + path.relative_to(base).with_suffix("").as_posix()
        recipes.append(value)
    return recipes


def build_inventory(repo: Path, datapack: Path) -> dict[str, Any]:
    assets = repo / "steel-registry/build_assets"
    blocks = load_json(assets / "blocks.json")["blocks"]
    items = load_json(assets / "items.json")["items"]
    entities = load_json(assets / "entities.json")
    domains = parse_property_domains(repo)
    states = list(iter_block_states(blocks, domains))
    recipes = recipe_inventory(datapack)
    loot = datapack_ids(datapack, "loot_table")
    biomes = datapack_ids(datapack, "worldgen/biome")
    components = {entry["key"] for entry in load_json(assets / "data_components.json")["components"]}
    carriers, large_components = component_carriers(items, components)
    actual = {
        "blocks": len(blocks),
        "block_states": len(states),
        "items": len(items),
        "entities": len(entities),
        "summonable_entities": sum(bool(entry["summonable"]) for entry in entities),
        "recipes": len(recipes),
        "brewing_recipes": sum(entry["type"] == "minecraft:brewing" for entry in recipes),
        "loot_tables": len(loot),
        "game_rules": len(load_json(assets / "game_rules.json")["game_rules"]),
        "mob_effects": len(load_json(assets / "mob_effects.json")),
        "potions": len(load_json(assets / "potions.json")),
        "data_components": len(components),
        "biomes": len(biomes),
    }
    if actual != EXPECTED_COUNTS:
        raise AssertionError({"expected": EXPECTED_COUNTS, "actual": actual})
    recipe_types = Counter(entry["type"] for entry in recipes)
    return {
        "schema": 1,
        "minecraft": "26.3",
        "mcmeta_commit": MCMETA_COMMIT,
        "counts": actual,
        "component_carriers": len(carriers),
        "large_component_defaults": large_components,
        "recipe_types": dict(sorted(recipe_types.items())),
        "state_sha256_input": len(states),
    }


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--datapack", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(build_inventory(args.repo.resolve(), args.datapack.resolve()), indent=2))
