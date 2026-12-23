#!/bin/sh
# Instala o my-gui pelo repositório apt do projeto (Ubuntu/Debian, amd64) com um comando só:
#
#   wget -qO- https://joaovitormirandabandeira.github.io/mycli-gui/install.sh | sudo sh
#
# Cadastra a chave em /etc/apt/keyrings/my-gui.gpg e a fonte em
# /etc/apt/sources.list.d/my-gui.sources e instala o pacote. Depois disso,
# `sudo apt update && sudo apt upgrade` traz as versões novas.
#
# Para desfazer:
#   sudo apt remove my-gui
#   sudo rm /etc/apt/keyrings/my-gui.gpg /etc/apt/sources.list.d/my-gui.sources
#
# Modelo: tools/make-apt-repo.sh troca https://joaovitormirandabandeira.github.io/mycli-gui e 03CB7623EF0AC0583715E9ED833F2CFC757D8930 ao publicar no Pages (#229).
set -eu

repo='https://joaovitormirandabandeira.github.io/mycli-gui'
fingerprint='03CB7623EF0AC0583715E9ED833F2CFC757D8930'

fail() {
  echo "my-gui: $*" >&2
  exit 1
}

[ "$(id -u)" -eq 0 ] || fail "rode como administrador: wget -qO- $repo/install.sh | sudo sh"
command -v apt-get >/dev/null 2>&1 || fail "este instalador é para Ubuntu e Debian (apt)"
arch="$(dpkg --print-architecture)"
[ "$arch" = amd64 ] || fail "por enquanto só há pacote para amd64 (esta máquina: $arch)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
key="$work/my-gui.gpg"
if command -v wget >/dev/null 2>&1; then
  wget -qO "$key" "$repo/my-gui.gpg"
elif command -v curl >/dev/null 2>&1; then
  curl -fsSL -o "$key" "$repo/my-gui.gpg"
else
  fail "precisa de wget ou curl"
fi

# Com o gpg disponível, confere se a chave baixada é a do projeto.
if command -v gpg >/dev/null 2>&1; then
  got="$(GNUPGHOME="$work" gpg --batch --with-colons --show-keys "$key" 2>/dev/null \
    | awk -F: '$1 == "fpr" { print $10; exit }')"
  [ "$got" = "$fingerprint" ] || fail "a chave baixada (${got:-ilegível}) não é a do projeto ($fingerprint)"
fi

install -d -m 0755 /etc/apt/keyrings
install -m 0644 "$key" /etc/apt/keyrings/my-gui.gpg
cat > /etc/apt/sources.list.d/my-gui.sources <<EOF
Types: deb
URIs: $repo
Suites: stable
Components: main
Architectures: amd64
Signed-By: /etc/apt/keyrings/my-gui.gpg
EOF
chmod 0644 /etc/apt/sources.list.d/my-gui.sources

echo "my-gui: repositório cadastrado, instalando…"
apt-get update
apt-get install -y my-gui

echo
echo "Pronto: abra o my-gui pelo menu de aplicativos ou rode 'my-gui'."
echo "As versões novas chegam com: sudo apt update && sudo apt upgrade"
