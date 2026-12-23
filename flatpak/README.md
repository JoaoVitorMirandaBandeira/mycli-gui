# Flatpak do my-gui

Manifesto, `.desktop` e metainfo para o Flathub (#239). App ID: `io.github.JoaoVitorMirandaBandeira.mycli_gui`.

## Montar localmente

```sh
flatpak install -y flathub org.freedesktop.Sdk//26.08 org.freedesktop.Sdk.Extension.rust-stable//26.08
flatpak-builder --user --install --force-clean build-dir flatpak/io.github.JoaoVitorMirandaBandeira.mycli_gui.yml
flatpak run io.github.JoaoVitorMirandaBandeira.mycli_gui
```

O CI (`.github/workflows/flatpak.yml`) faz o mesmo e publica o `my-gui.flatpak` como artefato.

## Atualizar `cargo-sources.json`

O Flathub compila sem rede: cada crate do `poc/gpui/Cargo.lock` precisa estar em
`cargo-sources.json`. Gere de novo sempre que o `Cargo.lock` mudar (o CI acusa a diferença):

```sh
curl -fsSLO https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
pip install --user aiohttp tomlkit
python3 flatpak-cargo-generator.py poc/gpui/Cargo.lock -o flatpak/cargo-sources.json
```

## Na sandbox

- A atualização vem do `flatpak update`; o atualizador interno fica desligado (`/app` é só leitura).
- `--filesystem=home`: compatibilidade com o mycli (`~/.myclirc`), túnel SSH (`~/.ssh`),
  importação do DBeaver, do Beekeeper Studio e do DataGrip e salvar backups e exportações.
- Backup e restauração usam o cliente MariaDB 11.4 embutido (`mariadb-dump`/`mariadb`).
- A IA pelo Claude CLI não funciona (o CLI está fora da sandbox); use o provedor por API.
