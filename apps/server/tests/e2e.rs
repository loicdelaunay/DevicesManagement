//! Tests de bout en bout : un serveur réel (QUIC en local) et des clients
//! `relais-core` simulant un téléphone et un ordinateur.

use std::path::Path;
use std::time::Duration;

use relais_core::{Client, ClientEvent, ClientOptions, ConnectionState, Profile, pair};
use relais_crypto::PairingUri;
use relais_proto::{
    CallEvent, CallState, DeviceKind, NotificationPosted, RingDevice, SendSms, SmsMessage, command,
    event,
};
use relais_server::{InitOptions, Paths, RunningServer, ServerContext};
use tempfile::TempDir;
use tokio::sync::broadcast;

const TIMEOUT: Duration = Duration::from_secs(10);

struct Fixture {
    dir: TempDir,
    server: RunningServer,
}

impl Fixture {
    fn start() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("server"));
        relais_server::init(
            &paths,
            InitOptions {
                name: "Serveur de test".into(),
                listen: "127.0.0.1:0".parse().unwrap(),
                public_addresses: vec!["placeholder:1".into()],
            },
        )
        .unwrap();
        let server = relais_server::start(ServerContext::load(paths).unwrap()).unwrap();
        Fixture { dir, server }
    }

    fn pairing_uri(&self) -> PairingUri {
        let mut uri = self
            .server
            .create_pairing_uri(Duration::from_secs(600))
            .unwrap();
        uri.addresses = vec![self.server.local_addr.to_string()];
        uri
    }

    fn profile(&self, name: &str) -> Profile {
        Profile::new(self.dir.path().join(name))
    }

    async fn pair(&self, name: &str, kind: DeviceKind) -> Profile {
        let profile = self.profile(name);
        pair(&profile, &self.pairing_uri(), name, kind, "test")
            .await
            .unwrap();
        profile
    }
}

fn start_client(profile: &Profile) -> (Client, broadcast::Receiver<ClientEvent>) {
    start_client_with(profile, None)
}

fn start_client_with(
    profile: &Profile,
    shared_dir: Option<std::path::PathBuf>,
) -> (Client, broadcast::Receiver<ClientEvent>) {
    start_client_opts(
        profile,
        ClientOptions {
            shared_dir,
            ..ClientOptions::default()
        },
    )
}

fn start_client_opts(
    profile: &Profile,
    options: ClientOptions,
) -> (Client, broadcast::Receiver<ClientEvent>) {
    let client = Client::start(
        profile.clone(),
        ClientOptions {
            app_version: "test".into(),
            platform: "test".into(),
            inbox_dir: Some(profile.dir().join("recus")),
            ..options
        },
    )
    .unwrap();
    let rx = client.subscribe();
    (client, rx)
}

/// Sans chemin direct : tout passe par le serveur.
fn relayed() -> ClientOptions {
    ClientOptions {
        direct_screen: false,
        ..ClientOptions::default()
    }
}

async fn wait_for<T>(
    rx: &mut broadcast::Receiver<ClientEvent>,
    mut pick: impl FnMut(&ClientEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Some(found) = pick(&event) {
                        return found;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => panic!("canal fermé : {e}"),
            }
        }
    })
    .await
    .expect("délai dépassé en attendant un événement")
}

async fn wait_connected(client: &Client, rx: &mut broadcast::Receiver<ClientEvent>) {
    if client.connection_state() == ConnectionState::Connected {
        return;
    }
    wait_for(rx, |e| {
        matches!(e, ClientEvent::Connection(ConnectionState::Connected)).then_some(())
    })
    .await;
}

fn notification(key: &str, title: &str) -> event::Body {
    event::Body::NotificationPosted(NotificationPosted {
        key: key.into(),
        app_package: "org.example.chat".into(),
        app_name: "Chat".into(),
        title: title.into(),
        text: "Bonjour !".into(),
        posted_ms: relais_proto::now_ms(),
        ..Default::default()
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn notifications_flow_from_phone_to_desktop() {
    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;

    let (phone, mut phone_rx) = start_client(&phone_profile);
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&phone, &mut phone_rx).await;
    wait_connected(&desktop, &mut desktop_rx).await;

    // Le serveur fait partie des appareils, ainsi que le téléphone.
    {
        let state = desktop.state();
        let server = state
            .device(f.server.server_id().as_str())
            .expect("serveur listé");
        assert_eq!(server.kind, DeviceKind::Server as i32);
        assert!(server.online);
        assert!(state.device(&phone_id).is_some());
        // Notifications du serveur lui-même (« nouvel appareil »).
        assert!(
            state
                .notifications
                .keys()
                .any(|(origin, _)| origin == f.server.server_id().as_str())
        );
    }

    phone.publish(notification("n1", "Alice")).unwrap();
    let received = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::Event(ev) if ev.origin == phone_id => Some(ev.clone()),
        _ => None,
    })
    .await;
    assert!(received.seq > 0);
    {
        let state = desktop.state();
        let n = state
            .notifications
            .get(&(phone_id.clone(), "n1".to_string()))
            .expect("notification synchronisée");
        assert_eq!(n.data.title, "Alice");
    }

    // Le téléphone a reçu l'accusé : sa boîte d'envoi est vide et il voit sa propre notification.
    wait_for(&mut phone_rx, |e| match e {
        ClientEvent::Event(ev) if ev.origin == phone_id => Some(()),
        _ => None,
    })
    .await;

    phone.shutdown().await;
    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_roundtrip_and_offline_queue() {
    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;

    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&desktop, &mut desktop_rx).await;

    // Téléphone hors ligne : la commande est mise en file.
    let sms = command::Body::SendSms(SendSms {
        address: "+33600000000".into(),
        body: "J'arrive".into(),
        ..Default::default()
    });
    let command_id = desktop.send_command(&phone_id, sms).unwrap();
    let delivered = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::CommandAck {
            command_id: id,
            delivered,
        } if *id == command_id => Some(*delivered),
        _ => None,
    })
    .await;
    assert!(!delivered, "le téléphone est hors ligne");

    // Le téléphone se connecte et reçoit la commande en attente.
    let (phone, mut phone_rx) = start_client(&phone_profile);
    let received = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::Command(c) => Some(c.clone()),
        _ => None,
    })
    .await;
    assert_eq!(received.id, command_id);
    assert!(matches!(received.body, Some(command::Body::SendSms(ref s)) if s.body == "J'arrive"));

    // Il l'exécute ; le PC reçoit le résultat.
    phone.report_result(&received.id, Ok(())).unwrap();
    let result = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::CommandResult(r) if r.command_id == command_id => Some(r.clone()),
        _ => None,
    })
    .await;
    assert!(result.ok);
    assert_eq!(result.executor, phone_id);

    // Commande directe, téléphone en ligne.
    let ring = desktop
        .send_command(&phone_id, command::Body::Ring(RingDevice {}))
        .unwrap();
    let cmd = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::Command(c) if c.id == ring => Some(c.clone()),
        _ => None,
    })
    .await;
    phone
        .report_result(&cmd.id, Err("sonnerie indisponible".into()))
        .unwrap();
    let result = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::CommandResult(r) if r.command_id == ring => Some(r.clone()),
        _ => None,
    })
    .await;
    assert!(!result.ok);
    assert_eq!(result.error, "sonnerie indisponible");

    // Commande vers un appareil inconnu : échec immédiat.
    let bogus = desktop
        .send_command(
            "aaaaaaaaaaaaaaaaaaaaaaaaaa",
            command::Body::Ring(RingDevice {}),
        )
        .unwrap();
    let result = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::CommandResult(r) if r.command_id == bogus => Some(r.clone()),
        _ => None,
    })
    .await;
    assert!(!result.ok);

    phone.shutdown().await;
    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_catch_up_and_restart_from_cache() {
    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;

    // Le téléphone publie pendant que le PC est éteint.
    let (phone, mut phone_rx) = start_client(&phone_profile);
    wait_connected(&phone, &mut phone_rx).await;
    for i in 0..20 {
        phone
            .publish(event::Body::Sms(SmsMessage {
                id: format!("sms{i}"),
                thread_id: "t1".into(),
                address: "+33611111111".into(),
                contact_name: "Bob".into(),
                body: format!("message {i}"),
                date_ms: 1_000 + i,
                ..Default::default()
            }))
            .unwrap();
    }
    phone
        .publish(event::Body::Call(CallEvent {
            call_id: "c1".into(),
            number: "+33611111111".into(),
            contact_name: "Bob".into(),
            state: CallState::Missed as i32,
            started_ms: 5_000,
            ..Default::default()
        }))
        .unwrap();
    // Attend que tout soit acquitté (le téléphone voit ses propres événements numérotés).
    let mut acked = 0;
    wait_for(&mut phone_rx, |e| {
        if matches!(e, ClientEvent::Event(ev) if ev.origin == phone_id) {
            acked += 1;
        }
        (acked == 21).then_some(())
    })
    .await;

    // Le PC démarre et rattrape l'historique.
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_for(&mut desktop_rx, |e| {
        matches!(e, ClientEvent::Synced).then_some(())
    })
    .await;
    {
        let state = desktop.state();
        let conv = state.conversations_sorted()[0];
        assert_eq!(conv.display_name(), "Bob");
        assert_eq!(conv.messages.len(), 20);
        assert_eq!(state.calls_sorted().len(), 1);
    }
    desktop.shutdown().await;
    drop(desktop);

    // Redémarrage : l'état est reconstruit depuis le cache local, hors ligne.
    f.server.shutdown().await;
    let (desktop, _rx) = start_client(&desktop_profile);
    {
        let state = desktop.state();
        assert_eq!(state.conversations_sorted()[0].messages.len(), 20);
        assert_eq!(state.calls_sorted().len(), 1);
    }
    desktop.shutdown().await;
    phone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn paired_device_can_invite_another() {
    let f = Fixture::start();
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&desktop, &mut desktop_rx).await;

    let link = desktop.create_pairing_link(5).await.unwrap();
    let mut uri: PairingUri = link.parse().unwrap();
    uri.addresses = vec![f.server.local_addr.to_string()];
    let phone = f.profile("tel");
    pair(&phone, &uri, "Téléphone invité", DeviceKind::Phone, "test")
        .await
        .unwrap();
    let phone_id = phone.load_config().unwrap().device_id;
    tokio::time::timeout(TIMEOUT, async {
        while desktop.state().device(&phone_id).is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_tokens_are_single_use() {
    let f = Fixture::start();
    let uri = f.pairing_uri();
    pair(&f.profile("a"), &uri, "A", DeviceKind::Phone, "test")
        .await
        .unwrap();
    let err = pair(&f.profile("b"), &uri, "B", DeviceKind::Phone, "test")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("déjà utilisé"), "{err:#}");

    let mut forged = f.pairing_uri();
    forged.token = "AAAAAAAAAAAAAAAAAAAAAAAAAA".into();
    assert!(
        pair(&f.profile("c"), &forged, "C", DeviceKind::Phone, "test")
            .await
            .is_err()
    );

    // Mauvaise empreinte : le client refuse le serveur.
    let mut wrong_fp = f.pairing_uri();
    wrong_fp.ca_fingerprint = relais_crypto::fingerprint(b"autre");
    assert!(
        pair(&f.profile("d"), &wrong_fp, "D", DeviceKind::Phone, "test")
            .await
            .is_err()
    );
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_device_is_disconnected_for_good() {
    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;

    let (phone, mut phone_rx) = start_client(&phone_profile);
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&phone, &mut phone_rx).await;
    wait_connected(&desktop, &mut desktop_rx).await;

    desktop
        .rename_device(&phone_id, "Pixel de Loïc")
        .await
        .unwrap();
    wait_for(&mut desktop_rx, |e| {
        matches!(e, ClientEvent::DevicesChanged).then_some(())
    })
    .await;
    tokio::time::timeout(TIMEOUT, async {
        while desktop.state().device_name(&phone_id) != "Pixel de Loïc" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    desktop.revoke_device(&phone_id).await.unwrap();
    wait_for(&mut phone_rx, |e| {
        matches!(e, ClientEvent::Connection(ConnectionState::Revoked)).then_some(())
    })
    .await;
    tokio::time::timeout(TIMEOUT, async {
        while desktop.state().device(&phone_id).is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Une nouvelle tentative de connexion est refusée.
    drop(phone);
    let (phone, mut phone_rx) = start_client(&phone_profile);
    wait_for(&mut phone_rx, |e| {
        matches!(e, ClientEvent::Connection(ConnectionState::Revoked)).then_some(())
    })
    .await;
    phone.shutdown().await;
    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_between_devices_and_server() {
    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;
    let server_id = f.server.server_id().to_string();

    // Stockage partagé du téléphone.
    let storage = f.dir.path().join("stockage-telephone");
    std::fs::create_dir_all(storage.join("DCIM/Camera")).unwrap();
    let photo: Vec<u8> = (0..1_500_000u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(storage.join("DCIM/Camera/IMG_0001.jpg"), &photo).unwrap();

    let (phone, mut phone_rx) = start_client_with(&phone_profile, Some(storage.clone()));
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&phone, &mut phone_rx).await;
    wait_connected(&desktop, &mut desktop_rx).await;

    // Parcourir et télécharger depuis le téléphone.
    let root = desktop.list_files(&phone_id, "").await.unwrap();
    assert_eq!(root.entries[0].name, "DCIM");
    assert!(root.entries[0].is_dir);
    let camera = desktop.list_files(&phone_id, "DCIM/Camera").await.unwrap();
    assert_eq!(camera.entries[0].size, photo.len() as u64);
    let downloads = f.dir.path().join("telechargements");
    let saved = desktop
        .download_file(&phone_id, "DCIM/Camera/IMG_0001.jpg", &downloads)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), photo);
    assert!(desktop.list_files(&phone_id, "../..").await.is_err());

    // Envoyer un fichier au téléphone : il arrive dans son dossier de réception.
    let doc = f.dir.path().join("rapport.pdf");
    std::fs::write(&doc, b"%PDF-1.7 contenu").unwrap();
    assert_eq!(
        desktop.upload_file(&phone_id, &doc).await.unwrap(),
        "rapport.pdf"
    );
    let received = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::Transfer(t) if t.finished && t.incoming => Some(t.clone()),
        _ => None,
    })
    .await;
    assert!(received.error.is_none());
    assert_eq!(
        std::fs::read(received.path.unwrap()).unwrap(),
        b"%PDF-1.7 contenu"
    );

    // Le serveur sert d'espace de stockage.
    desktop.upload_file(&server_id, &doc).await.unwrap();
    let on_server = desktop.list_files(&server_id, "").await.unwrap();
    assert!(on_server.entries.iter().any(|e| e.name == "rapport.pdf"));
    let back = phone
        .download_file(&server_id, "rapport.pdf", &f.dir.path().join("tel-dl"))
        .await
        .unwrap();
    assert_eq!(std::fs::read(back).unwrap(), b"%PDF-1.7 contenu");

    // Un ordinateur sans dossier partagé refuse poliment.
    let desktop_id = desktop_profile.load_config().unwrap().device_id;
    let err = phone.list_files(&desktop_id, "").await.unwrap_err();
    assert!(err.to_string().contains("ne partage pas"), "{err:#}");

    // Cible hors ligne.
    phone.shutdown().await;
    let err = desktop.list_files(&phone_id, "").await.unwrap_err();
    assert!(err.to_string().contains("hors ligne"), "{err:#}");

    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn screen_sharing_session() {
    use relais_core::{FramePush, ViewerEvent};
    use relais_proto::{
        InputEvent, ScreenFrame, StreamSettings, Tap, Touch, TouchAction, codec, input_event,
    };

    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;
    let (phone, mut phone_rx) = start_client_opts(&phone_profile, relayed());
    let (desktop, mut desktop_rx) = start_client_opts(&desktop_profile, relayed());
    wait_connected(&phone, &mut phone_rx).await;
    wait_connected(&desktop, &mut desktop_rx).await;

    let asked = StreamSettings {
        max_width: 720,
        fps: 30,
        quality: 65,
        bitrate_kbps: 8_000,
        latency_ms: 50,
    };
    let mut viewer = desktop
        .open_screen(&phone_id, asked, &[codec::AV1, codec::H264])
        .await
        .unwrap();
    let (session, settings, codecs) = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenRequested {
            session_id,
            settings,
            codecs,
            ..
        } => Some((session_id.clone(), *settings, codecs.clone())),
        _ => None,
    })
    .await;
    assert_eq!(settings, asked);
    assert_eq!(session, viewer.session_id);
    assert_eq!(codecs, ["av1", "h264", "jpeg"]);

    // Vidéo : rien ne part avant une image clé, puis les images s'enchaînent.
    let video = |i: u8, keyframe: bool| ScreenFrame {
        data: vec![0, 0, 0, 1, i],
        width: 720,
        height: 1600,
        timestamp_ms: i64::from(i),
        codec: codec::H264.to_owned(),
        keyframe,
        seq: 0,
    };
    assert_eq!(
        phone.push_screen_frame(&session, video(0, false)),
        FramePush::KeyframeNeeded
    );
    for i in 1..4u8 {
        assert_eq!(
            phone.push_screen_frame(&session, video(i, i == 1)),
            FramePush::Sent
        );
        match tokio::time::timeout(TIMEOUT, viewer.next()).await.unwrap() {
            Some(ViewerEvent::Frame(frame)) => {
                assert_eq!(frame.data[4], i);
                assert_eq!(frame.seq, u64::from(i));
                assert_eq!(frame.codec, "h264");
                assert_eq!(frame.height, 1600);
            }
            other => panic!("image attendue : {other:?}"),
        }
    }

    // Spectateur qui ne lit plus : sans accusés, le téléphone abandonne les
    // images au lieu d'allonger la file (latence bornée à ~50 ms ici).
    let mut sent = 0;
    let dropped = tokio::time::timeout(TIMEOUT, async {
        loop {
            match phone.push_screen_frame(&session, video(9, false)) {
                FramePush::Sent => sent += 1,
                FramePush::Dropped => break,
                other => panic!("résultat inattendu : {other:?}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(dropped.is_ok(), "aucune image abandonnée");
    assert!(sent < 40, "{sent} images envoyées avant l'abandon");
    // Il relit : les accusés reviennent, une image clé est redemandée.
    let recovered = tokio::time::timeout(TIMEOUT, async {
        loop {
            while viewer.try_next().is_some() {}
            match phone.push_screen_frame(&session, video(10, false)) {
                FramePush::KeyframeNeeded => break,
                FramePush::Closed => panic!("session fermée"),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await;
    assert!(recovered.is_ok(), "pas de demande d'image clé");
    assert_eq!(
        phone.push_screen_frame(&session, video(11, true)),
        FramePush::Sent
    );

    // Le PC touche l'écran.
    assert!(viewer.send_input(InputEvent {
        kind: Some(input_event::Kind::Tap(Tap { x: 0.5, y: 0.25 })),
    }));
    let input = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenInput { input, .. } => Some(input.clone()),
        _ => None,
    })
    .await;
    assert!(matches!(input.kind, Some(input_event::Kind::Tap(t)) if t.x == 0.5 && t.y == 0.25));

    // Mode jeu : doigt posé, déplacé, levé, transmis dans l'ordre.
    let control = viewer.control().unwrap();
    for (action, x) in [
        (TouchAction::TouchDown, 0.1),
        (TouchAction::TouchMove, 0.2),
        (TouchAction::TouchUp, 0.3),
    ] {
        assert!(control.send_input(InputEvent {
            kind: Some(input_event::Kind::Touch(Touch {
                action: action as i32,
                x,
                y: 0.5,
            })),
        }));
    }
    let mut actions = Vec::new();
    while actions.len() < 3 {
        let touch = wait_for(&mut phone_rx, |e| match e {
            ClientEvent::ScreenInput { input, .. } => match &input.kind {
                Some(input_event::Kind::Touch(t)) => Some(*t),
                _ => None,
            },
            _ => None,
        })
        .await;
        actions.push(touch.action);
    }
    assert_eq!(
        actions,
        [
            TouchAction::TouchDown as i32,
            TouchAction::TouchMove as i32,
            TouchAction::TouchUp as i32
        ]
    );

    // Réglages changés en cours de session : le téléphone est prévenu.
    let faster = StreamSettings {
        max_width: 480,
        fps: 60,
        quality: 40,
        bitrate_kbps: 16_000,
        latency_ms: 400,
    };
    assert!(control.set_settings(faster));
    let applied = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenSettings {
            session_id,
            settings,
        } if *session_id == session => Some(*settings),
        _ => None,
    })
    .await;
    assert_eq!(applied, faster);

    // Latence : le ping revient en mesure d'aller-retour.
    assert!(control.ping());
    let latency = tokio::time::timeout(TIMEOUT, async {
        loop {
            match viewer.next().await {
                Some(ViewerEvent::Latency(ms)) => break ms,
                Some(_) => continue,
                None => panic!("session terminée"),
            }
        }
    })
    .await
    .unwrap();
    assert!(latency < 5_000, "latence : {latency} ms");
    // Une tâche de fond (ping) ne garde qu'une référence faible : elle ne doit
    // pas empêcher l'arrêt de la session.
    let background = control.downgrade();
    drop(control);

    // Le PC arrête : le téléphone est prévenu.
    viewer.stop();
    wait_for(&mut phone_rx, |e| {
        matches!(e, ClientEvent::ScreenStopped { session_id } if *session_id == session)
            .then_some(())
    })
    .await;
    assert!(background.upgrade().is_none());

    // Refus côté téléphone (autorisation refusée).
    let mut viewer = desktop.open_screen(&phone_id, asked, &[]).await.unwrap();
    let session = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenRequested { session_id, .. } => Some(session_id.clone()),
        _ => None,
    })
    .await;
    phone.reject_screen(&session, "Partage refusé sur le téléphone");
    match tokio::time::timeout(TIMEOUT, viewer.next()).await.unwrap() {
        Some(ViewerEvent::Ended(Some(reason))) => assert!(reason.contains("refusé")),
        other => panic!("refus attendu : {other:?}"),
    }

    phone.shutdown().await;
    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn screen_goes_direct_on_the_same_network() {
    use relais_core::{FramePush, ViewerEvent};
    use relais_proto::{InputEvent, ScreenFrame, StreamSettings, Tap, codec, input_event};

    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;
    let (phone, mut phone_rx) = start_client(&phone_profile);
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&phone, &mut phone_rx).await;
    wait_connected(&desktop, &mut desktop_rx).await;

    let mut viewer = desktop
        .open_screen(&phone_id, StreamSettings::default(), &[codec::H264])
        .await
        .unwrap();
    let session = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenRequested { session_id, .. } => Some(session_id.clone()),
        _ => None,
    })
    .await;
    // Même machine, donc même réseau : les deux côtés passent en direct.
    wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenPath { session_id, direct } if *session_id == session => {
            assert!(direct);
            Some(())
        }
        _ => None,
    })
    .await;
    let direct = tokio::time::timeout(TIMEOUT, async {
        loop {
            match viewer.next().await {
                Some(ViewerEvent::Path { direct }) => break direct,
                Some(_) => continue,
                None => panic!("session terminée"),
            }
        }
    })
    .await
    .unwrap();
    assert!(direct);

    // Vidéo par le chemin direct, à partir d'une image clé.
    let video = |i: u8, keyframe: bool| ScreenFrame {
        data: vec![0, 0, 0, 1, i],
        width: 720,
        height: 1600,
        codec: codec::H264.to_owned(),
        keyframe,
        ..Default::default()
    };
    let mut received = Vec::new();
    for i in 1..=5u8 {
        let outcome = phone.push_screen_frame(&session, video(i, i == 1));
        assert_eq!(outcome, FramePush::Sent, "image {i}");
        match tokio::time::timeout(TIMEOUT, viewer.next()).await.unwrap() {
            Some(ViewerEvent::Frame(frame)) => received.push(frame.data[4]),
            other => panic!("image attendue : {other:?}"),
        }
    }
    assert_eq!(received, [1, 2, 3, 4, 5]);

    // Gestes et mesure de latence par le même chemin.
    assert!(viewer.send_input(InputEvent {
        kind: Some(input_event::Kind::Tap(Tap { x: 0.25, y: 0.75 })),
    }));
    let input = wait_for(&mut phone_rx, |e| match e {
        ClientEvent::ScreenInput { input, .. } => Some(input.clone()),
        _ => None,
    })
    .await;
    assert!(matches!(input.kind, Some(input_event::Kind::Tap(t)) if t.x == 0.25));
    assert!(viewer.control().unwrap().ping());
    let latency = tokio::time::timeout(TIMEOUT, async {
        loop {
            match viewer.next().await {
                Some(ViewerEvent::Latency(ms)) => break ms,
                Some(_) => continue,
                None => panic!("session terminée"),
            }
        }
    })
    .await
    .unwrap();
    assert!(latency < 5_000);

    // Arrêt côté PC : le téléphone est prévenu (par le tunnel relayé).
    viewer.stop();
    wait_for(&mut phone_rx, |e| {
        matches!(e, ClientEvent::ScreenStopped { session_id } if *session_id == session)
            .then_some(())
    })
    .await;

    phone.shutdown().await;
    desktop.shutdown().await;
    f.server.shutdown().await;
}

#[allow(dead_code)]
fn assert_exists(p: &Path) {
    assert!(p.exists(), "{} absent", p.display());
}

#[tokio::test(flavor = "multi_thread")]
async fn features_can_be_turned_off_per_device() {
    use relais_proto::feature;

    let f = Fixture::start();
    let phone_profile = f.pair("Téléphone", DeviceKind::Phone).await;
    let desktop_profile = f.pair("PC", DeviceKind::Desktop).await;
    let phone_id = phone_profile.load_config().unwrap().device_id;
    let desktop_id = desktop_profile.load_config().unwrap().device_id;
    let storage = f.dir.path().join("stockage");
    std::fs::create_dir_all(&storage).unwrap();
    let (phone, mut phone_rx) = start_client_with(&phone_profile, Some(storage));
    let (desktop, mut desktop_rx) = start_client(&desktop_profile);
    wait_connected(&phone, &mut phone_rx).await;
    wait_connected(&desktop, &mut desktop_rx).await;

    // Le serveur annonce sa version (comparée à celle de l'application).
    let info = desktop.server_info();
    assert!(info.reported);
    assert_eq!(info.version, relais_server::version());

    // Capacités annoncées et vues par les autres appareils (liste mise à jour
    // quand le téléphone se connecte).
    let has_caps = |c: &Client| {
        c.state()
            .device(&phone_id)
            .is_some_and(|d| d.capabilities.iter().any(|c| c == feature::MESSAGES))
    };
    if !has_caps(&desktop) {
        wait_for(&mut desktop_rx, |e| {
            matches!(e, ClientEvent::DevicesChanged)
                .then_some(())
                .filter(|_| has_caps(&desktop))
        })
        .await;
    }

    // L'ordinateur coupe les notifications : le serveur ne les lui envoie plus.
    desktop.set_feature(feature::NOTIFICATIONS, false).unwrap();
    assert!(!desktop.feature_enabled(feature::NOTIFICATIONS));
    wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::DevicesChanged => desktop
            .state()
            .device(&desktop_id)
            .is_some_and(|d| {
                d.disabled_features
                    .iter()
                    .any(|f| f == feature::NOTIFICATIONS)
            })
            .then_some(()),
        _ => None,
    })
    .await;
    phone
        .publish(notification("n1", "Pendant la coupure"))
        .unwrap();
    phone
        .publish(event::Body::Sms(SmsMessage {
            id: "sms:1".into(),
            thread_id: "1".into(),
            address: "+33600000000".into(),
            body: "Repère".into(),
            date_ms: relais_proto::now_ms(),
            ..Default::default()
        }))
        .unwrap();
    // Les événements arrivent dans l'ordre : le SMS sert de repère.
    let first = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::Event(ev) => ev.body.clone(),
        _ => None,
    })
    .await;
    assert!(matches!(first, event::Body::Sms(_)), "reçu : {first:?}");
    assert!(desktop.state().notifications_sorted().is_empty());

    // Le téléphone coupe les messages et les fichiers : commandes et tunnels refusés.
    phone.set_feature(feature::MESSAGES, false).unwrap();
    phone.set_feature(feature::FILES, false).unwrap();
    wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::DevicesChanged => desktop
            .state()
            .device(&phone_id)
            .is_some_and(|d| d.disabled_features.len() == 2)
            .then_some(()),
        _ => None,
    })
    .await;
    let id = desktop
        .send_command(
            &phone_id,
            command::Body::SendSms(SendSms {
                address: "+33611111111".into(),
                body: "Ne doit pas partir".into(),
                ..Default::default()
            }),
        )
        .unwrap();
    let result = wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::CommandResult(r) if r.command_id == id => Some(r.clone()),
        _ => None,
    })
    .await;
    assert!(!result.ok);
    assert!(result.error.contains("désactivé"), "{}", result.error);
    let err = desktop.list_files(&phone_id, "").await.unwrap_err();
    assert!(err.to_string().contains("désactivé"), "{err:#}");
    // Un SMS publié pendant la coupure n'est pas envoyé.
    assert_eq!(
        phone
            .publish(event::Body::Sms(SmsMessage {
                id: "sms:2".into(),
                body: "Coupé".into(),
                ..Default::default()
            }))
            .unwrap(),
        ""
    );

    // L'ordinateur réactive les notifications : celle manquée est récupérée.
    desktop.set_feature(feature::NOTIFICATIONS, true).unwrap();
    wait_for(&mut desktop_rx, |e| match e {
        ClientEvent::Event(ev) => matches!(
            &ev.body,
            Some(event::Body::NotificationPosted(n)) if n.key == "n1"
        )
        .then_some(()),
        _ => None,
    })
    .await;
    // Celles reçues avant la coupure sont de nouveau affichées, avec la manquée.
    assert!(
        desktop
            .state()
            .notifications_sorted()
            .iter()
            .any(|n| n.data.key == "n1")
    );

    // Le choix survit au redémarrage.
    phone.shutdown().await;
    let (phone, _rx) = start_client_with(&phone_profile, None);
    assert!(!phone.feature_enabled(feature::MESSAGES));
    assert!(phone.feature_enabled(feature::NOTIFICATIONS));
    phone.shutdown().await;
    desktop.shutdown().await;
    f.server.shutdown().await;
}
