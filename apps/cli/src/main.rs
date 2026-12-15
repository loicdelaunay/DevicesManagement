//! `relais` : appairer un appareil et simuler son comportement depuis un terminal.
//!
//! Exemples :
//!
//! ```text
//! relais --profile ./tel pair "relais://pair?..." --name "Téléphone de test" --kind phone
//! relais --profile ./tel listen --auto-reply
//! relais --profile ./tel notify --app WhatsApp --title Alice --text "On se voit ce soir ?"
//! relais --profile ./pc sms --to <id-du-téléphone> --number +33600000000 --text "J'arrive"
//! ```

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use relais_core::{Client, ClientEvent, ClientOptions, ConnectionState, Profile, pair};
use relais_crypto::PairingUri;
use relais_proto::{DeviceKind, NotificationPosted, RingDevice, SendSms, command, event};
use tokio::sync::broadcast;

mod demo;
mod demo_screen;

#[derive(Parser)]
#[command(name = "relais", version = relais_core::app_version(), about = "Client Relais en ligne de commande")]
struct Cli {
    /// Dossier de l'appareil simulé (clé, certificat, cache).
    #[arg(
        long,
        env = "RELAIS_PROFILE",
        default_value = "relais-profile",
        global = true
    )]
    profile: PathBuf,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum FilesAction {
    /// Liste un dossier.
    Ls {
        device: String,
        #[arg(default_value = "")]
        path: String,
    },
    /// Télécharge un fichier.
    Get {
        device: String,
        path: String,
        #[arg(long, default_value = ".")]
        to: PathBuf,
    },
    /// Envoie un fichier.
    Put { device: String, file: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Phone,
    Desktop,
    Tablet,
}

#[derive(Subcommand)]
enum Commands {
    /// Appaire ce profil avec un serveur à partir d'un lien `relais://pair?...`.
    Pair {
        link: String,
        #[arg(long, default_value = "Appareil de test")]
        name: String,
        #[arg(long, value_enum, default_value = "desktop")]
        kind: Kind,
    },
    /// Reste connecté et affiche tout ce qui arrive.
    Listen {
        /// Répond automatiquement « OK » aux commandes reçues (téléphone simulé).
        #[arg(long)]
        auto_reply: bool,
        /// Dossier partagé (parcourable et téléchargeable par les autres appareils).
        #[arg(long)]
        share: Option<PathBuf>,
        /// Accepte les sessions de contrôle à distance avec un écran de test animé.
        #[arg(long)]
        screen: bool,
        /// Formats que l'écran de test peut produire (ex. « h264,jpeg ») ; par
        /// défaut tous : av1, h264, jpeg.
        #[arg(long, value_delimiter = ',')]
        screen_codecs: Vec<String>,
        /// N'ouvre pas de chemin direct (même réseau) : tout passe par le serveur.
        #[arg(long)]
        no_direct: bool,
    },
    /// Fichiers d'un autre appareil (ou du serveur).
    Files {
        #[command(subcommand)]
        action: FilesAction,
    },
    /// Publie une notification (comme le ferait un téléphone).
    Notify {
        #[arg(long, default_value = "Test")]
        app: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        text: String,
    },
    /// Demande à un téléphone d'envoyer un SMS.
    Sms {
        /// Identifiant de l'appareil qui envoie le SMS.
        #[arg(long)]
        to: String,
        #[arg(long)]
        number: String,
        #[arg(long)]
        text: String,
    },
    /// Fait sonner un appareil.
    Ring { device_id: String },
    /// Publie un jeu de données réaliste (SMS, appels, notifications, batterie)
    /// comme le ferait un téléphone, pour essayer l'interface sans Android.
    Demo {
        /// Termine par un appel entrant qui sonne.
        #[arg(long)]
        ringing: bool,
    },
    /// Liste les appareils de la flotte.
    Devices,
    /// Affiche ou change les fonctions synchronisées par cet appareil
    /// (notifications, messages, calls, files, remote_control, clipboard, status).
    Features {
        /// Fonctions à activer.
        #[arg(long = "on")]
        on: Vec<String>,
        /// Fonctions à couper.
        #[arg(long = "off")]
        off: Vec<String>,
    },
    /// Supprime l'appairage local de ce profil.
    Forget,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RELAIS_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let cli = Cli::parse();
    let profile = Profile::new(&cli.profile);

    match cli.command {
        Commands::Pair { link, name, kind } => {
            if profile.is_paired() {
                bail!(
                    "ce profil est déjà appairé ({}), utilisez `relais forget` d'abord",
                    cli.profile.display()
                );
            }
            let uri: PairingUri = link.parse()?;
            let kind = match kind {
                Kind::Phone => DeviceKind::Phone,
                Kind::Desktop => DeviceKind::Desktop,
                Kind::Tablet => DeviceKind::Tablet,
            };
            let outcome = pair(&profile, &uri, &name, kind, std::env::consts::OS).await?;
            println!("Appairé avec « {} ».", outcome.config.server_name);
            println!(
                "  Identifiant de cet appareil : {}",
                outcome.config.device_id
            );
            println!(
                "  Code de vérification        : {}",
                outcome.verification_code
            );
        }
        Commands::Listen {
            auto_reply,
            share,
            screen,
            screen_codecs,
            no_direct,
        } => {
            let options = ClientOptions {
                shared_dir: share,
                direct_screen: !no_direct,
                ..ClientOptions::default()
            };
            let (client, mut rx) = connect_with(&profile, options).await?;
            let client = std::sync::Arc::new(client);
            println!("Connecté. Ctrl+C pour quitter.");
            let mut screens = demo_screen::Screens {
                codecs: (!screen_codecs.is_empty()).then_some(screen_codecs),
                ..Default::default()
            };
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => break,
                    event = rx.recv() => match event {
                        Ok(event) => {
                            print_event(&client, &event);
                            if let (true, ClientEvent::Command(cmd)) = (auto_reply, &event) {
                                client.report_result(&cmd.id, Ok(()))?;
                                println!("  → répondu OK");
                            }
                            if screen {
                                screens.handle(&client, &event);
                            } else if let ClientEvent::ScreenRequested { session_id, .. } = &event {
                                client.reject_screen(session_id, "cet appareil ne partage pas son écran (option --screen)");
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => println!("({n} événements sautés)"),
                        Err(_) => break,
                    }
                }
            }
            client.shutdown().await;
        }
        Commands::Files { action } => {
            let (client, _rx) = connect(&profile).await?;
            match action {
                FilesAction::Ls { device, path } => {
                    let listing = client.list_files(&device, &path).await?;
                    println!("/{}", listing.path);
                    for e in listing.entries {
                        if e.is_dir {
                            println!("  {}/", e.name);
                        } else {
                            println!("  {}  ({} o)", e.name, e.size);
                        }
                    }
                }
                FilesAction::Get { device, path, to } => {
                    let saved = client.download_file(&device, &path, &to).await?;
                    println!("Enregistré : {}", saved.display());
                }
                FilesAction::Put { device, file } => {
                    let name = client.upload_file(&device, &file).await?;
                    println!("Envoyé, enregistré sous « {name} ».");
                }
            }
            client.shutdown().await;
        }
        Commands::Notify { app, title, text } => {
            let (client, mut rx) = connect(&profile).await?;
            let id = client.publish(event::Body::NotificationPosted(NotificationPosted {
                key: relais_proto::new_id(),
                app_package: format!("cli.{}", app.to_lowercase()),
                app_name: app,
                title,
                text,
                posted_ms: relais_proto::now_ms(),
                ..Default::default()
            }))?;
            wait(
                &mut rx,
                |e| matches!(e, ClientEvent::Event(ev) if ev.id == id),
            )
            .await?;
            println!("Notification publiée.");
            client.shutdown().await;
        }
        Commands::Sms { to, number, text } => {
            let (client, mut rx) = connect(&profile).await?;
            let id = client.send_command(
                &to,
                command::Body::SendSms(SendSms {
                    address: number,
                    body: text,
                    ..Default::default()
                }),
            )?;
            report_command(&client, &mut rx, &id).await?;
            client.shutdown().await;
        }
        Commands::Ring { device_id } => {
            let (client, mut rx) = connect(&profile).await?;
            let id = client.send_command(&device_id, command::Body::Ring(RingDevice {}))?;
            report_command(&client, &mut rx, &id).await?;
            client.shutdown().await;
        }
        Commands::Demo { ringing } => {
            let (client, mut rx) = connect(&profile).await?;
            let ids = demo::publish(&client, ringing)?;
            let mut pending: std::collections::HashSet<String> = ids.into_iter().collect();
            wait(&mut rx, |e| {
                if let ClientEvent::Event(ev) = e {
                    pending.remove(&ev.id);
                }
                pending.is_empty()
            })
            .await?;
            println!("Données de démonstration publiées.");
            client.shutdown().await;
        }
        Commands::Devices => {
            let (client, _rx) = connect(&profile).await?;
            {
                let state = client.state();
                for d in &state.devices {
                    let kind = match DeviceKind::try_from(d.kind) {
                        Ok(DeviceKind::Phone) => "téléphone",
                        Ok(DeviceKind::Tablet) => "tablette",
                        Ok(DeviceKind::Server) => "serveur",
                        _ => "ordinateur",
                    };
                    let me = if d.id == state.device_id {
                        " (cet appareil)"
                    } else {
                        ""
                    };
                    let online = if d.online { "en ligne" } else { "hors ligne" };
                    println!("{}  {:<10} {:<10} {}{me}", d.id, kind, online, d.name);
                    if !d.disabled_features.is_empty() {
                        println!("    coupé : {}", d.disabled_features.join(", "));
                    }
                }
            }
            client.shutdown().await;
        }
        Commands::Features { on, off } => {
            let (client, mut rx) = connect(&profile).await?;
            for name in &on {
                client.set_feature(name, true)?;
            }
            for name in &off {
                client.set_feature(name, false)?;
            }
            if !on.is_empty() || !off.is_empty() {
                // Laisse le temps d'annoncer le changement au serveur.
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    while let Ok(e) = rx.recv().await {
                        if matches!(e, ClientEvent::DevicesChanged) {
                            break;
                        }
                    }
                })
                .await;
            }
            for name in relais_proto::feature::ALL {
                let state = if client.feature_enabled(name) {
                    "activé"
                } else {
                    "coupé"
                };
                println!("{:<16} {state}", name);
            }
            client.shutdown().await;
        }
        Commands::Forget => {
            profile.forget()?;
            println!("Appairage local supprimé.");
        }
    }
    Ok(())
}

async fn connect(profile: &Profile) -> Result<(Client, broadcast::Receiver<ClientEvent>)> {
    connect_with(profile, ClientOptions::default()).await
}

async fn connect_with(
    profile: &Profile,
    options: ClientOptions,
) -> Result<(Client, broadcast::Receiver<ClientEvent>)> {
    let client = Client::start(profile.clone(), options)?;
    let mut rx = client.subscribe();
    if client.connection_state() != ConnectionState::Connected {
        wait(&mut rx, |e| {
            matches!(
                e,
                ClientEvent::Connection(ConnectionState::Connected | ConnectionState::Revoked)
            )
        })
        .await
        .context("serveur injoignable")?;
    }
    if client.connection_state() == ConnectionState::Revoked {
        bail!("cet appareil a été révoqué");
    }
    Ok((client, rx))
}

async fn wait(
    rx: &mut broadcast::Receiver<ClientEvent>,
    mut done: impl FnMut(&ClientEvent) -> bool,
) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await {
                Ok(e) if done(&e) => return Ok(()),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => return Err(anyhow::anyhow!(e)),
            }
        }
    })
    .await
    .context("délai dépassé")?
}

async fn report_command(
    client: &Client,
    rx: &mut broadcast::Receiver<ClientEvent>,
    id: &str,
) -> Result<()> {
    let mut queued = false;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await {
                Ok(ClientEvent::CommandAck {
                    command_id,
                    delivered,
                }) if command_id == id => {
                    if !delivered {
                        queued = true;
                        println!(
                            "Appareil hors ligne : commande mise en file (livrée à sa reconnexion)."
                        );
                        return;
                    }
                }
                Ok(ClientEvent::CommandResult(r)) if r.command_id == id => {
                    if r.ok {
                        println!("Exécutée par {}.", client.state().device_name(&r.executor));
                    } else {
                        println!("Échec : {}", r.error);
                    }
                    return;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        if !queued {
            println!("Pas de réponse de l'appareil pour l'instant.");
        }
    });
    Ok(())
}

fn print_event(client: &Client, event: &ClientEvent) {
    match event {
        ClientEvent::Connection(state) => println!("[connexion] {state:?}"),
        ClientEvent::FeaturesChanged => println!("[fonctions] changées"),
        ClientEvent::ServerInfo => {
            let info = client.server_info();
            println!(
                "[serveur] version {} ; dernière publiée : {}",
                if info.version.is_empty() {
                    "?"
                } else {
                    &info.version
                },
                if info.latest_version.is_empty() {
                    "?"
                } else {
                    &info.latest_version
                }
            );
        }
        ClientEvent::DevicesChanged => {
            let state = client.state();
            let online: Vec<_> = state
                .devices
                .iter()
                .filter(|d| d.online)
                .map(|d| d.name.as_str())
                .collect();
            println!("[appareils] en ligne : {}", online.join(", "));
        }
        ClientEvent::Event(ev) => {
            let state = client.state();
            let from = state.device_name(&ev.origin);
            match &ev.body {
                Some(event::Body::NotificationPosted(n)) => {
                    println!(
                        "[notification] {from} · {} — {} : {}",
                        n.app_name, n.title, n.text
                    )
                }
                Some(event::Body::NotificationRemoved(n)) => {
                    println!("[notification retirée] {from} · {}", n.key)
                }
                Some(event::Body::Sms(m)) => {
                    let who = if m.contact_name.is_empty() {
                        &m.address
                    } else {
                        &m.contact_name
                    };
                    let dir = if m.outgoing { "→" } else { "←" };
                    println!("[sms] {from} {dir} {who} : {}", m.body)
                }
                Some(event::Body::Call(c)) => {
                    let who = if c.contact_name.is_empty() {
                        &c.number
                    } else {
                        &c.contact_name
                    };
                    println!(
                        "[appel] {from} · {who} : {:?}",
                        relais_proto::CallState::try_from(c.state).unwrap_or_default()
                    )
                }
                None => {}
            }
        }
        ClientEvent::Command(cmd) => {
            let state = client.state();
            println!(
                "[commande] de {} : {:?}",
                state.device_name(&cmd.origin),
                cmd.body
            )
        }
        ClientEvent::CommandAck {
            command_id,
            delivered,
        } => {
            println!(
                "[commande {command_id}] {}",
                if *delivered { "transmise" } else { "en file" }
            )
        }
        ClientEvent::CommandResult(r) => println!(
            "[résultat {}] {}",
            r.command_id,
            if r.ok {
                "OK".to_owned()
            } else {
                format!("échec : {}", r.error)
            }
        ),
        ClientEvent::Synced => println!("[synchronisé]"),
        ClientEvent::Transfer(t) if t.finished => println!(
            "[transfert] {} {} : {}",
            if t.incoming { "reçu" } else { "envoyé" },
            t.name,
            t.error.as_deref().unwrap_or("OK")
        ),
        ClientEvent::Transfer(_) => {}
        ClientEvent::ScreenRequested {
            from,
            settings,
            codecs,
            ..
        } => println!(
            "[écran] demandé par {} ({} px, {} i/s, {} kbit/s, latence {} ms, formats {})",
            client.state().device_name(from),
            settings.max_width,
            settings.fps,
            settings.bitrate_kbps,
            settings.latency_ms,
            codecs.join(", ")
        ),
        ClientEvent::ScreenSettings { settings, .. } => println!(
            "[écran] réglages : {} px, {} i/s, {} kbit/s, latence {} ms",
            settings.max_width, settings.fps, settings.bitrate_kbps, settings.latency_ms
        ),
        ClientEvent::ScreenInput { input, .. } => println!("[écran] geste : {:?}", input.kind),
        ClientEvent::ScreenStopped { .. } => println!("[écran] session terminée"),
        ClientEvent::ScreenPath { direct, .. } => println!(
            "[écran] chemin : {}",
            if *direct {
                "direct (même réseau)"
            } else {
                "via le serveur"
            }
        ),
    }
}
