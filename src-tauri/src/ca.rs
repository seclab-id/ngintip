//! Root CA + on-the-fly leaf certificates for TLS interception.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

use anyhow::{Context, Result};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use rustls::{
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use time::{Duration, OffsetDateTime};

/// The signing material, swapped as a unit when the CA is regenerated.
struct Root {
    cert: Certificate,
    key: KeyPair,
    /// PEM exactly as stored on disk (what the user installs in their trust store).
    pem: String,
    /// The same certificate in DER, which phones and Windows prefer.
    der: Vec<u8>,
}

/// Upper bound on forged leaf certs kept in memory. A long browsing session touches
/// hundreds to thousands of distinct hosts (every CDN/analytics/third-party domain), and
/// without a cap the cache grows for the whole session. 512 covers any realistic working
/// set; a re-visited evicted host just re-forges (cheap), so eviction is behaviour-safe.
const CERT_CACHE_MAX: usize = 512;

/// Host -> TLS config cache with a simple size bound (FIFO eviction of the oldest host).
#[derive(Default)]
struct CertCache {
    map: HashMap<String, Arc<ServerConfig>>,
    order: VecDeque<String>,
}

impl CertCache {
    fn get(&self, host: &str) -> Option<Arc<ServerConfig>> {
        self.map.get(host).cloned()
    }

    fn insert(&mut self, host: String, cfg: Arc<ServerConfig>) {
        // Only track order for genuinely new hosts; a concurrent re-forge of the same
        // host just overwrites the entry without adding a duplicate order record.
        if self.map.insert(host.clone(), cfg).is_none() {
            self.order.push_back(host);
            while self.order.len() > CERT_CACHE_MAX {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

pub struct CertAuthority {
    root: RwLock<Root>,
    /// Path to ca.pem (shown in Settings).
    pub path: PathBuf,
    key_path: PathBuf,
    cache: Mutex<CertCache>,
}

impl CertAuthority {
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        let cert_path = dir.join("ca.pem");
        let key_path = dir.join("ca.key");

        let (cert, key, pem) = if cert_path.exists() && key_path.exists() {
            let pem = fs::read_to_string(&cert_path)?;
            let key = KeyPair::from_pem(&fs::read_to_string(&key_path)?)
                .context("failed to parse ca.key")?;
            // Rebuild a signing handle for the stored CA (same key + subject).
            let cert = CertificateParams::from_ca_cert_pem(&pem)
                .context("failed to parse ca.pem")?
                .self_signed(&key)?;
            (cert, key, pem)
        } else {
            write_root(&cert_path, &key_path)?
        };

        Ok(Self {
            root: RwLock::new(Root {
                der: pem_to_der(&pem).context("ca.pem is not a PEM certificate")?,
                cert,
                key,
                pem,
            }),
            path: cert_path,
            key_path,
            cache: Mutex::new(CertCache::default()),
        })
    }

    /// PEM of the current root CA.
    pub fn pem(&self) -> String {
        self.root.read().unwrap().pem.clone()
    }

    /// DER of the current root CA.
    pub fn der(&self) -> Vec<u8> {
        self.root.read().unwrap().der.clone()
    }

    /// Throw away the current CA, generate a fresh one, persist it, and drop
    /// every cached leaf so new connections use the new root. Browsers must
    /// re-trust the new certificate.
    pub fn regenerate(&self) -> Result<()> {
        let (cert, key, pem) = write_root(&self.path, &self.key_path)?;
        let der = pem_to_der(&pem).context("generated ca.pem is not a PEM certificate")?;
        *self.root.write().unwrap() = Root { cert, key, pem, der };
        self.cache.lock().unwrap().clear();
        Ok(())
    }

    /// Forge a leaf certificate for `host`, signed by the current root, with the key it
    /// was issued for. Split out of [`Self::server_config`] so a test can look at the
    /// certificate bytes without reaching through rustls.
    fn forge_leaf(&self, host: &str) -> Result<(Certificate, KeyPair)> {
        let mut params = CertificateParams::new(vec![host.to_string()])?;
        params.distinguished_name.push(DnType::CommonName, host);
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        // Keep validity short: Apple platforms reject leaf certs valid > 825 days.
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::days(1);
        params.not_after = now + Duration::days(365);

        let key = KeyPair::generate()?;
        let leaf = {
            let root = self.root.read().unwrap();
            params.signed_by(&key, &root.cert, &root.key)?
        };
        Ok((leaf, key))
    }

    /// TLS server config presenting a leaf cert for `host`, signed by this CA.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>> {
        if let Some(cfg) = self.cache.lock().unwrap().get(host) {
            return Ok(cfg);
        }

        let (leaf, key) = self.forge_leaf(host)?;
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));

        let mut cfg = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key_der)?;
        // Browsers get HTTP/2 when they offer it; see proxy::mitm.
        cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

        let cfg = Arc::new(cfg);
        self.cache.lock().unwrap().insert(host.to_string(), cfg.clone());
        Ok(cfg)
    }
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    Ok(STANDARD.decode(body.trim())?)
}

/// Generate a fresh root CA and write it to disk. The key file is private (0600 on Unix)
/// before any of the key is in it; see `create_private`.
fn write_root(cert_path: &Path, key_path: &Path) -> Result<(Certificate, KeyPair, String)> {
    use std::io::Write;
    let (cert, key) = generate_root()?;
    let pem = cert.pem();
    // The certificate is the half meant to be copied around and installed in trust
    // stores, so it is written the ordinary way.
    fs::write(cert_path, &pem)?;
    let mut f = create_private(key_path)?;
    f.write_all(key.serialize_pem().as_bytes())?;
    f.sync_all()?;
    Ok((cert, key, pem))
}

/// Create (or truncate) a file only this user can read, with the mode in place BEFORE a
/// byte of the secret is written into it.
///
/// `fs::write` followed by `set_permissions` is the obvious way and it is wrong: between
/// the two calls the root CA key sits at whatever the umask allows, usually 0644. That key
/// is the one secret in this app that must never leak, because anyone holding it can mint
/// certificates this machine trusts. The window needs a local process watching for it,
/// which is why this was cheap rather than urgent, but there is no reason to leave it open.
///
/// Both halves are load bearing. `mode` applies only when the file is CREATED, which
/// covers a first run; `set_permissions` on the open handle covers regeneration over a key
/// file that already exists with a wider mode, and it runs before the write for the same
/// reason the mode does.
#[cfg(unix)]
fn create_private(path: &Path) -> Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

/// Windows has no mode bits, and an explicit ACL needs a dependency this app does not
/// carry. The key lives in the per-user application data directory, which inherits an ACL
/// granting that user and administrators and nobody else, so it is not readable by every
/// account on the machine the way an unguarded 0644 is on Unix. Written down here rather
/// than left to be assumed from the `#[cfg(unix)]` above it.
#[cfg(not(unix))]
fn create_private(path: &Path) -> Result<fs::File> {
    Ok(fs::File::create(path)?)
}

fn generate_root() -> Result<(Certificate, KeyPair)> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, format!("{} Proxy CA", crate::brand::NAME));
    params
        .distinguished_name
        .push(DnType::OrganizationName, crate::brand::NAME);
    // Who issued this root, so a trusted CA in someone's store is traceable to its
    // origin. Organisation only: see `brand::ORG_DOMAIN` for why nothing personal goes in.
    params
        .distinguished_name
        .push(DnType::OrganizationalUnitName, crate::brand::ORG_DOMAIN);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(365 * 10);

    let key = KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    Ok((cert, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloaded_ca_keeps_the_certificate_on_disk() {
        let dir = std::env::temp_dir().join(format!("intip-ca-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let first = CertAuthority::load_or_create(&dir).unwrap();
        let again = CertAuthority::load_or_create(&dir).unwrap();
        assert_eq!(first.pem(), again.pem());
        assert_eq!(first.der(), again.der());
        assert_eq!(first.der()[0], 0x30, "DER starts with a SEQUENCE");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The key file must be unreadable by other accounts from the moment it exists, not
    /// from the moment the write finishes. Nothing is written through the handle here:
    /// what is asserted is the state of the file before the secret would land in it.
    /// Fails with a plain `File::create`, which under the usual 022 umask gives 0644.
    #[cfg(unix)]
    #[test]
    fn the_ca_key_file_is_private_before_anything_is_written_into_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("intip-ca-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ca.key");
        let f = create_private(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the key must not be readable by anyone else, even empty");
        drop(f);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Regeneration writes over a key file that is already there, and `mode` on the open
    /// options applies only at creation, so a file left wide by an older build (or a
    /// stray umask) would keep its mode. It is tightened and emptied first.
    #[cfg(unix)]
    #[test]
    fn an_existing_wide_open_key_file_is_tightened_before_the_new_key_lands() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("intip-ca-tighten-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ca.key");
        fs::write(&path, b"a key written by an older build").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let f = create_private(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&path).unwrap().len(), 0, "the old key is gone before the new one is written");
        drop(f);
        let _ = fs::remove_dir_all(&dir);
    }

    /// And the whole way through: a CA generated the ordinary way leaves its key private.
    #[cfg(unix)]
    #[test]
    fn a_generated_ca_leaves_its_key_unreadable_by_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("intip-ca-perm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ca = CertAuthority::load_or_create(&dir).unwrap();
        let mode = fs::metadata(dir.join("ca.key")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "ca.key");
        // The certificate is the half meant to be installed, and stays readable.
        assert!(fs::metadata(dir.join("ca.pem")).unwrap().permissions().mode() & 0o044 != 0);
        // Regenerating goes through the same path and must not widen it.
        ca.regenerate().unwrap();
        assert_eq!(fs::metadata(dir.join("ca.key")).unwrap().permissions().mode() & 0o777, 0o600, "after regenerate");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_ca_embeds_the_origin_identifier() {
        let dir = std::env::temp_dir().join(format!("intip-ca-dev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // The subject OU carries the organisation, which appears verbatim in the DER.
        let der = CertAuthority::load_or_create(&dir).unwrap().der().to_vec();
        let needle = crate::brand::ORG_DOMAIN.as_bytes();
        assert!(
            der.windows(needle.len()).any(|w| w == needle),
            "CA subject should carry {}",
            crate::brand::ORG_DOMAIN
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A forged leaf is signed with params rebuilt from `ca.pem` by `from_ca_cert_pem`,
    /// so its issuer DN comes out of that round trip. Anything lost there would stop the
    /// issuer matching the root's subject, and every chain would fail to verify.
    #[test]
    fn a_reloaded_ca_issues_leaves_under_the_same_subject() {
        let dir = std::env::temp_dir().join(format!("intip-ca-dn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Generate, then load again: the second instance goes through
        // `from_ca_cert_pem`, which is where an unrecognised attribute would be lost.
        let _ = CertAuthority::load_or_create(&dir).unwrap();
        let reloaded = CertAuthority::load_or_create(&dir).unwrap();
        let (leaf, _) = reloaded.forge_leaf("example.com").unwrap();
        let leaf_der = leaf.der().to_vec();

        // The leaf's issuer is a copy of the root's subject, so each attribute of it has
        // to be in here verbatim.
        for id in [crate::brand::NAME, crate::brand::ORG_DOMAIN] {
            let needle = id.as_bytes();
            assert!(
                leaf_der.windows(needle.len()).any(|w| w == needle),
                "leaf issuer should still carry {id} after a reload"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regenerate_replaces_and_persists_the_ca() {
        let dir = std::env::temp_dir().join(format!("intip-ca-regen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let ca = CertAuthority::load_or_create(&dir).unwrap();
        let old = ca.pem();
        // Warm the leaf cache so we can prove it is cleared.
        ca.server_config("example.com").unwrap();
        ca.regenerate().unwrap();
        let new = ca.pem();
        assert_ne!(old, new, "a fresh CA was generated");
        // Persisted: reloading from disk gives the new CA, not the old one.
        assert_eq!(CertAuthority::load_or_create(&dir).unwrap().pem(), new);
        // Still able to sign after regeneration.
        ca.server_config("example.com").unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
