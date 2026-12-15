<p align="center"><img src="assets/icon/relais.svg" width="128" height="128" alt="Icône de Relais"></p>

# Relais

Synchronisation **téléphone ↔ ordinateurs ↔ serveur**, libre et auto-hébergée, dans l'esprit de « Lien avec Windows » :
notifications, SMS, appels, fichiers et prise de contrôle du téléphone depuis un PC.

- **Rust** de bout en bout : protocole, chiffrement, synchronisation, serveur, interface.
- Interface **Slint** avec les **Material 3 Components** officiels, partagée par Windows, macOS, Linux et Android.
- **Serveur on-premise** (Linux) : point de rendez-vous, historique, appairage. Il apparaît lui-même comme un appareil.
- Applications qui **tournent en arrière-plan** sur tous les appareils, sans consommer au repos
  (voir [Consommation au repos](#consommation-au-repos)).

> Le plan complet (architecture, phases, CI/CD, contraintes Android) est dans [`docs/PLAN.md`](docs/PLAN.md).

## État d'avancement

| Composant | État |
|---|---|
| Protocole (Protobuf), crypto (autorité de flotte, certificats, lien d'appairage) | ✅ fait, testé |
| Transport QUIC + TLS 1.3 mutuel, épinglage de l'autorité | ✅ fait, testé |
| Serveur `relaisd` : appairage, hub, historique, commandes en file, révocation, métriques, notifications du serveur | ✅ fait, testé de bout en bout |
| Moteur client `relais-core` : reconnexion, rattrapage, boîte d'envoi hors ligne, état | ✅ fait, testé de bout en bout |
| Outil `relais` (simulateur d'appareil en ligne de commande) | ✅ fait |
| Interface Slint Material 3 (accueil, messages, appels, notifications, appareils, paramètres, appairage, thème clair/sombre) | ✅ fait, vérifiée à l'écran |
| Application desktop : icône dans la zone de notification, démarrage automatique, notifications système, instance unique | ✅ fait (validation Windows/macOS via CI et sur vos machines) |
| Application Android : service permanent, notifications, SMS, appels, exécution des commandes du PC, autorisations, appairage par lien `relais://` | ✅ fait (pont JNI testé sur JVM, APK construit ; à valider sur un vrai téléphone) |
| Notifications partagées : choix des applications sur le téléphone, interrupteur général, tout activer / tout désactiver, tuile des réglages rapides, bouton pause | ✅ fait (écran vérifié en aperçu ; Android à valider sur téléphone) |
| Fichiers : parcourir, télécharger et envoyer entre appareils (téléphone, PC, serveur), « Partager » → Relais sur Android | ✅ fait, testé de bout en bout (PC et serveur) ; Android à valider sur téléphone |
| Contrôle à distance : écran du téléphone sur le PC, gestes, touches Retour/Accueil/Récents, saisie de texte | ✅ fait, testé de bout en bout avec un téléphone simulé ; Android à valider sur téléphone |
| Flux vidéo du contrôle à distance : AV1 ou H.264 encodé par la puce du téléphone, décodé par rav1d / OpenH264 sur le PC ; définition, images par seconde (jusqu'à 120), débit, latence et mode jeu réglables en direct | ✅ fait, testé avec un téléphone simulé (AV1, H.264, JPEG) ; encodeurs du téléphone à valider sur appareil |
| Chemin direct : sur le même réseau, vidéo et gestes passent directement du téléphone au PC (sans le serveur), repli automatique sur le serveur ; chemin affiché sur le PC et dans la notification du téléphone | ✅ fait, testé de bout en bout (même machine) ; à valider en Wi-Fi |
| Presse-papiers partagé (ordinateurs automatiquement, téléphone par bouton ou « Partager ») | ✅ fait |
| Fonctions de synchronisation activables sur chaque appareil (notifications, messages, appels, fichiers, contrôle, presse-papiers, état), capacités affichées | ✅ fait, testé de bout en bout |
| Mises à jour : serveur automatique, proposition dans les applications, alerte de versions différentes | ✅ fait (serveur et application Linux testés avec une fausse publication ; Windows, macOS et Android à valider) |
| Application Linux (archive et .deb) | ✅ fait |
| Publication automatique (release.yml) | ✅ fait (v0.1.0 publiée) |
| Audio des appels sur le PC (Bluetooth HFP), mode ADB, chiffrement de bout en bout | ⏳ hors V1 (voir le plan) |

## Démarrage rapide (développement)

Prérequis : Rust stable récent (1.95+).

```bash
cargo build
```

### 1. Serveur

```bash
target/debug/relaisd --data-dir ./dev-data/server init --listen 127.0.0.1:4433 --public-address 127.0.0.1:4433
target/debug/relaisd --data-dir ./dev-data/server run
```

Dans un autre terminal, créez un lien d'appairage (QR code + lien, usage unique, 10 minutes) :

```bash
target/debug/relaisd --data-dir ./dev-data/server pair
```

### 2. Un téléphone simulé

```bash
target/debug/relais --profile ./dev-data/tel pair "relais://pair?..." --name "Téléphone de test" --kind phone
target/debug/relais --profile ./dev-data/tel listen --auto-reply
```

Dans un autre terminal, publiez des données de démonstration (SMS, appels, notifications, batterie) :

```bash
target/debug/relais --profile ./dev-data/tel demo --ringing
```

### 3. L'application desktop

```bash
RELAIS_PROFILE=./dev-data/pc cargo run -p relais-desktop
```

Collez un nouveau lien d'appairage (`relaisd pair`) dans l'écran d'accueil.
Sans `RELAIS_PROFILE`, les données vont dans le dossier standard du système
(`%APPDATA%\Relais\Relais\data` sous Windows, `~/Library/Application Support/dev.Relais.Relais` sous macOS,
`~/.local/share/relais` sous Linux).

### 4. L'application Android

Prérequis : SDK Android (avec NDK), JDK 17+, `cargo-ndk` et les cibles Rust Android.

```bash
rustup target add aarch64-linux-android x86_64-linux-android
```

```bash
cargo install cargo-ndk --locked
```

```bash
cd apps/android && ./gradlew assembleDebug
```

L'APK est dans `apps/android/app/build/outputs/apk/debug/app-debug.apk` (la CI le publie aussi en artefact).
Installation : `adb install -r app-debug.apk`, ou copie du fichier sur le téléphone.

- **Appairage** : sur un ordinateur déjà appairé, Appareils › « Ajouter » affiche un QR code et un lien
  (ou `relaisd pair` sur le serveur). Scannez le QR code / ouvrez le lien `relais://pair?…` sur le téléphone,
  ou collez-le dans l'application.
- **Autorisations** : Paramètres › Autorisations dans l'application. Installée hors Play Store, Android grise
  l'accès aux notifications : Infos de l'appli › ⋮ › « Autoriser les paramètres restreints ».
- Le service tourne en arrière-plan (notification permanente « Relais ») et redémarre avec le téléphone.

## Utilisation

- **Notifications partagées** (téléphone) : Paramètres › « Notifications partagées » › choisir les applications.
  Interrupteur général et boutons « Tout activer » / « Tout désactiver » en haut de la liste. Pause rapide :
  bouton « Mettre en pause » de la notification Relais, ou tuile « Notifications partagées » des réglages
  rapides (à ajouter en éditant les tuiles). Les applications installées plus tard suivent le dernier choix
  « tout activer / tout désactiver ».
- **Fichiers** : page Fichiers d'un ordinateur ou du téléphone : choisir l'appareil, parcourir, cliquer pour
  télécharger (dans Téléchargements/Relais), « Envoyer un fichier » (ordinateurs). Dossier partagé :
  `~/Relais` sur les ordinateurs, `data-dir/files` sur le serveur, stockage du téléphone avec l'autorisation
  « Fichiers du téléphone ». Sur Android, « Partager » › Relais envoie fichiers ou texte à un ordinateur.
- **Contrôle à distance** : page Contrôle d'un ordinateur › Démarrer. Le téléphone demande votre accord à
  chaque session (notification ou fenêtre), puis Android demande l'accord de capture. Les gestes passent par le
  service d'accessibilité « Relais – contrôle à distance » (Paramètres › Autorisations). Clic : appui ;
  glisser : balayage ; maintenir : appui long ; molette : défilement ; boutons Retour, Accueil, Récents.
  Carte « Flux vidéo » : définition (720p, 1080p, native), images par seconde (30, 60, 120), débit
  (4 à 32 Mbit/s), latence (minimale : images sautées dès que le réseau ralentit ; fluide : tolère un
  réseau lent) et mode jeu (doigt transmis en continu). Format : AV1 si le téléphone a un encodeur AV1
  matériel, sinon H.264 (sur un Mac à puce Apple, H.264 de préférence : il y décode plus vite) ; images
  JPEG avec les anciennes versions. La ligne sous l'écran indique le
  format, la définition, les images par seconde, le débit et la latence aller-retour.
  Chemin : si le téléphone et le PC sont sur le même réseau, la vidéo et les gestes passent directement
  de l'un à l'autre (QUIC chiffré, certificats de la flotte des deux côtés, jeton à usage unique) ;
  sinon, et en secours si le chemin direct tombe, par le serveur. L'étiquette à côté de « Arrêter »
  indique « Direct · même réseau » ou « Via le serveur » ; la notification du téléphone aussi. Le
  téléphone n'écoute sur le réseau local que pendant une session. Si le chemin direct n'est jamais
  pris en Wi-Fi, vérifiez que le réseau n'isole pas les appareils entre eux (réseau invité, isolation
  des clients).
- **Presse-papiers** : Paramètres › Presse-papiers. Ordinateurs : copie automatique entre eux (et vers le
  téléphone). Téléphone : bouton « Envoyer » (Android ne laisse lire le presse-papiers qu'à l'application
  au premier plan).

## Synchronisation : choisir quoi synchroniser

Chaque appareil a ses propres interrupteurs (Paramètres › Synchronisation) : notifications, messages,
appels, fichiers, contrôle à distance, presse-papiers et état de l'appareil (batterie, réseau, stockage).
Une fonction coupée n'est ni envoyée ni reçue par cet appareil : le serveur ne lui transmet plus ses
données, les commandes et demandes la concernant sont refusées. Réactivée, ce qui a été manqué est
récupéré. La page Appareils indique pour chacun ce qu'il synchronise et ce qui est coupé.
En ligne de commande : `relais features --off messages --on files`.

## Mises à jour

- **Serveur** : il vérifie la dernière version publiée toutes les 12 h, la signale aux appareils et
  s'installe lui-même : `install.sh` et le paquet `.deb` mettent en place le service `relaisd-update`
  (root), déclenché par le serveur et vérifié chaque jour. Le fichier est vérifié avec `SHA256SUMS`
  avant installation, puis le service redémarre. Docker : notification avec la commande
  `docker compose pull && docker compose up -d`. Réglages dans `config.toml` : `auto_update`,
  `update_check`, `update_check_hours`. À la main : `sudo relaisd update` (`--check` pour vérifier).
- **Applications** : une bannière propose la nouvelle version, aussi dans Paramètres › Mises à jour
  (bouton « Rechercher »). Le fichier est téléchargé et vérifié, puis installé : installateur
  silencieux sur Windows, remplacement de l'application sur macOS, du binaire ou du paquet (via
  `pkexec`) sur Linux, confirmation Android sur le téléphone (autoriser une fois Relais à installer des
  applications). Version portable Windows : la page de la version s'ouvre.
- **Versions différentes** : à la connexion, l'application compare sa version à celle du serveur.
  Serveur plus ancien : « mettez le serveur à jour ». Serveur plus récent : « mettez l'application à
  jour », avec le bouton correspondant.
- **Android** : une mise à jour ne s'installe que si l'APK est signé avec la même clé. Configurez la
  clé de signature (secrets ci-dessous) avant de compter sur les mises à jour automatiques.

## Consommation au repos

Rien ne tourne en boucle : tout réagit aux événements (notification, SMS, appel, action de l'utilisateur).

- **Réseau** : seuls les clients envoient un paquet de maintien de connexion (environ 50 octets) :
  toutes les 20 s pour un ordinateur, toutes les 45 s pour un téléphone éveillé. Le serveur n'en envoie
  pas et ne diffuse ses mesures (processeur, mémoire, disque) que lorsqu'elles changent nettement.
  En veille profonde, le téléphone n'envoie rien ; ce qui lui est destiné attend sur le serveur et lui
  est remis à son réveil.
- **Interface** : aucun redessin sans changement réel, aucune minuterie périodique. Fenêtre masquée
  (icône de notification) : aucun rendu.
- **Android** : état du téléphone envoyé seulement s'il change (5 points de batterie, charge, réseau,
  stockage), sans écouter les variations continues de la batterie ; service d'accessibilité inactif hors
  d'une session de contrôle acceptée.
- Mesuré sous Linux avec l'application de bureau affichée et connectée : environ 0,4 réveil par seconde
  (uniquement le maintien de connexion) et 10 ms de processeur par minute.

## Déploiement du serveur

- **Binaire autonome (recommandé, sans Docker)** : archives `relaisd-<version>-linux-x86_64.tar.gz` et
  `…-linux-aarch64.tar.gz` (binaire statique, fonctionne sur toute distribution, Raspberry Pi compris),
  ou paquets `relais-server_<version>-1_amd64.deb` / `_arm64.deb`. Ils sont produits par la CI (artefact
  `relais-server-linux`) ou en local avec `deploy/package-server.sh`.

  ```bash
  tar xzf relaisd-0.3.0-linux-x86_64.tar.gz && cd relaisd-0.3.0-linux-x86_64
  ```

  ```bash
  sudo ./install.sh --public-address relais.mondomaine.fr:4433
  ```

  Le script installe `/usr/local/bin/relaisd`, crée l'utilisateur `relais`, le dossier `/var/lib/relais`,
  le service systemd, initialise et démarre le serveur (`--uninstall` pour le retirer).
  Les commandes d'administration se lancent avec cet utilisateur : `sudo -u relais relaisd pair`.
- **Docker** : voir [`deploy/docker-compose.yml`](deploy/docker-compose.yml) ou [`deploy/Dockerfile`](deploy/Dockerfile).
- **systemd** : voir [`deploy/systemd/relaisd.service`](deploy/systemd/relaisd.service).
- Ouvrez le port **UDP 4433** (ou celui choisi) et renseignez `public_addresses` dans `config.toml`
  (domaine public, IP locale, adresse VPN). Exemple : [`deploy/config.example.toml`](deploy/config.example.toml).

Commandes d'administration : `relaisd devices`, `relaisd rename <id> <nom>`, `relaisd revoke <id>`, `relaisd status`.

## Publication des versions (CI/CD)

Chaque commit poussé sur **`main`** publie automatiquement une version GitHub (onglet *Releases*) :
installateur et version portable Windows, `.dmg` macOS universel, application Linux (archive et `.deb`),
APK Android, serveur Linux (archives x86_64/arm64, paquets `.deb`) et image Docker
`ghcr.io/loicdelaunay/relais-server`.

- **Version** : calculée depuis le dernier tag (`feat:` → mineure, `fix:` et autres → correctif,
  `!`/`BREAKING CHANGE` → majeure) ; forcée avec une ligne `Version: 1.0.0` dans le message du commit.
- **Plateformes** : toutes par défaut ; une ligne `Release: windows, android` limite la publication.
  Mots-clés : `windows`, `macos`, `linux` (application de bureau), `android`, `server` (ou `serveur`), `all`.
- **`[skip release]`** dans le titre du commit : aucune publication.
- Relance manuelle : onglet *Actions* › *Release* › *Run workflow*.

Secrets GitHub facultatifs (*Settings › Secrets and variables › Actions*) :

| Secret | Effet |
|---|---|
| `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | APK signé avec **votre** clé. Sans elle, chaque version est signée par une clé temporaire différente : il faut désinstaller l'application avant de mettre à jour. |
| `APPLE_CERTIFICATE_P12_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD` | `.app` signé Developer ID et notarisé (sinon : clic droit › Ouvrir au premier lancement). |

Créer la clé Android (à conserver précieusement : elle signe toutes les futures versions) :

```bash
keytool -genkeypair -v -keystore relais-release.jks -alias relais -keyalg RSA -keysize 4096 -validity 10000
```

Puis le fichier en texte (base64), pour le secret `ANDROID_KEYSTORE_BASE64` :

- Linux : `base64 -w0 relais-release.jks`
- macOS : `base64 -i relais-release.jks`
- Windows (PowerShell, copié dans le presse-papiers) :
  `[Convert]::ToBase64String([IO.File]::ReadAllBytes((Resolve-Path .\relais-release.jks))) | Set-Clipboard`

`ANDROID_KEY_ALIAS` vaut `relais` ; `ANDROID_KEYSTORE_PASSWORD` et `ANDROID_KEY_PASSWORD` reçoivent
le même mot de passe (un fichier de clé PKCS12 n'en a qu'un).

## Organisation du code

```
crates/
  relais-proto    protocole (proto/relais.proto) et codec de trames
  relais-crypto   identités, autorité de la flotte, lien d'appairage
  relais-store    SQLite (serveur et clients)
  relais-net      QUIC + TLS 1.3 mutuel
  relais-core     moteur client : appairage, connexion, synchronisation, état
  relais-ui       interface Slint + Material 3 (partagée desktop / Android)
apps/
  server          relaisd (serveur + administration)
  cli             relais (simulateur d'appareil)
  desktop         application Windows / macOS / Linux
  android/        application Android : services Kotlin (app/) + bibliothèque Rust (rust/)
deploy/           Docker, systemd, exemple de configuration
docs/PLAN.md      plan du projet
```

## Sécurité

- Chaque appareil possède une clé ECDSA P-256 ; son identifiant est dérivé de sa clé publique.
- Le serveur est l'autorité de certification de la flotte ; l'appairage se fait par lien/QR code à usage unique
  contenant l'empreinte de l'autorité (le client authentifie le serveur dès la première connexion).
- Toutes les connexions sont en TLS 1.3 avec authentification mutuelle ; un appareil révoqué est déconnecté immédiatement.

## Licences

Code sous licence **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
Interface réalisée avec [Slint](https://slint.dev) (licence libre de redevances) et ses
[Material 3 Components](https://material.slint.dev) (MIT, embarqués dans `crates/relais-ui/material-1.1.0`).
Icônes d'interface [Material Symbols](https://fonts.google.com/icons) (Apache-2.0).
L'icône de l'application est générée par `assets/icon/generate.py` (SVG, PNG, ICO et vecteurs Android) : modifiez ce script plutôt que les fichiers produits.
