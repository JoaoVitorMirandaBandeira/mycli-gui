#!/usr/bin/env bash
# Assina os manifestos SHA-256 da release com a chave Ed25519 de publicação.
set -euo pipefail
umask 077
: "${MYGUI_RELEASE_PRIVATE_KEY:?configure o secret MYGUI_RELEASE_PRIVATE_KEY}"
: "${MYGUI_RELEASE_PUBLIC_KEY:?configure a variável MYGUI_RELEASE_PUBLIC_KEY}"
[[ $MYGUI_RELEASE_PUBLIC_KEY =~ ^[0-9a-f]{64}$ ]] || exit 1
[[ $# -gt 0 ]] || exit 1
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
printf '%s\n' "$MYGUI_RELEASE_PRIVATE_KEY" > "$work/key.pem"
unset MYGUI_RELEASE_PRIVATE_KEY
public_der="$(openssl pkey -in "$work/key.pem" -pubout -outform DER | od -An -v -tx1 | tr -d ' \n')"
if [[ $public_der != "302a300506032b6570032100$MYGUI_RELEASE_PUBLIC_KEY" ]]; then
    echo 'A chave privada de release não corresponde à chave pública configurada.' >&2
    exit 1
fi
for checksum in "$@"; do
    openssl pkeyutl -sign -inkey "$work/key.pem" -rawin -in "$checksum" -out "$work/signature"
    od -An -v -tx1 "$work/signature" | tr -d ' \n' > "$checksum.sig"
    printf '\n' >> "$checksum.sig"
done
