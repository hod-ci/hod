---
title: Web UI
description: "The server's web UI: signing in, sessions and reverse proxies."
---

# Web UI

The server serves the web UI at its root, `http://localhost:8080/` in the quick start: the org's projects and latest runs, kept live as they change. It's early: the run page, run lists and the log viewer come next.

```sh
kiln ui                       # opens the UI in a browser, already signed in
kiln ui --no-open             # prints the link instead: it works once, within a minute
```

Without the CLI, open the server's URL and paste the admin token. Either way the browser gets a session cookie (`HttpOnly`, `SameSite=Strict`, `Secure` when `KILN_PUBLIC_URL` is https); sessions end after 7 days unused, after 30 days, on sign-out, and when `KILN_ADMIN_TOKEN` changes. Behind a reverse proxy, keep `KILN_PUBLIC_URL` the address people open, and pass the `Origin` and `Sec-Fetch-*` headers through. The org can't be named after the server's own paths (`api`, `assets`, `git`, `login`, ...).

The image has the UI built in. A server built from source has it only with `just ui-build` and then `cargo build -p kiln-server --features ui`; without it, pages say so and the API works as before.
