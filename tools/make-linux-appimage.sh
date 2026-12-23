#!/usr/bin/env bash
# Empacota o app da v2 para Linux (x86-64) num AppImage (#28):
#   my-gui-vX.Y.Z[-pre]-linux-x86_64.AppImage + .sha256, com AppRun apontando direto para o
#   binário, atalho .desktop, ícone SVG e as licenças dentro do AppDir.
#
#   tools/make-linux-appimage.sh [pasta-de-saida]        (padrão: dist)
#
# Variáveis opcionais:
#   MYGUI_BIN=<caminho>        usa esse binário em vez de compilar (precisa ser ELF x86-64)
#   MYGUI_VERSION=<versao>     sobrescreve a versão lida de poc/gpui/Cargo.toml
#
# Baixa o appimagetool e o runtime em versões fixas por HTTPS e confere o SHA-256 antes de
# executar qualquer um dos dois. Não usa o ramo "continuous".
set -euo pipefail
umask 022

orig_pwd="$PWD"
cd "$(dirname "$0")/.."

[ "$(uname -s)" = Linux ] || { echo "este script só roda no Linux" >&2; exit 1; }
for cmd in curl sha256sum install od tr sed ln du; do
  command -v "$cmd" >/dev/null || { echo "falta o comando '$cmd'" >&2; exit 1; }
done

out="${1:-dist}"
ver="${MYGUI_VERSION:-$(grep -m1 '^version = ' poc/gpui/Cargo.toml | cut -d'"' -f2)}"
[[ $ver =~ ^([0-9]+\.[0-9]+\.[0-9]+)(-[0-9A-Za-z.]+)?$ ]] || {
  echo "versão '$ver' inválida (esperado X.Y.Z ou X.Y.Z-pre)" >&2
  exit 1
}

# 1. binário (perfil dist, o mesmo do pacote .tar.xz)
if [ -n "${MYGUI_BIN:-}" ]; then
  bin="$MYGUI_BIN"
  if [ ! -e "$bin" ] && [ -e "$orig_pwd/$bin" ]; then
    bin="$orig_pwd/$bin"
  fi
else
  command -v cargo >/dev/null || { echo "falta o comando 'cargo' (ou informe MYGUI_BIN)" >&2; exit 1; }
  [ "$(uname -m)" = x86_64 ] || { echo "host $(uname -m): informe MYGUI_BIN x86-64" >&2; exit 1; }
  target_dir="$(cd poc/gpui && cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
  [ -n "$target_dir" ] || { echo "não consegui descobrir o target/ do cargo" >&2; exit 1; }
  (cd poc/gpui && cargo build --locked --profile dist)
  bin="$target_dir/dist/my-gui"
fi

[ -f "$bin" ] && [ -x "$bin" ] || { echo "binário executável não encontrado: $bin" >&2; exit 1; }

# Confere cabeçalho ELF64 little-endian x86-64 (bytes 0..5 = 7f454c460201, bytes 18..19 = 3e00)
elf_hdr="$(od -An -tx1 -N20 "$bin" | tr -d ' \n\t')"
if [[ ! "$elf_hdr" == 7f454c460201????????????????????????3e00 ]]; then
  echo "$bin não é um binário ELF x86-64 válido" >&2
  exit 1
fi

# 2. ferramentas fixas, baixadas por HTTPS e conferidas por SHA-256 antes de executar
appimagetool_url="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"
appimagetool_sha256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
runtime_url="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
runtime_sha256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

download() {
  local url="$1" dest="$2" label="$3"
  if ! curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 -o "$dest" "$url"; then
    echo "falha ao baixar $label de $url (precisa de acesso HTTPS ao GitHub)" >&2
    exit 1
  fi
}

verify_sha256() {
  local file="$1" expected="$2" label="$3" actual
  actual="$(sha256sum "$file" | cut -d' ' -f1)"
  if [ "$actual" != "$expected" ]; then
    echo "SHA-256 de $label não confere (esperado $expected, obtido $actual)" >&2
    exit 1
  fi
}

download "$appimagetool_url" "$stage/appimagetool" "appimagetool"
verify_sha256 "$stage/appimagetool" "$appimagetool_sha256" "appimagetool"
download "$runtime_url" "$stage/runtime" "runtime"
verify_sha256 "$stage/runtime" "$runtime_sha256" "runtime"
chmod 755 "$stage/appimagetool"

# 3. árvore do AppDir. AppRun é link simbólico direto para o binário (sem processo intermediário).
appdir="$stage/my-gui.AppDir"
install -d -m 755 "$appdir/usr/bin" "$appdir/usr/share/doc/my-gui"
install -m 755 "$bin" "$appdir/usr/bin/my-gui"
ln -s usr/bin/my-gui "$appdir/AppRun"
sed 's|@EXEC@|my-gui|' my-gui/my-gui.desktop.in > "$appdir/my-gui.desktop"
chmod 644 "$appdir/my-gui.desktop"
install -m 644 my-gui/my-gui.svg "$appdir/my-gui.svg"
install -m 644 LICENSE "$appdir/usr/share/doc/my-gui/LICENSE"
install -m 644 THIRD-PARTY-NOTICES.md "$appdir/usr/share/doc/my-gui/THIRD-PARTY-NOTICES.md"

if command -v desktop-file-validate >/dev/null; then
  desktop-file-validate "$appdir/my-gui.desktop"
fi

# 4. empacotamento (.AppImage + .sha256)
mkdir -p "$out"
appimage="my-gui-v$ver-linux-x86_64.AppImage"
rm -f "$out/$appimage" "$out/$appimage.sha256"
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$stage/appimagetool" \
  --no-appstream --runtime-file "$stage/runtime" "$appdir" "$out/$appimage"
(cd "$out" && sha256sum "$appimage" > "$appimage.sha256")
cat "$out/$appimage.sha256"
echo "pronto: $out/$appimage ($(du -h "$out/$appimage" | cut -f1 | tr -d ' '))"
