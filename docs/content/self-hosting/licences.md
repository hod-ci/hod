---
title: Licences
description: "Kiln's licences, and the licences of what the image ships."
---

# Licences

The server is under the GNU AGPL, version 3 only, and the `kiln` command line and `kiln-runner` under the Apache License 2.0 (the repository's `LICENSE` file). Running Kiln, modified or not, puts nothing under the AGPL but Kiln itself: your pipelines and the code they build are yours. If you modify the server and let people use it over a network, offer them your modified source (AGPL-3.0, section 13): point `SOURCE_REPOSITORY` in `crates/kiln-server/src/lib.rs` at it, and `GET /api/v1/server` and the server's startup log show it.

What the image ships, and where its licences are:

- **Kiln** (`kiln-server`, `kiln`, `kiln-runner`): `/usr/share/doc/kiln/` holds LICENSE, the licence texts, and `THIRD-PARTY-NOTICES.txt` with the licences of the Rust crates and Go modules compiled in, and of the npm packages in the web UI. The release archives of the CLI and the runner carry the same files.
- **The docker CLI** (Apache-2.0, from [docker/cli](https://github.com/docker/cli) at the tag in the Dockerfile): `/usr/share/doc/docker-cli/`.
- **Debian 13 packages** of the base image, [`gcr.io/distroless/cc-debian13`](https://github.com/GoogleContainerTools/distroless) (glibc, libgcc, ca-certificates, tzdata and the like; some under the GPL or LGPL): each one's licence is in `/usr/share/doc/<package>/copyright`, and its version in `/var/lib/dpkg/status.d/`. Their sources, at those versions, are on [sources.debian.org](https://sources.debian.org) and [snapshot.debian.org](https://snapshot.debian.org). There is no shell, package manager or git in the image.
