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
                 'volume': 0.5, 'pitch': 1.04, 'seed': 12},
            ],
        },
    }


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

    def test_missing_close_lid_event_is_blocking_even_with_sound(self):
        data = sample_case()
        data['packets']['close'] = data['packets']['close'][1:]
        with self.assertRaisesRegex(AssertionError, 'lid-close'):
            f23.validate_packet_semantics('sample', data)

    def test_optimistic_shift_without_server_update_is_blocking(self):
        data = sample_case()
        data['packets']['shift_diamond'] = []
        with self.assertRaisesRegex(AssertionError, 'no server inventory update'):
            f23.validate_packet_semantics('sample', data)

    def test_transform_requires_authoritative_block_update(self):
        data = sample_case()
        data['mode'] = 'transform'
        data['scenario'].update({
            'unwaxed': 'minecraft:copper_chest',
            'waxed': 'minecraft:waxed_copper_chest',
        })
        data['blocks']['after_wax'] = 'minecraft:waxed_copper_chest[facing=south,type=single]'
        data['packets']['wax'] = []
        with self.assertRaisesRegex(AssertionError, 'authoritative.*block update'):
            f23.validate_packet_semantics('transform/copper_chest', data)

    def test_transform_block_update_properties_are_strictly_compared(self):
        left, right = sample_case(), sample_case()
        for data in (left, right):
            data['mode'] = 'transform'
            data['scenario'].update({
                'unwaxed': 'minecraft:copper_chest',
                'waxed': 'minecraft:waxed_copper_chest',
            })
        update = {
            'packet': 'block_update', 'pos': [4, 65, 0],
            'block': 'minecraft:waxed_copper_chest[facing=south,type=single,waterlogged=false]',
        }
        left['packets']['wax'] = [update, copy.deepcopy(update)]
        right['packets']['wax'] = [update]
        f23.validate_packet_semantics('transform/copper_chest', left)
        self.assertEqual(f23.canonical_case(left), f23.canonical_case(right))
        right['packets']['wax'] = [{**update, 'block': update['block'].replace('south', 'north')}]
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

    def test_compare_results_requires_complete_case_and_assertion_inventories(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for engine in ('vanilla', 'steel'):
                (root / engine / 'cases').mkdir(parents=True)
                (root / engine / 'cases/sample.json').write_text(json.dumps(sample_case()))
            base = {'status': 'pass', 'cases': {'sample': 'cases/sample.json'},
                    'assertions': [{'case': 'sample', 'name': 'nbt', 'passed': True}]}
            vanilla_pins = {'git_head': 'abc123', 'client_sha256': 'client-hash',
                            'vanilla_jar_sha1': 'vanilla-hash', 'steel_sha256': None}
            steel_pins = {'git_head': 'abc123', 'client_sha256': 'client-hash',
                          'vanilla_jar_sha1': None, 'steel_sha256': 'steel-hash'}
            vanilla = {**base, 'pins': vanilla_pins, '_root': root / 'vanilla'}
            steel = {**copy.deepcopy(base), 'pins': steel_pins, '_root': root / 'steel'}
            result = f23.compare_results(vanilla, steel, root)
            self.assertTrue(result['passed'])
            self.assertEqual(result['paired_cases'], 1)
            self.assertEqual(result['human_live'], 'NOT RUN')
            steel['assertions'] = []
            result = f23.compare_results(vanilla, steel, root)
            self.assertFalse(result['passed'])


if __name__ == '__main__':
    unittest.main()
