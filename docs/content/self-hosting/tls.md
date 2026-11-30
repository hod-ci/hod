---
title: TLS
description: "Serve https, trust internal CAs, and how Kiln picks its root certificates."
---

# TLS

`kiln` and `kiln-runner` refuse plain `http://` to another machine, so tokens never cross a network in the clear. Use https, or `--insecure-http` (`KILN_INSECURE_HTTP`) on a network you trust, as the Compose file does on its own network.

- **On the server:** `KILN_TLS_CERT` and `KILN_TLS_KEY`, so no reverse proxy is needed. Without them it serves plain http, for a proxy in front.
- **On clients:** `--ca-cert FILE` (`KILN_CA_CERT`) trusts a CA besides the system's, for a server with an internal certificate. The runner checks out through the server with it, and passes it on to steps that push.
- **Which roots:** every connection Kiln makes (the CLI and runners to the server; the server to forges, registries and git remotes) trusts the system's CA bundle, as git and curl do, so a company's TLS-inspecting proxy works once its CA is installed there. `SSL_CERT_FILE` and `SSL_CERT_DIR` point elsewhere. A machine with no CA bundle at all (a static `kiln-runner` on a bare host) gets the Mozilla roots built into Kiln instead, with a warning.
