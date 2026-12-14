#!/usr/bin/env python3
"""Run the specialized F-23 scenarios against official Vanilla 26.3 and Steel.

The same pinned Azalea 26.3 protocol client drives both servers. Vanilla must
pass first and becomes the behavioral reference. This is NOT the official
rendered Minecraft client: models, lid pixels, audible output, visual GUI
layout and F3 remain explicit human-live work.
"""
import argparse
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import re
import select
import secrets
import subprocess
import time
import uuid

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
_spec = importlib.util.spec_from_file_location('live_server_smoke', HERE / 'live_server_smoke.py')
smoke = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(smoke)

CHESTS = [
    'copper_chest',
    'exposed_copper_chest',
    'weathered_copper_chest',
    'oxidized_copper_chest',
    'waxed_copper_chest',
    'waxed_exposed_copper_chest',
    'waxed_weathered_copper_chest',
    'waxed_oxidized_copper_chest',
]
OBSERVER_NAME = 'f23_sound_obs'
PLATFORM_Y = -63
GROUND_Y = PLATFORM_Y + 1
CHEST_Y = PLATFORM_Y + 2

NEXT_AGE = {
    'copper_chest': 'exposed_copper_chest',
    'exposed_copper_chest': 'weathered_copper_chest',
    'weathered_copper_chest': 'oxidized_copper_chest',
}
SOUND_PREFIXES = (
    'minecraft:block.copper_chest',
    'minecraft:block.copper.',
    'minecraft:item.honeycomb.',
    'minecraft:item.axe.',
)
TRANSFORM_SOUND_IDS = {
    'wax': 'minecraft:item.honeycomb.wax_on',
    'scrape': 'minecraft:item.axe.wax_off',
    'rewax': 'minecraft:item.honeycomb.wax_on',
}
# Vanilla ContainerOpenersCounter.recheckOpeners republishes a chest's current
# lid count every five ticks while its menu is open. Those heartbeats can land
# in any capture window of the same session, depending on server tick alignment.
LID_SESSIONS = (
    ('open_empty', ('shift_diamond',), 'close'),
    ('existing_open', ('existing_shift',), 'existing_close'),
    ('double_open', ('double_shift',), 'double_close'),
    ('east_open', (), 'east_close'),
    ('west_open', (), 'west_close'),
    ('reconnect_open', (), 'reconnect_close'),
    ('reinsert_open', ('reinsert_shift',), 'reinsert_close'),
    ('initial_open', ('initial_shift',), 'initial_close'),
    ('honeycomb_on_waxed', (), 'honeycomb_on_waxed_close'),
    ('waxed_open', (), 'waxed_close'),
    ('final_open', (), 'final_close'),
    ('gate_open', ('gate_held',), 'gate_close'),
)
CHEST_HINGE_STEMS = {
    'copper_chest': 'block.copper_chest',
    'exposed_copper_chest': 'block.copper_chest',
    'weathered_copper_chest': 'block.copper_chest_weathered',
    'oxidized_copper_chest': 'block.copper_chest_oxidized',
}


def namespaced(short):
    return short if ':' in short else f'minecraft:{short}'


def xyz(pos):
    return ' '.join(str(v) for v in pos)


def pos_text(pos):
    return ','.join(str(v) for v in pos)


def stack_nbt(slot, item, count):
    return f'{{Items:[{{Slot:{slot}b,count:{count},id:"{namespaced(item)}"}}]}}'


def block_id(state):
    return state.split('[', 1)[0] if state else None


def expected_hinge_sound(block, opening):
    chest_id = block_id(block) or ''
    namespace, separator, short = chest_id.partition(':')
    unwaxed = short.removeprefix('waxed_')
    if namespace != 'minecraft' or not separator or short not in CHESTS:
        raise AssertionError(f'unknown copper chest block event variant: {block!r}')
    action = 'open' if opening else 'close'
    return f'minecraft:{CHEST_HINGE_STEMS[unwaxed]}.{action}'


def prop(state, name):
    if not state or '[' not in state:
        return None
    for entry in state.split('[', 1)[1].rstrip(']').split(','):
        key, sep, value = entry.partition('=')
        if sep and key == name:
            return value
    return None


class EngineServer:
    def __init__(self, engine, root, output, vanilla_jar=None, steel_binary=None):
        self.engine = engine
        self.root = root.resolve()
        self.output = output.resolve()
        self.vanilla_jar = vanilla_jar.resolve() if vanilla_jar else None
        self.steel_binary = steel_binary.resolve() if steel_binary else None
        self.output.mkdir(parents=True, exist_ok=False)
        self.root.mkdir(parents=True, exist_ok=False)
        self.password = secrets.token_hex(24)
        self.process = None
        self.rcon = None
        self.transcript = []
        self.assertions = []
        self.observations = []
        self.cases = {}
        self.phase = 0
        self._configure()

    def _configure(self):
        def offline_op(name):
            identity = uuid.UUID(bytes=hashlib.md5(f'OfflinePlayer:{name}'.encode()).digest(), version=3)
            return {'uuid': str(identity), 'name': name,
                    'level': 4, 'bypassesPlayerLimit': False}

        ops = json.dumps([offline_op('flintmc_testbot'), offline_op(OBSERVER_NAME)], indent=2)
        if self.engine == 'vanilla':
            (self.root / 'eula.txt').write_text('eula=true\n')
            (self.root / 'ops.json').write_text(ops)
            generator = json.dumps({
                'layers': [{'block': 'minecraft:air', 'height': 1}],
                'biome': 'minecraft:plains',
            }, separators=(',', ':'))
            (self.root / 'server.properties').write_text(
                'server-port=25585\nenable-rcon=true\nrcon.port=25595\n'
                f'rcon.password={self.password}\nonline-mode=false\n'
                'view-distance=6\nsimulation-distance=6\nspawn-protection=0\n'
                'pause-when-empty-seconds=-1\nallow-flight=true\n'
                'level-type=minecraft:flat\n'
                f'generator-settings={generator}\n'
            )
            return
        config = self.root / 'config'
        config.mkdir()
        text = (REPO / 'package-content/config.toml').read_text()
        replacements = {
            'server_port = 25565': 'server_port = 25585',
            'port = 25575': 'port = 25595',
            'password = ""': f'password = "{self.password}"',
            'view_distance = 10': 'view_distance = 6',
            'simulation_distance = 10': 'simulation_distance = 6',
            'online_mode = true': 'online_mode = false',
            'encryption = true': 'encryption = false',
            'allow_flight = false': 'allow_flight = true',
            'use_favicon = true': 'use_favicon = false',
        }
        for old, new in replacements.items():
            if text.count(old) != 1:
                raise RuntimeError(f'Steel config anchor changed: {old}')
            text = text.replace(old, new)
        (config / 'config.toml').write_text(text)
        worlds = (REPO / 'package-content/worlds.toml').read_text()
        old = 'name = "overworld"\ngenerator = "minecraft:overworld"\ndefault = true\n'
        new = ('name = "overworld"\ngenerator = "minecraft:flat"\ndefault = true\n'
               '[domains.minecraft.worlds.config]\n'
               'layers = [{ block = "minecraft:air", height = 1 }]\n'
               'structure_overrides = []\n')
        if worlds.count(old) != 1:
            raise RuntimeError('Steel overworld config anchor changed')
        (config / 'worlds.toml').write_text(worlds.replace(old, new))
        global_dir = self.root / 'saves/global'
        global_dir.mkdir(parents=True)
        (global_dir / 'ops.json').write_text(ops)

    def boot(self, initialize):
        self.phase += 1
        log_path = self.output / f'server-{self.phase}.log'
        command = (['java', '-Xms512M', '-Xmx2G', '-jar', str(self.vanilla_jar), 'nogui']
                   if self.engine == 'vanilla' else [str(self.steel_binary)])
        with log_path.open('wb') as log:
            self.process = subprocess.Popen(command, cwd=self.root, stdin=subprocess.DEVNULL,
                                            stdout=log, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + 240
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(f'{self.engine} exited during boot ({self.process.returncode}); see {log_path}')
            try:
                candidate = smoke.Rcon(25595, self.password)
                candidate.transcript = self.transcript
                if candidate.command('list'):
                    self.rcon = candidate
                    break
                candidate.close()
            except (OSError, EOFError):
                time.sleep(0.4)
        else:
            raise TimeoutError(f'{self.engine} did not become RCON-ready; see {log_path}')
        self.ensure_probe()
        # Vanilla 26.3 has no legacy always-loaded spawn chunk guarantee here.
        # FillCommand validates both corners with getLoadedBlockPos, so pin the
        # complete 8x6-chunk test area before any world mutation on either engine.
        self.ensure_test_chunks()
        if initialize:
            self.initialize_world()

    def ensure_probe(self):
        if smoke.probe_reply(self.cmd('scoreboard players get probe ci', allow_error=True)):
            return
        # On a restart the objective normally already exists; on a fresh world
        # both creation and marker initialization are required before `check`.
        self.cmd('scoreboard objectives add ci dummy', allow_error=True)
        self.cmd('scoreboard players set probe ci 731')
        if not smoke.probe_reply(self.cmd('scoreboard players get probe ci')):
            raise AssertionError(f'{self.engine}: failed to initialize the RCON probe')

    def ensure_test_chunks(self):
        self.cmd('forceload add -64 -48 63 47')
        for pos in [(-56, -40), (56, 40)]:
            self.check(f'loaded {pos[0]} {PLATFORM_Y} {pos[1]}', wait=120)

    def cmd(self, command, allow_error=False):
        reply = self.rcon.command(command)
        if not allow_error:
            lowered = reply.lower()
            markers = ('unknown or incomplete', 'unknown command', 'unknown block',
                       'incorrect argument', 'an unexpected error', 'permission',
                       'invalid player data', 'cannot parse', 'parse error')
            if any(marker in lowered for marker in markers):
                raise AssertionError(f'{self.engine} command failed: {command}\n{reply}')
        return reply

    def initialize_world(self):
        self.cmd(f'fill -56 {PLATFORM_Y} -40 56 {PLATFORM_Y} 40 minecraft:stone')
        self.check(f'block 0 {PLATFORM_Y} 0 minecraft:stone', wait=120)
        for rule, value in [
            ('advance_time', 'false'), ('advance_weather', 'false'),
            ('spawn_mobs', 'false'), ('mob_griefing', 'false'),
            ('random_tick_speed', '0'),
        ]:
            self.cmd(f'gamerule {rule} {value}')
        self.cmd('difficulty normal')
        self.cmd('time set noon')
        self.cmd('weather clear')
        self.cmd(f'setworldspawn 0 {GROUND_Y} 0')

    def stop(self):
        if self.rcon is not None:
            try:
                self.cmd('save-all', allow_error=True)
                self.rcon.command('stop')
            except (EOFError, ConnectionResetError, OSError):
                pass
            try:
                self.rcon.close()
            except OSError:
                pass
            self.rcon = None
        if self.process is not None:
            try:
                code = self.process.wait(timeout=90)
                if code != 0:
                    raise RuntimeError(f'{self.engine} unclean shutdown: {code}')
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
                raise
            finally:
                self.process = None

    def abort(self):
        if self.rcon is not None:
            try:
                self.rcon.close()
            except OSError:
                pass
            self.rcon = None
        if self.process is not None and self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        self.process = None

    def check(self, condition, wait=30, expected=True):
        deadline = time.monotonic() + wait
        last = ''
        branch = 'if' if expected else 'unless'
        while time.monotonic() < deadline:
            last = self.cmd(f'execute {branch} {condition} run scoreboard players get probe ci')
            if smoke.probe_reply(last):
                return
            time.sleep(0.05 if wait <= 5 else 0.15)
        raise AssertionError(f'{self.engine}: condition not satisfied: {condition}; last={last!r}')

    def observe(self, condition, seconds=1.0, expected=True):
        deadline = time.monotonic() + seconds
        branch = 'if' if expected else 'unless'
        while True:
            reply = self.cmd(f'execute {branch} {condition} run scoreboard players get probe ci')
            if not smoke.probe_reply(reply):
                raise AssertionError(f'{self.engine}: unstable condition {condition}: {reply!r}')
            if time.monotonic() >= deadline:
                return
            time.sleep(0.1)

    def record_check(self, case, name, condition, wait=30, expected=True):
        self.check(condition, wait=wait, expected=expected)
        self.assertions.append({'case': case, 'name': name, 'passed': True})

    def record_observation(self, case, name, command):
        reply = self.cmd(command)
        self.observations.append({'case': case, 'name': name, 'command': command, 'reply': reply})
        return reply

    def entity_count(self, kind, origin, radius=6):
        self.cmd('scoreboard players set f23_count ci 0')
        x, y, z = origin
        selector = f'@e[type={namespaced(kind)},x={x},y={y},z={z},distance=..{radius}]'
        self.cmd(f'execute as {selector} run scoreboard players add f23_count ci 1')
        reply = self.cmd('scoreboard players get f23_count ci')
        match = re.search(r'f23_count has (-?\d+) \[ci\]', reply)
        if not match:
            raise AssertionError(f'unrecognized entity count reply: {reply!r}')
        return int(match.group(1))

    def prepare_single(self, pos, pedestal=True):
        x, y, z = pos
        self.cmd(f'fill {x} {y} {z} {x} {y + 2} {z} minecraft:air')
        if pedestal:
            self.cmd(f'setblock {x} {y - 1} {z} minecraft:stone')

    def prepare_pair(self, west, east):
        for pos in (west, east):
            self.prepare_single(pos)

    def binary_pins(self, client_binary):
        data = {
            'git_head': subprocess.check_output(
                ['git', '-C', str(REPO), 'rev-parse', 'HEAD'], text=True,
            ).strip(),
            'client_sha256': hashlib.sha256(client_binary.resolve().read_bytes()).hexdigest(),
            'azalea_rev': 'b18059bd055ede990472e45ac86fc24cb37a346b',
            'client_rust_toolchain': 'nightly-2026-11-24',
        }
        if self.engine == 'vanilla':
            data['vanilla_jar_sha1'] = hashlib.sha1(self.vanilla_jar.resolve().read_bytes()).hexdigest()
            data['steel_sha256'] = None
        else:
            data['vanilla_jar_sha1'] = None
            data['steel_sha256'] = hashlib.sha256(self.steel_binary.resolve().read_bytes()).hexdigest()
        return data

    def save_manifest(self, status, error=None, client_binary=None):
        pins = self.binary_pins(client_binary) if client_binary is not None else None
        if pins is not None:
            (self.output / 'pins.json').write_text(json.dumps(pins, indent=2))
        payload = {
            'schema': 1,
            'engine': self.engine,
            'pins': pins,
            'status': status,
            'protocol_client': 'Azalea b18059bd055ede990472e45ac86fc24cb37a346b (26.3)',
            'human_live': 'NOT RUN',
            'cases': self.cases,
            'assertions': self.assertions,
            'observations': self.observations,
            'error': error,
        }
        (self.output / 'manifest.json').write_text(json.dumps(payload, indent=2))
        (self.output / 'rcon-transcript.json').write_text(json.dumps(self.transcript, indent=2))
        diagnostic = {
            'engine': self.engine,
            'status': status,
            'error': error,
            'transcript_entries': len(self.transcript),
            'first_entries': self.transcript[:16],
            'last_entries': self.transcript[-8:],
            'completed_cases': list(self.cases),
            'failed_assertions': [a for a in self.assertions if not a.get('passed')],
        }
        (self.output / 'diagnostic-summary.json').write_text(json.dumps(diagnostic, indent=2))


class ClientRunner:
    def __init__(self, binary, engine):
        self.binary = str(binary.resolve())
        self.engine = engine
        self.log_dir = engine.output / 'client-logs'
        self.log_dir.mkdir()

    def command(self, case, mode, args, output):
        command = [self.binary, mode, '--server', '127.0.0.1:25585', '--output', str(output)]
        for key, value in args.items():
            command.extend([f'--{key}', str(value)])
        safe = re.sub(r'[^A-Za-z0-9_.-]+', '_', case)
        return command, self.log_dir / f'{safe}.stdout.log', self.log_dir / f'{safe}.stderr.log'

    def validate(self, case, output, code, stdout_path, stderr_path):
        try:
            return self._validate(case, output, code, stdout_path, stderr_path)
        except BaseException as error:
            self.engine.assertions.append({
                'case': case,
                'name': 'client_protocol_validation',
                'passed': False,
                'error': str(error),
            })
            failure = {'case': case, 'error': str(error)}
            if output.exists():
                try:
                    failure['client_output'] = json.loads(output.read_text())
                except (OSError, json.JSONDecodeError) as parse_error:
                    failure['client_output_error'] = str(parse_error)
            (self.engine.output / 'failed-case.json').write_text(json.dumps(failure, indent=2))
            raise

    def _validate(self, case, output, code, stdout_path, stderr_path):
        stderr = stderr_path.read_text(errors='replace') if stderr_path.exists() else ''
        stdout = stdout_path.read_text(errors='replace') if stdout_path.exists() else ''
        # Azalea logs packet decoder failures without necessarily terminating
        # the client. They invalidate protocol evidence even on exit code zero.
        decoder_error = 'Error reading packet' in stderr or 'panicked at' in stderr
        if code != 0 or decoder_error or not output.exists():
            raise AssertionError(f'{self.engine.engine} client case {case} failed '
                                 f'(exit {code}, decoder_error={decoder_error})\n'
                                 f'stdout:\n{stdout[-3000:]}\nstderr:\n{stderr[-5000:]}')
        data = json.loads(output.read_text())
        if data.get('error') or data.get('schema') != 1:
            raise AssertionError(f'{case}: invalid client evidence: {data}')
        if data.get('human_live') != 'NOT RUN':
            raise AssertionError(f'{case}: protocol client mislabeled human-live evidence')
        for assertion in validate_packet_semantics(case, data):
            self.engine.assertions.append({'case': case, **assertion})
        self.engine.cases[case] = str(output.relative_to(self.engine.output))
        print(f'[{self.engine.engine}] PASS {case}', flush=True)
        return data

    def run(self, case, mode, **args):
        output = self.engine.output / 'cases' / f'{case}.json'
        output.parent.mkdir(parents=True, exist_ok=True)
        command, stdout_path, stderr_path = self.command(case, mode, args, output)
        with stdout_path.open('w') as stdout, stderr_path.open('w') as stderr:
            result = subprocess.run(command, cwd=self.engine.root, stdout=stdout, stderr=stderr,
                                    text=True, timeout=120, check=False)
        return self.validate(case, output, result.returncode, stdout_path, stderr_path)

    @staticmethod
    def _wait_marker(process, marker, stdout_parts, timeout=120):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise AssertionError(f'interactive client exited {process.returncode} before {marker}')
            ready, _, _ = select.select([process.stdout], [], [], min(0.5, deadline - time.monotonic()))
            if not ready:
                continue
            line = process.stdout.readline()
            if not line:
                continue
            stdout_parts.append(line)
            if line.strip() == marker:
                return
        raise TimeoutError(f'timed out waiting for {marker}')

    def interactive(self, case, mode, args, controller):
        output = self.engine.output / 'cases' / f'{case}.json'
        output.parent.mkdir(parents=True, exist_ok=True)
        command, stdout_path, stderr_path = self.command(case, mode, args, output)
        stdout_parts = []
        with stderr_path.open('w') as stderr:
            process = subprocess.Popen(command, cwd=self.engine.root, stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, stderr=stderr, text=True, bufsize=1)
            try:
                self._wait_marker(process, 'F23_READY', stdout_parts)
                controller(process, stdout_parts)
                remaining, _ = process.communicate(timeout=120)
                stdout_parts.append(remaining)
                code = process.returncode
            except BaseException:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                stdout_path.write_text(''.join(stdout_parts))
                raise
        stdout_path.write_text(''.join(stdout_parts))
        return self.validate(case, output, code, stdout_path, stderr_path)


def packet_near_targets(packet, targets):
    if packet['packet'] == 'block_event':
        return [list(map(int, target)) for target in targets].count(packet['pos']) > 0
    if packet['packet'] == 'sound':
        if not packet['sound'].startswith(SOUND_PREFIXES):
            return False
        x, y, z = packet['pos']
        for tx, ty, tz in targets:
            if math.dist((x, y, z), (tx + 0.5, ty + 0.5, tz + 0.5)) <= 2.0:
                return True
    return False


def canonical_packet(packet):
    kind = packet['packet']
    if kind == 'open_screen':
        return {'packet': kind, 'menu': packet['menu'], 'title': packet['title']}
    if kind == 'container_set_content':
        return {'packet': kind, 'items': packet['items'], 'carried': packet['carried']}
    if kind == 'block_event':
        return {key: packet[key] for key in ('packet', 'pos', 'action_id', 'action_parameter', 'block')}
    if kind == 'block_update':
        return {key: packet[key] for key in ('packet', 'pos', 'block')}
    if kind == 'sound':
        return {
            'packet': kind,
            'sound': packet['sound'],
            'source': packet['source'],
            'observer': packet.get('observer'),
            'raw_pos': packet['raw_pos'],
            'volume': round(packet['volume'], 5),
            # Pitch and seed are intentionally random in Vanilla; raw values stay in the artifact.
        }
    raise ValueError(f'packet kind {kind} is not part of strict differential comparison')


def expected_open_phase(phase):
    return 'open' in phase or phase == 'honeycomb_on_waxed'


def is_lid_event(packet, targets):
    return (packet['packet'] == 'block_event' and packet_near_targets(packet, targets)
            and packet['action_id'] == 1)


def lid_identity(packet):
    return tuple(packet['pos']), packet['block']


def validate_lid_sessions(case, data, targets):
    phase_roles = {}
    closed_seen = {}
    for opening, intermediate, closing in LID_SESSIONS:
        session_phases = (opening, *intermediate, closing)
        present = [phase for phase in session_phases if phase in data['packets']]
        if not present:
            continue
        if opening not in present or closing not in present:
            raise AssertionError(f'{case}: incomplete lid session {session_phases}: {present}')
        opened = {
            lid_identity(packet) for packet in data['packets'][opening]
            if is_lid_event(packet, targets) and packet['action_parameter'] == 1
        }
        closed_seen[opening] = set()
        phase_roles[opening] = ('open', opening, opened)
        for phase in intermediate:
            phase_roles[phase] = ('held', opening, opened)
        phase_roles[closing] = ('close', opening, opened)

    for phase, packets in data['packets'].items():
        for packet in packets:
            if packet['packet'] != 'block_event' or not packet_near_targets(packet, targets):
                continue
            if packet['action_id'] != 1 or phase not in phase_roles:
                raise AssertionError(f'{case}/{phase}: unexpected chest block event {packet}')
            role, opening, opened = phase_roles[phase]
            parameter = packet['action_parameter']
            identity = lid_identity(packet)
            if role == 'open' and parameter != 1:
                raise AssertionError(f'{case}/{phase}: expected lid count 1, got {parameter}')
            if role == 'held' and (parameter != 1 or identity not in opened):
                raise AssertionError(f'{case}/{phase}: unmatched lid heartbeat {packet}')
            if role == 'close':
                if identity not in opened or parameter not in (0, 1):
                    raise AssertionError(f'{case}/{phase}: unmatched lid-close event {packet}')
                if parameter == 0:
                    closed_seen[opening].add(identity)

    for opening, closed in closed_seen.items():
        opened = phase_roles[opening][2]
        if closed != opened:
            raise AssertionError(
                f'{case}: incomplete lid-close set for {opening}: '
                f'expected={sorted(opened)}, observed={sorted(closed)}'
            )
    return phase_roles


def connected_chest_pos(pos, facing, chest_type):
    # Vanilla ChestBlockEntity.getConnectedDirection: LEFT=clockwise,
    # RIGHT=counter-clockwise around Y.
    offsets = {
        ('north', 'left'): (1, 0), ('east', 'left'): (0, 1),
        ('south', 'left'): (-1, 0), ('west', 'left'): (0, -1),
        ('north', 'right'): (-1, 0), ('west', 'right'): (0, 1),
        ('south', 'right'): (1, 0), ('east', 'right'): (0, -1),
    }
    try:
        dx, dz = offsets[facing, chest_type]
    except KeyError as error:
        raise AssertionError(f'invalid double chest facing/type: {facing}/{chest_type}') from error
    return [pos[0] + dx, pos[1], pos[2] + dz]


def chest_session_targets(case, data):
    targets = [list(map(int, target)) for target in data['scenario']['targets']]
    if data['mode'] == 'inspect' and data['scenario'].get('size') == 54:
        if len(targets) != 1:
            raise AssertionError(f'{case}: double-chest inspect requires one clicked target')
        pos = targets[0]
        state = data.get('blocks', {}).get('_'.join(map(str, pos)))
        if block_id(state) not in {namespaced(variant) for variant in CHESTS}:
            raise AssertionError(f'{case}: missing authoritative clicked chest state: {state!r}')
        connected = connected_chest_pos(pos, prop(state, 'facing'), prop(state, 'type'))
        targets.append(connected)
    return targets


def expected_hinge_raw_pos(case, phase, opened):
    positions = [pos for pos, _block in opened]
    blocks = {block for _pos, block in opened}
    if len(blocks) != 1 or len(positions) not in (1, 2):
        raise AssertionError(f'{case}/{phase}: invalid opened chest geometry {sorted(opened)}')
    if len(positions) == 2:
        a, b = positions
        if a[1] != b[1] or sum(abs(x - y) for x, y in zip(a, b)) != 1:
            raise AssertionError(f'{case}/{phase}: non-adjacent double chest halves {positions}')
    return [
        round((sum(pos[axis] for pos in positions) / len(positions) + 0.5) * 8)
        for axis in range(3)
    ]


def validate_packet_semantics(case, data):
    targets = chest_session_targets(case, data)
    phase_roles = validate_lid_sessions(case, data, targets)
    assertions = []
    hinge_evidence = {}

    def check_lid(phase, packets, parameter, opening):
        action = 'open' if opening else 'close'
        lid = [p for p in packets if p['packet'] == 'block_event' and packet_near_targets(p, targets)
               and p['action_id'] == 1 and p['action_parameter'] == parameter]
        sounds = [p for p in packets if p['packet'] == 'sound' and packet_near_targets(p, targets)
                  and p['sound'].startswith('minecraft:block.copper_chest')
                  and p['sound'].endswith(f'.{action}')]
        if not lid or not sounds:
            raise AssertionError(f'{case}/{phase}: missing protocol lid-{action} event or hinge sound')
        all_hinge_sounds = [
            p for p in packets if p['packet'] == 'sound' and packet_near_targets(p, targets)
            and p['sound'].startswith('minecraft:block.copper_chest')
        ]
        if len(sounds) != 1 or len(all_hinge_sounds) != 1:
            raise AssertionError(
                f'{case}/{phase}: expected exactly one hinge Sound for this chest session; '
                f'observed_packets={json.dumps(packets, sort_keys=True)}'
            )
        _role, _opening, opened = phase_roles[phase]
        expected_raw_pos = expected_hinge_raw_pos(case, phase, opened)
        sound = sounds[0]
        if (sound['source'] != 'Blocks' or sound['raw_pos'] != expected_raw_pos
                or sound['volume'] != 0.5
                or not 0.9 <= sound['pitch'] <= 1.0):
            raise AssertionError(
                f'{case}/{phase}: expected Blocks hinge Sound at {expected_raw_pos} '
                f'with volume=0.5 and pitch in [0.9, 1.0]; observed={sound}'
            )
        expected = sorted({expected_hinge_sound(p.get('block'), opening) for p in lid})
        observed = sorted({p['sound'] for p in sounds})
        if observed != expected:
            raise AssertionError(
                f'{case}/{phase}: expected variant-specific hinge IDs {expected}, observed {observed}'
            )
        hinge_evidence[f'{phase}:{action}'] = {'expected': expected, 'observed': observed}

    if data['mode'] == 'transform':
        original = data['scenario'].get('original')
        if original not in {namespaced(variant) for variant in CHESTS}:
            raise AssertionError(f'{case}: unknown original transform variant {original!r}')
        if data['scenario'].get('sound_observer') != OBSERVER_NAME:
            raise AssertionError(f'{case}: transform evidence lacks the independent sound observer')
        waxed_original = original.startswith('minecraft:waxed_')
        required = ('scrape', 'rewax') if waxed_original else ('wax', 'scrape')
        missing = [phase for phase in required if phase not in data['packets']]
        if missing:
            raise AssertionError(f'{case}: missing required transform phases {missing}')

    for phase, packets in data['packets'].items():
        if phase in phase_roles and phase_roles[phase][0] == 'held':
            repeated_sounds = [
                p for p in packets if p['packet'] == 'sound' and packet_near_targets(p, targets)
                and p['sound'].startswith('minecraft:block.copper_chest')
            ]
            if repeated_sounds:
                raise AssertionError(f'{case}/{phase}: lid recheck repeated a hinge Sound')
        opens = [p for p in packets if p['packet'] == 'open_screen']
        if expected_open_phase(phase) and len(opens) != 1:
            raise AssertionError(f'{case}/{phase}: expected one OpenScreen, got {len(opens)}')
        if opens:
            contents = [p for p in packets if p['packet'] == 'container_set_content']
            if not contents:
                raise AssertionError(f'{case}/{phase}: OpenScreen without ContainerSetContent')
            check_lid(phase, packets, 1, True)
        if phase in TRANSFORM_SOUND_IDS:
            expected = (data['scenario']['unwaxed'] if phase == 'scrape'
                        else data['scenario']['waxed'])
            updates = [p for p in packets if p['packet'] == 'block_update'
                       and p['pos'] in targets]
            if (not updates or any(p.get('block', '').split('[', 1)[0] != expected
                                   for p in updates)):
                raise AssertionError(
                    f'{case}/{phase}: expected authoritative {expected} block update(s); '
                    f'observed_packets={json.dumps(packets, sort_keys=True)}'
                )
            expected_sound = TRANSFORM_SOUND_IDS[phase]
            action_sounds = [
                p for p in packets if p['packet'] == 'sound' and packet_near_targets(p, targets)
                and p['sound'].startswith(('minecraft:item.honeycomb.', 'minecraft:item.axe.'))
            ]
            if (len(action_sounds) != 1
                    or action_sounds[0]['sound'] != expected_sound
                    or action_sounds[0]['source'] != 'Blocks'
                    or action_sounds[0]['volume'] != 1.0
                    or action_sounds[0]['pitch'] != 1.0
                    or action_sounds[0].get('observer') != OBSERVER_NAME):
                raise AssertionError(
                    f'{case}/{phase}: expected one {expected_sound} observer Sound packet '
                    f'with volume/pitch 1.0; '
                    f'observed_packets={json.dumps(packets, sort_keys=True)}'
                )
            assertions.append({
                'name': f'{phase}_sound_id', 'passed': True,
                'expected': expected_sound, 'observer': OBSERVER_NAME,
            })
        if phase == 'gate_held':
            heartbeats = [p for p in packets if is_lid_event(p, targets)
                          and p['action_parameter'] == 1]
            if len(heartbeats) < 2:
                raise AssertionError(
                    f'{case}/{phase}: six-second open hold produced fewer than two '
                    f'periodic lid rechecks; observed_packets={json.dumps(packets, sort_keys=True)}'
                )
            assertions.append({
                'name': 'periodic_lid_recheck_heartbeats', 'passed': True,
                'minimum': 2, 'observed': len(heartbeats),
            })
        if 'shift' in phase:
            updates = [p for p in packets if p['packet'] in ('container_set_slot', 'container_set_content')]
            if not updates:
                raise AssertionError(
                    f'{case}/{phase}: shift-click has no server inventory update; '
                    f'observed_packets={json.dumps(packets, sort_keys=True)}'
                )
        if 'close' in phase:
            check_lid(phase, packets, 0, False)

    if hinge_evidence:
        assertions.append({
            'name': 'variant_specific_hinge_sound_ids',
            'passed': True,
            'phases': hinge_evidence,
        })
    return assertions


def canonical_case(data):
    if data.get('human_live') != 'NOT RUN' or data.get('client_evidence') != 'azalea-26.3-protocol':
        raise AssertionError('evidence scope labels were changed')
    targets = chest_session_targets('canonical_case', data)
    packets = {}
    for phase, observed in data['packets'].items():
        strict = [p for p in observed if p['packet'] == 'open_screen'
                  or (p['packet'] == 'container_set_content' and expected_open_phase(phase))
                  or (p['packet'] == 'block_update' and phase in ('wax', 'scrape', 'rewax')
                      and p['pos'] in targets)
                  or (p['packet'] in ('block_event', 'sound') and packet_near_targets(p, targets))]
        # Packet transport order can legitimately differ around menu/lid notifications;
        # compare the complete semantic multiset for each packet kind instead.
        by_kind = {}
        for packet in strict:
            canonical = canonical_packet(packet)
            values = by_kind.setdefault(packet['packet'], [])
            # setBlock during chest replacement may repeat an identical block
            # notification in Vanilla. Scheduled lid rechecks likewise repeat
            # an unchanged viewer count (including a trailing zero after close).
            # Collapse only byte-identical entries; differing values stay strict.
            lid_notification = packet['packet'] == 'block_event' and packet['action_id'] == 1
            deduplicate = packet['packet'] == 'block_update' or lid_notification
            if not deduplicate or canonical not in values:
                values.append(canonical)
        packets[phase] = {
            kind: sorted(values, key=lambda value: json.dumps(value, sort_keys=True))
            for kind, values in sorted(by_kind.items())
        }

    # A Vanilla chest republishes its unchanged lid count every five ticks.
    # Preserve the mandatory opening/closing transitions, but do not compare how
    # many periodic heartbeats happened to land in each sampled capture window.
    for opening, intermediate, closing in LID_SESSIONS:
        if opening not in packets or closing not in packets:
            continue
        opened = {
            json.dumps(packet, sort_keys=True)
            for packet in packets[opening].get('block_event', [])
            if packet['action_id'] == 1 and packet['action_parameter'] > 0
        }
        for phase in (*intermediate, closing):
            events = packets.get(phase, {}).get('block_event', [])
            retained = [
                packet for packet in events
                if not (packet['action_id'] == 1 and packet['action_parameter'] > 0
                        and json.dumps(packet, sort_keys=True) in opened)
            ]
            if retained:
                packets[phase]['block_event'] = retained
            else:
                packets.get(phase, {}).pop('block_event', None)
    containers = []
    for container in data['containers']:
        containers.append({k: v for k, v in container.items() if k != 'raw_container_id'})
    return {
        'mode': data['mode'],
        'scenario': data['scenario'],
        'blocks': data['blocks'],
        'containers': containers,
        'inventories': data['inventories'],
        'packets': packets,
        'crosshair_nonempty': bool(data['crosshair']),
    }


def canonical_differences(vanilla, steel, path='', limit=16):
    differences = []

    def visit(left, right, current):
        if len(differences) >= limit:
            return
        if type(left) is not type(right):
            differences.append({'path': current, 'vanilla': left, 'steel': right})
            return
        if isinstance(left, dict):
            for key in sorted(set(left) | set(right)):
                child = f'{current}/{key}'
                if key not in left or key not in right:
                    differences.append({'path': child, 'missing_in': 'vanilla' if key not in left
                                        else 'steel'})
                else:
                    visit(left[key], right[key], child)
        elif isinstance(left, list):
            if len(left) != len(right):
                differences.append({'path': f'{current}/length',
                                    'vanilla': len(left), 'steel': len(right)})
            for index, (a, b) in enumerate(zip(left, right)):
                visit(a, b, f'{current}/{index}')
        elif left != right:
            differences.append({'path': current, 'vanilla': left, 'steel': right})

    visit(vanilla, steel, path)
    return differences


def compare_results(vanilla, steel, output):
    if vanilla['status'] != 'pass' or steel['status'] != 'pass':
        raise AssertionError('paired comparison requires two complete PASS manifests')
    vp, sp = vanilla.get('pins'), steel.get('pins')
    if not vp or not sp or vp.get('git_head') != sp.get('git_head'):
        raise AssertionError('engine manifests are not pinned to the same git HEAD')
    if not vp.get('client_sha256') or vp.get('client_sha256') != sp.get('client_sha256'):
        raise AssertionError('Vanilla and Steel did not use the identical client binary')
    if not vp.get('vanilla_jar_sha1') or not sp.get('steel_sha256'):
        raise AssertionError('engine binary hashes are missing')
    if not vanilla['cases'] or set(vanilla['cases']) != set(steel['cases']):
        raise AssertionError('engine case inventories are empty or differ')
    if not all(a.get('passed') for manifest in (vanilla, steel) for a in manifest['assertions']):
        raise AssertionError('a PASS manifest contains a failed assertion')
    failures = []
    failure_summaries = []
    compared = []
    protocol_assertions = set()
    for case in sorted(vanilla['cases']):
        v = json.loads((vanilla['_root'] / vanilla['cases'][case]).read_text())
        s = json.loads((steel['_root'] / steel['cases'][case]).read_text())
        try:
            v_protocol = validate_packet_semantics(case, v)
            s_protocol = validate_packet_semantics(case, s)
        except AssertionError as error:
            failures.append({'case': case, 'protocol_validation': str(error)})
            failure_summaries.append({'case': case, 'protocol_validation': str(error)})
            continue
        protocol_assertions.update((case, a['name']) for a in v_protocol)
        protocol_assertions.update((case, a['name']) for a in s_protocol)
        vc, sc = canonical_case(v), canonical_case(s)
        if vc != sc:
            failures.append({'case': case, 'vanilla': vc, 'steel': sc})
            failure_summaries.append({'case': case, 'differences': canonical_differences(vc, sc)})
        else:
            compared.append(case)
    va = {(a['case'], a['name']) for a in vanilla['assertions'] if a['passed']}
    sa = {(a['case'], a['name']) for a in steel['assertions'] if a['passed']}
    if not protocol_assertions <= va or not protocol_assertions <= sa:
        failures.append({
            'case': '_protocol_assertion_coverage',
            'vanilla_missing': sorted(protocol_assertions - va),
            'steel_missing': sorted(protocol_assertions - sa),
        })
    asserted_cases = {case for case, _ in va}
    if not va or asserted_cases != set(vanilla['cases']):
        failures.append({
            'case': '_server_assertion_coverage',
            'missing': sorted(set(vanilla['cases']) - asserted_cases),
        })
    if va != sa:
        failures.append({'case': '_server_assertions', 'vanilla_only': sorted(va - sa),
                         'steel_only': sorted(sa - va)})
    result = {
        'schema': 1,
        'passed': not failures,
        'paired_cases': len(vanilla['cases']),
        'matched_cases': len(compared),
        'server_assertions_per_engine': len(va),
        'protocol_assertions_per_engine': len(protocol_assertions),
        'vanilla_reference': 'official Mojang 26.3 server, Java 25',
        'protocol_client': 'pinned Azalea 26.3; not the official graphical client',
        'human_live': 'NOT RUN',
        'human_live_required': [
            'rendered chest/golem models and lid animation',
            'audible hinge/wax/scrape output',
            'visual GUI layout/title rendering and manual mouse ergonomics',
            'F3/debug-screen visual observations',
        ],
        'failures': failures,
        # Keep compact diagnostics after the large raw payloads so the 50 KiB
        # commit-comment tail still identifies every mismatching case.
        'failure_summaries': failure_summaries,
    }
    (output / 'comparison.json').write_text(json.dumps(result, indent=2))
    summary = {key: value for key, value in result.items() if key != 'failures'}
    (output / 'comparison-summary.json').write_text(json.dumps(summary, indent=2))
    return result


def run_engine(engine, client_binary):
    client = ClientRunner(client_binary, engine)
    singles = {}
    pairs = []
    try:
        engine.boot(initialize=True)
        single_x = [-35, -25, -15, -5, 5, 15, 25, 35]
        for index, variant in enumerate(CHESTS):
            pos = [single_x[index], CHEST_Y, 0]
            singles[variant] = pos
            engine.prepare_single(pos)
            place_case = f'single_place/{variant}'
            client.run(place_case, 'place_transfer', variant=variant, pos=pos_text(pos))
            engine.record_check(place_case, 'block_entity_and_diamond_nbt',
                                f'data block {xyz(pos)} {stack_nbt(0, "diamond", 64)}')
            engine.record_check(place_case, 'single_blockstate',
                                f'block {xyz(pos)} minecraft:{variant}[facing=south,type=single,waterlogged=false]')
            engine.record_observation(place_case, 'block_nbt', f'data get block {xyz(pos)}')

            reconnect_case = f'single_reconnect_automation/{variant}'
            x, y, z = pos
            hopper = [x, y - 1, z]
            barrel = [x + 1, y - 1, z]
            lock = [x - 1, y - 1, z]
            comparator = [x, y, z - 1]
            wire = [x, y, z - 2]

            def automate(process, _parts, pos=pos, hopper=hopper, barrel=barrel, lock=lock,
                         comparator=comparator, wire=wire, case=reconnect_case):
                # Power the future hopper position first. RCON transports may
                # space commands across ticks; placing an enabled hopper first
                # gives it a legitimate window to pull one item before locking.
                engine.cmd(f'setblock {xyz(lock)} minecraft:redstone_block')
                engine.cmd(f'setblock {xyz(hopper)} minecraft:hopper[facing=east]')
                engine.cmd(f'setblock {xyz(barrel)} minecraft:barrel[facing=up]')
                engine.cmd(f'setblock {comparator[0]} {comparator[1] - 1} {comparator[2]} minecraft:stone')
                engine.cmd(f'setblock {wire[0]} {wire[1] - 1} {wire[2]} minecraft:stone')
                # Diode FACING points toward its input: read the chest to the
                # south and emit the analog signal north into the wire.
                engine.cmd(f'setblock {xyz(comparator)} minecraft:comparator[facing=south]')
                engine.cmd(f'setblock {xyz(wire)} minecraft:redstone_wire')
                engine.record_check(case, 'locked_hopper_disabled',
                                    f'block {xyz(hopper)} minecraft:hopper[facing=east,enabled=false]')
                engine.record_check(case, 'comparator_nonempty_signal_1',
                                    f'block {xyz(wire)} minecraft:redstone_wire[power=1]')
                engine.record_observation(case, 'locked_chest_nbt', f'data get block {xyz(pos)}')
                engine.record_observation(case, 'locked_hopper_nbt', f'data get block {xyz(hopper)}')
                engine.record_check(case, 'locked_hopper_own_inventory_empty',
                                    f'data block {xyz(hopper)} {{Items:[]}}')
                engine.record_check(case, 'locked_hopper_retains_chest_stack',
                                    f'data block {xyz(pos)} {stack_nbt(0, "diamond", 64)}')
                engine.observe(f'data block {xyz(barrel)} {{Items:[]}}', seconds=0.5)
                engine.assertions.append({'case': case, 'name': 'locked_hopper_output_empty_over_ticks', 'passed': True})
                engine.cmd(f'setblock {xyz(lock)} minecraft:air')
                engine.record_check(case, 'hopper_transfers_full_stack_to_barrel',
                                    f'data block {xyz(barrel)} {stack_nbt(0, "diamond", 64)}')
                engine.record_check(case, 'hopper_empties_chest',
                                    f'data block {xyz(pos)} {{Items:[]}}')
                engine.record_check(case, 'comparator_returns_to_zero',
                                    f'block {xyz(wire)} minecraft:redstone_wire[power=0]')
                engine.cmd(f'setblock {xyz(lock)} minecraft:redstone_block')
                engine.record_check(case, 'relocked_before_persistence_deposit',
                                    f'block {xyz(hopper)} minecraft:hopper[enabled=false]')
                process.stdin.write('reinsert\n')
                process.stdin.flush()

            client.interactive(reconnect_case, 'inspect_hold', {
                'pos': pos_text(pos), 'expect-item': 'minecraft:diamond', 'expect-count': 64,
                'reinsert-item': 'minecraft:emerald', 'reinsert-count': 32,
            }, automate)
            engine.record_check(reconnect_case, 'emerald_persistence_deposit_nbt',
                                f'data block {xyz(pos)} {stack_nbt(0, "emerald", 32)}')
            engine.record_check(reconnect_case, 'locked_hopper_preserves_new_deposit',
                                f'data block {xyz(pos)} {stack_nbt(0, "emerald", 32)}')
            engine.record_observation(reconnect_case, 'barrel_after_hopper', f'data get block {xyz(barrel)}')
            engine.record_observation(reconnect_case, 'chest_before_restart', f'data get block {xyz(pos)}')

        pair_x = [-36, -26, -16, -6, 6, 16, 26, 36]
        for index, variant in enumerate(CHESTS):
            west = [pair_x[index], CHEST_Y, -14]
            east = [west[0] + 1, west[1], west[2]]
            case = f'pair_place/{variant}'
            engine.prepare_pair(west, east)
            client.run(case, 'pair', **{
                'first-variant': variant, 'second-variant': variant, 'expected-variant': variant,
                'first-pos': pos_text(east), 'second-pos': pos_text(west),
            })
            engine.record_check(case, 'west_right', f'block {xyz(west)} minecraft:{variant}[facing=south,type=right]')
            engine.record_check(case, 'east_left', f'block {xyz(east)} minecraft:{variant}[facing=south,type=left]')
            engine.record_check(case, 'west_be_contains_shifted_stack',
                                f'data block {xyz(west)} {stack_nbt(0, "diamond", 64)}')
            engine.record_check(case, 'east_be_empty', f'data block {xyz(east)} {{Items:[]}}')
            pairs.append({'name': variant, 'case': case, 'west': west, 'east': east,
                          'expected': variant, 'preinsert': False})

        mixed = [
            ('waxed_oxidized_plus_weathered', 'waxed_oxidized_copper_chest', 'weathered_copper_chest', 'weathered_copper_chest'),
            ('oxidized_plus_waxed_normal', 'oxidized_copper_chest', 'waxed_copper_chest', 'copper_chest'),
            ('waxed_weathered_plus_waxed_oxidized', 'waxed_weathered_copper_chest', 'waxed_oxidized_copper_chest', 'waxed_weathered_copper_chest'),
            ('exposed_plus_normal', 'exposed_copper_chest', 'copper_chest', 'copper_chest'),
        ]
        for index, (name, first, second, expected) in enumerate(mixed):
            west = [-30 + index * 20, CHEST_Y, -28]
            east = [west[0] + 1, west[1], west[2]]
            case = f'mixed_pair/{name}'
            engine.prepare_pair(west, east)
            client.run(case, 'pair', **{
                'first-variant': first, 'second-variant': second, 'expected-variant': expected,
                'first-pos': pos_text(east), 'second-pos': pos_text(west), 'preinsert': 'true',
            })
            for label, pos, chest_type in [('west', west, 'right'), ('east', east, 'left')]:
                engine.record_check(case, f'{label}_unified_{chest_type}',
                                    f'block {xyz(pos)} minecraft:{expected}[facing=south,type={chest_type}]')
            engine.record_check(case, 'existing_east_be_preserved',
                                f'data block {xyz(east)} {stack_nbt(0, "diamond", 64)}')
            engine.record_check(case, 'new_west_be_empty', f'data block {xyz(west)} {{Items:[]}}')
            engine.record_observation(case, 'existing_half_nbt', f'data get block {xyz(east)}')
            pairs.append({'name': name, 'case': case, 'west': west, 'east': east,
                          'expected': expected, 'preinsert': True})

        engine.cmd('save-all')
        engine.stop()
        engine.boot(initialize=False)

        for variant, pos in singles.items():
            case = f'single_restart/{variant}'
            client.run(case, 'inspect', pos=pos_text(pos), **{
                'expect-item': 'minecraft:emerald', 'expect-count': 32, 'size': 27,
            })
            engine.record_check(case, 'disk_world_be_and_stack_survive_restart',
                                f'data block {xyz(pos)} {stack_nbt(0, "emerald", 32)}')
            engine.record_observation(case, 'reopened_block_nbt', f'data get block {xyz(pos)}')

        for descriptor in pairs:
            case = f'pair_restart/{descriptor["name"]}'
            west, east = descriptor['west'], descriptor['east']
            client.run(case, 'inspect', pos=pos_text(west), **{
                'expect-item': 'minecraft:diamond', 'expect-count': 64, 'size': 54,
            })
            filled, empty = ((east, west) if descriptor['preinsert'] else (west, east))
            engine.record_check(case, 'paired_contents_survive_restart',
                                f'data block {xyz(filled)} {stack_nbt(0, "diamond", 64)}')
            engine.record_check(case, 'other_half_empty_after_restart',
                                f'data block {xyz(empty)} {{Items:[]}}')
            for label, pos in [('west', west), ('east', east)]:
                engine.record_check(case, f'{label}_paired_after_restart',
                                    f'block {xyz(pos)} minecraft:{descriptor["expected"]}')

        for index, variant in enumerate(CHESTS):
            pos = [-35 + index * 10, CHEST_Y, 12]
            case = f'transform/{variant}'
            engine.prepare_single(pos)
            try:
                client.run(case, 'transform', variant=variant, pos=pos_text(pos))
            except BaseException:
                unwaxed = variant.removeprefix('waxed_')
                waxed = f'waxed_{unwaxed}'
                for label, candidate in [('unwaxed', unwaxed), ('waxed', waxed)]:
                    engine.record_observation(
                        case, f'server_{label}_id_after_client_failure',
                        f'execute if block {xyz(pos)} minecraft:{candidate} run scoreboard players get probe ci',
                    )
                raise
            engine.record_check(case, 'final_variant_and_contents',
                                f'block {xyz(pos)} minecraft:{variant}[facing=south,type=single]')
            engine.record_check(case, 'wax_scrape_preserve_be_items',
                                f'data block {xyz(pos)} {stack_nbt(0, "diamond", 64)}')
            engine.record_observation(case, 'transformed_nbt', f'data get block {xyz(pos)}')

        west, east = [-2, CHEST_Y, 24], [-1, CHEST_Y, 24]
        case = 'pair_sneak/copper_chest'
        engine.prepare_pair(west, east)
        client.run(case, 'sneak_pair', variant='copper_chest',
                   **{'first-pos': pos_text(east), 'second-pos': pos_text(west)})
        for label, pos in [('west', west), ('east', east)]:
            engine.record_check(case, f'{label}_stays_single',
                                f'block {xyz(pos)} minecraft:copper_chest[type=single]')

        golem_cases = [
            ('normal', 'copper_block', 'copper_chest', 'copper_chest'),
            ('exposed', 'exposed_copper', 'exposed_copper_chest', 'exposed_copper_chest'),
            ('weathered', 'weathered_copper', 'weathered_copper_chest', 'weathered_copper_chest'),
            ('oxidized', 'oxidized_copper', 'oxidized_copper_chest', 'oxidized_copper_chest'),
            ('weathered_unifies_waxed_oxidized_neighbor', 'weathered_copper',
             'waxed_oxidized_copper_chest', 'weathered_copper_chest'),
        ]
        for index, (name, copper_block, adjacent_chest, expected) in enumerate(golem_cases):
            pos = [-36 + index * 18, GROUND_Y, 24]
            adjacent = [pos[0] + 1, pos[1], pos[2]]
            case = f'golem/{name}'
            engine.prepare_single(pos, pedestal=False)
            engine.prepare_single(adjacent, pedestal=False)
            engine.cmd(f'setblock {xyz(pos)} minecraft:{copper_block}')
            engine.cmd(f'setblock {xyz(adjacent)} minecraft:{adjacent_chest}[facing=south,type=single,waterlogged=false]')
            engine.record_check(case, 'copper_golem_base_fixture',
                                f'block {xyz(pos)} minecraft:{copper_block}')
            evidence = client.run(case, 'golem', pos=pos_text(pos), adjacent=pos_text(adjacent),
                                  **{'expected-copper': copper_block,
                                     'expected-adjacent': adjacent_chest,
                                     'expected-chest': expected})
            count = engine.entity_count('copper_golem', pos)
            if count != 1:
                raise AssertionError(f'{engine.engine} {case}: expected one copper golem, got {count}')
            engine.assertions.append({'case': case, 'name': 'exactly_one_copper_golem_spawned', 'passed': True})
            for label, target in [('converted', pos), ('adjacent', adjacent)]:
                state = evidence['blocks'].get('converted_chest' if label == 'converted' else 'adjacent_after')
                if block_id(state) != namespaced(expected) or prop(state, 'type') not in ('left', 'right'):
                    raise AssertionError(f'{case}: {label} did not form expected pair: {state}')
                engine.record_check(case, f'{label}_chest_id', f'block {xyz(target)} minecraft:{expected}')
            engine.record_observation(
                case, 'golem_nbt',
                f'data get entity @e[type=minecraft:copper_golem,x={pos[0]},y={pos[1]},z={pos[2]},distance=..6,sort=nearest,limit=1]'
            )
            engine.cmd(f'kill @e[type=minecraft:copper_golem,x={pos[0]},y={pos[1]},z={pos[2]},distance=..6]')
            if engine.entity_count('copper_golem', pos) != 0:
                raise AssertionError(f'{case}: golem cleanup failed')

        oxidation_cases = [
            ('copper_chest', 'copper_chest'),
            ('exposed_copper_chest', 'exposed_copper_chest'),
            ('weathered_copper_chest', 'weathered_copper_chest'),
            ('waxed_weathered_copper_chest', 'copper_chest'),
        ]
        for index, (initial, control_initial) in enumerate(oxidation_cases):
            held = [-20 + index * 12, GROUND_Y, 34]
            control = [held[0] + 8, held[1], held[2]]
            case = f'oxidation_gate/{initial}'
            engine.cmd('gamerule random_tick_speed 0')
            engine.prepare_single(held, pedestal=False)
            engine.prepare_single(control, pedestal=False)
            engine.cmd(f'setblock {xyz(held)} minecraft:{initial}[facing=south,type=single,waterlogged=false]')
            engine.cmd(f'setblock {xyz(control)} minecraft:{control_initial}[facing=south,type=single,waterlogged=false]')
            expected_after = NEXT_AGE.get(initial, initial)

            def gate(process, parts, held=held, control=control, initial=initial,
                     expected_after=expected_after, case=case):
                engine.cmd('gamerule random_tick_speed 4096')
                engine.record_check(case, 'closed_control_reaches_oxidized',
                                    f'block {xyz(control)} minecraft:oxidized_copper_chest', wait=90)
                engine.observe(f'block {xyz(held)} minecraft:{initial}', seconds=6.0)
                engine.assertions.append({'case': case, 'name': 'open_viewer_blocks_weathering_over_ticks', 'passed': True})
                waxed = initial.startswith('waxed_')
                engine.cmd(f'gamerule random_tick_speed {0 if waxed else 512}')
                process.stdin.write('close\n')
                process.stdin.flush()
                client._wait_marker(process, 'F23_CLOSED', parts)
                if waxed:
                    engine.observe(f'block {xyz(held)} minecraft:{initial}', seconds=1.0)
                else:
                    engine.record_check(case, 'closed_chest_resumes_exact_next_age',
                                        f'block {xyz(held)} minecraft:{expected_after}', wait=90)
                    engine.cmd('gamerule random_tick_speed 0')
                engine.record_check(case, 'post_close_blockstate',
                                    f'block {xyz(held)} minecraft:{expected_after}')
                process.stdin.write(f'finish minecraft:{expected_after}\n')
                process.stdin.flush()

            client.interactive(case, 'oxidation_hold', {
                'pos': pos_text(held), 'initial': initial,
            }, gate)
            engine.cmd('gamerule random_tick_speed 0')
            engine.cmd(f'setblock {xyz(control)} minecraft:air')

        engine.cmd('save-all')
        engine.stop()
        engine.save_manifest('pass', client_binary=client_binary)
        return engine.output / 'manifest.json'
    except BaseException as error:
        engine.save_manifest('fail', str(error), client_binary=client_binary)
        engine.abort()
        raise


def compare_manifest_paths(vanilla_path, steel_path, output):
    vanilla = json.loads(vanilla_path.read_text())
    steel = json.loads(steel_path.read_text())
    vanilla['_root'] = vanilla_path.parent
    steel['_root'] = steel_path.parent
    comparison = compare_results(vanilla, steel, output)
    print(json.dumps({k: v for k, v in comparison.items() if k != 'failures'}, indent=2), flush=True)
    if not comparison['passed']:
        raise AssertionError(f'{len(comparison["failures"])} paired cases differ; see comparison.json')
    print('F-23 PAIRED PROTOCOL PASS; human-live visual/audio checks remain NOT RUN', flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--vanilla-jar', type=Path, required=True)
    parser.add_argument('--steel-binary', type=Path, required=True)
    parser.add_argument('--client', type=Path, required=True)
    parser.add_argument('--workdir', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--engine', choices=['vanilla', 'steel'], help='single-engine phase; not a paired PASS')
    parser.add_argument('--compare-only', action='store_true',
                        help='compare previously completed Vanilla and Steel phases')
    args = parser.parse_args()
    if args.engine and args.compare_only:
        parser.error('--engine and --compare-only are mutually exclusive')
    resume = bool(args.engine or args.compare_only)
    args.workdir.mkdir(parents=True, exist_ok=resume)
    args.output.mkdir(parents=True, exist_ok=resume)
    pins = {
        'minecraft': '26.3',
        'flint_cli': '8b5a3f30692472c23674e18d5ae1041299b939d7',
        'azalea': 'b18059bd055ede990472e45ac86fc24cb37a346b',
        'flint_core': 'a6f4d12c02cd37877d5b77e81b51477b16ab54c3',
        'platform_y': PLATFORM_Y,
        'scope': 'paired protocol/server mechanics; human_live=NOT RUN',
    }
    (args.output / 'pins.json').write_text(json.dumps(pins, indent=2))
    if args.compare_only:
        compare_manifest_paths(
            args.output / 'vanilla/manifest.json',
            args.output / 'steel/manifest.json',
            args.output,
        )
        return 0

    manifests = {}
    engines = ['vanilla', 'steel'] if not args.engine else [args.engine]
    for name in engines:
        print(f'=== F-23 specialized paired client: {name} ===', flush=True)
        engine = EngineServer(
            name, args.workdir / name, args.output / name,
            vanilla_jar=args.vanilla_jar if name == 'vanilla' else None,
            steel_binary=args.steel_binary if name == 'steel' else None,
        )
        manifests[name] = run_engine(engine, args.client)

    if args.engine:
        print(f'{args.engine}: PASS (single-engine diagnostic; not a paired PASS)', flush=True)
        return 0
    compare_manifest_paths(manifests['vanilla'], manifests['steel'], args.output)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
