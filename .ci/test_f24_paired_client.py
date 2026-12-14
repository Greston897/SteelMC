import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location('f24_paired_client', HERE / 'f24_paired_client.py')
f24 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(f24)

POS = [4, -61, 0]


def typed(wire, value):
    return {'wire_hex': wire, 'typed': value}


def stack(item, count=1, components=None, effective=None):
    if effective is None:
        effective = {'minecraft:max_stack_size': {'count': 64}}
    return {'id': f24.namespaced(item), 'count': count,
            'components': components or {}, 'effective': effective}


def decoration_value(decorations):
    return {side: None if item is None else stack(item)
            for side, item in decorations.items()}


def pot_stack(decorations=None, stored=None, leak_be=False):
    decorations = f24.SHERDS if decorations is None else decorations
    deco = decoration_value(decorations)
    components = {'minecraft:pot_decorations': typed('00', deco)}
    effective = {'minecraft:max_stack_size': {'count': 64},
                 'minecraft:pot_decorations': deco}
    if stored is not None:
        contents = {'items': [stored]}
        components['minecraft:container'] = typed('01', contents)
        effective['minecraft:container'] = contents
    if leak_be:
        components['minecraft:block_entity_data'] = typed(
            '00', {'kind': 'minecraft:decorated_pot', 'data': {}})
    return stack('decorated_pot', components=components, effective=effective)


def limited_diamond(count):
    return stack('diamond', count,
                 components={'minecraft:max_stack_size': typed('10', {'count': 16})},
                 effective={'minecraft:max_stack_size': {'count': 16}})


def nbt_string(value):
    return {'t': 'string', 'v': value}


def nbt_int(value):
    return {'t': 'int', 'v': value}


def nbt_compound(value):
    return {'t': 'compound', 'v': value}


def be_root(decorations=None, item='diamond', count=5, max_stack=16):
    decorations = f24.SHERDS if decorations is None else decorations
    compound = {}
    if any(value is not None for value in decorations.values()):
        compound['sherds'] = nbt_compound({
            side: nbt_compound({'id': nbt_string(value)})
            for side, value in decorations.items() if value is not None
        })
    if count:
        stored = {'id': nbt_string(f24.namespaced(item)), 'count': nbt_int(count)}
        if max_stack is not None and max_stack != 64:
            stored['components'] = nbt_compound({'minecraft:max_stack_size': nbt_int(max_stack)})
        compound['item'] = nbt_compound(stored)
    return {'name': '', 'tag': compound}


def base_case(mode, targets=None):
    return {
        'schema': 1, 'client_evidence': 'azalea-26.3-protocol',
        'client_codec_compat': f24.CLIENT_CODEC_COMPAT,
        'client_protocol_compat': f24.CLIENT_PROTOCOL_COMPAT, 'human_live': 'NOT RUN',
        'mode': mode, 'scenario': {'pos': POS, 'targets': targets or [POS]},
        'packets': {}, 'blocks': {}, 'inventories': {},
        'crosshair': {'aim': 'BlockHitResult(...)'},
    }


def sound(sound_id, pitch, seed=123):
    return {'packet': 'sound', 'sound': sound_id, 'source': 'Blocks',
            'raw_pos': [36, -484, 4], 'pos': [4.5, -60.5, 0.5],
            'volume': 1.0, 'pitch': pitch, 'seed': seed}


def wobble(style):
    return {'packet': 'block_event', 'pos': POS, 'action_id': 1,
            'action_parameter': style, 'block': f24.POT}


def dust():
    return {'packet': 'level_particles', 'particle': 'minecraft:dust_plume',
            'override_limiter': False, 'always_show': False,
            'pos': [4.5, -59.8, 0.5], 'dist': [0.0, 0.0, 0.0],
            'max_speed': [0.0, 0.0, 0.0], 'count': 7,
            'randomization': 'Default'}


def storage_case():
    data = base_case('storage')
    data['scenario'].update(max_stack_size=16, stored_count=16)
    for count in range(1, 17):
        phase = f'insert_{count:02}'
        data['packets'][phase] = [wobble(0), sound(f24.INSERT_SOUND, 0.7 + 0.5 * count / 16), dust()]
        data['inventories'][f'held_after_{count:02}'] = (
            limited_diamond(16 - count) if count < 16 else None)
    for phase in ('reject_full', 'reject_other', 'reject_empty'):
        data['packets'][phase] = [wobble(1), sound(f24.FAIL_SOUND, 1.0)]
    data['inventories']['held_after_full'] = limited_diamond(1)
    data['inventories']['held_after_other'] = stack('emerald')
    hotbar = [None] * 9
    hotbar[2], hotbar[3] = limited_diamond(1), stack('emerald')
    data['inventories']['final_inventory'] = {'hotbar': hotbar, 'main': [None] * 27, 'selected': 8}
    data['blocks']['final'] = 'minecraft:decorated_pot[cracked=false,facing=south,waterlogged=false]'
    return data


def crafting_case():
    data = base_case('crafting', [POS, [9, -61, 0]])
    data['scenario'].update(table=POS, pos=[9, -61, 0], crafted_hotbar_slot=8)
    data['packets']['open_crafting'] = [
        {'packet': 'open_screen', 'container_id': 1, 'menu': 'minecraft:crafting', 'title': '',
         'title_protocol': 'Translatable { key: "container.crafting" }'},
        {'packet': 'container_set_content', 'container_id': 1, 'state_id': 1,
         'items': [None] * 46, 'carried': None},
    ]
    result = pot_stack()
    data['packets']['grid_3'] = [
        {'packet': 'container_set_slot', 'container_id': 1, 'state_id': 5, 'slot': 0, 'item': result},
    ]
    data['inventories']['recipe_result'] = result
    hotbar = [None] * 9
    hotbar[8] = result
    data['inventories']['crafted_inventory'] = {'hotbar': hotbar, 'main': [None] * 27, 'selected': 8}
    data['inventories']['recipe_menu_after_take'] = {
        'label': 'after_take', 'slots': [None] * 46, 'carried': None,
    }
    data['blocks']['place_crafted_block'] = 'minecraft:decorated_pot[cracked=false,facing=south,waterlogged=false]'
    return data


def loot_case():
    data = base_case('loot')
    data['scenario'].update(loot_table='minecraft:blocks/diamond_block', seed='23')
    data['packets']['loot_empty'] = [wobble(1), sound(f24.FAIL_SOUND, 1.0)]
    data['packets']['loot_insert'] = [
        wobble(0), sound(f24.INSERT_SOUND, 0.7 + 0.5 * 2 / 64), dust(),
    ]
    data['inventories']['empty_after_loot'] = None
    data['inventories']['block_after_insert'] = None
    data['inventories']['final_inventory'] = {
        'hotbar': [None] * 9, 'main': [None] * 27, 'selected': 0,
    }
    data['blocks']['final'] = 'minecraft:decorated_pot[cracked=false,facing=south,waterlogged=false]'
    return data


def pick_case():
    targets = [POS, [9, -61, 0], [14, -61, 0]]
    data = base_case('pick_replace', targets)
    data['scenario'].update(
        plain_target=targets[1], data_target=targets[2],
        plain_pick={'packet_id': '0x24', 'wire_hex': f24.pick_packet_hex(POS, False),
                    'include_data': False, 'requested_hotbar': 0, 'selected_hotbar': 0},
        data_pick={'packet_id': '0x24', 'wire_hex': f24.pick_packet_hex(POS, True),
                   'include_data': True, 'requested_hotbar': 1, 'selected_hotbar': 1},
    )
    for phase, selected, held in (
        ('pick_plain', 0, pot_stack()),
        ('pick_data', 1, pot_stack(stored=limited_diamond(5))),
    ):
        data['packets'][phase] = [
            {'packet': 'set_held_slot', 'slot': selected},
            {'packet': 'container_set_slot', 'container_id': 0, 'state_id': 9,
             'slot': 36 + selected, 'item': held},
        ]
        data['inventories'][f'{phase}_held_selected'] = selected
        data['inventories'][f'{phase}_held'] = held
    return data


def restart_case(name='restart/pick_data', decorations=None, item='diamond', count=5, max_stack=16):
    decorations = f24.SHERDS if decorations is None else decorations
    stored = None if count == 0 else (
        limited_diamond(count) if max_stack == 16 else stack(item, count))
    held = pot_stack(decorations, stored)
    data = base_case('restart_pick')
    data['scenario'].update(expect_item=f24.namespaced(item), expect_count=count,
                            expect_max_stack=max_stack,
                            pick={'packet_id': '0x24', 'wire_hex': f24.pick_packet_hex(POS, True),
                                  'include_data': True, 'requested_hotbar': 0, 'selected_hotbar': 0})
    be = {'pos': POS, 'kind': 'minecraft:decorated_pot',
          'tag': be_root(decorations, item, count, max_stack)}
    data['packets']['setup'] = [{'packet': 'level_chunk', 'block_entities': [be]}]
    data['packets']['restart_pick'] = [
        {'packet': 'set_held_slot', 'slot': 0},
        {'packet': 'set_player_inventory', 'slot': 0, 'item': held},
    ]
    data['inventories']['restart_pick_held_selected'] = 0
    data['inventories']['restart_pick_held'] = held
    data['blocks']['reloaded'] = 'minecraft:decorated_pot[cracked=false,facing=south,waterlogged=false]'
    return data, name


def break_case(tool='sword'):
    cracked = tool in ('sword', 'trident', 'mace', 'bow')
    mode = 'break_bow' if tool == 'bow' else 'break'
    data = base_case(mode)
    data['scenario'].update(tool=tool, expected_cracked=cracked, observer=f24.OBSERVER_NAME)
    cracked_state = f'minecraft:decorated_pot[cracked={str(cracked).lower()},facing=south,waterlogged=false]'
    actor_updates = []
    if cracked:
        actor_updates.append({'packet': 'block_update', 'pos': POS, 'block': cracked_state})
    actor_updates.append({'packet': 'block_update', 'pos': POS, 'block': 'minecraft:air'})
    data['packets']['break'] = actor_updates
    data['packets']['break_observer'] = copy.deepcopy(actor_updates) + [{
        'packet': 'level_event', 'event_type': 2001, 'pos': POS, 'data': 26001,
        'block_state': cracked_state, 'global_event': False, 'observer': f24.OBSERVER_NAME,
    }]
    for packet in data['packets']['break_observer']:
        packet['observer'] = f24.OBSERVER_NAME
    data['blocks']['after'] = 'minecraft:air'
    if tool == 'bow':
        data['inventories']['arrow_after'] = None
        data['inventories']['bow_after'] = stack('bow')
    elif tool != 'empty':
        item = 'diamond_sword' if tool in ('sword', 'silk_sword') else tool
        components = {}
        effective = {'minecraft:max_stack_size': {'count': 1}, 'minecraft:damage': {'amount': 1}}
        if tool == 'silk_sword':
            enchantments = {'minecraft:silk_touch': 1}
            components['minecraft:enchantments'] = typed('01', enchantments)
            effective['minecraft:enchantments'] = enchantments
        data['inventories']['tool_after'] = stack(item, components=components, effective=effective)
    return data


def all_cases():
    cases = {
        'storage': storage_case(),
        'crafting': crafting_case(),
        'loot': loot_case(),
        'pick_replace': pick_case(),
    }
    for name, decorations, item, count, max_stack in (
        ('storage', f24.BRICKS, 'diamond', 16, 16),
        ('crafted', f24.SHERDS, 'diamond', 0, None),
        ('pick_plain', f24.SHERDS, 'diamond', 0, None),
        ('pick_data', f24.SHERDS, 'diamond', 5, 16),
        ('loot', f24.SHERDS, 'diamond_block', 2, 64),
    ):
        data, case = restart_case(f'restart/{name}', decorations, item, count, max_stack)
        cases[case] = data
    for tool in ('empty', 'sword', 'silk_sword', 'trident', 'mace', 'bow'):
        cases[f'break/{tool}'] = break_case(tool)
    assert set(cases) == f24.EXPECTED_CASES
    return cases


class F24ValidatorTests(unittest.TestCase):
    def test_drop_data_selectors_are_single_only_after_unbounded_count_checks(self):
        unbounded = f24.EngineServer.item_selector(None, POS, 'decorated_pot', 1)
        single = f24.EngineServer.item_selector(None, POS, 'decorated_pot', 1, single=True)
        self.assertNotIn('limit=', unbounded)
        self.assertIn('sort=nearest,limit=1', single)
        self.assertEqual(single.replace(',sort=nearest,limit=1', ''), unbounded)

    def test_pre_action_backport_evidence_is_rejected(self):
        self.assertEqual(f24.AZALEA_PROTOCOL_BACKPORTS,
                         ['300dfaf4ac66855008adc87a0d66d60cae3eb6c4'])
        data = storage_case()
        del data['client_protocol_compat']
        with self.assertRaisesRegex(AssertionError, 'invalid or mislabeled evidence'):
            f24.validate_packet_semantics('storage', data)

    def test_disclosed_pick_codec_handles_negative_coordinates_and_bool(self):
        self.assertEqual(f24.pick_packet_hex(POS, False), '240000010000000fc300')
        self.assertEqual(f24.pick_packet_hex(POS, True), '240000010000000fc301')
        negative = [-40, -61, 0]
        expected_packed = (((-40 & 0x3ffffff) << 38) | (-61 & 0xfff)) & ((1 << 64) - 1)
        self.assertEqual(f24.pick_packet_hex(negative, True),
                         '24' + expected_packed.to_bytes(8, 'big').hex() + '01')
        self.assertEqual(len(bytes.fromhex(f24.pick_packet_hex(negative, True))), 10)

    def test_storage_accepts_all_feedback_and_typed_limits(self):
        data = storage_case()
        assertions = f24.validate_packet_semantics('storage', data)
        self.assertEqual(len(assertions), 20)
        f24.canonical_case(data)

    def test_storage_uses_legal_split_stack_for_seventeenth_insertion(self):
        data = storage_case()
        self.assertIsNone(data['inventories']['held_after_16'])
        nonempty = copy.deepcopy(data)
        nonempty['inventories']['held_after_16'] = limited_diamond(1)
        with self.assertRaisesRegex(AssertionError, 'left slot 1 non-empty'):
            f24.validate_packet_semantics('storage', nonempty)
        incompatible = copy.deepcopy(data)
        incompatible['inventories']['held_after_full'] = stack('diamond')
        with self.assertRaisesRegex(AssertionError, 'rejected insertion changed'):
            f24.validate_packet_semantics('storage', incompatible)

    def test_storage_normalizes_only_random_seed_and_transport_windows(self):
        left, right = storage_case(), storage_case()
        right['packets']['insert_01'][1]['seed'] = 999999
        right['packets']['insert_01'].append(
            {'packet': 'container_set_slot', 'container_id': 99, 'state_id': 800,
             'slot': 37, 'item': limited_diamond(15)})
        self.assertEqual(f24.canonical_case(left), f24.canonical_case(right))
        self.assertNotEqual(
            f24.canonical_packet(left['packets']['insert_01'][1], [POS])['seed']
            if 'seed' in f24.canonical_packet(left['packets']['insert_01'][1], [POS]) else None,
            123,
        )

    def test_feedback_packet_order_and_be_repetition_are_not_sorted_away(self):
        left, right = storage_case(), storage_case()
        right['packets']['insert_01'][0], right['packets']['insert_01'][1] = (
            right['packets']['insert_01'][1], right['packets']['insert_01'][0])
        f24.validate_packet_semantics('storage', right)
        self.assertNotEqual(f24.canonical_case(left), f24.canonical_case(right))
        repeated_be = copy.deepcopy(left)
        be = {'pos': POS, 'kind': 'minecraft:decorated_pot',
              'tag': be_root(f24.BRICKS, 'diamond', 1, 16)}
        repeated_be['packets']['insert_01'].append(
            {'packet': 'block_entity_data', **be})
        self.assertNotEqual(f24.canonical_case(left), f24.canonical_case(repeated_be))

    def test_item_all_brick_prototype_and_bare_empty_use_compound_templates(self):
        self.assertEqual(f24.pot_nbt('diamond', 1, decorations=f24.EMPTY_DECORATIONS),
                         '{item:{id:"minecraft:diamond",count:1}}')
        self.assertIn('back:{id:"minecraft:angler_pottery_sherd"}', f24.sherds_nbt())
        data, case = restart_case('restart/storage', f24.BRICKS, 'diamond', 16, 16)
        f24.validate_packet_semantics(case, data)
        missing_bricks = copy.deepcopy(data)
        del missing_bricks['packets']['setup'][0]['block_entities'][0]['tag']['tag']['sherds']
        with self.assertRaisesRegex(AssertionError, "missing NBT key 'sherds'"):
            f24.validate_packet_semantics(case, missing_bricks)
        f24.require_decorations(pot_stack(f24.EMPTY_DECORATIONS), f24.EMPTY_DECORATIONS)
        bare_root = be_root(f24.EMPTY_DECORATIONS, 'diamond', 1, None)
        f24.require_be_root(bare_root, f24.EMPTY_DECORATIONS, 'diamond', 1)
        with self.assertRaisesRegex(AssertionError, 'must omit sherds'):
            f24.require_be_root(be_root(f24.BRICKS, 'diamond', 1, None),
                                f24.EMPTY_DECORATIONS, 'diamond', 1)
        string_sherd, case = restart_case()
        compound = string_sherd['packets']['setup'][0]['block_entities'][0]['tag']['tag']
        compound['sherds']['v']['back'] = nbt_string(f24.SHERDS['back'])
        with self.assertRaisesRegex(AssertionError, 'expected compound'):
            f24.validate_packet_semantics(case, string_sherd)

    def test_loot_requires_empty_hand_and_insert_feedback_without_item_loss(self):
        data = loot_case()
        assertions = f24.validate_packet_semantics('loot', data)
        self.assertEqual(len(assertions), 3)
        retained = copy.deepcopy(data)
        retained['inventories']['final_inventory']['hotbar'][0] = stack('diamond_block')
        with self.assertRaisesRegex(AssertionError, 'unexpected held stack'):
            f24.validate_packet_semantics('loot', retained)

    def test_deterministic_insert_pitch_is_blocking(self):
        data = storage_case()
        data['packets']['insert_16'][1]['pitch'] = 0.95
        with self.assertRaisesRegex(AssertionError, 'pitch=1.2'):
            f24.validate_packet_semantics('storage', data)

    def test_missing_particles_duplicate_wobble_and_pot_gui_are_blocking(self):
        missing = storage_case()
        missing['packets']['insert_01'].pop()
        with self.assertRaisesRegex(AssertionError, 'DUST_PLUME'):
            f24.validate_packet_semantics('storage', missing)
        duplicate = storage_case()
        duplicate['packets']['insert_02'].append(wobble(0))
        with self.assertRaisesRegex(AssertionError, 'one wobble'):
            f24.validate_packet_semantics('storage', duplicate)
        gui = storage_case()
        gui['packets']['reject_empty'].append(
            {'packet': 'open_screen', 'container_id': 1, 'menu': 'minecraft:generic_9x1', 'title': 'Pot'})
        with self.assertRaisesRegex(AssertionError, 'unexpectedly opened GUI'):
            f24.validate_packet_semantics('storage', gui)
        dust_on_fail = storage_case()
        dust_on_fail['packets']['reject_other'].append(dust())
        with self.assertRaisesRegex(AssertionError, 'rejected insertion emitted'):
            f24.validate_packet_semantics('storage', dust_on_fail)

    def test_crafting_preserves_recipe_to_face_mapping(self):
        data = crafting_case()
        f24.validate_packet_semantics('crafting', data)
        # Recipe back/left/right/front must not become dynamic-drop order.
        wrong = copy.deepcopy(data)
        value = wrong['inventories']['recipe_result']['effective']['minecraft:pot_decorations']
        value['back'], value['left'] = value['left'], value['back']
        with self.assertRaisesRegex(AssertionError, 'back'):
            f24.validate_packet_semantics('crafting', wrong)

    def test_crafting_requires_server_result_and_consumes_ingredients(self):
        missing = crafting_case()
        missing['packets']['grid_3'] = []
        with self.assertRaisesRegex(AssertionError, 'no server crafting-result'):
            f24.validate_packet_semantics('crafting', missing)
        retained = crafting_case()
        retained['inventories']['crafted_inventory']['hotbar'][0] = stack(f24.SHERDS['back'])
        with self.assertRaisesRegex(AssertionError, 'consume all four'):
            f24.validate_packet_semantics('crafting', retained)
        cursor = crafting_case()
        cursor['inventories']['recipe_menu_after_take']['carried'] = stack(f24.SHERDS['front'])
        with self.assertRaisesRegex(AssertionError, 'cursor was not empty'):
            f24.validate_packet_semantics('crafting', cursor)

    def test_plain_and_ctrl_pick_have_distinct_component_contracts(self):
        data = pick_case()
        assertions = f24.validate_packet_semantics('pick_replace', data)
        self.assertEqual(len(assertions), 2)
        f24.canonical_case(data)
        leaked = copy.deepcopy(data)
        leaked['inventories']['pick_data_held'] = pot_stack(stored=limited_diamond(5), leak_be=True)
        leaked['packets']['pick_data'][1]['item'] = leaked['inventories']['pick_data_held']
        with self.assertRaisesRegex(AssertionError, 'leaked into BLOCK_ENTITY_DATA'):
            f24.validate_packet_semantics('pick_replace', leaked)
        plain_with_contents = copy.deepcopy(data)
        plain_with_contents['inventories']['pick_plain_held'] = pot_stack(stored=limited_diamond(5))
        plain_with_contents['packets']['pick_plain'][1]['item'] = plain_with_contents['inventories']['pick_plain_held']
        with self.assertRaisesRegex(AssertionError, 'empty picked pot'):
            f24.validate_packet_semantics('pick_replace', plain_with_contents)

    def test_stale_pick_packet_or_missing_pick_sync_is_blocking(self):
        stale = pick_case()
        stale['scenario']['plain_pick']['wire_hex'] = '2400'
        with self.assertRaisesRegex(AssertionError, 'wrong disclosed 26.3 pick codec'):
            f24.validate_packet_semantics('pick_replace', stale)
        missing = pick_case()
        missing['packets']['pick_data'] = [missing['packets']['pick_data'][0]]
        with self.assertRaisesRegex(AssertionError, 'missing picked-stack synchronization'):
            f24.validate_packet_semantics('pick_replace', missing)

    def test_restart_requires_typed_chunk_be_and_exact_components(self):
        for name, decorations, item, count, max_stack in (
            ('restart/storage', f24.BRICKS, 'diamond', 16, 16),
            ('restart/crafted', f24.SHERDS, 'diamond', 0, None),
            ('restart/pick_data', f24.SHERDS, 'diamond', 5, 16),
            ('restart/loot', f24.SHERDS, 'diamond_block', 2, 64),
        ):
            with self.subTest(name=name):
                data, case = restart_case(name, decorations, item, count, max_stack)
                f24.validate_packet_semantics(case, data)
                f24.canonical_case(data, case)
        wrong_type, case = restart_case()
        wrong_type['packets']['setup'][0]['block_entities'][0]['tag']['tag']['item']['v']['count'] = {
            't': 'byte', 'v': 5}
        with self.assertRaisesRegex(AssertionError, 'expected int'):
            f24.validate_packet_semantics(case, wrong_type)
        loot_left, case = restart_case()
        loot_left['packets']['setup'][0]['block_entities'][0]['tag']['tag']['LootTable'] = nbt_string('x')
        with self.assertRaisesRegex(AssertionError, 'retained loot metadata'):
            f24.validate_packet_semantics(case, loot_left)

    def test_nbt_serialization_helpers_keep_large_long_and_float_bits(self):
        compound = {'seed': {'t': 'long', 'v': '9223372036854775807'},
                    'value': {'t': 'float', 'bits': 2139095040}}
        encoded = json.dumps(compound)
        self.assertIn('9223372036854775807', encoded)
        self.assertEqual(json.loads(encoded), compound)
        self.assertEqual(f24.tag(compound, 'seed', 'long')['v'], '9223372036854775807')
        with self.assertRaisesRegex(AssertionError, 'expected int'):
            f24.tag(compound, 'value', 'int')

    def test_all_destruction_modes_require_observer_2001_and_exact_cracked_state(self):
        for tool in ('empty', 'sword', 'silk_sword', 'trident', 'mace', 'bow'):
            with self.subTest(tool=tool):
                data = break_case(tool)
                f24.validate_packet_semantics(f'break/{tool}', data)
                f24.canonical_case(data)
        actor_only = break_case('sword')
        event = actor_only['packets']['break_observer'].pop()
        actor_only['packets']['break'].append(event)
        with self.assertRaisesRegex(AssertionError, 'independent observer'):
            f24.validate_packet_semantics('break/sword', actor_only)
        wrong_state = break_case('mace')
        event = wrong_state['packets']['break_observer'][-1]
        event['block_state'] = event['block_state'].replace('cracked=true', 'cracked=false')
        with self.assertRaisesRegex(AssertionError, 'wrong 2001 block-state'):
            f24.validate_packet_semantics('break/mace', wrong_state)

    def test_unknown_component_wire_difference_is_not_normalized_away(self):
        left, right = pick_case(), pick_case()
        right['inventories']['pick_plain_held']['components']['minecraft:custom_data'] = {'wire_hex': 'ff'}
        right['packets']['pick_plain'][1]['item'] = right['inventories']['pick_plain_held']
        self.assertNotEqual(f24.canonical_case(left), f24.canonical_case(right))
        self.assertTrue(f24.canonical_differences(f24.canonical_case(left), f24.canonical_case(right)))

    def test_compare_requires_complete_matching_pins_and_cases(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            fixtures = all_cases()
            case_paths, assertions = {}, []
            for case, data in fixtures.items():
                relative = f'cases/{case}.json'
                case_paths[case] = relative
                assertions.extend({'case': case, **a}
                                  for a in f24.validate_packet_semantics(case, data))
                assertions.append({'case': case, 'name': 'server_oracle', 'passed': True})
            assertions.append({'case': 'automation', 'name': 'hopper_comparator', 'passed': True})
            for engine in ('vanilla', 'steel'):
                for case, data in fixtures.items():
                    path = root / engine / case_paths[case]
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(json.dumps(data))
            pins_v = {'git_head': 'abc', 'client_sha256': '123',
                      'vanilla_jar_sha1': f24.VANILLA_JAR_SHA1,
                      'azalea_rev': f24.AZALEA_REV, 'azalea_codec_backports': f24.AZALEA_CODEC_BACKPORTS,
                      'azalea_protocol_backports': f24.AZALEA_PROTOCOL_BACKPORTS}
            pins_s = {'git_head': 'abc', 'client_sha256': '123', 'steel_sha256': '456',
                      'azalea_rev': f24.AZALEA_REV, 'azalea_codec_backports': f24.AZALEA_CODEC_BACKPORTS,
                      'azalea_protocol_backports': f24.AZALEA_PROTOCOL_BACKPORTS}
            v = {'status': 'pass', 'pins': pins_v, 'cases': case_paths,
                 'assertions': assertions, '_root': root / 'vanilla'}
            s = {'status': 'pass', 'pins': pins_s, 'cases': case_paths,
                 'assertions': copy.deepcopy(assertions), '_root': root / 'steel'}
            result = f24.compare_results(v, s, root)
            self.assertTrue(result['passed'])
            self.assertEqual(result['matched_cases'], 15)
            s['pins']['azalea_protocol_backports'] = []
            with self.assertRaisesRegex(AssertionError, 'client protocol pins'):
                f24.compare_results(v, s, root)
            s['pins']['azalea_protocol_backports'] = f24.AZALEA_PROTOCOL_BACKPORTS
            s['pins']['client_sha256'] = 'different'
            with self.assertRaisesRegex(AssertionError, 'identical client binary'):
                f24.compare_results(v, s, root)
            s['pins']['client_sha256'] = '123'
            del s['cases']['break/bow']
            with self.assertRaisesRegex(AssertionError, 'exact 15-case'):
                f24.compare_results(v, s, root)


if __name__ == '__main__':
    unittest.main()
