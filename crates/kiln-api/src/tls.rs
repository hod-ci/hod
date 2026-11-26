//! How `kiln` and `kiln-runner` reach a Kiln server (phase 7): over https,
//! trusting the system's roots and, with `--ca-cert`, a CA of the user's;
//! over plain http only to this machine, unless `--insecure-http` says
//! otherwise, so tokens never cross a network in the clear.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

/// A TLS setup error, as a message.
type Result<T> = std::result::Result<T, String>;

/// The TLS flags `kiln` and `kiln-runner` share.
#[derive(clap::Args, Clone, Debug, Default)]
pub struct TlsArgs {
    /// A CA certificate (PEM) to trust for the server, besides the system's
    #[arg(
        long,
        env = "KILN_CA_CERT",
        value_name = "FILE",
        global = true,
        help_heading = "Server options"
    )]
    pub ca_cert: Option<PathBuf>,
    /// Allow plain http to a server on another machine. Tokens then cross
    /// the network in the clear: only for networks you trust
    #[arg(
        long,
        env = "KILN_INSECURE_HTTP",
        // KILN_INSECURE_HTTP=1 or =yes is on, =0 or =no off.
        value_parser = clap::builder::FalseyValueParser::new(),
        global = true,
        help_heading = "Server options"
    )]
    pub insecure_http: bool,
}

impl TlsArgs {
    /// Checks that `url` may be used: https, or http to this machine or with
    /// `--insecure-http`.
    pub fn check_url(&self, url: &str) -> Result<()> {
        let parsed = url::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
        match parsed.scheme() {
            "https" => Ok(()),
            "http" if self.insecure_http || is_local(&parsed) => Ok(()),
            "http" => Err(format!(
                "{url}: plain http to another machine would send tokens in the clear; use https, or pass --insecure-http on a network you trust"
            )),
            s => Err(format!(
                "{url}: want an http:// or https:// URL, not {s}://"
            )),
        }
    }

    /// The rustls config for the server: the system's roots plus the CA.
    pub fn client_config(&self) -> Result<Arc<rustls::ClientConfig>> {
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for c in native.certs {
            let _ = roots.add(c);
        }
        if let Some(ca) = &self.ca_cert {
            for c in read_certs(ca)? {
                roots.add(c).map_err(|e| format!("{}: {e}", ca.display()))?;
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Arc::new(config))
    }
}

/// The certificates in a PEM file.
fn read_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let certs: Vec<_> = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no PEM certificates in it", path.display()));
    }
    Ok(certs)
}

/// Whether the URL's host is this machine.
fn is_local(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_only_to_this_machine() {
        let strict = TlsArgs::default();
        for ok in [
            "https://ci.example.com",
            "http://localhost:8080",
            "http://127.0.0.1:1",
            "http://[::1]:2",
        ] {
            assert!(strict.check_url(ok).is_ok(), "{ok}");
        }
        for bad in ["http://ci.example.com", "http://10.0.0.5:8080", "ftp://x"] {
            assert!(strict.check_url(bad).is_err(), "{bad}");
        }
        let loose = TlsArgs {
            insecure_http: true,
            ..Default::default()
        };
        assert!(loose.check_url("http://10.0.0.5:8080").is_ok());
        assert!(loose.check_url("ftp://x").is_err());
    }
}
