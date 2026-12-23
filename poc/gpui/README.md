# my-gui v2: prova de conceito em Rust + GPUI (#43)

Esta é a POC da casca nativa do my-gui. Ela traz:

- editor SQL com destaque, autocomplete e recolhimento;
- grade virtualizada;
- consulta real com cancelamento;
- diagrama do plano de execução com zoom e arrastar;
- mapa visual do banco pela paleta **Mapa do banco** ou pelo menu da conexão.

O Mapa lê os metadados somente ao abrir e organiza os cartões em segundo plano; só lê dados
quando você pede a conferência de uma ligação deduzida (abaixo). PK e IX
marcam chaves primárias e colunas indexadas; linhas cheias são FKs declaradas, tracejadas
são deduções pelo nome. Selecione uma ligação para ver colunas e confiança, gerar JOIN ou
preparar uma FK (o servidor pode recusá-la por tipos, MyISAM ou valores órfãos).

**Conferir nos dados** aparece só em ligação deduzida e roda só no clique. Lê até 1000 valores
não nulos da coluna de origem (as primeiras linhas que o servidor devolve, sem `ORDER BY`) e
conta quantos existem na coluna de destino: "97% dos 1000 valores conferidos existem em
`clientes.id`" e, abaixo de 100%, "30 não existem". Amostra vazia ou só com nulos diz "não há
valores para conferir". A consulta é um `SELECT` só, de leitura, numa sessão própria, com limite
de 5 s no servidor (`max_execution_time` no MySQL, `max_statement_time` no MariaDB). Não roda
quando o destino não tem índice que começa pela coluna (a conferência leria a tabela inteira),
quando uma ponta é view, ou quando o `EXPLAIN` do próprio `SELECT` mostra que o servidor não
usaria o índice do destino e leria mais de 1000 linhas dele a cada valor (pode acontecer com tipos
diferentes). Se a estimativa for de até 1000 linhas, roda mesmo sem o índice. Em Produção, pede
confirmação antes. O resultado fica só enquanto o mapa estiver aberto
e não muda a confiança da ligação; fechar o mapa, trocar de conexão ou de banco, ou conferir
outra ligação interrompe a consulta no servidor. "Ver SQL" mostra o SQL usado, dentro do mapa.

O cartão mostra o tipo base de cada coluna (`enum(...)` aparece como `enum`) e corta com
reticências o que não cabe. O tipo completo aparece ao passar o mouse sobre a linha; com uma
tabela selecionada, a faixa de detalhes lista todos os tipos completos.

Busque tabelas pelo nome e clique num resultado para centralizá-lo. Ctrl+clique combina tabelas
para gerar SELECT pelo caminho mais curto. Foco de 1 ou 2 saltos recorta os vizinhos; Esc
volta ao mapa inteiro e depois fecha. Arraste para navegar, use a roda ou +/− para zoom,
F para ajustar e o minimapa para saltar. SVG e PNG exportam o recorte inteiro; o PNG reduz
mapas acima de 16 milhões de pixels ou 8192 px por lado. Também é possível copiar Mermaid.

Todo SQL gerado abre em **nova aba, sem executar**, no destino do mapa. Mudar de aba,
conexão ou banco fecha o mapa e descarta resultados atrasados, preservando o editor original.
Trocar o servidor, o túnel SSH ou o banco da conexão também fecha o mapa; digitar a senha não.
Se a leitura falhar, "Tentar de novo" usa a conexão atual, já com a senha digitada.
Com o mapa aberto, Ctrl+Enter, F5, Ctrl+E e Ctrl+Shift+Enter só levam ao editor, sem executar;
a próxima tecla executa. Ctrl+W fecha só o mapa. Fechar a aba do mapa fecha o mapa; fechar outra
aba não. Fora do mapa, o filtro da lateral não executa SQL.

**Comparar schemas** (paleta, ou "Comparar schemas…" no menu da conexão) lê dois bancos e lista
as diferenças de tabelas, views e rotinas, com criado, removido e alterado e o antes e o depois de
cada atributo. Origem e destino começam na conexão e no banco da aba; cada lado pode ser outra
conexão salva ou outro banco da mesma, e "⇄ Trocar lados" inverte os dois. O script altera só o
**destino**, para ficar igual à origem. Blocos que perdem dados vêm comentados em `DESTRUTIVO`, e os
que dependem deles, em `PENDENTE`; o script nunca é executado pela tela. "Abrir em nova aba" abre
o script no destino, sem executar, e avisa se a conexão salva mudou depois da leitura. Destino em
Produção ou somente leitura aparece na tela (e a aba aberta também mostra o aviso). Cada lado é lido
em segundo plano, numa sessão própria com limite de 2 minutos; cancelar, trocar a escolha ou fechar
a tela manda `KILL QUERY`. Os destinos que a tela abriu saem junto com ela quando nenhuma aba os usa,
e o túnel deles fecha depois que as leituras param, sem travar a janela. Trocar de aba ou abrir o
mapa também fecha a tela. Objeto que a leitura deixou de fora (sem permissão, ou que não deu para
ler) sai dos dois lados só pelo que o aviso aponta: índice ou FK só ele, view e rotina só o código,
coluna gerada a tabela inteira. Aviso que não diz o que saiu esconde os removidos. Com a tela aberta,
F5, Ctrl+Enter, Ctrl+E e Ctrl+Shift+Enter só voltam ao editor, sem executar, inclusive com o foco no
filtro.

## Editor de tabela (#35)

- **Editar estrutura…** (✎ na linha da tabela na lateral) abre o editor da tabela; **＋** na lateral e **Criar tabela…** na paleta criam uma tabela nova pelo mesmo editor. A tela ocupa a aba ativa, como o mapa.
- Abas **Colunas** (tipo, NULL, AUTO_INCREMENT, padrão, comentário; adicionar, remover, mover, desfazer), **Índices** (colunas na ordem, único) e **Chaves estrangeiras** (colunas, tabela e colunas referenciadas, `ON DELETE`/`ON UPDATE`).
- O `ALTER TABLE` se atualiza enquanto você edita; o painel mostra bloqueios, avisos, a lista de mudanças e o algoritmo. Aviso de cópia da tabela quando o servidor não faz `ALGORITHM=INSTANT`.
- Nada roda sem ver o SQL inteiro e confirmar. Mudança que apaga ou converte dados pede uma segunda confirmação. Em **Produção**, a confirmação pede o nome da tabela digitado.
- Conexão somente leitura: só **Copiar SQL**. Tabela mudada por fora desde a leitura: nada é executado e o rascunho fica na tela. **Recarregar** descarta o rascunho, depois de confirmação, e lê o estado atual.
- A execução roda em segundo plano, em conexão própria, com **Cancelar execução** (`KILL QUERY`). Se parar no meio, o painel diz o que já ficou aplicado, relê a tabela e mantém o rascunho. Cada instrução aplicada vai para o histórico.
- Recursos que o modelo não representa aparecem como aviso. Partições, CHECK e índice invisível ou de expressão bloqueiam a aplicação da tabela afetada. Triggers só avisam.
- Com a tela aberta, F5 e Ctrl+Enter não executam a aba de baixo; fechar a aba de origem (botão ou Ctrl+W) fecha antes a tela, pedindo confirmação se houver rascunho; fechar a janela com rascunho pede confirmação; **Fechar** também pede confirmação.
- Limites: atributos que o modelo não lê (como o COMMENT de índice e o `FULLTEXT WITH PARSER`) bloqueiam só a recriação do item que os tem; as outras mudanças seguem. MariaDB 10.11/11.4 e MySQL 8.0/8.4 não foram exercitados contra servidor nesta versão (o teste `ler_tabela` de `tests/db.rs` pede `MYGUI_TEST_DSN` e, sem ele, passa sem checar nada).

A organização já é a da v2: as regras ficam separadas da interface e são verificadas pelas mesmas fixtures da v1 (`tests/spec/`).

## Organização

```
poc/gpui/
├── Cargo.toml            workspace: versões das dependências, lints e perfis num lugar só
├── rustfmt.toml
└── crates/
    ├── mygui-core/       regras puras, sem interface nem rede
    │   ├── src/sql/      lexer · statements (DELIMITER, rotinas) · command · document · editable
    │   ├── src/plan/     json (semântica do JS) · parse · cost · layout · format (pt-BR) · model
    │   ├── src/mcp_log.rs atividade do MCP (#41): lê as linhas `mcp: …` do log, sem executar nada
    │   ├── src/deadlock.rs último deadlock do InnoDB (#36): transações, travas que seguram e esperam, e a desfeita (MySQL 8.0/8.4 e MariaDB)
    │   ├── src/redact.rs  esconde senhas de URLs e de `password=` (log e tela)
    │   ├── src/cell.rs   detecção e formatação de células longas e JSON
    │   ├── src/export.rs exportação CSV (como na v1)
    │   └── tests/spec.rs as fixtures de tests/spec/ rodando contra o Rust
    ├── mygui-db/         MySQL/MariaDB: conn_info · session · value · schema · fk · edit · error · applog (leitura do log, #41)
    │   └── tests/db.rs   integração (só roda com MYGUI_TEST_DSN)
    ├── mygui-ai/         assistente de IA (#40): config · contexto só com schema (linhas só em "Perguntar ao resultado", com permissão) · prompts · HTTPS com streaming · prévia do contexto · claude_mcp (`claude mcp get|add|remove`, #41)
    ├── mygui-ui/         interface GPUI
    │   ├── theme/        paleta da v1, claro e escuro seguindo o sistema
    │   ├── widgets.rs    botões, kbd, select e grupo segmentado no estilo da v1
    │   ├── connection.rs servidor da janela: estado, schema e objetos do banco, carregados em segundo plano
    │   ├── editor/       recolhimento pela especificação · autocomplete
    │   ├── grid/         grade virtualizada · edit (edição na grade, linha nova, exclusão)
    │   ├── plan_view/    transform (zoom/arrastar) · scene (arestas, losangos) · node (cartões)
    │   ├── result_diff_view/ comparar dois resultados (#37): diálogo · regras (chave, filtro, cortes) · lista virtualizada
    │   ├── server_view/  painel do servidor (#36): regras puras (filtro, alvo do KILL, sparkline, árvore, textos do deadlock) · tela (cartões do deadlock) · leitura de 2 s
    │   ├── tab/          estado da aba · runner (sessão própria) · output · edit (ações, salvar, Vertical, CSV) · inspector (painel lateral da célula)
    │   └── window/       janela · header · sidebar · objects (definição dos objetos) · tab_bar · connections (nova/editar/apagar/testar conexão) · settings_mcp (Claude (MCP) em Configurações, #41)
    └── mygui/            o binário `my-gui`: main.rs, medições (measure.rs) e roteiro de cenas (script.rs)
tools/ui-compare/         capturas lado a lado da v1 e da v2
```

As dependências só vão num sentido: `mygui` → `mygui-ui` → `mygui-db` / `mygui-core`. O `mygui-core` não depende de nada da interface nem do banco, por isso os testes dele rodam em qualquer CI, sem tela.

## Rodar

```sh
cargo build --release                      # ~6 min do zero; incremental em segundos
MYGUI_DSN='mysql://root:demo@127.0.0.1:3398/demo' ./target/release/my-gui
```

Linha de comando (`my-gui --help`): `my-gui [ALIAS]` abre a conexão salva no `~/.myclirc`; `--version`; `--dsn-stdin` lê a URL da entrada padrão; `--rollback` volta à versão anterior guardada pela última atualização (`.bak`), sem abrir janela, e a atual fica como `.bak` para desfazer. Saída: 0 ok, 1 a janela não abriu ou o `--rollback` falhou, 2 argumento ou conexão inválidos. `my -g ALIAS` (o `bin/my` da v1) repassa o alias à v2.

**Instância única.** Rodar de novo com a janela aberta traz a janela para frente e, com ALIAS, abre uma aba nessa conexão (socket Unix em `$XDG_RUNTIME_DIR/my-gui.sock`, ou `~/.cache/my-gui/v2.sock`; no Windows, TCP em `127.0.0.1` com a porta e um segredo aleatório em `%LOCALAPPDATA%\my-gui\instancia.txt`, e prova do segredo antes de qualquer pedido; sem dependências novas). O `open_in_my` do MCP (#41) usa o mesmo canal: a janela abre uma aba com o SQL no editor, sem executá-lo, e só se o alias estiver salvo e não for de Produção. Quem abriu com `MYGUI_DSN`/`--dsn-stdin` não participa (a senha não trafega); `--new-instance` assume o lugar em vez de entregar (é o que o atualizador usa ao reabrir). No Wayland o compositor pode só piscar o ícone em vez de focar.

**Modo MCP (#41).** `my-gui --mcp` não abre janela: é um servidor MCP pela entrada/saída padrão para o Claude Code ou Claude Desktop consultar as conexões salvas no `~/.myclirc`, sem copiar a senha para outro lugar. No Claude Code: `claude mcp add --scope user my-gui -- my-gui --mcp`. Ferramentas: `list_connections`, `list_databases`, `list_tables`, `describe_table` (colunas, índices, FKs que saem e `referenced_by`, as que chegam), `query` e `explain` (o plano de execução de uma leitura, em texto: passos e diagnósticos com sugestão; não roda a consulta, e `EXPLAIN ANALYZE` é recusado) e `open_in_my` (abre uma **aba nova** no my-gui, na conexão, com o SQL no editor, e traz a janela para frente; **não executa** o SQL e não mexe em abas que já existem. Quem revisa e roda é o usuário, com as travas normais do app, inclusive para escrita. Aceita até 256 KB de SQL e precisa do my-gui aberto: sem janela, a ferramenta só pede que o app seja aberto, não o inicia. Uma janela de versão antiga, que não conhece o pedido, responde com erro pedindo para atualizar ou reabrir o app). `query` e `explain` são somente leitura: aceitam uma única instrução de leitura e recusam o resto antes de conectar (`mygui_core::sql::is_single_read_only`, validado nos dois modos de barra invertida: sem lote com `;`, `USE`, `DELIMITER`, comentário executável `/*! */`, `SET_VAR`, `SLEEP`/`BENCHMARK`, locks, `LOAD_FILE`, `INTO OUTFILE`, `:=` nem `EXPLAIN ANALYZE`). A sessão tira `NO_BACKSLASH_ESCAPES`/`ANSI_QUOTES` (e combinações como `ANSI`) do `sql_mode`, roda com `SET SESSION TRANSACTION READ ONLY` e tem teto de 30 s por instrução. No máximo 100 linhas por resultado (`max_rows` até 1000) e 200 KB por resposta. Conexões marcadas como **Produção** no my-gui ficam fora do MCP: não aparecem em `list_connections`, e as ferramentas que as citam são recusadas (o ambiente se muda só no my-gui). A marca é relida a cada chamada, então vale na hora; se o `state.json` não lê, ou sumiu com o `.bak` ainda ali, as ferramentas são recusadas até ele voltar (a leitura não usa o `.bak`, que é a versão anterior e pode não ter a marca). Se o my-gui recuperou o `state.json` pelo `.bak`, as ferramentas também são recusadas até o alerta de recuperação ser confirmado (OK) no my-gui, depois de conferir as marcas de Produção: a pendência fica no próprio arquivo, então vale mesmo se o app fechar antes. No OK, as marcas de Produção e somente leitura que a sessão do my-gui conhece e o arquivo recuperado perdeu são gravadas no `state.json` (o alerta lista quais, em “Marcas mantidas desta sessão”); o OK só acrescenta, então nenhuma marca do arquivo sai. Para tirar uma marca, edite a conexão. Dispensado sem OK (Esc, X), o alerta não volta a cada gravação: volta ao fechar a janela (uma vez), ao salvar uma conexão, ou com uma recuperação nova. Toda chamada vai para o log (uma linha, senha mascarada). O processo sai quando o cliente fecha a entrada. **Senha:** se a conexão tem senha no `~/.myclirc`, ela é usada. Sem senha no arquivo, a ferramenta que vai conectar consulta o **cofre do sistema** (Secret Service no Linux, Keychain no macOS, Credential Manager no Windows), com a mesma chave e as mesmas regras da janela, pelo próprio processo: o servidor roda numa thread e a thread principal só inicia o GPUI sem janela no primeiro pedido de senha (sem pedido, o GPUI não começa). Nenhum modo do executável devolve senha. A leitura só acontece quando uma ferramenta vai conectar: nunca na inicialização, em `tools/list` ou em `list_connections`. Produção é recusada antes dessa leitura e conferida de novo depois dela (se a conexão virou Produção, mudou ou sumiu durante a espera, a senha não é usada). Um nome com `/` nunca lê o cofre (não alcança a chave de API da IA). Cada leitura tem limite de 20 s, só uma por conexão por vez (com uma em curso, a chamada recusa sem abrir outro pedido de desbloqueio), e a resposta que chega depois do limite é descartada. Quando a entrada do MCP fecha, a espera pelo cofre acaba e o processo sai. O servidor só lê: não grava, troca nem apaga nada no cofre. Cofre trancado ou que não responde: a ferramenta diz para abrir o my-gui e desbloquear o cofre do sistema, e a chamada seguinte tenta de novo; "não há senha salva" e "não consegui ler o cofre" são mensagens diferentes. Em alguns sistemas, o cofre pede autorização na primeira leitura (por exemplo, o acesso ao Keychain no macOS): aceite, senão a ferramenta não consegue ler a senha. `password_saved` em `list_connections` diz só se a senha está no `~/.myclirc`; com `false`, ela pode estar no cofre.

**Objetos do banco na lateral (#35).** Abaixo das tabelas, grupos recolhíveis **Procedures**, **Functions**, **Triggers** (com a tabela, o momento e o evento) e **Events** (com o estado), com a contagem; grupo vazio não aparece, e um tipo sem permissão mostra o motivo. A lista é lida em segundo plano, numa conexão própria, só quando a lateral mostra a conexão da aba ativa, e não atrasa a lista de tabelas; **⟳** relê também os objetos. O filtro da lateral vale para eles. Clique num objeto, ou **DDL** numa tabela ou view, abre a definição (`SHOW CREATE`; rotina, trigger e event vêm entre `DELIMITER`, para o corpo com `;` rodar inteiro) numa aba nova da mesma conexão e banco. A aba só recebe o texto: nada é executado. A definição só é guardada depois que a aba abre, em segundo plano. Se a definição mudou desde a última vez que foi vista na mesma conexão (`usuário@host:porta`, túnel SSH, banco, tipo e nome), a aba abre com um bloco de comentários ``-- `nome` mudou desde <data e hora locais>:`` (com crases do nome escapadas e sem quebra de linha) listando as linhas alteradas (`-- -`/`-- +`, até 200, ignorando só o `AUTO_INCREMENT=N` das opções da tabela), guardado entre sessões em `~/.config/my-gui/ddl_seen.json` (500 objetos, 256 KB por definição, 8 MB no total e arquivo acima de 32 MB tratado como corrompido). Tabela de motor FEDERATED, CONNECT ou SPIDER ou com a opção `CONNECTION=`, e view, procedure, function, trigger ou event com `IDENTIFIED`, `PASSWORD`, `MASTER_PASSWORD` ou `SOURCE_PASSWORD` em qualquer lugar do texto (código, texto entre aspas ou comentário), não são guardados, sem senha; o DDL abre normalmente, sem bloco.

**Conectar ao Claude Code (#41).** Em **Configurações → Claude (MCP)** (só abre a checagem quando a seção é aberta, em segundo plano): o app mostra se o `claude` foi achado e se o my-gui já está conectado. **Conectar ao Claude Code** roda `claude mcp add --scope user my-gui -- <caminho do my-gui> --mcp` depois de mostrar o comando exato e o que ele libera (as conexões salvas, menos as de Produção, só leitura, e abrir SQL numa aba sem executar). Os argumentos vão separados, sem shell, e cada chamada ao `claude` tem teto de 30 s; o processo do `claude` é encerrado se a janela fechar. Se já existe uma entrada `my-gui`, o app avisa e não altera nada. **Desconectar** roda `claude mcp remove my-gui --scope user`, com confirmação. **Copiar comando** funciona sempre (inclusive sem `claude` instalado). O app nunca edita os arquivos de configuração do Claude. O caminho usado é o da instalação atual: `$APPIMAGE` dentro de um AppImage, sem o sufixo ` (deleted)` que o Linux mostra depois de um `.deb` ser trocado. Em Snap e Flatpak, o app não alcança o `claude` (que fica fora do pacote): só se copia o comando, para colar no seu terminal, e a tela diz o motivo.

**Atividade do MCP (#41).** Em **Claude (MCP) → Ver atividade do MCP**, o app lê o fim do log (até 1 MiB somando o `v2.log.1`), uma vez por clique (**Reler** repete), e lista cada chamada, mais novas primeiro: hora local, ferramenta, conexão, SQL cortado e se foi **aceita** (passou nas travas do MCP; não diz se a consulta deu certo) ou **recusada**, com o motivo. O texto do log é só mostrado: cada item pode ser copiado (o SQL, quando há; senão a linha), nunca executado. Chamadas recusadas por Produção ou conexão inexistente registram a ferramenta que as pediu.

**Túnel SSH (#29).** O túnel usa o `ssh` do sistema (ProxyJump, porta e chave vêm do `~/.ssh/config`). Se a chave tem frase e não está no agente SSH, o app pede a frase quando a autenticação falha, e pode guardá-la no cofre do sistema para esse destino (o botão **Esquecer** da conexão a tira). A frase chega ao `ssh` por um socket privado, nunca por argumento nem por ambiente; isso pede OpenSSH 8.4 ou mais novo. No Windows é preciso o agente SSH.

**Log.** `~/.cache/my-gui/v2.log` (rotaciona em 1 MiB para `v2.log.1`), sem senhas: toda linha passa por `mygui_core::redact::redact`.

A conexão vem de `MYGUI_DSN`, nunca de um argumento, porque o `ps` mostraria a senha (#21).

**Assistente de IA (#40, #209).** Desligado até configurar (sem custo de rede, processo nem RAM). Configure pelo botão **⚙** (Configurações → **✨ Assistente de IA** — chaves de API ficam só no cofre do sistema) ou pelas variáveis de ambiente abaixo. Com ele ligado, um erro do servidor (`ERROR 1054 …`) ganha o botão **✨ Corrigir com IA**: vão só o SQL, a mensagem de erro e nomes e tipos das colunas das tabelas citadas, nunca linhas; a resposta chega em streaming e a correção só entra no editor com **Aplicar** (Ctrl+Z desfaz), nada é executado sozinho.

**Gerar, explicar e documentar com IA (#40).** Com o assistente ligado, **Ctrl+I** (ou "Gerar SQL com IA…" na paleta) abre um campo junto do editor: Enter envia o pedido, e a resposta chega em streaming, comparada com o trecho que será trocado (a seleção, a instrução sob o cursor, ou o cursor se o editor estiver vazio). **Aplicar no editor** troca o trecho com um único Ctrl+Z; se o texto mudou desde o envio, o app não troca às cegas e oferece copiar. **✨ Explicar com IA** (paleta ou ao lado de "Mapa da consulta") explica a seleção ou a instrução sob o cursor, no painel abaixo do editor. **✨** na linha de uma tabela da lateral sugere comentários de colunas e mostra um `ALTER TABLE` que abre em aba nova, sem executar; se a definição de alguma coluna não puder ser reconstruída com segurança (coluna gerada, por exemplo), mostra só os comentários, com **Copiar**. Em Explicar e Documentar, o painel abre pronto: **Enviar** manda. Em todos, **Ver contexto** mostra destino, provedor e o texto exato antes do envio. O contexto é só o schema (nomes e tipos) das tabelas citadas e das vizinhas por FK declarada, nos dois sentidos (as que elas apontam e as que apontam para elas): nunca linhas, host, usuário nem senha. Parâmetros (`:nome`) vão como marcadores. Fechar o painel, pedir outra coisa, fechar a aba ou o app, desconectar ou trocar a IA nas Configurações cancela a chamada, e o CLI local não fica órfão. Sem IA configurada, os botões não aparecem, e os comandos da paleta dizem onde configurar.

**Perguntar ao resultado (#40).** Com a IA configurada e um resultado na grade, o botão **✨ Perguntar…** da barra do resultado (ou "Perguntar ao resultado com IA…" na paleta) abre um campo com sugestões ("Resuma", "Há valores fora do padrão?"). É o único recurso que manda linhas, e só as que já estão carregadas na grade, na ordem e com o filtro que você vê (colunas ocultas e edições não gravadas ficam de fora): até 200 linhas e 32 KB de texto, com células cortadas em 200 caracteres. Nenhuma consulta nova. O que sai aparece antes em **Ver contexto**, com a contagem "Linhas enviadas: N de M". Por padrão nada sai: a primeira pergunta de cada conexão mostra o destino (provedor e endereço) e pede **Permitir nesta conexão**; conceder não envia, só mostra a prévia com **Enviar**. A permissão de conexão salva fica em `state.json` (`ai.result_grants`), presa ao alias e ao dono `usuário@host:porta`, com ` via <ssh_host>` quando a conexão usa túnel SSH: se o alias apontar para outro servidor, usuário ou túnel, ela deixa de valer, e a permissão de um túnel não vale pelo outro nem pelo acesso direto. Conexão sem alias vale só nesta sessão. **Remover** na seção ✨ Assistente de IA das Configurações tira a permissão. Conexão de **Produção** nunca recebe linhas, com ou sem permissão, e a marca é relida antes do envio. Qualquer conexão, com ou sem alias, que aponta para o mesmo servidor de uma conexão de Produção também não recebe linhas, qualquer que seja o usuário: o servidor é o `host:porta`, e com `localhost`, `127.x.x.x` ou `::1` (o host visto de dentro de um túnel SSH) conta também o mesmo `ssh_host` (ou a falta dele nos dois). Só o Claude local (sem ferramentas nem MCP), um provedor por API e o Ollama recebem linhas; Codex CLI, Gemini CLI e Grok CLI recusam. Com o `state.json` recuperado e o alerta ainda sem OK no my-gui, nenhuma origem recebe linhas, nem a que não tem marca de Produção. A resposta é texto, com **Copiar**, sem executar nada. Nada disso vai a log, histórico ou disco.

| Variável | Efeito |
|---|---|
| `ANTHROPIC_API_KEY` (ou `MYGUI_AI_KEY`) | liga com a API Messages da Anthropic (modelo padrão `claude-opus-5-5`) |
| `GEMINI_API_KEY` (ou `GOOGLE_API_KEY`) | liga com o Gemini via endpoint compatível (modelo padrão `gemini-2.5-flash`) |
| `MYGUI_AI_PROVIDER` | `off`, `claude-cli`, `gemini-cli`, `codex-cli`, `grok-cli`, `anthropic`, `gemini`, `openai` (compatível; exige `MYGUI_AI_URL`) ou `ollama` (local, `http://localhost:11434`) |
| `MYGUI_AI_MODEL` | modelo (obrigatório em `openai` e `ollama`; opcional nos CLIs, ex.: `sonnet`, `flash`, `gpt-5-codex`) |
| `MYGUI_AI_URL` | endpoint completo; só `https://`, ou `http://` para localhost |
| `MYGUI_AI_CLI` | caminho personalizado do executável (`claude`, `gemini`, `codex` ou `grok`; padrão: `PATH` / `~/.local/bin/<cli>`) |

```sh
MYGUI_AI_PROVIDER=claude-cli my-gui ALIAS                             # usa o Claude Code CLI local
MYGUI_AI_PROVIDER=gemini-cli my-gui ALIAS                             # usa o Gemini CLI local
MYGUI_AI_PROVIDER=codex-cli my-gui ALIAS                              # usa o Codex CLI (OpenAI) local
MYGUI_AI_PROVIDER=grok-cli my-gui ALIAS                               # usa o Grok Build (CLI) local
MYGUI_AI_PROVIDER=ollama MYGUI_AI_MODEL=qwen2.5-coder my-gui ALIAS   # nada sai da máquina
```

**Gráficos de resultados (#42).** Execute uma consulta e clique em **Gráfico** na barra da
grade. O app sugere linha para datas, pizza para poucas categorias com valores não negativos, ou
barras. Os menus mudam o tipo, os eixos e a agregação sem executar SQL novamente. A contagem
com **Y · Linhas** inclui todas as linhas de cada grupo. Ao escolher uma coluna em Y, a contagem
considera seus valores não nulos. O gráfico usa os dados já carregados e sinaliza resultados
parciais.

Use **Exportar SVG**, **Exportar PNG** ou **Copiar imagem** para compartilhar o gráfico.
**Salvar consulta…** grava o SQL executado e a configuração do gráfico em um arquivo `.sql`.
Na paleta de comandos, use **Abrir consulta SQL…** e execute a consulta para restaurar o gráfico.

**Consultas salvas (#34).** Na lateral, o seletor **Tabelas | Consultas** mostra as consultas
salvas: arquivos `.sql` em pastas, numa pasta que você escolhe em **Escolher pasta…** (fica em
`prefs.consultasPasta` do `state.json`). Essa pasta pode ir para o git. A lista mostra as consultas
da conexão e do banco atuais e as globais; **Todas** mostra as demais. Clicar abre a consulta numa
aba nova, **sem executar**. Se ela é de outra conexão ou banco, a aba fica na conexão atual com um
aviso na faixa do arquivo. O app nunca troca de conexão sozinho.

**Ctrl+Shift+S** grava a aba no próprio arquivo; a faixa mostra o nome e "alterações não salvas". Em
aba sem arquivo, pede nome, pasta e se vale para **esta conexão**, **este banco** ou **todas**.
Nada é sobrescrito: se o arquivo mudou no disco, o app pergunta entre recarregar, salvar com outro
nome ou cancelar. Renomear (✎) e mover (⇄) ficam nos botões de cada linha; **＋ pasta** cria pasta no
topo da lista; apagar (✕) pede confirmação com o nome do arquivo e Enter não confirma. Pastas não
são renomeadas, movidas nem apagadas pela lateral. A lista relê a pasta ao abrir a lateral, ao
voltar o foco para a janela e no ⟳.

O vínculo aba–arquivo vale só enquanto a aba está aberta: ao reabrir o app, ou ao reabrir uma aba
com Ctrl+Shift+T, a consulta volta como texto sem arquivo e precisa ser salva de novo ou aberta pela
lista.

Na primeira linha do arquivo fica `-- my-gui: conexao=… banco=…`, só com o nome da conexão salva e do
banco (nunca host, usuário ou senha). O cabeçalho de gráfico de **Salvar consulta…** é preservado,
então o arquivo abre nos dois lados. Os nomes aceitam letras, números e `_ . - $`.

Limites: renomear, mover e apagar valem só para arquivos, não para pastas. A ligação da aba com o
arquivo não sobrevive a reiniciar o app (o texto volta, sem o vínculo). Em FAT e exFAT, mover copia
o arquivo antes de remover o original.

**Parâmetros:** `:cliente_id`, `${data}` e `?` na consulta abrem um formulário antes de executar (Ctrl+Enter, F5, Ctrl+E ou script). Os últimos valores ficam só na memória do app, nunca no `state.json`; o histórico guarda o SQL com os marcadores.

**Atalhos**

| Atalho | Ação |
|---|---|
| Ctrl+Enter ou F5 | executa a seleção ou a instrução sob o cursor |
| Ctrl+E | mostra o plano |
| Ctrl+I | gera SQL com IA a partir de um pedido (campo junto do editor; só com o assistente ligado) |
| Esc | cancela (`KILL QUERY` por outra conexão); com o campo de pedido da IA aberto, fecha o campo |
| Ctrl+T / Ctrl+W | abre / fecha aba (com o mapa aberto, Ctrl+W fecha só o mapa) |
| Ctrl+Tab | troca de aba |
| Alt+Insert | inclui linha nova na grade |
| Ctrl+S | grava alterações da grade ou a linha nova |
| Ctrl+Shift+S | grava a aba na consulta salva (ou pede nome, pasta e escopo) |
| Ctrl+C (na grade) | copia o valor da célula selecionada |
| Delete (na grade) | marca ou desmarca a linha para excluir |
| Duplo clique (na célula) | edita a célula (ou copia se não editável) |
| Ctrl+clique (na célula) | copia o valor da célula |
| Espaço (na grade) | abre ou fecha o painel lateral da célula (JSON / texto grande) |
| F, + e − (no plano) | ajusta, aproxima e afasta |

**Snippets no autocomplete (#34).** Digite `sel*`, `selc`, `ins`, `upd`, `del`, `join`, `ljoin`, `cte`, `grp` ou `ord` e aceite no menu: Tab/Shift+Tab percorrem os marcadores (`upd` e `del` sempre trazem `WHERE`) e Ctrl+Z desfaz a inserção inteira.

**Comparar resultados (#37).** Na barra da grade, **Comparar…** (ou, na paleta, **Comparar resultado com outra aba…**) compara o resultado desta aba com o de outra aba que já tenha resultado em grade. Nada é executado: a comparação usa o que já está na tela das duas abas, como estava ao abrir, e trocar ou fechar a outra aba depois não muda a comparação aberta (a tela diz de quando ela é). A chave primária vem marcada quando a grade a conhece; senão escolha uma ou mais colunas comuns. Sem chave, não compara. A lista mostra novas, removidas, alteradas e indeterminadas, com a linha dos dois lados e as células que mudaram (fundo forte e `≠`). Colunas que só existem de um lado aparecem à parte. Resultado cortado pelo limite de linhas ou com páginas por buscar é avisado: uma linha "removida" pode ser só uma linha não carregada. Em resultado paginado, a comparação lê as linhas já carregadas. **Copiar diferenças** usa o mesmo texto da exportação. O "antes" é o resultado capturado há mais tempo (no empate, a aba atual é o "depois"); **⇄ Trocar lados** inverte os dois, e as contagens e o texto acompanham. Título repetido entre as abas mostra a posição (`(aba 2)`). Enquanto a comparação estiver aberta, a aba não executa: um salvar que termina nesse meio tempo relê a grade quando a comparação fecha. Esc fecha e devolve o foco ao editor.

## Exportação, importação e backup

- Na grade, **Copiar como** e **Exportar** oferecem CSV, TSV, JSON, NDJSON, Markdown, `INSERT`, `UPDATE` por chave primária e lista `IN` da coluna ativa. Use **Shift+clique** para selecionar um intervalo de linhas. O `INSERT` pede o nome da tabela. O `UPDATE` exige que o resultado contenha a chave primária completa e colunas atualizáveis de uma única tabela InnoDB.
- **Exportar → Consulta inteira** executa novamente uma consulta de leitura na conexão de origem e grava o resultado conforme as linhas chegam. O SQL mantém o `LIMIT` explícito, se houver. A barra mostra quantas linhas foram lidas e permite cancelar. O destino é substituído ao concluir com sucesso.
- Na **Paleta de comandos** (`Ctrl+Shift+P`), **Importar CSV para tabela** abre um arquivo, permite escolher separador, cabeçalho e tabela e mostra até 20 linhas para mapear as colunas. Campos vazios entram como texto vazio e `\N` entra como `NULL`. A importação usa lotes em uma transação. Se houver erros, o app reverte a importação e mostra um relatório com as linhas afetadas.
- Na mesma paleta, **Gerar backup SQL do banco** e **Restaurar backup SQL no banco** usam `mysqldump` e `mysql` do `PATH`, com `mariadb-dump` e `mariadb` como alternativas. A restauração pede confirmação e o cancelamento interrompe o cliente. Comandos que o servidor já aplicou podem permanecer.

## Painel do servidor (#36)

Abre pela paleta de comandos (“Painel do servidor”) ou pelo menu da conexão (▦). Mostra, para a conexão ativa, as seções **Processos**, **Bloqueios** (quem trava quem, ciclos e o último deadlock), **Pulsação** (consultas e conexões por segundo, threads, acerto do buffer pool, atraso da réplica), **Top consultas** e **Variáveis/Status**.

- Só a seção à vista é lida, a cada 2 s, por uma sessão própria que fica aberta enquanto o painel estiver aberto. Uma leitura por vez: servidor lento não acumula pedidos. Pausar e retomar fica no cabeçalho. Variáveis e status são lidos uma vez, ao entrar na seção, e de novo só com “Reler”.
- A janela só lê se desenhou desde a leitura anterior, então com a janela oculta nada é consultado. Essa detecção não foi testada em janela oculta de verdade em cada sistema.
- Fechar o painel, trocar de aba, trocar o destino da aba ativa (outra conexão ou banco), editar a conexão ou desconectar encerra a leitura, a sessão e a consulta do painel em curso (`KILL QUERY` na própria conexão do painel). Fechar o app faz o mesmo. O painel cobre a lateral e a área das abas; só o cabeçalho segue acessível, e nada por baixo recebe clique.
- **KILL** e **KILL QUERY** sempre pedem confirmação, com o id, o usuário, a conexão, o SQL cortado e o comando exato. Em produção a confirmação avisa em vermelho. Antes de executar, o servidor é consultado de novo: se o id já não existir ou mudou de usuário ou host, nada é encerrado. Em conexão somente leitura, os botões ficam desligados com o motivo. O próprio processo do painel não pode ser encerrado.
- “Abrir no editor” (Top consultas) cria uma aba nova com o texto normalizado (digest), sem executar.
- **Último deadlock** (Bloqueios) é desenhado em cartões, um por transação: o número, o `thread id`, há quanto tempo estava ativa, o SQL (cortado numa linha) e as travas que segura. A transação que o servidor desfez aparece marcada em vermelho, com a palavra “DESFEITA”. Quando a trava que uma transação espera é a mesma (tabela e índice) que outra segura, uma linha com seta liga os dois cartões: “espera `tabela.índice` (modo), que está com a transação N”. Se não der para saber quem segura, a espera aparece dentro do cartão, sem dizer de quem. A leitura sai só do texto que o servidor já devolve, com `SHOW ENGINE INNODB STATUS`, sem consulta nova; é refeita só quando o texto muda. “Ver texto original” mostra o texto inteiro, recolhido por padrão e só leitura. Se o texto não se entender, o texto aparece direto, como antes.
- Erro de conexão mostra o motivo e o botão “Tentar de novo”; o painel não repete sozinho.

## Testar

**Para iterar (agentes e dia a dia), use os comandos sem `--release`**: o perfil `dev` é sem otimização nem debuginfo, ~4 s incremental e ~0,5 GB de RAM (o `--release` leva ~1m40 e usa 12 núcleos). Só a 1ª vez compila tudo (~4,5 min).

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
```

`--release` fica para usar o app, medir desempenho (`MYGUI_MEASURE`) e para o pacote. O app em `dev` roda, mas devagar.

**Harnesses de teste.** `MYGUI_SCRIPT` e `MYGUI_MEASURE` só existem no binário compilado com a feature `harness` (`cargo build --release --features harness`). O binário `dist` dos usuários não os inclui; lá as duas variáveis são ignoradas com um aviso. Para o clippy cobrir o código dos harnesses, use `--all-features`.

**Um só `target/` para todas as worktrees.** Cada worktree com `target/` próprio recompila as ~550 dependências do GPUI (~5 min, ~9 GB). Crie `~/Documentos/mycli-gui/.cargo/config.toml` (e o mesmo em outras pastas de worktrees) com:

```toml
[build]
target-dir = "/home/<você>/.cache/cargo-target/mycli-gui"
```

As dependências compilam uma vez e todas as worktrees reaproveitam; só os 4 crates do projeto recompilam (segundos). Compilações simultâneas esperam o lock do cargo em vez de disputar CPU e memória. Essa pasta é local (fora do git).

```sh
cargo test --workspace                                                    # fixtures + unitários
MYGUI_TEST_DSN='mysql://root:demo@127.0.0.1:3398/demo' cargo test -p mygui-db   # com banco
cargo clippy --workspace --all-targets && cargo fmt --all --check
```

## Medir

`MYGUI_MEASURE=<medida>` faz o app imprimir uma linha JSON e sair. Compile antes com `cargo build --release --features harness` (o binário `dist` não tem os harnesses).

| Medida | O que mede |
|---|---|
| `startup` | do `exec` ao primeiro quadro desenhado |
| `idle` | RSS/PSS com 3 abas e a conexão pronta, depois de 5 s parado |
| `grid` | intervalo entre quadros rolando 40 linhas por quadro numa grade de 100 mil × 50 |
| `editor` | carga de 300 mil caracteres e tempo de cada tecla até aparecer na tela |

Para simular uma máquina **sem GPU** no Linux (desenho pela CPU, com o lavapipe):

```sh
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json MYGUI_MEASURE=idle ./target/release/my-gui
```

### Números medidos (2026-12-02)

Máquina: notebook com Core i5-13420H, Intel UHD + RTX 3050, Ubuntu 26.04, Wayland, tela de 144 Hz. Build `dist`.

| Meta (#43) | Resultado | |
|---|---|---|
| abertura a frio < 300 ms | **340–390 ms** a frio (binário e bibliotecas fora do cache); 240–290 ms com cache; 190–225 ms sem GPU (lavapipe) | ❌ a frio |
| RAM ociosa < 100 MB (1 conexão, 3 abas) | **~150 MB** PSS (220 MB RSS); 145 MB sem GPU | ❌ |
| grade 100k × 50 sem travar | intervalo entre quadros p50 7 ms, p95 14 ms; 1 quadro acima de 33 ms em 600 | ✅ |
| editor de 300 mil caracteres | carga até o quadro 63 ms; tecla até a tela p95 28 ms | ✅ |
| diagrama com zoom e arrastar | fluido (redesenho é o mesmo caminho da grade) | ✅ |
| pacote < 60 MB | binário 44,6 MB (`dist`) ou 36,4 MB (`dist-small`); compactado com xz 9,4 MB / 7,5 MB | ✅ |

**Para onde vai a memória:** uns 44 MB são o próprio binário mapeado, uns 16 MB o driver EGL/Vulkan e o resto o atlas de glifos e os buffers da GPU. Baixar para menos de 100 MB exige trabalho no GPUI (atlas menor, carregar o editor sob demanda), não só no app.

A abertura a frio foi medida com `posix_fadvise(DONTNEED)` no binário e nas 73 bibliotecas que ele carrega, sem root.

## Comparar o visual com a v1

`tools/ui-compare/` captura as mesmas cenas (`scenes.json`) na v1 e na v2 e junta lado a lado, sem mexer no mouse nem no teclado do usuário:

```sh
export MYGUI_DSN='mysql://root:demo@127.0.0.1:3398/demo'
python3 tools/ui-compare/native.py ./target/release/my-gui /tmp/v2 dark    # v2 (build com --features harness): MYGUI_SCRIPT + captura X11
node tools/ui-compare/v1.mjs /tmp/v1 dark                                 # v1: server.py + Chrome headless
python3 tools/ui-compare/side_by_side.py /tmp/v1 /tmp/v2 /tmp/lado-a-lado
```

## Dependências de execução (Linux)

O binário é um arquivo só. Ele liga direto apenas a `libxkbcommon` e a `libxcb`. Vulkan, EGL e Wayland são carregados na hora, e já vêm em qualquer desktop Linux. **O usuário não precisa de Rust**: ele baixa o executável pronto, como hoje baixa o pacote da v1.

## Pacote para Linux (.deb)

Num Linux Debian/Ubuntu, rode a partir da raiz do repositório:

```sh
tools/make-linux-deb.sh            # gera dist/my-gui-vX.Y.Z-linux-amd64.deb + .sha256
```

- Compila o perfil `dist` para `x86_64` (ou usa um binário já compilado com `MYGUI_BIN=<caminho>`).
- Instala `/usr/bin/my-gui`, o atalho `.desktop` (com `StartupWMClass=my-gui`), o ícone SVG em `hicolor` e os arquivos de licença em `/usr/share/doc/my-gui`, sem sobrescrever o `my` da v1 nem adicionar processos intermediários.
- Usa `~` na versão Debian para pré-releases (`2.0.0~alpha.N < 2.0.0`), permitindo atualizar da prévia para a versão final via `apt`/`dpkg`.
- Só precisa do `dpkg-deb` (já vem no Debian/Ubuntu). O workflow `prerelease-v2.yml` gera e publica o `.deb` + `.sha256` junto com o `.tar.xz`.
- Cópias instaladas em `/usr/bin` não se autossubstituem pelo atualizador interno: para atualizar, instale o `.deb` novo (`sudo apt install ./my-gui-v...deb`).

## Pacote para Linux (.AppImage)

`tools/make-linux-appimage.sh` gera `dist/my-gui-vX.Y.Z-linux-x86_64.AppImage` + `.sha256` com `AppRun` apontando direto para o binário, `.desktop`, ícone SVG e licenças; dentro do AppImage o botão de atualização abre a página da release em vez de se autossubstituir.

## SSL/TLS nas conexões (#23, #174)

O formulário oferece os cinco modos do `--ssl-mode` do MySQL. Conexão nova abre em **PREFERRED** (criptografa quando o servidor tem TLS e segue sem quando não tem); uma URL sem `ssl` nem `ssl_mode` continua **DISABLED**, como no mycli. Só **VERIFY_IDENTITY** protege contra intermediário (MITM): PREFERRED e REQUIRED aceitam qualquer certificado, e o formulário avisa disso. O cabeçalho mostra `🔒 <cifra>` (com `⚠ certificado não validado` nos modos que não validam), `🔓 sem TLS` quando PREFERRED caiu para sem TLS e `❔ TLS não confirmado` quando não deu para ler `Ssl_cipher`.

Compatibilidade da URL do `~/.myclirc` com o mycli:

| Modo | Gravado como | No mycli |
|---|---|---|
| DISABLED | `?ssl=false` | sem TLS |
| PREFERRED | `?ssl_mode=preferred` | sem TLS (o mycli não lê `ssl_mode` da URL; use `--ssl-mode auto`) |
| REQUIRED | `?ssl=true` | TLS |
| VERIFY_CA / VERIFY_IDENTITY | `?ssl=true&ssl_mode=verify-ca` (ou `verify-identity`) e `ssl_ca=` | TLS; com `ssl_ca`, o mycli valida cadeia **e** host (mesmo em VERIFY_CA, salvo `ssl_verify_server_cert=false`); sem `ssl_ca`, não valida. Os modos `verify-*` são só do my-gui (o mycli conhece `auto`/`on`/`off`) |

`ssl_mode` na URL (`disabled`, `preferred`/`auto`, `required`/`on`, `verify-ca`, `verify-identity`) só é lido pelo my-gui e vence o `ssl`. `ssl_ca`, `ssl_cert` e `ssl_key` (mTLS) valem nos dois.

## Pré-release (testes)

Para liberar uma prévia da v2 para testadores sem interferir no atualizador automático da v1 (`/releases/latest` ignora pré-releases), use o workflow manual `.github/workflows/prerelease-v2.yml`:

- Não repete fmt, clippy nem testes: o `testes.yml` já roda isso em todo PR e push na `main` (rode a pré-release a partir da `main`).
- Compila o perfil `dist` em `ubuntu-22.04` (garantindo compatibilidade com Linux `glibc >= 2.35`).
- Empacota `my-gui`, `LICENSE`, `THIRD-PARTY-NOTICES.md` e `LEIA-ME.txt` em `.tar.xz` + `.sha256`.
- Em paralelo, num runner `macos-14` (Apple Silicon), gera o `.dmg` + `.sha256` com `tools/make-macos-dmg.sh` (veja abaixo).
- Só publica se os dois builds passarem: a release sai com os pacotes de Linux e de macOS.
- Publica no GitHub como `--prerelease` usando a versão de `poc/gpui/Cargo.toml` (que precisa ter sufixo de pré-release, ex.: `2.0.0-alpha.1`).

## Pacote para macOS (.dmg)

Num Mac, rode a partir da raiz do repositório:

```sh
tools/make-macos-dmg.sh            # gera dist/my-gui-vX.Y.Z-macos-arm64.dmg + .sha256
```

- Compila o perfil `dist` para Apple Silicon (arm64). Num Mac Intel, rode antes `rustup target add aarch64-apple-darwin`. Para empacotar um binário já compilado, use `MYGUI_BIN=<caminho>`.
- Monta o `my-gui.app` com `Info.plist` e ícone, desenhado a partir de `my-gui/my-gui.svg` por `tools/macos/render-icon.swift`. O ícone leva ~30 s na 1ª vez e depois fica em cache no `target/`.
- Só precisa do Xcode Command Line Tools (`xcode-select --install`). Não precisa de Homebrew.
- A assinatura é ad-hoc, sem conta Apple Developer, e o app não é notarizado. Na 1ª abertura, o macOS avisa que não pode verificar o app. O `LEIA-ME.txt` dentro do `.dmg` explica como liberar (Ajustes → Privacidade e Segurança → "Abrir Mesmo Assim", ou `xattr -dr com.apple.quarantine /Applications/my-gui.app`).
- No macOS, o botão **Baixar** abre a página da nova release. Para atualizar, instale o `.dmg` novo por cima.

O [roteiro da LTS](../../docs/release-lts.md) cobre a distribuição estável, a assinatura, a notarização e os critérios de publicação.

## Roteiro da matriz de máquinas (#43)

Faça o teste em cada máquina da matriz, com o mesmo binário. Leva uns 10 minutos.

1. **Abrir.** Rode `MYGUI_DSN='mysql://…' ./my-gui`.
   - Anote se a janela abriu e quanto tempo levou, pela percepção: instantâneo, ~1 s ou lento.
   - Se não abrir, anote a mensagem do terminal.
2. **Visual.** Confira se as letras estão nítidas e se as cores e o claro/escuro seguem o sistema. Tire um print.
3. **Digitar.** Escreva `SELECT * FROM ` e as primeiras letras de uma tabela; veja se o autocomplete aparece. Anote se a digitação acompanha sem atraso.
4. **Consultar.** Use Ctrl+Enter numa tabela grande e role a grade rápido, para cima e para baixo. Anote se trava ou pisca.
5. **Plano.** Use Ctrl+E numa consulta com JOIN. Dê zoom com a roda e arraste. Anote se o movimento é fluido.
6. **Números.** Rode as 4 medidas e cole as linhas JSON:
   ```sh
   for m in startup idle grid editor; do MYGUI_MEASURE=$m ./my-gui; done
   ```
   (precisa de um binário compilado com `--features harness`; o do pacote de usuários não mede)
7. **Fechar.** Feche a janela e confirme que não sobrou processo: `pgrep my-gui` não deve mostrar nada.

**Anote também:** sistema e versão, GPU, se é VM ou acesso remoto (RDP/VNC/X11) e Wayland ou X11 (`echo $XDG_SESSION_TYPE`).

**Eliminatório:** se o app não abrir, ficar ilegível ou travar em qualquer item da matriz, o GPUI não passa.

### Medição da grade com MySQL local (#25 e #173)

No seletor **Linhas máx.**, use **sob demanda** para executar um `SELECT` em uma sessão
separada de somente leitura. Role até o fim para ver mais linhas ou use **Carregar mais**
ou **Carregar tudo**. O arquivo temporário guarda as linhas já recebidas. A grade mostra
até 2 KB por célula e o painel do registro abre o valor completo. Filtros e ordenação da
grade operam sobre as linhas já carregadas. A contagem opcional roda em outra sessão,
com cancelamento próprio. Pode refletir dados mais recentes que os do cursor aberto.
Comandos dependentes da sessão, scripts e transações manuais usam a execução da aba.

Em um banco descartável, monte o fixture abaixo. O harness gera as outras 49 colunas
projetadas a partir do identificador.

```sql
CREATE TABLE mygui_grid_bench (id INT NOT NULL PRIMARY KEY) ENGINE=InnoDB;
INSERT INTO mygui_grid_bench
WITH RECURSIVE digits(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM digits WHERE n<9)
SELECT 1+a.n+10*b.n+100*c.n+1000*d.n+10000*e.n
FROM digits a CROSS JOIN digits b CROSS JOIN digits c CROSS JOIN digits d CROSS JOIN digits e;
```

Compile com `cargo build --locked --profile dist -p mygui --features harness`.
Execute o binário com `--dsn-stdin --new-instance` e a DSN do fixture pela entrada
padrão. Use `MYGUI_MEASURE=grid-db-small-baseline` e `grid-db-small` para comparar
a abertura de 200 linhas. Use `grid-db` para carregar 100 mil linhas e medir 240
quadros navegando pela grade. O JSON inclui tempo até o primeiro quadro, RAM do
processo e percentis dos intervalos entre quadros. Use RSS e PSS do Linux para
comparar execuções feitas na mesma máquina e com o mesmo perfil de build.

| MySQL 8.0.46 local, Linux, Intel i5-12450H, perfil dist | Primeiro quadro | RSS | PSS |
| --- | ---: | ---: | ---: |
| 200 × 50, execução comum | 104,3 ms | 158,8 MiB | 150,7 MiB |
| 200 × 50, sob demanda | 86,8 ms | 159,2 MiB | 150,9 MiB |
| 100.000 × 50, sob demanda | 99,7 ms | 170,4 MiB | 162,2 MiB |

Na amostra acima, a grade grande acrescentou 11,6 MiB de RSS em relação à execução
comum. O processo completo ficou acima de 150 MB tanto na consulta pequena quanto na
grande. A navegação na grade grande registrou p50 de 32,6 ms e p95 de 46,3 ms por
quadro. A meta de rolagem a 60 fps fica pendente neste ambiente.
