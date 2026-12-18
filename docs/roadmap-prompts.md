# Ordem de implementação e prompts (v2, dez/2026)

Gerado a partir da auditoria das issues abertas contra a `main` (v2.0.0-alpha.17).
Regra de sequência: não colidir com o PR #129, o PR #130 e o checkout `mycli-gui-71`
(CRUD de conexões, #71), que alteram `tab/`, `window/`, `saved.rs` e `conn_info.rs`.

| # | Issue | Quando começar | Por quê |
|---|---|---|---|
| 1 | #69 (crase escapada) | agora | Pequeno, só no `mygui-core`, e fecha a issue. |
| 2 | #76 (CLI: args, saída, log, instância única) | agora | Mexe em `main.rs`, `bin/my` e `install.sh`, que nenhum agente toca. |
| 3 | #72 (editor SQL) | depois de mergear #129 e #130 | Maior valor, e a lógica do core já existe. Mexe em `tab/mod.rs`, que o #130 altera. |
| 4 | #75 (histórico, modais, atalhos, confirmação ao fechar) | depois do #3 | Mexe em `window/mod.rs`, que também é do #130. |
| 5 | #74 (plano de execução) | depois do #130 | Liga ao UI o core que já está portado. |
| 6 | #73 (grade, lateral, estrutura, FKs) | depois do #5 | Maior em volume; depende de `tab/` e `window/` estáveis. |
| 7 | #47 (ponte v1→v2) | em paralelo com qualquer um | Bloqueia a publicação. É na v1 e no CI, não conflita com a UI. |
| 8 | Sobras de #68, #71, #66, #67 | depois dos merges e do #71 | Cada uma tem sua lista nos comentários. |
| 9 | #23, #25, #28 | por último | #23 depende do CRUD da #71. #28 é só CI. |

## Bloco comum

Cole no início de todo prompt abaixo:

```
Projeto: my-gui, v2 em Rust + GPUI em poc/gpui. Leia AGENTS.md antes de começar.
Regras: crie uma worktree nova a partir da origin/main (git worktree add). Não use
--release, não defina CARGO_TARGET_DIR (target/ compartilhado), um build por vez. Use
`export PATH=$HOME/.cargo/bin:$PATH`. Teste com `cargo test --workspace` e
`cargo clippy --workspace --all-targets`; regras puras com `cargo test -p mygui-core`.
Reescrita limpa: não copie código da v1, só as fixtures de tests/spec/. Paridade com a v1,
sem exigir GPU, fechar o app não deixa processo órfão. Escreva testes para cada item. Antes de
editar, verifique no código se o item ainda está aberto (os números de linha da issue estão
velhos). Não toque em arquivos com mudanças não commitadas de outro agente: rode `git worktree
list` e `git status` nas outras worktrees. Commits em português, terminando com a linha
Co-Authored-By do Claude. Abra o PR com `gh pr create` e não faça merge. Descreva no PR o que
foi feito e o que ficou pendente.
```

## 7. #47 (paralelo, é na v1 e no CI)

```
Issue #47: versão ponte, atualização da v1 para a v2 com um clique. Leia a issue inteira e
.github/workflows/prerelease-v2.yml. Hoje o release só publica my-gui-vX-linux-x86_64.tar.xz e
o server.py da v1 não tem migrador. Entregue:
1. Um release "ponte" 2.0.0 no formato que o atualizador da v1 já entende (nome e estrutura do
   .tar.gz antigo), contendo a v2 e o bin/my com o fallback `my --v1`.
2. Migração de ~/.myclirc e do state.json da v1 para a v2 sem perder abas, SQL, histórico nem
   conexões, preservando o formato.
3. Teste do caminho de atualização v1→v2 (tests/test_prerelease.py e o integration existentes).
Não mude o comportamento da v1 além do necessário (v1 congelada: só bug e segurança). Os
arquivos bin/my, install.sh, my-gui/server.py e tests/test_*.py têm mudanças não commitadas no
checkout principal: rode git status lá e coordene antes de editar. PR com "Refs #47".
```

## 8. Sobras (depois dos merges)

```
Reavalie #68, #71 e #66 contra a origin/main depois do merge de #129, #130 e do trabalho do
checkout mycli-gui-71. Releia o comentário de "o que falta" em cada issue, confirme item a item
no código e implemente só o que continua aberto, um PR por issue. Em #68: folds do tree-sitter,
EditorState dentro de Render::render, editor inline em coluna de 48 px, foco em NULL/DEFAULT,
chip de FK ocultando ⤢, texto selecionável no modo JSON, paint_dots, dropdown de bancos vazio e
falha isolada de schema()/databases(). Em #71: CRUD de conexões, escrita atômica do
~/.myclirc, SSL por conexão na UI, importação do DBeaver, senha Option<String> com prompt e
re-prompt no 1045, filtro de bancos e retry de leituras. Em #66: se o desvio de @@autocommit
for aceito, só feche a issue.
```
