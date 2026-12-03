# Plano de execução visual (Visual Explain)

Disponível a partir da versão **1.5.0**. Resolve a issue [#11](https://github.com/JoaoVitorMirandaBandeira/mycli-gui/issues/11): ver o plano de uma consulta de forma visual, como no MySQL Workbench, e ir além dele com diagnósticos e sugestões de otimização.

## Como usar

| Ação | Atalho |
|---|---|
| Ver o plano da seleção ou da consulta sob o cursor | **Ctrl+E** |
| Formatar a seleção ou a consulta sob o cursor | **Ctrl+Shift+F** |
| Ajustar o diagrama à tela | **F** (com o diagrama focado) |
| Zoom / mover | roda do mouse / arrastar |

O Ctrl+E usa `EXPLAIN FORMAT=JSON`, que **não executa** a consulta. Por isso funciona também com `UPDATE`, `DELETE` e `INSERT … SELECT`. Se a consulta já começar com `EXPLAIN`, o app ignora esse prefixo. `EXPLAIN ANALYZE` não é aceito ali, porque executaria a consulta.

## O diagrama

O plano é lido **de baixo para cima**, como no Workbench. As tabelas ficam embaixo e o resultado no topo.

- **Tabelas:** são caixas com uma faixa colorida pelo tipo de acesso. Cada caixa mostra o nome real e o apelido, o índice usado (com as colunas da chave), as linhas lidas, o custo e a parte do custo total. A barra no rodapé da caixa mostra essa parte do custo.
- **JOINs:** cada JOIN é um losango (⋈ para nested loop, # para hash join). A primeira tabela entra pela esquerda e cada tabela seguinte entra por baixo do seu losango.
- **Operações:** `ORDER BY`, `GROUP BY`, `DISTINCT`, `WINDOW` e `UNION` aparecem como cápsulas. A borda fica amarela, laranja ou vermelha conforme a operação usa *filesort* ou tabela temporária.
- **Derivadas e subqueries:** ficam em molduras tracejadas. A subquery dependente mostra quantas vezes executa.
- **Setas:** a espessura acompanha o número de linhas. Ficam vermelhas quando saem de um nó com 25% ou mais do custo.

| Cor | Tipo de acesso | Significado |
|---|---|---|
| Azul | `system`, `const` | uma linha só |
| Verde | `eq_ref`, `ref`, `ref_or_null`, `index_merge` | busca por chave |
| Amarelo | `fulltext` | índice FULLTEXT |
| Laranja | `range`, `unique_subquery`, `index_subquery` | faixa de índice |
| Vermelho | `index`, `ALL` | varredura completa (do índice ou da tabela) |

Em **cor**, troque "tipo de acesso" por "**% do custo**" para ver os pontos quentes. O botão **⤓** salva o diagrama em SVG.

## Painel e outras visões

- **Clique num nó** para abrir os detalhes:
  - índice usado e índices possíveis;
  - linhas lidas e que seguem adiante, e o `filtered`;
  - custo de leitura e de avaliação, e a parte do total;
  - a condição aplicada e as colunas usadas;
  - o JSON bruto do nó.
- **Duplo clique num nó** seleciona a tabela no editor.
- **Sem nó selecionado**, o painel mostra **como o MySQL interpretou a consulta**, que vem do `SHOW WARNINGS` logo após o EXPLAIN, formatada e com cores. Não é uma versão otimizada: é a mesma consulta depois das transformações internas, e gera o mesmo plano.
- **Árvore:** os nós em tabela, com barras de custo.
- **Tabela:** o `EXPLAIN` tradicional, o mesmo do terminal.
- **JSON:** a saída bruta do `EXPLAIN FORMAT=JSON`.

## Diagnósticos

A faixa acima do diagrama lista os problemas, do mais grave para o mais leve. Ela abre recolhida, só com os títulos, e o botão **▾ detalhes** expande todos. Clicar num cartão leva ao nó no diagrama.

| Diagnóstico | Quando aparece | O que sugere |
|---|---|---|
| Varredura completa | `ALL` em tabela com 1.000 linhas ou mais | `CREATE INDEX`. Igualdades do WHERE vêm primeiro e depois uma faixa; em tabela interna do JOIN ou em subquery dependente, a coluna de junção vem antes. Com até 5 colunas, o índice inclui as colunas usadas e vira índice de cobertura |
| Índice inteiro percorrido | `index` com 10 mil entradas ou mais | — |
| Lê muito e aproveita pouco | `filtered` de 15% ou menos em 10 mil linhas ou mais | `CREATE INDEX` |
| JOIN sem índice | hash join / join buffer | índice na coluna de junção |
| **Estimativa chutada** | `filtered` igual a um valor padrão do MySQL (10% para igualdade, 33,33% para desigualdade, 11,11% para BETWEEN/LIKE, ou produtos deles), sinal de que a coluna não tem índice nem histograma | `ANALYZE TABLE … UPDATE HISTOGRAM ON …` |
| Subquery dependente | subquery correlacionada | reescrever como JOIN (ver Sugestões) |
| Filesort / tabela temporária | `ORDER BY` / `GROUP BY` sem índice | — |
| Índice para `ORDER BY … LIMIT` | tabela única, filesort e LIMIT | índice com as colunas de igualdade do WHERE seguidas das do ORDER BY |
| OFFSET grande | `LIMIT a, b` ou `OFFSET a` com a ≥ 10 mil | paginação por chave (`WHERE col > :ultimo_valor`) |
| LIKE começando com % | `LIKE '%…'` | índice FULLTEXT com `MATCH … AGAINST` |

O custo de uma subquery dependente entra **multiplicado** pelo número estimado de execuções.

## Sugestões

A aba **Sugestões** mostra a consulta atual ao lado da versão nova, com os botões **Abrir em nova aba com o plano**, **Copiar** e **⏱ Medir de verdade**.

### Reescritas

Cada regra só reescreve quando o padrão é inequívoco e a consulta nova devolve o mesmo resultado. Se algo for ambíguo (OR, duas correlações, LIMIT, JOIN ou UNION dentro da subquery…), a regra não sugere nada.

| Regra | De | Para | Equivalência |
|---|---|---|---|
| Subquery correlacionada com agregação | `x > (SELECT AVG(c.v) FROM t c WHERE c.k = o.k)` | `LEFT JOIN (SELECT c.k AS k, AVG(c.v) AS v FROM t c GROUP BY c.k) sq1 ON sq1.k = o.k` e `x > sq1.v` | exata: o GROUP BY dá uma linha por chave e o LEFT JOIN devolve NULL onde a subquery devolveria NULL. Para COUNT, que devolve 0, entra `COALESCE(sq1.v, 0)` |
| Função sobre a coluna | `DATE(col) = 'AAAA-MM-DD'`, `DATE(col) BETWEEN …`, `YEAR(col) = AAAA` | faixa sobre a coluna | para colunas DATE, DATETIME e TIMESTAMP |
| Texto comparado com número | `cpf = 123` (o servidor emite o aviso 1739) | `cpf = '123'` | ⚠ como número, `'0123'` e `'123'` são iguais; como texto, não |

Cada reescrita é conferida com `EXPLAIN`, que não executa nada. Ela só ganha o cartão verde ✓ se o custo estimado cair pelo menos 5%.

### Ordem do JOIN

O MySQL escolhe a ordem de menor **custo estimado**. Quando a estimativa erra, por exemplo com um filtro sem índice nem histograma ou com dados desbalanceados, outra ordem pode ser bem mais rápida.

Para JOINs no MySQL 8.0 ou mais novo, o app gera alternativas. Cada tabela com filtro próprio vai para a frente, forçada com o hint `/*+ JOIN_ORDER(...) */`. Uma alternativa só aparece se o EXPLAIN confirmar que o servidor aplicou a ordem.

Essas alternativas **nunca ganham no EXPLAIN**, porque o otimizador já preferiu a ordem dele. Só a medição real decide. O melhor conserto costuma ser o histograma sugerido no diagnóstico "Estimativa chutada". Com ele, o MySQL acerta a ordem sozinho, sem hint no código.

### Medir de verdade

**⏱ Medir de verdade** compara uma alternativa com a consulta atual; **⏱ Medir todas de verdade** compara todas de uma vez. As duas rodam as consultas com `EXPLAIN ANALYZE` e mostram o tempo real.

- **Executa a consulta**, mas não traz as linhas.
- Só para `SELECT`/`WITH`/`TABLE`, e sempre depois de confirmar.
- Quando a consulta leva menos de 2 segundos, roda duas vezes e fica com o menor tempo, para tirar o efeito do cache frio.
- Pode ser cancelada.

## Compatibilidade

| Recurso | Requer |
|---|---|
| Diagrama, diagnósticos, reescritas | MySQL 5.7+ (formato JSON v1). No 8.3+, o app pede o JSON v1 só durante o EXPLAIN e restaura a configuração da sessão |
| Ordens de JOIN (`JOIN_ORDER`) | MySQL 8.0+ |
| Medir de verdade | MySQL 8.0.18+ (`EXPLAIN ANALYZE`) ou MariaDB 10.1+ (`ANALYZE FORMAT=JSON`) |
| MariaDB | o formato JSON dele é lido com tolerância (`rows`/`cost`, `block-nl-join`, `filesort`), mas **ainda não foi testado num servidor real** |

## Como funciona por dentro

Sem bibliotecas novas: o diagrama é SVG e JavaScript puro, dentro de `my-gui/index.html`, e só roda quando você usa o Ctrl+E.

**Servidor (`my-gui/server.py`)**
- **`/api/explain`:** detecta se o servidor é MySQL ou MariaDB e a versão. Roda `EXPLAIN FORMAT=JSON`, `SHOW WARNINGS` e o `EXPLAIN` tradicional na sessão do editor (mesmo banco, variáveis e tabelas temporárias). Se a conexão cair, repete uma vez, o que é seguro porque o EXPLAIN não altera dados.
- **`/api/measure`:** só aceita leitura. Roda `EXPLAIN ANALYZE` e devolve o tempo da raiz do plano. Pode ser cancelado pelo `/api/cancel`, como uma execução normal.

**Página (`my-gui/index.html`)**

| Módulo | Faz |
|---|---|
| `SqlFormat` | lexer e formatador SQL (Ctrl+Shift+F e painel) |
| `PlanCore` | lê o JSON, calcula a parte de cada nó no custo, gera os diagnósticos e posiciona os nós |
| `PlanRewrite` | regras de reescrita, alternativas de ordem do JOIN e conselhos que dependem do texto da consulta |
| `PlanView` | desenho, zoom, minimapa, painel, abas, validação com EXPLAIN e medição |

## Banco de demonstração

Para experimentar sem mexer nos seus bancos:

```bash
tools/demo-db/demo-db.sh          # sobe o MySQL 8.4 em Docker (127.0.0.1:3398) e carrega os dados
tools/demo-db/demo-db.sh down     # apaga tudo
tools/demo-db/demo-db.sh reset    # recria do zero
```

São uns 670 mil registros (clientes, pedidos, pagamentos, entregas), com dados desbalanceados de propósito. O script pergunta se pode adicionar a conexão `demo` ao `~/.myclirc`.

As 8 consultas de [`tools/demo-db/consultas.sql`](../tools/demo-db/consultas.sql) disparam cada caso. Resultados medidos no MySQL 8.4:

| Caso | Antes | Depois |
|---|---|---|
| Subquery correlacionada → JOIN | 1,8 s | 108 ms |
| Ordem do JOIN forçada | 732 ms | 153 ms |
| `DATE(criado_em) = …` → faixa | custo 50 mil | custo 637 |

Nos dois primeiros casos, o resultado da consulta nova foi comparado com o da original e as linhas são idênticas.

## Testes

```bash
node --test tests/*.test.cjs
python3 -m unittest discover -s tests
```

As regras do plano são especificadas por fixtures JSON em `tests/spec/` (formato em `tests/spec/README.md`), as mesmas que a v2 vai rodar:

- `tests/spec/plan-core.json`: leitura do plano, cores, números e diagnósticos. Usa planos reais do MySQL 8.4 guardados em `tests/spec/plans/`.
- `tests/spec/plan-rewrite.json`: cada regra de reescrita e os conselhos, inclusive os casos ambíguos que não devem gerar nada.
- `tests/spec/format.json`: o formatador. Textos, nomes e comentários não mudam, e formatar duas vezes dá o mesmo resultado.
- `tests/plan-layout.test.cjs`: o layout do diagrama da v1, sem nós sobrepostos.

## Próximos passos

- Modo **real** no próprio diagrama, com tempo, linhas e loops medidos em cada nó e as estimativas erradas destacadas.
- Comparar dois planos lado a lado, antes e depois de um índice.
- Sugestões de índice que levam em conta os índices que já existem.
- Testes com MariaDB e com MySQL 5.7 e 8.0.
- Deixar mais clara a diferença entre as ordens de JOIN no cartão da sugestão: ordem de leitura lado a lado, com as linhas de cada passo.
