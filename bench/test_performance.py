from argparse import Namespace
import argparse
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import performance


def fake_fixture(path, stress):
    path.mkdir(); source = path / 'small'; source.write_bytes(b'fixture')
    return {'small': (['compress'], source)}


def sample(raw):
    return {'seconds': 0.01, 'rss_bytes': 1, 'exit_code': 0, 'stdout_sha256': performance.sha(raw), 'output_bytes': len(raw)}, raw


class SummaryTests(unittest.TestCase):
    def test_offline_summary_keeps_missing_rss_and_exit_failure(self):
        value = performance.summarize([{'seconds': .01, 'rss_bytes': None, 'exit_code': 7}])
        self.assertEqual(value['failures'], 1)
        self.assertIsNone(value['median_rss_bytes'])

    def test_arm_parsing_accepts_named_and_bare_paths(self):
        self.assertEqual(performance.parse_arm('release=/tmp/a'), ('release', Path('/tmp/a')))
        self.assertEqual(performance.parse_arm('/tmp/scopelet'), ('scopelet', Path('/tmp/scopelet')))
        self.assertEqual(performance.parse_arm('v1.2-rc+1=/a/b=c'), ('v1.2-rc+1', Path('/a/b=c')))
        for text in ('=path', 'name=', '../../previous=/a', '/tmp/x=/a', 'a/b=/a', '..=/a', '.=/a', '..', '/', 'a\\b=/a', 'a\n=/a'):
            with self.subTest(text), self.assertRaises(argparse.ArgumentTypeError):
                performance.parse_arm(text)


class FixtureTests(unittest.TestCase):
    def test_many_lines_have_the_requested_count_and_one_failure(self):
        text = performance.many_lines(1000)
        self.assertEqual(text.count('\n'), 1000)
        self.assertEqual(text.count('error:'), 1)
        self.assertTrue(text.endswith('done\n'))

    def test_stress_adds_the_line_count_cases(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(performance, 'MANY_LINES', (1000,)):
            stressed = performance.fixtures(Path(temp) / 'f', stress=True)
            plain = performance.fixtures(Path(temp) / 'g')
        self.assertIn('many_lines_1k', stressed)
        self.assertNotIn('many_lines_1k', plain)


class RunTests(unittest.TestCase):
    def run_arms(self, arms, outputs):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / 'binary'; binary.write_bytes(b'frozen')
            options = Namespace(out=root / 'out', binary=[(name, binary) for name in arms], warmups=0, repetitions=2,
                                stress=False, cases='small')
            seen = []
            def measure(binary, args, source, cache):
                seen.append(binary.name)
                return sample(outputs[binary.name])
            with patch.object(performance, 'fixtures', side_effect=fake_fixture), patch.object(performance, 'measure', side_effect=measure), \
                    patch.object(performance, 'binary_version', return_value='scopelet 0.0.0'), patch('builtins.print'):
                return performance.run(options), seen

    def test_single_arm_measures_every_case_and_state(self):
        report, seen = self.run_arms(['release'], {'release': b'view'})
        self.assertEqual(report['arms'], ['release'])
        self.assertEqual(report['output_mismatches'], [])
        self.assertEqual(sorted(report['cases']), ['small/cold', 'small/warm'])
        self.assertEqual(report['cases']['small/cold']['release']['summary']['samples'], 2)
        self.assertEqual(report['binary_version'], {'release': 'scopelet 0.0.0'})

    def test_arms_alternate_order_and_identical_output_passes(self):
        report, seen = self.run_arms(['baseline', 'candidate'], {'baseline': b'view', 'candidate': b'view'})
        self.assertEqual(seen[:4], ['baseline', 'candidate', 'candidate', 'baseline'])
        self.assertEqual(report['output_mismatches'], [])

    def test_output_mismatch_between_arms_is_recorded(self):
        report, _ = self.run_arms(['baseline', 'candidate'], {'baseline': b'view', 'candidate': b'other'})
        self.assertEqual(len(report['output_mismatches']), 4)
        self.assertEqual(report['output_mismatches'][0]['case'], 'small/cold')
        self.assertEqual(sorted(report['output_mismatches'][0]['stdout_sha256']), ['baseline', 'candidate'])

    def test_an_output_that_changes_between_repetitions_is_a_mismatch(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / 'binary'; binary.write_bytes(b'frozen')
            options = Namespace(out=root / 'out', binary=[('release', binary)], warmups=0, repetitions=3,
                                stress=False, cases='small')
            outputs = iter([b'view', b'', b'view'] + [b'view'] * 3)
            with patch.object(performance, 'fixtures', side_effect=fake_fixture), \
                    patch.object(performance, 'measure', side_effect=lambda *_: sample(next(outputs))), \
                    patch.object(performance, 'binary_version', return_value='scopelet 0.0.0'), patch('builtins.print'):
                report = performance.run(options)
        self.assertEqual([(m['case'], m['repetition']) for m in report['output_mismatches']], [('small/cold', 1)])

    def test_an_arm_name_never_leads_outside_the_output_directory(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / 'binary'; binary.write_bytes(b'frozen')
            previous = root / 'previous'; previous.write_bytes(b'mine')
            for names in (['../../previous'], [str(previous)], ['..'], ['release', 'Release']):
                options = Namespace(out=root / 'out', binary=[(name, binary) for name in names], warmups=0, repetitions=1,
                                    stress=False, cases='typo')
                with self.subTest(names), self.assertRaisesRegex(ValueError, 'arm name'):
                    performance.run(options)
                self.assertEqual(previous.read_bytes(), b'mine')
                self.assertFalse((root / 'out').exists())

    def test_output_mismatch_fails_command(self):
        with patch('sys.argv', ['performance.py', '--binary', 'a=/a', '--out', 'unused']), \
                patch.object(performance, 'run', return_value={'output_mismatches': [{'case': 'small'}], 'cases': {}}):
            with self.assertRaises(SystemExit) as error: performance.main()
            self.assertEqual(error.exception.code, 1)

    def test_a_hung_binary_is_a_failed_sample_not_an_aborted_probe(self):
        from test_content import Hung
        with tempfile.TemporaryDirectory() as temp, \
                patch.object(performance.subprocess, 'Popen', side_effect=lambda command, **kw: Hung()), \
                patch.object(performance.content.os, 'killpg'):
            taken, stdout = performance.measure(Path('/bin/echo'), ['compress'], None, Path(temp))
        self.assertEqual(taken['exit_code'], 124)
        self.assertIsNone(taken['rss_bytes'])
        self.assertEqual(stdout, b'partial')
        self.assertEqual(performance.summarize([taken])['failures'], 1)

    def test_a_hang_ends_its_state_after_one_recorded_sample(self):
        calls = []

        def measure(binary, args, source, cache):
            calls.append(binary.name)
            return {**sample(b'')[0], 'exit_code': 124, 'timed_out': True}, b''
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / 'binary'; binary.write_bytes(b'frozen')
            options = Namespace(out=root / 'out', binary=[('release', binary)], warmups=5, repetitions=30,
                                stress=False, cases='small')
            with patch.object(performance, 'fixtures', side_effect=fake_fixture), \
                    patch.object(performance, 'measure', side_effect=measure), \
                    patch.object(performance, 'binary_version', return_value='scopelet 0.0.0'), patch('builtins.print'):
                report = performance.run(options)
        self.assertEqual(len(calls), 2)
        for state in ('cold', 'warm'):
            self.assertEqual(report['cases'][f'small/{state}']['release']['summary']['failures'], 1)

    def test_duplicate_arm_names_are_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / 'binary'; binary.write_bytes(b'frozen')
            options = Namespace(out=root / 'out', binary=[('a', binary), ('a', binary)], warmups=0, repetitions=1, stress=False, cases=None)
            with self.assertRaises(ValueError):
                performance.run(options)


if __name__ == '__main__':
    unittest.main()
