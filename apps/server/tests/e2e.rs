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
    let client = Client::start(
        profile.clone(),
        ClientOptions {
            app_version: "test".into(),
            platform: "test".into(),
        },
    )
    .unwrap();
    let rx = client.subscribe();
    (client, rx)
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

#[allow(dead_code)]
fn assert_exists(p: &Path) {
    assert!(p.exists(), "{} absent", p.display());
}
