#!/usr/bin/env python3
"""Unit tests for datapack live comparison probe accounting."""

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

HERE = Path(__file__).resolve().parent


def _load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


probe = _load_module("datapack_live_probe", "datapack_live_probe.py")
compare_mod = _load_module("compare_datapack_probe", "compare_datapack_probe.py")


def _make_report(engine, overrides=None):
    overrides = overrides or {}
    rows = []
    for case_id in probe.CASE_IDS:
        row = {"name": case_id, "status": "passed"}
        row.update(overrides.get(case_id, {}))
        rows.append(row)
    return {"schema": 1, "engine": engine, "results": rows}


class DatapackLiveProbeAccountingTests(unittest.TestCase):
    def test_write_pack_creates_26_3_pack_metadata_and_function(self):
        with tempfile.TemporaryDirectory() as tmp:
            pack_root = Path(tmp) / "test"
            fn_path = probe.write_pack(pack_root)
            meta = json.loads((pack_root / "pack.mcmeta").read_text(encoding="utf-8"))
            self.assertEqual(meta["pack"]["min_format"], [121, 0])
            self.assertEqual(meta["pack"]["max_format"], [121, 0])
            self.assertEqual(
                fn_path.read_text(encoding="utf-8"),
                "scoreboard players set probe ci 101\n",
            )

    def test_has_score_matches_exact_line(self):
        self.assertTrue(probe.has_score("probe has 101 [ci]", 101))
        self.assertTrue(probe.has_score("info\n  probe has 202 [ci]  \n", 202))
        self.assertFalse(probe.has_score("probe has 1010 [ci]", 101))
        self.assertFalse(probe.has_score("No score for probe", 0))

    def test_compare_matches_when_both_engines_pass_all_cases(self):
        report = compare_mod.compare(
            _make_report("steel"),
            _make_report("vanilla-26.3"),
        )
        self.assertEqual(report["schema"], 1)
        self.assertFalse(report["complete_vanilla_parity"])
        self.assertEqual(len(report["results"]), len(probe.CASE_IDS))
        self.assertTrue(
            all(row["result"] == "matched_assertions" for row in report["results"])
        )

    def test_compare_rejects_different_created_metadata_observations(self):
        steel = _make_report(
            "steel",
            {"create_writes_26_3_metadata": {"detail": {"pack": {"min_format": 49}}}},
        )
        vanilla = _make_report(
            "vanilla-26.3",
            {"create_writes_26_3_metadata": {"detail": {"pack": {"min_format": 121}}}},
        )
        report = compare_mod.compare(steel, vanilla)
        outcomes = {row["name"]: row["result"] for row in report["results"]}
        self.assertEqual(
            outcomes["create_writes_26_3_metadata"], "mismatched_observations"
        )

    def test_compare_retains_blocked_and_failed_cases_distinctly(self):
        steel = _make_report(
            "steel",
            {
                "reload_modified_function": {"status": "failed", "reason": "stale"},
                "disable_stops_function": {"status": "blocked", "reason": "prereq"},
            },
        )
        vanilla = _make_report(
            "vanilla-26.3",
            {
                "enable_restores_function": {"status": "failed", "reason": "boom"},
                "disabled_selection_survives_restart": {
                    "status": "blocked",
                    "reason": "prereq",
                },
            },
        )
        report = compare_mod.compare(steel, vanilla)
        outcomes = {row["name"]: row["result"] for row in report["results"]}
        self.assertEqual(outcomes["startup_directory_function"], "matched_assertions")
        self.assertEqual(outcomes["reload_modified_function"], "steel_failed")
        self.assertEqual(outcomes["disable_stops_function"], "blocked_steel")
        self.assertEqual(outcomes["enable_restores_function"], "invalid_reference")
        self.assertEqual(
            outcomes["disabled_selection_survives_restart"], "blocked_reference"
        )

    def test_compare_rejects_invalid_provenance_or_incomplete_inventory(self):
        with self.assertRaises(ValueError):
            compare_mod.compare(
                _make_report("wrong-engine"),
                _make_report("vanilla-26.3"),
            )
        incomplete = _make_report("steel")
        incomplete["results"].pop()
        with self.assertRaises(ValueError):
            compare_mod.compare(incomplete, _make_report("vanilla-26.3"))
        unknown_status = _make_report(
            "steel", {"startup_directory_function": {"status": "skipped"}}
        )
        with self.assertRaises(ValueError):
            compare_mod.compare(unknown_status, _make_report("vanilla-26.3"))


if __name__ == "__main__":
    unittest.main()
