"""A ponte a partir de v1 antigas de verdade (#47): 1.0.0, 1.7.1 e a última 1.x.

Baixa as releases publicadas (conferindo o .sha256) e roda o atualizador DE CADA UMA (`update_apply`
do server.py daquela versão) contra o pacote da ponte, depois o migrador. Sem rede, os testes
são pulados. `MYGUI_OLD_V1_CACHE` aponta uma pasta para guardar os downloads entre execuções.
"""
import hashlib
import io
import json
import os
import tarfile
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest import mock

from bridge_support import BRIDGE_SERVER, BRIDGE_VERSION, MYCLIRC, V1_STATE, load_module, make_tar_xz, sha_line
from test_bridge import FAKE_V2, CRASHING_V2, BridgeCase

REPO = 'JoaoVitorMirandaBandeira/mycli-gui'
VERSIONS = ('1.0.0', '1.7.1', '1.7.5')
_cache = {}


def release_tree(ver):
    """Extrai my-gui-VER.tar.gz da release para uma pasta e devolve a raiz (ou pula o teste)."""
    if ver in _cache:
        return _cache[ver]
    base = Path(os.environ.get('MYGUI_OLD_V1_CACHE') or tempfile.mkdtemp(prefix='mygui-old-v1-'))
    pkg = base / f'my-gui-{ver}.tar.gz'
    checksum = pkg.with_suffix(pkg.suffix + '.sha256')
    url = f'https://github.com/{REPO}/releases/download/v{ver}/my-gui-{ver}.tar.gz'
    try:
        if not pkg.exists():
            pkg.parent.mkdir(parents=True, exist_ok=True)
            pkg.write_bytes(urllib.request.urlopen(url, timeout=30).read())
        if not checksum.exists():
            checksum.write_bytes(urllib.request.urlopen(url + '.sha256', timeout=30).read())
        want = checksum.read_text().split()[0]
    except (urllib.error.URLError, OSError) as e:
        raise unittest.SkipTest(f'sem rede para baixar a v{ver}: {e}')
    if hashlib.sha256(pkg.read_bytes()).hexdigest() != want:
        raise AssertionError(f'SHA-256 de my-gui-{ver}.tar.gz não confere')
    root = base / f'tree-{ver}'
    if not root.exists():
        with tarfile.open(pkg) as tf:
            tf.extractall(root, filter='data')
    _cache[ver] = root
    return root


def make_case(ver):
    class OldV1(BridgeCase):
        def setUp(self):
            type(self).source_root = release_tree(ver)
            super().setUp()
            self.old_version = (self.share / 'backup' / 'manifest.json').read_text()

        def test_clique_da_versao_antiga_instala_a_ponte(self):
            man = json.loads(self.old_version)
            self.assertEqual(man['version'], ver)
            self.assertEqual((self.share / 'VERSION').read_text().strip(), BRIDGE_VERSION)
            self.assertEqual((self.share / 'server.py').read_bytes(), BRIDGE_SERVER.read_bytes())

        def test_migra_e_mantem_conexoes_e_abas(self):
            mig = self.run_migration(FAKE_V2)
            self.assertEqual(mig.status()['phase'], 'done', mig.status())
            self.assertEqual((self.home / '.myclirc').read_text(), MYCLIRC)
            self.assertEqual(json.loads(self.state.read_text()), V1_STATE)
            # a v1 guardada é exatamente a que estava instalada
            kept = self.home / '.local/share/my-gui-v1/my-gui/server.py'
            self.assertEqual(kept.read_bytes(), self.originals['server.py'])

        def test_falha_da_v2_volta_exatamente_para_a_versao_antiga(self):
            mig = self.run_migration(CRASHING_V2)
            self.assertEqual(mig.status()['phase'], 'rolledback', mig.status())
            self.assert_v1_untouched()
            self.assertEqual((self.share / 'VERSION').read_text().strip(), ver)

    OldV1.__name__ = OldV1.__qualname__ = 'OldV1_' + ver.replace('.', '_')
    return OldV1


for _v in VERSIONS:
    globals()['OldV1_' + _v.replace('.', '_')] = make_case(_v)
del _v, BridgeCase  # `BridgeCase` sozinho não deve ser coletado de novo aqui

if __name__ == '__main__':
    unittest.main()
