---
title: GitHub
description: "Connect Kiln to GitHub as a GitHub App: check runs and re-runs."
---

# GitHub

Kiln runs as a GitHub App: pushes and pull requests start runs, each job shows as a check run, and "Re-run" on GitHub reruns it in Kiln.

```sh
kiln github setup --server https://ci.example.com [--github-org <org>]
```

This registers the App through GitHub's manifest flow, writes `github-app.pem` and `github-app.env` (the `KILN_GITHUB_*` settings for the server), and prints the link that installs the App on your repositories. GitHub must reach the server for webhooks; `--webhook-url` sends them to a relay instead. Pull requests from forks don't run yet.
