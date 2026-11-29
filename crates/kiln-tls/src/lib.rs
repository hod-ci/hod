//! TLS for every HTTP client in Kiln (KIL-101): the CLI's and the runner's
//! calls to a Kiln server, the server's calls to forges and its git proxy,
//! registries (kiln-oci) and git over HTTPS (kiln-git).
//!
//! - **One crypto provider:** aws-lc-rs ([`provider`]). reqwest is built with
//!   `rustls-no-provider`, so a client made without a config would panic;
//!   make clients with [`http`] or [`blocking_http`] (clippy's
//!   `disallowed-methods` forbids `reqwest::Client::new` and `builder`
//!   elsewhere).
//! - **The system's roots,** as git, curl and gh trust, plus a CA of the
//!   user's (`--ca-cert`). A machine with no CA bundle at all (a static
//!   kiln-runner on a bare host) gets Mozilla's roots, built in, and a
//!   warning.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use rustls::RootCertStore;
use rustls::crypto::CryptoProvider;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;

/// TLS setup that failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The CA file can't be read or holds no usable certificate.
    #[error("{path}: {message}")]
    Ca {
        /// The file.
        path: String,
        /// What's wrong with it.
        message: String,
    },
    /// rustls refused the configuration.
    #[error("setting up TLS")]
    Config(#[from] rustls::Error),
    /// reqwest couldn't build the client.
    #[error("building the HTTP client")]
    Build(#[source] reqwest::Error),
}

/// The crypto provider of all of Kiln's TLS: aws-lc-rs, Kiln's one crypto
/// library (KIL-140).
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .clone()
}

/// Makes [`provider`] the process's default, for libraries that build
/// their own rustls clients (oci-client). Does nothing if one is set.
pub fn install_default() {
    let _ = CryptoProvider::install_default(Arc::unwrap_or_clone(provider()));
}

/// The roots to trust: the system's, loaded once, else Mozilla's.
fn roots() -> &'static RootCertStore {
    static ROOTS: OnceLock<RootCertStore> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        let (added, _) = roots.add_parsable_certificates(native.certs);
        if added == 0 {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            warn(
                "this machine has no CA certificates (install ca-certificates, or set SSL_CERT_FILE): \
                 trusting the Mozilla roots built into Kiln instead",
            );
        }
        roots
    })
}

/// A warning, in the server's log when it has one, else on stderr.
fn warn(message: &str) {
    if tracing::dispatcher::has_been_set() {
        tracing::warn!("{message}");
    } else {
        eprintln!("kiln: warning: {message}");
    }
}

/// The certificates in a PEM file.
pub fn read_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, Error> {
    let ca = |message: String| Error::Ca {
        path: path.display().to_string(),
        message,
    };
    let certs: Vec<_> = CertificateDer::pem_file_iter(path)
        .map_err(|e| ca(e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| ca(e.to_string()))?;
    if certs.is_empty() {
        return Err(ca("no PEM certificates in it".into()));
    }
    Ok(certs)
}

/// A client config trusting the system's roots, plus the certificates in
/// `extra_ca` if given.
pub fn client_config(extra_ca: Option<&Path>) -> Result<Arc<rustls::ClientConfig>, Error> {
    static PLAIN: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let Some(ca) = extra_ca else {
        if let Some(c) = PLAIN.get() {
            return Ok(c.clone());
        }
        let c = build(roots().clone())?;
        return Ok(PLAIN.get_or_init(|| c).clone());
    };
    let mut roots = roots().clone();
    for c in read_certs(ca)? {
        roots.add(c).map_err(|e| Error::Ca {
            path: ca.display().to_string(),
            message: e.to_string(),
        })?;
    }
    build(roots)
}

fn build(roots: RootCertStore) -> Result<Arc<rustls::ClientConfig>, Error> {
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The user agent of Kiln's requests.
const USER_AGENT: &str = concat!("kiln/", env!("CARGO_PKG_VERSION"));

/// An async client builder with `config`, or the system's roots when
/// `None`, and Kiln's user agent.
pub fn http(config: Option<Arc<rustls::ClientConfig>>) -> Result<reqwest::ClientBuilder, Error> {
    let config = match config {
        Some(c) => c,
        None => client_config(None)?,
    };
    #[allow(clippy::disallowed_methods)]
    let builder = reqwest::Client::builder();
    Ok(builder
        .tls_backend_preconfigured(Arc::unwrap_or_clone(config))
        .user_agent(USER_AGENT))
}

/// [`http`], blocking.
pub fn blocking_http(
    config: Option<Arc<rustls::ClientConfig>>,
) -> Result<reqwest::blocking::ClientBuilder, Error> {
    let config = match config {
        Some(c) => c,
        None => client_config(None)?,
    };
    #[allow(clippy::disallowed_methods)]
    let builder = reqwest::blocking::Client::builder();
    Ok(builder
        .tls_backend_preconfigured(Arc::unwrap_or_clone(config))
        .user_agent(USER_AGENT))
}

/// A client with the system's roots and nothing else set, where
/// `reqwest::Client::new()` would be used. Panics, as that does, if the
/// client can't be built.
pub fn client() -> reqwest::Client {
    http(None)
        .and_then(|b| b.build().map_err(Error::Build))
        .expect("building the HTTP client")
}

/// [`client`], blocking.
pub fn blocking_client() -> reqwest::blocking::Client {
    blocking_http(None)
        .and_then(|b| b.build().map_err(Error::Build))
        .expect("building the HTTP client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ca_file_without_certificates_is_refused() {
        let dir = std::env::temp_dir().join(format!("kiln-tls-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("empty.pem");
        std::fs::write(&f, "not a certificate\n").unwrap();
        let err = client_config(Some(&f)).unwrap_err().to_string();
        assert!(err.contains("no PEM certificates"), "{err}");
        assert!(client_config(Some(&dir.join("missing.pem"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn there_are_always_roots() {
        assert!(!roots().is_empty());
        let a = client_config(None).unwrap();
        let b = client_config(None).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "the plain config is built once");
    }

    #[test]
    fn clients_build() {
        http(None).unwrap().build().unwrap();
        blocking_http(None).unwrap().build().unwrap();
        client();
        blocking_client();
    }
}
