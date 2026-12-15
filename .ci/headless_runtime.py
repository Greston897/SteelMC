#!/usr/bin/env python3
"""Run the 26.3 headless manifest on real Vanilla and Steel, then diff them.

No Minecraft client or synthetic player is connected. Evidence comes from TCP
status, authenticated RCON, datapack functions, exact positive and negative
predicates, bounded server ticks, typed SNBT readback, and a full disk restart.
Vanilla oracle/fixture failures are ORACLE_ERROR, never a Steel pass.
"""
from __future__ import annotations

import argparse
import codecs
from collections import defaultdict
import hashlib
import struct
import json
import math
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import time
import traceback
from typing import Any, Callable, Iterable

import live_server_smoke as smoke
import snbt

ROOT = Path(__file__).resolve().parent.parent
BATCH = 48
TEST_BATCH = 24
PASS = "PASS"
FAIL = "FAIL"
ORACLE_ERROR = "ORACLE_ERROR"
HARNESS_ERROR = "HARNESS_ERROR"
# RconClient reads one 1460-byte read including length/id/type/two NULs.
MAX_RCON_COMMAND_BYTES = 1440
TIME_QUERY_MODULUS = 2_147_483_647


def chunks(values: list[Any], size: int) -> Iterable[tuple[int, list[Any]]]:
    for start in range(0, len(values), size):
        yield start // size, values[start:start + size]


def export_tag(tag: snbt.Tag) -> dict[str, Any]:
    if tag.kind == "compound":
        value = {key: export_tag(child) for key, child in tag.value.items()}
    elif tag.kind in {"list", "byte_array", "int_array", "long_array"}:
        value = [export_tag(child) for child in tag.value]
    else:
        value = tag.value
    return {"kind": tag.kind, "value": value}


def import_tag(data: dict[str, Any]) -> snbt.Tag:
    kind = data["kind"]
    value = data["value"]
    if kind == "compound":
        value = {key: import_tag(child) for key, child in value.items()}
    elif kind in {"list", "byte_array", "int_array", "long_array"}:
        value = [import_tag(child) for child in value]
    return snbt.Tag(kind, value)


def compound_items(tag: snbt.Tag) -> list[dict[str, snbt.Tag]]:
    if tag.kind != "list":
        raise AssertionError(f"Items is {tag.kind}, not list")
    result = []
    for child in tag.value:
        if child.kind != "compound":
            raise AssertionError("non-compound item entry")
        result.append(child.value)
    return result


def item_identity(entry: dict[str, snbt.Tag]) -> tuple[str, int, int]:
    return (
        entry["id"].value,
        entry.get("count", snbt.Tag("int", 1)).number(),
        entry.get("Slot", snbt.Tag("byte", -1)).number(),
    )


class Utf16ChunkCounter:
    """Track Mojang's 4096-UTF-16-unit chunks across split UTF-8 code points."""

    def __init__(self) -> None:
        self.decoder = codecs.getincrementaldecoder("utf-8")()
        self.text: list[str] = []

    def feed(self, payload: bytes) -> bool:
        piece = self.decoder.decode(payload, final=False)
        self.text.append(piece)
        units = len(piece.encode("utf-16-le")) // 2
        pending = self.decoder.getstate()[0]
        if pending:
            # A held 4-byte UTF-8 sequence encodes one surrogate pair (2 Java
            # chars); held 2/3-byte sequences encode one BMP Java char.
            units += 2 if pending[0] >= 0xF0 else 1
        return units < 4096

    def finish(self) -> str:
        self.text.append(self.decoder.decode(b"", final=True))
        return "".join(self.text)


class VanillaRcon(smoke.Rcon):
    """RCON client with Mojang's 4096-Java-char response reassembly."""

    def read_frame(self) -> tuple[int, int, bytes]:
        length = struct.unpack("<i", smoke.exact(self.stream, 4))[0]
        if not 10 <= length <= 2**20:
            raise ValueError(f"invalid RCON frame length {length}")
        data = smoke.exact(self.stream, length)
        if not data.endswith(b"\0\0"):
            raise ValueError("missing RCON terminators")
        ident, kind = struct.unpack("<ii", data[:8])
        return ident, kind, data[8:-2]

    def exchange(self, kind: int, body: str) -> tuple[int, int, str]:
        self.ident += 1
        request_id = self.ident
        data = struct.pack("<ii", request_id, kind) + body.encode("utf-8") + b"\0\0"
        self.stream.sendall(struct.pack("<i", len(data)) + data)
        while True:
            ident, reply_kind, payload = self.read_frame()
            if ident not in (-1, request_id):
                raise ValueError(f"RCON id {ident} != {request_id}")
            if kind == 2 and reply_kind == 0:
                counter = Utf16ChunkCounter()
                while not counter.feed(payload):
                    next_id, next_kind, payload = self.read_frame()
                    if next_id != request_id or next_kind != reply_kind:
                        raise ValueError("mismatched fragmented RCON response")
                return ident, reply_kind, counter.finish()
            return ident, reply_kind, payload.decode("utf-8")


class GroupBook:
    def __init__(self, oracle: bool):
        self.oracle = oracle
        self.groups: dict[str, dict[str, Any]] = {}
        self.observations: dict[str, Any] = {}
        self.selections: dict[str, int] = {}
        self.anomalies: list[dict[str, Any]] = []

    def group(self, name: str, total: int) -> dict[str, Any]:
        return self.groups.setdefault(name, {
            "total": total, "passed": 0, "failed": 0, "oracle_errors": 0,
            "failures": [], "failures_truncated": 0,
        })

    def record(self, group: str, case_id: str, ok: bool, detail: Any = None, oracle_error: bool = False) -> None:
        book = self.groups[group]
        if oracle_error and self.oracle:
            book["oracle_errors"] += 1
            status = ORACLE_ERROR
        elif ok:
            book["passed"] += 1
            status = PASS
        else:
            book["failed"] += 1
            status = FAIL
        if status != PASS:
            row = {"id": case_id, "status": status, "detail": detail}
            if len(book["failures"]) < 250:
                book["failures"].append(row)
            else:
                book["failures_truncated"] += 1
            if len(self.anomalies) < 2000:
                self.anomalies.append({"group": group, **row})

    def finish(self) -> None:
        for book in self.groups.values():
            if book["oracle_errors"]:
                book["status"] = ORACLE_ERROR
            elif book["failed"]:
                book["status"] = FAIL
            elif book["passed"] == book["total"]:
                book["status"] = PASS
            else:
                book["status"] = HARNESS_ERROR


class PackBuilder:
    def __init__(self, root: Path):
        self.root = root
        self.functions = root / "data/steel_headless/function"
        self.functions.mkdir(parents=True)
        (root / "pack.mcmeta").write_text(json.dumps({"pack": {
            "description": "Steel exhaustive 26.3 headless parity",
            "min_format": [121, 0], "max_format": [121, 0],
        }}) + "\n", encoding="utf-8")
        self.count = 0
        self.write("boot_probe", ["data merge storage steel:boot {ready:1b}"])
        self.write("preflight/store", [
            "setblock 2 64 0 minecraft:stone strict",
            "data merge storage steel:preflight_store {done:0b,value:0}",
            "execute store result storage steel:preflight_store value int 1 run setblock 2 64 0 minecraft:granite strict",
            "data merge storage steel:preflight_store {done:1b}",
        ])
        self.write("preflight/nested", [
            "setblock 2 64 0 minecraft:stone strict",
            "data merge storage steel:preflight_nested {done:0b,value:0}",
            "execute store success storage steel:preflight_nested value int 1 run execute if block 2 64 0 minecraft:stone",
            "data merge storage steel:preflight_nested {done:1b}",
        ])
        self.write("storage_merge", [
            "data merge storage steel:merge_probe {done:0b,outer:{keep:7b,replace:1b},list:[1b,2b],scalar:1}",
            "data merge storage steel:merge_probe {outer:{replace:2b,added:3b},list:[9b],scalar:{nested:1b}}",
            "data merge storage steel:merge_probe {done:1b}",
        ])
        self.write("schedule_probe", [
            "data merge storage steel:schedule_probe {done:1b}",
        ])

    def write(self, name: str, lines: list[str]) -> str:
        path = self.functions / (name + ".mcfunction")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("\n".join(lines) + "\n", encoding="utf-8")
        self.count += 1
        return "steel_headless:" + name

    def batch(self, prefix: str, index: int, key: str, lines: list[str]) -> tuple[str, str]:
        body = [f"data merge storage steel:results {{{key}:{{done:0b}}}}", *lines,
                f"data merge storage steel:results {{{key}:{{done:1b}}}}"]
        return self.write(f"{prefix}/b{index:04d}", body), key


def component_barrel_row(case: dict[str, Any], index: int) -> dict[str, Any]:
    return {
        "id": case["id"], "x": index, "y": 222, "z": 0,
        "stack": {
            "id": canonical_stack_id(case["item"]), "count": 1, "Slot": 0,
            "components": {case["component"]: case["value"]},
        },
    }


def barrel_setblock(row: dict[str, Any]) -> str:
    nbt = snbt.encode({"Items": row["stacks"]}) if "stacks" in row else snbt.encode({"Items": [row["stack"]]})
    return f"setblock {row['x']} {row['y']} {row['z']} minecraft:barrel[facing=up]{nbt} strict"


def crafter_setblock(case: dict[str, Any], attempt: int, x: int, y: int, z: int) -> str:
    items, disabled = [], []
    for slot, value in enumerate(case["attempts"][attempt]):
        if value is None:
            disabled.append(slot)
        else:
            items.append(dict(value, Slot=slot))
    nbt = snbt.encode({"Items": items, "disabled_slots": {"$nbt_array": "I", "values": disabled}})
    return f"setblock {x} {y} {z} minecraft:crafter[orientation=up_north,crafting=false,triggered=false]{nbt} strict"


def cooking_fixture(case: dict[str, Any], input_stack: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    if case["block"] == "minecraft:campfire":
        return (
            "minecraft:campfire[facing=north,lit=true,signal_fire=false,waterlogged=false]",
            {
                "Items": [dict(input_stack, Slot=0)],
                "CookingTimes": {"$nbt_array": "I", "values": [0, 0, 0, 0]},
                "CookingTotalTimes": {"$nbt_array": "I", "values": [case["ticks"], 0, 0, 0]},
            },
        )
    return case["block"], {"Items": [dict(input_stack, Slot=0), {"id": "minecraft:coal", "count": 1, "Slot": 1}]}


def candidate_fixture_commands(manifest: dict[str, Any]) -> Iterable[str]:
    for row in [*manifest["item_barrels"], *manifest["potions"], *manifest["enchantments"]]:
        yield barrel_setblock(row)
    persistent = [case for case in manifest["components"] if case["persistent"]]
    for index, case in enumerate(persistent):
        yield barrel_setblock(component_barrel_row(case, index))
    for fixture in manifest["block_entity_fixtures"]:
        yield f"setblock {fixture['x']} {fixture['y']} {fixture['z']} {fixture['block']}{snbt.encode(fixture['nbt'])} strict"
    for case in manifest["crafting"]:
        for attempt in range(len(case["attempts"])):
            yield crafter_setblock(case, attempt, 0, 160, 480)
    for case in manifest["cooking"]:
        for input_stack in case["inputs"]:
            block, nbt = cooking_fixture(case, input_stack)
            yield f"setblock 0 160 480 {block}{snbt.encode(nbt)} strict"
    for case in manifest["brewing"]:
        yield f"setblock 0 160 480 minecraft:brewing_stand{snbt.encode({'Items': case['items'], 'Fuel': 20})} strict"


def build_pack(manifest: dict[str, Any], root: Path) -> tuple[PackBuilder, dict[str, Any]]:
    pack = PackBuilder(root)
    index: dict[str, Any] = {"blocks": [], "blocks_restart": [], "loot": [], "long_commands": {}}
    for batch_index, rows in chunks(manifest["block_states"], BATCH):
        key = f"b{batch_index:04d}"
        lines = []
        for row in rows:
            ordinal = row["ordinal"]
            pos = f"{row['x']} {row['y']} {row['z']}"
            base = f"steel:results {key}.c{ordinal}"
            lines.extend([
                f"execute store result storage {base}p int 1 run setblock {pos} {row['spec']} strict",
                f"execute store success storage {base}v int 1 run execute if block {pos} {row['spec']}",
                f"execute store success storage {base}n int 1 run execute unless block {pos} {row['negative']}",
            ])
        function, _ = pack.batch("blocks/place", batch_index, key, lines)
        index["blocks"].append({"function": function, "key": key, "rows": rows})
        rkey = f"r{batch_index:04d}"
        rlines = []
        for row in rows:
            ordinal = row["ordinal"]
            pos = f"{row['x']} {row['y']} {row['z']}"
            base = f"steel:results {rkey}.c{ordinal}"
            rlines.extend([
                f"execute store success storage {base}v int 1 run execute if block {pos} {row['spec']}",
                f"execute store success storage {base}n int 1 run execute unless block {pos} {row['negative']}",
            ])
        function, _ = pack.batch("blocks/restart", batch_index, rkey, rlines)
        index["blocks_restart"].append({"function": function, "key": rkey, "rows": rows})
    for batch_index, rows in chunks(manifest["loot_tables"], BATCH):
        key = f"l{batch_index:04d}"
        lines = []
        for row in rows:
            base = f"steel:results {key}.c{row['ordinal']}"
            pos = f"{row['x']} {row['y']} {row['z']}"
            lines.extend([
                f"execute store success storage {base}a int 1 run loot insert {pos} loot {row['table']}",
                f"execute store success storage {base}e int 1 run execute if data block {pos} Items[0]",
            ])
        function, _ = pack.batch("loot", batch_index, key, lines)
        index["loot"].append({"function": function, "key": key, "rows": rows})
    for command in sorted(set(candidate_fixture_commands(manifest))):
        if len(command.encode("utf-8")) > MAX_RCON_COMMAND_BYTES:
            index["long_commands"][command] = pack.write(f"long/c{len(index['long_commands']):04d}", [command])
    return pack, index


def steel_worlds() -> str:
    layer = '{block="minecraft:bedrock",height=1}'
    common = f'layers=[{layer}],features=false,lakes=false,structure_overrides=[]'
    return f'''save_path = "saves"
seed = "26"
default_gamemode = "survival"
difficulty = "normal"

[storage]
type = "steel:disk"
[player_storage]
type = "steel:disk"
[domains.minecraft]
default = true
[[domains.minecraft.worlds]]
name = "overworld"
generator = "minecraft:flat"
default = true
config = {{{common}}}
[[domains.minecraft.worlds]]
name = "the_nether"
generator = "minecraft:flat"
config = {{dimension_type="minecraft:the_nether",{common}}}
[[domains.minecraft.worlds]]
name = "the_end"
generator = "minecraft:flat"
config = {{dimension_type="minecraft:the_end",{common}}}
'''


def write_config(root: Path, vanilla: bool, password: str, game_port: int, rcon_port: int) -> None:
    if vanilla:
        (root / "eula.txt").write_text("eula=true\n", encoding="utf-8")
        settings = json.dumps({
            "layers": [{"block": "minecraft:bedrock", "height": 1}],
            "biome": "minecraft:plains", "features": False, "lakes": False,
            "structure_overrides": [],
        }, separators=(",", ":"))
        (root / "server.properties").write_text(
            f"server-port={game_port}\nenable-rcon=true\nrcon.port={rcon_port}\n"
            f"rcon.password={password}\nonline-mode=false\nview-distance=2\nsimulation-distance=2\n"
            "spawn-protection=0\npause-when-empty-seconds=-1\nlevel-seed=26\n"
            "level-type=minecraft\\:flat\n"
            f"generator-settings={settings}\n"
            "generate-structures=false\nmax-tick-time=-1\nsync-chunk-writes=true\n"
            "initial-enabled-packs=vanilla,steel_headless\n",
            encoding="utf-8",
        )
        return
    config = root / "config"
    config.mkdir()
    text = (ROOT / "package-content/config.toml").read_text(encoding="utf-8")
    replacements = {
        "server_port = 25565": f"server_port = {game_port}",
        "port = 25575": f"port = {rcon_port}",
        'password = ""': f'password = "{password}"',
        "view_distance = 10": "view_distance = 2",
        "simulation_distance = 10": "simulation_distance = 2",
        "online_mode = true": "online_mode = false",
        "use_favicon = true": "use_favicon = false",
        "smart_ticking = true": "smart_ticking = false",
    }
    for old, new in replacements.items():
        if text.count(old) != 1:
            raise ValueError(f"config template drift: {old}")
        text = text.replace(old, new)
    (config / "config.toml").write_text(text, encoding="utf-8")
    (config / "worlds.toml").write_text(steel_worlds(), encoding="utf-8")


class EngineRun:
    def __init__(
        self, engine: str, manifest: dict[str, Any], binary: Path | None,
        vanilla_jar: Path | None, workdir: Path, output: Path, startup_timeout: float,
        oracle_report: dict[str, Any] | None, game_port: int, rcon_port: int,
        only_phase: str | None = None,
    ):
        self.engine = engine
        self.vanilla = engine.startswith("vanilla")
        self.manifest = manifest
        self.binary = binary
        self.vanilla_jar = vanilla_jar
        self.root = workdir
        self.output = output
        self.startup_timeout = startup_timeout
        self.oracle = oracle_report
        self.book = GroupBook(self.vanilla)
        self.game_port = game_port
        self.rcon_port = rcon_port
        self.password = secrets.token_hex(24)
        self.process: subprocess.Popen[bytes] | None = None
        self.client: smoke.Rcon | None = None
        self.transcript: list[dict[str, str]] = []
        self.long_commands: dict[str, str] = {}
        self.function_store_ok = True
        self.phase = "setup"
        self.phase_errors: list[dict[str, str]] = []
        self.only_phase = only_phase
        self.fatal: str | None = None

    def boot(self, phase: str) -> None:
        command = (
            ["java", "-Xms512M", "-Xmx2G", "-jar", str(self.vanilla_jar), "nogui"]
            if self.vanilla else [str(self.binary)]
        )
        with (self.output / f"server-{phase}.log").open("wb") as log:
            self.process = subprocess.Popen(
                command, cwd=self.root, stdin=subprocess.DEVNULL,
                stdout=log, stderr=subprocess.STDOUT,
            )
        deadline = time.monotonic() + self.startup_timeout
        last_error = ""
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(f"{self.engine} exited during boot: {self.process.returncode}")
            try:
                client_class = VanillaRcon if self.vanilla else smoke.Rcon
                client = client_class(self.rcon_port, self.password)
                client.stream.settimeout(60)
                client.transcript = self.transcript
                if client.command("list"):
                    self.client = client
                    self.client.command('datapack enable "file/steel_headless"')
                    self.client.command("reload")
                    self.client.command("function steel_headless:boot_probe")
                    self.wait_storage("steel:boot", "ready", timeout=30)
                    self.forceload()
                    return
                client.close()
            except (OSError, EOFError, AssertionError, ValueError) as error:
                last_error = str(error)
            time.sleep(0.4)
        raise TimeoutError(f"{self.engine} RCON/pack not ready: {last_error}")

    def stop(self) -> None:
        assert self.client is not None and self.process is not None
        self.client.command("save-all flush")
        try:
            self.client.command("stop")
        except (EOFError, ConnectionResetError, OSError):
            pass
        self.client.close()
        self.client = None
        code = self.process.wait(timeout=120)
        if code != 0:
            raise RuntimeError(f"unclean {self.engine} shutdown: {code}")
        self.process = None

    def command(self, text: str) -> str:
        assert self.client is not None
        if len(text.encode("utf-8")) > MAX_RCON_COMMAND_BYTES:
            function = self.long_commands.get(text)
            if function is None:
                raise ValueError(f"unregistered {len(text.encode('utf-8'))}-byte RCON command: {text[:160]}")
            reply = self.client.command("function " + function)
            self.transcript.append({"logical_command": text, "via_function": function})
            return reply
        return self.client.command(text)

    def data(self, target: str, path: str | None = None) -> snbt.Tag:
        suffix = " " + path if path else ""
        return snbt.from_reply(self.command(f"data get {target}{suffix}"))

    def wait_storage(self, target: str, path: str, timeout: float = 20) -> None:
        deadline = time.monotonic() + timeout
        last = ""
        while time.monotonic() < deadline:
            try:
                value = self.data("storage " + target, path)
                if value.number() == 1:
                    return
            except (ValueError, TypeError, KeyError) as error:
                last = str(error)
            time.sleep(0.002)
        raise TimeoutError(f"storage barrier {target} {path} not set: {last}")

    def run_function(self, function: str, key: str, timeout: float = 30) -> snbt.Tag:
        reply = self.command("function " + function)
        try:
            self.wait_storage("steel:results", key + ".done", timeout=timeout)
        except TimeoutError as error:
            raw_root = self.command("data get storage steel:results")
            raw_key = self.command(f"data get storage steel:results {key}")
            raise RuntimeError(
                f"function {function} did not complete; reply={reply!r}; "
                f"key_reply={raw_key!r}; root_reply={raw_root[:1600]!r}; "
                f"last_commands={self.transcript[-8:]!r}"
            ) from error
        result = self.data("storage steel:results", key)
        if result.kind != "compound":
            raise RuntimeError(f"bad result compound for {function}")
        return result

    def run_flat_function(self, function: str, target: str, timeout: float = 5) -> snbt.Tag:
        reply = self.command("function " + function)
        try:
            self.wait_storage(target, "done", timeout=timeout)
        except TimeoutError as error:
            raw_root = self.command("data get storage " + target)
            raise RuntimeError(
                f"function {function} did not complete; reply={reply!r}; "
                f"root_reply={raw_root[:1600]!r}; last_commands={self.transcript[-8:]!r}"
            ) from error
        result = self.data("storage " + target)
        if result.kind != "compound":
            raise RuntimeError(f"bad flat result compound for {function}")
        return result

    def forceload(self) -> None:
        commands = [
            "forceload add 0 0 255 159",
            "forceload add -16 -48 287 -16",
            "forceload add -8 -48 "
            f"{max(row['x'] for row in self.manifest['biomes']) + 8} -16",
            "forceload add 256 0 1455 15",
            "forceload add 0 352 767 415",
            "forceload add 768 352 1408 415",
            "forceload add 0 464 144 512",
        ]
        for command in commands:
            self.command(command)
        self.command("forceload query")

    def step_ticks(self, ticks: int) -> None:
        # Observe the gameplay clock rather than wall-clock sleeps: only the
        # frozen poll *after* the Nth world tick can see this value.
        before = self.command_result("time query gametime")
        reply = self.command(f"tick step {ticks}")
        target = (before + ticks) % TIME_QUERY_MODULUS
        deadline = time.monotonic() + max(30, ticks / 100)
        current = before
        while time.monotonic() < deadline:
            current = self.command_result("time query gametime")
            if current == target:
                return
            time.sleep(0.002)
        raise TimeoutError(
            f"game-time barrier not reached after tick step {ticks}: "
            f"before={before}, target={target}, current={current}, reply={reply!r}"
        )

    def setup(self) -> None:
        self.command("difficulty normal")
        self.command("tick freeze")
        # Frozen worlds do no unsolicited gameplay work; the high wall-clock
        # rate only avoids a 50 ms sleep between sequential RCON commands.
        self.command("tick rate 10000")
        # A non-air sentinel makes setblock air a real mutation as well.
        self.command("fill 0 64 0 255 64 99 minecraft:barrier strict")
        self.command("fill 0 64 100 255 64 139 minecraft:barrier strict")
        sentinel = self.manifest["block_states"][0]
        self.command(f"setblock {sentinel['x']} 64 {sentinel['z']} minecraft:stone strict")
        self.command("scoreboard objectives add steel_ci dummy")
        self.command("scoreboard players set probe steel_ci -1")

    def score(self) -> int:
        reply = self.command("scoreboard players get probe steel_ci")
        match = re.search(r"\bprobe has (-?\d+) \[steel_ci\]", reply)
        if not match:
            raise RuntimeError(f"cannot parse exact probe score reply: {reply!r}")
        return int(match.group(1))

    def probe(self, command: str) -> int:
        self.command("scoreboard players set probe steel_ci -1")
        self.command(f"execute store success score probe steel_ci run {command}")
        value = self.score()
        if value not in {-1, 0, 1}:
            raise RuntimeError(f"unexpected success probe value {value} for {command}")
        return value

    def command_result(self, command: str) -> int:
        sentinel = -2_000_000_001
        self.command(f"scoreboard players set probe steel_ci {sentinel}")
        self.command(f"execute store result score probe steel_ci run {command}")
        value = self.score()
        if value == sentinel:
            raise RuntimeError(f"command result was not stored: {command}; {self.transcript[-2:]!r}")
        return value

    def condition(self, condition: str, negate: bool = False) -> bool:
        branch = "unless" if negate else "if"
        self.command("scoreboard players set probe steel_ci 0")
        self.command(
            f"execute {branch} {condition} run scoreboard players set probe steel_ci 1"
        )
        return self.score() == 1

    def assert_or_compare(self, group: str, case_id: str, actual: Any, oracle_ok: bool) -> bool:
        if self.vanilla:
            if not oracle_ok:
                self.book.record(group, case_id, False, actual, oracle_error=True)
                return False
            self.book.observations[case_id] = actual
            self.book.record(group, case_id, True)
            return True
        return self.compare_observation(group, case_id, actual)

    def compare_observation(self, group: str, case_id: str, actual: Any) -> bool:
        if self.vanilla:
            raise AssertionError("Vanilla observations require an explicit oracle assertion")
        expected = self.oracle["observations"].get(case_id)
        if expected is None:
            self.book.record(group, case_id, False, "missing vanilla observation")
            return False
        if isinstance(actual, dict) and actual.get("kind") and isinstance(expected, dict):
            difference = snbt.difference(import_tag(expected), import_tag(actual))
            if difference is None:
                self.book.record(group, case_id, True)
                return True
            self.book.record(group, case_id, False, difference)
            return False
        if actual == expected:
            self.book.record(group, case_id, True)
            return True
        self.book.record(group, case_id, False, {"expected": expected, "actual": actual})
        return False

    def test_function_primitives(self) -> None:
        group = "function_execute_store"
        cases = [
            ("store", "steel_headless:preflight/store", "steel:preflight_store"),
            ("nested_predicate", "steel_headless:preflight/nested", "steel:preflight_nested"),
        ]
        self.book.group(group, len(cases))
        self.function_store_ok = True
        for name, function, target in cases:
            try:
                result = self.run_flat_function(function, target)
                value = result.value.get("value", snbt.Tag("int", 0)).number()
                ok = value == 1
                detail: Any = {"stored_value": value}
            except Exception as error:
                ok, detail = False, str(error)
            self.book.record(group, name, ok, detail, oracle_error=self.vanilla and not ok)
            self.function_store_ok &= ok
        if self.vanilla and not self.function_store_ok:
            raise RuntimeError("Vanilla failed the function/execute-store preflight")

    def test_storage_merge(self) -> None:
        group = "command_storage_merge"
        self.book.group(group, 1)
        actual_tag = self.run_flat_function("steel_headless:storage_merge", "steel:merge_probe")
        expected = snbt.parse(
            "{done:1b,outer:{keep:7b,replace:2b,added:3b},list:[9b],scalar:{nested:1b}}"
        )
        difference = snbt.difference(expected, actual_tag)
        self.assert_or_compare(
            group, "nested_compound_and_list", export_tag(actual_tag), difference is None
        )

    def test_schedule_clock(self) -> None:
        group = "schedule_game_clock"
        self.book.group(group, 1)
        target = "steel:schedule_probe"
        function = "steel_headless:schedule_probe"
        self.command("schedule clear " + function)
        self.command(f"data merge storage {target} {{done:0b}}")
        self.command(f"schedule function {function} 2t replace")
        # Thousands of wall-clock server ticks elapse at rate 10000, but the
        # gameplay clock is frozen and therefore must not release the entry.
        time.sleep(0.15)
        pending = self.data(target, "done").number() == 0
        ran = False
        detail: Any = None
        if pending:
            try:
                self.step_ticks(2)
                self.wait_storage(target, "done", timeout=5)
                ran = True
            except Exception as error:
                detail = str(error)
        actual = {"pending_while_frozen": pending, "ran_after_game_ticks": ran}
        if detail is not None:
            actual["error"] = detail
        self.assert_or_compare(group, "freeze_then_step_2", actual, pending and ran)
        self.command("schedule clear " + function)

    def block_function_dependent(self, group: str, rows: list[dict[str, Any]]) -> bool:
        if self.function_store_ok:
            return False
        for row in rows:
            self.book.record(group, row.get("id", row.get("spec", "unknown")), False, {
                "blocked_by": "function_execute_store",
                "note": "case not executed after the minimal prerequisite failed",
            })
        return True

    def test_blocks(self, batches: list[dict[str, Any]], restart: bool) -> None:
        group = "block_states_restart" if restart else "block_states_place_predicate"
        self.book.group(group, len(self.manifest["block_states"]))
        if self.block_function_dependent(group, self.manifest["block_states"]):
            return
        for batch in batches:
            result = self.run_function(batch["function"], batch["key"])
            values = result.value
            for row in batch["rows"]:
                prefix = f"c{row['ordinal']}"
                placement_ok = restart or values.get(prefix + "p", snbt.Tag("int", 0)).number() == 1
                positive = values.get(prefix + "v", snbt.Tag("int", 0)).number() == 1
                negative = values.get(prefix + "n", snbt.Tag("int", 0)).number() == 1
                ok = placement_ok and positive and negative
                self.book.record(group, row["spec"], ok, {
                    "pos": [row["x"], row["y"], row["z"]], "place": placement_ok,
                    "predicate": positive, "negative_control": negative,
                    "raw": {key[-1]: value.number() for key, value in values.items() if key.startswith(prefix)},
                }, oracle_error=not ok)
            if batch["rows"][-1]["ordinal"] % (BATCH * 50) < BATCH:
                print(f"[{self.engine}] {group} {batch['rows'][-1]['ordinal']}/35723", flush=True)

    def place_barrel(self, row: dict[str, Any]) -> None:
        reply = self.command(barrel_setblock(row))
        if "failed" in reply.lower() or "error" in reply.lower():
            raise RuntimeError(f"barrel placement failed for {row['id']}: {reply}")

    def check_item_barrel(self, row: dict[str, Any], group: str, restart: bool = False, required_component: str | None = None) -> None:
        case_id = row["id"] + ("/restart" if restart else "")
        try:
            items = self.data(f"block {row['x']} {row['y']} {row['z']}", "Items")
            entries = compound_items(items)
            identities = [item_identity(entry) for entry in entries]
            if "expected_ids" in row:
                expected = [(key, 1, slot) for slot, key in enumerate(row["expected_ids"])]
                oracle_ok = identities == expected
            else:
                expected_stack = row["stack"]
                oracle_ok = identities == [(expected_stack["id"], expected_stack.get("count", 1), expected_stack.get("Slot", 0))]
            if oracle_ok and required_component is not None:
                components = entries[0].get("components")
                oracle_ok = bool(
                    components and components.kind == "compound"
                    and required_component in components.value
                )
            exported = export_tag(items)
        except Exception as error:
            self.book.record(group, case_id, False, str(error), oracle_error=True)
            return
        if self.vanilla:
            if not oracle_ok:
                self.book.record(group, case_id, False, {
                    "reason": "vanilla rejected or normalized fixture unexpectedly",
                    "identities": identities, "required_component": required_component,
                }, oracle_error=True)
                return
            self.book.observations[case_id] = exported
            self.book.record(group, case_id, True)
        else:
            self.compare_observation(group, case_id, exported)

    def test_items_and_components(self, restart: bool) -> None:
        suffix = "_restart" if restart else ""
        groups = {
            "items": "item_roundtrip" + suffix,
            "typed": "component_typed_roundtrip" + suffix,
            "default": "component_explicit_default_normalization" + suffix,
            "potions": "potion_item_roundtrip" + suffix,
            "enchantments": "enchanted_book_roundtrip" + suffix,
        }
        self.book.group(groups["items"], len(self.manifest["item_barrels"]))
        persistent = [case for case in self.manifest["components"] if case["persistent"]]
        self.book.group(groups["typed"], sum(case.get("source") == "typed_codec_fixture" for case in persistent))
        self.book.group(groups["default"], sum(case.get("source") == "explicit_default_component_patch" for case in persistent))
        self.book.group(groups["potions"], len(self.manifest["potions"]))
        self.book.group(groups["enchantments"], len(self.manifest["enchantments"]))
        if not restart:
            for row in self.manifest["item_barrels"]:
                self.place_barrel(row)
            for index, case in enumerate(persistent):
                row = component_barrel_row(case, index)
                case["_row"] = row
                self.place_barrel(row)
            for collection in (self.manifest["potions"], self.manifest["enchantments"]):
                for row in collection:
                    self.place_barrel(row)
        for row in self.manifest["item_barrels"]:
            self.check_item_barrel(row, groups["items"], restart)
        for case in persistent:
            row = case.get("_row")
            if row is None:
                row = component_barrel_row(case, persistent.index(case))
            typed = case.get("source") == "typed_codec_fixture"
            self.check_item_barrel(
                row, groups["typed" if typed else "default"], restart,
                case["component"] if typed else None,
            )
        for row in self.manifest["potions"]:
            self.check_item_barrel(row, groups["potions"], restart, "minecraft:potion_contents")
        for row in self.manifest["enchantments"]:
            self.check_item_barrel(row, groups["enchantments"], restart, "minecraft:stored_enchantments")

    def test_block_entities(self, restart: bool) -> None:
        group = "block_entity_nbt_restart" if restart else "block_entity_nbt"
        fixtures = self.manifest["block_entity_fixtures"]
        self.book.group(group, len(fixtures))
        for fixture in fixtures:
            pos = f"{fixture['x']} {fixture['y']} {fixture['z']}"
            if not restart:
                reply = self.command(f"setblock {pos} {fixture['block']}{snbt.encode(fixture['nbt'])} strict")
                if "failed" in reply.lower():
                    self.book.record(group, fixture["id"], False, reply, oracle_error=True)
                    continue
            actual: dict[str, Any] = {}
            try:
                for path in fixture["paths"]:
                    actual[path] = export_tag(self.data("block " + pos, path))
            except Exception as error:
                self.book.record(group, fixture["id"], False, str(error), oracle_error=True)
                continue
            case_id = fixture["id"] + ("/restart" if restart else "")
            if self.vanilla:
                self.book.observations[case_id] = actual
                self.book.record(group, fixture["id"], True)
            else:
                expected = self.oracle["observations"].get(case_id, {})
                differences = {
                    path: snbt.difference(import_tag(expected[path]), import_tag(value))
                    for path, value in actual.items() if path in expected
                }
                differences = {path: diff for path, diff in differences.items() if diff}
                self.book.record(group, fixture["id"], not differences, differences or "missing oracle path")

    def entity_environment(self, case: dict[str, Any]) -> None:
        x, y, z = case["x"], case["y"], case["z"]
        radius = 10 if case["name"] == "ender_dragon" else 2
        self.command(f"fill {x-radius} {y-2} {z-radius} {x+radius} {y+4} {z+radius} minecraft:air strict")
        self.command(f"setblock {x} {y-1} {z} minecraft:barrier strict")
        if case["name"] in {"item_frame", "glow_item_frame", "painting", "shulker", "leash_knot"}:
            for dx, dy, dz in ((1,0,0),(-1,0,0),(0,0,1),(0,0,-1),(0,1,0)):
                self.command(f"setblock {x+dx} {y+dy} {z+dz} minecraft:barrier strict")

    def entity_state(self, case: dict[str, Any], summon: bool) -> dict[str, int | bool]:
        if summon:
            pos = f"{case['x'] + 0.5} {case['y']} {case['z'] + 0.5}"
            nbt = snbt.encode(case["nbt"])
            summoned = self.probe(f"summon {case['entity']} {pos} {nbt}") == 1
        else:
            summoned = True
        selector = f"@e[type={case['entity']},tag={case['tag']},limit=1]"
        present = self.condition(f"entity {selector}")
        wrong = f"@e[type={case['negative_type']},tag={case['tag']},limit=1]"
        negative = self.condition(f"entity {wrong}", negate=True)
        return {"summoned": summoned, "present": present, "negative": negative}

    def test_entities(self, restart: bool = False, after_ticks: bool = False) -> None:
        if restart:
            group = "entity_disk_restart"
            total = sum(case["serializable"] for case in self.manifest["entities"])
            self.book.group("entity_nonserializable_absence", sum(
                case["summonable"] and not case["serializable"] for case in self.manifest["entities"]
            ))
        elif after_ticks:
            group = "entity_tick_survival"
            total = sum(case["serializable"] for case in self.manifest["entities"])
        else:
            group, total = "entity_summon_predicate", len(self.manifest["entities"])
        self.book.group(group, total)
        for case in self.manifest["entities"]:
            if not case["summonable"]:
                if not restart and not after_ticks:
                    pos = f"{case['x']} {case['y']} {case['z']}"
                    accepted = self.probe(f"summon {case['entity']} {pos}") == 1
                    self.assert_or_compare(
                        group, case["id"], {"summon_rejected": not accepted}, not accepted
                    )
                continue
            if not restart and not after_ticks:
                self.entity_environment(case)
            state = self.entity_state(case, summon=not restart and not after_ticks)
            summon_phase = not restart and not after_ticks
            ok = state["present"] and state["negative"] and (not summon_phase or state["summoned"])
            case_id = case["id"] + ("/restart" if restart else "/ticks" if after_ticks else "")
            if not case["serializable"] and (restart or after_ticks):
                # can_serialize=false is a separate lifecycle assertion: the
                # entity may be live now, but must not reappear from disk NBT.
                if restart:
                    self.assert_or_compare(
                        "entity_nonserializable_absence", case_id,
                        {"absent_after_restart": not state["present"]}, not state["present"],
                    )
                continue
            if self.vanilla:
                if not ok:
                    self.book.record(group, case_id, False, state, oracle_error=True)
                else:
                    self.book.observations[case_id] = state
                    self.book.record(group, case_id, True)
            else:
                self.compare_observation(group, case_id, state)

    def test_gamerules(self, restart: bool) -> None:
        group = "gamerules_restart" if restart else "gamerules_set_query"
        rules = self.manifest["gamerules"]
        self.book.group(group, len(rules))
        for rule in rules:
            name = rule["rule"]
            if not restart:
                self.command(f"gamerule {name} {str(rule['changed']).lower()}")
                expected = rule["changed"]
                case_id = rule["id"]
                field = "query_result"
            else:
                expected = rule["persisted"]
                case_id = rule["id"] + "/restart"
                field = "persisted_result"
            actual = self.command_result(f"gamerule {name}")
            expected_result = int(expected) if rule["type"] == "bool" else expected
            ok = actual == expected_result
            self.assert_or_compare(group, case_id, {field: actual}, ok)
            if not restart and rule["persisted"] != rule["changed"]:
                self.command(f"gamerule {name} {str(rule['persisted']).lower()}")

    def test_biomes(self, restart: bool) -> None:
        group = "biomes_restart" if restart else "biomes_fill_predicate"
        rows = self.manifest["biomes"]
        self.book.group(group, len(rows))
        for row in rows:
            pos = f"{row['x']} {row['y']} {row['z']}"
            # `/forceload add` only submits tickets. Synchronously materialize
            # the FULL chunk before reading or editing its biome palette;
            # otherwise the first newly generated chunk can still be replaced
            # by the tail of the asynchronous generation pipeline.
            scratch = f"{row['x']} {row['y'] - 1} {row['z']}"
            self.command(f"setblock {scratch} minecraft:barrier strict")
            self.command(f"setblock {scratch} minecraft:air strict")
            if not restart:
                # `execute if biome` uses BiomeManager's seed-dependent quart
                # offset. Fill the surrounding quart cells as well; a single
                # boundary cell can leave the queried block in its old biome.
                x, y, z = row["x"], row["y"], row["z"]
                area = f"{x - 4} {y - 4} {z - 4} {x + 4} {y + 4} {z + 4}"
                changed = self.command_result(f"fillbiome {area} {row['biome']}") > 0
            else:
                changed = True
            positive = self.condition(f"biome {pos} {row['biome']}")
            negative = self.condition(f"biome {pos} {row['negative']}", negate=True)
            actual = {"changed": changed, "positive": positive, "negative": negative}
            case_id = row["id"] + ("/restart" if restart else "")
            if not all(actual.values()):
                actual["last_commands"] = self.transcript[-9:]
            self.assert_or_compare(group, case_id, actual, all(actual[key] for key in ("changed", "positive", "negative")))

    def test_effects(self, restart: bool) -> None:
        group = "effects_restart" if restart else "effects_apply_nbt"
        rows = self.manifest["effects"]
        persistent = [row for row in rows if not row["instantaneous"]]
        selected = persistent if restart else rows
        self.book.group(group, len(selected))
        if not restart:
            for row in rows:
                x, y, z = row["x"], row["y"], row["z"]
                self.command(f"setblock {x} {y-1} {z} minecraft:barrier strict")
                self.command(
                    f'summon minecraft:pig {x + 0.5} {y} {z + 0.5} '
                    f'{{Tags:["{row["tag"]}"],NoAI:1b,NoGravity:1b,PersistenceRequired:1b,Invulnerable:1b}}'
                )
        for row in selected:
            selector = f"@e[type=minecraft:pig,tag={row['tag']},limit=1]"
            if not restart:
                applied = self.probe(f"effect give {selector} {row['effect']} 6000 0 true") == 1
            else:
                applied = True
            active = self.condition(
                f'data entity {selector} {{active_effects:[{{id:"{row["effect"]}"}}]}}'
            )
            actual = {"applied": applied, "active": active}
            case_id = row["id"] + ("/restart" if restart else "")
            if self.vanilla:
                expected_active = not row["instantaneous"]
                if not applied or active != expected_active:
                    self.book.record(group, case_id, False, actual, oracle_error=True)
                else:
                    self.book.observations[case_id] = actual
                    self.book.record(group, case_id, True)
            else:
                self.compare_observation(group, case_id, actual)

    def test_loot(self, batches: list[dict[str, Any]]) -> None:
        group = "loot_table_command_context"
        self.book.group(group, len(self.manifest["loot_tables"]))
        if self.block_function_dependent(group, self.manifest["loot_tables"]):
            return
        self.command("fill 0 226 0 1446 226 0 minecraft:barrel strict")
        for batch in batches:
            result = self.run_function(batch["function"], batch["key"]).value
            for row in batch["rows"]:
                prefix = f"c{row['ordinal']}"
                accepted = result.get(prefix + "a", snbt.Tag("int", 0)).number() == 1
                nonempty = result.get(prefix + "e", snbt.Tag("int", 0)).number() == 1
                actual = {"accepted": accepted, "nonempty_observation": nonempty, "context": row["context"]}
                # Acceptance is normative; one random roll's emptiness is kept
                # as an observation, not a false deterministic equality gate.
                if self.vanilla:
                    self.book.observations[row["id"]] = actual
                    self.book.record(group, row["id"], True)
                else:
                    expected = self.oracle["observations"].get(row["id"])
                    ok = expected is not None and accepted == expected["accepted"]
                    detail = actual if ok else {"expected": expected, "actual": actual}
                    if ok and nonempty != expected["nonempty_observation"]:
                        detail = {"note": "random non-emptiness differs; acceptance matches", **actual}
                    self.book.record(group, row["id"], ok, detail)

    def craft_layout(self, case: dict[str, Any], attempt: int, slot_index: int, cleanup: bool = False) -> tuple[int, int, int]:
        x, y, z = slot_index * 5, 160, 480
        if cleanup:
            self.command(f"fill {x-1} {y-1} {z-1} {x+1} {y+2} {z+1} minecraft:air strict")
            return x, y, z
        self.command(f"setblock {x} {y+1} {z} minecraft:barrel[facing=up] strict")
        self.command(crafter_setblock(case, attempt, x, y, z))
        self.command(f"setblock {x} {y-1} {z} minecraft:redstone_block replace")
        return x, y, z

    def run_craft_case(self, case: dict[str, Any], attempt: int, slot_index: int = 0) -> dict[str, Any]:
        x, y, z = self.craft_layout(case, attempt, slot_index)
        self.step_ticks(12)
        output = self.data(f"block {x} {y+1} {z}", "Items")
        remaining = self.data(f"block {x} {y} {z}", "Items")
        self.craft_layout(case, attempt, slot_index, cleanup=True)
        return {"output": export_tag(output), "remaining": export_tag(remaining)}

    def test_crafting(self) -> None:
        group = "crafter_recipes"
        rows = self.manifest["crafting"]
        self.book.group(group, len(rows))
        for index, case in enumerate(rows):
            selected = 0 if self.vanilla else self.oracle["selections"].get(case["id"], 0)
            attempts = range(len(case["attempts"])) if self.vanilla else [selected]
            last_error = ""
            for attempt in attempts:
                try:
                    actual = self.run_craft_case(case, attempt)
                    output_entries = compound_items(import_tag(actual["output"]))
                    identities = [item_identity(entry)[:2] for entry in output_entries]
                    expected = [
                        (canonical_stack_id(entry["id"]), entry.get("count", 1))
                        for entry in case.get("expected_outputs", [case["expected"]])
                    ]
                    oracle_ok = identities == expected
                except Exception as error:
                    last_error = str(error)
                    continue
                if self.vanilla and not oracle_ok:
                    last_error = f"attempt {attempt}: expected {expected}, got {identities}"
                    continue
                if self.vanilla:
                    self.book.selections[case["id"]] = attempt
                    self.book.observations[case["id"]] = actual
                    self.book.record(group, case["id"], True)
                else:
                    self.compare_nbt_pair(group, case["id"], actual)
                break
            else:
                self.book.record(group, case["id"], False, last_error or "no valid attempt", oracle_error=self.vanilla)
            if (index + 1) % 100 == 0:
                print(f"[{self.engine}] crafting {index + 1}/{len(rows)}", flush=True)

    def compare_nbt_pair(self, group: str, case_id: str, actual: dict[str, Any]) -> bool:
        expected = self.oracle["observations"].get(case_id)
        if expected is None:
            self.book.record(group, case_id, False, "missing vanilla observation")
            return False
        differences = {
            key: snbt.difference(import_tag(expected[key]), import_tag(value))
            for key, value in actual.items() if key in expected
        }
        differences = {key: diff for key, diff in differences.items() if diff}
        self.book.record(group, case_id, not differences, differences or "missing observation field")
        return not differences

    def run_cooking_case(self, case: dict[str, Any], input_stack: dict[str, Any]) -> dict[str, Any]:
        x, y, z = 0, 160, 480
        self.command(f"fill {x-2} {y-2} {z-2} {x+2} {y+4} {z+2} minecraft:air strict")
        self.command(f"setblock {x} {y-1} {z} minecraft:barrier strict")
        campfire = case["block"] == "minecraft:campfire"
        if campfire:
            self.command("kill @e[type=minecraft:item,x=-2,y=158,z=478,dx=4,dy=6,dz=4]")
        block, nbt = cooking_fixture(case, input_stack)
        self.command(f"setblock {x} {y} {z} {block}{snbt.encode(nbt)} strict")
        self.step_ticks(case["ticks"] + 2 if campfire else case["ticks"])
        items_tag = self.data(f"block {x} {y} {z}", "Items")
        dropped = []
        if campfire:
            # Item positions are randomized slightly by Vanilla. Compare the
            # complete typed Item component payload, not its random Motion/Pos.
            selector = "@e[type=minecraft:item,x=-2,y=158,z=478,dx=4,dy=6,dz=4,limit=1]"
            found = self.probe(f"execute if entity {selector}")
            if found:
                dropped.append(export_tag(self.data(f"entity {selector}", "Item")))
        self.command("kill @e[type=minecraft:item,x=-2,y=158,z=478,dx=4,dy=6,dz=4]")
        self.command(f"setblock {x} {y} {z} minecraft:air strict")
        return {"items": export_tag(items_tag), "dropped": dropped}

    def test_cooking(self) -> None:
        group = "cooking_recipes"
        rows = self.manifest["cooking"]
        self.book.group(group, len(rows))
        for case in rows:
            try:
                selected = 0 if self.vanilla else self.oracle["selections"].get(case["id"], 0)
                inputs = enumerate(case["inputs"]) if self.vanilla else [(selected, case["inputs"][selected])]
                last_error = ""
                for choice, input_stack in inputs:
                    try:
                        actual = self.run_cooking_case(case, input_stack)
                        entries = compound_items(import_tag(actual["items"]))
                        expected = (canonical_stack_id(case["expected"]["id"]), case["expected"].get("count", 1))
                        if case["block"] == "minecraft:campfire":
                            dropped = actual["dropped"]
                            outputs = [
                                (tag["value"]["id"]["value"], tag["value"].get("count", {"value": 1})["value"])
                                for tag in dropped
                            ]
                            oracle_ok = outputs == [expected] and not entries
                        else:
                            outputs = [item_identity(entry)[:2] for entry in entries if entry.get("Slot", snbt.Tag("byte", -1)).number() == 2]
                            oracle_ok = outputs == [expected]
                    except Exception as error:
                        last_error = f"{type(error).__name__}: {error}"
                        continue
                    if self.vanilla and not oracle_ok:
                        last_error = f"input {choice}: expected {expected}, output {outputs}"
                        continue
                    if self.vanilla:
                        self.book.selections[case["id"]] = choice
                        self.book.observations[case["id"]] = actual
                        self.book.record(group, case["id"], True)
                    else:
                        self.compare_nbt_pair(group, case["id"], actual)
                    break
                else:
                    self.book.record(group, case["id"], False, last_error, oracle_error=self.vanilla)
            except Exception:
                detail = traceback.format_exc(limit=8)
                print(f"[{self.engine}] cooking case {case['id']} failed:\n{detail}", flush=True)
                self.book.record(
                    group, case["id"], False,
                    {"traceback": detail, "last_commands": self.transcript[-6:]},
                    oracle_error=self.vanilla,
                )

    def test_brewing(self) -> None:
        group = "brewing_recipes"
        rows = self.manifest["brewing"]
        self.book.group(group, len(rows))
        x, y, z = 0, 160, 480
        for index, case in enumerate(rows):
            try:
                self.command(f"setblock {x} {y} {z} minecraft:brewing_stand{snbt.encode({'Items': case['items'], 'Fuel': 20})} strict")
                self.step_ticks(case["ticks"])
                items = self.data(f"block {x} {y} {z}", "Items")
                fuel = self.data(f"block {x} {y} {z}", "Fuel")
                actual = {"items": export_tag(items), "fuel": export_tag(fuel)}
                if self.vanilla:
                    entries = compound_items(items)
                    potion_slots = [entry for entry in entries if entry.get("Slot", snbt.Tag("byte", -1)).number() == 0]
                    expected_id = canonical_stack_id(case["expected"]["id"])
                    ok = len(potion_slots) == 1 and potion_slots[0]["id"].value == expected_id
                    if ok:
                        self.book.observations[case["id"]] = actual
                    self.book.record(group, case["id"], ok, {
                        "expected": expected_id,
                        "actual": [item_identity(entry) for entry in entries],
                    }, oracle_error=not ok)
                else:
                    self.compare_nbt_pair(group, case["id"], actual)
                self.command(f"setblock {x} {y} {z} minecraft:air strict")
            except Exception as error:
                self.book.record(group, case["id"], False, str(error), oracle_error=self.vanilla)
            if (index + 1) % 50 == 0:
                print(f"[{self.engine}] brewing {index + 1}/{len(rows)}", flush=True)

    def execute(self, pack_index: dict[str, Any]) -> dict[str, Any]:
        self.long_commands = pack_index["long_commands"]
        self.root.mkdir(parents=True, exist_ok=True)
        self.output.mkdir(parents=True, exist_ok=True)
        write_config(self.root, self.vanilla, self.password, self.game_port, self.rcon_port)
        started = time.monotonic()
        try:
            self.boot("first")
            status = smoke.status(self.game_port)
            if status["players"]["online"] != 0 or status["version"]["protocol"] != 777:
                raise AssertionError(f"unexpected status {status}")
            self.setup()
            phases: list[tuple[str, Callable[[], None]]] = [
                ("function store preflight", self.test_function_primitives),
                ("command storage merge", self.test_storage_merge),
                ("schedule gameplay clock", self.test_schedule_clock),
                ("block placement + predicates", lambda: self.test_blocks(pack_index["blocks"], False)),
                ("items and components", lambda: self.test_items_and_components(False)),
                ("block entity NBT", lambda: self.test_block_entities(False)),
                ("gamerules", lambda: self.test_gamerules(False)),
                ("biomes", lambda: self.test_biomes(False)),
                ("entity summon", lambda: self.test_entities(False)),
                ("entity ticks", lambda: self.entity_tick_phase()),
                ("effects", lambda: self.test_effects(False)),
                ("loot contexts", lambda: self.test_loot(pack_index["loot"])),
                ("crafter recipes", self.test_crafting),
                ("cooking recipes", self.test_cooking),
                ("brewing recipes", self.test_brewing),
            ]
            if self.only_phase is not None:
                phases = [row for row in phases if row[0] == self.only_phase]
                if not phases:
                    raise ValueError(f"unknown phase {self.only_phase!r}")
            for name, callback in phases:
                self.phase = name
                print(f"[{self.engine}] phase: {name}", flush=True)
                try:
                    callback()
                except Exception as error:
                    if self.vanilla:
                        raise
                    detail = f"{type(error).__name__}: {error}"
                    self.phase_errors.append({"phase": name, "error": detail})
                    print(f"[{self.engine}] PHASE_ERROR {name}: {detail}", flush=True)
            self.phase = "save + restart"
            self.stop()
            self.boot("restart")
            self.command("tick freeze")
            self.command("tick rate 10000")
            restart_phases = [] if self.only_phase is not None else [
                ("block restart", lambda: self.test_blocks(pack_index["blocks_restart"], True)),
                ("item/component restart", lambda: self.test_items_and_components(True)),
                ("block entity restart", lambda: self.test_block_entities(True)),
                ("gamerule restart", lambda: self.test_gamerules(True)),
                ("biome restart", lambda: self.test_biomes(True)),
                ("entity restart", lambda: self.test_entities(restart=True)),
                ("effect restart", lambda: self.test_effects(True)),
            ]
            for name, callback in restart_phases:
                self.phase = name
                print(f"[{self.engine}] phase: {name}", flush=True)
                try:
                    callback()
                except Exception as error:
                    if self.vanilla:
                        raise
                    detail = f"{type(error).__name__}: {error}"
                    self.phase_errors.append({"phase": name, "error": detail})
                    print(f"[{self.engine}] PHASE_ERROR {name}: {detail}", flush=True)
            self.stop()
        except Exception as error:
            self.fatal = f"{self.phase}: {type(error).__name__}: {error}"
            print(f"[{self.engine}] FATAL {self.fatal}", file=sys.stderr, flush=True)
        finally:
            if self.client is not None:
                self.client.close()
                self.client = None
            if self.process is not None and self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait(timeout=10)
        self.book.finish()
        report = {
            "schema": 1, "engine": self.engine, "manifest_sha256": self.manifest["manifest_sha256"],
            "scope": "real server; zero connected players; TCP/RCON/functions/ticks/disk restart",
            "scope_limited": self.only_phase is not None,
            "only_phase": self.only_phase,
            "seconds": round(time.monotonic() - started, 3),
            "fatal": self.fatal, "phase_errors": self.phase_errors, "groups": self.book.groups,
            "observations": self.book.observations, "selections": self.book.selections,
            "anomalies": self.book.anomalies,
        }
        (self.output / "results.json").write_text(json.dumps(report, separators=(",", ":")) + "\n", encoding="utf-8")
        (self.output / "commands.json").write_text(json.dumps(self.transcript, separators=(",", ":")) + "\n", encoding="utf-8")
        return report

    def entity_tick_phase(self) -> None:
        self.step_ticks(2)
        self.test_entities(after_ticks=True)


def smoke_subset(manifest: dict[str, Any], per_group: int = 4) -> dict[str, Any]:
    """Runner-only smoke subset. The artifact is explicitly marked non-exhaustive."""
    result = json.loads(json.dumps(manifest))
    for key in ("block_states", "item_barrels", "loot_tables", "potions", "enchantments", "biomes", "gamerules", "effects"):
        result[key] = result[key][:per_group]
    result["components"] = result["components"][:per_group] + [case for case in manifest["components"] if not case["persistent"]]
    for key in ("entities", "crafting", "cooking", "brewing"):
        rows = manifest[key]
        head = rows[:max(1, per_group // 2)]
        tail = rows[-max(1, per_group // 2):]
        if key == "entities":
            tail += [row for row in rows if row["name"] in {"player", "leash_knot", "tnt", "area_effect_cloud", "ender_dragon"}]
        if key == "crafting":
            tail += [row for row in rows if "special" in row["type"] or row["id"].endswith("map_cloning")]
        if key == "cooking":
            tail += [row for row in rows if row["block"] == "minecraft:campfire"][:2]
        seen, selected = set(), []
        for row in head + tail:
            if row["id"] not in seen:
                selected.append(row)
                seen.add(row["id"])
        result[key] = selected
    # Keep smoke entities spatially disjoint after subsampling. Item barrels
    # retain their original forceloaded coordinates.
    for index, row in enumerate(result["entities"]):
        row["x"] = index * 12
    result["smoke_subset"] = True
    result["manifest_sha256"] = "SMOKE-SUBSET-NOT-EXHAUSTIVE"
    return result


def canonical_stack_id(value: str) -> str:
    return value if ":" in value else "minecraft:" + value


def gamerule_reply_matches(reply: str, name: str, expected: str) -> bool:
    # Both engines localize this as "Gamerule <name> is currently: <value>".
    # Match the complete suffix so 'true' cannot match an error echoing input.
    for line in reply.splitlines():
        lowered = line.strip().lower()
        marker = name.lower()
        if marker in lowered and lowered.endswith(": " + expected):
            return True
        if lowered == f"{marker} = {expected}":
            return True
    return False


def comparison_report(vanilla: dict[str, Any], steel: dict[str, Any]) -> dict[str, Any]:
    groups = {}
    for name, vgroup in vanilla["groups"].items():
        sgroup = steel["groups"].get(name)
        if vgroup["status"] != PASS:
            status = ORACLE_ERROR
        elif steel["fatal"] or sgroup is None:
            status = HARNESS_ERROR
        else:
            status = sgroup["status"]
        groups[name] = {
            "status": status, "vanilla": {key: vgroup[key] for key in ("total", "passed", "failed", "oracle_errors")},
            "steel": None if sgroup is None else {key: sgroup[key] for key in ("total", "passed", "failed", "oracle_errors")},
            "failure_examples": [] if sgroup is None else sgroup["failures"][:25],
        }
    failed = [name for name, group in groups.items() if group["status"] != PASS]
    selected_scope_parity = (
        bool(groups) and not failed and not vanilla["fatal"]
        and not steel["fatal"] and not steel.get("phase_errors")
    )
    scope_limited = vanilla.get("scope_limited", False) or steel.get("scope_limited", False)
    return {
        "schema": 1, "minecraft": "26.3", "manifest_sha256": vanilla["manifest_sha256"],
        "zero_players": True,
        "scope_limited": scope_limited,
        "only_phase": vanilla.get("only_phase"),
        "selected_scope_parity": selected_scope_parity,
        "complete_vanilla_parity": selected_scope_parity and not scope_limited,
        "vanilla_fatal": vanilla["fatal"], "steel_fatal": steel["fatal"],
        "steel_phase_errors": steel.get("phase_errors", []),
        "groups": groups, "non_passing_groups": failed,
        "evidence_boundary": {
            "proved": "headless server command/tick/NBT/disk behavior for emitted cases",
            "not_proved": "rendering, sound audibility, input packets, player-only menus and player-context mechanics",
            "transient_components": "3 network-only components are gated by Rust codec tests, not fake disk roundtrips",
            "map_extending": "requires pre-existing MapItemSavedData; separate world fixture/client evidence",
        },
    }


def write_summary(path: Path, manifest: dict[str, Any], vanilla: dict[str, Any], steel: dict[str, Any], comparison: dict[str, Any]) -> None:
    lines = [
        "# Exhaustive Minecraft 26.3 headless parity", "",
        f"- Manifest SHA-256: `{manifest['manifest_sha256']}`",
        f"- Official block-state cross-check: **{manifest['summary_validation']['summary_block_states']}**, domain mismatches: **0**",
        f"- Vanilla runtime: **{vanilla['seconds']} s**; Steel runtime: **{steel['seconds']} s**",
        f"- Selected-scope parity: **{comparison['selected_scope_parity']}**",
        f"- Complete parity for the full headless suite: **{comparison['complete_vanilla_parity']}**",
        f"- Scope-limited run: **{comparison['scope_limited']}** ({comparison['only_phase'] or 'all phases'})",
        f"- Connected Minecraft players: **0**", "",
        "| Group | Vanilla | Steel | Cases | Steel passed |",
        "|---|---|---|---:|---:|",
    ]
    for name, row in comparison["groups"].items():
        steel_cases = row["steel"]["passed"] if row["steel"] else 0
        lines.append(f"| `{name}` | {row['vanilla'] and 'PASS' if row['status'] != ORACLE_ERROR else ORACLE_ERROR} | {row['status']} | {row['vanilla']['total']} | {steel_cases} |")
    # Keep the complete table and representative diffs below report.py's
    # 50,000-character recoverable-comment ceiling; artifacts retain everything.
    lines.extend(["", "## First Vanilla oracle anomalies", ""])
    if not vanilla["anomalies"]:
        lines.append("None in the executed oracle scope.")
    for row in vanilla["anomalies"][:20]:
        detail = json.dumps(row["detail"], ensure_ascii=False)
        lines.append(f"- `{row['group']}` `{row['id']}`: {detail[:600]}")
    lines.extend(["", "## First Steel anomalies", ""])
    if not steel["anomalies"]:
        lines.append("None in the executed headless scope.")
    for row in steel["anomalies"][:40]:
        detail = json.dumps(row["detail"], ensure_ascii=False)
        lines.append(f"- `{row['group']}` `{row['id']}`: {detail[:700]}")
    if vanilla["fatal"]:
        lines.extend(["", "## Vanilla fatal", "", "```", vanilla["fatal"], "```"])
    if steel["fatal"]:
        lines.extend(["", "## Steel fatal", "", "```", steel["fatal"], "```"])
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--pack", type=Path, required=True, help="generated template pack directory")
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--vanilla-jar", type=Path, required=True)
    parser.add_argument("--workdir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--startup-timeout", type=float, default=240)
    parser.add_argument("--game-port", type=int, default=25585)
    parser.add_argument("--rcon-port", type=int, default=25595)
    parser.add_argument("--engine", choices=["both", "vanilla", "steel"], default="both")
    parser.add_argument("--smoke-subset", type=int, default=0, help="runner diagnostics only; never exhaustive evidence")
    parser.add_argument("--only-phase", help="run one named phase across its complete manifest; never full-suite evidence")
    args = parser.parse_args()
    if args.only_phase and args.smoke_subset:
        parser.error("--only-phase and --smoke-subset are mutually exclusive")
    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    if args.smoke_subset:
        manifest = smoke_subset(manifest, args.smoke_subset)
    args.workdir.mkdir(parents=True, exist_ok=False)
    if args.pack.exists():
        shutil.rmtree(args.pack)
    pack, pack_index = build_pack(manifest, args.pack)
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "pack-index.json").write_text(json.dumps({
        "functions": pack.count,
        "blocks": [{key: value for key, value in row.items() if key != "rows"} for row in pack_index["blocks"]],
        "loot_batches": len(pack_index["loot"]),
    }, indent=2) + "\n", encoding="utf-8")
    vanilla_report = None
    steel_report = None
    if args.engine in {"both", "vanilla"}:
        vanilla_work = args.workdir / "vanilla"
        pack_target = vanilla_work / "world/datapacks/steel_headless"
        pack_target.parent.mkdir(parents=True)
        shutil.copytree(args.pack, pack_target)
        vanilla_report = EngineRun(
            "vanilla-26.3", manifest, None, args.vanilla_jar.resolve(), vanilla_work,
            args.output / "vanilla", args.startup_timeout, None, args.game_port, args.rcon_port,
            args.only_phase,
        ).execute(pack_index)
        print(json.dumps({"engine": "vanilla", "fatal": vanilla_report["fatal"],
                          "groups": {k: v["status"] for k, v in vanilla_report["groups"].items()}}, indent=2), flush=True)
    if args.engine in {"both", "steel"}:
        if vanilla_report is None:
            vanilla_report = json.loads((args.output / "vanilla/results.json").read_text(encoding="utf-8"))
        steel_work = args.workdir / "steel"
        pack_target = steel_work / "saves/datapacks/steel_headless"
        pack_target.parent.mkdir(parents=True)
        shutil.copytree(args.pack, pack_target)
        steel_report = EngineRun(
            "steel", manifest, args.binary.resolve(), None, steel_work,
            args.output / "steel", args.startup_timeout, vanilla_report, args.game_port, args.rcon_port,
            args.only_phase,
        ).execute(pack_index)
        comparison = comparison_report(vanilla_report, steel_report)
        (args.output / "comparison.json").write_text(json.dumps(comparison, indent=2) + "\n", encoding="utf-8")
        write_summary(args.output / "summary.md", manifest, vanilla_report, steel_report, comparison)
        print(json.dumps({"selected_scope_parity": comparison["selected_scope_parity"],
                          "complete": comparison["complete_vanilla_parity"],
                          "scope_limited": comparison["scope_limited"],
                          "non_passing_groups": comparison["non_passing_groups"]}, indent=2), flush=True)
        if not comparison["selected_scope_parity"]:
            sys.exit(1)
    elif vanilla_report and (vanilla_report["fatal"] or any(g["status"] != PASS for g in vanilla_report["groups"].values())):
        sys.exit(1)


if __name__ == "__main__":
    main()
