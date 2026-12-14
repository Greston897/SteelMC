import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location('f23_paired_client', HERE / 'f23_paired_client.py')
f23 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(f23)


def sample_case():
    target = [4, 65, 0]
    return {
        'schema': 1,
        'client_evidence': 'azalea-26.3-protocol',
        'human_live': 'NOT RUN',
        'mode': 'place_transfer',
        'scenario': {'variant': 'minecraft:copper_chest', 'targets': [target]},
        'blocks': {'chest': 'minecraft:copper_chest[facing=north,type=single,waterlogged=false]'},
        'containers': [{'label': 'filled', 'raw_container_id': 1, 'title': 'Chest',
                        'contents': [{'id': 'minecraft:diamond', 'count': 64}] + [None] * 26,
                        'hotbar': [None] * 9, 'slot_count': 63}],
        'inventories': {'chest_after_place': None},
        'crosshair': {'open_aim': 'Block(...)'},
        'packets': {
            'open_empty': [
                {'packet': 'open_screen', 'container_id': 1, 'menu': 'minecraft:generic_9x3',
                 'title': 'Chest', 'title_protocol': 'Translatable(container.chest)'},
                {'packet': 'container_set_content', 'container_id': 1, 'state_id': 1,
                 'items': [None] * 63, 'carried': None},
                {'packet': 'block_event', 'pos': target, 'action_id': 1,
                 'action_parameter': 1, 'block': 'minecraft:copper_chest'},
                {'packet': 'sound', 'sound': 'minecraft:block.copper_chest.open', 'source': 'Blocks',
                 'raw_pos': [36, 524, 4], 'pos': [4.5, 65.5, 0.5],
                 'volume': 0.5, 'pitch': 0.91, 'seed': 11},
            ],
            'shift_diamond': [
                {'packet': 'container_set_slot', 'container_id': 1, 'state_id': 2, 'slot': 0,
                 'item': {'id': 'minecraft:diamond', 'count': 64}},
            ],
            'close': [
                {'packet': 'block_event', 'pos': target, 'action_id': 1,
                 'action_parameter': 0, 'block': 'minecraft:copper_chest'},
                {'packet': 'sound', 'sound': 'minecraft:block.copper_chest.close', 'source': 'Blocks',
                 'raw_pos': [36, 524, 4], 'pos': [4.5, 65.5, 0.5],
                 'volume': 0.5, 'pitch': 0.94, 'seed': 12},
            ],
        },
    }


def transform_sound(sound):
    return {
        'packet': 'sound', 'sound': sound, 'source': 'Blocks',
        'observer': f23.OBSERVER_NAME,
        'raw_pos': [36, 524, 4], 'pos': [4.5, 65.5, 0.5],
        'volume': 1.0, 'pitch': 1.0, 'seed': 13,
    }


def transform_phase(block, sound):
    return [
        {'packet': 'block_update', 'pos': [4, 65, 0],
         'block': f'{block}[facing=south,type=single,waterlogged=false]'},
        transform_sound(sound),
    ]


def transform_case(variant='copper_chest'):
    data = sample_case()
    original = f'minecraft:{variant}'
    unwaxed = f"minecraft:{variant.removeprefix('waxed_')}"
    waxed = f"minecraft:waxed_{variant.removeprefix('waxed_')}"
    data['mode'] = 'transform'
    data['scenario'].update({
        'original': original, 'unwaxed': unwaxed, 'waxed': waxed,
        'sound_observer': f23.OBSERVER_NAME,
    })
    for phase, opening in (('open_empty', True), ('close', False)):
        for packet in data['packets'][phase]:
            if packet['packet'] == 'block_event':
                packet['block'] = original
            elif packet['packet'] == 'sound':
                packet['sound'] = f23.expected_hinge_sound(original, opening)
    if variant.startswith('waxed_'):
        data['packets']['scrape'] = transform_phase(unwaxed, f23.TRANSFORM_SOUND_IDS['scrape'])
        data['packets']['rewax'] = transform_phase(waxed, f23.TRANSFORM_SOUND_IDS['rewax'])
    else:
        data['packets']['wax'] = transform_phase(waxed, f23.TRANSFORM_SOUND_IDS['wax'])
        data['packets']['scrape'] = transform_phase(unwaxed, f23.TRANSFORM_SOUND_IDS['scrape'])
    return data


def double_case():
    data = sample_case()
    west, east = [4, 65, 0], [5, 65, 0]
    data['mode'] = 'pair'
    data['scenario']['targets'] = [west, east]
    data['packets']['double_open'] = data['packets'].pop('open_empty')
    data['packets']['double_shift'] = data['packets'].pop('shift_diamond')
    data['packets']['double_close'] = data['packets'].pop('close')
    for phase in ('double_open', 'double_close'):
        packets = data['packets'][phase]
        east_event = copy.deepcopy(next(p for p in packets if p['packet'] == 'block_event'))
        east_event['pos'] = east
        packets.append(east_event)
        sound = next(p for p in packets if p['packet'] == 'sound')
        sound['raw_pos'] = [40, 524, 4]
        sound['pos'] = [5.0, 65.5, 0.5]
    return data


def double_restart_case():
    data = double_case()
    west = data['scenario']['targets'][0]
    data['mode'] = 'inspect'
    data['scenario'] = {'pos': west, 'targets': [west], 'size': 54}
    data['blocks'] = {
        '4_65_0': 'minecraft:copper_chest[facing=south,type=right,waterlogged=false]',
    }
    data['packets']['reconnect_open'] = data['packets'].pop('double_open')
    del data['packets']['double_shift']
    data['packets']['reconnect_close'] = data['packets'].pop('double_close')
    return data


class F23ComparatorTests(unittest.TestCase):
    def test_protocol_evidence_accepts_lid_and_shift_round_trip(self):
        f23.validate_packet_semantics('sample', sample_case())

    def test_normalizes_only_nondeterministic_and_numeric_window_fields(self):
        left, right = sample_case(), sample_case()
        right['containers'][0]['raw_container_id'] = 99
        for packet in right['packets']['open_empty']:
            if 'container_id' in packet:
                packet['container_id'] = 99
            if 'state_id' in packet:
                packet['state_id'] = 80
            if packet['packet'] == 'sound':
                packet['pitch'] = 0.93
                packet['seed'] = 999999
        self.assertEqual(f23.canonical_case(left), f23.canonical_case(right))

    def test_variant_specific_sound_mismatch_is_blocking(self):
        left, right = sample_case(), sample_case()
        right['packets']['open_empty'][-1]['sound'] = 'minecraft:block.copper_chest_weathered.open'
        self.assertNotEqual(f23.canonical_case(left), f23.canonical_case(right))

    def test_all_variant_specific_transform_and_hinge_sound_ids(self):
        for variant in f23.CHESTS:
            with self.subTest(variant=variant):
                data = transform_case(variant)
                assertions = f23.validate_packet_semantics(f'transform/{variant}', data)
                by_name = {assertion['name']: assertion for assertion in assertions}
                phases = ('scrape', 'rewax') if variant.startswith('waxed_') else ('wax', 'scrape')
                for phase in phases:
                    self.assertEqual(by_name[f'{phase}_sound_id']['expected'],
                                     f23.TRANSFORM_SOUND_IDS[phase])
                    self.assertEqual(by_name[f'{phase}_sound_id']['observer'], f23.OBSERVER_NAME)
                hinge = by_name['variant_specific_hinge_sound_ids']['phases']
                self.assertEqual(
                    hinge['open_empty:open']['expected'],
                    [f23.expected_hinge_sound(f'minecraft:{variant}', True)],
                )
                self.assertEqual(
                    hinge['close:close']['expected'],
                    [f23.expected_hinge_sound(f'minecraft:{variant}', False)],
                )

    def test_double_chest_requires_one_midpoint_hinge_sound_with_vanilla_payload(self):
        data = double_case()
        f23.validate_packet_semantics('pair_place/copper_chest', data)

        duplicate = copy.deepcopy(data)
        sound = next(p for p in duplicate['packets']['double_open'] if p['packet'] == 'sound')
        duplicate['packets']['double_open'].append(copy.deepcopy(sound))
        with self.assertRaisesRegex(AssertionError, 'exactly one hinge Sound'):
            f23.validate_packet_semantics('pair_place/copper_chest', duplicate)

        wrong_position = copy.deepcopy(data)
        sound = next(p for p in wrong_position['packets']['double_open']
                     if p['packet'] == 'sound')
        sound['raw_pos'] = [44, 524, 4]
        sound['pos'] = [5.5, 65.5, 0.5]
        with self.assertRaisesRegex(AssertionError, r'expected Blocks hinge Sound at \[40, 524, 4\]'):
            f23.validate_packet_semantics('pair_place/copper_chest', wrong_position)

        wrong_pitch = copy.deepcopy(data)
        sound = next(p for p in wrong_pitch['packets']['double_close'] if p['packet'] == 'sound')
        sound['pitch'] = 0.5
        with self.assertRaisesRegex(AssertionError, r'pitch in \[0.9, 1.0\]'):
            f23.validate_packet_semantics('pair_place/copper_chest', wrong_pitch)

        repeated = copy.deepcopy(data)
        sound = next(p for p in repeated['packets']['double_open'] if p['packet'] == 'sound')
        repeated['packets']['double_shift'].append(copy.deepcopy(sound))
        with self.assertRaisesRegex(AssertionError, 'lid recheck repeated a hinge Sound'):
            f23.validate_packet_semantics('pair_place/copper_chest', repeated)

    def test_restart_double_chest_derives_both_halves_from_authoritative_state(self):
        data = double_restart_case()
        self.assertEqual(
            f23.chest_session_targets('pair_restart/copper_chest', data),
            [[4, 65, 0], [5, 65, 0]],
        )
        f23.validate_packet_semantics('pair_restart/copper_chest', data)
        canonical = f23.canonical_case(data)
        self.assertEqual(len(canonical['packets']['reconnect_open']['block_event']), 2)
        self.assertEqual(len(canonical['packets']['reconnect_close']['block_event']), 2)

        missing_other_half = copy.deepcopy(data)
        missing_other_half['packets']['reconnect_close'] = [
            p for p in missing_other_half['packets']['reconnect_close']
            if p['packet'] != 'block_event' or p['pos'] != [5, 65, 0]
        ]
        with self.assertRaisesRegex(AssertionError, 'incomplete lid-close set'):
            f23.validate_packet_semantics('pair_restart/copper_chest', missing_other_half)

        wrong_facing = copy.deepcopy(data)
        wrong_facing['blocks']['4_65_0'] = wrong_facing['blocks']['4_65_0'].replace(
            'facing=south', 'facing=north',
        )
        self.assertEqual(
            f23.chest_session_targets('pair_restart/copper_chest', wrong_facing),
            [[4, 65, 0], [3, 65, 0]],
        )
        with self.assertRaisesRegex(AssertionError, r'expected Blocks hinge Sound at \[36, 524, 4\]'):
            f23.validate_packet_semantics('pair_restart/copper_chest', wrong_facing)

        for facing, chest_type, expected in (
            ('north', 'left', [1, 0]), ('east', 'left', [0, 1]),
            ('south', 'left', [-1, 0]), ('west', 'left', [0, -1]),
            ('north', 'right', [-1, 0]), ('east', 'right', [0, -1]),
            ('south', 'right', [1, 0]), ('west', 'right', [0, 1]),
        ):
            self.assertEqual(
                f23.connected_chest_pos([10, 64, 20], facing, chest_type),
                [10 + expected[0], 64, 20 + expected[1]],
            )

    def test_wrong_transform_sound_and_provenance_are_blocking_per_engine(self):
        wrong_pitch = transform_case()
        wrong_pitch['packets']['wax'][1]['pitch'] = 0.5
        with self.assertRaisesRegex(AssertionError, 'volume/pitch 1.0'):
            f23.validate_packet_semantics('transform/copper_chest', wrong_pitch)

        wrong = transform_case()
        wrong['packets']['wax'][1]['sound'] = 'minecraft:item.axe.scrape'
        with self.assertRaisesRegex(AssertionError, 'expected one.*wax_on'):
            f23.validate_packet_semantics('transform/copper_chest', wrong)

        acting_client = transform_case()
        del acting_client['packets']['wax'][1]['observer']
        with self.assertRaisesRegex(AssertionError, 'observer Sound packet'):
            f23.validate_packet_semantics('transform/copper_chest', acting_client)

        duplicate = transform_case()
        extra_actor_sound = transform_sound(f23.TRANSFORM_SOUND_IDS['wax'])
        del extra_actor_sound['observer']
        duplicate['packets']['wax'].append(extra_actor_sound)
        with self.assertRaisesRegex(AssertionError, 'expected one.*wax_on'):
            f23.validate_packet_semantics('transform/copper_chest', duplicate)

    def test_variant_hinge_mismatch_is_blocking_per_engine(self):
        for variant in (
            'weathered_copper_chest', 'waxed_weathered_copper_chest',
            'oxidized_copper_chest', 'waxed_oxidized_copper_chest',
        ):
            with self.subTest(variant=variant):
                data = transform_case(variant)
                data['packets']['open_empty'][-1]['sound'] = 'minecraft:block.copper_chest.open'
                with self.assertRaisesRegex(AssertionError, 'variant-specific hinge IDs'):
                    f23.validate_packet_semantics(f'transform/{variant}', data)

    def test_transform_requires_observer_and_all_applicable_sound_phases(self):
        missing_observer = transform_case()
        del missing_observer['scenario']['sound_observer']
        with self.assertRaisesRegex(AssertionError, 'independent sound observer'):
            f23.validate_packet_semantics('transform/copper_chest', missing_observer)

        missing_rewax = transform_case('waxed_weathered_copper_chest')
        del missing_rewax['packets']['rewax']
        with self.assertRaisesRegex(AssertionError, "missing required transform phases.*rewax"):
            f23.validate_packet_semantics('transform/waxed_weathered_copper_chest', missing_rewax)

    def test_missing_close_lid_event_is_blocking_even_with_sound(self):
        data = sample_case()
        data['packets']['close'] = data['packets']['close'][1:]
        with self.assertRaisesRegex(AssertionError, 'lid-close'):
            f23.validate_packet_semantics('sample', data)

    def test_periodic_lid_heartbeats_are_normalized_within_their_open_session(self):
        vanilla = transform_case('weathered_copper_chest')
        vanilla['packets']['initial_open'] = vanilla['packets'].pop('open_empty')
        vanilla['packets']['initial_shift'] = vanilla['packets'].pop('shift_diamond')
        vanilla['packets']['initial_close'] = vanilla['packets'].pop('close')
        steel = copy.deepcopy(vanilla)
        opening = next(packet for packet in vanilla['packets']['initial_open']
                       if packet['packet'] == 'block_event')
        # This is the live Vanilla pattern: repeated five-tick count-1 events
        # can appear in the open, shift, or pre-close capture window.
        vanilla['packets']['initial_open'].append(copy.deepcopy(opening))
        vanilla['packets']['initial_shift'].append(copy.deepcopy(opening))
        vanilla['packets']['initial_close'].insert(0, copy.deepcopy(opening))
        closing = next(packet for packet in vanilla['packets']['initial_close']
                       if packet['packet'] == 'block_event' and packet['action_parameter'] == 0)
        vanilla['packets']['initial_close'].append(copy.deepcopy(closing))
        f23.validate_packet_semantics('transform/weathered_copper_chest', vanilla)
        f23.validate_packet_semantics('transform/weathered_copper_chest', steel)
        canonical_vanilla = f23.canonical_case(vanilla)
        self.assertEqual(canonical_vanilla, f23.canonical_case(steel))
        self.assertEqual(
            [p['action_parameter'] for p in canonical_vanilla['packets']['initial_close']['block_event']],
            [0],
        )

    def test_trailing_recheck_close_is_normalized_but_conflicting_events_are_blocking(self):
        wrong_block = sample_case()
        heartbeat = copy.deepcopy(wrong_block['packets']['open_empty'][2])
        heartbeat['block'] = 'minecraft:weathered_copper_chest'
        wrong_block['packets']['close'].insert(0, heartbeat)
        with self.assertRaisesRegex(AssertionError, 'unmatched lid-close'):
            f23.validate_packet_semantics('sample', wrong_block)

        missing_open = sample_case()
        heartbeat = missing_open['packets']['open_empty'].pop(2)
        missing_open['packets']['close'].insert(0, heartbeat)
        with self.assertRaisesRegex(AssertionError, 'unmatched lid-close'):
            f23.validate_packet_semantics('sample', missing_open)

        trailing_recheck = sample_case()
        trailing_recheck['packets']['close'].insert(
            0, copy.deepcopy(trailing_recheck['packets']['close'][0]),
        )
        f23.validate_packet_semantics('sample', trailing_recheck)
        self.assertEqual(f23.canonical_case(sample_case()), f23.canonical_case(trailing_recheck))

        conflicting_close = sample_case()
        conflict = copy.deepcopy(conflicting_close['packets']['close'][0])
        conflict['block'] = 'minecraft:weathered_copper_chest'
        conflicting_close['packets']['close'].insert(0, conflict)
        with self.assertRaisesRegex(AssertionError, 'unmatched lid-close'):
            f23.validate_packet_semantics('sample', conflicting_close)

    def test_long_open_gate_requires_live_periodic_lid_rechecks(self):
        def gate_case(heartbeat_count):
            data = sample_case()
            data['mode'] = 'oxidation_hold'
            data['packets']['gate_open'] = data['packets'].pop('open_empty')
            data['packets'].pop('shift_diamond')
            data['packets']['gate_close'] = data['packets'].pop('close')
            opening = next(packet for packet in data['packets']['gate_open']
                           if packet['packet'] == 'block_event')
            data['packets']['gate_held'] = [copy.deepcopy(opening)
                                            for _ in range(heartbeat_count)]
            return data

        short_hold, long_hold = gate_case(2), gate_case(20)
        assertions = f23.validate_packet_semantics('oxidation_gate/copper_chest', short_hold)
        self.assertIn('periodic_lid_recheck_heartbeats',
                      {assertion['name'] for assertion in assertions})
        f23.validate_packet_semantics('oxidation_gate/copper_chest', long_hold)
        self.assertEqual(f23.canonical_case(short_hold), f23.canonical_case(long_hold))
        with self.assertRaisesRegex(AssertionError, 'fewer than two periodic lid rechecks'):
            f23.validate_packet_semantics('oxidation_gate/copper_chest', gate_case(1))

    def test_optimistic_shift_without_server_update_is_blocking(self):
        data = sample_case()
        data['packets']['shift_diamond'] = []
        with self.assertRaisesRegex(AssertionError, 'no server inventory update'):
            f23.validate_packet_semantics('sample', data)

    def test_transform_requires_authoritative_block_update(self):
        data = transform_case()
        data['packets']['wax'] = []
        with self.assertRaisesRegex(AssertionError, 'authoritative.*block update'):
            f23.validate_packet_semantics('transform/copper_chest', data)

    def test_transform_block_update_properties_are_strictly_compared(self):
        left, right = transform_case(), transform_case()
        update, sound = left['packets']['wax']
        left['packets']['wax'] = [update, copy.deepcopy(update), sound]
        f23.validate_packet_semantics('transform/copper_chest', left)
        self.assertEqual(f23.canonical_case(left), f23.canonical_case(right))
        right['packets']['wax'][0] = {
            **update, 'block': update['block'].replace('south', 'north'),
        }
        self.assertNotEqual(f23.canonical_case(left), f23.canonical_case(right))

    def test_unknown_vanilla_block_id_is_blocking(self):
        engine = object.__new__(f23.EngineServer)
        engine.engine = 'vanilla'

        class Rcon:
            def command(self, _command):
                return "Unknown block 'minecraft:exposed_copper_block'"

        engine.rcon = Rcon()
        with self.assertRaisesRegex(AssertionError, 'Unknown block'):
            engine.cmd('setblock 0 0 0 minecraft:exposed_copper_block')

    def test_protocol_client_cannot_be_relabeled_as_human_live(self):
        data = sample_case()
        data['human_live'] = 'PASS'
        with self.assertRaisesRegex(AssertionError, 'scope'):
            f23.canonical_case(data)

    def test_compare_revalidates_transform_sound_evidence_even_for_pass_manifests(self):
        case = 'transform/waxed_weathered_copper_chest'
        vanilla_data = transform_case('waxed_weathered_copper_chest')
        steel_data = copy.deepcopy(vanilla_data)
        steel_data['packets']['rewax'][1]['sound'] = 'minecraft:item.axe.wax_off'
        protocol = f23.validate_packet_semantics(case, vanilla_data)
        assertions = [
            {'case': case, 'name': assertion['name'], 'passed': True}
            for assertion in protocol
        ] + [{'case': case, 'name': 'nbt', 'passed': True}]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for engine, data in (('vanilla', vanilla_data), ('steel', steel_data)):
                path = root / engine / 'cases/sample.json'
                path.parent.mkdir(parents=True)
                path.write_text(json.dumps(data))
            vanilla_pins = {'git_head': 'abc123', 'client_sha256': 'client-hash',
                            'vanilla_jar_sha1': 'vanilla-hash', 'steel_sha256': None}
            steel_pins = {'git_head': 'abc123', 'client_sha256': 'client-hash',
                          'vanilla_jar_sha1': None, 'steel_sha256': 'steel-hash'}
            base = {'status': 'pass', 'cases': {case: 'cases/sample.json'},
                    'assertions': assertions}
            vanilla = {**base, 'pins': vanilla_pins, '_root': root / 'vanilla'}
            steel = {**copy.deepcopy(base), 'pins': steel_pins, '_root': root / 'steel'}
            result = f23.compare_results(vanilla, steel, root)
            self.assertFalse(result['passed'])
            self.assertTrue(any('protocol_validation' in failure
                                for failure in result['failures']))
            summary = json.loads((root / 'comparison-summary.json').read_text())
            self.assertNotIn('failures', summary)
            self.assertTrue(summary['failure_summaries'])

    def test_compare_results_requires_complete_case_and_assertion_inventories(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for engine in ('vanilla', 'steel'):
                (root / engine / 'cases').mkdir(parents=True)
                (root / engine / 'cases/sample.json').write_text(json.dumps(sample_case()))
            base = {
                'status': 'pass', 'cases': {'sample': 'cases/sample.json'},
                'assertions': [
                    {'case': 'sample', 'name': 'nbt', 'passed': True},
                    {'case': 'sample', 'name': 'variant_specific_hinge_sound_ids', 'passed': True},
                ],
            }
            vanilla_pins = {'git_head': 'abc123', 'client_sha256': 'client-hash',
                            'vanilla_jar_sha1': 'vanilla-hash', 'steel_sha256': None}
            steel_pins = {'git_head': 'abc123', 'client_sha256': 'client-hash',
                          'vanilla_jar_sha1': None, 'steel_sha256': 'steel-hash'}
            vanilla = {**base, 'pins': vanilla_pins, '_root': root / 'vanilla'}
            steel = {**copy.deepcopy(base), 'pins': steel_pins, '_root': root / 'steel'}
            result = f23.compare_results(vanilla, steel, root)
            self.assertTrue(result['passed'])
            self.assertEqual(result['paired_cases'], 1)
            self.assertEqual(result['protocol_assertions_per_engine'], 1)
            self.assertEqual(result['human_live'], 'NOT RUN')
            steel['assertions'] = steel['assertions'][:1]
            result = f23.compare_results(vanilla, steel, root)
            self.assertFalse(result['passed'])
            self.assertTrue(any(f['case'] == '_protocol_assertion_coverage'
                                for f in result['failures']))
            steel['assertions'] = []
            result = f23.compare_results(vanilla, steel, root)
            self.assertFalse(result['passed'])


if __name__ == '__main__':
    unittest.main()
