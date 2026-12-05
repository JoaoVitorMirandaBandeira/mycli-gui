"""O atalho .desktop da v2 no install.sh combina com o app_id da janela (#76)."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def desktop_entry(script, name):
    m = re.search(r'cat > "\$HOME/\.local/share/applications/' + re.escape(name) + r'" <<DESK\n(.*?)\nDESK\n', script, re.S)
    assert m, f'{name} não encontrado no install.sh'
    return dict(line.split('=', 1) for line in m.group(1).splitlines() if '=' in line)


class V2Desktop(unittest.TestCase):
    def test_startup_wm_class_matches_app_id(self):
        main_rs = (ROOT / 'poc/gpui/crates/mygui/src/main.rs').read_text()
        app_id = re.search(r'app_id:\s*Some\("([^"]+)"', main_rs).group(1)
        entry = desktop_entry((ROOT / 'install.sh').read_text(), 'my-gui.desktop')
        self.assertEqual(entry['StartupWMClass'], app_id)
        self.assertEqual(entry['Exec'], '$bin/my -g')
        self.assertEqual(entry['TryExec'], '$bin/my-gui-v2')

    def test_v1_desktop_is_kept(self):
        entry = desktop_entry((ROOT / 'install.sh').read_text(), 'chrome-127.0.0.1__-Default.desktop')
        self.assertEqual(entry['StartupWMClass'], 'chrome-127.0.0.1__-Default')


if __name__ == '__main__':
    unittest.main()
