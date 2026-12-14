#!/usr/bin/env python3
"""Paired official-Vanilla-26.3 / Steel DecoratedPot protocol gate (F-24).

Vanilla runs first and is the behavioral reference. The pinned Azalea client is
protocol evidence only: rendered sherds, wobble pixels, audible output and GUI
pixels remain explicit human-live checks.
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

OBSERVER_NAME = 'f24_pot_obs'
PLATFORM_Y = -63
POT_Y = PLATFORM_Y + 2
POT = 'minecraft:decorated_pot'
INSERT_SOUND = 'minecraft:block.decorated_pot.insert'
FAIL_SOUND = 'minecraft:block.decorated_pot.insert_fail'
VANILLA_JAR_SHA1 = '33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c'
AZALEA_REV = 'b18059bd055ede990472e45ac86fc24cb37a346b'
AZALEA_CODEC_BACKPORTS = [
    '79090af45805281b3912e06fa02a3d287098172b',
    '39822ca0128adee772ea3309147190781807a0aa',
]
AZALEA_PROTOCOL_BACKPORTS = [
    '300dfaf4ac66855008adc87a0d66d60cae3eb6c4',
]
CLIENT_CODEC_COMPAT = '26.3-item-stack-template:79090af4+39822ca0'
CLIENT_PROTOCOL_COMPAT = '26.3-player-action:300dfaf4'
SHERDS = {
    'back': 'minecraft:angler_pottery_sherd',
    'left': 'minecraft:archer_pottery_sherd',
    'right': 'minecraft:arms_up_pottery_sherd',
    'front': 'minecraft:blade_pottery_sherd',
}
BRICKS = {side: 'minecraft:brick' for side in SHERDS}
EMPTY_DECORATIONS = {side: None for side in SHERDS}
POT_SOUND_PREFIX = 'minecraft:block.decorated_pot.'
EXPECTED_CASES = {
    'storage', 'crafting', 'loot', 'pick_replace',
    'restart/storage', 'restart/crafted', 'restart/pick_plain',
    'restart/pick_data', 'restart/loot',
    'break/empty', 'break/sword', 'break/silk_sword',
    'break/trident', 'break/mace', 'break/bow',
}


def xyz(pos):
    return ' '.join(str(v) for v in pos)


def pos_text(pos):
    return ','.join(str(v) for v in pos)


def namespaced(item):
    return item if ':' in item else f'minecraft:{item}'


def block_id(state):
    return state.split('[', 1)[0] if state else None


def prop(state, name):
    if not state or '[' not in state:
        return None
    for entry in state.split('[', 1)[1].rstrip(']').split(','):
        key, sep, value = entry.partition('=')
        if sep and key == name:
            return value
    return None


def sherds_nbt(decorations=None):
    """ItemStackTemplate.CODEC writes compounds; string ids are read-only shorthand."""
    decorations = SHERDS if decorations is None else decorations
    return '{' + ','.join(
        f'{side}:{{id:"{item}"}}' for side, item in decorations.items() if item is not None
    ) + '}'


def item_nbt(item, count, max_stack=None):
    explicit_max = max_stack is not None and max_stack != 64
    components = (f',components:{{"minecraft:max_stack_size":{max_stack}}}'
                  if explicit_max else '')
    return f'{{id:"{namespaced(item)}",count:{count}{components}}}'


def pot_nbt(item=None, count=0, max_stack=None, decorations=None):
    decorations = SHERDS if decorations is None else decorations
    fields = []
    if any(item is not None for item in decorations.values()):
        fields.append(f'sherds:{sherds_nbt(decorations)}')
    if count:
        fields.append(f'item:{item_nbt(item, count, max_stack)}')
    return '{' + ','.join(fields) + '}'


def packed_pos(pos):
    x, y, z = pos
    packed = (((x & 0x3ffffff) << 38) | ((z & 0x3ffffff) << 12) | (y & 0xfff))
    packed &= (1 << 64) - 1
    return packed - (1 << 64) if packed >= (1 << 63) else packed


def pick_packet_hex(pos, include_data):
    # 26.3 packet 0x24, BlockPos.STREAM_CODEC (8-byte BE long), BOOL.
    return '24' + packed_pos(pos).to_bytes(8, 'big', signed=True).hex() + ('01' if include_data else '00')


def is_stack(value):
    return isinstance(value, dict) and {'id', 'count', 'components', 'effective'} <= set(value)


def canonical_typed_component(name, value):
    if name == 'minecraft:pot_decorations':
        return {side: canonical_stack(stack) for side, stack in value.items()}
    if name == 'minecraft:container':
        return {'items': [canonical_stack(stack) for stack in value['items']]}
    return value


def canonical_stack(stack):
    if stack is None:
        return None
    if not is_stack(stack):
        raise AssertionError(f'malformed typed stack evidence: {stack!r}')
    components = {}
    for name, entry in sorted(stack['components'].items()):
        if entry.get('removed') is True:
            components[name] = {'removed': True}
        elif 'typed' in entry:
            if not isinstance(entry.get('wire_hex'), str) or not entry['wire_hex']:
                raise AssertionError(f'{name}: typed component lacks raw wire bytes')
            # Known unordered containers (NBT compounds, enchantment maps) are
            # compared by their complete typed value; raw bytes remain in artifacts.
            components[name] = canonical_typed_component(name, entry['typed'])
        elif isinstance(entry.get('wire_hex'), str):
            components[name] = {'wire_hex': entry['wire_hex']}
        else:
            raise AssertionError(f'{name}: invalid component evidence {entry!r}')
    effective = {}
    for name, value in sorted(stack['effective'].items()):
        effective[name] = canonical_typed_component(name, value)
    return {'id': stack['id'], 'count': stack['count'],
            'components': components, 'effective': effective}


def canonical_value(value):
    if is_stack(value) or value is None:
        return canonical_stack(value)
    if isinstance(value, dict):
        return {key: canonical_value(child) for key, child in value.items()}
    if isinstance(value, list):
        return [canonical_value(child) for child in value]
    return value


def tag(compound, key, expected_type=None):
    if not isinstance(compound, dict) or key not in compound:
        raise AssertionError(f'missing NBT key {key!r} in {compound!r}')
    value = compound[key]
    if not isinstance(value, dict) or 't' not in value:
        raise AssertionError(f'NBT key {key!r} lost its type tag: {value!r}')
    if expected_type is not None and value['t'] != expected_type:
        raise AssertionError(f'NBT key {key!r}: expected {expected_type}, got {value!r}')
    return value


def require_decorations(stack, expected):
    if not is_stack(stack) or stack['id'] != POT or stack['count'] != 1:
        raise AssertionError(f'expected one decorated pot stack, got {stack!r}')
    decorations = stack['effective'].get('minecraft:pot_decorations')
    if not isinstance(decorations, dict) or set(decorations) != set(expected):
        raise AssertionError(f'missing typed pot_decorations: {stack!r}')
    for side, item in expected.items():
        observed = decorations[side]
        if item is None:
            if observed is not None:
                raise AssertionError(f'{side}: expected implicit brick (empty optional), got {observed!r}')
        elif not is_stack(observed) or observed['id'] != item or observed['count'] != 1:
            raise AssertionError(f'{side}: expected {item}, observed {observed!r}')


def stored_stack(stack):
    contents = stack.get('effective', {}).get('minecraft:container')
    if not isinstance(contents, dict):
        return None
    items = contents.get('items')
    if not isinstance(items, list) or len(items) > 1 or (items and items[-1] is None):
        raise AssertionError(f'pot container must be canonical empty or one non-empty slot: {contents!r}')
    return items[0] if items else None


def require_stored(stack, item, count, max_stack=None):
    stored = stored_stack(stack)
    if count == 0:
        if stored is not None:
            raise AssertionError(f'expected an empty picked pot, got {stored!r}')
        return
    if not is_stack(stored) or stored['id'] != namespaced(item) or stored['count'] != count:
        raise AssertionError(f'expected stored {item} x{count}, got {stored!r}')
    if max_stack is not None:
        observed = stored['effective'].get('minecraft:max_stack_size', {}).get('count')
        if observed != max_stack:
            raise AssertionError(f'stored stack max_stack_size={observed}, expected {max_stack}')


def require_be_root(root, decorations, item=None, count=0, max_stack=None):
    if not isinstance(root, dict) or root.get('name') != '' or not isinstance(root.get('tag'), dict):
        raise AssertionError(f'invalid network block-entity root: {root!r}')
    compound = root['tag']
    if any(item is not None for item in decorations.values()):
        observed_sherds = tag(compound, 'sherds', 'compound')['v']
    else:
        if 'sherds' in compound:
            raise AssertionError(f'default PotDecorations.EMPTY must omit sherds: {compound!r}')
        observed_sherds = {}
    for side, expected_item in decorations.items():
        if expected_item is None:
            if side in observed_sherds:
                raise AssertionError(f'implicit brick side {side} must be an absent optional')
            continue
        template = tag(observed_sherds, side, 'compound')['v']
        if set(template) != {'id'} or tag(template, 'id', 'string')['v'] != expected_item:
            raise AssertionError(f'BE sherd {side}={template!r}, expected template id {expected_item!r}')
    if 'LootTable' in compound or 'LootTableSeed' in compound:
        raise AssertionError(f'unpacked pot retained loot metadata: {compound!r}')
    if count == 0:
        if 'item' in compound:
            raise AssertionError(f'empty pot retained item NBT: {compound["item"]!r}')
        return compound
    stored = tag(compound, 'item', 'compound')['v']
    if tag(stored, 'id', 'string')['v'] != namespaced(item) or tag(stored, 'count', 'int')['v'] != count:
        raise AssertionError(f'BE item mismatch: expected {item} x{count}, got {stored!r}')
    if max_stack is not None and max_stack != 64:
        components = tag(stored, 'components', 'compound')['v']
        actual_max = tag(components, 'minecraft:max_stack_size', 'int')['v']
        if actual_max != max_stack:
            raise AssertionError(f'BE item max_stack_size={actual_max}, expected {max_stack}')
    return compound


def target_be_entries(packets, targets):
    entries = []
    target_set = {tuple(target) for target in targets}
    for packet in packets:
        if packet['packet'] == 'block_entity_data' and tuple(packet['pos']) in target_set:
            entries.append({'pos': packet['pos'], 'kind': packet['kind'], 'tag': packet['tag']})
        elif packet['packet'] == 'level_chunk':
            for be in packet['block_entities']:
                if tuple(be['pos']) in target_set:
                    entries.append(be)
    return entries


def near_pot_sound(packet, targets):
    if packet['packet'] != 'sound' or not packet['sound'].startswith(POT_SOUND_PREFIX):
        return False
    return any(math.dist(packet['pos'], (x + 0.5, y + 0.5, z + 0.5)) <= 2.0
               for x, y, z in targets)


def near_dust(packet, targets):
    if packet['packet'] != 'level_particles' or packet['particle'] != 'minecraft:dust_plume':
        return False
    x, y, z = packet['pos']
    return any(math.dist((x, y, z), (tx + 0.5, ty + 1.2, tz + 0.5)) <= 0.5
               for tx, ty, tz in targets)


def feedback_phases(data):
    if data['mode'] == 'storage':
        phases = {f'insert_{count:02}': (count, 16) for count in range(1, 17)}
        phases.update({name: None for name in ('reject_full', 'reject_other', 'reject_empty')})
        return phases
    if data['mode'] == 'loot':
        return {'loot_empty': None, 'loot_insert': (2, 64)}
    return {}


def validate_feedback_phase(case, phase, packets, pos, expected):
    target = list(pos)
    events = [p for p in packets if p['packet'] == 'block_event' and p['pos'] == target]
    sounds = [p for p in packets if near_pot_sound(p, [target])]
    dust = [p for p in packets if near_dust(p, [target])]
    positive = expected is not None
    style = 0 if positive else 1
    expected_sound = INSERT_SOUND if positive else FAIL_SOUND
    if len(events) != 1 or events[0]['action_id'] != 1 or events[0]['action_parameter'] != style \
            or events[0]['block'] != POT:
        raise AssertionError(f'{case}/{phase}: expected one wobble style {style}, got {events!r}')
    if len(sounds) != 1:
        raise AssertionError(f'{case}/{phase}: expected exactly one pot Sound, got {sounds!r}')
    sound = sounds[0]
    raw_pos = [round((coordinate + 0.5) * 8) for coordinate in pos]
    expected_pitch = 0.7 + 0.5 * expected[0] / expected[1] if positive else 1.0
    if (sound['sound'] != expected_sound or sound['source'] != 'Blocks'
            or sound['raw_pos'] != raw_pos or abs(sound['volume'] - 1.0) > 1e-6
            or abs(sound['pitch'] - expected_pitch) > 1e-5):
        raise AssertionError(
            f'{case}/{phase}: expected {expected_sound} at {raw_pos}, volume=1, '
            f'pitch={expected_pitch}; got {sound!r}'
        )
    if positive:
        if len(dust) != 1:
            raise AssertionError(f'{case}/{phase}: expected one DUST_PLUME packet, got {dust!r}')
        particle = dust[0]
        expected_pos = [pos[0] + 0.5, pos[1] + 1.2, pos[2] + 0.5]
        if (particle['count'] != 7
                or any(abs(a - b) > 1e-6 for a, b in zip(particle['pos'], expected_pos))
                or any(value != 0 for value in (*particle['dist'], *particle['max_speed']))):
            raise AssertionError(f'{case}/{phase}: invalid DUST_PLUME payload {particle!r}')
    elif dust:
        raise AssertionError(f'{case}/{phase}: rejected insertion emitted DUST_PLUME: {dust!r}')
    return {'name': f'{phase}_feedback', 'passed': True,
            'style': style, 'sound': expected_sound, 'pitch': expected_pitch}


def pick_sync(data, phase):
    packets = data['packets'].get(phase, [])
    held_slots = [p['slot'] for p in packets if p['packet'] == 'set_held_slot']
    selected = data['inventories'][f'{phase}_held_selected']
    if not held_slots or held_slots[-1] != selected:
        raise AssertionError(f'{phase}: SetHeldSlot {held_slots} does not select {selected}')
    menu_slot = 36 + selected
    updates = [p for p in packets if
               (p['packet'] == 'container_set_slot' and p['container_id'] == 0 and p['slot'] == menu_slot)
               or (p['packet'] == 'set_player_inventory' and p['slot'] == selected)]
    if not updates:
        raise AssertionError(f'{phase}: missing picked-stack synchronization for slot {selected}')
    held = data['inventories'][f'{phase}_held']
    if any(p['item'] is None or canonical_stack(p['item']) != canonical_stack(held) for p in updates):
        raise AssertionError(f'{phase}: picked-stack packet differs from client inventory: {updates!r}')
    return {'selected': selected, 'stack': canonical_stack(held)}


def crafting_result(data):
    packets = data['packets'].get('grid_3', [])
    candidates = [p['item'] for p in packets
                  if p['packet'] == 'container_set_slot' and p['slot'] == 0]
    for packet in packets:
        if packet['packet'] == 'container_set_content' and packet['items']:
            candidates.append(packet['items'][0])
    pots = [stack for stack in candidates if is_stack(stack) and stack['id'] == POT]
    if not pots:
        raise AssertionError(f'grid_3 has no server crafting-result packet: {packets!r}')
    if any(canonical_stack(stack) != canonical_stack(data['inventories']['recipe_result'])
           for stack in pots):
        raise AssertionError(f'crafting result packet differs from typed result snapshot: {pots!r}')
    return canonical_stack(pots[-1])


def validate_packet_semantics(case, data):
    if (data.get('schema') != 1 or data.get('client_evidence') != 'azalea-26.3-protocol'
            or data.get('client_codec_compat') != CLIENT_CODEC_COMPAT
            or data.get('client_protocol_compat') != CLIENT_PROTOCOL_COMPAT
            or data.get('human_live') != 'NOT RUN' or data.get('error')):
        raise AssertionError(f'{case}: invalid or mislabeled evidence')
    if not data.get('crosshair') or not data.get('scenario', {}).get('targets'):
        raise AssertionError(f'{case}: missing crosshair or scenario targets')
    assertions = []
    feedback = feedback_phases(data)
    for phase, packets in data['packets'].items():
        opens = [p for p in packets if p['packet'] == 'open_screen']
        if data['mode'] == 'crafting' and phase == 'open_crafting':
            if (len(opens) != 1 or opens[0]['menu'] != 'minecraft:crafting'
                    or 'container.crafting' not in opens[0].get('title_protocol', '')):
                raise AssertionError(f'{case}: expected one real Crafting OpenScreen, got {opens!r}')
            if not any(p['packet'] == 'container_set_content' for p in packets):
                raise AssertionError(f'{case}: crafting OpenScreen lacks ContainerSetContent')
            assertions.append({'name': 'real_crafting_menu', 'passed': True})
        elif opens:
            raise AssertionError(f'{case}/{phase}: decorated pot unexpectedly opened GUI: {opens!r}')
        if phase in feedback:
            assertions.append(validate_feedback_phase(
                case, phase, packets, data['scenario']['pos'], feedback[phase]))

    mode = data['mode']
    if mode == 'storage':
        if len(assertions) != 19:
            raise AssertionError(f'{case}: incomplete insertion/rejection phase coverage')
        for count in range(1, 17):
            held = data['inventories'][f'held_after_{count:02}']
            if count == 16:
                if held is not None:
                    raise AssertionError(f'{case}: sixteenth insertion left slot 1 non-empty: {held!r}')
                continue
            if held is None or held['id'] != 'minecraft:diamond' or held['count'] != 16 - count \
                    or held['effective'].get('minecraft:max_stack_size', {}).get('count') != 16:
                raise AssertionError(f'{case}: bad held stack after insert {count}: {held!r}')
        final_hotbar = data['inventories']['final_inventory']['hotbar']
        extra = data['inventories']['held_after_full']
        other = data['inventories']['held_after_other']
        if (not is_stack(extra) or extra['id'] != 'minecraft:diamond' or extra['count'] != 1
                or extra['effective'].get('minecraft:max_stack_size', {}).get('count') != 16
                or not is_stack(other) or other['id'] != 'minecraft:emerald' or other['count'] != 1
                or final_hotbar[1] is not None
                or canonical_stack(final_hotbar[2]) != canonical_stack(extra)
                or canonical_stack(final_hotbar[3]) != canonical_stack(other)
                or any(stack is not None for index, stack in enumerate(final_hotbar)
                       if index not in (2, 3))):
            raise AssertionError(f'{case}: rejected insertion changed a held stack')
        if block_id(data['blocks'].get('final')) != POT:
            raise AssertionError(f'{case}: final client block is not a pot')
        assertions.append({'name': 'sixteen_limit_and_rejections', 'passed': True})
    elif mode == 'crafting':
        result = crafting_result(data)
        require_decorations(data['inventories']['recipe_result'], SHERDS)
        hotbar = data['inventories']['crafted_inventory']['hotbar']
        pots = [stack for stack in hotbar if is_stack(stack) and stack['id'] == POT]
        if len(pots) != 1 or canonical_stack(pots[0]) != result:
            raise AssertionError(f'{case}: shift-click did not transfer the exact crafted pot')
        if any(is_stack(stack) and stack['id'] in set(SHERDS.values()) for stack in hotbar):
            raise AssertionError(f'{case}: crafting did not consume all four ingredients')
        if data['inventories'].get('recipe_menu_after_take', {}).get('carried') is not None:
            raise AssertionError(f'{case}: crafting cursor was not empty before closing the menu')
        if block_id(data['blocks'].get('place_crafted_block')) != POT:
            raise AssertionError(f'{case}: crafted pot was not placed')
        assertions.append({'name': 'four_sherd_recipe_and_typed_result', 'passed': True})
    elif mode == 'loot':
        if (data['inventories'].get('empty_after_loot') is not None
                or data['inventories'].get('block_after_insert') is not None
                or any(stack is not None for stack in data['inventories']['final_inventory']['hotbar'])):
            raise AssertionError(f'{case}: loot interaction left an unexpected held stack')
        if block_id(data['blocks'].get('final')) != POT:
            raise AssertionError(f'{case}: loot pot disappeared or changed block')
        if len(assertions) != 2:
            raise AssertionError(f'{case}: incomplete deferred-loot feedback coverage')
        assertions.append({'name': 'deferred_loot_unpack_then_stack', 'passed': True})
    elif mode == 'pick_replace':
        for phase, include_data in (('pick_plain', False), ('pick_data', True)):
            sync = pick_sync(data, phase)
            held = data['inventories'][f'{phase}_held']
            require_decorations(held, SHERDS)
            if 'minecraft:block_entity_data' in held['components']:
                raise AssertionError(f'{phase}: component-backed pot fields leaked into BLOCK_ENTITY_DATA')
            require_stored(held, 'diamond', 5 if include_data else 0, 16 if include_data else None)
            wire_key = 'data_pick' if include_data else 'plain_pick'
            wire = data['scenario'][wire_key]
            if wire['wire_hex'] != pick_packet_hex(data['scenario']['pos'], include_data):
                raise AssertionError(f'{phase}: wrong disclosed 26.3 pick codec {wire!r}')
            assertions.append({'name': f'{phase}_typed_stack', 'passed': True,
                               'selected': sync['selected']})
    elif mode == 'restart_pick':
        pick_sync(data, 'restart_pick')
        scenario = data['scenario']
        decorations = BRICKS if case.endswith('/storage') else SHERDS
        held = data['inventories']['restart_pick_held']
        require_decorations(held, decorations)
        require_stored(held, scenario['expect_item'], scenario['expect_count'], scenario.get('expect_max_stack'))
        if scenario['pick']['wire_hex'] != pick_packet_hex(scenario['pos'], True):
            raise AssertionError(f'{case}: restart pick used wrong codec')
        entries = target_be_entries(data['packets'].get('setup', []), scenario['targets'])
        if not entries or entries[-1]['kind'] != 'minecraft:decorated_pot':
            raise AssertionError(f'{case}: reconnect chunk has no typed pot block entity')
        require_be_root(entries[-1]['tag'], decorations, scenario['expect_item'],
                        scenario['expect_count'], scenario.get('expect_max_stack'))
        assertions.append({'name': 'reconnect_chunk_be_and_picked_components', 'passed': True})
    elif mode in ('break', 'break_bow'):
        pos = data['scenario']['pos']
        events = [p for p in data['packets'].get('break_observer', [])
                  if p['packet'] == 'level_event' and p['event_type'] == 2001 and p['pos'] == pos]
        if len(events) != 1 or events[0].get('observer') != OBSERVER_NAME:
            raise AssertionError(f'{case}: expected one independent observer LevelEvent 2001: {events!r}')
        event = events[0]
        expected_cracked = data['scenario']['expected_cracked']
        if (not isinstance(event['data'], int) or event['data'] <= 0 or event['global_event']
                or block_id(event['block_state']) != POT
                or prop(event['block_state'], 'cracked') != str(expected_cracked).lower()):
            raise AssertionError(f'{case}: wrong 2001 block-state payload: {event!r}')
        if block_id(data['blocks'].get('after')) != 'minecraft:air':
            raise AssertionError(f'{case}: destroyed pot did not become air')
        tool = data['scenario']['tool']
        if mode == 'break_bow':
            if data['inventories']['arrow_after'] is not None \
                    or not is_stack(data['inventories']['bow_after']):
                raise AssertionError(f'{case}: bow/arrow inventory invalid after shot')
        elif tool != 'empty':
            after = data['inventories']['tool_after']
            expected_id = 'minecraft:diamond_sword' if tool in ('sword', 'silk_sword') else f'minecraft:{tool}'
            if not is_stack(after) or after['id'] != expected_id or after['count'] != 1:
                raise AssertionError(f'{case}: mining tool was lost or duplicated: {after!r}')
            if tool == 'silk_sword' and after['effective'].get('minecraft:enchantments') != {'minecraft:silk_touch': 1}:
                raise AssertionError(f'{case}: Silk Touch component missing after break: {after!r}')
        assertions.append({'name': 'observer_2001_exact_block_state', 'passed': True,
                           'cracked': expected_cracked, 'state_id': event['data']})
    elif mode != 'loot':
        raise AssertionError(f'{case}: unknown scenario mode {mode!r}')
    return assertions


def canonical_packet(packet, targets):
    kind = packet['packet']
    if kind == 'open_screen':
        return {'packet': kind, 'menu': packet['menu'],
                'title_protocol': packet.get('title_protocol', packet.get('title'))}
    if kind == 'block_event':
        return {key: packet[key] for key in ('packet', 'pos', 'action_id', 'action_parameter', 'block')}
    if kind == 'block_update':
        return {key: packet[key] for key in ('packet', 'pos', 'block')}
    if kind == 'sound':
        return {
            'packet': kind, 'sound': packet['sound'], 'source': packet['source'],
            'observer': packet.get('observer'), 'raw_pos': packet['raw_pos'],
            'volume': round(packet['volume'], 6), 'pitch': round(packet['pitch'], 6),
            # Vanilla chooses a fresh random seed; deterministic pot pitch stays strict.
        }
    if kind == 'level_particles':
        return {
            'packet': kind, 'particle': packet['particle'],
            'override_limiter': packet['override_limiter'], 'always_show': packet['always_show'],
            'pos': [round(v, 6) for v in packet['pos']],
            'dist': [round(v, 6) for v in packet['dist']],
            'max_speed': [round(v, 6) for v in packet['max_speed']],
            'count': packet['count'], 'randomization': packet['randomization'],
            'observer': packet.get('observer'),
        }
    if kind == 'level_event':
        return {key: packet.get(key) for key in
                ('packet', 'event_type', 'pos', 'data', 'block_state', 'global_event', 'observer')}
    raise ValueError(f'unsupported canonical packet {kind}')


def canonical_case(data, case='canonical_case'):
    validate_packet_semantics(case, data)
    targets = data['scenario']['targets']
    packets = {}
    for phase, observed in data['packets'].items():
        selected = []
        for packet in observed:
            kind = packet['packet']
            keep = (kind == 'open_screen'
                    or (kind == 'block_event' and packet['pos'] in targets)
                    or (kind == 'block_update' and packet['pos'] in targets)
                    or near_pot_sound(packet, targets)
                    or near_dust(packet, targets)
                    or (kind == 'level_event' and packet['event_type'] == 2001
                        and packet['pos'] in targets))
            if keep:
                selected.append(canonical_packet(packet, targets))
        result = {}
        if selected:
            # TCP packet order and repeated authoritative updates are semantic;
            # never sort them by kind or deduplicate them away.
            result['events'] = selected
        be_states = []
        for entry in target_be_entries(observed, targets):
            if entry['kind'] != 'minecraft:decorated_pot':
                raise AssertionError(f'unexpected target block-entity kind: {entry!r}')
            be_states.append({'pos': entry['pos'], 'kind': entry['kind'], 'tag': entry['tag']})
        if be_states:
            result['be_states'] = be_states
        if phase in ('pick_plain', 'pick_data', 'restart_pick'):
            result['pick_sync'] = pick_sync(data, phase)
        if data['mode'] == 'crafting' and phase == 'grid_3':
            result['craft_result'] = crafting_result(data)
        packets[phase] = result
    return {
        'mode': data['mode'],
        'scenario': data['scenario'],
        'blocks': data['blocks'],
        'inventories': canonical_value(data['inventories']),
        'packets': packets,
        'crosshair_nonempty': bool(data['crosshair']),
    }


def canonical_differences(vanilla, steel, path='', limit=20):
    differences = []

    def visit(left, right, current):
        if len(differences) >= limit:
            return
        if type(left) is not type(right):
            differences.append({'path': current, 'vanilla': left, 'steel': right})
        elif isinstance(left, dict):
            for key in sorted(set(left) | set(right)):
                child = f'{current}/{key}'
                if key not in left or key not in right:
                    differences.append({'path': child, 'missing_in': 'vanilla' if key not in left else 'steel'})
                else:
                    visit(left[key], right[key], child)
        elif isinstance(left, list):
            if len(left) != len(right):
                differences.append({'path': f'{current}/length', 'vanilla': len(left), 'steel': len(right)})
            for index, (a, b) in enumerate(zip(left, right)):
                visit(a, b, f'{current}/{index}')
        elif left != right:
            differences.append({'path': current, 'vanilla': left, 'steel': right})

    visit(vanilla, steel, path)
    return differences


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
            return {'uuid': str(identity), 'name': name, 'level': 4, 'bypassesPlayerLimit': False}

        ops = json.dumps([offline_op('flintmc_testbot'), offline_op(OBSERVER_NAME)], indent=2)
        if self.engine == 'vanilla':
            (self.root / 'eula.txt').write_text('eula=true\n')
            (self.root / 'ops.json').write_text(ops)
            generator = json.dumps({'layers': [{'block': 'minecraft:air', 'height': 1}],
                                    'biome': 'minecraft:plains'}, separators=(',', ':'))
            (self.root / 'server.properties').write_text(
                'server-port=25585\nenable-rcon=true\nrcon.port=25595\n'
                f'rcon.password={self.password}\nonline-mode=false\n'
                'view-distance=6\nsimulation-distance=6\nspawn-protection=0\n'
                'pause-when-empty-seconds=-1\nallow-flight=true\n'
                f'level-type=minecraft:flat\ngenerator-settings={generator}\n'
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
                raise RuntimeError(f'{self.engine} exited during boot; see {log_path}')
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
        self.cmd('forceload add -64 -48 63 47')
        for pos in [(-56, -40), (56, 40)]:
            self.check(f'loaded {pos[0]} {PLATFORM_Y} {pos[1]}', wait=120)
        if initialize:
            self.initialize_world()

    def ensure_probe(self):
        if smoke.probe_reply(self.cmd('scoreboard players get probe ci', allow_error=True)):
            return
        self.cmd('scoreboard objectives add ci dummy', allow_error=True)
        self.cmd('scoreboard players set probe ci 731')
        if not smoke.probe_reply(self.cmd('scoreboard players get probe ci')):
            raise AssertionError(f'{self.engine}: failed to initialize RCON probe')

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
        for rule, value in [('advance_time', 'false'), ('advance_weather', 'false'),
                            ('spawn_mobs', 'false'), ('mob_griefing', 'false'),
                            ('random_tick_speed', '0')]:
            self.cmd(f'gamerule {rule} {value}')
        self.cmd('difficulty normal')
        self.cmd('time set noon')
        self.cmd('weather clear')
        self.cmd(f'setworldspawn 0 {PLATFORM_Y + 1} 0')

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
        branch = 'if' if expected else 'unless'
        last = ''
        while time.monotonic() < deadline:
            last = self.cmd(f'execute {branch} {condition} run scoreboard players get probe ci')
            if smoke.probe_reply(last):
                return
            time.sleep(0.05 if wait <= 5 else 0.15)
        raise AssertionError(f'{self.engine}: condition not satisfied: {condition}; last={last!r}')

    def observe(self, condition, seconds=1.0):
        deadline = time.monotonic() + seconds
        while True:
            reply = self.cmd(f'execute if {condition} run scoreboard players get probe ci')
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

    def item_selector(self, pos, item, count=None, single=False):
        count_nbt = '' if count is None else f',count:{count}'
        single_args = ',sort=nearest,limit=1' if single else ''
        x, y, z = pos
        return (f'@e[type=minecraft:item,nbt={{Item:{{id:"{namespaced(item)}"{count_nbt}}}}},'
                f'x={x},y={y},z={z},distance=..6{single_args}]')

    def item_entity_count(self, pos, item, count=None):
        self.cmd('scoreboard players set f24_count ci 0')
        self.cmd(f'execute as {self.item_selector(pos, item, count)} run scoreboard players add f24_count ci 1')
        reply = self.cmd('scoreboard players get f24_count ci')
        match = re.search(r'f24_count has (-?\d+) \[ci\]', reply)
        if not match:
            raise AssertionError(f'unrecognized item count reply: {reply!r}')
        return int(match.group(1))

    def record_item_count(self, case, name, pos, item, expected, count=None):
        observed = self.item_entity_count(pos, item, count)
        if observed != expected:
            raise AssertionError(f'{self.engine} {case}/{name}: expected {expected} item entities '
                                 f'for {item} x{count}, got {observed}')
        self.assertions.append({'case': case, 'name': name, 'passed': True, 'observed': observed})

    def prepare_support(self, pos):
        x, y, z = pos
        self.cmd(f'fill {x - 1} {y - 1} {z} {x + 1} {y + 2} {z} minecraft:air')
        self.cmd(f'setblock {x} {y - 1} {z} minecraft:stone')

    def prepare_filled_pot(self, pos, item='diamond', count=3, max_stack=None):
        self.prepare_support(pos)
        self.cmd(f'setblock {xyz(pos)} minecraft:decorated_pot[facing=south,cracked=false,waterlogged=false]'
                 f'{pot_nbt(item, count, max_stack)}')
        self.record_check('_fixtures', f'pot_fixture_{pos_text(pos)}',
                          f'data block {xyz(pos)} {pot_nbt(item, count, max_stack)}')

    def binary_pins(self, client_binary):
        data = {
            'git_head': subprocess.check_output(['git', '-C', str(REPO), 'rev-parse', 'HEAD'], text=True).strip(),
            'client_sha256': hashlib.sha256(client_binary.resolve().read_bytes()).hexdigest(),
            'azalea_rev': AZALEA_REV,
            'azalea_codec_backports': AZALEA_CODEC_BACKPORTS,
            'azalea_protocol_backports': AZALEA_PROTOCOL_BACKPORTS,
            'client_rust_toolchain': 'nightly-2026-11-24',
        }
        if self.engine == 'vanilla':
            digest = hashlib.sha1(self.vanilla_jar.resolve().read_bytes()).hexdigest()
            if digest != VANILLA_JAR_SHA1:
                raise AssertionError(f'wrong official Vanilla 26.3 jar SHA-1: {digest}')
            data.update(vanilla_jar_sha1=digest, steel_sha256=None)
        else:
            data.update(vanilla_jar_sha1=None,
                        steel_sha256=hashlib.sha256(self.steel_binary.resolve().read_bytes()).hexdigest())
        return data

    def save_manifest(self, status, error=None, client_binary=None):
        pins = self.binary_pins(client_binary) if client_binary is not None else None
        if pins is not None:
            (self.output / 'pins.json').write_text(json.dumps(pins, indent=2))
        payload = {
            'schema': 1, 'engine': self.engine, 'pins': pins, 'status': status,
            'protocol_client': 'Azalea b18059bd + disclosed 26.3 codec/action backports (#407/#409/#410)',
            'human_live': 'NOT RUN', 'cases': self.cases,
            'assertions': [a for a in self.assertions if a['case'] != '_fixtures'],
            'fixture_assertions': [a for a in self.assertions if a['case'] == '_fixtures'],
            'observations': self.observations, 'error': error,
        }
        (self.output / 'manifest.json').write_text(json.dumps(payload, indent=2))
        (self.output / 'rcon-transcript.json').write_text(json.dumps(self.transcript, indent=2))
        (self.output / 'diagnostic-summary.json').write_text(json.dumps({
            'engine': self.engine, 'status': status, 'error': error,
            'transcript_entries': len(self.transcript),
            'first_entries': self.transcript[:16], 'last_entries': self.transcript[-8:],
            'completed_cases': list(self.cases),
            'failed_assertions': [a for a in self.assertions if not a.get('passed')],
        }, indent=2))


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
            self.engine.assertions.append({'case': case, 'name': 'client_protocol_validation',
                                           'passed': False, 'error': str(error)})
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
        decoder_error = ('Error reading packet' in stderr or 'panicked at' in stderr
                         or 'Failed to send packet' in stderr)
        if code != 0 or decoder_error or not output.exists():
            raise AssertionError(f'{self.engine.engine} client case {case} failed '
                                 f'(exit {code}, decoder_error={decoder_error})\n'
                                 f'stdout:\n{stdout[-3000:]}\nstderr:\n{stderr[-6000:]}')
        data = json.loads(output.read_text())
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
                                    text=True, timeout=150, check=False)
        return self.validate(case, output, result.returncode, stdout_path, stderr_path)

    @staticmethod
    def wait_marker(process, marker, stdout_parts, timeout=120):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise AssertionError(f'interactive client exited {process.returncode} before {marker}')
            ready, _, _ = select.select([process.stdout], [], [], min(0.5, deadline - time.monotonic()))
            if not ready:
                continue
            line = process.stdout.readline()
            if line:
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
                controller(process, stdout_parts)
                remaining, _ = process.communicate(timeout=150)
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


def continue_client(process):
    process.stdin.write('continue\n')
    process.stdin.flush()


def run_engine(engine, client_binary):
    client = ClientRunner(client_binary, engine)
    try:
        engine.boot(initialize=True)

        storage = [-40, POT_Y, 0]
        engine.prepare_support(storage)
        comparator = [storage[0], storage[1], storage[2] - 1]
        wire = [storage[0], storage[1], storage[2] - 2]
        engine.cmd(f'setblock {comparator[0]} {comparator[1] - 1} {comparator[2]} minecraft:stone')
        engine.cmd(f'setblock {wire[0]} {wire[1] - 1} {wire[2]} minecraft:stone')
        engine.cmd(f'setblock {xyz(comparator)} minecraft:comparator[facing=south]')
        engine.cmd(f'setblock {xyz(wire)} minecraft:redstone_wire')

        def storage_gate(process, parts):
            client.wait_marker(process, 'F24_PLACED', parts)
            engine.record_check('storage', 'empty_comparator_0',
                                f'block {xyz(wire)} minecraft:redstone_wire[power=0]')
            engine.record_check('storage', 'item_prototype_all_brick_sherds',
                                f'data block {xyz(storage)} {{sherds:{sherds_nbt(BRICKS)}}}')
            engine.record_check('storage', 'new_pot_has_no_item',
                                f'data block {xyz(storage)} item', expected=False)
            continue_client(process)
            for count, signal in ((1, 1), (8, 8), (16, 15)):
                client.wait_marker(process, f'F24_COUNT_{count}', parts)
                engine.record_check('storage', f'comparator_count_{count}_signal_{signal}',
                                    f'block {xyz(wire)} minecraft:redstone_wire[power={signal}]')
                engine.record_check('storage', f'item_count_{count}_max_16',
                                    f'data block {xyz(storage)} {{item:{item_nbt("diamond", count, 16)}}}')
                engine.record_observation('storage', f'nbt_at_{count}', f'data get block {xyz(storage)}')
                continue_client(process)

        client.interactive('storage', 'storage', {'pos': pos_text(storage)}, storage_gate)
        engine.record_check('storage', 'full_after_all_rejections',
                            f'data block {xyz(storage)} {{item:{item_nbt("diamond", 16, 16)}}}')

        table, crafted = [-15, POT_Y, 0], [-10, POT_Y, 0]
        engine.prepare_support(table)
        engine.prepare_support(crafted)
        engine.cmd(f'setblock {xyz(table)} minecraft:crafting_table')
        client.run('crafting', 'crafting', table=pos_text(table), target=pos_text(crafted))
        engine.record_check('crafting', 'crafted_four_face_sherds_no_item',
                            f'data block {xyz(crafted)} {pot_nbt()}')
        engine.record_observation('crafting', 'placed_crafted_be', f'data get block {xyz(crafted)}')

        loot = [5, POT_Y, 0]
        engine.prepare_support(loot)
        loot_fixture = '{' + f'sherds:{sherds_nbt()},' + \
            'LootTable:"minecraft:blocks/diamond_block",LootTableSeed:23L}'
        engine.cmd(f'setblock {xyz(loot)} minecraft:decorated_pot[facing=south]{loot_fixture}')
        engine.record_check('loot', 'deferred_loot_fixture', f'data block {xyz(loot)} {loot_fixture}')

        def loot_gate(process, parts):
            client.wait_marker(process, 'F24_LOOT_UNPACKED', parts)
            # Empty-hand useItemOn calls getTheItem before TRY_WITH_EMPTY_HAND,
            # then useWithoutItem emits the rejection feedback.
            engine.record_check('loot', 'empty_hand_unpacks_exactly_one',
                                f'data block {xyz(loot)} {pot_nbt("diamond_block", 1)}')
            engine.record_check('loot', 'empty_hand_clears_loot_table',
                                f'data block {xyz(loot)} LootTable', expected=False)
            continue_client(process)

        client.interactive('loot', 'loot', {'pos': pos_text(loot)}, loot_gate)
        engine.record_check('loot', 'item_use_stacks_unpacked_loot_to_two',
                            f'data block {xyz(loot)} {pot_nbt("diamond_block", 2)}')
        engine.record_check('loot', 'loot_table_cleared', f'data block {xyz(loot)} LootTable', expected=False)
        engine.record_observation('loot', 'unpacked_be', f'data get block {xyz(loot)}')

        source, plain, with_data = [20, POT_Y, 0], [25, POT_Y, 0], [30, POT_Y, 0]
        engine.prepare_filled_pot(source, count=5, max_stack=16)
        engine.prepare_support(plain)
        engine.prepare_support(with_data)
        client.run('pick_replace', 'pick_replace', pos=pos_text(source),
                   **{'plain-target': pos_text(plain), 'data-target': pos_text(with_data)})
        engine.record_check('pick_replace', 'source_unchanged',
                            f'data block {xyz(source)} {pot_nbt("diamond", 5, 16)}')
        engine.record_check('pick_replace', 'plain_clone_has_only_decorations',
                            f'data block {xyz(plain)} {pot_nbt()}')
        engine.record_check('pick_replace', 'ctrl_clone_restores_typed_contents',
                            f'data block {xyz(with_data)} {pot_nbt("diamond", 5, 16)}')

        engine.cmd('save-all')
        engine.stop()
        engine.boot(initialize=False)
        restart_specs = [
            ('storage', storage, 'diamond', 16, 16),
            ('crafted', crafted, 'diamond', 0, None),
            ('pick_plain', plain, 'diamond', 0, None),
            ('pick_data', with_data, 'diamond', 5, 16),
            ('loot', loot, 'diamond_block', 2, 64),
        ]
        for name, pos, item, count, max_stack in restart_specs:
            case = f'restart/{name}'
            args = {'pos': pos_text(pos), 'expect-item': namespaced(item), 'expect-count': count}
            if max_stack is not None:
                args['expect-max-stack'] = max_stack
            client.run(case, 'restart_pick', **args)
            decorations = BRICKS if name == 'storage' else SHERDS
            engine.record_check(case, 'disk_be_item_sherds_and_components_survive',
                                f'data block {xyz(pos)} {pot_nbt(item, count, max_stack, decorations)}')
            engine.record_observation(case, 'reloaded_be', f'data get block {xyz(pos)}')

        # Extract from the exact full storage pot whose disk persistence was just
        # observed. Lock first so an enabled hopper gets no accidental early pull.
        hopper = [storage[0], storage[1] - 1, storage[2]]
        barrel = [storage[0] + 1, storage[1] - 1, storage[2]]
        lock = [storage[0] - 1, storage[1] - 1, storage[2]]
        engine.cmd(f'setblock {xyz(lock)} minecraft:redstone_block')
        engine.cmd(f'setblock {xyz(hopper)} minecraft:hopper[facing=east]')
        engine.cmd(f'setblock {xyz(barrel)} minecraft:barrel[facing=up]')
        engine.record_check('automation', 'locked_hopper_disabled',
                            f'block {xyz(hopper)} minecraft:hopper[enabled=false]')
        engine.observe(f'data block {xyz(storage)} {{item:{item_nbt("diamond", 16, 16)}}}', seconds=0.6)
        engine.assertions.append({'case': 'automation', 'name': 'locked_hopper_preserves_full_pot', 'passed': True})
        engine.record_check('automation', 'locked_hopper_own_inventory_empty',
                            f'data block {xyz(hopper)} {{Items:[]}}')
        engine.record_check('automation', 'full_signal_15_before_unlock',
                            f'block {xyz(wire)} minecraft:redstone_wire[power=15]')
        engine.cmd(f'setblock {xyz(lock)} minecraft:air')
        engine.record_check('automation', 'hopper_extracts_component_identical_stack',
                            f'data block {xyz(barrel)} {{Items:[{{Slot:0b,id:"minecraft:diamond",count:16,components:{{"minecraft:max_stack_size":16}}}}]}}',
                            wait=30)
        engine.record_check('automation', 'pot_empty_after_hopper',
                            f'data block {xyz(storage)} item', expected=False)
        engine.record_check('automation', 'comparator_returns_0',
                            f'block {xyz(wire)} minecraft:redstone_wire[power=0]')

        break_cases = [
            ('empty', [-45, POT_Y, 20], False),
            ('sword', [-30, POT_Y, 20], True),
            ('silk_sword', [-15, POT_Y, 20], False),
            ('trident', [0, POT_Y, 20], True),
            ('mace', [15, POT_Y, 20], True),
            ('bow', [30, POT_Y, 20], True),
        ]
        for tool, pos, cracked in break_cases:
            case = f'break/{tool}'
            engine.prepare_filled_pot(pos)
            engine.cmd(f'kill @e[type=minecraft:item,x={pos[0]},y={pos[1]},z={pos[2]},distance=..7]')
            engine.cmd(f'kill @e[type=minecraft:arrow,x={pos[0]},y={pos[1]},z={pos[2]},distance=..7]')
            if tool == 'bow':
                try:
                    client.run(case, 'break_bow', pos=pos_text(pos))
                except BaseException:
                    arrow = (f'@e[type=minecraft:arrow,x={pos[0]},y={pos[1]},z={pos[2]},'
                             'distance=..12,sort=nearest,limit=1]')
                    engine.record_observation(case, 'failed_arrow_state', f'data get entity {arrow}')
                    engine.record_observation(case, 'failed_bow_hand',
                                              'data get entity flintmc_testbot SelectedItem')
                    engine.record_observation(case, 'projectile_rule',
                                              'gamerule projectiles_can_break_blocks')
                    raise
            else:
                client.run(case, 'break', pos=pos_text(pos), tool=tool)
            engine.record_check(case, 'pot_removed', f'block {xyz(pos)} minecraft:air')
            engine.record_item_count(case, 'contents_spill_once', pos, 'diamond', 1, count=3)
            engine.record_item_count(case, 'intact_pot_drop_count', pos, 'decorated_pot', 0 if cracked else 1, count=1)
            if not cracked:
                # The unbounded count assertion above proves uniqueness; Vanilla's
                # /data entity grammar additionally requires a single selector.
                selector = engine.item_selector(pos, 'decorated_pot', 1, single=True)
                expected = f'{{Item:{{id:"minecraft:decorated_pot",count:1,components:{{"minecraft:pot_decorations":{sherds_nbt()}}}}}}}'
                engine.record_check(case, 'intact_drop_preserves_four_sherds',
                                    f'data entity {selector} {expected}')
            for side, sherd in SHERDS.items():
                engine.record_item_count(case, f'{side}_dynamic_drop', pos, sherd, 1 if cracked else 0, count=1)
            drops = engine.item_selector(pos, 'diamond', 3, single=True)
            engine.record_observation(case, 'drops', f'data get entity {drops}')
            engine.cmd(f'kill @e[type=minecraft:item,x={pos[0]},y={pos[1]},z={pos[2]},distance=..7]')
            engine.cmd(f'kill @e[type=minecraft:arrow,x={pos[0]},y={pos[1]},z={pos[2]},distance=..7]')

        engine.cmd('save-all')
        engine.stop()
        engine.save_manifest('pass', client_binary=client_binary)
        return engine.output / 'manifest.json'
    except BaseException as error:
        engine.save_manifest('fail', str(error), client_binary=client_binary)
        engine.abort()
        raise


def compare_results(vanilla, steel, output):
    if vanilla['status'] != 'pass' or steel['status'] != 'pass':
        raise AssertionError('paired comparison requires two complete PASS manifests')
    vp, sp = vanilla.get('pins'), steel.get('pins')
    if not vp or not sp or vp.get('git_head') != sp.get('git_head'):
        raise AssertionError('engine manifests are not pinned to the same git HEAD')
    if not vp.get('client_sha256') or vp.get('client_sha256') != sp.get('client_sha256'):
        raise AssertionError('Vanilla and Steel did not use the identical client binary')
    if (vp.get('azalea_rev') != AZALEA_REV or sp.get('azalea_rev') != AZALEA_REV
            or vp.get('azalea_codec_backports') != AZALEA_CODEC_BACKPORTS
            or sp.get('azalea_codec_backports') != AZALEA_CODEC_BACKPORTS):
        raise AssertionError('engine manifests lack the identical disclosed 26.3 client codec pins')
    if (vp.get('azalea_protocol_backports') != AZALEA_PROTOCOL_BACKPORTS
            or sp.get('azalea_protocol_backports') != AZALEA_PROTOCOL_BACKPORTS):
        raise AssertionError('engine manifests lack the identical disclosed 26.3 client protocol pins')
    if vp.get('vanilla_jar_sha1') != VANILLA_JAR_SHA1 or not sp.get('steel_sha256'):
        raise AssertionError('engine binary pins are missing or Vanilla is not official 26.3')
    if set(vanilla['cases']) != EXPECTED_CASES or set(steel['cases']) != EXPECTED_CASES:
        raise AssertionError('engine case inventories do not cover the exact 15-case F-24 matrix')
    if not all(a.get('passed') for manifest in (vanilla, steel)
               for a in (*manifest['assertions'], *manifest.get('fixture_assertions', []))):
        raise AssertionError('a PASS manifest contains a failed assertion')
    failures, summaries, compared = [], [], []
    protocol_assertions = set()
    for case in sorted(vanilla['cases']):
        v = json.loads((vanilla['_root'] / vanilla['cases'][case]).read_text())
        s = json.loads((steel['_root'] / steel['cases'][case]).read_text())
        try:
            v_protocol = validate_packet_semantics(case, v)
            s_protocol = validate_packet_semantics(case, s)
            vc, sc = canonical_case(v, case), canonical_case(s, case)
        except (AssertionError, ValueError) as error:
            failures.append({'case': case, 'protocol_validation': str(error)})
            summaries.append({'case': case, 'protocol_validation': str(error)})
            continue
        protocol_assertions.update((case, a['name']) for a in (*v_protocol, *s_protocol))
        if vc == sc:
            compared.append(case)
        else:
            failures.append({'case': case, 'vanilla': vc, 'steel': sc})
            summaries.append({'case': case, 'differences': canonical_differences(vc, sc)})
    va = {(a['case'], a['name']) for a in vanilla['assertions'] if a['passed']}
    sa = {(a['case'], a['name']) for a in steel['assertions'] if a['passed']}
    if not protocol_assertions <= va or not protocol_assertions <= sa:
        failures.append({'case': '_protocol_assertion_coverage',
                         'vanilla_missing': sorted(protocol_assertions - va),
                         'steel_missing': sorted(protocol_assertions - sa)})
    asserted_cases = {case for case, _ in va}
    missing_server_cases = (set(vanilla['cases']) | {'automation'}) - asserted_cases
    if missing_server_cases:
        failures.append({'case': '_server_assertion_coverage',
                         'missing': sorted(missing_server_cases)})
    if va != sa:
        failures.append({'case': '_server_assertions', 'vanilla_only': sorted(va - sa),
                         'steel_only': sorted(sa - va)})
    result = {
        'schema': 1, 'passed': not failures,
        'paired_cases': len(vanilla['cases']), 'matched_cases': len(compared),
        'server_assertions_per_engine': len(va),
        'protocol_assertions_per_engine': len(protocol_assertions),
        'vanilla_reference': 'official Mojang 26.3 server, Java 25',
        'vanilla_jar_sha1': VANILLA_JAR_SHA1,
        'protocol_client': 'pinned Azalea b18059bd + disclosed 26.3 codec/action backports; not the official graphical client',
        'azalea_rev': AZALEA_REV, 'azalea_codec_backports': AZALEA_CODEC_BACKPORTS,
        'azalea_protocol_backports': AZALEA_PROTOCOL_BACKPORTS,
        'human_live': 'NOT RUN',
        'human_live_required': [
            'rendered four-face sherd models and placement orientation',
            'visible positive/negative wobble animation and dust plume pixels',
            'audible insert/insert_fail/intact break/cracked shatter output',
            'visual crafting GUI layout and manual mouse/Ctrl+pick ergonomics',
            'F3/debug-screen visual observations',
        ],
        'failures': failures, 'failure_summaries': summaries,
    }
    (output / 'comparison.json').write_text(json.dumps(result, indent=2))
    (output / 'comparison-summary.json').write_text(json.dumps(
        {key: value for key, value in result.items() if key != 'failures'}, indent=2))
    return result


def compare_manifest_paths(vanilla_path, steel_path, output):
    vanilla = json.loads(vanilla_path.read_text())
    steel = json.loads(steel_path.read_text())
    vanilla['_root'] = vanilla_path.parent
    steel['_root'] = steel_path.parent
    comparison = compare_results(vanilla, steel, output)
    print(json.dumps({k: v for k, v in comparison.items() if k != 'failures'}, indent=2), flush=True)
    if not comparison['passed']:
        raise AssertionError(f'{len(comparison["failures"])} paired cases differ; see comparison.json')
    print('F-24 PAIRED PROTOCOL PASS; human-live visual/audio checks remain NOT RUN', flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--vanilla-jar', type=Path, required=True)
    parser.add_argument('--steel-binary', type=Path, required=True)
    parser.add_argument('--client', type=Path, required=True)
    parser.add_argument('--workdir', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--engine', choices=['vanilla', 'steel'])
    parser.add_argument('--compare-only', action='store_true')
    args = parser.parse_args()
    if args.engine and args.compare_only:
        parser.error('--engine and --compare-only are mutually exclusive')
    resume = bool(args.engine or args.compare_only)
    args.workdir.mkdir(parents=True, exist_ok=resume)
    args.output.mkdir(parents=True, exist_ok=resume)
    (args.output / 'pins.json').write_text(json.dumps({
        'minecraft': '26.3', 'vanilla_jar_sha1': VANILLA_JAR_SHA1,
        'vanilla_sources': '74720c2890f22942b72d7d84958eff1b3f72b95b',
        'mcmeta': '538b2b167248c648b2198f2c0d56eced10dfc0cf',
        'flint_cli': '8b5a3f30692472c23674e18d5ae1041299b939d7',
        'azalea': AZALEA_REV, 'azalea_codec_backports': AZALEA_CODEC_BACKPORTS,
        'azalea_protocol_backports': AZALEA_PROTOCOL_BACKPORTS,
        'flint_core': 'a6f4d12c02cd37877d5b77e81b51477b16ab54c3',
        'platform_y': PLATFORM_Y, 'scope': 'paired protocol/server mechanics; human_live=NOT RUN',
    }, indent=2))
    if args.compare_only:
        compare_manifest_paths(args.output / 'vanilla/manifest.json',
                               args.output / 'steel/manifest.json', args.output)
        return 0
    manifests = {}
    for name in (['vanilla', 'steel'] if not args.engine else [args.engine]):
        print(f'=== F-24 DecoratedPot paired client: {name} ===', flush=True)
        engine = EngineServer(name, args.workdir / name, args.output / name,
                              vanilla_jar=args.vanilla_jar if name == 'vanilla' else None,
                              steel_binary=args.steel_binary if name == 'steel' else None)
        manifests[name] = run_engine(engine, args.client)
    if args.engine:
        print(f'{args.engine}: PASS (single-engine diagnostic; not a paired PASS)', flush=True)
        return 0
    compare_manifest_paths(manifests['vanilla'], manifests['steel'], args.output)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
