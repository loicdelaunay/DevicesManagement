#!/usr/bin/env bash
# Construit le serveur Relais autonome pour Linux (binaires statiques musl) :
#   dist/relaisd-<version>-linux-x86_64.tar.gz   dist/relais-server_<version>-1_amd64.deb
#   dist/relaisd-<version>-linux-aarch64.tar.gz  dist/relais-server_<version>-1_arm64.deb
#   dist/SHA256SUMS-server
#
# Prérequis : cibles rustup *-unknown-linux-musl, zig (pip install ziglang), cargo-zigbuild, cargo-deb.
# Version : $RELAIS_VERSION, sinon celle du Cargo.toml.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=${RELAIS_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
export RELAIS_VERSION=$VERSION
DIST=dist
mkdir -p "$DIST"

for spec in x86_64-unknown-linux-musl:x86_64 aarch64-unknown-linux-musl:aarch64; do
    target=${spec%%:*}
    arch=${spec##*:}
    echo "==> relaisd $VERSION pour $target"
    cargo zigbuild --release --locked -p relais-server --bin relaisd --target "$target"

    name="relaisd-$VERSION-linux-$arch"
    stage="$DIST/$name"
    rm -rf "$stage"
    mkdir -p "$stage"
    install -m 755 "target/$target/release/relaisd" "$stage/relaisd"
    install -m 755 deploy/install.sh "$stage/install.sh"
    install -m 644 deploy/systemd/relaisd.service deploy/systemd/relaisd-update.service \
        deploy/systemd/relaisd-update.path deploy/systemd/relaisd-update.timer \
        deploy/config.example.toml "$stage/"
    install -m 644 LICENSE-MIT LICENSE-APACHE "$stage/"
    cat > "$stage/LISEZMOI.txt" <<TXT
Relais $VERSION — serveur autonome pour Linux ($arch, binaire statique)

Installation rapide (systemd) :
  sudo ./install.sh --public-address votre.domaine.fr:4433

Sans installation :
  ./relaisd --data-dir ./donnees init --public-address votre.domaine.fr:4433
  ./relaisd --data-dir ./donnees run
  ./relaisd --data-dir ./donnees pair

Ouvrez le port UDP 4433. Documentation : https://github.com/loicdelaunay/DevicesManagement
TXT
    tar -C "$DIST" -czf "$DIST/$name.tar.gz" "$name"
    rm -rf "$stage"

    cargo deb -p relais-server --target "$target" --no-build --no-strip \
        --deb-version "$VERSION-1" -o "$DIST/"
done

(cd "$DIST" && sha256sum relaisd-*.tar.gz relais-server_*.deb > SHA256SUMS-server)
ls -la "$DIST"
