//! Fichiers partagés entre appareils Relais.
//!
//! - [`FileArea`] : dossier partagé d'un appareil (stockage du téléphone, dossier
//!   « Relais » d'un ordinateur, espace du serveur). Les chemins reçus sont
//!   relatifs et ne peuvent jamais sortir du dossier.
//! - [`serve_tunnel`] : côté cible, répond aux tunnels `fs.list`, `fs.fetch`, `fs.push`.
//! - [`request_list`], [`request_fetch`], [`request_push`] : côté demandeur.

#![forbid(unsafe_code)]

use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, anyhow, bail};
use relais_proto::{
    DirectoryListing, FileEntry, TunnelOpen, TunnelReply, read_message, tunnel_kind, write_message,
};
use tokio::fs;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Taille des blocs copiés (et granularité de la progression).
const CHUNK: usize = 64 * 1024;

/// Dossier partagé par un appareil.
#[derive(Debug, Clone)]
pub struct FileArea {
    root: PathBuf,
}

impl FileArea {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        FileArea { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Chemin absolu d'un chemin relatif (« / » ou « \ » comme séparateurs).
    /// Refuse toute sortie du dossier partagé, y compris via un lien symbolique.
    pub fn resolve(&self, relative: &str) -> Result<PathBuf> {
        let mut path = self.root.clone();
        for part in relative.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => bail!("chemin interdit : {relative}"),
                p => {
                    if Path::new(p)
                        .components()
                        .any(|c| !matches!(c, Component::Normal(_)))
                    {
                        bail!("chemin interdit : {relative}");
                    }
                    path.push(p);
                }
            }
        }
        let root = self
            .root
            .canonicalize()
            .with_context(|| format!("dossier partagé introuvable : {}", self.root.display()))?;
        let real = path
            .canonicalize()
            .with_context(|| format!("introuvable : {relative}"))?;
        if !real.starts_with(&root) {
            bail!("chemin interdit : {relative}");
        }
        Ok(real)
    }

    /// Contenu d'un dossier : sous-dossiers d'abord, puis fichiers, par ordre alphabétique.
    /// Les éléments cachés (commençant par « . ») sont omis.
    pub async fn list(&self, relative: &str) -> Result<DirectoryListing> {
        let dir = self.resolve(relative)?;
        let mut read = fs::read_dir(&dir)
            .await
            .with_context(|| format!("lecture impossible : {relative}"))?;
        let mut entries = Vec::new();
        while let Some(entry) = read.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            entries.push(FileEntry {
                name,
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified_ms: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0),
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(DirectoryListing {
            path: normalize(relative),
            entries,
        })
    }
}

/// Chemin relatif normalisé (« a/b »).
pub fn normalize(relative: &str) -> String {
    relative
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Nom de fichier sûr (sans séparateur ni caractère de contrôle).
pub fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .chars()
        .take(200)
        .collect();
    if cleaned.is_empty() {
        "fichier".to_owned()
    } else {
        cleaned
    }
}

/// Chemin libre dans `dir` : « nom.ext », sinon « nom (2).ext », « nom (3).ext »…
pub async fn unique_destination(dir: &Path, name: &str) -> PathBuf {
    let name = sanitize_file_name(name);
    let candidate = dir.join(&name);
    if fs::try_exists(&candidate).await.ok() != Some(true) {
        return candidate;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    for n in 2.. {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if fs::try_exists(&candidate).await.ok() != Some(true) {
            return candidate;
        }
    }
    unreachable!()
}

/// Copie exactement `size` octets en signalant la progression.
async fn copy_exact<R, W>(
    reader: &mut R,
    writer: &mut W,
    size: u64,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<()>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    progress(0, size);
    while done < size {
        let want = CHUNK.min((size - done) as usize);
        let n = reader.read(&mut buf[..want]).await?;
        if n == 0 {
            bail!("transfert interrompu ({done} / {size} octets)");
        }
        writer.write_all(&buf[..n]).await?;
        done += n as u64;
        progress(done, size);
    }
    writer.flush().await?;
    Ok(())
}

async fn reply<W: AsyncWrite + Unpin + ?Sized>(send: &mut W, reply: TunnelReply) -> Result<()> {
    write_message(send, &reply).await?;
    Ok(())
}

/// Côté cible : traite un tunnel de fichiers déjà ouvert (le `TunnelOpen` a été lu).
///
/// - `shared` : dossier partagé (lecture) ; `None` refuse `fs.list` et `fs.fetch`.
/// - `inbox` : dossier où arrivent les fichiers envoyés (`fs.push`).
///
/// Renvoie le chemin du fichier reçu pour `fs.push`.
pub async fn serve_tunnel<R, W>(
    open: &TunnelOpen,
    shared: Option<&FileArea>,
    inbox: &Path,
    recv: &mut R,
    send: &mut W,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<Option<PathBuf>>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    match open.kind.as_str() {
        tunnel_kind::FS_LIST => {
            let result = match shared {
                Some(area) => area.list(&open.path).await,
                None => Err(anyhow!("cet appareil ne partage pas de fichiers")),
            };
            match result {
                Ok(listing) => {
                    reply(
                        send,
                        TunnelReply {
                            ok: true,
                            listing: Some(listing),
                            ..Default::default()
                        },
                    )
                    .await?
                }
                Err(e) => reply(send, TunnelReply::failure(format!("{e:#}"))).await?,
            }
            Ok(None)
        }
        tunnel_kind::FS_FETCH => {
            let opened = async {
                let area =
                    shared.ok_or_else(|| anyhow!("cet appareil ne partage pas de fichiers"))?;
                let path = area.resolve(&open.path)?;
                let meta = fs::metadata(&path).await?;
                if !meta.is_file() {
                    bail!("ce n'est pas un fichier : {}", open.path);
                }
                let file = fs::File::open(&path)
                    .await
                    .with_context(|| format!("lecture impossible : {}", open.path))?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                anyhow::Ok((file, meta.len(), name))
            }
            .await;
            match opened {
                Ok((mut file, size, name)) => {
                    reply(
                        send,
                        TunnelReply {
                            ok: true,
                            size,
                            name,
                            ..Default::default()
                        },
                    )
                    .await?;
                    copy_exact(&mut file, send, size, progress).await?;
                }
                Err(e) => reply(send, TunnelReply::failure(format!("{e:#}"))).await?,
            }
            Ok(None)
        }
        tunnel_kind::FS_PUSH => {
            fs::create_dir_all(inbox)
                .await
                .with_context(|| format!("création de {}", inbox.display()))?;
            let dest = unique_destination(inbox, &open.name).await;
            let partial = dest.with_extension(format!(
                "{}relais-part",
                dest.extension()
                    .map(|e| format!("{}.", e.to_string_lossy()))
                    .unwrap_or_default()
            ));
            let received = async {
                let mut file = fs::File::create(&partial).await?;
                copy_exact(recv, &mut file, open.size, progress).await?;
                file.sync_all().await?;
                drop(file);
                fs::rename(&partial, &dest).await?;
                anyhow::Ok(())
            }
            .await;
            match received {
                Ok(()) => {
                    let name = dest
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    reply(
                        send,
                        TunnelReply {
                            ok: true,
                            name,
                            size: open.size,
                            ..Default::default()
                        },
                    )
                    .await?;
                    Ok(Some(dest))
                }
                Err(e) => {
                    let _ = fs::remove_file(&partial).await;
                    let _ = reply(send, TunnelReply::failure(format!("{e:#}"))).await;
                    Err(e)
                }
            }
        }
        other => {
            reply(
                send,
                TunnelReply::failure(format!("type de tunnel inconnu : {other}")),
            )
            .await?;
            Ok(None)
        }
    }
}

async fn read_reply<R: AsyncRead + Unpin + ?Sized>(recv: &mut R) -> Result<TunnelReply> {
    let reply: TunnelReply = read_message(recv)
        .await?
        .context("l'appareil distant a fermé le tunnel")?;
    if !reply.ok {
        bail!("{}", reply.error);
    }
    Ok(reply)
}

/// Côté demandeur : liste un dossier (le `TunnelOpen` a déjà été envoyé).
pub async fn request_list<R: AsyncRead + Unpin + ?Sized>(recv: &mut R) -> Result<DirectoryListing> {
    Ok(read_reply(recv).await?.listing.unwrap_or_default())
}

/// Côté demandeur : reçoit un fichier dans `dest_dir` (nom libre choisi automatiquement).
pub async fn request_fetch<R: AsyncRead + Unpin + ?Sized>(
    recv: &mut R,
    dest_dir: &Path,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<PathBuf> {
    let reply = read_reply(recv).await?;
    fs::create_dir_all(dest_dir)
        .await
        .with_context(|| format!("création de {}", dest_dir.display()))?;
    let dest = unique_destination(dest_dir, &reply.name).await;
    let partial = dest.with_file_name(format!(
        "{}.relais-part",
        dest.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = async {
        let mut file = fs::File::create(&partial).await?;
        copy_exact(recv, &mut file, reply.size, progress).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(&partial, &dest).await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        let _ = fs::remove_file(&partial).await;
        return Err(e);
    }
    Ok(dest)
}

/// Côté demandeur : envoie le contenu d'un fichier après le `TunnelOpen` (déjà
/// envoyé avec son nom et sa taille) et attend la confirmation. Renvoie le nom
/// sous lequel la cible l'a enregistré.
pub async fn request_push<R, W>(
    send: &mut W,
    recv: &mut R,
    file: &Path,
    size: u64,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<String>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut input = fs::File::open(file)
        .await
        .with_context(|| format!("lecture de {}", file.display()))?;
    copy_exact(&mut input, send, size, progress).await?;
    Ok(read_reply(recv).await?.name)
}

/// Prépare le `TunnelOpen` d'un envoi de fichier : nom et taille lus sur le disque.
pub async fn push_open(target: &str, tunnel_id: &str, file: &Path) -> Result<TunnelOpen> {
    let meta = fs::metadata(file)
        .await
        .with_context(|| format!("fichier introuvable : {}", file.display()))?;
    if !meta.is_file() {
        bail!("ce n'est pas un fichier : {}", file.display());
    }
    Ok(TunnelOpen {
        tunnel_id: tunnel_id.to_owned(),
        target: target.to_owned(),
        kind: tunnel_kind::FS_PUSH.to_owned(),
        name: file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "fichier".to_owned()),
        size: meta.len(),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn open(kind: &str, path: &str) -> TunnelOpen {
        TunnelOpen {
            kind: kind.into(),
            path: path.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn resolve_stays_inside_the_area() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Photos")).unwrap();
        let area = FileArea::new(dir.path());
        assert!(area.resolve("Photos").unwrap().ends_with("Photos"));
        assert!(area.resolve("").is_ok());
        assert!(area.resolve("../etc").is_err());
        assert!(area.resolve("Photos/../../etc").is_err());
        assert!(
            area.resolve("/etc/passwd").is_err()
                || area
                    .resolve("/etc/passwd")
                    .unwrap()
                    .starts_with(dir.path().canonicalize().unwrap())
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", dir.path().join("fuite")).unwrap();
            assert!(area.resolve("fuite").is_err());
        }
    }

    #[tokio::test]
    async fn listing_sorts_and_hides() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("b-dossier")).unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        std::fs::write(dir.path().join(".cache"), b"x").unwrap();
        let listing = FileArea::new(dir.path()).list("").await.unwrap();
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["b-dossier", "a.txt"]);
        assert_eq!(listing.entries[1].size, 1);
    }

    #[tokio::test]
    async fn names_are_sanitized_and_unique() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(sanitize_file_name(".."), "fichier");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("photo.jpg"), b"x").unwrap();
        std::fs::write(dir.path().join("photo (2).jpg"), b"x").unwrap();
        assert!(
            unique_destination(dir.path(), "photo.jpg")
                .await
                .ends_with("photo (3).jpg")
        );
    }

    #[tokio::test]
    async fn fetch_and_push_over_a_stream() {
        let shared = tempfile::tempdir().unwrap();
        let inbox = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::create_dir(shared.path().join("DCIM")).unwrap();
        std::fs::write(shared.path().join("DCIM/photo.jpg"), &content).unwrap();
        let area = FileArea::new(shared.path());

        // fs.fetch : la cible écrit la réponse puis les octets.
        let (mut a, mut b) = duplex(1 << 16);
        let area2 = area.clone();
        let inbox_path = inbox.path().to_path_buf();
        let server = tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(&mut b);
            serve_tunnel(
                &open(tunnel_kind::FS_FETCH, "DCIM/photo.jpg"),
                Some(&area2),
                &inbox_path,
                &mut r,
                &mut w,
                &mut |_, _| {},
            )
            .await
            .unwrap();
        });
        let mut last = (0, 0);
        let path = request_fetch(&mut a, downloads.path(), &mut |d, t| last = (d, t))
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), content);
        assert_eq!(last, (content.len() as u64, content.len() as u64));

        // fs.push : le demandeur envoie les octets puis lit la réponse.
        let (mut a, mut b) = duplex(1 << 16);
        let push = push_open("cible", "t1", &path).await.unwrap();
        let inbox_path = inbox.path().to_path_buf();
        let push2 = push.clone();
        let server = tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(&mut b);
            serve_tunnel(&push2, None, &inbox_path, &mut r, &mut w, &mut |_, _| {})
                .await
                .unwrap()
        });
        let (mut r, mut w) = tokio::io::split(&mut a);
        let saved = request_push(&mut w, &mut r, &path, push.size, &mut |_, _| {})
            .await
            .unwrap();
        let received = server.await.unwrap().unwrap();
        assert_eq!(saved, "photo.jpg");
        assert_eq!(std::fs::read(received).unwrap(), content);

        // fs.list sur un appareil qui ne partage rien : erreur explicite.
        let (mut a, mut b) = duplex(1 << 16);
        let inbox_path = inbox.path().to_path_buf();
        tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(&mut b);
            serve_tunnel(
                &open(tunnel_kind::FS_LIST, ""),
                None,
                &inbox_path,
                &mut r,
                &mut w,
                &mut |_, _| {},
            )
            .await
        });
        let err = request_list(&mut a).await.unwrap_err();
        assert!(err.to_string().contains("ne partage pas"));
    }
}
