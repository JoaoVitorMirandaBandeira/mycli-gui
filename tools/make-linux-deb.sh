#!/usr/bin/env bash
# Empacota o app da v2 para Linux (amd64) num pacote .deb (#28):
#   my-gui-vX.Y.Z[-pre]-linux-amd64.deb + .sha256, com /usr/bin/my-gui, atalho .desktop
#   (StartupWMClass=my-gui), ícone SVG em hicolor e arquivos de licença em /usr/share/doc/my-gui.
#
#   tools/make-linux-deb.sh [pasta-de-saida]        (padrão: dist)
#
# Variáveis opcionais:
#   MYGUI_BIN=<caminho>        usa esse binário em vez de compilar (precisa ser ELF x86-64)
#   MYGUI_VERSION=<versao>     sobrescreve a versão lida de poc/gpui/Cargo.toml
#
# Só roda no Linux com dpkg-deb (já presente no Debian/Ubuntu). Sem scripts de manutenção
# (postinst/postrm): os triggers do dpkg atualizam o cache de ícones e .desktop sozinhos.
set -euo pipefail
umask 022

orig_pwd="$PWD"
cd "$(dirname "$0")/.."

[ "$(uname -s)" = Linux ] || { echo "este script só roda no Linux" >&2; exit 1; }
for cmd in dpkg-deb sha256sum install du od tr; do
  command -v "$cmd" >/dev/null || { echo "falta o comando '$cmd'" >&2; exit 1; }
done

out="${1:-dist}"
ver="${MYGUI_VERSION:-$(grep -m1 '^version = ' poc/gpui/Cargo.toml | cut -d'"' -f2)}"
[[ $ver =~ ^([0-9]+\.[0-9]+\.[0-9]+)(-[0-9A-Za-z.]+)?$ ]] || {
  echo "versão '$ver' inválida (esperado X.Y.Z ou X.Y.Z-pre)" >&2
  exit 1
}
# No Debian, '-' inicia revisão de empacotamento e ordena DEPOIS da final (2.0.0-alpha.1 > 2.0.0);
# '~' ordena ANTES (2.0.0~alpha.1 < 2.0.0), permitindo atualizar da prévia para a final pelo apt/dpkg.
deb_ver="${ver/-/\~}"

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

# 2. árvore do pacote
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
pkg_root="$stage/my-gui"

install -d -m 755 \
  "$pkg_root/DEBIAN" \
  "$pkg_root/usr/bin" \
  "$pkg_root/usr/share/applications" \
  "$pkg_root/usr/share/icons/hicolor/scalable/apps" \
  "$pkg_root/usr/share/doc/my-gui"

install -m 755 "$bin" "$pkg_root/usr/bin/my-gui"
install -m 644 my-gui/my-gui.svg "$pkg_root/usr/share/icons/hicolor/scalable/apps/my-gui.svg"
install -m 644 LICENSE "$pkg_root/usr/share/doc/my-gui/LICENSE"
install -m 644 THIRD-PARTY-NOTICES.md "$pkg_root/usr/share/doc/my-gui/THIRD-PARTY-NOTICES.md"

cat > "$pkg_root/usr/share/doc/my-gui/copyright" <<'COPY'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: my-gui
Source: https://github.com/JoaoVitorMirandaBandeira/mycli-gui

Files: *
Copyright: João Vitor Miranda Bandeira
License: GPL-3.0-only
 Veja o texto completo da licença em /usr/share/doc/my-gui/LICENSE
 (ou /usr/share/common-licenses/GPL-3) e avisos de terceiros em
 /usr/share/doc/my-gui/THIRD-PARTY-NOTICES.md.
COPY
chmod 644 "$pkg_root/usr/share/doc/my-gui/copyright"

# StartupWMClass combina com app_id "my-gui" em poc/gpui/crates/mygui/src/main.rs.
# Exec chama /usr/bin/my-gui direto (sem script wrapper nem processo intermediário).
cat > "$pkg_root/usr/share/applications/my-gui.desktop" <<'DESK'
[Desktop Entry]
Type=Application
Name=my-gui
GenericName=Cliente MySQL
Comment=Cliente MySQL/MariaDB leve e nativo
Exec=/usr/bin/my-gui
Icon=my-gui
Terminal=false
Categories=Development;Database;
Keywords=mysql;mariadb;sql;database;banco;
StartupWMClass=my-gui
DESK
chmod 644 "$pkg_root/usr/share/applications/my-gui.desktop"

if command -v desktop-file-validate >/dev/null; then
  desktop-file-validate "$pkg_root/usr/share/applications/my-gui.desktop"
fi

installed_kib="$(du -sk "$pkg_root/usr" | cut -f1)"

cat > "$pkg_root/DEBIAN/control" <<CTRL
Package: my-gui
Version: $deb_ver
Section: database
Priority: optional
Architecture: amd64
Installed-Size: $installed_kib
Maintainer: João Vitor <105259247+JoaoVitorMirandaBandeira@users.noreply.github.com>
Homepage: https://github.com/JoaoVitorMirandaBandeira/mycli-gui
Depends: libc6 (>= 2.35), libgcc-s1, libxcb1, libxkbcommon0, libxkbcommon-x11-0
Recommends: libfontconfig1, libvulkan1
Suggests: mycli
Description: Cliente MySQL/MariaDB leve e nativo (v2)
 Interface gráfica nativa em Rust + GPUI para MySQL e MariaDB,
 compatível com as conexões salvas em ~/.myclirc do mycli.
CTRL
chmod 644 "$pkg_root/DEBIAN/control"

# 3. empacotamento (.deb + .sha256)
# Nome sem '~' (o GitHub Releases substitui '~' por '.' em nomes de assets, o que quebraria o .sha256);
# dentro de DEBIAN/control vai o deb_ver com '~' conforme a política do Debian.
mkdir -p "$out"
deb="my-gui-v$ver-linux-amd64.deb"
rm -f "$out/$deb" "$out/$deb.sha256"
dpkg-deb --root-owner-group -Zxz --build "$pkg_root" "$out/$deb" >/dev/null
(cd "$out" && sha256sum "$deb" > "$deb.sha256")
cat "$out/$deb.sha256"
echo "pronto: $out/$deb ($(du -h "$out/$deb" | cut -f1 | tr -d ' '))"
