//! Mises à jour de Relais.
//!
//! - [`Version`] : comparaison de versions `X.Y.Z` ;
//! - [`fetch_latest`] : dernière version publiée (API des releases GitHub) ;
//! - [`download_verified`] : téléchargement d'un fichier de la version,
//!   vérifié avec le fichier `SHA256SUMS` publié avec elle ;
//! - [`assets`] : noms des fichiers publiés pour chaque plateforme ;
//! - [`extract_from_tar_gz`] : extraction d'un binaire d'une archive.
//!
//! Les appels réseau sont bloquants : à lancer hors du fil de l'interface
//! (`tokio::task::spawn_blocking`).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Dernière version publiée du dépôt officiel.
pub const DEFAULT_API: &str =
    "https://api.github.com/repos/loicdelaunay/DevicesManagement/releases/latest";

/// Fichier des sommes de contrôle publié avec chaque version.
pub const CHECKSUMS: &str = "SHA256SUMS";

// ====================================================================== Versions

/// Version `majeure.mineure.correctif` (le suffixe éventuel, ex. `-beta.1`, est ignoré).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    /// Lit `1.2.3`, `v1.2.3` ou `1.2.3-beta.1`. `None` si illisible.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim().trim_start_matches('v');
        let core = text.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let version = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Compare deux versions écrites ; `None` si l'une est illisible ou absente.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(Version::parse(a)?.cmp(&Version::parse(b)?))
}

/// `candidate` est-elle strictement plus récente que `current` ?
pub fn is_newer(candidate: &str, current: &str) -> bool {
    compare(candidate, current) == Some(Ordering::Greater)
}

// ====================================================================== Releases

/// Fichier d'une version publiée.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// Version publiée.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Version, sans le « v » du tag.
    pub version: String,
    /// Page de la version (notes, téléchargements).
    pub page: String,
    pub assets: Vec<Asset>,
}

impl Release {
    /// Adresse des fichiers de la version, terminée par « / ».
    pub fn download_base(&self) -> String {
        self.assets
            .first()
            .and_then(|a| a.url.rsplit_once('/'))
            .map(|(base, _)| format!("{base}/"))
            .unwrap_or_default()
    }

    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Décode la réponse de l'API des releases GitHub.
pub fn parse_release(json: &str) -> Result<Release> {
    let raw: GithubRelease = serde_json::from_str(json).context("réponse de version illisible")?;
    if raw.draft || raw.prerelease {
        bail!("la dernière version est un brouillon ou une préversion");
    }
    let version = raw.tag_name.trim_start_matches('v').to_owned();
    if Version::parse(&version).is_none() {
        bail!("numéro de version illisible : {}", raw.tag_name);
    }
    Ok(Release {
        version,
        page: raw.html_url,
        assets: raw
            .assets
            .into_iter()
            .map(|a| Asset {
                name: a.name,
                url: a.browser_download_url,
                size: a.size,
            })
            .collect(),
    })
}

// `ring` comme pour QUIC (voir relais-net) : se compile partout sans outil externe.
#[allow(deprecated)]
fn agent(timeout: Duration) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .proxy(ureq::Proxy::try_from_env())
        .timeout_global(Some(timeout))
        .user_agent(concat!("relais-updater/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// Dernière version publiée (`api_url` : par défaut [`DEFAULT_API`]).
pub fn fetch_latest(api_url: &str) -> Result<Release> {
    let mut response = agent(Duration::from_secs(30))
        .get(api_url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("vérification des mises à jour ({api_url})"))?;
    let body = response
        .body_mut()
        .read_to_string()
        .context("réponse de version illisible")?;
    parse_release(&body)
}

// ====================================================================== Téléchargements

/// Télécharge `url` dans `dest` (fichier `.part`, renommé à la fin).
/// `progress(reçu, total)` ; `total` vaut 0 s'il est inconnu.
pub fn download(url: &str, dest: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    let response = agent(Duration::from_secs(30 * 60))
        .get(url)
        .call()
        .with_context(|| format!("téléchargement de {url}"))?;
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut reader = response.into_body().into_reader();
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = dest.with_extension("part");
    let mut file =
        File::create(&part).with_context(|| format!("création de {}", part.display()))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n])?;
        done += n as u64;
        progress(done, total);
    }
    file.sync_all()?;
    drop(file);
    fs::rename(&part, dest)?;
    Ok(())
}

/// Empreinte SHA-256 d'un fichier, en hexadécimal.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Lit un fichier `SHA256SUMS` (`empreinte  nom` par ligne).
pub fn parse_checksums(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (hash, name) = line.trim().split_once(char::is_whitespace)?;
            let name = name.trim().trim_start_matches('*');
            (hash.len() == 64 && !name.is_empty())
                .then(|| (name.to_owned(), hash.to_ascii_lowercase()))
        })
        .collect()
}

/// Télécharge le fichier `name` de la version (`base` : adresse terminée par « / »)
/// dans `dir` et vérifie son empreinte avec `SHA256SUMS`. Renvoie son chemin.
pub fn download_verified(
    base: &str,
    name: &str,
    dir: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf> {
    if base.is_empty() || name.contains('/') || name.contains('\\') || name.starts_with('.') {
        bail!("fichier de mise à jour invalide : {name}");
    }
    fs::create_dir_all(dir)?;
    let sums_path = dir.join(CHECKSUMS);
    download(&format!("{base}{CHECKSUMS}"), &sums_path, &mut |_, _| {})?;
    let sums = parse_checksums(&fs::read_to_string(&sums_path)?);
    let expected = sums
        .get(name)
        .ok_or_else(|| anyhow!("{name} absent de {CHECKSUMS}"))?
        .clone();
    let dest = dir.join(name);
    download(&format!("{base}{name}"), &dest, progress)?;
    let actual = sha256_file(&dest)?;
    if actual != expected {
        let _ = fs::remove_file(&dest);
        bail!("empreinte de {name} incorrecte : fichier corrompu ou modifié");
    }
    Ok(dest)
}

/// Extrait de l'archive `.tar.gz` le fichier nommé `file_name` (quel que soit
/// son dossier) vers `dest`.
pub fn extract_from_tar_gz(archive: &Path, file_name: &str, dest: &Path) -> Result<()> {
    let decoder = flate2::read::GzDecoder::new(File::open(archive)?);
    let mut tar = tar::Archive::new(decoder);
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.file_name().and_then(|n| n.to_str()) == Some(file_name)
            && entry.header().entry_type().is_file()
        {
            let mut out = File::create(dest)?;
            io::copy(&mut entry, &mut out)?;
            out.sync_all()?;
            return Ok(());
        }
    }
    bail!("{file_name} absent de {}", archive.display())
}

// ====================================================================== Fichiers publiés

/// Noms des fichiers publiés pour chaque plateforme (voir `.github/workflows/release.yml`).
pub mod assets {
    /// Architecture Linux au sens des archives (`x86_64`, `aarch64`).
    pub fn linux_arch() -> &'static str {
        if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            "x86_64"
        }
    }

    /// Architecture au sens Debian (`amd64`, `arm64`).
    pub fn deb_arch() -> &'static str {
        if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        }
    }

    pub fn server_tarball(version: &str) -> String {
        format!("relaisd-{version}-linux-{}.tar.gz", linux_arch())
    }

    pub fn server_deb(version: &str) -> String {
        format!("relais-server_{version}-1_{}.deb", deb_arch())
    }

    pub fn windows_setup(version: &str) -> String {
        format!("Relais-{version}-windows-x64-setup.exe")
    }

    pub fn macos_dmg(version: &str) -> String {
        format!("Relais-{version}-macos-universal.dmg")
    }

    pub fn linux_tarball(version: &str) -> String {
        format!("Relais-{version}-linux-{}.tar.gz", linux_arch())
    }

    pub fn linux_deb(version: &str) -> String {
        format!("Relais-{version}-linux-{}.deb", linux_arch())
    }

    pub fn android_apk(version: &str) -> String {
        format!("Relais-{version}-android.apk")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert_eq!(Version::parse("v0.2.0"), Some(Version(0, 2, 0)));
        assert_eq!(Version::parse("1.10.3-beta.1"), Some(Version(1, 10, 3)));
        assert_eq!(Version::parse("1.2"), None);
        assert_eq!(Version::parse("1.2.3.4"), None);
        assert_eq!(Version::parse(""), None);
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.0", "0.99.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("", "0.2.0"));
        assert_eq!(compare("0.3.0", "0.2.5"), Some(Ordering::Greater));
        assert_eq!(compare("?", "0.2.5"), None);
    }

    #[test]
    fn github_release_is_parsed() {
        let json = r#"{
            "tag_name": "v0.3.0", "html_url": "https://example.org/releases/tag/v0.3.0",
            "draft": false, "prerelease": false,
            "assets": [
                {"name": "SHA256SUMS", "size": 10,
                 "browser_download_url": "https://example.org/releases/download/v0.3.0/SHA256SUMS"},
                {"name": "Relais-0.3.0-android.apk", "size": 42,
                 "browser_download_url": "https://example.org/releases/download/v0.3.0/Relais-0.3.0-android.apk"}
            ]}"#;
        let release = parse_release(json).unwrap();
        assert_eq!(release.version, "0.3.0");
        assert_eq!(
            release.download_base(),
            "https://example.org/releases/download/v0.3.0/"
        );
        assert_eq!(
            release.asset(&assets::android_apk("0.3.0")).unwrap().size,
            42
        );
        assert!(
            parse_release(r#"{"tag_name":"v1.0.0","html_url":"x","prerelease":true}"#).is_err()
        );
        assert!(parse_release(r#"{"tag_name":"latest","html_url":"x"}"#).is_err());
    }

    #[test]
    fn checksums_are_parsed_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.bin");
        fs::write(&file, b"relais").unwrap();
        let hash = sha256_file(&file).unwrap();
        let sums = parse_checksums(&format!("{hash}  a.bin\n{hash} *b.bin\nligne invalide\n"));
        assert_eq!(sums.get("a.bin"), Some(&hash));
        assert_eq!(sums.get("b.bin"), Some(&hash));
        assert_eq!(sums.len(), 2);
    }

    #[test]
    fn binary_is_extracted_from_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("relaisd.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(
                File::create(&archive).unwrap(),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(gz);
            let data = b"#!binaire";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "relaisd-0.3.0-linux-x86_64/relaisd", &data[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let out = dir.path().join("relaisd");
        extract_from_tar_gz(&archive, "relaisd", &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"#!binaire");
        assert!(extract_from_tar_gz(&archive, "absent", &out).is_err());
    }
}
