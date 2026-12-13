#!/bin/sh
# Installation de l'application de bureau Relais pour Linux, depuis l'archive.
#
#   ./install.sh               pour l'utilisateur courant (~/.local, sans droits admin)
#   sudo ./install.sh --system pour tous les utilisateurs (/usr/local)
#   ./install.sh --uninstall   désinstallation (ajoutez --system si installé ainsi)
#
# Le lancement automatique à l'ouverture de session se règle dans l'application
# (Paramètres › Démarrage).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
system=false
uninstall=false
for arg in "$@"; do
    case "$arg" in
        --system) system=true ;;
        --uninstall) uninstall=true ;;
        -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
        *) echo "option inconnue : $arg" >&2; exit 2 ;;
    esac
done

if $system; then
    prefix=/usr/local
else
    prefix=$HOME/.local
fi
bin=$prefix/bin
apps=$prefix/share/applications
icons=$prefix/share/icons/hicolor

refresh() {
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$apps" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$icons" 2>/dev/null || true
}

if $uninstall; then
    rm -f "$bin/relais-desktop" "$apps/relais.desktop" \
        "$icons/scalable/apps/relais.svg" "$icons/256x256/apps/relais.png"
    refresh
    echo "Relais désinstallé (les données restent dans ~/.local/share/relais)."
    exit 0
fi

mkdir -p "$bin" "$apps" "$icons/scalable/apps" "$icons/256x256/apps"
install -m 755 "$here/relais-desktop" "$bin/relais-desktop"
install -m 644 "$here/relais.desktop" "$apps/relais.desktop"
install -m 644 "$here/relais.svg" "$icons/scalable/apps/relais.svg"
install -m 644 "$here/relais.png" "$icons/256x256/apps/relais.png"
refresh

echo "Relais est installé dans $bin."
case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "Ajoutez $bin à votre PATH pour lancer « relais-desktop » depuis un terminal." ;;
esac
echo "Lancez-le depuis le menu des applications (« Relais »)."
