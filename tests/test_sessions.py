"""Sessão por aba (#24): abas do mesmo alias não dividem conexão, lock, transação nem cancelamento.

Não precisa de servidor: as conexões são falsas e o SLEEP de uma aba fica preso num Event.
    python3 -m unittest tests.test_sessions -v
"""
import importlib.util
import threading
import time
import unittest
from pathlib import Path

from pymysql.constants import SERVER_STATUS

TEST_DIR = Path(__file__).resolve().parent
ALIAS = 'demo'


def load_server():
    spec = importlib.util.spec_from_file_location('my_gui_server_sessions', TEST_DIR.parent / 'my-gui' / 'server.py')
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class FakeCursor:
    def __init__(self, conn):
        self.conn = conn
        self.description = None
        self.rowcount = 0
        self._rows = []

    def execute(self, sql, params=None):
        c = self.conn
        head = sql.strip().upper()
        if head.startswith('KILL QUERY'):
            c.world.kills.append(int(head.split()[-1]))
            self._set([[1]], ['1'])
            return
        if head.startswith('SELECT SLEEP'):
            c.world.started.set()
            c.world.release.wait(5)
            self._set([[1]], ['SLEEP(1)'])
            return
        if head.startswith('BEGIN'):
            c.server_status |= SERVER_STATUS.SERVER_STATUS_IN_TRANS
            self.rowcount = 0
            return
        if head.startswith('COMMIT') or head.startswith('ROLLBACK'):
            c.server_status &= ~SERVER_STATUS.SERVER_STATUS_IN_TRANS
            return
        if head.startswith('USE '):
            c.db = sql.strip().split()[1].strip('`')
            return
        if head.startswith('SELECT'):
            self._set([[1]], ['1'])
            return
        self.rowcount = 1  # UPDATE, INSERT...

    def _set(self, rows, cols):
        self.description = [(c, None, None, None, None, None, None) for c in cols]
        self._rows = rows

    def fetchmany(self, n):
        return self._rows[:n]

    def fetchall(self):
        return self._rows

    def close(self):
        pass


class FakeConn:
    _ids = iter(range(100, 10_000))

    def __init__(self, world):
        self.world = world
        self.id = next(FakeConn._ids)
        self.db = None
        self.server_status = 0
        self.closed = False
        world.conns.append(self)

    def cursor(self, *_):
        return FakeCursor(self)

    def thread_id(self):
        return self.id

    def select_db(self, db):
        self.db = db

    def get_server_info(self):
        return '8.0.36-fake'

    def ping(self, reconnect=False):
        return None

    def _force_close(self):
        self.closed = True

    def close(self):
        self.closed = True


class World:
    def __init__(self):
        self.conns, self.kills = [], []
        self.started, self.release = threading.Event(), threading.Event()


class SessionTest(unittest.TestCase):
    def setUp(self):
        self.s = load_server()
        self.world = World()
        self.s.pool.connect = lambda alias, read_timeout=900: FakeConn(self.world)
        self.addCleanup(self.world.release.set)

    def run_sql(self, sid, sql, qid=None, db=None):
        return self.s.run_query(ALIAS, db, sql, 100, qid=qid, sid=sid)

    def test_select_lento_em_uma_aba_nao_bloqueia_outra(self):
        a = threading.Thread(target=self.run_sql, args=('abaA', 'SELECT SLEEP(30)', 'qa'))
        a.start()
        self.assertTrue(self.world.started.wait(3), 'SLEEP da aba A não começou')

        out = {}
        b = threading.Thread(target=lambda: out.update(r=self.run_sql('abaB', 'SELECT 1', 'qb')))
        b.start()
        b.join(3)
        self.assertFalse(b.is_alive(), 'aba B ficou presa esperando a aba A (lock compartilhado)')
        self.assertEqual(out['r']['error'], None)
        self.assertEqual(out['r']['results'][0]['rows'], [[1]])

        self.world.release.set()
        a.join(3)
        self.assertFalse(a.is_alive())

    def test_transacao_de_uma_aba_nao_aparece_na_outra(self):
        self.run_sql('abaA', 'BEGIN')
        self.run_sql('abaA', 'UPDATE t SET x = 1')
        ca = self.s.pool.conns[(ALIAS, 'main', 'abaA')]
        self.assertTrue(ca.server_status & SERVER_STATUS.SERVER_STATUS_IN_TRANS)

        self.run_sql('abaB', 'SELECT 1')
        cb = self.s.pool.conns[(ALIAS, 'main', 'abaB')]
        self.assertIsNot(ca, cb)
        self.assertFalse(cb.server_status & SERVER_STATUS.SERVER_STATUS_IN_TRANS)

    def test_use_so_muda_o_banco_da_propria_aba(self):
        self.run_sql('abaA', 'USE loja')
        self.run_sql('abaB', 'SELECT 1')
        self.assertEqual(self.s.pool.conns[(ALIAS, 'main', 'abaA')].db, 'loja')
        self.assertIsNone(self.s.pool.conns[(ALIAS, 'main', 'abaB')].db)

    def test_sem_sid_usa_a_sessao_compartilhada(self):
        self.run_sql('', 'SELECT 1')
        self.assertIn((ALIAS, 'main', ''), self.s.pool.conns)

    def test_cancelamento_mira_so_a_sessao_da_consulta(self):
        a = threading.Thread(target=self.run_sql, args=('abaA', 'SELECT SLEEP(30)', 'qa'))
        a.start()
        self.assertTrue(self.world.started.wait(3))
        thread_a = self.s.running[(ALIAS, 'abaA')][1]

        self.s.cancel_query(ALIAS, 'qa', 'abaB')  # outra aba não cancela a consulta de A
        self.assertEqual(self.world.kills, [])

        self.s.cancel_query(ALIAS, 'qa', 'abaA')
        self.assertEqual(self.world.kills, [thread_a])
        self.world.release.set()
        a.join(3)

    def test_fechar_a_aba_fecha_so_as_conexoes_dela(self):
        self.run_sql('abaA', 'SELECT 1')
        self.run_sql('abaB', 'SELECT 1')
        self.s.pool.close_session('abaA')
        self.assertNotIn((ALIAS, 'main', 'abaA'), self.s.pool.conns)
        self.assertIn((ALIAS, 'main', 'abaB'), self.s.pool.conns)

    def test_reap_fecha_sessao_ociosa_mas_nao_com_transacao_aberta(self):
        self.run_sql('ociosa', 'SELECT 1')
        self.run_sql('transacao', 'BEGIN')
        self.run_sql('', 'SELECT 1')  # sessão compartilhada do alias
        later = time.time() + self.s.Pool.SESSION_IDLE + 1
        self.s.pool.reap(now=later)

        self.assertNotIn((ALIAS, 'main', 'ociosa'), self.s.pool.conns)
        self.assertIn((ALIAS, 'main', 'transacao'), self.s.pool.conns)  # não derruba trabalho não gravado
        self.assertIn((ALIAS, 'main', ''), self.s.pool.conns)  # sessão compartilhada não é de aba

    def test_reap_pula_sessao_com_consulta_em_andamento(self):
        a = threading.Thread(target=self.run_sql, args=('abaA', 'SELECT SLEEP(30)', 'qa'))
        a.start()
        self.assertTrue(self.world.started.wait(3))
        self.s.pool.reap(now=time.time() + self.s.Pool.SESSION_IDLE + 1)
        self.assertIn((ALIAS, 'main', 'abaA'), self.s.pool.conns)
        self.world.release.set()
        a.join(3)


if __name__ == '__main__':
    unittest.main()
