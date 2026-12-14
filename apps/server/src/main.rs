//! `relaisd` : serveur on-premise Relais et son outil d'administration.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use relais_proto::{DeviceKind, DeviceStatus};
use relais_server::{InitOptions, Paths, ServerContext, config};

#[derive(Parser)]
#[command(name = "relaisd", version = relais_server::version(), about = "Serveur on-premise Relais")]
struct Cli {
    /// Dossier de données du serveur.
    #[arg(
        long,
        env = "RELAIS_DATA_DIR",
        default_value = "/var/lib/relais",
        global = true
    )]
    data_dir: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialise un nouveau serveur (autorité de la flotte, identité, configuration).
    Init {
        /// Nom affiché dans les applications.
        #[arg(long, default_value = "Serveur Relais")]
        name: String,
        /// Adresse d'écoute QUIC (UDP).
        #[arg(long, default_value = "0.0.0.0:4433")]
        listen: SocketAddr,
        /// Adresse annoncée aux appareils (hôte:port). Répétable. Par défaut : IP locale détectée.
        #[arg(long = "public-address")]
        public_addresses: Vec<String>,
    },
    /// Lance le serveur.
    Run,
    /// Crée un lien d'appairage à usage unique (affiché aussi en QR code).
    Pair {
        /// Durée de validité en minutes (par défaut : valeur de la configuration).
        #[arg(long)]
        ttl_minutes: Option<u64>,
        /// N'affiche pas le QR code.
        #[arg(long)]
        no_qr: bool,
    },
    /// Liste les appareils de la flotte.
    Devices,
    /// Renomme un appareil.
    Rename { device_id: String, name: String },
    /// Révoque un appareil (il ne pourra plus se connecter).
    Revoke { device_id: String },
    /// Affiche la configuration et l'état du serveur.
    Status,
    /// Installe la dernière version publiée du serveur (droits administrateur
    /// pour une installation système), puis redémarre le service.
    Update {
        /// Affiche seulement les versions, sans rien installer.
        #[arg(long)]
        check: bool,
        /// Mode automatique (service relaisd-update) : rien si `auto_update = false`.
        #[arg(long)]
        auto: bool,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RELAIS_LOG")
                .unwrap_or_else(|_| "info,quinn=warn".into()),
        )
        .init();
    let cli = Cli::parse();
    let paths = Paths::new(&cli.data_dir);
    // La mise à jour s'exécute en root et ne crée aucun fichier de données.
    if !matches!(cli.command, Commands::Update { .. }) {
        check_owner(&paths)?;
    }

    match cli.command {
        Commands::Init {
            name,
            listen,
            mut public_addresses,
        } => {
            if public_addresses.is_empty() {
                let ip = config::detect_local_ip()
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| "127.0.0.1".into());
                public_addresses.push(format!("{ip}:{}", listen.port()));
            }
            let config = relais_server::init(
                &paths,
                InitOptions {
                    name,
                    listen,
                    public_addresses,
                },
            )?;
            let ctx = ServerContext::load(paths.clone())?;
            println!("Serveur initialisé dans {}", paths.data_dir.display());
            println!("  Nom                 : {}", config.name);
            println!("  Écoute (UDP)        : {}", config.listen);
            println!(
                "  Adresses annoncées  : {}",
                config.public_addresses.join(", ")
            );
            println!("  Empreinte autorité  : {}", ctx.ca_fingerprint());
            println!();
            println!("Étapes suivantes :");
            println!(
                "  1. Vérifiez `public_addresses` dans {}",
                paths.config().display()
            );
            println!(
                "  2. Ouvrez le port UDP {} sur le pare-feu",
                config.listen.port()
            );
            println!("  3. Lancez `relaisd run` puis `relaisd pair` pour chaque appareil");
        }
        Commands::Run => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(async {
                let ctx = ServerContext::load(paths)?;
                let server = relais_server::start(ctx)?;
                shutdown_signal().await;
                tracing::info!("arrêt demandé");
                server.shutdown().await;
                anyhow::Ok(())
            })?;
        }
        Commands::Pair { ttl_minutes, no_qr } => {
            let ctx = ServerContext::load(paths)?;
            let minutes = ttl_minutes.unwrap_or(u64::from(ctx.config.pairing_ttl_minutes));
            let uri = ctx.create_pairing_uri(Duration::from_secs(minutes * 60))?;
            let link = uri.to_string();
            if !no_qr {
                let code = QrCode::new(link.as_bytes())?;
                let image = code
                    .render::<Dense1x2>()
                    .dark_color(Dense1x2::Light)
                    .light_color(Dense1x2::Dark)
                    .quiet_zone(true)
                    .build();
                println!("{image}");
            }
            println!(
                "Scannez ce QR code avec le téléphone, ou collez ce lien dans l'application :"
            );
            println!();
            println!("{link}");
            println!();
            println!("Valable {minutes} minutes, pour un seul appareil.");
        }
        Commands::Devices => {
            let ctx = ServerContext::load(paths)?;
            let devices = ctx.store.devices()?;
            println!(
                "{:<28} {:<10} {:<24} {:<10} DERNIÈRE CONNEXION",
                "IDENTIFIANT", "TYPE", "NOM", "VERSION"
            );
            for d in devices {
                let kind = match DeviceKind::try_from(d.kind) {
                    Ok(DeviceKind::Phone) => "téléphone",
                    Ok(DeviceKind::Tablet) => "tablette",
                    Ok(DeviceKind::Server) => "serveur",
                    _ => "ordinateur",
                };
                let seen = if d.id == ctx.server_id.as_str() {
                    "—".to_owned()
                } else if d.last_seen_ms == 0 {
                    "jamais".to_owned()
                } else {
                    format_age(relais_proto::now_ms() - d.last_seen_ms)
                };
                println!(
                    "{:<28} {:<10} {:<24} {:<10} {seen}",
                    d.id, kind, d.name, d.app_version
                );
            }
        }
        Commands::Rename { device_id, name } => {
            let ctx = ServerContext::load(paths)?;
            if !ctx.store.rename_device(&device_id, name.trim())? {
                bail!("appareil inconnu : {device_id}");
            }
            println!("Appareil renommé.");
        }
        Commands::Revoke { device_id } => {
            let ctx = ServerContext::load(paths)?;
            if device_id == ctx.server_id.as_str() {
                bail!("le serveur ne peut pas être révoqué");
            }
            if !ctx.store.revoke_device(&device_id)? {
                bail!("appareil inconnu ou déjà révoqué : {device_id}");
            }
            println!("Appareil révoqué (déconnecté sous 30 secondes si le serveur tourne).");
        }
        Commands::Update { check, auto } => run_update(&paths, check, auto)?,
        Commands::Status => {
            let ctx = ServerContext::load(paths.clone())?;
            println!("Relais {}", relais_server::version());
            println!("  Dossier             : {}", paths.data_dir.display());
            println!("  Nom                 : {}", ctx.config.name);
            println!("  Identifiant         : {}", ctx.server_id);
            println!("  Écoute (UDP)        : {}", ctx.config.listen);
            println!(
                "  Adresses annoncées  : {}",
                ctx.config.public_addresses.join(", ")
            );
            println!("  Empreinte autorité  : {}", ctx.ca_fingerprint());
            println!(
                "  Appareils           : {}",
                ctx.store.devices()?.len().saturating_sub(1)
            );
            println!("  Événements stockés  : {}", ctx.store.latest_event_seq()?);
            if let Some(status) = ctx
                .store
                .device(ctx.server_id.as_str())?
                .and_then(|d| d.status)
                .and_then(|b| <DeviceStatus as prost::Message>::decode(b.as_slice()).ok())
            {
                println!(
                    "  Mémoire             : {} / {} Mo",
                    status.memory_used_bytes / 1_048_576,
                    status.memory_total_bytes / 1_048_576
                );
                println!(
                    "  Disque libre        : {} / {} Go",
                    status.storage_free_bytes / 1_073_741_824,
                    status.storage_total_bytes / 1_073_741_824
                );
            }
        }
    }
    Ok(())
}

/// Refuse de travailler en root sur un dossier appartenant à un autre utilisateur
/// (typiquement « relais ») : les fichiers créés appartiendraient à root et le
/// service ne pourrait plus écrire dans sa base.
/// `relaisd update` : vérifie, télécharge, vérifie l'empreinte, installe, redémarre.
fn run_update(paths: &Paths, check: bool, auto: bool) -> Result<()> {
    use relais_server::update;

    let request = paths.data_dir.join(update::REQUEST_FILE);
    let config = config::Config::load(&paths.config())?;
    if auto && !config.auto_update {
        println!("Mise à jour automatique désactivée (auto_update = false).");
        let _ = std::fs::remove_file(&request);
        return Ok(());
    }
    let current = relais_server::version();
    let release = relais_update::fetch_latest(&config.update_url)?;
    println!("Version installée : {current}");
    println!("Dernière version  : {} ({})", release.version, release.page);
    if !relais_update::is_newer(&release.version, current) {
        println!("Le serveur est à jour.");
        let _ = std::fs::remove_file(&request);
        return Ok(());
    }
    if check {
        println!("Mise à jour disponible : relancez sans --check pour l'installer.");
        return Ok(());
    }
    let kind = update::install_kind()?;
    if let update::InstallKind::Binary(exe) = &kind
        && !update::can_replace(exe)
    {
        bail!(
            "impossible de remplacer {} : relancez avec les droits administrateur (sudo relaisd update)",
            exe.display()
        );
    }
    update::install(&release, &kind, &mut |line| println!("{line}"))?;
    let _ = std::fs::remove_file(&request);
    if update::restart_systemd_service() {
        println!("Service relaisd redémarré.");
    } else {
        println!("Redémarrez le serveur pour utiliser la nouvelle version.");
    }
    Ok(())
}

fn check_owner(paths: &Paths) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let euid = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Uid:"))
                    .and_then(|l| l.split_whitespace().nth(2))
                    .and_then(|v| v.parse::<u32>().ok())
            });
        if let (Some(0), Ok(meta)) = (euid, std::fs::metadata(&paths.data_dir))
            && meta.uid() != 0
        {
            bail!(
                "le dossier {} appartient à un autre utilisateur : lancez la commande avec lui, \
                 par exemple « sudo -u relais relaisd … »",
                paths.data_dir.display()
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = paths;
    Ok(())
}

fn format_age(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    match secs {
        0..=59 => "à l'instant".to_owned(),
        60..=3599 => format!("il y a {} min", secs / 60),
        3600..=86_399 => format!("il y a {} h", secs / 3600),
        _ => format!("il y a {} j", secs / 86_400),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("signal SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
