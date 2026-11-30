---
title: Install
description: "Install the kiln command line and run Kiln pipelines on your own machine."
---

# Install

Kiln is a CI/CD system in early development. Its server isn't ready for other people yet, but the `kiln` command line already runs Kiln pipelines on your machine, in Docker, with the same engine the server uses. This guide is for the first people trying the pipeline format: write a `.kiln/pipeline.yaml` for a project of yours, run it, and tell us what was hard to express ([Feedback](../index.md#feedback)).

The format is version 0. It will change, partly because of what you tell us.

You need:

- **Linux**, on x86_64 or arm64. There are no macOS or Windows binaries yet.
- **Docker**, running, and usable by your user (`docker ps` works without sudo).
- **git**. Projects don't have to be git repositories, but `kiln local run` uses git for its defaults: the branch, the commit, and the changed files for `--base`.
- **A GitHub account with access to [itayporezky/kiln](https://github.com/itayporezky/kiln)**. The repository is private for now, so downloads need you to be logged in.

With the [GitHub CLI](https://cli.github.com) logged in (`gh auth login`):

```sh
gh release download -R itayporezky/kiln -p install.sh -O - | sh
```

Without it, use a token that can read the repository (a fine-grained token with read access to its contents, or a classic one with `repo`) and curl:

```sh
export GITHUB_TOKEN=<token>
curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" -H 'Accept: application/vnd.github.raw' \
  https://api.github.com/repos/itayporezky/kiln/contents/install.sh | sh
```

`install.sh` downloads the newest release for your machine, checks its SHA-256 against the release's `SHA256SUMS`, and puts `kiln` in `~/.local/bin`. It says so if that directory isn't on your `PATH`. `KILN_VERSION=0.0.1-alpha.1` installs a given version, and `KILN_INSTALL_DIR` puts it elsewhere. Run it again to update.

```sh
kiln version
```

The binaries are static, so they run on any Linux distribution.
