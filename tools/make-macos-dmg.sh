#!/usr/bin/env bash
# Monta o app da v2 para macOS (Apple Silicon) e o empacota num .dmg (#28):
#   my-gui-vX.Y.Z[-pre]-macos-arm64.dmg + .sha256, com my-gui.app, um atalho para Aplicativos
#   e um LEIA-ME sobre o aviso do Gatekeeper.
#
#   tools/make-macos-dmg.sh [pasta-de-saida]        (padrão: dist)
#
# Variáveis opcionais:
#   MYGUI_BIN=<caminho>        usa esse binário em vez de compilar (precisa ser arm64)
#   MYGUI_BUNDLE_ID=<id>       identificador do app (padrão: io.github.joaovitormirandabandeira.mygui)
#
# Só roda no macOS (usa hdiutil, codesign, iconutil e sips, que vêm com o sistema, e o swift do
# Command Line Tools para desenhar o ícone). A assinatura é ad-hoc, sem conta Apple Developer:
# o app não é notarizado, então quem baixar o .dmg vê o aviso do Gatekeeper na 1ª abertura (o
# LEIA-ME dentro do .dmg explica como liberar).
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."

[ "$(uname -s)" = Darwin ] || { echo "este script só roda no macOS" >&2; exit 1; }
for cmd in cargo hdiutil codesign iconutil sips plutil shasum swift lipo; do
  command -v "$cmd" >/dev/null || { echo "falta o comando '$cmd' (instale o Xcode Command Line Tools: xcode-select --install)" >&2; exit 1; }
done

out="${1:-dist}"
ver="$(grep -m1 '^version = ' poc/gpui/Cargo.toml | cut -d'"' -f2)"
[[ $ver =~ ^([0-9]+\.[0-9]+\.[0-9]+)(-[0-9A-Za-z.]+)?$ ]] || { echo "versão '$ver' inválida em poc/gpui/Cargo.toml" >&2; exit 1; }
short_ver="${BASH_REMATCH[1]}" # o Finder só aceita X.Y.Z em CFBundleShortVersionString
bundle_id="${MYGUI_BUNDLE_ID:-io.github.joaovitormirandabandeira.mygui}"
app_name="my-gui"
triple="aarch64-apple-darwin"

# target/ compartilhado entre worktrees (.cargo/config.toml): pergunte ao cargo onde ele fica
target_dir="$(cd poc/gpui && cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
[ -n "$target_dir" ] || { echo "não consegui descobrir o target/ do cargo" >&2; exit 1; }

# 1. binário (perfil dist, o mesmo do pacote Linux)
if [ -n "${MYGUI_BIN:-}" ]; then
  bin="$MYGUI_BIN"
elif [ "$(uname -m)" = arm64 ]; then
  # no Mac Apple Silicon o host já é arm64: sem --target, reaproveita o target/dist do dia a dia
  (cd poc/gpui && cargo build --locked --profile dist)
  bin="$target_dir/dist/my-gui"
else
  rustup target list --installed | grep -qx "$triple" || { echo "rode antes: rustup target add $triple" >&2; exit 1; }
  (cd poc/gpui && cargo build --locked --profile dist --target "$triple")
  bin="$target_dir/$triple/dist/my-gui"
fi
[ -x "$bin" ] || { echo "binário não encontrado: $bin" >&2; exit 1; }
[ "$(lipo -archs "$bin")" = arm64 ] || { echo "$bin não é arm64 ($(lipo -archs "$bin"))" >&2; exit 1; }

# 2. ícone: desenhar o SVG leva ~30 s, então o .icns fica em cache no target/ até o SVG mudar
svg="my-gui/my-gui.svg"
icon_cache="$target_dir/macos-icon"
svg_sum="$(cat "$svg" tools/macos/render-icon.swift | shasum -a 256 | cut -d' ' -f1)"
icns="$icon_cache/AppIcon-$svg_sum.icns"
if [ ! -s "$icns" ]; then
  echo "desenhando o ícone a partir de $svg..."
  mkdir -p "$icon_cache"
  rm -f "$icon_cache"/AppIcon-*.icns
  iconset="$(mktemp -d)/AppIcon.iconset"
  mkdir -p "$iconset"
  swift tools/macos/render-icon.swift "$svg" "$iconset/icon_512x512@2x.png" 1024
  for s in 16 32 128 256 512; do
    sips -z "$s" "$s" "$iconset/icon_512x512@2x.png" --out "$iconset/icon_${s}x${s}.png" >/dev/null
    [ "$s" = 512 ] || sips -z $((s * 2)) $((s * 2)) "$iconset/icon_512x512@2x.png" --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
  done
  iconutil -c icns "$iconset" -o "$icon_cache/tmp-$$.icns" # o iconutil exige a extensão .icns
  mv "$icon_cache/tmp-$$.icns" "$icns"
  rm -rf "$(dirname "$iconset")"
fi

# 3. bundle .app
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
app="$stage/$app_name.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$bin" "$app/Contents/MacOS/my-gui"
install -m 644 "$icns" "$app/Contents/Resources/AppIcon.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>pt-BR</string>
  <key>CFBundleDisplayName</key><string>$app_name</string>
  <key>CFBundleExecutable</key><string>my-gui</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$app_name</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$short_ver</string>
  <key>CFBundleVersion</key><string>$ver</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-only</string>
</dict>
</plist>
PLIST
plutil -lint -s "$app/Contents/Info.plist"
install -m 644 LICENSE THIRD-PARTY-NOTICES.md "$app/Contents/Resources/"

# assinatura ad-hoc do bundle inteiro (amarra Info.plist e recursos ao binário); sem ela o
# macOS em Apple Silicon recusa abrir o app ("está danificado")
if [[ -n ${MYGUI_MACOS_SIGN_ID:-} ]]; then
  codesign --force --sign "$MYGUI_MACOS_SIGN_ID" --keychain "${MYGUI_MACOS_KEYCHAIN:?}" --options runtime --timestamp "$app"
else
  codesign --force --sign - --timestamp=none "$app"
fi
codesign --verify --strict "$app"

# 4. .dmg com o app, atalho para Aplicativos e LEIA-ME
ln -s /Applications "$stage/Aplicativos"
printf '%s\n' \
  "my-gui v$ver para macOS (Apple Silicon, macOS 11+)" \
  "" \
  "Instalação: arraste my-gui.app para a pasta Aplicativos." \
  "" \
  "As conexões ficam em ~/.myclirc, como na v1." \
  > "$stage/LEIA-ME.txt"

if [[ -z ${MYGUI_MACOS_SIGN_ID:-} ]]; then
  printf '%s\n' \
    "O app não é notarizado pela Apple, então na 1ª abertura o macOS avisa que não pode verificá-lo." \
    "Para liberar, faça UMA destas opções:" \
    "  - Abra o app uma vez, feche o aviso e vá em Ajustes do Sistema > Privacidade e Segurança >" \
    "    \"Abrir Mesmo Assim\"; ou" \
    "  - No Terminal: xattr -dr com.apple.quarantine /Applications/my-gui.app" \
    "" \
    >> "$stage/LEIA-ME.txt"
fi

mkdir -p "$out"
dmg="my-gui-v$ver-macos-arm64.dmg"
rm -f "$out/$dmg" "$out/$dmg.sha256"
# o hdiutil às vezes falha à toa com "Resource busy" (comum nos runners do GitHub): tenta de novo
for try in 1 2 3; do
  hdiutil create -quiet -volname "my-gui $ver" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$out/$dmg" && break
  [ "$try" = 3 ] && { echo "hdiutil falhou 3 vezes" >&2; exit 1; }
  echo "hdiutil falhou (tentativa $try), tentando de novo..." >&2
  sleep 5
done
(cd "$out" && shasum -a 256 "$dmg" > "$dmg.sha256")
cat "$out/$dmg.sha256"
echo "pronto: $out/$dmg ($(du -h "$out/$dmg" | cut -f1 | tr -d ' '))"
