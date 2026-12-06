"""Peças comuns dos testes da versão ponte (#47): pacote, instalação falsa da v1 e módulos."""
import hashlib
import importlib.util
import io
import json
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
V1_SERVER = ROOT / 'my-gui' / 'server.py'
BRIDGE_SERVER = ROOT / 'bridge' / 'server.py'
BRIDGE_VERSION = '2.0.0'

# state.json como a v1 grava: abas com `sid`, `hist` e um bloco que ninguém conhece
V1_STATE = {
    'ui': {
        'alias': 'local',
        'dbs': {'local': 'demo', 'prod': 'loja'},
        'act': 1,
        'tabs': [
            {'title': 'select', 'sql': 'select 1', 'pinned': True, 'alias': 'local', 'db': 'demo', 'sid': 'a1'},
            {'title': 'pedidos', 'sql': 'select * from pedidos\nwhere id = 7', 'pinned': False, 'alias': 'prod',
             'db': 'loja', 'sid': 'b2'},
        ],
    },
    'hist': [
        {'sql': 'select 2', 'alias': 'local', 'db': 'demo', 't': 1700000000000},
        {'sql': 'show tables', 'alias': 'prod', 'db': 'loja', 't': 1699999999000},
    ],
    'outra_coisa': {'x': 1},
}
MYCLIRC = '[alias_dsn]\nlocal = mysql://root:segredo@127.0.0.1:3306/?ssl=false\nprod = mysql://app@10.0.0.5:3306/\n'


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def build_bridge_package(out_dir, ver=BRIDGE_VERSION):
    """Roda o tools/make-bridge.sh de verdade e devolve (bytes do .tar.gz, texto do .sha256)."""
    subprocess.run(['bash', str(ROOT / 'tools' / 'make-bridge.sh'), str(out_dir), ver],
                   check=True, capture_output=True, timeout=60)
    pkg = Path(out_dir) / f'my-gui-{ver}.tar.gz'
    return pkg.read_bytes(), (Path(out_dir) / f'my-gui-{ver}.tar.gz.sha256').read_text()


def make_tar_xz(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode='w:xz') as tf:
        for name, data in entries:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o755
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def sha_line(blob, name):
    return f'{hashlib.sha256(blob).hexdigest()}  {name}\n'.encode()


class FakeV1Home(unittest.TestCase):
    """Uma instalação da v1 num HOME temporário, com o módulo da v1 apontado para ela.

    `source_root` é a árvore (bin/my e my-gui/*) de onde vem a v1; por padrão, a deste repositório.
    """
    source_root = ROOT

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name) / 'home'
        self.share = self.home / '.local' / 'share' / 'my-gui'
        self.bin = self.home / '.local' / 'bin'
        self.apps = self.home / '.local' / 'share' / 'applications'
        self.icon = self.home / '.local' / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / 'my-gui.svg'
        for d in (self.share, self.bin, self.apps, self.icon.parent, self.home / '.config' / 'my-gui'):
            d.mkdir(parents=True, exist_ok=True)
        # os cinco arquivos que a v1 instala
        src = self.source_root
        shutil.copy(src / 'bin' / 'my', self.bin / 'my')
        for n in ('server.py', 'index.html', 'my-gui.svg', 'VERSION'):
            shutil.copy(src / 'my-gui' / n, self.share / n)
        shutil.copy(src / 'my-gui' / 'my-gui.svg', self.icon)
        (self.apps / 'chrome-127.0.0.1__-Default.desktop').write_text('[Desktop Entry]\nName=v1\nStartupWMClass=chrome-127.0.0.1__-Default\n')
        (self.apps / 'my-gui.desktop').write_text('[Desktop Entry]\nName=v1-v2\nStartupWMClass=my-gui\n')
        (self.home / '.myclirc').write_text(MYCLIRC)
        self.state = self.home / '.config' / 'my-gui' / 'state.json'
        self.state.write_text(json.dumps(V1_STATE, ensure_ascii=False))
        self.originals = {n: (self.share / n).read_bytes() for n in ('server.py', 'index.html', 'my-gui.svg', 'VERSION')}
        self.originals['bin/my'] = (self.bin / 'my').read_bytes()

        self.v1 = load_module('mygui_v1_for_bridge', self.share / 'server.py')
        self.v1.SHARE_DIR = str(self.share)
        self.v1.BIN_PATH = str(self.bin / 'my')
        self.v1.ICON_PATH = str(self.icon)
        self.v1.V2_BIN_PATH = str(self.bin / 'my-gui-v2')
        self.v1.V2_FLAG_PATH = str(self.home / '.config' / 'my-gui' / 'use-v2')

    def v1_update_to_bridge(self, ver=BRIDGE_VERSION):
        """O clique em "⬆ Atualizar" da v1: update_apply de verdade, só sem rede nem handoff."""
        pkg_dir = Path(self.tmp.name) / 'pkg'
        blob, sha = build_bridge_package(pkg_dir, ver)
        self.v1.UPD['latest'] = dict(version=ver, notes='')

        def fake_fetch(url, limit, etag=None):
            self.assertEqual(url.rsplit('/', 1)[-1].removesuffix('.sha256'), f'my-gui-{ver}.tar.gz')
            return (sha.encode() if url.endswith('.sha256') else blob), None

        with mock.patch.object(self.v1, 'can_update', return_value=True), \
                mock.patch.object(self.v1, 'update_check_safe'), \
                mock.patch.object(self.v1, 'fetch', side_effect=fake_fetch), \
                mock.patch.object(self.v1, '_handoff', return_value=dict(ok=True, message='ok', url='http://127.0.0.1:1/')):
            return self.v1.update_apply()
