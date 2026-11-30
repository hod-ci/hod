---
title: Troubleshooting
description: "Common problems running pipelines locally, and what to do about them."
---

# Troubleshooting

- **"Docker isn't available"**: start Docker, and check that `docker ps` works as your user (add yourself to the `docker` group, then log in again).
- **Steps can't reach the internet** (`npm ci` or `apt-get` hang or can't resolve names): Docker's default bridge network doesn't work on some machines. Try `kiln local run --network host`.
- **A step can't find a tool**: the job's image doesn't have it. Pick an image that does, or install it in a step.
- **Files are owned by root afterwards**: they aren't in your project; jobs work on a copy. Only `--files` copies files back, owned by you.
- **`not supported in v0 yet`**: the key is part of the design but not built yet (`uses`, `environment`, `checkout`, `reports` and others). Tell us which ones you missed.
- **A step was skipped as `(cached)`** when you didn't expect it: its inputs didn't change. `--no-cache` runs everything.
