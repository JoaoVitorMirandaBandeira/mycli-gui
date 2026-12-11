#!/usr/bin/env bash
# Gera o DMG ad-hoc por padrão. NOTARIZE_MACOS=true exige Developer ID e notarização.
set -euo pipefail
umask 077
if [[ ${NOTARIZE_MACOS:-false} != true ]]; then
    bash tools/make-macos-dmg.sh dist
else
    : "${MACOS_SIGN_P12:?configure MACOS_SIGN_P12}"
    : "${MACOS_SIGN_PASSWORD:?configure MACOS_SIGN_PASSWORD}"
    : "${MACOS_SIGN_ID:?configure MACOS_SIGN_ID}"
    : "${MACOS_NOTARY_KEY:?configure MACOS_NOTARY_KEY}"
    : "${MACOS_NOTARY_KEY_ID:?configure MACOS_NOTARY_KEY_ID}"
    : "${MACOS_NOTARY_ISSUER:?configure MACOS_NOTARY_ISSUER}"
    work="$(mktemp -d)"
    keychain="$work/build.keychain-db"
    cleanup() {
        security delete-keychain "$keychain" >/dev/null 2>&1 || true
        rm -rf "$work"
    }
    trap cleanup EXIT
    password="$(openssl rand -hex 32)"
    printf '%s' "$MACOS_SIGN_P12" | base64 -D > "$work/sign.p12"
    printf '%s\n' "$MACOS_NOTARY_KEY" > "$work/notary.p8"
    unset MACOS_SIGN_P12 MACOS_NOTARY_KEY
    security create-keychain -p "$password" "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    security import "$work/sign.p12" -k "$keychain" -P "$MACOS_SIGN_PASSWORD" -T /usr/bin/codesign
    unset MACOS_SIGN_PASSWORD
    security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
    MYGUI_MACOS_SIGN_ID="$MACOS_SIGN_ID" MYGUI_MACOS_KEYCHAIN="$keychain" bash tools/make-macos-dmg.sh dist
    dmg="$(find dist -maxdepth 1 -name 'my-gui-*-macos-arm64.dmg' -type f)"
    xcrun notarytool submit "$dmg" --key "$work/notary.p8" --key-id "$MACOS_NOTARY_KEY_ID" --issuer "$MACOS_NOTARY_ISSUER" --wait
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
    (cd dist && shasum -a 256 "${dmg##*/}" > "${dmg##*/}.sha256")
fi
dmg="$(find dist -maxdepth 1 -name 'my-gui-*-macos-arm64.dmg' -type f)"
hdiutil verify "$dmg"
mount="$(mktemp -d)"
trap 'hdiutil detach "$mount" -quiet >/dev/null 2>&1 || true; rmdir "$mount"; if declare -f cleanup >/dev/null; then cleanup; fi' EXIT
hdiutil attach "$dmg" -readonly -nobrowse -mountpoint "$mount" -quiet
app="$mount/my-gui.app"
codesign --verify --strict --deep "$app"
"$app/Contents/MacOS/my-gui" --version
