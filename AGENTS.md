# Instruções para agentes (Claude, Antigravity/`agy`, etc.)

## Antes de começar qualquer trabalho (obrigatório)

1. **Atualize a `main`**: `git fetch origin main` e `git pull` (ou rebase/merge da `main` na
   sua branch). Nunca trabalhe em cima de uma base desatualizada.
2. **Verifique as issues**: `gh issue list --state open` (e `gh issue view <n>` nas
   relacionadas). Confira também PRs abertos/recentes (`gh pr list --state all --limit 20`)
   e `git log origin/main --oneline` por commits que citem a issue.
3. **Confirme se o que vai fazer já foi feito ou ainda precisa de atenção**: procure no código
   da `main` atual. Se já estiver resolvido, avise o usuário em vez de refazer; se estiver
   parcialmente feito ou houver PR aberto, diga isso e continue a partir dali.
4. Antes de criar a branch para uma issue solicitada por Pedro Lucas, atribua a issue a
   `PedroLLOliveira` no GitHub. Depois, cite a issue (`#N`) na branch, nos commits e na PR.
   Quando a entrega for para uma release, inclua o bump de versão na PR antes da revisão.
5. No PR, escreva `Closes #N` (uma linha por issue) na descrição para a issue fechar sozinha
   ao mergear. Se o PR resolver só parte da issue, use `Refs #N` e liste o que falta.

## v2 em Rust (`poc/gpui`): compilar e testar rápido

- **Não use `--release`** para testar ou rodar clippy. Use `cargo test --workspace` e
  `cargo clippy --workspace --all-targets` (perfil `dev` leve: ~4 s incremental, ~0,5 GB).
  `--release` leva ~1m40 e usa todos os núcleos; só para medir desempenho ou empacotar.
- **Não defina `CARGO_TARGET_DIR` por conta própria.** O `target/` é compartilhado entre
  todas as worktrees (`~/.cache/cargo-target/mycli-gui`, via `.cargo/config.toml` local).
  Se não existir, crie-o conforme o README de `poc/gpui`. Um `target/` por worktree recompila
  ~550 dependências do GPUI (~5 min, ~9 GB cada).
- Um build por vez no `target/` compartilhado: se aparecer "Blocking waiting for file lock",
  espere; não mate nem apague o `target/`.
- Rode só o necessário: `cargo test -p mygui-core` para regras puras (não compila o GPUI).
