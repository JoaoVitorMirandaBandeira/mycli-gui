# Especificação da v1 em fixtures

Estes arquivos descrevem o que a v1 faz hoje, em JSON independente de linguagem. A v1 roda todos eles no CI (`tests/spec.test.cjs` para o front, `tests/test_spec.py` para o servidor). A v2 roda os mesmos arquivos: se os dois passam, os dois se comportam igual (#27, #46).

As fixtures são a fonte da verdade. Mudou o comportamento de propósito? Atualize a fixture no mesmo PR e diga por quê. Algumas esquisitices estão registradas de propósito (lista no fim); corrigi-las é decisão separada.

## Convenções

- **Cursor**: `‸` (U+2038) marca a posição do cursor em `doc`. Cada `doc` tem exatamente um. As posições são contadas depois de tirar o marcador.
- **Documentos grandes**: `doc` pode ser um texto ou uma lista `[[trecho, repetições], …]`, concatenada na ordem.
- **Erros**: `error` traz a mensagem exata mostrada ao usuário. Em `sql-statements.json`, `error` é uma expressão regular.
- **Números**: valores não inteiros do plano são arredondados para 6 algarismos significativos (`Number(x.toPrecision(6))`).
- **Nós do plano**: numerados na ordem de visita em pré-ordem (raiz = 0, depois cada filho e seus descendentes, na ordem). Diagnósticos apontam o nó por esse número.
- **Textos**: títulos, explicações e SQL sugerido fazem parte da paridade e são comparados como estão.

## Arquivos

| Arquivo | Regra da v1 | Onde está na v1 |
|---|---|---|
| `sql-statements.json` | divide o script em instruções (`DELIMITER`, rotinas, comentários executáveis) | `sqlStatements` no `index.html` e `split_sql` no `server.py` |
| `sql-command.json` | o comando sem comentários e com textos trocados por `?` | `sqlCommand` e `sql_command` |
| `statement-at.json` | qual consulta roda com o cursor parado | `statementAt` |
| `fold.json` | o que cada seta de recolher esconde, e o limite de 300 mil caracteres | `foldAt`, `MAX_AUTO_SQL` |
| `danger.json` | qual instrução pede confirmação antes de rodar | `danger` |
| `editable-select.json` | qual `SELECT` pode virar edição na grade | `select_target` e `select_source` no `server.py` |
| `format.json` | o formatador (Ctrl+Shift+F) | `SqlFormat` |
| `plan-core.json` | leitura do `EXPLAIN FORMAT=JSON`, cores, números e diagnósticos | `PlanCore` |
| `plan-rewrite.json` | reescritas sugeridas e conselhos do plano | `PlanRewrite` |
| `autocomplete.json` | sugestões do editor, dado o SQL, o cursor e o schema | `acCandidates` |
| `plans/*.json` | planos reais (MySQL 8.4) e do MariaDB usados pelas fixtures do plano | — |

### sql-statements.json
Lista de `{name, sql, statements}` ou `{name, sql, error}`. `statements` é o texto de cada instrução, sem o delimitador e sem espaço no fim.

### sql-command.json
Lista de `{name, sql, command}`. Comentário comum vira um espaço; texto entre aspas ou crases vira `?`; comentário executável (`/*!…*/`, `/*M!…*/`) vira o próprio conteúdo, cercado de espaços. O resultado sai sem espaço nas pontas.

### statement-at.json
`{cursor, cases: [{name, doc, statement, delimiter} | {name, doc, error}]}`. `statement` é o trecho que roda, do início da instrução até o fim do delimitador (inclusive), ou `null` quando não há consulta. A regra: se o cursor está numa linha vazia ou de comentário, vale a instrução anterior; antes de todas, a primeira.

### fold.json
`{limit, cases: [{name, doc, folds: [{line, hidden}]}]}`. `line` é a linha (a partir de 1) que tem a seta; `hidden` é o texto escondido, do fim dessa linha até o fim da instrução. Linhas que não aparecem não têm seta. Acima de `limit` caracteres não há seta nenhuma, e o autocomplete também desliga.

### danger.json
Lista de `{name, sql, danger}` ou `{name, sql, error}`. `danger` é a primeira instrução que pede confirmação (`DROP`, `TRUNCATE`, `UPDATE`/`DELETE` sem `WHERE`), sem o delimitador; `null` quando nenhuma pede.

### editable-select.json
- `target`: `{name, sql, target}`. `target` é `[tabela, é_select_estrela]`, com a tabela como escrita na consulta (crases inclusive, `banco.tabela` quando houver), ou `null`. A edição de células exige `é_select_estrela`; a inclusão de linhas, não.
- `source`: `{name, fields, source}`. `fields` são os metadados das colunas do resultado (`db`, `org_table`, `name`, `org_name`, como o protocolo do MySQL devolve). `source` é `[banco, tabela]` quando todas as colunas vêm da mesma tabela, sem renomear, ou `null`.

Depois disso o servidor ainda confere no banco (`SHOW CREATE TABLE`, InnoDB, chave primária, transação aberta, `LIMIT`); essa parte é coberta pelos testes de integração.

### format.json
Lista de `{name, input, output}`. Além da saída exata, valem para todo caso: formatar a saída de novo não muda nada, e textos, identificadores, números e comentários saem iguais. Um caso com `"idempotent": false` ou `"keeps_tokens": false` fica fora da propriedade correspondente (hoje nenhum).

### plan-core.json
- `access`: para cada `access_type`, a cor (`blue`, `green`, `yellow`, `orange`, `red`; desconhecido = `gray`) e os nomes.
- `heat`: `[parte_do_custo, cor]` no modo "cor por % do custo".
- `num`, `fmtN`, `pctS`, `cleanCond`: `[entrada, saída]` das funções de número e texto.
- `cases`: `{name, plan, alias?}` com `plan` sendo o nome de um arquivo em `plans/` ou o JSON do `EXPLAIN`. `alias` liga o alias à tabela real (`{"c": {"table": "candidatos"}}`), como o app faz pelo SQL. Resultado esperado: `total` (soma dos custos das tabelas, com subquery dependente multiplicada pelas execuções), `nodes` e `insights`, ou `error`.
  - nó: `depth`, `kind` (`block`, `op`, `nl` = sequência de JOIN, `table`, `msg`), `title`, para tabelas `access`, `key` e `color`, `flags`, `est` (`rows`, `scan`, `filtered`, `cost`, `read`, `eval`, `prefix`, `data`, só os presentes), `pct` (parte do custo total), `mult` (execuções), e quando houver `joins`, `cond`, `detail`, `frame`, `sub`, `dependent`, `derived`.
  - diagnóstico: `sev` (`hi`, `md`, `lo`, `inf`, nessa ordem; empate pela maior `pct`), `node`, `t`, `p` e `fix` (`sql`, `why`) quando há correção.
- O layout do diagrama não está nas fixtures: a v2 desenha com o próprio toolkit. A v1 testa só que os nós não se sobrepõem (`tests/plan-layout.test.cjs`).

### plan-rewrite.json
- `rewrites`: `{name, sql, plan, alias?, notes?, server?, expect}`. `notes` são as linhas do `SHOW WARNINGS` (`[nível, código, mensagem]`); `server` é `{flavor, version}`. `expect` é a lista de reescritas na ordem em que o app mostra: `id` (`corr`, `sarg`, `conv`, `order:…`), `title`, `sql`, `why`, `caveat` e, nas ordens de JOIN, `kind: "hint"` e `expect` (a ordem esperada das tabelas, conferida pelo app no plano novo).
- `advice`: `{name, sql, plan, alias?, expect}`, no formato dos diagnósticos.

### autocomplete.json
`{cursor, schema, cases: [{name, doc, force, expect}]}`. `schema` é o que o app já carregou: banco atual (`db`), bancos (`dbs`), tabelas por banco (`[nome, tipo]`) e colunas por banco e tabela (`[nome, tipo, chave]`). `force` é o Ctrl+Espaço. `expect` é `null` quando a lista não abre, ou `{prefix, items}` com `items` = `[tipo, rótulo, detalhe]` na ordem mostrada (no máximo 14). Tipos: `col`, `table`, `db`, `kw`, `fn`. A lista vazia também não abre.

## Esquisitices da v1 (para decidir depois)

Registradas como a v1 faz hoje. Nenhuma foi corrigida aqui, porque a v1 está congelada.

**Editor**
1. A seta de recolher fica na linha onde a instrução começa. Em `SELECT 1; SELECT a⏎FROM t;`, a seta da linha 1 recolhe a segunda instrução (`fold.json`, "segunda instrução que começa na mesma linha").
2. Autocomplete: depois de `alias.` o detalhe da coluna é `int · PK`; nas sugestões soltas é `users · int`, sem o `PK`.
3. Autocomplete: um número (`SELECT 1‸`) devolve lista vazia em vez de não abrir. Na tela dá no mesmo.

**Confirmação de comando perigoso**

4. `WITH … DELETE`/`WITH … UPDATE` sem `WHERE` não pede confirmação.
5. Um `WHERE` só dentro de subquery (`UPDATE t SET a = (SELECT … WHERE …)`) conta como `WHERE` e não pede confirmação.
6. `ALTER TABLE … DROP COLUMN` não pede confirmação.

**Formatador**

7. Comandos que não são consulta (`CREATE TABLE`, `CALL`, `SHOW`, `USE`) ficam com caixa misturada: só as palavras da lista do formatador sobem (`create table t (id int primary KEY, nome varchar(80) NOT NULL)`).
8. `UPDATE … JOIN … SET`: o `SET` fica na linha do `JOIN`.
9. Comentário com `#` no fim da linha seguido de `,` na linha de baixo deixa a vírgula sozinha numa linha.
10. Comentário de bloco numa linha própria gruda no item seguinte (`/* explicação */ b`).
11. `AND` e `OR` ficam no mesmo recuo, sem mostrar a precedência (`a = 1 OR b = 2 AND c = 3`).

**Plano de execução**

12. Varredura completa numa tabela derivada sugere `CREATE INDEX … ON t`, e `t` é a derivada, onde não dá para criar índice (`mysql84-derived`).
13. No MariaDB, `JOIN sem índice em cursos` sugere índice em `cursos (id)`, que costuma ser a chave primária (`mariadb-bnl`). As sugestões não consultam os índices que já existem.
14. Num `UNION`, o bloco de fora e o primeiro `SELECT` aparecem os dois como `query_block #1` (o de fora não tem `select_id`).
15. `access_type` que a v1 não conhece (ex.: `hash_ALL` do MariaDB) fica cinza e não gera o diagnóstico de varredura completa.
16. Sem a versão do servidor, as ordens alternativas de `JOIN_ORDER` são sugeridas mesmo assim (no app a versão sempre vem; só importa para quem chamar a regra sem ela).

**Servidor (SELECT editável)**

17. `SELECT * FROM t WHERE id IN (SELECT …)` é aceito como editável. Os metadados das colunas ainda garantem que tudo vem de `t`.
18. `SELECT t.* FROM t` e `SELECT DISTINCT * FROM t` não são editáveis.
19. `select_target` devolve o nome com crases (`` `minha tabela` ``) e `select_source` devolve o nome puro: dois formatos para a mesma tabela.
20. Um comentário dentro de comentário executável (`/*!50000 SELECT 'a' /* c */ */`) deixa um ` */` sobrando no comando. O MySQL também recusa esse SQL.
