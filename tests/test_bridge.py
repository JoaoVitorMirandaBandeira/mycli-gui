"""Versão ponte (#47): o clique da v1, o migrador e a volta para a v1 se a v2 não abrir."""
import copy
import http.client
import io
import json
import os
import signal
import stat
import subprocess
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

from bridge_support import (BRIDGE_SERVER, BRIDGE_VERSION, MYCLIRC, ROOT, V1_STATE, FakeV1Home, load_module,
                            make_tar_xz, sha_line)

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
        bad = ('0' * 64 + '  x\n').encode()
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
        self.assertIn('--latest', self.text)
        self.assertRegex(self.text, r'draft:\n(?:.*\n){2}\s+default: true')


if __name__ == '__main__':
    unittest.main()
