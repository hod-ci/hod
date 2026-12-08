# GitHub webhook payloads

The `*.json` payloads (with their event names in `*.event`) are examples GitHub sent, from
[octokit/webhooks](https://github.com/octokit/webhooks)' `payload-examples/api.github.com/`
(MIT licence, `LICENSE.octokit-webhooks`). hod-forge's `recorded` test converts each one.

`test-app-key.pem` is a throwaway RSA key made for these tests (`openssl genrsa -traditional
2048`), in the PKCS#1 format GitHub gives App keys in, and `test-app-key.pub.der` its public
key. It belongs to no App.

`api/` holds REST answers, shaped as GitHub's REST reference documents them (API version
2022-11-28) with every field it lists, for the App's repository list: `app-installations.json`
is `GET /app/installations` (one active installation, one suspended), and
`installation-repository.json` is one entry of `GET /installation/repositories`, which the
test copies into pages.
