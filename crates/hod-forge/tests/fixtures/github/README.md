# GitHub webhook payloads

The `*.json` payloads (with their event names in `*.event`) are examples GitHub sent, from
[octokit/webhooks](https://github.com/octokit/webhooks)' `payload-examples/api.github.com/`
(MIT licence, `LICENSE.octokit-webhooks`). hod-forge's `recorded` test converts each one.
The `installation-*` ones are octokit's examples of `installation` (`created`, `deleted`,
`suspend`, `unsuspend`, `new_permissions_accepted`) and `installation_repositories` (`added`,
`removed`), whose repositories carry only `id`, `node_id`, `name`, `full_name` and `private`, as
app.hod.sh's App was sent on 2026-12-08; they aren't recordings from a live App.
`installation-repositories-all-to-selected.json` is the `removed` example edited to what GitHub's
docs say a change from all repositories to a selection sends: an empty `repositories_removed`.

`test-app-key.pem` is a throwaway RSA key made for these tests (`openssl genrsa -traditional
2048`), in the PKCS#1 format GitHub gives App keys in, and `test-app-key.pub.der` its public
key. It belongs to no App.

`api/` holds REST answers, shaped as GitHub's REST reference documents them (API version
2022-11-28) with every field it lists, for the App's repository list: `app-installations.json`
is `GET /app/installations` (one active installation, one suspended), and
`installation-repository.json` is one entry of `GET /installation/repositories`, which the
test copies into pages.
