"""Versão ponte (#47): o clique da v1, o migrador e a volta para a v1 se a v2 não abrir."""
import copy
import http.client
import io
import json
import os
import signal
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))  # `python -m unittest tests.test_bridge` sem PYTHONPATH

from bridge_support import (BRIDGE_SERVER, BRIDGE_VERSION, MYCLIRC, ROOT, V1_STATE, FakeV1Home, build_bridge_package,
                            load_module, make_tar_xz, sha_line)

FAKE_V2 = b'#!/bin/sh\necho $$ > "$0.pid"\nexec sleep 30\n'
CRASHING_V2 = b'#!/bin/sh\necho "libgpui.so: not found" >&2\nexit 3\n'


class BridgeCase(FakeV1Home):
    """A v1 já atualizou para a ponte (arquivos trocados, backup feito); o migrador vai rodar."""

    def setUp(self):
        super().setUp()
        res = self.v1_update_to_bridge()
        self.assertTrue(res['ok'])
        self.br = load_module('mygui_bridge_test', BRIDGE_SERVER)
        self.br.P = self.br.Paths(str(self.home), str(self.share))
        self.br.PROBE_SECONDS = 0.6
        self.br.HTML_PATH = str(self.share / 'index.html')
        self.addCleanup(self.kill_fake_v2)
        quiet = mock.patch('sys.stderr', io.StringIO())  # o migrador loga no stderr
        quiet.start()
        self.addCleanup(quiet.stop)
        patcher = mock.patch.object(self.br, 'spawn_v1_server',
                                    return_value=dict(port=4321, token='tok', pid=1))
        self.spawn = patcher.start()
        self.addCleanup(patcher.stop)

    def kill_fake_v2(self):
        pid_file = Path(str(self.bin / 'my-gui-v2') + '.pid')
        if pid_file.exists():
            try:
                os.kill(int(pid_file.read_text()), signal.SIGKILL)
            except (OSError, ValueError):
                pass

    def run_migration(self, v2_binary):
        pkg = make_tar_xz([(f'my-gui-v{BRIDGE_VERSION}/my-gui', v2_binary)])
        name = self.br.package_name(BRIDGE_VERSION)

        def fake_fetch(url, limit):
            self.assertEqual(url, self.br.package_url(BRIDGE_VERSION) + ('.sha256' if url.endswith('.sha256') else ''))
            return sha_line(pkg, name) if url.endswith('.sha256') else pkg

        mig = self.br.Migration()
        with mock.patch.object(self.br, 'fetch', side_effect=fake_fetch), \
                mock.patch.object(self.br, 'native_supported', return_value=True):
            mig.run()
        return mig

    def assert_v1_untouched(self):
        for name, data in self.originals.items():
            path = (self.bin / 'my') if name == 'bin/my' else (self.share / name)
            self.assertEqual(path.read_bytes(), data, f'{name} não voltou ao que era na v1')
        self.assertEqual((self.home / '.myclirc').read_text(), MYCLIRC)


class UpdatePathTest(BridgeCase):
    def test_o_clique_da_v1_instala_a_ponte_e_guarda_backup_da_v1(self):
        self.assertEqual((self.share / 'VERSION').read_text().strip(), BRIDGE_VERSION)
        self.assertEqual((self.share / 'server.py').read_bytes(), BRIDGE_SERVER.read_bytes())
        self.assertIn(b'--v1', (self.bin / 'my').read_bytes())
        man = json.loads((self.share / 'backup' / 'manifest.json').read_text())
        self.assertEqual(man['version'], '1.7.5')
        self.assertEqual((self.share / 'backup' / 'my-gui' / 'server.py').read_bytes(), self.originals['server.py'])
        self.assertIsNotNone(self.br.read_manifest())

    def test_pacote_passa_pelas_regras_do_atualizador_da_v1(self):
        # `_unpack` da v1: só os 5 arquivos, VERSION igual, server.py compila, __TOKEN__ na página
        from bridge_support import build_bridge_package
        blob, _ = build_bridge_package(Path(self.tmp.name) / 'p2')
        files = self.v1._unpack(blob, BRIDGE_VERSION)
        self.assertEqual(sorted(files), sorted(self.v1.UPDATE_FILES))
        self.assertEqual(files['my-gui/VERSION'].decode().strip(), BRIDGE_VERSION)
        self.assertIn(b'__TOKEN__', files['my-gui/index.html'])

    def test_pacote_e_reproduzivel(self):
        from bridge_support import build_bridge_package
        a, _ = build_bridge_package(Path(self.tmp.name) / 'a')
        b, _ = build_bridge_package(Path(self.tmp.name) / 'b')
        self.assertEqual(a, b)

    def test_versao_nao_final_e_recusada(self):
        r = subprocess.run(['bash', str(ROOT / 'tools' / 'make-bridge.sh'), self.tmp.name, '2.0.0-alpha.1'],
                           capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)


class MigrationTest(BridgeCase):
    def test_migra_sem_perder_abas_sql_historico_nem_conexoes(self):
        mig = self.run_migration(FAKE_V2)
        self.assertEqual(mig.status()['phase'], 'done', mig.status())

        v2 = self.bin / 'my-gui-v2'
        self.assertEqual(v2.read_bytes(), FAKE_V2)
        self.assertEqual(stat.S_IMODE(v2.stat().st_mode), 0o755)
        self.assertTrue((self.home / '.config' / 'my-gui' / 'use-v2').exists())
        # abas, SQL, histórico e o que ninguém conhece continuam, no formato da v1
        state = json.loads(self.state.read_text())
        self.assertEqual(state, V1_STATE)
        # cópia da v1 e conexões intactas
        self.assertEqual(json.loads((self.home / '.config' / 'my-gui' / 'state.v1.json').read_text()), V1_STATE)
        self.assertEqual((self.home / '.myclirc').read_text(), MYCLIRC)
        # v1 guardada para `my --v1`, sem poder se atualizar por cima da v2
        self.assertEqual((self.home / '.local/share/my-gui-v1/my-gui/server.py').read_bytes(), self.originals['server.py'])
        self.assertTrue((self.home / '.local/share/my-gui-v1/.git').is_dir())
        # atalho da v2 no lugar do do Chrome
        desktop = (self.apps / 'my-gui.desktop').read_text()
        self.assertIn('StartupWMClass=my-gui', desktop)
        self.assertIn(f'Exec={self.bin}/my -g', desktop)
        self.assertFalse((self.apps / 'chrome-127.0.0.1__-Default.desktop').exists())
        # o marcador que a v2 lê para a limpeza de 7 dias (mygui-db/src/migrated.rs): `at` em segundos
        marker = json.loads((self.home / '.config' / 'my-gui' / 'migrated.json').read_text())
        self.assertIsInstance(marker['at'], int)
        self.assertAlmostEqual(marker['at'], time.time(), delta=60)
        # as pastas que a v2 apaga são as que a ponte criou/herdou, relativas ao HOME
        rel = lambda p: str(Path(p).relative_to(self.home))  # noqa: E731
        self.assertEqual({rel(self.br.P.chrome_profile), rel(self.br.P.backup), rel(self.br.P.v1_dir)},
                         {'.config/my-gui/chrome', '.local/share/my-gui/backup', '.local/share/my-gui-v1'})
        self.spawn.assert_not_called()

    def test_v1_guardada_nao_se_atualiza_sozinha(self):
        self.run_migration(FAKE_V2)
        kept = load_module('mygui_v1_kept', self.home / '.local/share/my-gui-v1/my-gui/server.py')
        self.assertFalse(kept.can_update())

    def test_v2_que_cai_ao_abrir_volta_para_a_v1(self):
        mig = self.run_migration(CRASHING_V2)
        st = mig.status()
        self.assertEqual(st['phase'], 'rolledback', st)
        self.assertIn('código 3', st['error'])
        self.assertEqual(st['url'], 'http://127.0.0.1:4321/?t=tok')
        self.assert_v1_untouched()
        self.assertFalse((self.bin / 'my-gui-v2').exists())
        self.assertFalse((self.home / '.config' / 'my-gui' / 'use-v2').exists())
        self.assertFalse((self.home / '.local/share/my-gui-v1').exists())
        self.assertIn('name=v1-v2'.lower(), (self.apps / 'my-gui.desktop').read_text().lower())
        self.assertTrue((self.apps / 'chrome-127.0.0.1__-Default.desktop').exists())
        # nenhuma abas perdida
        self.assertEqual(json.loads(self.state.read_text()), V1_STATE)
        self.spawn.assert_called_once()

    def test_sha256_errado_nao_instala_nada_e_volta_para_a_v1(self):
        pkg = make_tar_xz([(f'my-gui-v{BRIDGE_VERSION}/my-gui', FAKE_V2)])
        bad = ('0' * 64 + '  ' + self.br.package_name(BRIDGE_VERSION) + '\n').encode()
        mig = self.br.Migration()
        with mock.patch.object(self.br, 'fetch', side_effect=lambda u, n: bad if u.endswith('.sha256') else pkg), \
                mock.patch.object(self.br, 'native_supported', return_value=True):
            mig.run()
        self.assertEqual(mig.status()['phase'], 'rolledback')
        self.assertIn('SHA-256', mig.status()['error'])
        self.assert_v1_untouched()
        self.assertFalse((self.bin / 'my-gui-v2').exists())

    def test_sem_rede_volta_para_a_v1(self):
        mig = self.br.Migration()
        with mock.patch.object(self.br, 'fetch', side_effect=OSError('sem rede')), \
                mock.patch.object(self.br, 'native_supported', return_value=True):
            mig.run()
        self.assertEqual(mig.status()['phase'], 'rolledback')
        self.assert_v1_untouched()

    def test_plataforma_sem_v2_nativa_volta_para_a_v1(self):
        mig = self.br.Migration()
        with mock.patch.object(self.br, 'native_supported', return_value=False):
            mig.run()
        self.assertEqual(mig.status()['phase'], 'rolledback')
        self.assertIn('Linux x86_64', mig.status()['error'])
        self.assert_v1_untouched()

    def test_sem_backup_da_v1_nada_e_alterado(self):
        import shutil
        shutil.rmtree(self.share / 'backup')
        mig = self.br.Migration()
        with mock.patch.object(self.br, 'native_supported', return_value=True):
            mig.run()
        # sem backup não há como voltar: falha clara, sem mexer em estado nem conexões
        self.assertEqual(mig.status()['phase'], 'failed')
        self.assertEqual(json.loads(self.state.read_text()), V1_STATE)
        self.assertEqual((self.home / '.myclirc').read_text(), MYCLIRC)

    def test_segunda_migracao_nao_apaga_a_copia_da_v1(self):
        self.br.migrate_state()
        first = (self.home / '.config/my-gui/state.v1.json').read_bytes()
        doc = copy.deepcopy(V1_STATE)
        doc['ui']['tabs'][0]['sql'] = 'select 99'
        self.state.write_text(json.dumps(doc))
        self.br.migrate_state()
        self.assertEqual((self.home / '.config/my-gui/state.v1.json').read_bytes(), first)

    def test_state_corrompido_usa_o_bak(self):
        (self.home / '.config/my-gui/state.json.bak').write_text(json.dumps(V1_STATE))
        self.state.write_text('{ truncado')
        self.br.migrate_state()
        self.assertEqual(json.loads(self.state.read_text()), V1_STATE)

    def test_rollback_pelo_terminal(self):
        # `python3 server.py --rollback` (o aviso da própria ponte quando a volta automática falha)
        r = subprocess.run(['python3', '-I', str(self.share / 'server.py'), '--rollback'], env={**os.environ, 'HOME': str(self.home)},
                           capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_v1_untouched()

    def test_rollback_encerra_v2_se_falhar_depois_de_abrir(self):
        # Se algo falhar depois do launch_v2() subir a v2, o rollback não pode deixá-la órfã
        with mock.patch.object(self.br, 'close_window', side_effect=RuntimeError('erro inesperado')):
            mig = self.run_migration(FAKE_V2)
        self.assertEqual(mig.status()['phase'], 'rolledback')
        pid_file = Path(str(self.bin / 'my-gui-v2') + '.pid')
        self.assertTrue(pid_file.exists())
        pid = int(pid_file.read_text().strip())
        st = self.br._proc_stat(pid)
        self.assertTrue(st is None or st[0] == 'Z', f'v2 (pid {pid}) deveria ter sido encerrada no rollback')
        self.assert_v1_untouched()


    def _record_phases(self):
        phases = []
        orig = self.br.Migration.set

        def rec(mig, phase, message, **kw):
            phases.append(phase)
            return orig(mig, phase, message, **kw)
        patcher = mock.patch.object(self.br.Migration, 'set', autospec=True, side_effect=rec)
        patcher.start()
        self.addCleanup(patcher.stop)
        return phases

    def test_done_so_depois_de_fechar_a_janela(self):
        phases = self._record_phases()
        seen = {}

        def fake_close(*a, **kw):
            seen['phases'] = list(phases)
            return dict(found=[], terminated=[], killed=[], remaining=[])
        with mock.patch.object(self.br, 'close_window', side_effect=fake_close):
            mig = self.run_migration(FAKE_V2)
        self.assertEqual(seen['phases'][-1], 'closing')
        self.assertNotIn('done', seen['phases'])
        self.assertEqual(phases[-1], 'done')
        self.assertTrue(mig.status()['done'])

    def test_close_window_que_falha_nao_deixa_a_janela_presa_em_pronto(self):
        # a página só para de consultar o status em done/rolledback/failed; se `done` saísse
        # antes de close_window() e ele falhasse, a janela ficaria em "Pronto!" sem ver a volta
        phases = self._record_phases()
        with mock.patch.object(self.br, 'close_window', side_effect=RuntimeError('falhou ao fechar')):
            mig = self.run_migration(FAKE_V2)
        self.assertNotIn('done', phases)
        self.assertEqual(phases[-2:], ['rollingback', 'rolledback'])
        self.assertEqual(mig.status()['phase'], 'rolledback')
        self.assert_v1_untouched()

    def test_falha_antes_de_guardar_os_atalhos_nao_apaga_o_atalho_da_v1(self):
        v1_desktop = (self.apps / 'my-gui.desktop').read_text()
        v1_chrome = (self.apps / 'chrome-127.0.0.1__-Default.desktop').read_text()
        with mock.patch.object(self.br, 'migrate_state', side_effect=self.br.MigrationError('estado ruim')):
            mig = self.run_migration(FAKE_V2)
        self.assertEqual(mig.status()['phase'], 'rolledback')
        self.assertEqual((self.apps / 'my-gui.desktop').read_text(), v1_desktop)
        self.assertEqual((self.apps / 'chrome-127.0.0.1__-Default.desktop').read_text(), v1_chrome)
        self.assert_v1_untouched()

    def test_falha_ao_trocar_atalho_volta_os_atalhos_da_v1(self):
        v1_desktop = (self.apps / 'my-gui.desktop').read_text()
        v1_chrome = (self.apps / 'chrome-127.0.0.1__-Default.desktop').read_text()
        with mock.patch.object(self.br.shutil, 'which', return_value='/bin/true'), \
                mock.patch.object(self.br.subprocess, 'run', side_effect=OSError('update-desktop-database')):
            mig = self.run_migration(FAKE_V2)
        self.assertEqual(mig.status()['phase'], 'rolledback')
        self.assertEqual((self.apps / 'my-gui.desktop').read_text(), v1_desktop)
        self.assertEqual((self.apps / 'chrome-127.0.0.1__-Default.desktop').read_text(), v1_chrome)

    def test_restore_desktop_sem_backup_completo_nao_mexe_em_nada(self):
        v1_desktop = (self.apps / 'my-gui.desktop').read_text()
        os.makedirs(self.br.P.desktop_saved)  # backup começado, sem a marca de completo
        self.assertFalse(self.br.restore_desktop())
        self.assertEqual((self.apps / 'my-gui.desktop').read_text(), v1_desktop)


class TerminateProcTest(unittest.TestCase):
    """`_terminate_proc()` encerra o grupo inteiro (start_new_session=True), não só o líder."""

    def setUp(self):
        self.br = load_module('mygui_bridge_term', BRIDGE_SERVER)
        self.pids = []
        self.addCleanup(self._cleanup)

    def _cleanup(self):
        for pid in self.pids:
            try:
                os.killpg(pid, signal.SIGKILL)
            except OSError:
                pass

    def _spawn_group(self, script):
        p = subprocess.Popen(['sh', '-c', script], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, start_new_session=True, text=True)
        self.addCleanup(p.stdout.close)
        self.pids.append(p.pid)
        child = int(p.stdout.readline().strip())
        self.assertIsNotNone(self.br._proc_stat(child))
        return p, child

    def _assert_gone(self, pid):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            st = self.br._proc_stat(pid)
            if st is None or st[0] == 'Z':
                return
            time.sleep(0.05)
        self.fail(f'processo {pid} ficou órfão')

    def test_sigterm_no_grupo_encerra_o_neto(self):
        p, child = self._spawn_group('sleep 60 & echo $!; wait')
        self.br._terminate_proc(p, wait_secs=2.0)
        self.assertIsNotNone(p.returncode)
        self._assert_gone(child)
        self.assertFalse(self.br._group_alive(p.pid))

    def test_grupo_que_ignora_sigterm_leva_sigkill(self):
        p, child = self._spawn_group("trap '' TERM; sleep 60 & echo $!; wait")
        t0 = time.monotonic()
        self.br._terminate_proc(p, wait_secs=0.3, kill_wait=2.0)
        self.assertLess(time.monotonic() - t0, 3)
        self.assertEqual(p.returncode, -signal.SIGKILL)
        self._assert_gone(child)

    def test_lider_ja_encerrado_nao_faz_nada(self):
        p = subprocess.Popen(['true'], start_new_session=True)
        p.wait()
        with mock.patch.object(self.br.os, 'killpg') as kp:
            self.br._terminate_proc(p)
        kp.assert_not_called()

class NormalizeStateTest(unittest.TestCase):
    def setUp(self):
        self.br = load_module('mygui_bridge_norm', BRIDGE_SERVER)

    def test_documento_da_v1_nao_muda(self):
        self.assertEqual(self.br.normalize_state(V1_STATE), V1_STATE)

    def test_corrige_so_o_que_a_v2_descartaria(self):
        doc = {'ui': {'act': 9, 'alias': 3, 'dbs': {'a': 'x', 'b': 5},
                      'tabs': [{'sql': 'select 1', 'pinned': 'sim', 'sid': 's'}, {'sql': 7}, 'lixo']},
               'hist': [{'sql': 'a', 't': -4}, {'sql': 2}, {'sql': 'b', 'alias': 'x', 't': 12.0}]}
        out = self.br.normalize_state(doc)
        self.assertEqual(out['ui']['tabs'], [{'sql': 'select 1', 'title': '', 'pinned': False, 'alias': '', 'db': '', 'sid': 's'}])
        self.assertEqual((out['ui']['act'], out['ui']['alias'], out['ui']['dbs']), (0, '', {'a': 'x'}))
        self.assertEqual([h['sql'] for h in out['hist']], ['a', 'b'])
        self.assertEqual([h['t'] for h in out['hist']], [0, 12])

    def test_historico_limitado_a_300(self):
        doc = {'hist': [{'sql': str(i), 'alias': '', 'db': '', 't': i} for i in range(500)]}
        self.assertEqual(len(self.br.normalize_state(doc)['hist']), 300)

    def test_sem_historico_nao_inventa(self):
        self.assertNotIn('hist', self.br.normalize_state({'ui': {}}))


class DownloadTest(unittest.TestCase):
    def setUp(self):
        self.br = load_module('mygui_bridge_dl', BRIDGE_SERVER)

    def test_so_aceita_github_por_https(self):
        for url in ('http://github.com/x', 'https://example.com/x', 'https://github.com.evil.org/x'):
            with self.assertRaises(self.br.MigrationError):
                self.br.fetch(url, 10)

    def test_url_do_pacote_nativo(self):
        self.assertEqual(self.br.package_url('2.0.0'),
                         f'https://github.com/{self.br.REPO}/releases/download/v2.0.0/my-gui-v2.0.0-linux-x86_64.tar.xz')

    @unittest.skipUnless(shutil.which('openssl'), 'precisa do OpenSSL com Ed25519')
    def test_ponte_recusa_manifesto_adulterado_antes_de_baixar_pacote(self):
        ver = '2.0.0'
        name = self.br.package_name(ver)
        binary = b'fixture nativo'
        package = make_tar_xz([(f'my-gui-v{ver}/my-gui', binary)])
        checksum = sha_line(package, name)
        with tempfile.TemporaryDirectory() as tmp:
            key = Path(tmp) / 'key.pem'
            manifest = Path(tmp) / 'manifest'
            subprocess.run(['openssl', 'genpkey', '-algorithm', 'Ed25519', '-out', str(key)], check=True)
            public = subprocess.check_output(['openssl', 'pkey', '-in', str(key), '-pubout', '-outform', 'DER'])[-32:].hex()
            manifest.write_bytes(checksum)
            signature = subprocess.check_output([
                'openssl', 'pkeyutl', '-sign', '-rawin', '-inkey', str(key), '-in', str(manifest),
            ]).hex().encode()
        with mock.patch.object(self.br, 'RELEASE_PUBLIC_KEY', public), \
                mock.patch.object(self.br, 'fetch', side_effect=[checksum, signature, package]):
            self.assertEqual(self.br.download_binary(ver), binary)
        with mock.patch.object(self.br, 'RELEASE_PUBLIC_KEY', public), \
                mock.patch.object(self.br, 'fetch', side_effect=[checksum.replace(name.encode(), b'versao-diferente'), signature]) as fetch:
            with self.assertRaisesRegex(self.br.MigrationError, 'assinatura'):
                self.br.download_binary(ver)
            self.assertEqual(fetch.call_count, 2)

    def test_pacote_sem_o_executavel_ou_com_symlink_e_recusado(self):
        import io
        import tarfile
        with self.assertRaises(self.br.MigrationError):
            self.br.unpack_binary(make_tar_xz([('my-gui-v2.0.0/LEIA-ME.txt', b'x')]), '2.0.0')
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode='w:xz') as tf:
            info = tarfile.TarInfo('my-gui-v2.0.0/my-gui')
            info.type, info.linkname = tarfile.SYMTYPE, '/etc/passwd'
            tf.addfile(info)
        with self.assertRaises(self.br.MigrationError):
            self.br.unpack_binary(buf.getvalue(), '2.0.0')
        with self.assertRaises(self.br.MigrationError):
            self.br.unpack_binary(b'nao e tar', '2.0.0')


class ServerContractTest(BridgeCase):
    """O que a v1 espera do servidor novo na troca: instance.json, GET /api/ping e a página."""

    def start(self):
        self.br.TOKEN = 'tok-teste'
        srv = self.br.http.server.ThreadingHTTPServer(('127.0.0.1', 0), self.br.Handler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.shutdown)
        return srv.server_address[1]

    def get(self, port, path, headers=None):
        c = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
        try:
            c.request('GET', path, headers=headers or {})
            r = c.getresponse()
            return r.status, r.read()
        finally:
            c.close()

    def test_ping_e_pagina(self):
        port = self.start()
        self.assertEqual(self.get(port, '/api/ping', {'X-Token': 'tok-teste'})[0], 200)
        self.assertEqual(self.get(port, '/api/ping')[0], 404)
        code, html = self.get(port, '/?t=tok-teste')
        self.assertEqual(code, 200)
        self.assertIn(b'tok-teste', html)
        self.assertNotIn(b'__TOKEN__', html)
        self.assertEqual(self.get(port, '/?t=errado')[0], 404)
        self.assertEqual(self.get(port, '/', {'Host': 'evil.example'})[0], 403)

    def test_codigo_de_uso_unico_abre_a_pagina_uma_vez(self):
        port = self.start()
        code = self.br.new_code()
        self.assertEqual(self.get(port, f'/?c={code}')[0], 200)
        self.assertEqual(self.get(port, f'/?c={code}')[0], 404)

    def test_status_reflete_a_migracao(self):
        port = self.start()
        st = json.loads(self.get(port, '/api/status', {'X-Token': 'tok-teste'})[1])
        self.assertIn(st['phase'], ('starting',))
        self.assertFalse(st['done'])


class BinMyBridgeTest(unittest.TestCase):
    """O `my` da ponte: v2 por padrão, `--v1` para a v1 guardada, terminal como sempre."""
    MY = ROOT / 'bridge' / 'bin' / 'my'

    def setUp(self):
        import tempfile
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.out = self.home / 'out'
        for d in ('.local/bin', '.config/my-gui', '.local/share/my-gui', '.local/share/my-gui-v1/my-gui'):
            (self.home / d).mkdir(parents=True)
        py = 'import os,sys;open(os.environ["OUT"]+"."+TAG,"w").write(" ".join(sys.argv[1:]))'
        for rel, tag in (('.local/share/my-gui/server.py', 'bridge'), ('.local/share/my-gui-v1/my-gui/server.py', 'v1')):
            (self.home / rel).write_text(f'TAG="{tag}"\n{py}\n')
        (self.home / '.myclirc').write_text(MYCLIRC)

    def run_my(self, *args, expect=None):
        env = {**os.environ, 'HOME': str(self.home), 'OUT': str(self.out)}
        r = subprocess.run(['bash', str(self.MY), *args], env=env, capture_output=True, text=True, timeout=10)
        if expect:
            path = Path(f'{self.out}.{expect}')
            for _ in range(100):  # as janelas sobem destacadas (setsid -f)
                if path.exists() and path.read_text() is not None:
                    break
                time.sleep(0.05)
            self.assertTrue(path.exists(), f'{expect} não foi executado: {r.stderr}')
            time.sleep(0.1)
            return path.read_text()
        return r

    def install_v2(self):
        fake = self.home / '.local/bin/my-gui-v2'
        fake.write_text('#!/bin/sh\nprintf "%s" "$*" > "$OUT.v2"\n')
        fake.chmod(0o755)
        (self.home / '.config/my-gui/use-v2').write_text('')

    def test_com_a_v2_instalada_abre_a_v2_com_o_alias(self):
        self.install_v2()
        self.assertEqual(self.run_my('-g', 'prod', expect='v2'), 'prod')

    def test_dash_dash_v1_abre_a_v1_guardada_com_o_alias(self):
        self.install_v2()
        self.assertEqual(self.run_my('--v1', 'prod', expect='v1'), 'prod')

    def test_dash_dash_v1_sem_v1_guardada_usa_o_backup_da_atualizacao(self):
        import shutil
        shutil.rmtree(self.home / '.local/share/my-gui-v1')
        (self.home / '.local/share/my-gui/backup/my-gui').mkdir(parents=True)
        (self.home / '.local/share/my-gui/backup/my-gui/server.py').write_text('TAG="v1"\nimport os;open(os.environ["OUT"]+".v1","w").write("backup")\n')
        self.assertEqual(self.run_my('--v1', expect='v1'), 'backup')

    def test_dash_dash_v1_sem_nenhuma_v1_avisa(self):
        import shutil
        shutil.rmtree(self.home / '.local/share/my-gui-v1')
        r = self.run_my('--v1')
        self.assertEqual(r.returncode, 1)
        self.assertIn('não encontrei a v1', r.stderr)

    def test_sem_a_v2_a_migracao_e_retomada(self):
        self.assertEqual(self.run_my(expect='bridge'), '')

    def test_terminal_continua_o_da_v1(self):
        r = self.run_my('-l')
        self.assertEqual(r.stdout.split(), ['local', 'prod'])

    def test_resto_do_script_e_igual_ao_da_v1(self):
        marker = '# my -m -> menu no terminal'
        v1, bridge = (p.read_text() for p in (ROOT / 'bin' / 'my', self.MY))
        self.assertEqual(v1[v1.index(marker):], bridge[bridge.index(marker):])
        # -a (adicionar conexão) também: o bloco vai do início até o `# my / my -g`
        top = lambda s: s[s.index('cfg='):s.index('# my / my -g')]  # noqa: E731
        self.assertEqual(top(v1), top(bridge))



class CloseWindowTest(unittest.TestCase):
    """Testes dedicados de `close_window()`: encerramento verificado, escalada para SIGKILL e zero órfãos."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name) / 'home'
        self.share = self.home / '.local' / 'share' / 'my-gui'
        self.profile = self.home / '.config' / 'my-gui' / 'chrome'
        self.profile.mkdir(parents=True)
        self.share.mkdir(parents=True)
        self.br = load_module('mygui_bridge_close', BRIDGE_SERVER)
        self.br.P = self.br.Paths(str(self.home), str(self.share))
        quiet = mock.patch('sys.stderr', io.StringIO())
        quiet.start()
        self.addCleanup(quiet.stop)
        self._procs = []
        self._extra_pids = []
        self.addCleanup(self._cleanup_procs)

    def _cleanup_procs(self):
        for pid in self._extra_pids:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
        for p in self._procs:
            if p.poll() is None:
                try:
                    p.kill()
                except OSError:
                    pass
            try:
                p.wait(timeout=2)
            except subprocess.SubprocessError:
                pass
            for stream in (p.stdout, p.stderr):
                if stream is not None:
                    stream.close()

    def _spawn_sleeper(self, extra_args, code='import sys, time; print("ok", flush=True); time.sleep(60)'):
        p = subprocess.Popen(
            [sys.executable, '-I', '-c', code, *extra_args],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        )
        self._procs.append(p)
        line = p.stdout.readline().strip()
        self.assertTrue(line, f'processo de teste não inicializou: {extra_args}')
        return p, line

    def test_fecha_chrome_do_perfil_por_sigterm_e_poupa_outros(self):
        chrome, _ = self._spawn_sleeper([f'--user-data-dir={self.profile}'])
        other_profile = Path(self.tmp.name) / 'outro-perfil'
        other, _ = self._spawn_sleeper([f'--user-data-dir={other_profile}'])

        res = self.br.close_window(timeout=2.0, kill_wait=1.0)
        self.assertIn(chrome.pid, res['found'])
        self.assertIn(chrome.pid, res['terminated'])
        self.assertEqual(res['killed'], [])
        self.assertEqual(res['remaining'], [])
        self.assertNotIn(other.pid, res['found'])
        self.assertEqual(chrome.wait(timeout=2), -signal.SIGTERM)
        self.assertIsNone(other.poll(), 'processo de outro perfil não pode ser encerrado')

    def test_aceita_flag_separada_barra_final_e_symlink(self):
        link = Path(self.tmp.name) / 'chrome-link'
        link.symlink_to(self.profile)
        p_sep, _ = self._spawn_sleeper(['--user-data-dir', f'{self.profile}/'])
        p_link, _ = self._spawn_sleeper([f'--user-data-dir={link}'])

        res = self.br.close_window(timeout=2.0, kill_wait=1.0)
        self.assertEqual(set(res['found']), {p_sep.pid, p_link.pid})
        self.assertEqual(res['remaining'], [])
        self.assertEqual(p_sep.wait(timeout=2), -signal.SIGTERM)
        self.assertEqual(p_link.wait(timeout=2), -signal.SIGTERM)

    def test_escala_para_sigkill_quando_ignora_sigterm(self):
        code = 'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); print("ok", flush=True); time.sleep(60)'
        stubborn, _ = self._spawn_sleeper([f'--user-data-dir={self.profile}'], code=code)

        res = self.br.close_window(timeout=0.25, kill_wait=2.0)
        self.assertIn(stubborn.pid, res['found'])
        self.assertIn(stubborn.pid, res['killed'])
        self.assertEqual(res['remaining'], [])
        self.assertEqual(stubborn.wait(timeout=2), -signal.SIGKILL)
        self.assertIn('forçando encerramento', Path(self.br.P.log).read_text())

    def test_encerra_filho_sem_flag_sem_deixar_orfao(self):
        # Pai com --user-data-dir abre um filho sem a flag que ignora SIGTERM (como um helper preso)
        child_code = 'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)'
        parent_code = (
            'import subprocess, sys, time; '
            f'c = subprocess.Popen([sys.executable, "-I", "-c", {child_code!r}]); '
            'print(c.pid, flush=True); time.sleep(60)'
        )
        parent, child_pid_txt = self._spawn_sleeper([f'--user-data-dir={self.profile}'], code=parent_code)
        child_pid = int(child_pid_txt)
        self._extra_pids.append(child_pid)

        res = self.br.close_window(timeout=0.3, kill_wait=2.0)
        self.assertTrue({parent.pid, child_pid}.issubset(set(res['found'])))
        self.assertEqual(res['remaining'], [])
        parent.wait(timeout=2)
        st = self.br._proc_stat(child_pid)
        self.assertTrue(st is None or st[0] == 'Z', f'filho {child_pid} ficou órfão após close_window')

    def test_nao_mata_pid_reciclado_nem_ancestral_em_proc_falso(self):
        fake_proc = Path(self.tmp.name) / 'proc'

        def make_entry(pid, ppid, starttime, cmdline, state='S'):
            d = fake_proc / str(pid)
            d.mkdir(parents=True, exist_ok=True)
            fields = ['0'] * 17 + [str(starttime)]
            (d / 'stat').write_text(f'{pid} (chrome helper) {state} {ppid} ' + ' '.join(fields) + '\n')
            (d / 'cmdline').write_bytes(b'\0'.join(cmdline) + b'\0')

        me = os.getpid()
        parent = os.getppid()
        flag = f'--user-data-dir={self.profile}'.encode()
        make_entry(parent, 1, '100', [b'runner', flag])
        make_entry(me, parent, '101', [b'python3', flag])
        make_entry(99901, 1, '55555', [b'chrome', flag])
        make_entry(99902, 1, '55556', [b'chrome', flag], state='Z')  # zumbi ignorado

        calls = []

        def fake_kill(pid, sig):
            calls.append((pid, sig))
            if pid == 99901 and sig == signal.SIGTERM:
                # Simula o processo original saindo e o kernel reciclando o PID 99901 para outro app
                make_entry(99901, 1, '77777', [b'unrelated-app'])

        with mock.patch('os.kill', side_effect=fake_kill):
            res = self.br.close_window(timeout=0.2, kill_wait=0.2, proc_root=str(fake_proc))

        self.assertEqual(calls, [(99901, signal.SIGTERM)])
        self.assertEqual(res['found'], [99901])
        self.assertEqual(res['terminated'], [99901])
        self.assertEqual(res['killed'], [])
        self.assertEqual(res['remaining'], [])

    def test_chrome_com_argv_unificado_exige_singleton_do_perfil(self):
        proc = Path(self.tmp.name) / 'proc'
        for pid in (99901, 99902):
            entry = proc / str(pid)
            entry.mkdir(parents=True)
            (entry / 'stat').write_text(f'{pid} (chrome) S 1 ' + ' '.join(['0'] * 18))
            (entry / 'cmdline').write_bytes(
                f'/opt/google/chrome/chrome --user-data-dir={self.profile} --app=http://127.0.0.1\0'.encode()
            )
            (entry / 'exe').symlink_to('/opt/google/chrome/chrome')

        self.assertEqual(self.br._find_chrome_targets(str(proc)), {})
        (self.profile / 'SingletonLock').symlink_to(f'{socket.gethostname()}-99901')
        self.assertEqual(self.br._find_chrome_targets(str(proc)), {99901: '0'})


class HandoffEndToEndTest(FakeV1Home):
    """Handoff ponta a ponta com processos reais (sem GUI): v1 → ponte → v2 e volta automática."""

    def setUp(self):
        super().setUp()
        self.v1.HOME = str(self.home)
        self.v1.STATE_DIR = str(self.home / '.cache' / 'my-gui')
        self.v1.STATE_FILE = str(self.home / '.cache' / 'my-gui' / 'instance.json')
        self.v1.CONF_DIR = str(self.home / '.config' / 'my-gui')
        self.v1.STATE_JSON = str(self.state)
        self._pids_to_kill = []
        self._procs_to_close = []
        self.addCleanup(self._cleanup_all)

    def _cleanup_all(self):
        pid_file = Path(str(self.bin / 'my-gui-v2') + '.pid')
        if pid_file.exists():
            try:
                self._pids_to_kill.append(int(pid_file.read_text().strip()))
            except (OSError, ValueError):
                pass
        for pid in self._pids_to_kill:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
        for p in self._procs_to_close:
            if p.poll() is None:
                try:
                    p.kill()
                except OSError:
                    pass
            try:
                p.wait(timeout=2)
            except subprocess.SubprocessError:
                pass
            for stream in (p.stdout, p.stderr):
                if stream is not None:
                    stream.close()

    def _http_get(self, port, path, headers=None):
        c = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
        try:
            c.request('GET', path, headers=headers or {})
            r = c.getresponse()
            return r.status, r.read()
        finally:
            c.close()

    def test_handoff_real_da_v1_para_ponte_e_volta_para_v1_sem_orfaos(self):
        # update_apply() + _handoff() + _spawn_server() reais da v1 subindo bridge/server.py sem alterações;
        # https_proxy inválido faz o download da v2 falhar na hora sem rede externa e dispara rollback real.
        pkg_dir = Path(self.tmp.name) / 'pkg'
        blob, sha = build_bridge_package(pkg_dir, BRIDGE_VERSION)
        self.v1.UPD['latest'] = dict(version=BRIDGE_VERSION, notes='')

        def fake_fetch(url, limit, etag=None):
            return (sha.encode() if url.endswith('.sha256') else blob), None

        fake_env = {
            **os.environ,
            'HOME': str(self.home),
            'https_proxy': 'http://127.0.0.1:1',
            'HTTPS_PROXY': 'http://127.0.0.1:1',
            'no_proxy': '127.0.0.1,localhost',
            'NO_PROXY': '127.0.0.1,localhost',
        }
        fake_timer = mock.Mock()
        spawned_bridge = {}
        real_spawn = self.v1._spawn_server

        def spy_spawn():
            st_spawn = real_spawn()
            if st_spawn:
                spawned_bridge.update(st_spawn)
            return st_spawn

        with mock.patch.dict(os.environ, fake_env, clear=True), \
                mock.patch.object(self.v1, 'can_update', return_value=True), \
                mock.patch.object(self.v1, 'update_check_safe'), \
                mock.patch.object(self.v1, 'fetch', side_effect=fake_fetch), \
                mock.patch.object(self.v1, '_spawn_server', side_effect=spy_spawn), \
                mock.patch.object(self.v1.threading, 'Timer', return_value=fake_timer):
            res = self.v1.update_apply()

        self.assertTrue(res['ok'], res)
        bridge_pid = spawned_bridge.get('pid')
        self.assertIsNotNone(bridge_pid, 'ponte não registrou pid no instance.json')
        self._pids_to_kill.append(bridge_pid)
        bridge_url = urllib.parse.urlparse(res['url'])
        bridge_tok = urllib.parse.parse_qs(bridge_url.query)['t'][0]

        code, html = self._http_get(bridge_url.port, f'/?t={bridge_tok}')
        self.assertEqual(code, 200)
        self.assertIn(b'Migrando para a v2', html)
        self.assertIn(bridge_tok.encode(), html)
        self.assertEqual(self._http_get(bridge_url.port, '/icon.svg')[0], 200)

        # Acompanha /api/status real até a ponte restaurar a v1 e subir o servidor real da v1
        st = None
        deadline = time.monotonic() + 20.0
        while time.monotonic() < deadline:
            code, body = self._http_get(bridge_url.port, '/api/status', {'X-Token': bridge_tok})
            self.assertEqual(code, 200)
            st = json.loads(body)
            if st.get('done'):
                break
            time.sleep(0.1)
        self.assertIsNotNone(st)
        self.assertEqual(st['phase'], 'rolledback', st)
        self.assertTrue(st['url'], st)

        # O servidor restaurado da v1 está de pé e respondendo no URL devolvido pela ponte
        v1_inst = json.loads((self.home / '.cache' / 'my-gui' / 'instance.json').read_text())
        self._pids_to_kill.append(v1_inst['pid'])
        self.assertNotEqual(v1_inst['pid'], bridge_pid)
        v1_url = urllib.parse.urlparse(st['url'])
        v1_tok = urllib.parse.parse_qs(v1_url.query)['t'][0]
        self.assertEqual(self._http_get(v1_url.port, '/api/ping', {'X-Token': v1_tok})[0], 200)
        self.assertEqual(self._http_get(v1_url.port, f'/?t={v1_tok}')[0], 200)

        # Arquivos da v1, conexões e estado voltaram intactos
        for name, data in self.originals.items():
            path = (self.bin / 'my') if name == 'bin/my' else (self.share / name)
            self.assertEqual(path.read_bytes(), data, f'{name} não voltou ao original da v1')
        self.assertEqual(json.loads(self.state.read_text()), V1_STATE)
        self.assertEqual((self.home / '.myclirc').read_text(), MYCLIRC)

    def test_handoff_ponta_a_ponta_v1_ponte_v2_fecha_chrome_e_sai_sem_orfaos(self):
        # 1. A v1 instala a ponte e cria o backup real
        self.assertTrue(self.v1_update_to_bridge()['ok'])
        profile = self.home / '.config' / 'my-gui' / 'chrome'
        profile.mkdir(parents=True, exist_ok=True)

        # 2. Simula o Chrome da v1 aberto com um processo filho sem a flag que ignora SIGTERM
        child_code = 'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)'
        parent_code = (
            'import subprocess, sys, time; '
            f'c = subprocess.Popen([sys.executable, "-I", "-c", {child_code!r}]); '
            'print(c.pid, flush=True); time.sleep(60)'
        )
        fake_chrome = subprocess.Popen(
            [sys.executable, '-I', '-c', parent_code, f'--user-data-dir={profile}'],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        )
        self._procs_to_close.append(fake_chrome)
        chrome_child_pid = int(fake_chrome.stdout.readline().strip())
        self._pids_to_kill.append(chrome_child_pid)

        # 3. Prepara o pacote nativo .tar.xz com um binário falso da v2 e sobe bridge/server.py real
        pkg = make_tar_xz([(f'my-gui-v{BRIDGE_VERSION}/my-gui', FAKE_V2)])
        pkg_path = Path(self.tmp.name) / 'native.tar.xz'
        sha_path = Path(self.tmp.name) / 'native.tar.xz.sha256'
        pkg_path.write_bytes(pkg)
        sha_path.write_bytes(sha_line(pkg, f'my-gui-v{BRIDGE_VERSION}-linux-x86_64.tar.xz'))

        runner = Path(self.tmp.name) / 'run_bridge.py'
        runner.write_text(
            'import importlib.util, pathlib\n'
            f'spec = importlib.util.spec_from_file_location("bridge_srv", {str(self.share / "server.py")!r})\n'
            'br = importlib.util.module_from_spec(spec)\n'
            'spec.loader.exec_module(br)\n'
            'br.PROBE_SECONDS = 0.4\n'
            'br.CLOSE_WAIT_SECONDS = 0.25\n'
            'br.CLOSE_KILL_WAIT = 1.5\n'
            'br.LINGER_SECONDS = 0.2\n'
            'br.native_supported = lambda: True\n'
            f'pkg = pathlib.Path({str(pkg_path)!r}).read_bytes()\n'
            f'sha = pathlib.Path({str(sha_path)!r}).read_bytes()\n'
            'br.fetch = lambda url, limit: sha if url.endswith(".sha256") else pkg\n'
            'br.main()\n'
        )
        env = {**os.environ, 'HOME': str(self.home), 'MY_GUI_NO_OPEN': '1'}
        bridge_proc = subprocess.Popen(
            [sys.executable, '-I', str(runner)],
            env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self._procs_to_close.append(bridge_proc)

        # 4. Contrato HTTP da ponte: instance.json, /api/ping, página e /api/status até done
        inst_path = self.home / '.cache' / 'my-gui' / 'instance.json'
        inst = None
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline and bridge_proc.poll() is None:
            if inst_path.exists():
                try:
                    data = json.loads(inst_path.read_text())
                    if data.get('pid') == bridge_proc.pid:
                        if self._http_get(data['port'], '/api/ping', {'X-Token': data['token']})[0] == 200:
                            inst = data
                            break
                except (OSError, ValueError):
                    pass
            time.sleep(0.05)
        self.assertIsNotNone(inst, 'ponte não subiu o servidor HTTP')

        code, html = self._http_get(inst['port'], f"/?t={inst['token']}")
        self.assertEqual(code, 200)
        self.assertIn(b'Migrando para a v2', html)

        st = None
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            try:
                code, body = self._http_get(inst['port'], '/api/status', {'X-Token': inst['token']})
                if code == 200:
                    st = json.loads(body)
                    if st.get('done'):
                        break
            except OSError:
                break
            time.sleep(0.05)
        self.assertIsNotNone(st)
        self.assertEqual(st['phase'], 'done', st)

        # 5. A ponte fecha o Chrome (pai + filho) e o próprio servidor da ponte sai sem ficar órfão
        self.assertEqual(bridge_proc.wait(timeout=5), 0)
        self.assertFalse(inst_path.exists(), 'instance.json da ponte deveria ter sido removido')
        fake_chrome.wait(timeout=3)
        br = load_module('mygui_bridge_e2e_chk', BRIDGE_SERVER)
        child_stat = br._proc_stat(chrome_child_pid)
        self.assertTrue(child_stat is None or child_stat[0] == 'Z', 'filho do Chrome ficou órfão')

        # 6. A v2 foi instalada, está de pé, e estado/conexões/v1 guardada estão intactos
        v2_pid = int(Path(str(self.bin / 'my-gui-v2') + '.pid').read_text().strip())
        self.assertIsNotNone(br._proc_stat(v2_pid), 'v2 deveria continuar rodando após a migração')
        self.assertTrue((self.home / '.config' / 'my-gui' / 'use-v2').exists())
        self.assertTrue((self.home / '.config' / 'my-gui' / 'migrated.json').exists())
        self.assertEqual(json.loads(self.state.read_text()), V1_STATE)
        self.assertEqual(json.loads((self.home / '.config' / 'my-gui' / 'state.v1.json').read_text()), V1_STATE)
        self.assertEqual((self.home / '.myclirc').read_text(), MYCLIRC)
        self.assertTrue((self.home / '.local' / 'share' / 'my-gui-v1' / '.git').is_dir())
        self.assertFalse((self.apps / 'chrome-127.0.0.1__-Default.desktop').exists())
        r = subprocess.run(['bash', str(self.bin / 'my'), '-l'], env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.split(), ['local', 'prod'])


class ReleaseWorkflowTest(unittest.TestCase):
    """release-v2.yml publica os nomes que a v1 e a ponte procuram."""

    def setUp(self):
        self.text = (ROOT / '.github' / 'workflows' / 'release-v2.yml').read_text()
        self.br = load_module('mygui_bridge_wf', BRIDGE_SERVER)

    def test_pacote_nativo_tem_o_nome_que_a_ponte_baixa(self):
        # a ponte pede my-gui-vX-linux-x86_64.tar.xz; o workflow monta com TAG=vX
        self.assertIn('my-gui-${TAG}-linux-x86_64.tar.xz', self.text)
        self.assertEqual(self.br.package_name('2.0.0'), 'my-gui-v2.0.0-linux-x86_64.tar.xz')

    def test_pacote_da_ponte_tem_o_nome_que_a_v1_baixa(self):
        # a v1 baixa .../download/vX/my-gui-X.tar.gz e o .sha256 dele
        self.assertIn('bridge="my-gui-${VER}.tar.gz"', self.text)
        self.assertIn('tools/make-bridge.sh dist "$VER"', self.text)
        self.assertIn('"dist/$bridge.sha256"', self.text)

    def test_e_release_final_e_comeca_como_rascunho(self):
        self.assertNotIn('--prerelease', self.text)
        publisher = (ROOT / "tools" / "publish-staged-release.sh").read_text()
        self.assertIn("--latest", publisher)
        self.assertIn("tools/sign-release.sh", self.text)
        self.assertRegex(self.text, r'draft:\n(?:.*\n){2}\s+default: true')


if __name__ == '__main__':
    unittest.main()
