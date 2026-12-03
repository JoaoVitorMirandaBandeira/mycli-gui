"""A janela abre com um código de uso único, nunca com o token da sessão na linha de comando (#21)."""
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
import unittest

SERVER = Path(__file__).resolve().parent.parent / 'my-gui' / 'server.py'


def get(url):
    try:
        with urllib.request.urlopen(url, timeout=3) as r:
            return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, ''


class WindowCodeTest(unittest.TestCase):
    def setUp(self):
        self.home = tempfile.TemporaryDirectory()
        env = dict(os.environ, HOME=self.home.name, MY_GUI_NO_OPEN='1')
        self.proc = subprocess.Popen([sys.executable, '-I', str(SERVER)], env=env, text=True,
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.url = self.proc.stdout.readline().strip()  # o que iria para o --app= do Chrome
        st_path = Path(self.home.name, '.cache', 'my-gui', 'instance.json')
        for _ in range(50):
            if st_path.exists():
                break
            time.sleep(0.1)
        self.state = json.loads(st_path.read_text())
        self.base = f"http://127.0.0.1:{self.state['port']}/"

    def tearDown(self):
        self.proc.terminate()
        self.proc.wait(5)
        self.proc.stdout.close()
        self.home.cleanup()

    def test_url_da_janela_nao_leva_o_token(self):
        q = urllib.parse.parse_qs(urllib.parse.urlparse(self.url).query)
        self.assertNotIn(self.state['token'], self.url)
        self.assertNotIn('t', q)
        self.assertTrue(q['c'][0])

    def test_codigo_vale_uma_vez_so(self):
        status, html = get(self.url)
        self.assertEqual(status, 200)
        self.assertIn(self.state['token'], html)  # a página recebe o token pelo corpo, não pela URL
        self.assertEqual(get(self.url)[0], 404)

    def test_codigo_ou_token_errado_e_recusado(self):
        self.assertEqual(get(self.base + '?c=inventado')[0], 404)
        self.assertEqual(get(self.base + '?t=errado')[0], 404)
        self.assertEqual(get(self.base)[0], 404)

    def test_token_continua_valendo_dentro_da_janela(self):
        # recarregar a página e a troca de servidor na atualização usam ?t=
        self.assertEqual(get(self.base + '?t=' + urllib.parse.quote(self.state['token']))[0], 200)

    def test_segunda_instancia_pede_um_codigo_novo(self):
        req = urllib.request.Request(self.base + 'api/code', data=b'{}', headers={
            'X-Token': self.state['token'], 'Content-Type': 'application/json'})
        code = json.loads(urllib.request.urlopen(req, timeout=3).read())['code']
        self.assertEqual(get(self.base + '?c=' + code)[0], 200)
        sem_token = urllib.request.Request(self.base + 'api/code', data=b'{}',
                                           headers={'Content-Type': 'application/json'})
        with self.assertRaises(urllib.error.HTTPError) as e:
            urllib.request.urlopen(sem_token, timeout=3)
        self.assertEqual(e.exception.code, 403)


if __name__ == '__main__':
    unittest.main()
