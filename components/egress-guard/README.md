# kiln/egress-guard

A job's gateway guard (docs/design/components.md, section 10). The job sits
on a network of its own, and this guard is its only route out and its DNS:

```yaml
jobs:
  build:
    guards:
      - uses: kiln/egress-guard@v1
        with: { mode: block, allow: [preset:npm, api.example.com] }
    steps:
      - run: npm ci && npm test
```

- **audit** (the default) allows everything and records it: `kiln local run` and
  `kiln view` show the hosts each step reached, and an `allow:` list to
  paste.
- **block** allows the job's `allow:` and the `network:` its components
  declare:
  - DNS answers only those names and refuses the rest, so a lookup of any
    other name never leaves the guard;
  - addresses an allowed name resolved to are allowed for the rest of the
    job;
  - on port 443 the TLS SNI, and on port 80 the HTTP `Host`, must be an
    allowed name too, so another site on a shared CDN address isn't
    reachable;
  - UDP 443 is refused, so QUIC falls back to TCP;
  - everything else is rejected, so tools fail at once.
- **Names:** `registry.npmjs.org`; `*.example.com` for subdomains (not
  `example.com` itself); presets `preset:npm`, `pypi`, `crates`, `go`,
  `docker-hub`, `github`, `ghcr`.

Limits:
- TLS isn't intercepted, so domain fronting (an allowed SNI with another
  site's `Host` inside TLS) and Encrypted Client Hello get through to an
  allowed address.
- On port 80 only a connection's first request's `Host` is checked; later
  requests on the same keep-alive connection to that address aren't yet.
- IPv6 is dropped, and AAAA lookups get no answer.
- A raw IP address is reachable only if an allowed name resolved to it.
- A DNS-over-HTTPS resolver in `allow:` (dns.google, cloudflare-dns.com)
  resolves names the guard never sees; the guard warns about it.

The image is built from `crates/kiln-egress-guard`: `just egress-guard-image`.
