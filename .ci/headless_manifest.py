#!/usr/bin/env python3
"""Validate pinned vanilla 26.3 data and emit the exhaustive headless manifest.

The manifest is data, not a claim that every mechanic has identical runtime
semantics. Each case declares its evidence boundary (live RCON/ticks/restart,
typed Rust codec, or player/client context). Pinned mcmeta and the independent
official 26.3-summary are both required.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import itertools
import json
import math
from pathlib import Path
from typing import Any, Iterable

import headless_inventory as inv

CRAFTING_RUNTIME_TYPES = {
    "minecraft:crafting_shaped",
    "minecraft:crafting_shapeless",
    "minecraft:crafting_transmute",
    "minecraft:crafting_dye",
    "minecraft:crafting_decorated_pot",
    "minecraft:crafting_imbue",
    "minecraft:crafting_special_bannerduplicate",
    "minecraft:crafting_special_bookcloning",
    "minecraft:crafting_special_firework_rocket",
    "minecraft:crafting_special_firework_star",
    "minecraft:crafting_special_firework_star_fade",
    "minecraft:crafting_special_repairitem",
    "minecraft:crafting_special_shielddecoration",
}
COOKING_BLOCKS = {
    "minecraft:smelting": "minecraft:furnace",
    "minecraft:blasting": "minecraft:blast_furnace",
    "minecraft:smoking": "minecraft:smoker",
    "minecraft:campfire_cooking": "minecraft:campfire",
}
KNOWN_RECIPE_KEYS = {
    "minecraft:blasting": {"type", "category", "group", "ingredient", "result", "experience", "cookingtime"},
    "minecraft:brewing": {"type", "input", "reagent", "output"},
    "minecraft:campfire_cooking": {"type", "category", "group", "ingredient", "result", "experience", "cookingtime"},
    "minecraft:crafting_decorated_pot": {"type", "back", "front", "left", "right", "result"},
    "minecraft:crafting_dye": {"type", "group", "dye", "target", "result"},
    "minecraft:crafting_imbue": {"type", "source", "material", "result"},
    "minecraft:crafting_shaped": {"type", "category", "group", "key", "pattern", "result", "show_notification"},
    "minecraft:crafting_shapeless": {"type", "category", "group", "ingredients", "result"},
    "minecraft:crafting_special_bannerduplicate": {"type", "banner", "result"},
    "minecraft:crafting_special_bookcloning": {"type", "source", "material", "result"},
    "minecraft:crafting_special_firework_rocket": {"type", "fuel", "shell", "star", "result"},
    "minecraft:crafting_special_firework_star": {"type", "fuel", "dye", "shapes", "trail", "twinkle", "result"},
    "minecraft:crafting_special_firework_star_fade": {"type", "dye", "target", "result"},
    "minecraft:crafting_special_mapextending": {"type", "map", "material", "result"},
    "minecraft:crafting_special_repairitem": {"type"},
    "minecraft:crafting_special_shielddecoration": {"type", "banner", "target", "result"},
    "minecraft:crafting_transmute": {"type", "category", "group", "input", "material", "material_count", "add_material_count_to_result", "result"},
    "minecraft:smelting": {"type", "category", "group", "ingredient", "result", "experience", "cookingtime"},
    "minecraft:smithing_transform": {"type", "template", "base", "addition", "result"},
    "minecraft:smithing_trim": {"type", "template", "base", "addition", "pattern"},
    "minecraft:smoking": {"type", "category", "group", "ingredient", "result", "experience", "cookingtime"},
    "minecraft:stonecutting": {"type", "ingredient", "result"},
}
INGREDIENT_FIELDS = {
    "ingredient", "input", "material", "source", "target", "base", "template",
    "addition", "dye", "banner", "fuel", "shell", "star", "trail", "twinkle",
    "map", "back", "front", "left", "right", "reagent",
}


def canonical_id(value: str) -> str:
    return value if ":" in value else "minecraft:" + value


def resource_ids(root: Path, folder: str) -> set[str]:
    return set(inv.datapack_ids(root, folder))


def typed_array(kind: str, values: list[int]) -> dict[str, Any]:
    assert kind in {"B", "I", "L"}
    return {"$nbt_array": kind, "values": values}


def stack(item: str, count: int = 1, components: dict[str, Any] | None = None, slot: int | None = None) -> dict[str, Any]:
    value: dict[str, Any] = {"id": canonical_id(item), "count": count}
    if components is not None:
        value["components"] = components
    if slot is not None:
        value["Slot"] = slot
    return value


def validate_stack_template(
    value: Any, items: set[str], components: set[str], where: str, allow_empty: bool = False
) -> None:
    if allow_empty and value == {}:
        return
    if not isinstance(value, dict) or not isinstance(value.get("id"), str):
        raise ValueError(f"{where}: expected item-stack template with id, got {value!r}")
    item = canonical_id(value["id"])
    if item not in items:
        raise ValueError(f"{where}: unknown result item {item}")
    count = value.get("count", 1)
    if not isinstance(count, int) or isinstance(count, bool) or not 1 <= count <= 99:
        raise ValueError(f"{where}: invalid result count {count!r}")
    for key in value.get("components", {}):
        if canonical_id(key) not in components:
            raise ValueError(f"{where}: unknown result component {key}")
    unknown = set(value) - {"id", "count", "components"}
    if unknown:
        raise ValueError(f"{where}: unknown stack fields {sorted(unknown)}")


def validate_recipes(
    recipes: list[dict[str, Any]], resolver: inv.IngredientResolver,
    components: set[str], potions: set[str],
) -> dict[str, Any]:
    seen: set[str] = set()
    type_counts: Counter[str] = Counter()
    concrete_inputs = 0
    for recipe in recipes:
        rid = recipe["_id"]
        if rid in seen:
            raise ValueError(f"Duplicate recipe {rid}")
        seen.add(rid)
        rtype = recipe["type"]
        if rtype not in KNOWN_RECIPE_KEYS:
            raise ValueError(f"{rid}: unsupported recipe type {rtype}")
        unknown = set(recipe) - KNOWN_RECIPE_KEYS[rtype] - {"_id"}
        if unknown:
            raise ValueError(f"{rid}: unknown {rtype} fields {sorted(unknown)}")
        type_counts[rtype] += 1
        if rtype == "minecraft:crafting_shaped":
            pattern = recipe["pattern"]
            if not 1 <= len(pattern) <= 3 or any(not 1 <= len(row) <= 3 for row in pattern):
                raise ValueError(f"{rid}: invalid shaped dimensions")
            used = {char for row in pattern for char in row if char != " "}
            if used - recipe["key"].keys() or set(recipe["key"]) - used:
                raise ValueError(f"{rid}: pattern/key mismatch")
            for ingredient in recipe["key"].values():
                concrete_inputs += len(resolver.choices(ingredient))
        elif rtype == "minecraft:crafting_shapeless":
            if not 1 <= len(recipe["ingredients"]) <= 9:
                raise ValueError(f"{rid}: shapeless recipe must use 1..9 slots")
            for ingredient in recipe["ingredients"]:
                concrete_inputs += len(resolver.choices(ingredient))
        elif rtype == "minecraft:crafting_special_firework_star":
            for ingredient in recipe["shapes"].values():
                resolver.choices(ingredient)
        if rtype != "minecraft:crafting_shaped":
            for field in sorted(INGREDIENT_FIELDS & recipe.keys()):
                if rtype == "minecraft:stonecutting" and field != "ingredient":
                    continue
                if rtype == "minecraft:brewing" and field not in {"input", "reagent"}:
                    continue
                ingredient = recipe[field]
                if rtype == "minecraft:brewing":
                    if not isinstance(ingredient, dict) or "item" not in ingredient:
                        raise ValueError(f"{rid}: malformed PotionIngredient {field}")
                    predicate = ingredient.get("potion_contents", {})
                    for potion in ([predicate["potions"]] if isinstance(predicate.get("potions"), str) else predicate.get("potions", [])):
                        if canonical_id(potion) not in potions:
                            raise ValueError(f"{rid}: unknown brewing potion {potion}")
                concrete_inputs += len(resolver.choices(ingredient))
        if "result" in recipe:
            validate_stack_template(
                recipe["result"], resolver.valid_items, components, rid + ".result",
                allow_empty=rtype in {"minecraft:crafting_special_mapextending", "minecraft:crafting_transmute"},
            )
        if rtype == "minecraft:brewing":
            validate_stack_template(recipe["output"], resolver.valid_items, components, rid + ".output")
            if recipe["output"].get("components", {}).get("minecraft:potion_contents", {}).get("potion"):
                out_potion = recipe["output"]["components"]["minecraft:potion_contents"]["potion"]
                if canonical_id(out_potion) not in potions:
                    raise ValueError(f"{rid}: unknown output potion {out_potion}")
        if rtype in COOKING_BLOCKS or rtype == "minecraft:campfire_cooking":
            if not isinstance(recipe["cookingtime"], int) or recipe["cookingtime"] <= 0:
                raise ValueError(f"{rid}: invalid cooking time")
            if not isinstance(recipe["experience"], (int, float)) or recipe["experience"] < 0:
                raise ValueError(f"{rid}: invalid cooking experience")
    return {
        "recipes": len(seen),
        "types": dict(sorted(type_counts.items())),
        "concrete_ingredient_choices": concrete_inputs,
        "compiled_non_brewing_expected": len(seen) - type_counts["minecraft:brewing"],
        "brewing_data_recipes": type_counts["minecraft:brewing"],
    }


class DataRegistryValidator:
    """Validate references and discriminator IDs in 26.3 JSON resources."""

    def __init__(self, datapack: Path, summary: Path, items: set[str], components: set[str]):
        self.datapack = datapack
        self.items = items
        self.components = components
        raw = inv.load_json(summary / "registries/data.json")
        self.registries = {
            name: {canonical_id(value) for value in values} for name, values in raw.items()
        }
        self.loot_tables = resource_ids(datapack, "loot_table")
        self.predicates = resource_ids(datapack, "predicate")
        self.advancements = resource_ids(datapack, "advancement")
        self.functions: set[str] = set()
        self.item_tags = {
            "minecraft:" + path.relative_to(datapack / "tags/item").with_suffix("").as_posix()
            for path in (datapack / "tags/item").rglob("*.json")
        }
        self.number_types = (
            self.registries["context_int_provider_type"]
            | self.registries["context_float_provider_type"]
            | self.registries["enchantment_level_based_value_type"]
        )

    def _type(self, value: Any, registry: str, where: str) -> str:
        if not isinstance(value, dict):
            raise ValueError(f"{where}: expected {registry} object")
        kind = canonical_id(value.get("type", ""))
        short = kind.removeprefix("minecraft:")
        if kind not in self.registries[registry]:
            raise ValueError(f"{where}: unknown {registry} {kind}")
        return short

    def condition(self, value: Any, where: str) -> None:
        values = value if isinstance(value, list) else [value]
        for entry in values:
            if isinstance(entry, str):
                if canonical_id(entry) not in self.predicates:
                    raise ValueError(f"{where}: unknown predicate {entry}")
                continue
            self._type(entry, "loot_condition_type", where)
            for key in ("condition", "conditions", "terms", "predicate"):
                nested = entry.get(key)
                if key == "predicate" and isinstance(nested, str):
                    if canonical_id(nested) not in self.predicates:
                        raise ValueError(f"{where}: unknown predicate {nested}")
                elif key != "predicate" and nested is not None:
                    self.condition(nested, where + "." + key)
            if "conditions" in entry:
                self.condition(entry["conditions"], where + ".conditions")

    def number(self, value: Any, where: str) -> None:
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            if not math.isfinite(value):
                raise ValueError(f"{where}: non-finite number")
            return
        if isinstance(value, str):
            if canonical_id(value) not in self.registries["context_int_provider"] | self.registries["context_float_provider"]:
                raise ValueError(f"{where}: unknown number provider reference {value}")
            return
        if not isinstance(value, dict) or canonical_id(value.get("type", "")) not in self.number_types:
            raise ValueError(f"{where}: unknown number/value provider {value!r}")
        for key, nested in value.items():
            if key not in {"type", "target", "score", "storage", "path", "scale", "enchantment", "entity", "param"} and isinstance(nested, (dict, list)):
                for child in nested if isinstance(nested, list) else [nested]:
                    if isinstance(child, dict) and "type" in child:
                        self.number(child, where + "." + key)

    def modifier(self, value: Any, where: str) -> None:
        values = value if isinstance(value, list) else [value]
        for entry in values:
            kind = self._type(entry, "loot_function_type", where)
            if "condition" in entry:
                self.condition(entry["condition"], where + ".condition")
            if "conditions" in entry:
                self.condition(entry["conditions"], where + ".conditions")
            if kind == "sequence":
                self.modifier(entry.get("functions", entry.get("modifiers", [])), where + ".sequence")
            for key in ("count", "rolls", "levels", "duration", "damage"):
                if key in entry:
                    self.number(entry[key], where + "." + key)
            if "limit" in entry:
                limit = entry["limit"]
                if isinstance(limit, dict):
                    if set(limit) - {"min", "max"} or any(
                        not isinstance(bound, int) or isinstance(bound, bool)
                        for bound in limit.values()
                    ):
                        raise ValueError(f"{where}.limit: invalid integer bounds {limit}")
                else:
                    self.number(limit, where + ".limit")
            for key in ("enchantment",):
                if key in entry and canonical_id(entry[key]) not in self.registries["enchantment"]:
                    raise ValueError(f"{where}: unknown enchantment {entry[key]}")
            for component in entry.get("components", {}):
                if canonical_id(component) not in self.components:
                    raise ValueError(f"{where}: unknown data component {component}")
            for key, nested in entry.items():
                if isinstance(nested, dict) and "type" in nested and key not in {"count", "levels", "duration", "value"}:
                    child_type = canonical_id(nested["type"])
                    if child_type in self.registries["loot_condition_type"]:
                        self.condition(nested, where + "." + key)
                    elif child_type in self.registries["loot_function_type"]:
                        self.modifier(nested, where + "." + key)

    def entry(self, entry: dict[str, Any], where: str) -> None:
        kind = self._type(entry, "loot_pool_entry_type", where)
        if "condition" in entry:
            self.condition(entry["condition"], where + ".condition")
        if "conditions" in entry:
            self.condition(entry["conditions"], where + ".conditions")
        if "modifier" in entry:
            self.modifier(entry["modifier"], where + ".modifier")
        if "functions" in entry:
            self.modifier(entry["functions"], where + ".functions")
        name = entry.get("name", entry.get("value"))
        if kind == "item" and canonical_id(name or "") not in self.items:
            raise ValueError(f"{where}: unknown item {name}")
        if kind == "loot_table":
            if isinstance(name, dict):
                self.loot_table(name, where + ".value")
            elif canonical_id(name or "") not in self.loot_tables:
                raise ValueError(f"{where}: unknown nested loot table {name}")
        if kind == "tag":
            tag = entry.get("items", "").removeprefix("#")
            if canonical_id(tag) not in self.item_tags:
                raise ValueError(f"{where}: unknown item tag {entry.get('items')}")
        if kind in {"alternatives", "group", "sequence"}:
            for index, child in enumerate(entry["children"]):
                self.entry(child, f"{where}.children[{index}]")

    def loot_table(self, value: dict[str, Any], where: str) -> None:
        if canonical_id(value.get("type", "minecraft:empty")) not in self.registries["context_key_set"]:
            raise ValueError(f"{where}: unknown loot context key set {value.get('type')}")
        for index, pool in enumerate(value.get("pools", [])):
            pwhere = f"{where}.pools[{index}]"
            self.number(pool.get("rolls", 1), pwhere + ".rolls")
            if "bonus_rolls" in pool:
                self.number(pool["bonus_rolls"], pwhere + ".bonus_rolls")
            if "condition" in pool:
                self.condition(pool["condition"], pwhere + ".condition")
            for eindex, entry in enumerate(pool["entries"]):
                self.entry(entry, f"{pwhere}.entries[{eindex}]")
        for key in ("modifier", "functions"):
            if key in value:
                self.modifier(value[key], where + "." + key)

    def advancement(self, value: dict[str, Any], where: str) -> None:
        parent = value.get("parent")
        if parent is not None and canonical_id(parent) not in self.advancements:
            raise ValueError(f"{where}: unknown parent {parent}")
        criteria = value.get("criteria", {})
        if not criteria:
            raise ValueError(f"{where}: advancement has no criteria")
        for name, criterion in criteria.items():
            trigger = canonical_id(criterion.get("trigger", ""))
            if trigger not in self.registries["trigger_type"]:
                raise ValueError(f"{where}.{name}: unknown trigger {trigger}")
        for requirement_group in value.get("requirements", []):
            for requirement in requirement_group:
                for name in requirement if isinstance(requirement, list) else [requirement]:
                    if name not in criteria:
                        raise ValueError(f"{where}: unknown criterion requirement {name}")
        icon = value.get("display", {}).get("icon")
        if icon is not None:
            item = icon.get("id") if isinstance(icon, dict) else icon
            if canonical_id(item) not in self.items:
                raise ValueError(f"{where}: unknown display item {item}")
        rewards = value.get("rewards", {})
        for recipe in rewards.get("recipes", []):
            if canonical_id(recipe) not in self.registries["recipe"]:
                raise ValueError(f"{where}: unknown recipe reward {recipe}")
        for table in rewards.get("loot", []):
            if canonical_id(table) not in self.loot_tables:
                raise ValueError(f"{where}: unknown loot reward {table}")


def block_cases(repo: Path) -> list[dict[str, Any]]:
    blocks = inv.load_json(repo / "steel-registry/build_assets/blocks.json")["blocks"]
    domains = inv.parse_property_domains(repo)
    rows = list(inv.iter_block_states(blocks, domains))
    by_block: dict[str, list[str]] = {}
    for _, name, spec, _ in rows:
        by_block.setdefault(name, []).append(spec)
    negative_by_spec = {
        siblings[index]: siblings[(index + 1) % len(siblings)]
        for siblings in by_block.values() if len(siblings) > 1
        for index in range(len(siblings))
    }
    result = []
    for ordinal, name, spec, _ in rows:
        negative = negative_by_spec.get(
            spec, "minecraft:air" if name != "air" else "minecraft:stone"
        )
        assert negative != spec
        zero = ordinal - 1
        result.append({
            "ordinal": ordinal, "block": name, "spec": spec, "negative": negative,
            "x": zero % 256, "y": 64, "z": zero // 256,
        })
    return result


def item_barrels(items: list[dict[str, Any]]) -> list[dict[str, Any]]:
    nonempty = [item for item in items if item["name"] != "air"]
    assert len(nonempty) == 1657
    barrels = []
    for barrel_index in range(math.ceil(len(nonempty) / 27)):
        chunk = nonempty[barrel_index * 27:(barrel_index + 1) * 27]
        barrels.append({
            "id": f"items/{barrel_index:02d}", "x": barrel_index, "y": 220, "z": 0,
            "stacks": [stack(item["name"], slot=index) for index, item in enumerate(chunk)],
            "expected_ids": ["minecraft:" + item["name"] for item in chunk],
        })
    return barrels


def extra_item_barrels(repo: Path, datapack: Path) -> tuple[list[dict[str, Any]], list[dict[str, Any]], list[dict[str, Any]]]:
    potions = inv.load_json(repo / "steel-registry/build_assets/potions.json")
    potion_cases = []
    for index, potion in enumerate(potions):
        key = canonical_id(potion["key"])
        potion_cases.append({
            "id": "potion/" + potion["key"], "potion": key, "x": index, "y": 224, "z": 0,
            "stack": stack("potion", components={"minecraft:potion_contents": {"potion": key}}, slot=0),
        })
    enchantments = []
    base = datapack / "enchantment"
    for index, path in enumerate(sorted(base.rglob("*.json"))):
        data = inv.load_json(path)
        key = "minecraft:" + path.relative_to(base).with_suffix("").as_posix()
        level = data["max_level"]
        enchantments.append({
            "id": "enchantment/" + key.removeprefix("minecraft:"), "enchantment": key,
            "level": level, "x": index, "y": 228, "z": 0,
            "stack": stack("enchanted_book", components={"minecraft:stored_enchantments": {key: level}}, slot=0),
        })
    block_entities = [
        {
            "id": "block_entity/spawner", "block": "minecraft:spawner", "x": 0, "y": 232, "z": 0,
            "nbt": {
                "Delay": 30000,
                "MinSpawnDelay": 200, "MaxSpawnDelay": 800,
                "SpawnCount": 2, "MaxNearbyEntities": 6,
                "RequiredPlayerRange": 16, "SpawnRange": 4,
                "SpawnData": {
                    "entity": {"id": "minecraft:pig", "Tags": ["steel_spawner"]},
                    "custom_spawn_rules": {
                        "sky_light_limit": {"min_inclusive": 1, "max_inclusive": 14},
                        "block_light_limit": {"min_inclusive": 2, "max_inclusive": 12},
                    },
                },
                "SpawnPotentials": [{
                    "weight": 1,
                    "data": {
                        "entity": {"id": "minecraft:sheep", "Tags": ["steel_potential"]},
                        "custom_spawn_rules": {
                            "sky_light_limit": {"min_inclusive": 1, "max_inclusive": 14},
                            "block_light_limit": {"min_inclusive": 2, "max_inclusive": 12},
                        },
                    },
                }],
            },
            "paths": ["SpawnData", "SpawnPotentials", "Delay"],
        },
        {
            "id": "block_entity/crafter_disabled_slots", "block": "minecraft:crafter", "x": 4, "y": 232, "z": 0,
            "nbt": {"disabled_slots": typed_array("I", [0, 4, 8]), "crafting_ticks_remaining": 0, "triggered": 0},
            "paths": ["disabled_slots"],
        },
    ]
    return potion_cases, enchantments, block_entities


def entity_nbt(name: str, tag: str) -> dict[str, Any]:
    data: dict[str, Any] = {
        "Tags": [tag], "NoAI": True, "NoGravity": True, "PersistenceRequired": True,
        "Invulnerable": True, "Silent": True, "Motion": [0.0, 0.0, 0.0],
    }
    projectile_items = {
        "egg": "egg", "ender_pearl": "ender_pearl", "experience_bottle": "experience_bottle",
        "splash_potion": "splash_potion", "lingering_potion": "lingering_potion", "snowball": "snowball",
        "firework_rocket": "firework_rocket",
    }
    if name in projectile_items:
        data["Item"] = stack(projectile_items[name])
    if name == "item":
        data.update({"Item": stack("diamond"), "Age": 0, "PickupDelay": 32767})
    elif name in {"arrow", "spectral_arrow", "trident"}:
        data.update({"inGround": True, "life": 0, "pickup": 0})
    elif name == "falling_block":
        data.update({"BlockState": {"Name": "minecraft:stone"}, "Time": 0, "DropItem": False})
    elif name == "firework_rocket":
        data.update({"Life": 0, "LifeTime": 60000})
    elif name == "tnt":
        # 26.3 PrimedTnt block_state is Either<Holder<Block>, BlockState>; a
        # plain registry ID selects the holder arm without a decode warning.
        data.update({"fuse": 30000, "block_state": "minecraft:tnt"})
    elif name == "area_effect_cloud":
        data.update({"Duration": 60000, "WaitTime": 60000, "Radius": 1.0, "potion_contents": {"potion": "minecraft:water"}})
    elif name == "evoker_fangs":
        data["Warmup"] = -60000
    elif name == "experience_orb":
        data.update({"Age": 0, "Value": 1, "Count": 1})
    elif name == "ominous_item_spawner":
        data.update({"item": stack("diamond"), "spawn_item_after_ticks": 60000})
    elif name in {"item_frame", "glow_item_frame"}:
        data.update({"Item": stack("diamond"), "ItemDropChance": 0.0})
    elif name == "eye_of_ender":
        data["Item"] = stack("ender_eye")
    elif name == "ender_dragon":
        data["DragonPhase"] = 8
    elif name == "wither":
        data["Invul"] = 30000
    return data


def entity_cases(repo: Path) -> list[dict[str, Any]]:
    result = []
    x = 0
    for entity in inv.load_json(repo / "steel-registry/build_assets/entities.json"):
        name = entity["name"]
        tag = f"steel_e{entity['id']:03d}"
        if name == "ender_dragon":
            x += 24
        case = {
            "id": "entity/" + name, "ordinal": entity["id"], "entity": "minecraft:" + name,
            "name": name, "tag": tag, "x": x, "y": 280, "z": 400,
            "summonable": entity["summonable"], "serializable": entity["can_serialize"],
            "nbt": entity_nbt(name, tag) if entity["summonable"] else {},
            "negative_type": "minecraft:armor_stand" if name != "armor_stand" else "minecraft:marker",
        }
        result.append(case)
        x += 24 if name == "ender_dragon" else 8
    assert sum(case["summonable"] for case in result) == 159
    assert sum(case["serializable"] for case in result) == 157
    return result


def biome_cases(datapack: Path) -> list[dict[str, Any]]:
    ids = inv.datapack_ids(datapack, "worldgen/biome")
    return [{
        "id": "biome/" + key.removeprefix("minecraft:"), "ordinal": index,
        "biome": key, "negative": ids[(index + 1) % len(ids)],
        # BiomeManager adds a seed-dependent offset inside a quart cell. Keep
        # cases one full chunk apart so the padded fill around each probe cannot
        # overlap a neighbouring case.
        "x": index * 16, "y": 100, "z": -32,
    } for index, key in enumerate(ids)]


def gamerule_cases(repo: Path) -> list[dict[str, Any]]:
    result = []
    # Feedback must remain available for RCON evidence; its false value is still
    # tested before restart, then restored to true.
    restore_before_restart = {"send_command_feedback": True}
    for rule in inv.load_json(repo / "steel-registry/build_assets/game_rules.json")["game_rules"]:
        default = rule["default"]
        if rule["type"] == "bool":
            changed = not default
        else:
            low = rule.get("min", -(2**31))
            high = rule.get("max", 2**31 - 1)
            changed = default + 1 if default + 1 <= high else default - 1
            assert low <= changed <= high
        result.append({
            "id": "gamerule/" + rule["name"], "rule": rule["name"], "type": rule["type"],
            "default": default, "changed": changed,
            "persisted": restore_before_restart.get(rule["name"], changed),
        })
    return result


def effect_cases(repo: Path) -> list[dict[str, Any]]:
    effects = inv.load_json(repo / "steel-registry/build_assets/mob_effects.json")
    return [{
        "id": "effect/" + effect["name"], "effect": "minecraft:" + effect["name"],
        "instantaneous": effect["instantaneous"], "tag": f"steel_fx{index:02d}",
        "x": index * 4, "y": 280, "z": 360,
    } for index, effect in enumerate(effects)]


def _attempts(choice_lists: list[list[str]], limit: int = 16) -> list[list[str]]:
    if not choice_lists:
        return [[]]
    combinations = itertools.product(*(choices[:4] for choices in choice_lists))
    result = [list(values) for values in itertools.islice(combinations, limit)]
    if len(choice_lists) == 1:
        for choice in choice_lists[0][:limit]:
            if [choice] not in result:
                result.append([choice])
    return result[:limit]


def special_crafting_grid(recipe: dict[str, Any], resolver: inv.IngredientResolver) -> tuple[list[dict[str, Any] | None], dict[str, Any]]:
    """One typed, non-degenerate 3x3 fixture for every 26.3 special recipe."""
    rtype = recipe["type"]
    grid: list[dict[str, Any] | None] = [None] * 9
    expected = dict(recipe.get("result") or {})
    explosion = {
        "shape": "small_ball", "colors": [0xFF0000],
        "fade_colors": [], "has_trail": False, "has_twinkle": False,
    }
    if rtype == "minecraft:crafting_transmute":
        # map_cloning: one source plus two independently occupied map slots.
        grid[0] = stack(resolver.first(recipe["input"]), components={"minecraft:map_id": 26})
        grid[1] = stack(resolver.first(recipe["material"]))
        grid[2] = stack(resolver.first(recipe["material"]))
        expected = {"id": "minecraft:filled_map", "count": 3}
    elif rtype == "minecraft:crafting_special_bannerduplicate":
        banner = resolver.first(recipe["banner"])
        grid[0] = stack(banner, components={"minecraft:banner_patterns": [
            {"pattern": "minecraft:stripe_top", "color": "red"},
            {"pattern": "minecraft:cross", "color": "blue"},
        ]})
        grid[1] = stack(banner)
        expected["count"] = 2
    elif rtype == "minecraft:crafting_special_bookcloning":
        grid[0] = stack(resolver.first(recipe["source"]), components={
            "minecraft:written_book_content": {
                "title": {"raw": "Steel Clone"}, "author": "Headless CI",
                "generation": 0, "pages": [{"raw": {"text": "Clone me"}}], "resolved": True,
            }
        })
        grid[1] = stack(resolver.first(recipe["material"]))
        grid[2] = stack(resolver.first(recipe["material"]))
        expected["count"] = 2
    elif rtype == "minecraft:crafting_special_firework_rocket":
        grid[0] = stack(resolver.first(recipe["shell"]))
        grid[1] = stack(resolver.first(recipe["fuel"]))
        grid[2] = stack(resolver.first(recipe["fuel"]))
        grid[3] = stack(resolver.first(recipe["star"]), components={"minecraft:firework_explosion": explosion})
    elif rtype == "minecraft:crafting_special_firework_star":
        entries = [
            stack(resolver.first(recipe["fuel"])),
            stack("red_dye"),
            stack(resolver.first(recipe["shapes"]["star"])),
            stack(resolver.first(recipe["trail"])),
            stack(resolver.first(recipe["twinkle"])),
        ]
        grid[:len(entries)] = entries
    elif rtype == "minecraft:crafting_special_firework_star_fade":
        grid[0] = stack(resolver.first(recipe["target"]), components={"minecraft:firework_explosion": explosion})
        grid[1] = stack("blue_dye")
        grid[2] = stack("lime_dye")
    elif rtype == "minecraft:crafting_special_repairitem":
        grid[0] = stack("wooden_pickaxe", components={"minecraft:damage": 40})
        grid[1] = stack("wooden_pickaxe", components={"minecraft:damage": 40})
        expected = {"id": "minecraft:wooden_pickaxe", "count": 1}
    elif rtype == "minecraft:crafting_special_shielddecoration":
        grid[0] = stack(resolver.first(recipe["target"]))
        grid[1] = stack("blue_banner", components={"minecraft:banner_patterns": [
            {"pattern": "minecraft:circle", "color": "yellow"},
        ]})
    elif rtype == "minecraft:crafting_imbue":
        for index in range(9):
            if index == 4:
                grid[index] = stack(resolver.first(recipe["source"]), components={
                    "minecraft:potion_contents": {"potion": "minecraft:healing"},
                })
            else:
                grid[index] = stack(resolver.first(recipe["material"]))
    else:
        raise ValueError(f"No special crafting fixture for {recipe['_id']} ({rtype})")
    return grid, expected


def crafting_cases(recipes: list[dict[str, Any]], resolver: inv.IngredientResolver) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    runtime = []
    deferred = []
    for recipe in recipes:
        rtype = recipe["type"]
        rid = recipe["_id"]
        if rtype not in CRAFTING_RUNTIME_TYPES:
            if rtype.startswith("minecraft:crafting_"):
                deferred.append({
                    "id": rid, "type": rtype,
                    "reason": "requires pre-existing player-created MapItemSavedData with scale < 4",
                    "evidence": "rust_world_fixture_and_client",
                })
            continue
        grids: list[list[dict[str, Any] | None]] = []
        special = rtype not in {
            "minecraft:crafting_shaped", "minecraft:crafting_shapeless",
            "minecraft:crafting_transmute", "minecraft:crafting_dye",
            "minecraft:crafting_decorated_pot",
        } or "material_count" in recipe
        if special:
            grid, special_expected = special_crafting_grid(recipe, resolver)
            grids.append(grid)
        elif rtype == "minecraft:crafting_shaped":
            positions = []
            ingredients = []
            for row_index, row in enumerate(recipe["pattern"]):
                for column, char in enumerate(row):
                    if char != " ":
                        positions.append(row_index * 3 + column)
                        ingredients.append(resolver.choices(recipe["key"][char]))
            for choices in _attempts(ingredients):
                grid: list[dict[str, Any] | None] = [None] * 9
                for slot_index, item in zip(positions, choices):
                    grid[slot_index] = stack(item)
                grids.append(grid)
        else:
            if rtype == "minecraft:crafting_shapeless":
                ingredients = [resolver.choices(value) for value in recipe["ingredients"]]
            elif rtype == "minecraft:crafting_transmute":
                ingredients = [resolver.choices(recipe["input"]), resolver.choices(recipe["material"])]
            elif rtype == "minecraft:crafting_dye":
                ingredients = [resolver.choices(recipe["target"]), resolver.choices(recipe["dye"])]
            else:
                ingredients = [resolver.choices(recipe[side]) for side in ("back", "front", "left", "right")]
            for choices in _attempts(ingredients):
                grid = [None] * 9
                for slot_index, item in enumerate(choices):
                    grid[slot_index] = stack(item)
                grids.append(grid)
        case = {
            "id": "craft/" + rid.removeprefix("minecraft:"), "recipe": rid, "type": rtype,
            "attempts": grids, "expected": special_expected if special else recipe["result"],
            "oracle_authoritative": special,
        }
        if rtype == "minecraft:crafting_special_bookcloning":
            # The Crafter ejects both the cloned stack and the preserved source
            # book into its output container, in this order.
            case["expected_outputs"] = [
                dict(case["expected"]), {"id": grids[0][0]["id"], "count": 1},
            ]
        runtime.append(case)
    return runtime, deferred


def cooking_cases(recipes: list[dict[str, Any]], resolver: inv.IngredientResolver) -> list[dict[str, Any]]:
    result = []
    for recipe in recipes:
        if recipe["type"] not in COOKING_BLOCKS:
            continue
        choices = resolver.choices(recipe["ingredient"])
        result.append({
            "id": "cook/" + recipe["_id"].removeprefix("minecraft:"),
            "recipe": recipe["_id"], "type": recipe["type"], "block": COOKING_BLOCKS[recipe["type"]],
            "inputs": [stack(choice) for choice in choices[:16]],
            "ticks": recipe["cookingtime"] + 5, "expected": recipe["result"],
        })
    return result


def brewing_cases(recipes: list[dict[str, Any]]) -> list[dict[str, Any]]:
    result = []
    for recipe in recipes:
        if recipe["type"] != "minecraft:brewing":
            continue
        source = recipe["input"]
        potion = source.get("potion_contents", {}).get("potions")
        if not isinstance(potion, str):
            raise ValueError(f"{recipe['_id']}: expected exact vanilla potion input")
        input_stack = stack(source["item"], components={"minecraft:potion_contents": {"potion": canonical_id(potion)}}, slot=0)
        reagent = stack(recipe["reagent"]["item"], slot=3)
        fuel = stack("blaze_powder", slot=4)
        result.append({
            "id": "brew/" + recipe["_id"].removeprefix("minecraft:"), "recipe": recipe["_id"],
            "items": [input_stack, reagent, fuel], "ticks": 405, "expected": recipe["output"],
        })
    return result


def build_manifest(repo: Path, datapack: Path, summary: Path) -> dict[str, Any]:
    assets = repo / "steel-registry/build_assets"
    items_raw = inv.load_json(assets / "items.json")["items"]
    items = {"minecraft:" + item["name"] for item in items_raw}
    components = {entry["key"] for entry in inv.load_json(assets / "data_components.json")["components"]}
    potions = {canonical_id(entry["key"]) for entry in inv.load_json(assets / "potions.json")}
    resolver = inv.IngredientResolver(datapack, items)
    for tag in sorted(resolver.tags):
        resolver.tag(tag)
    blocks = block_cases(repo)
    summary_check = inv.validate_against_summary(
        repo, summary, [(row["ordinal"], row["block"], row["spec"], "") for row in blocks]
    )
    recipes = inv.recipe_inventory(datapack)
    recipe_audit = validate_recipes(recipes, resolver, components, potions)
    validator = DataRegistryValidator(datapack, summary, items, components)
    loot_ids = inv.datapack_ids(datapack, "loot_table")
    for key in loot_ids:
        path = datapack / "loot_table" / (key.removeprefix("minecraft:") + ".json")
        validator.loot_table(inv.load_json(path), key)
    advancement_ids = inv.datapack_ids(datapack, "advancement")
    for key in advancement_ids:
        path = datapack / "advancement" / (key.removeprefix("minecraft:") + ".json")
        validator.advancement(inv.load_json(path), key)
    crafting, deferred_crafting = crafting_cases(recipes, resolver)
    cooking = cooking_cases(recipes, resolver)
    brewing = brewing_cases(recipes)
    potion_cases, enchantments, block_entities = extra_item_barrels(repo, datapack)
    manifest = {
        "schema": 1,
        "minecraft": "26.3",
        "pins": {"mcmeta_data": inv.MCMETA_COMMIT, "mcmeta_summary": inv.SUMMARY_COMMIT},
        "counts": inv.EXPECTED_COUNTS,
        "summary_validation": summary_check,
        "recipe_audit": recipe_audit,
        "static_data_audit": {
            "advancements": len(advancement_ids), "loot_tables": len(loot_ids),
            "item_tags": len(resolver.tags), "summary_registries": len(validator.registries),
        },
        "block_states": blocks,
        "item_barrels": item_barrels(items_raw),
        "components": inv.component_cases(repo, items_raw),
        "potions": potion_cases,
        "enchantments": enchantments,
        "block_entity_fixtures": block_entities,
        "entities": entity_cases(repo),
        "biomes": biome_cases(datapack),
        "gamerules": gamerule_cases(repo),
        "effects": effect_cases(repo),
        "loot_tables": [
            {"id": "loot/" + key.removeprefix("minecraft:"), "ordinal": index, "table": key,
             "context": inv.load_json(datapack / "loot_table" / (key.removeprefix("minecraft:") + ".json")).get("type", "minecraft:empty"),
             "x": index, "y": 226, "z": 0}
            for index, key in enumerate(loot_ids)
        ],
        "crafting": crafting,
        "deferred_special_crafting": deferred_crafting,
        "cooking": cooking,
        "brewing": brewing,
    }
    runtime_counts = {
        "block_states": len(blocks), "nonempty_items": 1657,
        "persistent_components": sum(c["persistent"] for c in manifest["components"]),
        "transient_components_rust_only": sum(not c["persistent"] for c in manifest["components"]),
        "summonable_entities": sum(c["summonable"] for c in manifest["entities"]),
        "serializable_entities": sum(c["serializable"] for c in manifest["entities"]),
        "potions": len(potion_cases), "enchantments": len(enchantments),
        "biomes": len(manifest["biomes"]), "gamerules": len(manifest["gamerules"]),
        "effects": len(manifest["effects"]), "loot_tables": len(loot_ids),
        "crafter_recipes": len(crafting), "cooking_recipes": len(cooking),
        "brewing_recipes": len(brewing), "deferred_special_crafting": len(deferred_crafting),
    }
    manifest["runtime_case_counts"] = runtime_counts
    digest_payload = {
        key: manifest[key] for key in (
            "block_states", "item_barrels", "components", "potions", "enchantments",
            "block_entity_fixtures", "entities", "biomes", "gamerules", "effects",
            "loot_tables", "crafting", "deferred_special_crafting", "cooking", "brewing",
        )
    }
    manifest["manifest_sha256"] = hashlib.sha256(
        json.dumps(digest_payload, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    return manifest


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--datapack", type=Path, required=True)
    parser.add_argument("--summary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    manifest = build_manifest(args.repo.resolve(), args.datapack.resolve(), args.summary.resolve())
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(manifest, separators=(",", ":")) + "\n", encoding="utf-8")
    print(json.dumps({
        "output": str(args.output), "bytes": args.output.stat().st_size,
        "manifest_sha256": manifest["manifest_sha256"],
        "static_data_audit": manifest["static_data_audit"],
        "recipe_audit": manifest["recipe_audit"],
        "runtime_case_counts": manifest["runtime_case_counts"],
    }, indent=2))


if __name__ == "__main__":
    main()
