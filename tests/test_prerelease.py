"""Testes da verificação e instalação segura de pré-release da v2 pela v1."""
import hashlib
import importlib.util
import io
import json
import os
import stat
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SERVER_PATH = Path(__file__).resolve().parent.parent / 'my-gui' / 'server.py'


def load_server():
    spec = importlib.util.spec_from_file_location('mygui_server_test', SERVER_PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def make_tar_xz(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode='w:xz') as tf:
        for name, data, kind in entries:
            info = tarfile.TarInfo(name)
            if kind == 'symlink':
                info.type = tarfile.SYMTYPE
                info.linkname = data
            else:
                info.size = len(data)
                info.mode = 0o755
            tf.addfile(info, None if kind == 'symlink' else io.BytesIO(data))
    return buf.getvalue()


class PrereleaseTest(unittest.TestCase):
    def setUp(self):
        self.srv = load_server()
        self.tmp = tempfile.TemporaryDirectory()
        self.bin_dir = Path(self.tmp.name)
        self.v1_bin = self.bin_dir / 'my'
        self.v1_bin.write_text('#!/bin/sh\necho v1\n', encoding='utf-8')
        self.v2_bin = self.bin_dir / 'my-gui-v2'
        self.v2_flag = self.bin_dir / 'use-v2'
        self.orig_bin = self.srv.BIN_PATH
        self.orig_v2 = self.srv.V2_BIN_PATH
        self.orig_flag = self.srv.V2_FLAG_PATH
        self.orig_upd = dict(self.srv.UPD)
        self.srv.BIN_PATH = str(self.v1_bin)
        self.srv.V2_BIN_PATH = str(self.v2_bin)
        self.srv.V2_FLAG_PATH = str(self.v2_flag)
        self.srv.UPD.update(latest=None, checked=0, error=None, etag=None, prerelease=None)

    def tearDown(self):
        self.srv.BIN_PATH = self.orig_bin
        self.srv.V2_BIN_PATH = self.orig_v2
        self.srv.V2_FLAG_PATH = self.orig_flag
        self.srv.UPD.clear()
        self.srv.UPD.update(self.orig_upd)
        self.tmp.cleanup()

    def test_prerelease_check_filtra_e_seleciona_v2(self):
        rels = [
            {
                'tag_name': 'v2.0.0-alpha.9',
                'draft': True,
                'prerelease': True,
                'assets': [
                    {'name': 'my-gui-v2.0.0-alpha.9-linux-x86_64.tar.xz'},
                    {'name': 'my-gui-v2.0.0-alpha.9-linux-x86_64.tar.xz.sha256'},
                ],
            },
            {
                'tag_name': 'v2.0.0',
                'draft': False,
                'prerelease': False,
                'assets': [
                    {'name': 'my-gui-v2.0.0-linux-x86_64.tar.xz'},
                    {'name': 'my-gui-v2.0.0-linux-x86_64.tar.xz.sha256'},
                ],
            },
            {
                'tag_name': 'v1.8.0-beta.1',
                'draft': False,
                'prerelease': True,
                'assets': [
                    {'name': 'my-gui-v1.8.0-beta.1-linux-x86_64.tar.xz'},
                    {'name': 'my-gui-v1.8.0-beta.1-linux-x86_64.tar.xz.sha256'},
                ],
            },
            {
                'tag_name': 'v2.0.0-alpha.2',
                'draft': False,
                'prerelease': True,
                'assets': [{'name': 'my-gui-v2.0.0-alpha.2-linux-x86_64.tar.xz'}],
            },
            {
                'tag_name': 'v2.0.0-alpha.1',
                'draft': False,
                'prerelease': True,
                'html_url': f'https://github.com/{self.srv.REPO}/releases/tag/v2.0.0-alpha.1',
                'body': 'Prévia v2',
                'assets': [
                    {'name': 'my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz'},
                    {'name': 'my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz.sha256'},
                ],
            },
        ]
        with mock.patch.object(self.srv, 'fetch', return_value=(json.dumps(rels).encode(), None)):
            self.srv.prerelease_check()
        pre = self.srv.UPD['prerelease']
        self.assertIsNotNone(pre)
        self.assertEqual(pre['tag'], 'v2.0.0-alpha.1')
        self.assertEqual(pre['version'], '2.0.0-alpha.1')
        self.assertEqual(pre['asset'], 'my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz')

    def test_prerelease_install_valida_sha_e_nao_sobrescreve_v1(self):
        payload = b'\x7fELFdemo-v2-binary'
        blob = make_tar_xz([('my-gui-v2.0.0-alpha.1/my-gui', payload, 'file')])
        digest = hashlib.sha256(blob).hexdigest()
        sha_bytes = f'{digest}  my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz\n'.encode()
        self.srv.UPD['prerelease'] = {
            'tag': 'v2.0.0-alpha.1',
            'version': '2.0.0-alpha.1',
            'url': f'https://github.com/{self.srv.REPO}/releases/tag/v2.0.0-alpha.1',
            'asset': 'my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz',
            'notes': '',
        }

        def fake_fetch(url, limit, etag=None):
            if url.endswith('.sha256'):
                return sha_bytes, None
            return blob, None

        with mock.patch.object(self.srv, 'v2_supported', return_value=True), \
                mock.patch.object(self.srv, 'fetch', side_effect=fake_fetch):
            res = self.srv.prerelease_install()

        self.assertTrue(res['ok'])
        self.assertTrue(res['v2_default'])
        self.assertTrue(self.v2_flag.exists())
        self.assertTrue(self.srv.update_status()['v2_default'])
        self.assertEqual(self.v2_bin.read_bytes(), payload)
        self.assertEqual(stat.S_IMODE(os.stat(self.v2_bin).st_mode), 0o755)
        self.assertEqual(self.v1_bin.read_text(encoding='utf-8'), '#!/bin/sh\necho v1\n')

    def test_prerelease_install_recusa_sha_invalido(self):
        blob = make_tar_xz([('my-gui-v2.0.0-alpha.1/my-gui', b'bin', 'file')])
        bad_sha = ('0' * 64 + '  my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz\n').encode()
        self.srv.UPD['prerelease'] = {
            'tag': 'v2.0.0-alpha.1',
            'version': '2.0.0-alpha.1',
            'url': f'https://github.com/{self.srv.REPO}/releases/tag/v2.0.0-alpha.1',
            'asset': 'my-gui-v2.0.0-alpha.1-linux-x86_64.tar.xz',
            'notes': '',
        }

        def fake_fetch(url, limit, etag=None):
            return (bad_sha if url.endswith('.sha256') else blob), None

        with mock.patch.object(self.srv, 'v2_supported', return_value=True), \
                mock.patch.object(self.srv, 'fetch', side_effect=fake_fetch):
            with self.assertRaises(self.srv.ApiError):
                self.srv.prerelease_install()

        self.assertFalse(self.v2_bin.exists())
        self.assertFalse(Path(str(self.v2_bin) + '.tmp').exists())

    def test_unpack_v2_recusa_symlink_e_ausente(self):
        symlink_tar = make_tar_xz([('my-gui-v2.0.0-alpha.1/my-gui', '/etc/passwd', 'symlink')])
        with self.assertRaises(self.srv.ApiError):
            self.srv._unpack_v2_binary(symlink_tar, 'v2.0.0-alpha.1')

        other_tar = make_tar_xz([('my-gui-v2.0.0-alpha.1/README.txt', b'hi', 'file')])
        with self.assertRaises(self.srv.ApiError):
            self.srv._unpack_v2_binary(other_tar, 'v2.0.0-alpha.1')

    def test_prerelease_set_default_alterna_flag(self):
        with self.assertRaises(self.srv.ApiError):
            self.srv.prerelease_set_default(True)

        self.v2_bin.write_bytes(b'bin')
        os.chmod(self.v2_bin, 0o755)
        r_on = self.srv.prerelease_set_default(True)
        self.assertTrue(r_on['v2_default'])
        self.assertTrue(self.v2_flag.exists())
        self.assertTrue(self.srv.update_status()['v2_default'])

        r_off = self.srv.prerelease_set_default(False)
        self.assertFalse(r_off['v2_default'])
        self.assertFalse(self.v2_flag.exists())
        self.assertFalse(self.srv.update_status()['v2_default'])


class BridgeReleaseTest(unittest.TestCase):
    """A release 2.0.0 (versão ponte) para quem está na v1: é uma atualização comum (#47)."""

    def setUp(self):
        self.srv = load_server()
        self.tmp = tempfile.TemporaryDirectory()
        self.srv.SHARE_DIR = self.tmp.name
        self.srv.UPDATE_CACHE = os.path.join(self.tmp.name, 'update.json')
        (Path(self.tmp.name) / 'VERSION').write_text('1.7.5\n')
        self.srv.UPD.update(latest=None, checked=0, error=None, etag=None, prerelease=None)

    def tearDown(self):
        self.tmp.cleanup()

    def release(self, **kw):
        names = ['my-gui-2.0.0.tar.gz', 'my-gui-2.0.0.tar.gz.sha256',
                 'my-gui-v2.0.0-linux-x86_64.tar.xz', 'my-gui-v2.0.0-linux-x86_64.tar.xz.sha256']
        rel = {'tag_name': 'v2.0.0', 'draft': False, 'prerelease': False, 'body': 'v2',
               'assets': [{'name': n} for n in names]}
        rel.update(kw)
        return rel

    def check(self, rel):
        with mock.patch.object(self.srv, 'fetch', return_value=(json.dumps(rel).encode(), None)):
            self.srv.update_check()

    def test_v1_oferece_a_2_0_0_como_atualizacao_comum(self):
        self.check(self.release())
        st = self.srv.update_status()
        self.assertEqual(st['latest'], '2.0.0')
        self.assertTrue(st['available'])
        self.assertIsNone(st['prerelease'], 'a ponte não é prévia: nada de v2 antes da hora')

    def test_v1_ignora_prerelease_da_v2_no_clique(self):
        with self.assertRaises(self.srv.ApiError):
            self.check(self.release(tag_name='v2.0.0-alpha.22', prerelease=True))
        self.assertIsNone(self.srv.UPD['latest'])

    def test_release_sem_o_pacote_da_ponte_nao_e_oferecida(self):
        rel = self.release()
        rel['assets'] = [a for a in rel['assets'] if not a['name'].startswith('my-gui-2.0.0')]
        with self.assertRaises(self.srv.ApiError):
            self.check(rel)

    def test_a_prerelease_da_v2_continua_valendo_depois_da_ponte(self):
        # a escolha opcional "Prévia da v2" da v1 não depende da ponte
        rels = [self.release(tag_name='v2.0.1-beta.1', prerelease=True, assets=[
            {'name': 'my-gui-v2.0.1-beta.1-linux-x86_64.tar.xz'},
            {'name': 'my-gui-v2.0.1-beta.1-linux-x86_64.tar.xz.sha256'}])]
        with mock.patch.object(self.srv, 'fetch', return_value=(json.dumps(rels).encode(), None)):
            self.srv.prerelease_check()
        self.assertEqual(self.srv.UPD['prerelease']['tag'], 'v2.0.1-beta.1')


if __name__ == '__main__':
    unittest.main()
