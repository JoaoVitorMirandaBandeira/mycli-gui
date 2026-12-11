#!/usr/bin/env bash
# Monta o pacote da versão ponte (#47) no formato que o atualizador da v1 entende:
#   my-gui-X.Y.Z.tar.gz + .sha256, com bin/my, my-gui/server.py, my-gui/index.html,
#   my-gui/my-gui.svg e my-gui/VERSION (mais LICENSE e avisos, que o atualizador ignora).
#
#   tools/make-bridge.sh <pasta-de-saida> [versao]
#
# A versão padrão é a de poc/gpui/Cargo.toml e precisa ser final (X.Y.Z): é ela que a v1 compara
# com a sua. O binário da v2 NÃO entra aqui (a v1 só lê 5 arquivos de até 4 MB, 8 MB no total):
# o server.py da ponte baixa o pacote nativo da mesma release e confere o SHA-256.
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."
out="${1:?uso: tools/make-bridge.sh <pasta-de-saida> [versao]}"
ver="${2:-$(grep -m1 '^version = ' poc/gpui/Cargo.toml | cut -d'"' -f2)}"
[[ $ver =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "versão '$ver' não é final (X.Y.Z)" >&2; exit 1; }

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/my-gui" "$out"
install -m 755 bridge/bin/my "$stage/bin/my"
install -m 644 bridge/server.py "$stage/my-gui/server.py"
if [[ -n ${MYGUI_RELEASE_PUBLIC_KEY:-} ]]; then
  [[ $MYGUI_RELEASE_PUBLIC_KEY =~ ^[0-9a-f]{64}$ ]] || {
    echo 'A chave pública Ed25519 precisa ter 32 bytes em hexadecimal.' >&2
    exit 1
  }
  sed -i "s/^RELEASE_PUBLIC_KEY = ''$/RELEASE_PUBLIC_KEY = '$MYGUI_RELEASE_PUBLIC_KEY'/" "$stage/my-gui/server.py"
fi
install -m 644 bridge/index.html "$stage/my-gui/index.html"
install -m 644 my-gui/my-gui.svg "$stage/my-gui/my-gui.svg"
printf '%s\n' "$ver" > "$stage/my-gui/VERSION"
install -m 644 LICENSE THIRD-PARTY-NOTICES.md "$stage/"

# limites do atualizador da v1 (MAX_PACKAGE e 4 MB por arquivo)
for f in bin/my my-gui/server.py my-gui/index.html my-gui/my-gui.svg my-gui/VERSION; do
  [ "$(stat -c %s "$stage/$f")" -le 4000000 ] || { echo "$f passa de 4 MB" >&2; exit 1; }
done

pkg="my-gui-$ver.tar.gz"
# nomes sem "./", donos e datas fixos e gzip sem nome/hora: o mesmo conteúdo dá o mesmo pacote
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -cf - -C "$stage" \
  LICENSE THIRD-PARTY-NOTICES.md bin my-gui | gzip -9n > "$out/$pkg"
[ "$(stat -c %s "$out/$pkg")" -le 8000000 ] || { echo "$pkg passa de 8 MB" >&2; exit 1; }
(cd "$out" && sha256sum "$pkg" > "$pkg.sha256")
cat "$out/$pkg.sha256"
