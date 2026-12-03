"""Fixtures de tests/spec/ que valem para as regras do servidor (my-gui/server.py).

As mesmas fixtures rodam contra o front em tests/spec.test.cjs; formato em tests/spec/README.md.
"""
import importlib.util
import json
from pathlib import Path
from types import SimpleNamespace
import unittest

TEST_DIR = Path(__file__).resolve().parent
SPEC = TEST_DIR / 'spec'
spec = importlib.util.spec_from_file_location('my_gui_server', TEST_DIR.parent / 'my-gui' / 'server.py')
server = importlib.util.module_from_spec(spec)
spec.loader.exec_module(server)


def load(name):
    return json.loads((SPEC / name).read_text(encoding='utf-8'))


class SqlStatementsTest(unittest.TestCase):
    def test_split(self):
        for c in load('sql-statements.json'):
            with self.subTest(c['name']):
                if 'error' in c:
                    with self.assertRaisesRegex(server.ApiError, c['error']):
                        server.split_sql(c['sql'])
                else:
                    self.assertEqual(server.split_sql(c['sql']), c['statements'])

    def test_command(self):
        for c in load('sql-command.json'):
            with self.subTest(c['name']):
                self.assertEqual(server.sql_command(c['sql']), c['command'])


class EditableSelectTest(unittest.TestCase):
    def test_target(self):
        for c in load('editable-select.json')['target']:
            with self.subTest(c['name']):
                got = server.select_target(c['sql'])
                self.assertEqual(list(got) if got else None, c['target'])

    def test_source(self):
        for c in load('editable-select.json')['source']:
            with self.subTest(c['name']):
                got = server.select_source([SimpleNamespace(**f) for f in c['fields']])
                self.assertEqual(list(got) if got else None, c['source'])
