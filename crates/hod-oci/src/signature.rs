//! Sigstore signatures on components (design/components.md, section 8).
//!
//! A signature is a v0.3 bundle holding a DSSE envelope whose in-toto
//! statement names the component's manifest digest, as `cosign sign` v3
//! writes it, stored as a referrer of the manifest.
//!
//! - **Keyless** bundles (Fulcio certificates, from GitHub's or GitLab's CI
//!   through cosign) are verified by `sigstore-verify` against the public
//!   trusted root, with the Rekor log entry. The signer is then matched by
//!   Hod: the issuer exactly, the certificate's identity with an anchored
//!   glob, never a regex (Tekton's CVE-2026-25542).
//! - **Key** bundles are what `hod component publish --key` writes: P-256,
//!   with no log entry. `sigstore-verify` refuses a bundle with no signing
//!   time evidence, so Hod checks these itself. A key bundle that has a log
//!   entry (cosign's default) goes through `sigstore-verify` too, for its
//!   time.
//!
//! The time a signature carries (Rekor's integrated time, or an RFC 3161
//! timestamp) is what the cooldown counts from; a key bundle without one has
//! no time, and the caller counts from when it first saw the digest.

use std::fmt;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{self as sig, EcdsaKeyPair, KeyPair, UnparsedPublicKey};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use sigstore_verify::trust_root::{SIGSTORE_PRODUCTION_TRUSTED_ROOT, TrustedRoot};
use sigstore_verify::types::{ArtifactDigest, Bundle, DerPublicKey, Sha256Hash};
use sigstore_verify::{PublicKeyVerificationPolicy, VerificationPolicy, Verifier};

/// The in-toto predicate type cosign v3 signs images with.
pub const PREDICATE_TYPE: &str = "https://sigstore.dev/cosign/sign/v1";
const STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";
const PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";
/// Media type of a Sigstore bundle, as cosign v3 stores it.
pub const BUNDLE_TYPE: &str = "application/vnd.dev.sigstore.bundle.v0.3+json";

/// The Hod project's public key, which signs the first-party `hod/`
/// components. A placeholder whose private half was thrown away, until the
/// release key is made (C2, commit D); tests sign with keys of their own and
/// pass them as signers.
pub const HOD_PROJECT_KEY: &str = "-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAED2xP5rwxNR8ENotlWLdwh9ooEYjb
w5TrYgUwoDS+qUBT3nXq7GVrpdl1MLcaW3UiWjc9GKLcPVxdhKLNLy1OMg==
-----END PUBLIC KEY-----
";

/// A P-256 private key for signing.
pub struct SigningKey {
    pair: EcdsaKeyPair,
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey")
    }
}

impl SigningKey {
    /// Reads a PEM `PRIVATE KEY` (PKCS#8) or `EC PRIVATE KEY` (SEC 1), as
    /// `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256`
    /// writes. Cosign's encrypted keys aren't read.
    pub fn from_pem(pem: &str) -> Result<SigningKey, SignatureError> {
        let alg = &sig::ECDSA_P256_SHA256_ASN1_SIGNING;
        let pair = if let Some(der) = pem_block(pem, "PRIVATE KEY") {
            EcdsaKeyPair::from_pkcs8(alg, &der)
        } else if let Some(der) = pem_block(pem, "EC PRIVATE KEY") {
            EcdsaKeyPair::from_private_key_der(alg, &der)
        } else {
            return Err(SignatureError::KeyFormat);
        };
        Ok(SigningKey {
            pair: pair.map_err(|_| SignatureError::KeyFormat)?,
        })
    }

    /// A new random key, as PKCS#8 PEM.
    pub fn generate() -> Result<String, SignatureError> {
        let pair = EcdsaKeyPair::generate(&sig::ECDSA_P256_SHA256_ASN1_SIGNING)
            .map_err(|_| SignatureError::Crypto)?;
        let der = pair.to_pkcs8v1().map_err(|_| SignatureError::Crypto)?;
        Ok(pem("PRIVATE KEY", der.as_ref()))
    }

    /// The public half, as `PUBLIC KEY` PEM.
    pub fn public_pem(&self) -> Result<String, SignatureError> {
        let der = self
            .pair
            .public_key()
            .as_der()
            .map_err(|_| SignatureError::Crypto)?;
        Ok(pem("PUBLIC KEY", der.as_ref()))
    }

    /// A bundle signing `manifest_digest` (`sha256:<hex>`) of `repository`.
    pub fn sign(&self, repository: &str, manifest_digest: &str) -> Result<Vec<u8>, SignatureError> {
        let hex = sha256_hex(manifest_digest)?;
        let statement = Statement {
            kind: STATEMENT_TYPE.to_owned(),
            subject: vec![Subject {
                name: repository.to_owned(),
                digest: Digests {
                    sha256: hex.to_owned(),
                },
            }],
            predicate_type: PREDICATE_TYPE.to_owned(),
            predicate: serde_json::Value::Object(Default::default()),
        };
        let payload = serde_json::to_vec(&statement).map_err(SignatureError::Json)?;
        let signature = self
            .pair
            .sign(&SystemRandom::new(), &pae(PAYLOAD_TYPE, &payload))
            .map_err(|_| SignatureError::Crypto)?;
        let public = self
            .pair
            .public_key()
            .as_der()
            .map_err(|_| SignatureError::Crypto)?;
        let bundle = KeyBundle {
            media_type: BUNDLE_TYPE.to_owned(),
            verification_material: Material {
                public_key: Some(Hint {
                    hint: hex::encode(sha2::Sha256::digest(public.as_ref())),
                }),
                tlog_entries: Vec::new(),
            },
            dsse_envelope: Envelope {
                payload: B64.encode(&payload),
                payload_type: PAYLOAD_TYPE.to_owned(),
                signatures: vec![EnvelopeSignature {
                    sig: B64.encode(signature.as_ref()),
                    keyid: String::new(),
                }],
            },
        };
        serde_json::to_vec(&bundle).map_err(SignatureError::Json)
    }
}

/// Who may sign a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signer {
    /// A P-256 public key, by name (`hod`, or one the org lists).
    Key {
        /// What the lock and messages call it.
        name: String,
        /// SubjectPublicKeyInfo, DER.
        public: Vec<u8>,
    },
    /// A Fulcio certificate from `issuer` whose identity (SAN) matches the
    /// glob `identity`: `*` stays within a `/`-separated segment, `**`
    /// crosses them, and the whole identity must match.
    Keyless {
        /// The OIDC issuer, exactly.
        issuer: String,
        /// The identity glob.
        identity: String,
    },
}

impl Signer {
    /// A key signer from a `PUBLIC KEY` PEM.
    pub fn key(name: &str, pem: &str) -> Result<Signer, SignatureError> {
        let public = pem_block(pem, "PUBLIC KEY").ok_or(SignatureError::KeyFormat)?;
        // Check it parses as a P-256 key now, not at the first verify.
        UnparsedPublicKey::new(&sig::ECDSA_P256_SHA256_ASN1, &public)
            .parse()
            .map_err(|_| SignatureError::KeyFormat)?;
        Ok(Signer::Key {
            name: name.to_owned(),
            public,
        })
    }

    /// The Hod project key, the signer of `hod/` components.
    pub fn hod() -> Signer {
        Signer::key("hod", HOD_PROJECT_KEY).unwrap_or(Signer::Key {
            name: "hod".to_owned(),
            public: Vec::new(),
        })
    }

    /// A keyless signer; checks the identity is a valid glob.
    pub fn keyless(issuer: &str, identity: &str) -> Result<Signer, SignatureError> {
        glob(identity)?;
        Ok(Signer::Keyless {
            issuer: issuer.to_owned(),
            identity: identity.to_owned(),
        })
    }
}

impl fmt::Display for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Signer::Key { name, .. } => write!(f, "key {name}"),
            Signer::Keyless { issuer, identity } => write!(f, "{identity} from {issuer}"),
        }
    }
}

fn glob(identity: &str) -> Result<globset::GlobMatcher, SignatureError> {
    globset::GlobBuilder::new(identity)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| SignatureError::Glob(identity.to_owned(), e))
}

/// A verified signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// Who signed it: `key:<name>`, or `keyless:<issuer>:<identity>` with
    /// the certificate's actual identity.
    pub signer: String,
    /// The signing time, from the transparency log or a timestamp
    /// authority, if the bundle proved one.
    pub signed_at: Option<jiff::Timestamp>,
}

/// The Sigstore trusted root, for keyless signatures and log entries.
pub struct Trust {
    verifier: Verifier,
}

impl fmt::Debug for Trust {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Trust")
    }
}

impl Trust {
    /// The public-good instance's root, as built into sigstore-rust.
    pub fn production() -> Result<Trust, SignatureError> {
        Trust::from_json(SIGSTORE_PRODUCTION_TRUSTED_ROOT)
    }

    /// A `trusted_root.json`.
    pub fn from_json(json: &str) -> Result<Trust, SignatureError> {
        let root =
            TrustedRoot::from_json(json).map_err(|e| SignatureError::TrustRoot(Box::new(e)))?;
        let verifier = Verifier::new(&root).map_err(|e| SignatureError::TrustRoot(Box::new(e)))?;
        Ok(Trust { verifier })
    }

    /// Verifies `bundle` as a signature of `manifest_digest` by one of
    /// `signers`.
    pub fn verify(
        &self,
        bundle: &[u8],
        manifest_digest: &str,
        signers: &[Signer],
    ) -> Result<Verified, SignatureError> {
        let hex = sha256_hex(manifest_digest)?;
        let shape: KeyBundle = serde_json::from_slice(bundle).map_err(SignatureError::Json)?;
        if shape.media_type != BUNDLE_TYPE {
            return Err(SignatureError::Bundle("not a v0.3 bundle"));
        }
        check_statement(&shape.dsse_envelope, hex)?;
        self.signed_by(bundle, &shape, hex, signers)
    }

    /// Which of `signers` signed `bundle`; the statement is already checked.
    fn signed_by(
        &self,
        bundle: &[u8],
        shape: &KeyBundle,
        hex: &str,
        signers: &[Signer],
    ) -> Result<Verified, SignatureError> {
        let keyless = shape.verification_material.public_key.is_none();
        let mut last = SignatureError::NoSigner;
        for signer in signers {
            let outcome = match signer {
                Signer::Key { name, public } if !keyless => {
                    if shape.verification_material.tlog_entries.is_empty() {
                        verify_dsse(&shape.dsse_envelope, public).map(|()| Verified {
                            signer: format!("key:{name}"),
                            signed_at: None,
                        })
                    } else {
                        self.with_log(
                            bundle,
                            hex,
                            &PublicKeyVerificationPolicy::new(DerPublicKey::new(public.clone())),
                        )
                        .map(|r| Verified {
                            signer: format!("key:{name}"),
                            signed_at: time(&r),
                        })
                    }
                }
                Signer::Keyless { issuer, identity } if keyless => self
                    .with_log(bundle, hex, &VerificationPolicy::any_identity())
                    .and_then(|r| {
                        let id = r
                            .identity()
                            .map(|i| i.as_str().to_owned())
                            .unwrap_or_default();
                        let matched = r.certificate_verified()
                            && r.issuer() == Some(issuer.as_str())
                            && glob(identity)?.is_match(&id);
                        if !matched {
                            return Err(SignatureError::Identity(
                                id,
                                r.issuer().unwrap_or_default().to_owned(),
                            ));
                        }
                        Ok(Verified {
                            signer: format!("keyless:{issuer}:{id}"),
                            signed_at: time(&r),
                        })
                    }),
                _ => continue,
            };
            match outcome {
                Ok(v) => return Ok(v),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn with_log(
        &self,
        bundle: &[u8],
        hex: &str,
        policy: &(impl sigstore_verify::Policy + ?Sized),
    ) -> Result<sigstore_verify::VerificationResult, SignatureError> {
        let json = std::str::from_utf8(bundle).map_err(|_| SignatureError::Bundle("not UTF-8"))?;
        let parsed = Bundle::from_json(json).map_err(|e| SignatureError::Sigstore(Box::new(e)))?;
        let hash = Sha256Hash::from_hex(hex).map_err(|e| SignatureError::Sigstore(Box::new(e)))?;
        self.verifier
            .verify(ArtifactDigest::sha256(hash), &parsed, policy)
            .map_err(|e| SignatureError::Sigstore(Box::new(e)))
    }
}

/// The earliest proved signing time.
fn time(r: &sigstore_verify::VerificationResult) -> Option<jiff::Timestamp> {
    r.integrated_time()
        .into_iter()
        .chain(r.verified_timestamps().iter().copied())
        .min()
}

/// The statement must be cosign's signature of exactly this digest.
fn check_statement(env: &Envelope, hex: &str) -> Result<(), SignatureError> {
    if env.payload_type != PAYLOAD_TYPE {
        return Err(SignatureError::Bundle("not an in-toto statement"));
    }
    let payload = B64
        .decode(&env.payload)
        .map_err(|_| SignatureError::Bundle("payload isn't base64"))?;
    let s: Statement = serde_json::from_slice(&payload).map_err(SignatureError::Json)?;
    if s.kind != STATEMENT_TYPE || s.predicate_type != PREDICATE_TYPE {
        return Err(SignatureError::Bundle(
            "not a signature statement (predicate https://sigstore.dev/cosign/sign/v1)",
        ));
    }
    if !s.subject.iter().any(|x| x.digest.sha256 == hex) {
        return Err(SignatureError::Subject);
    }
    Ok(())
}

fn verify_dsse(env: &Envelope, public: &[u8]) -> Result<(), SignatureError> {
    let [one] = env.signatures.as_slice() else {
        return Err(SignatureError::Bundle("a key bundle has one signature"));
    };
    let payload = B64
        .decode(&env.payload)
        .map_err(|_| SignatureError::Bundle("payload isn't base64"))?;
    let signature = B64
        .decode(&one.sig)
        .map_err(|_| SignatureError::Bundle("signature isn't base64"))?;
    UnparsedPublicKey::new(&sig::ECDSA_P256_SHA256_ASN1, public)
        .verify(&pae(&env.payload_type, &payload), &signature)
        .map_err(|_| SignatureError::Invalid)
}

/// DSSE's pre-authentication encoding.
fn pae(payload_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "DSSEv1 {} {} {} ",
        payload_type.len(),
        payload_type,
        payload.len()
    )
    .into_bytes();
    out.extend_from_slice(payload);
    out
}

fn sha256_hex(digest: &str) -> Result<&str, SignatureError> {
    digest
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(SignatureError::Digest(digest.to_owned()))
}

fn pem_block(pem: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin)? + begin.len();
    let stop = start + pem[start..].find(&end)?;
    let body: String = pem[start..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    B64.decode(body).ok()
}

fn pem(label: &str, der: &[u8]) -> String {
    let b = B64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyBundle {
    media_type: String,
    verification_material: Material,
    dsse_envelope: Envelope,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Material {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    public_key: Option<Hint>,
    #[serde(default)]
    tlog_entries: Vec<serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
struct Hint {
    #[serde(default)]
    hint: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    payload: String,
    payload_type: String,
    signatures: Vec<EnvelopeSignature>,
}

#[derive(Serialize, Deserialize)]
struct EnvelopeSignature {
    sig: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    keyid: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Statement {
    #[serde(rename = "_type")]
    kind: String,
    subject: Vec<Subject>,
    predicate_type: String,
    #[serde(default)]
    predicate: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
struct Subject {
    #[serde(default)]
    name: String,
    digest: Digests,
}

#[derive(Serialize, Deserialize)]
struct Digests {
    #[serde(default)]
    sha256: String,
}

/// A signature that can't be made or isn't accepted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SignatureError {
    /// The key isn't a P-256 key in PEM.
    #[error("the key isn't a P-256 key in PEM (PRIVATE KEY, EC PRIVATE KEY or PUBLIC KEY)")]
    KeyFormat,
    /// The crypto library failed.
    #[error("signing failed")]
    Crypto,
    /// Reading or writing JSON.
    #[error("reading the bundle")]
    Json(#[source] serde_json::Error),
    /// A bundle that isn't the shape Hod accepts.
    #[error("the bundle is unusable: {0}")]
    Bundle(&'static str),
    /// The statement names another digest.
    #[error("the signature is for another digest")]
    Subject,
    /// The key's signature doesn't verify.
    #[error("the signature doesn't verify with the key")]
    Invalid,
    /// Sigstore's verification failed.
    #[error("Sigstore verification failed")]
    Sigstore(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The trusted root can't be used.
    #[error("reading the Sigstore trusted root")]
    TrustRoot(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A keyless signer no policy entry allows.
    #[error("signed by {0} from {1}, which isn't an allowed signer")]
    Identity(String, String),
    /// No signer of the right kind was given.
    #[error("no allowed signer for this kind of signature")]
    NoSigner,
    /// An identity glob that doesn't parse.
    #[error("identity pattern {0:?}")]
    Glob(String, #[source] globset::Error),
    /// Not a `sha256:` digest.
    #[error("{0:?} isn't a sha256 digest")]
    Digest(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "sha256:2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae";
    const OTHER: &str = "sha256:fcde2b2edba56bf408601fb721fe9b5c338d10ee429ea04fae5511b68fbf8fb9";

    fn key() -> SigningKey {
        SigningKey::from_pem(&SigningKey::generate().unwrap()).unwrap()
    }

    #[test]
    fn key_signatures_verify() {
        let k = key();
        let signer = Signer::key("test", &k.public_pem().unwrap()).unwrap();
        let bundle = k.sign("r.io/x", D).unwrap();
        let trust = Trust::production().unwrap();
        let v = trust
            .verify(&bundle, D, std::slice::from_ref(&signer))
            .unwrap();
        assert_eq!(v.signer, "key:test");
        assert_eq!(v.signed_at, None);
        // The bundle parses as a Sigstore bundle too (cosign can read it).
        Bundle::from_json(std::str::from_utf8(&bundle).unwrap()).unwrap();

        assert!(matches!(
            trust.verify(&bundle, OTHER, &[signer]),
            Err(SignatureError::Subject)
        ));
        let wrong = Signer::key("other", &key().public_pem().unwrap()).unwrap();
        assert!(matches!(
            trust.verify(&bundle, D, &[wrong]),
            Err(SignatureError::Invalid)
        ));
        let keyless = Signer::keyless("https://token.actions.githubusercontent.com", "**").unwrap();
        assert!(matches!(
            trust.verify(&bundle, D, &[keyless]),
            Err(SignatureError::NoSigner)
        ));
    }

    #[test]
    fn tampered_statements_are_refused() {
        let k = key();
        let signer = Signer::key("test", &k.public_pem().unwrap()).unwrap();
        let bundle = k.sign("r.io/x", D).unwrap();
        let mut b: KeyBundle = serde_json::from_slice(&bundle).unwrap();
        let mut s: Statement =
            serde_json::from_slice(&B64.decode(&b.dsse_envelope.payload).unwrap()).unwrap();
        s.subject[0].digest.sha256 = OTHER.trim_start_matches("sha256:").to_owned();
        b.dsse_envelope.payload = B64.encode(serde_json::to_vec(&s).unwrap());
        let tampered = serde_json::to_vec(&b).unwrap();
        let e = Trust::production()
            .unwrap()
            .verify(&tampered, OTHER, &[signer])
            .unwrap_err();
        assert!(matches!(e, SignatureError::Invalid), "{e}");
    }

    #[test]
    fn identity_globs_are_anchored() {
        let g =
            glob("https://github.com/acme/*/.github/workflows/release.yml@refs/tags/*").unwrap();
        assert!(g.is_match(
            "https://github.com/acme/tools/.github/workflows/release.yml@refs/tags/v1.2.0"
        ));
        assert!(!g.is_match(
            "https://github.com/acme/tools/x/.github/workflows/release.yml@refs/tags/v1"
        ));
        assert!(!g.is_match(
            "https://github.com/acme/tools/.github/workflows/release.yml@refs/tags/v1/evil"
        ));
        assert!(!g.is_match(
            "https://github.com/acme-evil/tools/.github/workflows/release.yml@refs/tags/v1"
        ));
        assert!(
            !g.is_match(
                "xhttps://github.com/acme/tools/.github/workflows/release.yml@refs/tags/v1"
            )
        );
        let deep = glob("https://gitlab.com/acme/**").unwrap();
        assert!(deep.is_match("https://gitlab.com/acme/a/b//.gitlab-ci.yml@refs/heads/main"));
    }

    /// A real keyless bundle from GitHub Actions, through the signer checks.
    #[test]
    fn keyless_signers_match_issuer_and_identity() {
        let bundle = include_bytes!("../testdata/keyless-github.sigstore.json");
        let shape: KeyBundle = serde_json::from_slice(bundle).unwrap();
        let hex = "54303491a8418fbed24344b513546182c29b43bf282ceb433af65e2299f9271f";
        let trust = Trust::production().unwrap();
        let gh = "https://token.actions.githubusercontent.com";
        let id = "https://github.com/prefix-dev/sigstore-example/.github/workflows/action.yaml@refs/heads/main";
        let v = trust
            .signed_by(
                bundle,
                &shape,
                hex,
                &[Signer::keyless(
                    gh,
                    "https://github.com/prefix-dev/*/.github/workflows/*@refs/heads/main",
                )
                .unwrap()],
            )
            .unwrap();
        assert_eq!(v.signer, format!("keyless:{gh}:{id}"));
        assert!(v.signed_at.is_some());

        for wrong in [
            Signer::keyless(
                gh,
                "https://github.com/other/*/.github/workflows/*@refs/heads/main",
            )
            .unwrap(),
            Signer::keyless("https://gitlab.com", "**").unwrap(),
            Signer::keyless(gh, "https://github.com/prefix-dev/*").unwrap(),
        ] {
            assert!(matches!(
                trust.signed_by(bundle, &shape, hex, &[wrong]),
                Err(SignatureError::Identity(..))
            ));
        }
        // The digest is part of what's verified.
        let other = "fcde2b2edba56bf408601fb721fe9b5c338d10ee429ea04fae5511b68fbf8fb9";
        assert!(
            trust
                .signed_by(bundle, &shape, other, &[Signer::keyless(gh, "**").unwrap()])
                .is_err()
        );
        // And its statement isn't a component signature.
        assert!(matches!(
            trust.verify(bundle, &format!("sha256:{hex}"), &[]),
            Err(SignatureError::Bundle(_))
        ));
    }

    #[test]
    fn the_project_key_parses() {
        assert!(matches!(Signer::hod(), Signer::Key { public, .. } if !public.is_empty()));
    }
}
