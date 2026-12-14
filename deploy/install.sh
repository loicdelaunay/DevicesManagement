#!/bin/sh
# Installation du serveur Relais à partir du binaire autonome (sans Docker).
#
#   sudo ./install.sh --public-address relais.mondomaine.fr:4433 [--name "Serveur maison"] [--port 4433]
#   sudo ./install.sh --uninstall          # retire le service et le binaire (garde les données)
#
# Installe /usr/local/bin/relaisd, crée l'utilisateur système « relais »,
# le dossier /var/lib/relais, le service systemd, initialise et démarre le serveur.
set -eu

BIN=/usr/local/bin/relaisd
DATA=/var/lib/relais
UNIT=/etc/systemd/system/relaisd.service
HERE=$(cd "$(dirname "$0")" && pwd)
NAME="Serveur Relais"
PORT=4433
PUBLIC=""
UNINSTALL=0

while [ $# -gt 0 ]; do
    case "$1" in
        --public-address) PUBLIC="$2"; shift 2 ;;
        --name) NAME="$2"; shift 2 ;;
        --port) PORT="$2"; shift 2 ;;
        --uninstall) UNINSTALL=1; shift ;;
        -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
        *) echo "Option inconnue : $1" >&2; exit 2 ;;
    esac
done

if [ "$(id -u)" -ne 0 ]; then
    echo "Lancez ce script en root (sudo)." >&2
    exit 1
fi

as_relais() {
    if command -v runuser >/dev/null 2>&1; then
        runuser -u relais -- env RELAIS_DATA_DIR="$DATA" "$@"
    else
        su -s /bin/sh relais -c "RELAIS_DATA_DIR='$DATA' $*"
    fi
}

UPDATE_UNITS="relaisd-update.service relaisd-update.path relaisd-update.timer"

if [ "$UNINSTALL" -eq 1 ]; then
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl disable --now relaisd relaisd-update.path relaisd-update.timer 2>/dev/null || true
        systemctl daemon-reload || true
    fi
    rm -f "$UNIT"
    for u in $UPDATE_UNITS; do rm -f "/etc/systemd/system/$u"; done
    rm -f "$BIN"
    echo "Relais désinstallé. Données conservées dans $DATA (supprimez-les à la main si besoin)."
    exit 0
fi

echo "→ Binaire : $BIN"
install -m 755 "$HERE/relaisd" "$BIN"

if ! id relais >/dev/null 2>&1; then
    echo "→ Utilisateur système « relais »"
    if command -v useradd >/dev/null 2>&1; then
        useradd --system --home-dir "$DATA" --no-create-home --shell /usr/sbin/nologin relais
    else
        adduser -S -D -H -h "$DATA" -s /sbin/nologin relais
    fi
fi
mkdir -p "$DATA"
chown relais:relais "$DATA"
chmod 700 "$DATA"

if [ ! -f "$DATA/config.toml" ]; then
    echo "→ Initialisation (autorité de la flotte, identité du serveur)"
    if [ -n "$PUBLIC" ]; then
        as_relais "$BIN" init --name "$NAME" --listen "0.0.0.0:$PORT" --public-address "$PUBLIC"
    else
        as_relais "$BIN" init --name "$NAME" --listen "0.0.0.0:$PORT"
    fi
else
    echo "→ Configuration existante conservée ($DATA/config.toml)"
fi

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    echo "→ Service systemd"
    sed "s#/usr/bin/relaisd#$BIN#" "$HERE/relaisd.service" > "$UNIT"
    # Mises à jour automatiques (désactivables : auto_update = false dans config.toml).
    for u in $UPDATE_UNITS; do
        sed "s#/usr/bin/relaisd#$BIN#; s#/var/lib/relais#$DATA#" "$HERE/$u" > "/etc/systemd/system/$u"
    done
    systemctl daemon-reload
    systemctl enable --now relaisd
    systemctl enable --now relaisd-update.path relaisd-update.timer
    systemctl --no-pager --lines=0 status relaisd || true
else
    echo "systemd absent : lancez le serveur avec « sudo -u relais RELAIS_DATA_DIR=$DATA $BIN run »."
fi

cat <<MSG

Relais est installé.
  • Ouvrez le port UDP $PORT sur le pare-feu / la box.
  • Vérifiez les adresses annoncées : $DATA/config.toml (public_addresses).
  • Appairez un appareil :  sudo -u relais relaisd pair
  • État du serveur      :  sudo -u relais relaisd status
  • Mises à jour         :  automatiques (sudo relaisd update pour forcer,
                            auto_update = false dans config.toml pour désactiver)
MSG
