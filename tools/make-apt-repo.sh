#!/usr/bin/env bash
# Monta e assina o repositório apt do my-gui (#229), servido pelo GitHub Pages:
#
#   tools/make-apt-repo.sh <pasta-do-site> <arquivo.deb>...
#
# A pasta do site é o conteúdo atual da branch gh-pages (ou uma pasta vazia na primeira vez).
# Os .deb entram em pool/main/m/my-gui/, as versões mais antigas que APT_KEEP_VERSIONS saem, e os
# índices são refeitos do zero:
#
#   dists/stable/main/binary-amd64/Packages{,.gz,.xz}
#   dists/stable/{Release,InRelease,Release.gpg}
#   my-gui.gpg      chave pública (binária) para /etc/apt/keyrings/my-gui.gpg
#   my-gui.sources  fonte pronta para /etc/apt/sources.list.d/my-gui.sources
#   install.sh      instalador de uma linha (modelo em tools/apt-install.sh)
#   index.html      instruções de instalação
#
# Variáveis:
#   APT_GPG_PRIVATE_KEY   chave privada de assinatura, em ASCII armor (obrigatória)
#   APT_GPG_PASSPHRASE    senha da chave (opcional)
#   APT_KEEP_VERSIONS     quantas versões manter no pool (padrão: 10)
#   APT_REPO_URL          endereço público do repositório (padrão: o Pages do projeto)
#   APT_ALLOW_KEY_CHANGE  1 para aceitar uma chave diferente da já publicada em my-gui.gpg
#
# Precisa de dpkg-deb, apt-ftparchive (pacote apt-utils), gpg, gpgv, gzip e xz.
set -euo pipefail
umask 022

die() { echo "make-apt-repo: $*" >&2; exit 1; }

[ $# -ge 2 ] || die "uso: $0 <pasta-do-site> <arquivo.deb>..."
for cmd in dpkg dpkg-deb apt-ftparchive gpg gpgv gzip xz sha256sum cmp; do
  command -v "$cmd" >/dev/null || die "falta o comando '$cmd'"
done
: "${APT_GPG_PRIVATE_KEY:?configure APT_GPG_PRIVATE_KEY com a chave privada de assinatura}"
keep="${APT_KEEP_VERSIONS:-10}"
[[ $keep =~ ^[1-9][0-9]*$ ]] || die "APT_KEEP_VERSIONS inválido: $keep"
repo_url="${APT_REPO_URL:-https://joaovitormirandabandeira.github.io/mycli-gui}"

site="$1"
shift
mkdir -p "$site"
site="$(cd "$site" && pwd)"
pool_rel="pool/main/m/my-gui"
pool="$site/$pool_rel"
mkdir -p "$pool"

# 1. pool: um arquivo por versão, com o nome canônico do Debian
for deb in "$@"; do
  [ -f "$deb" ] || die "arquivo não encontrado: $deb"
  pkg="$(dpkg-deb -f "$deb" Package)"
  ver="$(dpkg-deb -f "$deb" Version)"
  arch="$(dpkg-deb -f "$deb" Architecture)"
  [ "$pkg" = my-gui ] || die "$deb é do pacote '$pkg', esperado my-gui"
  [ "$arch" = amd64 ] || die "$deb é para '$arch', esperado amd64"
  dest="$pool/${pkg}_${ver}_${arch}.deb"
  if [ -e "$dest" ]; then
    # Republicar a mesma versão com outro conteúdo quebraria quem já baixou os índices.
    cmp -s "$deb" "$dest" || die "a versão $ver já está no repositório com outro conteúdo"
    echo "já publicado: ${dest#"$site"/}"
  else
    install -m 644 "$deb" "$dest"
    echo "adicionado: ${dest#"$site"/}"
  fi
done

# 2. mantém só as APT_KEEP_VERSIONS mais novas (ordem de versões do Debian: 2.0.0~beta.1 < 2.0.0)
mapfile -t versions < <(for f in "$pool"/my-gui_*_amd64.deb; do dpkg-deb -f "$f" Version; done)
sorted=()
for v in "${versions[@]}"; do
  i=${#sorted[@]}
  while (( i > 0 )) && dpkg --compare-versions "${sorted[i-1]}" lt "$v"; do
    sorted[i]="${sorted[i-1]}"
    i=$((i - 1))
  done
  sorted[i]="$v"
done
for v in "${sorted[@]:keep}"; do
  rm -f "$pool/my-gui_${v}_amd64.deb"
  echo "removido (mais antigo que as $keep últimas): my-gui $v"
done
sorted=("${sorted[@]:0:keep}")

# 3. índices, refeitos do zero a partir do pool
release_tmp="$(mktemp)"
gnupg="$(mktemp -d)"
# Encerra o gpg-agent do chaveiro temporário para não deixar processo para trás.
trap 'GNUPGHOME="$gnupg" gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf "$gnupg" "$release_tmp" "$site/dists.new"' EXIT

# Monta em dists.new e só troca depois de assinar e conferir: uma falha não estraga o que já existe.
rm -rf "$site/dists.new"
dists="$site/dists.new/stable"
mkdir -p "$dists/main/binary-amd64"
(cd "$site" && apt-ftparchive packages "$pool_rel") > "$dists/main/binary-amd64/Packages"
gzip -9nk "$dists/main/binary-amd64/Packages"
xz -9k "$dists/main/binary-amd64/Packages"

apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=my-gui \
  -o APT::FTPArchive::Release::Label=my-gui \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures=amd64 \
  -o APT::FTPArchive::Release::Components=main \
  -o "APT::FTPArchive::Release::Description=my-gui: cliente MySQL/MariaDB leve e nativo" \
  release "$dists" > "$release_tmp"
mv "$release_tmp" "$dists/Release"
chmod 644 "$dists/Release"

# 4. assinatura, num chaveiro temporário que some ao final
export GNUPGHOME="$gnupg"
chmod 700 "$GNUPGHOME"
printf '%s\n' "$APT_GPG_PRIVATE_KEY" | gpg --batch --quiet --import
unset APT_GPG_PRIVATE_KEY
mapfile -t fprs < <(gpg --batch --with-colons --list-secret-keys | awk -F: '$1 == "sec" { getline; print $10 }')
[ ${#fprs[@]} -eq 1 ] || die "APT_GPG_PRIVATE_KEY deve conter exatamente uma chave secreta (tem ${#fprs[@]})"
fpr="${fprs[0]}"
# Trocar a chave quebra o `apt update` de quem já instalou: exige confirmação explícita.
if [ -s "$site/my-gui.gpg" ]; then
  published="$(gpg --batch --with-colons --show-keys "$site/my-gui.gpg" | awk -F: '$1 == "fpr" { print $10; exit }')"
  if [ "$published" != "$fpr" ] && [ "${APT_ALLOW_KEY_CHANGE:-}" != 1 ]; then
    die "a chave publicada ($published) difere da chave de assinatura ($fpr); use APT_ALLOW_KEY_CHANGE=1 se a troca for intencional"
  fi
fi
printf '%s' "${APT_GPG_PASSPHRASE:-}" > "$gnupg/passphrase"
sign=(gpg --batch --yes --pinentry-mode loopback --passphrase-file "$gnupg/passphrase"
  --local-user "$fpr" --digest-algo SHA512)
"${sign[@]}" --clearsign --output "$dists/InRelease" "$dists/Release"
"${sign[@]}" --armor --detach-sign --output "$dists/Release.gpg" "$dists/Release"
pubkey="$site/dists.new/my-gui.gpg"
gpg --batch --export "$fpr" > "$pubkey"
chmod 644 "$dists/InRelease" "$dists/Release.gpg" "$pubkey"

# Confere as duas assinaturas só com a chave pública publicada, como o apt faz.
gpgv --quiet --keyring "$pubkey" "$dists/InRelease" 2>/dev/null \
  || die "a assinatura de InRelease não confere com my-gui.gpg"
gpgv --quiet --keyring "$pubkey" "$dists/Release.gpg" "$dists/Release" 2>/dev/null \
  || die "a assinatura de Release.gpg não confere com my-gui.gpg"

mv "$pubkey" "$site/my-gui.gpg"
rm -rf "$site/dists"
mv "$site/dists.new" "$site/dists"

# 5. arquivos de instalação, página inicial e .nojekyll (o Pages serve tudo como está, sem Jekyll)
: > "$site/.nojekyll"
cat > "$site/my-gui.sources" <<SOURCES
Types: deb
URIs: $repo_url
Suites: stable
Components: main
Architectures: amd64
Signed-By: /etc/apt/keyrings/my-gui.gpg
SOURCES
template="$(dirname "$0")/apt-install.sh"
[ -f "$template" ] || die "modelo do instalador não encontrado: $template"
sed -e "s|@REPO_URL@|$repo_url|g" -e "s|@FINGERPRINT@|$fpr|g" "$template" > "$site/install.sh"
! grep -q '@[A-Z_]*@' "$site/install.sh" || die "sobrou marcador sem trocar em install.sh"
chmod 644 "$site/my-gui.sources" "$site/install.sh"

fpr_spaced="$(sed -E 's/(.{4})/\1 /g; s/ $//' <<< "$fpr")"
latest="${sorted[0]}"
cat > "$site/index.html" <<HTML
<!DOCTYPE html>
<html lang="pt-BR">
<head>
<meta charset="utf-8">
<title>my-gui: repositório apt</title>
<style>
body { font: 16px/1.5 system-ui, sans-serif; max-width: 46rem; margin: 2rem auto; padding: 0 1rem; color: #1f2328; }
pre { background: #f6f8fa; padding: 1rem; overflow-x: auto; border-radius: 6px; }
code { font-family: ui-monospace, monospace; }
</style>
</head>
<body>
<h1>my-gui: repositório apt</h1>
<p>Cliente MySQL/MariaDB leve e nativo para Ubuntu e Debian (amd64). Versão mais recente: <strong>${latest}</strong>.</p>
<p>Instale com um comando só:</p>
<pre><code>wget -qO- ${repo_url}/install.sh | sudo sh</code></pre>
<p>Depois disso, as versões novas chegam com <code>sudo apt update &amp;&amp; sudo apt upgrade</code>.</p>
<p>Prefere fazer à mão? São três linhas:</p>
<pre><code>sudo wget -qO /etc/apt/keyrings/my-gui.gpg ${repo_url}/my-gui.gpg
sudo wget -qO /etc/apt/sources.list.d/my-gui.sources ${repo_url}/my-gui.sources
sudo apt update &amp;&amp; sudo apt install my-gui</code></pre>
<p>Impressão digital da chave de assinatura: <code>${fpr_spaced}</code></p>
<p><a href="install.sh">Ver o instalador</a> · <a href="https://github.com/JoaoVitorMirandaBandeira/mycli-gui">Código-fonte e releases no GitHub</a></p>
</body>
</html>
HTML

echo "repositório pronto em $site (chave $fpr, ${#sorted[@]} versão(ões) no pool, máx. $keep)"
