# Versão ponte (v1 → v2)

Pacote `my-gui-2.0.0.tar.gz` no formato que o atualizador da v1 já entende (#47). A v1 é
congelada: nada aqui muda o comportamento dela. Quem está na 1.x clica em "⬆ Atualizar" e a v1
instala estes arquivos como uma atualização comum:

| Arquivo | Papel |
|---|---|
| `server.py` | migrador (só biblioteca padrão, roda com `python3 -I`) |
| `index.html` | página "Migrando para a v2…" (precisa do `__TOKEN__`, a v1 confere) |
| `bin/my` | `my` abre a v2; `my --v1` abre a v1 guardada; o terminal (`-l`, `-m`, `-a`, `nome [db]`) é o da v1 |

O binário da v2 **não** vai dentro: a v1 só lê 5 arquivos de até 4 MB (8 MB no pacote). O migrador
baixa `my-gui-vX.Y.Z-linux-x86_64.tar.xz` da mesma release e confere o SHA-256.

## O que a migração faz

1. Confere o backup que a própria v1 fez (`~/.local/share/my-gui/backup`). Sem ele não há volta, então nada é alterado.
2. Baixa o pacote nativo, confere o SHA-256 e lê só o executável (nada é extraído em disco).
3. Guarda a v1 em `~/.local/share/my-gui-v1` (a pasta `.git` vazia ao lado faz o `can_update()` da v1 dar falso: ela nunca se atualiza por cima da v2).
4. Confere e normaliza `~/.config/my-gui/state.json` (mesmo formato: `ui` e `hist`), com cópia em `state.v1.json`. O `~/.myclirc` não é tocado.
5. Instala `~/.local/bin/my-gui-v2`, liga `~/.config/my-gui/use-v2` e troca o `.desktop` (`StartupWMClass=my-gui`).
6. Abre a v2 e espera 8 s. Se ela cair nesse prazo, é falha. Se ficar de pé, fecha o Chrome da v1 e o migrador sai.

**Volta automática:** qualquer falha restaura os 5 arquivos da v1 do backup, desfaz o atalho, o
executável e o flag, sobe o servidor da v1 e a janela mostra o motivo (log em
`~/.cache/my-gui/migration.log`). Se nem isso der, `python3 -I ~/.local/share/my-gui/server.py --rollback`.

## Gerar e publicar

```sh
tools/make-bridge.sh <pasta> [versao]   # só o pacote da ponte (reproduzível) + .sha256
```

A release inteira (nativo + ponte) sai pelo workflow **Release v2** (`release-v2.yml`), que começa
como rascunho: publicar faz toda instalação 1.x passar a ver o botão de atualizar.

## Testes

`tests/test_bridge.py` (migração, volta, `bin/my`, contrato do servidor, nomes do workflow) e
`tests/test_prerelease.py` (a v1 oferece a 2.0.0 como atualização comum) e `tests/test_bridge_old_v1.py`
(baixa as releases 1.0.0, 1.7.1 e 1.7.5 e roda o atualizador de cada uma contra a ponte; pulado sem rede,
`MYGUI_OLD_V1_CACHE` guarda os downloads). Nada de MySQL.

A limpeza de 7 dias depois da migração é da v2 (`mygui-db/src/migrated.rs`): apaga o perfil do Chrome,
o backup da atualização e a v1 guardada (some o `my --v1`); mantém `state.v1.json` e o `~/.myclirc`.
