"""Integração com um MySQL/MariaDB de verdade: consulta, plano, edição, inclusão, índices, FKs e cancelamento.

Só roda com MYGUI_TEST_DSN definido, por exemplo:
    MYGUI_TEST_DSN=mysql://root:senha@127.0.0.1:3306/ python3 -m unittest tests.test_integration
Cria e apaga o banco `mygui_it`. Nunca aponte para um servidor com dados que importam.
"""
import importlib.util
import json
import os
import tempfile
import threading
import time
from pathlib import Path
import unittest

DSN = os.environ.get('MYGUI_TEST_DSN')
TEST_DIR = Path(__file__).resolve().parent
DB = 'mygui_it'
ALIAS = 'it'


def load_server():
    spec = importlib.util.spec_from_file_location('my_gui_server_it', TEST_DIR.parent / 'my-gui' / 'server.py')
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


@unittest.skipUnless(DSN, 'defina MYGUI_TEST_DSN para rodar a integração')
class IntegrationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.s = s = load_server()
        cls.tmp = tempfile.TemporaryDirectory()
        s.CFG = os.path.join(cls.tmp.name, '.myclirc')
        with open(s.CFG, 'w') as f:
            f.write(f'[alias_dsn]\n{ALIAS} = {DSN}\n')
        cls.flavor = s.server_flavor(s.pool.get(ALIAS, 'meta').get_server_info())
        cls.sql(f'DROP DATABASE IF EXISTS {DB}', f'CREATE DATABASE {DB}', f'USE {DB}',
                'CREATE TABLE autores (id INT PRIMARY KEY, nome VARCHAR(50) NOT NULL) ENGINE=InnoDB',
                'CREATE TABLE livros (id INT AUTO_INCREMENT PRIMARY KEY, autor_id INT NOT NULL, '
                "titulo VARCHAR(100) NOT NULL, preco DECIMAL(8,2) NULL, status VARCHAR(10) NOT NULL DEFAULT 'novo', "
                'CONSTRAINT fk_livros_autor FOREIGN KEY (autor_id) REFERENCES autores(id) ON DELETE CASCADE) ENGINE=InnoDB',
                "INSERT INTO autores VALUES (1, 'Ana'), (2, 'Bruno')",
                "INSERT INTO livros (autor_id, titulo, preco) VALUES (1, 'A', 10.50), (1, 'B', NULL), (2, 'C', 7)")

    @classmethod
    def tearDownClass(cls):
        try:
            cls.sql(f'DROP DATABASE IF EXISTS {DB}')
        finally:
            cls.s.pool.drop(ALIAS)
            cls.tmp.cleanup()

    @classmethod
    def sql(cls, *statements):
        r = cls.s.run_query(ALIAS, None, ';\n'.join(statements), 1000)
        if r['error']:
            raise AssertionError(r['error'])
        return r['results']

    def query(self, sql, **kw):
        r = self.s.run_query(ALIAS, DB, sql, kw.pop('limit', 1000), **kw)
        self.assertIsNone(r['error'], r['error'])
        return r['results']

    # ---------------------------------------------------------------- consultas
    def test_varias_instrucoes_e_tipos(self):
        a, b = self.query("SELECT 1 AS um, NULL AS n, 2.50 AS d, 'ç' AS t; SELECT COUNT(*) FROM livros")
        self.assertEqual(a['columns'], ['um', 'n', 'd', 't'])
        self.assertEqual(a['rows'], [[1, None, '2.50', 'ç']])
        self.assertEqual(b['rows'], [[3]])

    def test_limite_corta_o_resultado(self):
        r, = self.query('SELECT * FROM livros', limit=2)
        self.assertTrue(r['truncated'])
        self.assertEqual(len(r['rows']), 2)
        # a conexão descartada pelo corte é refeita na próxima consulta
        self.assertEqual(self.query('SELECT 1')[0]['rows'], [[1]])

    def test_erro_do_servidor(self):
        r = self.s.run_query(ALIAS, DB, 'SELECT nao_existe FROM livros', 100)
        self.assertIn('1054', r['error'])

    def test_delimiter_cria_e_chama_procedure(self):
        self.query('DROP PROCEDURE IF EXISTS conta_livros;\n'
                   'DELIMITER $$\n'
                   'CREATE PROCEDURE conta_livros(IN a INT)\nBEGIN\n'
                   '  DECLARE n INT;\n  SELECT COUNT(*) INTO n FROM livros WHERE autor_id = a;\n  SELECT n;\nEND$$\n'
                   'DELIMITER ;')
        self.assertEqual(self.query('CALL conta_livros(1)')[0]['rows'], [[2]])

    def test_use_muda_o_banco_da_sessao(self):
        r = self.s.run_query(ALIAS, 'mysql', f'USE {DB}; SELECT DATABASE()', 10)
        self.assertEqual(r['results'][-1]['rows'], [[DB]])
        self.assertEqual(r['db'], DB)

    def test_cancelar_consulta(self):
        out = {}
        t = threading.Thread(target=lambda: out.update(
            self.s.run_query(ALIAS, DB, 'SELECT SLEEP(20)', 10, qid='q-cancel')))
        t.start()
        deadline = time.time() + 5
        while self.s.running.get((ALIAS, ''), (None,))[0] != 'q-cancel' and time.time() < deadline:
            time.sleep(0.05)
        t0 = time.time()
        self.s.cancel_query(ALIAS, 'q-cancel')
        t.join(10)
        self.assertFalse(t.is_alive())
        self.assertLess(time.time() - t0, 5)
        self.assertEqual(out['error'], 'Consulta cancelada.')

    # ------------------------------------------------------ sessão por aba (#24)
    def test_aba_lenta_nao_bloqueia_outra_aba(self):
        t = threading.Thread(target=lambda: self.query('SELECT SLEEP(3)', sid='aba-a'))
        t.start()
        time.sleep(0.5)  # a aba A já está no SLEEP
        t0 = time.time()
        self.query('SELECT 1', sid='aba-b')
        self.assertLess(time.time() - t0, 2, 'a aba B esperou a aba A (sessão compartilhada)')
        t.join(10)
        self.assertFalse(t.is_alive())

    def test_transacao_aberta_nao_aparece_na_outra_aba(self):
        self.query('BEGIN', sid='aba-a')
        try:
            self.query("INSERT INTO autores VALUES (99, 'Temp')", sid='aba-a')
            seen_b, = self.query('SELECT COUNT(*) FROM autores WHERE id = 99', sid='aba-b')
            self.assertEqual(seen_b['rows'], [[0]])
            seen_a, = self.query('SELECT COUNT(*) FROM autores WHERE id = 99', sid='aba-a')
            self.assertEqual(seen_a['rows'], [[1]])
        finally:
            self.query('ROLLBACK', sid='aba-a')
        self.s.pool.close_session('aba-a')
        self.s.pool.close_session('aba-b')

    # ------------------------------------------------------------------- plano
    def test_explain_nao_executa_e_devolve_json(self):
        r = self.s.explain_query(ALIAS, DB, 'SELECT * FROM livros l JOIN autores a ON a.id = l.autor_id WHERE l.preco > 5')
        plan = json.loads(r['plan'])
        self.assertIn('query_block', plan)
        self.assertTrue(r['tabular']['rows'])
        self.assertEqual(r['server']['flavor'], self.flavor[0])
        self.s.explain_query(ALIAS, DB, 'DELETE FROM livros WHERE id = 999')
        self.assertEqual(self.query('SELECT COUNT(*) FROM livros')[0]['rows'], [[3]])

    def test_medir_de_verdade(self):
        r = self.s.measure_query(ALIAS, DB, 'SELECT COUNT(*) FROM livros')
        self.assertGreaterEqual(r['ms'], 0)
        with self.assertRaises(self.s.ApiError):
            self.s.measure_query(ALIAS, DB, 'DELETE FROM livros')

    # ------------------------------------------------------- edição e inclusão
    def test_editar_celula_e_recusar_versao_antiga(self):
        r, = self.query("SELECT * FROM livros WHERE titulo = 'A'")
        self.assertIn('edit', r, r.get('edit_reason'))
        e, cols = r['edit'], r['columns']
        titulo = str(cols.index('titulo'))
        self.assertIn(cols.index('titulo'), e['columns'])
        change = dict(key=[r['rows'][0][cols.index('id')]], values={titulo: 'A2'}, version=e['versions'][0])
        preview = self.s.table_updates(ALIAS, DB, 'livros', [change], preview=True, expected_columns=cols)
        self.assertIn('UPDATE', preview['sql'])
        self.assertEqual(self.query("SELECT COUNT(*) FROM livros WHERE titulo = 'A2'")[0]['rows'], [[0]])
        saved = self.s.table_updates(ALIAS, DB, 'livros', [change])
        self.assertEqual(saved['saved'][0]['row'][cols.index('titulo')], 'A2')
        with self.assertRaisesRegex(self.s.ApiError, 'mudou'):
            self.s.table_updates(ALIAS, DB, 'livros', [dict(change, values={titulo: 'A3'})])
        self.query("UPDATE livros SET titulo = 'A' WHERE titulo = 'A2'")

    def test_tabela_sem_chave_primaria_nao_edita(self):
        self.query('CREATE TABLE IF NOT EXISTS sem_pk (x INT) ENGINE=InnoDB; INSERT INTO sem_pk VALUES (1)')
        r, = self.query('SELECT * FROM sem_pk')
        self.assertNotIn('edit', r)
        self.assertTrue(r.get('edit_reason'))

    def test_incluir_linha_com_default_e_null(self):
        fields = {f['name']: f for f in self.s.insert_columns(
            lambda q, p: self.s.simple(ALIAS, None, q, p), DB, 'livros')}
        self.assertFalse(fields['id']['required'])
        self.assertTrue(fields['titulo']['required'])
        self.assertTrue(fields['preco']['nullable'])
        self.s.table_insert(ALIAS, DB, 'livros', {'autor_id': '2', 'titulo': 'D', 'preco': None})
        self.assertEqual(self.query("SELECT preco, status FROM livros WHERE titulo = 'D'")[0]['rows'], [[None, 'novo']])
        with self.assertRaisesRegex(self.s.ApiError, 'titulo'):
            self.s.table_insert(ALIAS, DB, 'livros', {'autor_id': '2'})
        self.query("DELETE FROM livros WHERE titulo = 'D'")

    # ------------------------------------------------------ índices e metadados
    def test_criar_indice_e_ver_no_show_index(self):
        self.s.create_index(ALIAS, DB, 'livros', 'ix_titulo_preco', ['titulo', 'preco'], False)
        rows = self.query('SHOW INDEX FROM `livros`')[0]['rows']
        self.assertIn('ix_titulo_preco', {r[2] for r in rows})

    def test_chaves_estrangeiras(self):
        fks = self.s.foreign_keys(ALIAS, DB, ['livros', 'autores'])
        self.assertEqual(fks['autores'], [])
        fk, = fks['livros']
        self.assertEqual((fk['name'], fk['cols'], fk['rtable'], fk['rcols'], fk['on_delete']),
                         ('fk_livros_autor', ['autor_id'], 'autores', ['id'], 'CASCADE'))

    def test_bancos_tabelas_e_colunas_pela_api(self):
        self.assertIn(DB, self.s.api('/api/databases', dict(alias=ALIAS))['databases'])
        tables = {t for t, _ in self.s.api('/api/tables', dict(alias=ALIAS, db=DB))['tables']}
        self.assertTrue({'autores', 'livros'} <= tables)
        cols = self.s.api('/api/columns', dict(alias=ALIAS, db=DB, tables=['autores']))['columns']
        self.assertEqual([c[0] for c in cols['autores']], ['id', 'nome'])


if __name__ == '__main__':
    unittest.main()
