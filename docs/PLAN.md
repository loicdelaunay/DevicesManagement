# Plan — Relais (nom de code, modifiable)

Application open source de synchronisation **téléphone ↔ ordinateurs ↔ serveur** façon « Lien avec Windows / Phone Link » :
notifications, SMS/MMS, appels, fichiers et prise de contrôle du téléphone depuis un PC.
Écrite en **Rust**, interface **Slint** avec les **Material 3 Components** officiels (une seule UI pour Windows, macOS et Android), serveur **on-premise Linux**.

> Décision (option A) : Slint partout. GPUI Kit a été écarté car il ne cible pas Android.

---

## 1. Contraintes vérifiées (à lire avant tout)

| Sujet | Constat | Conséquence pour le projet |
|---|---|---|
| UI multiplateforme | GPUI Kit ne cible pas Android. **Slint** (1.19) cible Windows, macOS, Linux, Android, iOS et fournit les **Material 3 Components 1.0** officiels. | Une seule UI Slint + Material 3 pour tous les clients. Sur Android, les services système (notifications, SMS, service de fond, accessibilité) restent des classes Kotlin **sans UI**, branchées sur le cœur Rust (JNI). Licence Slint : GPLv3 ou licence libre de redevances avec mention « Made with Slint ». |
| Permissions SMS / journal d'appels | Réservées sur le Play Store aux apps SMS/téléphone par défaut. | Distribution **APK via GitHub Releases** (+ F-Droid/Obtainium possibles), pas Play Store. |
| Android 13+ « paramètres restreints » | Les apps installées hors store doivent faire autoriser manuellement l'accès aux notifications et l'accessibilité. | Assistant d'onboarding qui guide l'utilisateur pas à pas. |
| Vérification des développeurs Android | Appliquée depuis le 30/09/2026 (Brésil, Indonésie, Singapour, Thaïlande), mondiale en 2027. L'installation via ADB reste possible. | Prévoir un compte développeur (le compte « distribution limitée » est gratuit) avant 2027, sinon installation via ADB. |
| RCS | Inaccessible aux apps tierces. | SMS/MMS en natif ; les RCS apparaissent comme notifications (réponse rapide via la notification). |
| Audio des appels | Android interdit aux apps tierces de capter l'audio d'un appel. | V1 : décrocher / refuser / raccrocher / composer depuis le PC, audio sur le téléphone. Audio sur PC = Bluetooth HFP (PC en kit mains libres), phase optionnelle. |
| Contrôle à distance sans root | Capture d'écran via MediaProjection = consentement sur le téléphone à chaque session (Android 14+). | Mode standard : MediaProjection + AccessibilityService. Mode avancé optionnel : ADB sans fil (type scrcpy), sans consentement par session. |
| Tâche de fond Android | Le type de service `dataSync` est limité à 6 h / 24 h depuis Android 15. | Service au premier plan de type `remoteMessaging` + `connectedDevice` (et `mediaProjection` pendant une session), exemption d'optimisation batterie, redémarrage au boot, guide anti « tueurs d'apps » des constructeurs. |
| Presse-papiers | Android 10+ bloque la lecture du presse-papiers en arrière-plan. | PC → téléphone OK ; téléphone → PC via partage / tuile rapide (bonus). |

---

## 2. Architecture

```
                 ┌──────────── Serveur on-premise (Linux) ─────────────┐
                 │  relaisd : hub QUIC (mTLS), autorité d'appairage,    │
                 │  annuaire des appareils, historique SQLite,          │
                 │  stockage de fichiers, relais des flux, métriques    │
                 │  → apparaît lui-même comme un appareil               │
                 └──────▲──────────────────▲──────────────────▲─────────┘
                        │ QUIC/TLS 1.3      │                  │
              ┌─────────┴───────┐  ┌───────┴────────┐  ┌──────┴─────────┐
              │ Android          │  │ Windows        │  │ macOS          │
              │ Slint M3 + Rust  │  │ Slint M3       │  │ Slint M3       │
              │ services Kotlin  │  │ zone de notif. │  │ barre de menus │
              └─────────▲───────┘  └───────▲────────┘  └──────▲─────────┘
                        └── chemin direct LAN (mDNS) pour vidéo et fichiers ──┘
```

- **Hub-and-spoke** : tous les appareils restent connectés au serveur (toujours joignable), qui route, stocke l'historique et met en file les actions pour un appareil hors ligne (ex. « envoyer ce SMS dès que le téléphone revient »).
- **Chemin direct** sur le réseau local pour les flux lourds : l'appareil qui envoie annonce ses adresses locales par le serveur, l'autre s'y connecte directement (QUIC, mTLS de la flotte, jeton à usage unique). Repli automatique via le serveur. Fait pour la vidéo du contrôle à distance ; transferts de fichiers à suivre.
- **Transport** : QUIC (`quinn`) + TLS 1.3 mutuel (`rustls`) ; repli TCP/TLS (WebSocket sur 443) pour les réseaux qui bloquent l'UDP.
- **Protocole** : Protobuf (`prost`) versionné ; une enveloppe `{version, id UUIDv7, from, to, horodatage, payload}` ; flux QUIC séparés par canal (contrôle, sync, fichiers, vidéo, entrées en datagrammes).
- **Synchronisation** : journal d'événements par appareil avec horloge logique hybride ; le serveur est la référence ; chaque client reprend depuis son curseur à la reconnexion ; idempotence par identifiant.

### Sécurité

- Chaque appareil a une identité (clé privée dans le stockage sécurisé de l'OS : Android Keystore, trousseau macOS, DPAPI Windows, fichier 0600 sur le serveur).
- Le serveur est l'autorité de certification de « la flotte ». Appairage par **QR code** (URL du serveur + jeton à usage unique + empreinte du certificat serveur) puis **code de vérification à 6 chiffres** affiché des deux côtés.
- Certificats épinglés, révocation d'un appareil depuis n'importe quel client ou la CLI serveur.
- Contrôle à distance : autorisation explicite sur le téléphone à chaque session + indicateur visible.
- Historique serveur : chiffrement au repos optionnel (SQLCipher), rétention configurable.

---

## 3. Arborescence du dépôt

```
DevicesManagement/
├─ Cargo.toml                 # workspace Rust (version unique)
├─ crates/
│  ├─ relais-proto/           # schémas Protobuf + types générés
│  ├─ relais-crypto/          # identités, certificats, appairage QR + code
│  ├─ relais-net/             # QUIC, mDNS, reconnexion, repli TCP, relais
│  ├─ relais-store/           # SQLite (rusqlite), migrations, modèles
│  ├─ relais-core/            # moteur de sync + services métier
│  ├─ relais-media/           # décodage vidéo (Media Foundation / VideoToolbox, openh264 en secours), entrées
│  └─ relais-ui/              # écrans Slint + Material 3 Components, partagés desktop/Android
├─ apps/
│  ├─ desktop/                # binaire desktop (Windows, macOS ; Linux possible) : zone de notif., démarrage auto
│  ├─ server/                 # relaisd + CLI d'administration
│  ├─ cli/                    # client en ligne de commande (tests, simulation d'appareils)
│  └─ android/                # projet Gradle : services Kotlin sans UI + lib Rust (cargo-ndk) qui affiche l'UI Slint
├─ deploy/                    # Dockerfile, docker-compose.yml, unité systemd, install.sh
├─ .github/workflows/         # ci.yml, release.yml
└─ docs/                      # PLAN.md, ADR, guide utilisateur, guide d'installation serveur
```

---

## 4. Fonctionnalités (V1)

### Notifications
- Miroir des notifications Android (app, icône, titre, texte, image), suppression synchronisée dans les deux sens.
- Actions et **réponse rapide** (RemoteInput) : WhatsApp, Signal, Telegram, RCS, etc.
- Toasts natifs sur PC (WinRT sur Windows, UNUserNotificationCenter sur macOS) avec bouton de réponse.
- Filtres par application, mode silencieux.

### Messages
- Conversations SMS/MMS avec contacts (noms, photos), pièces jointes images, recherche, état lu.
- Envoi SMS/MMS depuis le PC, choix de la SIM (double SIM), file d'attente si le téléphone est hors ligne.

### Appels
- Fenêtre d'appel entrant sur PC (contact, photo), décrocher / refuser / raccrocher.
- Composer depuis le PC, journal d'appels, appels manqués.
- (Optionnel, phase 9) audio sur PC via Bluetooth HFP.

### Fichiers
- Navigation dans le stockage du téléphone, galerie photos (miniatures MediaStore).
- Transferts dans tous les sens (téléphone, PC, serveur), glisser-déposer, reprise sur coupure (blocs + hash BLAKE3).
- « Envoyer vers… » depuis le menu partage Android et depuis le PC.
- Stockage sur le serveur (dont sauvegarde automatique des photos, optionnelle).

### Contrôle à distance
- Recopie d'écran 30–120 i/s en vidéo encodée par la puce du téléphone (MediaCodec) : AV1 (libre de droits)
  si disponible, sinon H.264 ; décodage libre sur le PC (rav1d, OpenH264). Latence bornée : le téléphone
  abandonne les images quand le réseau prend du retard et repart sur une image clé.
- Chemin direct sur le même réseau : le téléphone annonce ses adresses locales par le serveur, le PC s'y
  connecte (QUIC, mTLS de la flotte, jeton) ; vidéo et gestes y basculent, repli automatique sur le serveur.
- Souris/clavier → appuis, glissements, défilement, saisie de texte, boutons Accueil / Retour / Récents, rotation.
- Capture d'écran et enregistrement depuis le PC.

### Appareils (le serveur en fait partie)
- Liste de tous les appareils : téléphones, PC, serveur ; état (en ligne, batterie, réseau, stockage).
- Faire sonner le téléphone, renommer, révoquer.
- **Serveur comme appareil** : tableau de bord (CPU, RAM, disque, uptime, appareils connectés, graphiques), ses fichiers, ses notifications (disque plein, tentative d'appairage refusée, mise à jour, service en échec), terminal distant optionnel.

### Paramètres
- Thème M3 : couleur source, clair/sombre/système. Démarrage automatique, rétention de l'historique, appairage, filtres.

---

## 5. Interface (Slint + Material 3 Components)

- Même code d'écrans sur PC et Android ; mise en page adaptative (navigation rail sur grand écran, barre de navigation en bas sur téléphone).
- **Navigation rail** à gauche : Accueil, Messages, Appels, Notifications, Fichiers, Contrôle, Appareils, Paramètres. Sélecteur d'appareil en haut (plusieurs téléphones possibles).
- **Messages** : liste/détail ; `ListView` virtualisée pour les conversations, bulles de messages.
- **Notifications** : cartes M3 groupées par app, actions inline.
- **Appels** : journal + pavé numérique ; petite fenêtre séparée « toujours au premier plan » pour l'appel entrant.
- **Fichiers** : arborescence + grille de miniatures, file de transferts dans une feuille latérale.
- **Contrôle** : surface vidéo (texture GPU importée dans Slint, ou image RGBA mise à jour à chaque trame) + barre d'outils latérale.
- **Appareils** : cartes d'état + graphiques pour les métriques serveur.
- **Material 3** : composants et tokens officiels de Slint (rôles de couleur, typographie, formes, élévation), thème clair/sombre/système, couleur source personnalisable.

---

## 6. Fonctionnement en arrière-plan

| Plateforme | Mécanisme |
|---|---|
| Windows | Instance unique (mutex nommé), icône dans la zone de notification (`tray-icon`), fermer la fenêtre = masquer, démarrage auto (clé `HKCU\…\Run`), raccourci menu Démarrer avec AppUserModelID pour les toasts. |
| macOS | Bundle `.app`, élément de barre de menus, politique d'activation « accessory » quand la fenêtre est masquée, ouverture à la connexion via `SMAppService`, binaire universel (arm64 + x86_64). |
| Android | Service au premier plan `remoteMessaging` + `connectedDevice` (Kotlin, sans UI) qui héberge le cœur Rust, `NotificationListenerService`, récepteur SMS + observateur `content://mms-sms`, `TelephonyCallback`, `BOOT_COMPLETED`, exemption batterie, association `CompanionDeviceManager`. L'UI Slint s'ouvre dans une activité quand l'utilisateur lance l'app. |
| Serveur Linux | Service systemd durci (`DynamicUser`, `ProtectSystem=strict`…) ou conteneur Docker `restart: unless-stopped`. |

---

## 7. Serveur on-premise (`relaisd`)

- Rust : `tokio`, `quinn`, `axum` (API d'appairage, santé, métriques Prometheus), `rusqlite`, `tracing`.
- Config TOML : adresse d'écoute, URL publique, chemin de stockage, rétention.
- CLI : `relaisd init` (crée l'autorité et la config), `relaisd pair` (QR code dans le terminal + code), `relaisd devices list|revoke`, `relaisd backup`.
- Livrables : binaires statiques musl x86_64 et aarch64, paquets `.deb`, image Docker `ghcr.io/loicdelaunay/relais-server`, `docker-compose.yml`, unité systemd, `install.sh`.
- Exposition : domaine public avec UDP 443 (QUIC) + TCP 443 en repli, **ou** uniquement via VPN (WireGuard/Tailscale).

---

## 8. Phases de réalisation

| Phase | Contenu | Résultat testable |
|---|---|---|
| 0 — Fondations | Workspace, conventions, ADR, CI de vérification (fmt, clippy, tests) | Le dépôt compile sur les 3 OS en CI |
| 1 — Noyau | proto, crypto, net, store, appairage ; `relaisd` minimal (hub + annuaire) ; client de test en ligne de commande | 3 clients simulés s'appairent et échangent via le serveur (tests d'intégration) |
| 2 — UI Slint de base | Écrans Material 3 partagés, navigation, appairage, vues Appareils et Notifications ; binaire desktop avec zone de notification, démarrage auto, toasts natifs | Notifications visibles et actionnables sur PC |
| 3 — Android de base | Services Kotlin (fond, notifications), cœur Rust via JNI, UI Slint, onboarding des permissions, scan QR | Les notifications du téléphone arrivent sur le PC |
| 4 — Messages & appels | SMS/MMS, contacts, envoi ; appels entrants, actions, journal, composition | Lire/répondre aux SMS et gérer un appel depuis le PC |
| 5 — Fichiers | Navigation, transferts, glisser-déposer, galerie, stockage serveur | Échanger des fichiers entre tous les appareils |
| 6 — Contrôle à distance | MediaProjection + MediaCodec → décodage matériel → rendu Slint ; entrées via accessibilité | Piloter le téléphone depuis le PC |
| 7 — Serveur comme appareil + packaging | Métriques, alertes, fichiers serveur ; Docker, .deb, systemd, install.sh | Serveur déployable en une commande, visible dans l'app |
| 8 — CI/CD de release | `release.yml`, signature, sommes de contrôle, mises à jour automatiques des clients | « commit + plateformes » → release publiée |
| 9 — Optionnel | Audio d'appels (HFP), mode ADB, client Linux desktop, presse-papiers, chiffrement de bout en bout | — |

Ce que je peux valider ici (conteneur Linux) : cœur, serveur, tests d'intégration, compilation de l'UI Slint sous Linux, build Android si le SDK/NDK est téléchargeable. Les builds Windows/macOS sont validés sur les runners GitHub Actions ; les tests réels sur tes appareils restent de ton côté.

---

## 8 bis. Avancement (13/12/2026, mis à jour)

| Phase | État |
|---|---|
| 0 — Fondations | ✅ workspace, CI (fmt, clippy, tests, Windows, macOS, Docker, Android) |
| 1 — Noyau | ✅ protocole, crypto, stockage, QUIC mTLS, serveur `relaisd`, moteur client, tests de bout en bout |
| 2 — UI Slint + desktop | ✅ écrans Material 3, zone de notification, démarrage auto, notifications système |
| 3 — Android de base | ✅ code écrit, APK construit, pont JNI testé sur JVM ; **reste à valider sur un vrai téléphone** |
| 4 — Messages & appels | ✅ côté protocole/UI/Android (SMS, journal, appels en direct, décrocher/raccrocher/composer) ; MMS à venir |
| 7 — Packaging serveur | ✅ binaires statiques musl x86_64/arm64, archives avec `install.sh`, paquets `.deb`, Docker, systemd |
| 8 — Release automatique | ✅ `release.yml` : à chaque commit sur `main`, version calculée, toutes les plateformes publiées (GitHub Release + GHCR) |
| 5 — Fichiers | ✅ navigation et transferts entre tous les appareils (tunnels QUIC relayés par le serveur, dossier de fichiers du serveur), « Partager » → Relais sur Android. Pas encore : reprise d'un transfert coupé, glisser-déposer, miniatures de la galerie, sauvegarde automatique des photos |
| 6 — Contrôle à distance | ✅ flux vidéo AV1/H.264 encodé par la puce du téléphone (JPEG en repli), réglages en direct (définition, i/s, débit, latence), mode jeu, gestes, touches système et saisie par le service d'accessibilité, accord explicite à chaque session. chemin direct sur le même réseau (repli sur le serveur). Reste : son, plusieurs doigts, décodage matériel sur le PC |
| Notifications partagées | ✅ choix par application, interrupteur général, tout activer / tout désactiver, tuile des réglages rapides, pause depuis la notification |
| Consommation au repos | ✅ audit et corrections : plus de diffusion périodique du serveur, keep-alive uniquement côté client (20 s / 45 s téléphone), aucune minuterie ni redessin d'interface au repos |
| 9 — Options | ✅ presse-papiers, application Linux. ⏳ hors V1 : audio des appels (HFP), mode ADB, chiffrement de bout en bout |
| Synchronisation par appareil | ✅ interrupteur par fonction sur chaque appareil, capacités annoncées ; filtrage par le serveur, refus côté client, rattrapage à la réactivation |
| Mises à jour | ✅ serveur : vérification, diffusion aux appareils, auto-installation (service systemd root, `.deb` ou binaire, Docker par image) ; applications : bannière, téléchargement vérifié SHA-256, installation par plateforme ; alerte de versions différentes. À ajouter : signature des publications (clé dédiée) en plus de l'empreinte |

## 9. CI/CD

### `ci.yml` (chaque push / PR)
- `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` (Linux).
- Vérification de compilation desktop sur `windows-latest` et `macos-latest`.
- `assembleDebug` Android (cargo-ndk), build de l'image Docker serveur.
- Cache Rust/Gradle.

### `release.yml` (déclenchée par le message de commit)
Quand tu me dis par exemple **« commit windows android »**, je fais un commit dont le message contient la ligne :

```
Release: windows, android
```

Mots-clés : `windows`, `macos`, `linux` (application de bureau), `android`, `server` (ou `serveur`), `all`. Version facultative : `Version: 1.4.0`, sinon calcul automatique depuis les commits conventionnels (`feat` → mineure, `fix` → correctif, `BREAKING CHANGE` → majeure) avec `git-cliff`.

Étapes :
1. **plan** : lit la ligne `Release:`, calcule la version, prépare la matrice des seules plateformes demandées.
2. **build** (en parallèle) :
   - Windows x64 : installateur MSI (WiX) + zip portable.
   - macOS : `.app` universel + `.dmg`, signature et notarisation si les secrets existent.
   - Android : APK universel + APK arm64-v8a signés.
   - Serveur : tar.gz musl x86_64/aarch64, `.deb` amd64/arm64, image Docker multi-arch poussée sur GHCR.
3. **publish** : tag `vX.Y.Z`, GitHub Release avec changelog, `SHA256SUMS`, artefacts.
- Release depuis `main` = stable ; depuis une autre branche = pré-release (`vX.Y.Z-beta.N`).
- Déclenchement manuel aussi possible depuis l'onglet Actions (`workflow_dispatch` avec cases à cocher).
- La version est injectée au build (pas de commit de « bump »).

### Secrets GitHub à créer
| Secret | Requis ? | Sans lui |
|---|---|---|
| `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | **Oui** | APK non installable / mises à jour impossibles |
| `APPLE_CERTIFICATE_P12_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD` | Non (compte Apple Developer payant) | App non signée : avertissement Gatekeeper, notifications macOS limitées |
| `WINDOWS_CERTIFICATE_PFX_BASE64`, `WINDOWS_CERTIFICATE_PASSWORD` | Non | Avertissement SmartScreen |
| `UPDATE_SIGNING_KEY` (ed25519) | Recommandé | Pas de mise à jour automatique vérifiée |

`GITHUB_TOKEN` suffit pour GHCR et la création des releases.

---

## 10. Décisions à valider (choix par défaut entre parenthèses)

1. Nom de l'application (« Relais »).
2. Licence (MIT OR Apache-2.0, compatible avec la licence libre de redevances de Slint ; alternative AGPL-3.0 pour protéger le serveur).
3. Exposition du serveur (domaine public UDP/TCP 443 + VPN supporté).
4. Signature : as-tu un compte Apple Developer / un certificat Windows ? (non → builds non signés, avertissements).
5. Audio des appels sur PC (plus tard, phase 9).
6. Contrôle à distance (mode accessibilité en V1, ADB plus tard).
7. Client desktop Linux (pas en V1, ajout peu coûteux ensuite).

Choix par défaut retenus au lancement de l'implémentation : nom « Relais », licence MIT OR Apache-2.0 (Slint sous sa licence libre de redevances), serveur exposé en 443 + VPN possible, builds non signés tant que les certificats ne sont pas fournis, audio d'appel et mode ADB en phase 9, pas de client Linux desktop en V1.
