# my-gui v2: prova de conceito em Rust + GPUI (#43)

Esta é a POC da casca nativa do my-gui. Ela traz:

- editor SQL com destaque, autocomplete e recolhimento;
- grade virtualizada;
- consulta real com cancelamento;
- diagrama do plano de execução com zoom e arrastar.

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
    │   ├── src/cell.rs   detecção e formatação de células longas e JSON
    │   ├── src/export.rs exportação CSV (como na v1)
    │   └── tests/spec.rs as fixtures de tests/spec/ rodando contra o Rust
    ├── mygui-db/         MySQL/MariaDB: conn_info · session · value · schema · fk · edit · error
    │   └── tests/db.rs   integração (só roda com MYGUI_TEST_DSN)
    ├── mygui-ui/         interface GPUI
    │   ├── theme/        paleta da v1, claro e escuro seguindo o sistema
    │   ├── widgets.rs    botões, kbd, select e grupo segmentado no estilo da v1
    │   ├── connection.rs servidor da janela: estado e schema, carregados em segundo plano
    │   ├── editor/       recolhimento pela especificação · autocomplete
    │   ├── grid/         grade virtualizada · edit (edição na grade, linha nova, exclusão)
    │   ├── plan_view/    transform (zoom/arrastar) · scene (arestas, losangos) · node (cartões)
    │   ├── tab/          estado da aba · runner (sessão própria) · output · edit (ações, salvar, Vertical, CSV) · inspector (painel lateral da célula)
    │   └── window/       janela · header · sidebar · tab_bar · connections (nova/editar/apagar/testar conexão)
    └── mygui/            o binário `my-gui`: main.rs, medições (measure.rs) e roteiro de cenas (script.rs)
tools/ui-compare/         capturas lado a lado da v1 e da v2
```

As dependências só vão num sentido: `mygui` → `mygui-ui` → `mygui-db` / `mygui-core`. O `mygui-core` não depende de nada da interface nem do banco, por isso os testes dele rodam em qualquer CI, sem tela.

## Rodar

```sh
cargo build --release                      # ~6 min do zero; incremental em segundos
MYGUI_DSN='mysql://root:demo@127.0.0.1:3398/demo' ./target/release/my-gui
```

Linha de comando (`my-gui --help`): `my-gui [ALIAS]` abre a conexão salva no `~/.myclirc`; `--version`; `--dsn-stdin` lê a URL da entrada padrão. Saída: 0 ok, 1 a janela não abriu, 2 argumento ou conexão inválidos. `my -g ALIAS` (o `bin/my` da v1) repassa o alias à v2.

**Instância única.** Rodar de novo com a janela aberta traz a janela para frente e, com ALIAS, abre uma aba nessa conexão (socket Unix em `$XDG_RUNTIME_DIR/my-gui.sock`, ou `~/.cache/my-gui/v2.sock`; sem dependências). Quem abriu com `MYGUI_DSN`/`--dsn-stdin` não participa (a senha não trafega); `--new-instance` assume o lugar em vez de entregar (é o que o atualizador usa ao reabrir). No Wayland o compositor pode só piscar o ícone em vez de focar.

**Log.** `~/.cache/my-gui/v2.log` (rotaciona em 1 MiB para `v2.log.1`), sem senhas: toda linha passa por `logfile::redact`.

A conexão vem de `MYGUI_DSN`, nunca de um argumento, porque o `ps` mostraria a senha (#21).

**Atalhos**

| Atalho | Ação |
|---|---|
| Ctrl+Enter ou F5 | executa a seleção ou a instrução sob o cursor |
| Ctrl+E | mostra o plano |
| Esc | cancela (`KILL QUERY` por outra conexão) |
| Ctrl+T / Ctrl+W | abre / fecha aba |
| Ctrl+Tab | troca de aba |
| Alt+Insert | inclui linha nova na grade |
| Ctrl+S | grava alterações da grade ou a linha nova |
| Ctrl+C (na grade) | copia o valor da célula selecionada |
| Delete (na grade) | marca ou desmarca a linha para excluir |
| Duplo clique (na célula) | edita a célula (ou copia se não editável) |
| Ctrl+clique (na célula) | copia o valor da célula |
| Espaço (na grade) | abre ou fecha o painel lateral da célula (JSON / texto grande) |
| F, + e − (no plano) | ajusta, aproxima e afasta |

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
- O atualizador automático fica desligado no macOS: ele só conhece o pacote `linux-x86_64`. Para atualizar, instale o `.dmg` novo por cima.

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
