# Instruções para agentes (Claude, Antigravity/`agy`, etc.)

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
