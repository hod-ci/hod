`keyless-github.sigstore.json` is `test_data/bundles/conda-attestation.sigstore.json`
from [sigstore-rust](https://github.com/sigstore/sigstore-rust) 0.17.0
(Apache-2.0): a real keyless bundle signed from GitHub Actions
(`prefix-dev/sigstore-example`), with a Rekor entry. Its statement isn't a
component signature, so the tests use it for the keyless signer checks only.
