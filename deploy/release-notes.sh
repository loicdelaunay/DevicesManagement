#!/usr/bin/env bash
# Notes de version : changements depuis le tag précédent, téléchargements, installation.
#   deploy/release-notes.sh v0.2.0 v0.1.0 > notes.md
set -euo pipefail
tag=$1
previous=${2:-}
repo=${GITHUB_REPOSITORY:-loicdelaunay/DevicesManagement}
owner=$(printf '%s' "${repo%%/*}" | tr '[:upper:]' '[:lower:]')
range=HEAD
[ -n "$previous" ] && range="$previous..HEAD"

section() {
    local title=$1 pattern=$2 lines
    lines=$(git log --no-merges --format='%s (%h)' "$range" | grep -E "$pattern" || true)
    if [ -n "$lines" ]; then
        echo "### $title"
        printf '%s\n' "$lines" | sed -E 's/^[a-z]+(\([^)]*\))?!?: */- /'
        echo
    fi
}

echo "## Relais ${tag#v}"
echo
section "Nouveautés" '^feat(\([^)]*\))?!?:'
section "Corrections" '^fix(\([^)]*\))?!?:'
others=$(git log --no-merges --format='%s (%h)' "$range" | grep -vE '^(feat|fix)(\([^)]*\))?!?:' || true)
if [ -n "$others" ]; then
    echo "### Autres changements"
    printf '%s\n' "$others" | sed -E 's/^/- /'
    echo
fi
cat <<MD
## Téléchargements

| Plateforme | Fichier |
|---|---|
| Windows (installateur) | \`Relais-${tag#v}-windows-x64-setup.exe\` |
| Windows (portable) | \`Relais-${tag#v}-windows-x64-portable.zip\` |
| macOS (Apple Silicon et Intel) | \`Relais-${tag#v}-macos-universal.dmg\` |
| Linux (archive, sans droits admin) | \`Relais-${tag#v}-linux-x86_64.tar.gz\` |
| Linux (Debian/Ubuntu) | \`Relais-${tag#v}-linux-x86_64.deb\` |
| Android | \`Relais-${tag#v}-android.apk\` |
| Serveur Linux x86_64 / arm64 | \`relaisd-${tag#v}-linux-x86_64.tar.gz\`, \`relaisd-${tag#v}-linux-aarch64.tar.gz\` |
| Serveur Debian/Ubuntu | \`relais-server_${tag#v}-1_amd64.deb\`, \`relais-server_${tag#v}-1_arm64.deb\` |
| Serveur Docker | \`ghcr.io/${owner}/relais-server:${tag#v}\` |

Seules les plateformes demandées pour cette version sont présentes. Sommes de contrôle : \`SHA256SUMS\`.

## Installation rapide

- **Serveur** : \`tar xzf relaisd-*-linux-x86_64.tar.gz && cd relaisd-* && sudo ./install.sh --public-address votre.domaine.fr:4433\`
  puis \`sudo -u relais relaisd pair\` (ou bouton « Ajouter » d'un ordinateur déjà appairé).
- **Ordinateur** : installez puis collez le lien d'appairage dans l'écran d'accueil
  (Linux : \`tar xzf Relais-*-linux-x86_64.tar.gz && cd Relais-* && ./install.sh\`, ou le paquet .deb).
- **Android** : installez l'APK (sources inconnues autorisées), appairez avec le QR code, puis accordez les
  autorisations dans Paramètres (et « Autoriser les paramètres restreints » si l'accès aux notifications est grisé).

> Builds non signés tant que les certificats ne sont pas configurés : Windows SmartScreen et macOS Gatekeeper
> demandent une confirmation au premier lancement (macOS : clic droit › Ouvrir).
MD
