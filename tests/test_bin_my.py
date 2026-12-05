"""bin/my repassa os argumentos (alias) ao my-gui-v2 quando a v2 está ativa (#76)."""
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

MY = Path(__file__).resolve().parent.parent / 'bin' / 'my'


class BinMyV2Args(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        (self.home / '.local/bin').mkdir(parents=True)
        (self.home / '.config/my-gui').mkdir(parents=True)
        (self.home / '.config/my-gui/use-v2').write_text('')
        self.out = self.home / 'args.txt'
        fake = self.home / '.local/bin/my-gui-v2'
        fake.write_text('#!/bin/sh\nfor a in "$@"; do printf "%s\\n" "$a"; done > "$MYGUI_TEST_OUT"\n'
                        'printf "." >> "$MYGUI_TEST_OUT.done"\n')
        fake.chmod(0o755)

    def tearDown(self):
        self.tmp.cleanup()

    def run_my(self, *args):
        env = {**os.environ, 'HOME': str(self.home), 'MYGUI_TEST_OUT': str(self.out)}
        subprocess.run(['bash', str(MY), *args], env=env, check=True, timeout=10)
        done = Path(str(self.out) + '.done')
        for _ in range(100):  # o v2 sobe destacado (setsid -f)
            if done.exists():
                break
            time.sleep(0.05)
        self.assertTrue(done.exists(), 'my-gui-v2 não foi executado')
        return self.out.read_text().split()

    def test_alias_with_dash_g_reaches_v2(self):
        self.assertEqual(self.run_my('-g', 'prod'), ['prod'])

    def test_no_args_passes_nothing(self):
        self.assertEqual(self.run_my(), [])


if __name__ == '__main__':
    unittest.main()
