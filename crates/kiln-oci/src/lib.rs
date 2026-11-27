//! Published components (C2, docs/design/components.md, section 8): what a
//! `uses:` reference names ([`reference`], [`version`]), the artifact format
//! ([`artifact`]), registries ([`registry`]) and Sigstore signatures
//! ([`signature`]).
//!
//! Used by the CLI (`kiln component publish`, `kiln components update`), the
//! server (resolving, verifying and caching) and the runner, so it is
//! Apache-2.0 and depends on no server crate.

pub mod artifact;
pub mod reference;
pub mod registry;
pub mod signature;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod version;

pub use artifact::{Artifact, ArtifactError};
pub use reference::{KILN_PREFIX, Prefixes, Ref, RefError};
pub use registry::{Auths, Registry, RegistryError};
pub use signature::{SignatureError, Signer, SigningKey, Trust, Verified};
pub use version::Range;
