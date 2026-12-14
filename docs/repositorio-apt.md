# Repositório apt (#229)

O `.deb` da v2 também é distribuído por um repositório apt próprio, hospedado no GitHub Pages deste repositório:

- endereço: `https://joaovitormirandabandeira.github.io/mycli-gui`
- suíte `stable`, componente `main`, arquitetura `amd64`
- chave pública: `my-gui.gpg`, na raiz do site
- `install.sh`: instalador de uma linha (`wget -qO- .../install.sh | sudo sh`), gerado a partir de [`tools/apt-install.sh`](../tools/apt-install.sh) com o endereço e a impressão digital da chave. Ele confere a impressão digital antes de cadastrar a chave.
- `my-gui.sources`: a fonte pronta, para quem prefere cadastrar à mão

As instruções para quem instala estão no [README](../README.md#instalar-pelo-apt-ubuntudebian-amd64).

## Como a publicação funciona

O workflow [`apt-repo.yml`](../.github/workflows/apt-repo.yml) roda em três situações:

- chamado pelo **Release v2** quando a release sai publicada direto (`package_only=false` e `draft=false`);
- quando um rascunho é publicado no GitHub (evento `release: published`). Prévias (`prerelease`) e releases da v1, que não têm `.deb`, são ignoradas;
- à mão, em **Actions → Repositório apt → Run workflow**, informando a tag. Use para republicar uma versão.

O job baixa `my-gui-vX.Y.Z-linux-amd64.deb` da release e confere o `.sha256` e a assinatura Ed25519 (`.sha256.sig`) com a variável `MYGUI_RELEASE_PUBLIC_KEY`. Depois traz o conteúdo atual da branch `gh-pages` e roda [`tools/make-apt-repo.sh`](../tools/make-apt-repo.sh). O script coloca o `.deb` em `pool/`, refaz `Packages`, `Release`, `InRelease` e `Release.gpg`, assina e confere as assinaturas com a chave pública. Por fim, o job grava tudo na `gh-pages` como um único commit, com `--force-with-lease`.

O pool guarda as 10 versões mais recentes (`APT_KEEP_VERSIONS`), cerca de 12 MB cada. Como a `gh-pages` é refeita num único commit, o histórico não acumula `.deb` antigos e o site fica bem abaixo do limite de 1 GB do Pages. Republicar uma versão com o mesmo conteúdo não muda nada. Com conteúdo diferente, o script recusa, porque quebraria quem já baixou os índices.

## Preparação (uma vez, pelo mantenedor)

### 1. Criar a chave de assinatura

Use uma chave só para o repositório apt, sem subchave de criptografia e sem validade. Uma chave que expira faz o `apt update` de todos falhar no dia seguinte. Gere num chaveiro separado:

```bash
export GNUPGHOME="$(mktemp -d)"
gpg --quick-gen-key "my-gui apt <105259247+JoaoVitorMirandaBandeira@users.noreply.github.com>" ed25519 sign never
gpg --list-secret-keys --keyid-format long     # anote a impressão digital
gpg --armor --export-secret-keys > my-gui-apt-private.asc
```

O `gpg` pede uma senha para a chave e grava um certificado de revogação em `$GNUPGHOME/openpgp-revocs.d/`. Guarde a chave privada, a senha e o certificado de revogação num cofre fora do computador. Depois apague o `$GNUPGHOME` temporário e o `.asc` local.

### 2. Cadastrar os secrets do Actions

Em **Settings → Secrets and variables → Actions → Secrets**:

| Secret | Conteúdo |
| --- | --- |
| `APT_GPG_PRIVATE_KEY` | o conteúdo de `my-gui-apt-private.asc`, de `-----BEGIN PGP PRIVATE KEY BLOCK-----` até `-----END ...` |
| `APT_GPG_PASSPHRASE` | a senha da chave (deixe sem cadastrar se a chave não tiver senha) |

Pela linha de comando:

```bash
gh secret set APT_GPG_PRIVATE_KEY < my-gui-apt-private.asc
gh secret set APT_GPG_PASSPHRASE
```

A variável `MYGUI_RELEASE_PUBLIC_KEY`, da chave Ed25519 das releases, já existe e também é usada aqui. A chave pública GPG não precisa ser cadastrada: o script a exporta da chave privada e publica como `my-gui.gpg`.

### 3. Ativar o GitHub Pages

Depois da primeira publicação, que cria a branch `gh-pages`, vá em **Settings → Pages → Build and deployment**. Escolha **Deploy from a branch**, branch `gh-pages`, pasta `/ (root)`. Para criar a branch sem esperar uma release nova, rode o workflow à mão com a tag `v2.0.0`. O site fica em `https://joaovitormirandabandeira.github.io/mycli-gui/` em alguns minutos.

Confira com:

```bash
curl -fsSL https://joaovitormirandabandeira.github.io/mycli-gui/dists/stable/InRelease | head
```

## Trocar a chave

Evite trocar a chave: quem já instalou continua com a chave antiga em `/etc/apt/keyrings/my-gui.gpg` e passa a ver erro `NO_PUBKEY` no `apt update`. O script recusa assinar com uma chave diferente da publicada, a menos que a variável do repositório `APT_ALLOW_KEY_CHANGE` valha `1`. Se a chave vazar, revogue-a, gere outra e troque o secret. Cadastre `APT_ALLOW_KEY_CHANGE=1`, publique e apague a variável. Avise no README e nas notas da release que é preciso baixar o `my-gui.gpg` de novo.

## Testar localmente

Com uma chave descartável, sem tocar nos secrets reais:

```bash
export GNUPGHOME="$(mktemp -d)"
gpg --batch --passphrase '' --quick-gen-key "teste <teste@example.invalid>" ed25519 sign never
MYGUI_BIN=/usr/bin/true MYGUI_VERSION=2.0.1 tools/make-linux-deb.sh /tmp/apt-teste/debs
docker run --rm -v "$PWD:/repo:ro" -v /tmp/apt-teste:/s -w /repo \
  -e APT_GPG_PRIVATE_KEY="$(gpg --batch --pinentry-mode loopback --passphrase '' --armor --export-secret-keys)" \
  ubuntu:24.04 bash -c 'apt-get update -qq && apt-get install -y -qq apt-utils gnupg xz-utils >/dev/null &&
    tools/make-apt-repo.sh /s/site /s/debs/my-gui-v2.0.1-linux-amd64.deb'
```

Para testar a instalação, aponte um container `ubuntu:24.04` para `/tmp/apt-teste/site`, servido por HTTP ou como `URIs: file:/s/site`. Use o `my-gui.gpg` gerado no `Signed-By` e rode `apt-get update && apt-get install my-gui`.
