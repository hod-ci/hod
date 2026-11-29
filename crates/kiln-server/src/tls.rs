//! Built-in TLS (phase 7): with `KILN_TLS_CERT` and `KILN_TLS_KEY`, the
//! server serves https itself, with rustls and the ring provider (the one
//! reqwest and sqlx use), and reloads both files on SIGHUP, so a renewed
//! certificate needs no restart. Without them it serves plain http, for a
//! reverse proxy in front.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum_server::tls_rustls::RustlsConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// The certificate chain and key files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    /// The certificate chain (PEM), leaf first.
    pub cert: PathBuf,
    /// Its private key (PEM).
    pub key: PathBuf,
}

/// The rustls config for `files`.
pub fn server_config(files: &TlsFiles) -> Result<Arc<rustls::ServerConfig>, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&files.cert)
        .map_err(|e| err(&files.cert, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| err(&files.cert, e))?;
    if certs.is_empty() {
        return Err(format!(
            "{}: no PEM certificates in it",
            files.cert.display()
        ));
    }
    let key = PrivateKeyDer::from_pem_file(&files.key).map_err(|e| err(&files.key, e))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("{} and {}: {e}", files.cert.display(), files.key.display()))?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn err(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// The config axum-server serves with, and the task that reloads it from
/// `files` on SIGHUP, which runs for as long as the server does.
pub(crate) fn serving(
    files: &TlsFiles,
) -> Result<(RustlsConfig, impl Future<Output = ()> + Send + 'static), String> {
    let config = RustlsConfig::from_config(server_config(files)?);
    let reload = config.clone();
    let files = files.clone();
    let task = async move {
        let Ok(mut hup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        else {
            tracing::warn!("no SIGHUP handler: the TLS certificate can't be reloaded");
            // Not an error: the server serves on with this certificate.
            return std::future::pending().await;
        };
        while hup.recv().await.is_some() {
            match server_config(&files) {
                Ok(c) => {
                    reload.reload_from_config(c);
                    tracing::info!(cert = %files.cert.display(), "TLS certificate reloaded");
                }
                Err(e) => {
                    tracing::error!(error = %e, "reloading the TLS certificate; keeping the old one")
                }
            }
        }
        std::future::pending().await
    };
    Ok((config, task))
}
