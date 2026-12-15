#!/usr/bin/env python3
"""Unit, negative and mutation tests for the 26.3 headless evidence tools."""
from __future__ import annotations

import json
from pathlib import Path
import sys
import struct
import tempfile
import unittest

import headless_manifest as manifest_mod
import headless_runtime as runtime
import snbt


class SnbtTests(unittest.TestCase):
    def test_numeric_kinds_are_not_collapsed(self) -> None:
        value = snbt.parse('{b:1b,s:2s,i:3,l:4L,f:1.5f,d:2e1d,U:1L}')
        self.assertEqual(value.value["b"].kind, "byte")
        self.assertEqual(value.value["s"].kind, "short")
        self.assertEqual(value.value["i"].kind, "int")
        self.assertEqual(value.value["l"].kind, "long")
        self.assertEqual(value.value["U"].kind, "long")
        self.assertEqual(value.value["f"].kind, "float")
        self.assertEqual(value.value["d"].value, 20.0)

    def test_arrays_and_compound_order(self) -> None:
        left = snbt.parse('{disabled_slots:[I;0,4,8],bytes:[B;-1b,2b],s:"a:b\\n"}')
        right = snbt.parse('{s:"a:b\\n",bytes:[B;-1,2],disabled_slots:[I;0L,4b,8s]}')
        self.assertIsNone(snbt.difference(left, right))
        self.assertIsNotNone(snbt.difference(left.value["disabled_slots"], snbt.parse("36")))
        self.assertIsNotNone(snbt.difference(snbt.parse("[1,2]"), snbt.parse("[2,1]")))

    def test_nan_equality(self) -> None:
        nan = snbt.Tag("float", float("nan"))
        self.assertTrue(snbt.equivalent(nan, snbt.Tag("float", float("nan"))))
        self.assertFalse(snbt.equivalent(nan, snbt.Tag("double", float("nan"))))

    def test_reply_extraction_does_not_truncate_compound(self) -> None:
        reply = 'Rcon has the following block entity data: {Items:[{Slot:0b,id:"minecraft:stone",count:1}],x:1}'
        parsed = snbt.from_reply(reply)
        self.assertEqual(parsed.value["Items"].kind, "list")
        self.assertEqual(parsed.value["x"].value, 1)
        self.assertEqual(snbt.from_reply("Storage steel:results has the following contents: 1b"), snbt.Tag("byte", 1))
        self.assertEqual(snbt.from_reply("1"), snbt.Tag("int", 1))

    def test_reply_extraction_ignores_bracketed_entity_names(self) -> None:
        reply = '[Item] has the following entity data: {id:"minecraft:cooked_beef",count:1}'
        self.assertEqual(
            snbt.from_reply(reply),
            snbt.parse('{id:"minecraft:cooked_beef",count:1}'),
        )

    def test_malformed_values_rejected(self) -> None:
        for bad in (
            "{a:1", "[1,2", "{a 1}", "{a:1,a:2}", '"unterminated',
            "{a:}", "1 trailing", "[I;1.5]",
        ):
            with self.subTest(bad=bad), self.assertRaises(snbt.SnbtError):
                snbt.parse(bad)

    def test_vanilla_unquoted_strings_may_start_with_digits(self) -> None:
        self.assertEqual(snbt.parse("12foo"), snbt.Tag("string", "12foo"))
        self.assertEqual(snbt.parse("1q"), snbt.Tag("string", "1q"))

    def test_manifest_encoding_arrays_and_text(self) -> None:
        value = {"disabled_slots": {"$nbt_array": "I", "values": [0, 4, 8]}, "text": {"text": "Привет, 26.3"}}
        parsed = snbt.parse(snbt.encode(value))
        self.assertEqual(parsed.value["disabled_slots"].kind, "int_array")
        self.assertEqual(parsed.value["text"].value["text"].value, "Привет, 26.3")
        with self.assertRaises(ValueError):
            snbt.encode(None)


class RconFragmentTests(unittest.TestCase):
    @staticmethod
    def frame(ident: int, payload: bytes) -> bytes:
        body = struct.pack("<ii", ident, 0) + payload + b"\0\0"
        return struct.pack("<i", len(body)) + body

    def run_frames(self, frames: list[bytes]) -> str:
        class FakeSocket:
            def __init__(self, data: bytes):
                self.data = bytearray(data)
            def sendall(self, data: bytes) -> None:
                pass
            def recv(self, count: int) -> bytes:
                result = bytes(self.data[:count])
                del self.data[:count]
                return result
        client = runtime.VanillaRcon.__new__(runtime.VanillaRcon)
        client.ident, client.transcript = 0, []
        client.stream = FakeSocket(b"".join(frames))
        return client.command("data get storage test")

    def test_exact_4096_java_chars_has_empty_terminal_frame(self) -> None:
        text = "a" * 4096
        reply = self.run_frames([self.frame(1, text.encode()), self.frame(1, b"")])
        self.assertEqual(reply, text)

    def test_utf8_codepoint_split_across_frames(self) -> None:
        # 4095 ASCII + one Cyrillic BMP char = 4096 Java chars, but 4097
        # UTF-8 bytes. The first Mojang frame ends inside that character.
        raw = ("a" * 4095 + "Ж").encode()
        self.assertEqual(len(raw), 4097)
        reply = self.run_frames([self.frame(1, raw[:4096]), self.frame(1, raw[4096:] + b" tail")])
        self.assertEqual(reply, "a" * 4095 + "Ж tail")


class OracleMutationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.path = Path(self.temp.name)

    def tearDown(self) -> None:
        self.temp.cleanup()

    def make_engine(self, engine: str, oracle=None) -> runtime.EngineRun:
        engine_run = runtime.EngineRun(
            engine, {"manifest_sha256": "test"}, self.path / "steel", self.path / "vanilla.jar",
            self.path / engine, self.path / (engine + "-out"), 1, oracle, 25585, 25595,
        )
        engine_run.book.group("g", 1)
        return engine_run

    def test_oversize_commands_route_only_when_precompiled(self) -> None:
        steel = self.make_engine("steel", {"observations": {}})
        calls = []
        class Client:
            def command(self, text):
                calls.append(text)
                return "ok"
        steel.client = Client()
        long = "setblock 0 1 0 barrel{" + "a" * 1500 + "}"
        steel.long_commands = {long: "steel_headless:long/c0000"}
        self.assertEqual(steel.command(long), "ok")
        self.assertEqual(calls, ["function steel_headless:long/c0000"])
        with self.assertRaises(ValueError):
            steel.command("x" * 1500)

    def test_tick_barrier_waits_for_gameplay_clock_including_wrap(self) -> None:
        steel = self.make_engine("steel", {"observations": {}})
        values = iter([runtime.TIME_QUERY_MODULUS - 1, 0, 1])
        commands = []
        steel.command_result = lambda command: next(values)
        steel.command = lambda command: commands.append(command) or "ok"
        steel.step_ticks(2)
        self.assertEqual(commands, ["tick step 2"])

    def test_storage_merge_case_rejects_shallow_nested_replacement(self) -> None:
        vanilla = self.make_engine("vanilla")
        vanilla.run_flat_function = lambda function, target: snbt.parse(
            "{done:1b,outer:{keep:7b,replace:2b,added:3b},list:[9b],scalar:{nested:1b}}"
        )
        vanilla.test_storage_merge()
        vanilla.book.finish()
        self.assertEqual(vanilla.book.groups["command_storage_merge"]["status"], runtime.PASS)
        steel = self.make_engine("steel", {"observations": vanilla.book.observations})
        steel.run_flat_function = lambda function, target: snbt.parse(
            "{done:1b,outer:{replace:2b,added:3b},list:[9b],scalar:{nested:1b}}"
        )
        steel.test_storage_merge()
        steel.book.finish()
        self.assertEqual(steel.book.groups["command_storage_merge"]["status"], runtime.FAIL)

    def test_vanilla_bad_fixture_is_oracle_error_not_pass(self) -> None:
        vanilla = self.make_engine("vanilla")
        vanilla.assert_or_compare("g", "case", {"present": False}, False)
        vanilla.book.finish()
        self.assertEqual(vanilla.book.groups["g"]["status"], runtime.ORACLE_ERROR)
        self.assertNotIn("case", vanilla.book.observations)

    def test_mutated_steel_nbt_kind_fails(self) -> None:
        vanilla = self.make_engine("vanilla")
        expected = snbt.parse("{disabled_slots:[I;0,4]}")
        vanilla.assert_or_compare("g", "case", runtime.export_tag(expected), True)
        oracle = {"observations": vanilla.book.observations, "selections": {}}
        steel = self.make_engine("steel", oracle)
        mutated = snbt.parse("{disabled_slots:8}")
        self.assertFalse(steel.assert_or_compare("g", "case", runtime.export_tag(mutated), True))
        steel.book.finish()
        self.assertEqual(steel.book.groups["g"]["status"], runtime.FAIL)

    def test_exact_steel_observation_passes_and_compound_mutation_fails(self) -> None:
        vanilla = self.make_engine("vanilla")
        tag = runtime.export_tag(snbt.parse('{Items:[{Slot:0b,id:"minecraft:diamond",count:1}]}'))
        vanilla.assert_or_compare("g", "case", tag, True)
        steel = self.make_engine("steel", {"observations": vanilla.book.observations})
        self.assertTrue(steel.assert_or_compare("g", "case", json.loads(json.dumps(tag)), True))
        self.assertFalse(steel.compare_observation("g", "missing", tag))

    def test_bad_vanilla_report_propagates_oracle_error(self) -> None:
        vanilla = {"manifest_sha256": "x", "fatal": None, "groups": {"g": {
            "status": runtime.ORACLE_ERROR, "total": 1, "passed": 0, "failed": 0, "oracle_errors": 1,
        }}}
        steel = {"fatal": None, "groups": {"g": {
            "status": runtime.FAIL, "total": 1, "passed": 0, "failed": 1, "oracle_errors": 0, "failures": [],
        }}}
        report = runtime.comparison_report(vanilla, steel)
        self.assertEqual(report["groups"]["g"]["status"], runtime.ORACLE_ERROR)
        self.assertFalse(report["complete_vanilla_parity"])

    def test_single_phase_pass_never_claims_full_suite_parity(self) -> None:
        group = {
            "status": runtime.PASS, "total": 279, "passed": 279,
            "failed": 0, "oracle_errors": 0, "failures": [],
        }
        vanilla = {
            "manifest_sha256": "x", "fatal": None, "scope_limited": True,
            "only_phase": "brewing recipes", "groups": {"brewing_recipes": group},
        }
        steel = {
            "fatal": None, "phase_errors": [], "scope_limited": True,
            "only_phase": "brewing recipes", "groups": {"brewing_recipes": group},
        }
        report = runtime.comparison_report(vanilla, steel)
        self.assertTrue(report["selected_scope_parity"])
        self.assertFalse(report["complete_vanilla_parity"])
        self.assertEqual(report["groups"]["brewing_recipes"]["steel"]["passed"], 279)


class ManifestTests(unittest.TestCase):
    def test_live_manifest_invariants(self) -> None:
        path = Path("/tmp/headless26/manifest.json")
        if not path.exists():
            self.skipTest("volatile 26.3 manifest not downloaded in this environment")
        data = json.loads(path.read_text(encoding="utf-8"))
        counts = data["runtime_case_counts"]
        self.assertEqual(counts["block_states"], 35723)
        self.assertEqual(len({row["spec"] for row in data["block_states"]}), 35723)
        all_specs = {row["spec"] for row in data["block_states"]}
        for row in data["block_states"]:
            self.assertNotEqual(row["spec"], row["negative"])
            self.assertIn(row["negative"], all_specs)
        self.assertEqual(counts["crafter_recipes"], 1265)
        banner_duplicates = [row for row in data["crafting"] if row["type"].endswith("bannerduplicate")]
        self.assertEqual(len(banner_duplicates), 16)
        self.assertTrue(all(row["expected"]["count"] == 2 for row in banner_duplicates))
        book = next(row for row in data["crafting"] if row["id"] == "craft/book_cloning")
        self.assertEqual(book["expected_outputs"], [
            {"id": "minecraft:written_book", "count": 2},
            {"id": "minecraft:written_book", "count": 1},
        ])
        self.assertEqual(counts["deferred_special_crafting"], 1)
        self.assertEqual(data["deferred_special_crafting"][0]["id"], "minecraft:map_extending")
        self.assertEqual(counts["cooking_recipes"], 116)
        self.assertEqual(counts["brewing_recipes"], 279)
        self.assertEqual(data["recipe_audit"]["compiled_non_brewing_expected"], 1763)
        self.assertEqual(data["static_data_audit"], {
            "advancements": 1866, "loot_tables": 1447, "item_tags": 236, "summary_registries": 190,
        })

    def test_every_oversize_fixture_command_is_precompiled(self) -> None:
        path = Path("/tmp/headless26/manifest.json")
        if not path.exists():
            self.skipTest("volatile 26.3 manifest not downloaded in this environment")
        data = json.loads(path.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as temp:
            _, full_index = runtime.build_pack(data, Path(temp) / "pack")
        long_commands = {c for c in runtime.candidate_fixture_commands(data)
                         if len(c.encode()) > runtime.MAX_RCON_COMMAND_BYTES}
        self.assertTrue(long_commands)
        self.assertLessEqual(long_commands, full_index["long_commands"].keys())
        for entity in data["entities"]:
            if entity["summonable"]:
                command = f"summon {entity['entity']} 0 80 0 {snbt.encode(entity['nbt'])}"
                self.assertLessEqual(len(command.encode()), runtime.MAX_RCON_COMMAND_BYTES, entity["id"])

    def test_special_recipe_reject_missing_required_context(self) -> None:
        # A special-recipe generator must not silently return an empty grid.
        with self.assertRaises(ValueError):
            manifest_mod.special_crafting_grid({"type": "minecraft:crafting_special_unknown", "_id": "test"}, None)


if __name__ == "__main__":
    unittest.main(verbosity=2)
