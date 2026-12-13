#!/usr/bin/env bash
# Paquets de l'application de bureau Linux (architecture de la machine) :
#   dist/Relais-<version>-linux-<arch>.tar.gz  binaire, icônes, raccourci, install.sh
#   dist/Relais-<version>-linux-<arch>.deb     Debian/Ubuntu (si cargo-deb est installé)
set -euo pipefail
cd "$(dirname "$0")/../.."

version=${RELAIS_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
arch=$(uname -m)
name="Relais-$version-linux-$arch"
mkdir -p dist

cargo build --release --locked -p relais-desktop

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
stage="$work/$name"
mkdir -p "$stage"
install -m 755 target/release/relais-desktop "$stage/relais-desktop"
install -m 755 deploy/linux/install-desktop.sh "$stage/install.sh"
install -m 644 deploy/linux/relais.desktop "$stage/relais.desktop"
install -m 644 assets/icon/relais.svg "$stage/relais.svg"
install -m 644 assets/icon/relais-256.png "$stage/relais.png"
cp LICENSE-MIT LICENSE-APACHE "$stage/" 2>/dev/null || true
tar -C "$work" -czf "dist/$name.tar.gz" "$name"
echo "dist/$name.tar.gz"

if command -v cargo-deb >/dev/null 2>&1; then
    cargo deb -p relais-desktop --no-build --deb-version "$version" -o "dist/$name.deb"
    echo "dist/$name.deb"
fi
