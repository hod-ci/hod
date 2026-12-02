# Public exposure: design

Hod's server is meant to face the internet. This doc covers the hardening that needs, one Linear issue at a time, under KIL-176. Each section is written once its issue's choices are made; until then the issue holds the gap analysis.

| Section | Issue | State |
|---|---|---|
| 1. The client's IP address | KIL-177 | built 2026-12-02 |
| Connection limits | KIL-178 | not designed |
| Request limits | KIL-179 | not designed |
| Rate limiting | KIL-180 (needs KIL-177) | not designed |
| Stream caps | KIL-181 | not designed |
| Security headers | KIL-182 | not designed |
| Outbound SSRF guard | KIL-183 | not designed |
| Per-org quotas | KIL-184 | not designed |
| Metrics | KIL-185 | not designed |
| SECURITY.md, security.txt | KIL-186 | not designed |
| Self-hosting exposure docs | KIL-187 (needs KIL-177, KIL-182) | not designed |

## 1. The client's IP address (KIL-177)

### The problem

The server never learns who it talks to. It doesn't read the connection's peer address, and it ignores `X-Forwarded-For`. So it can't limit requests per IP (KIL-180), the audit log can't say where a change came from, and request logs can't show where an attack comes from.

Behind a reverse proxy, load balancer or CDN, the peer is the proxy. The client's address is in a header the proxy adds, usually `X-Forwarded-For`. Anyone can send that header too, so it may be believed only when the peer is a proxy the admin trusts. If the server can also be reached directly, no part of the header is safe from a direct caller (MDN).

### Prior art

**Which entry of `X-Forwarded-For`.** Each proxy appends the address it received the request from, so the right end is written by the proxies closest to the server and the left end by whoever sent the request first, which may be the attacker. The safe reading walks from the right, skipping addresses of trusted proxies; the first address that isn't one is the client. nginx (`real_ip_from` + `real_ip_recursive on`), Rails `ActionDispatch::RemoteIp`, Gitea, GitLab and Go's `realclientip` all do this. Taking the leftmost entry is the classic mistake ("The perils of the 'real' client IP", Adam Pritchard): it lets any client choose its own IP.

**One header set by the edge.** Some CDNs and platforms put the client's address alone in a header of their own, which they always overwrite: Cloudflare's `CF-Connecting-IP`, Fly's `Fly-Client-IP`, nginx's `X-Real-IP` when configured to set it. axum-client-ip makes the user pick one such source. Traefik and Caddy offer both styles.

**`Forwarded` (RFC 7239).** The standard replacement, but rarely sent: nginx has no native support, and its maintainers saw no real use. Not read.

**Defaults.** Three camps:

| Default | Who |
|---|---|
| trust no proxy until configured | Caddy (since 2.5; it trusted every proxy before), Traefik, Keycloak, Nextcloud |
| loopback | Gitea, Forgejo (`127.0.0.0/8, ::1/128`); GitLab narrowed its default to localhost |
| loopback and private ranges | Rails, Mastodon |

The trend is toward stricter defaults. Hod usually runs in Docker or Kubernetes, where the proxy has a private address, so a loopback default rarely helps. Trusting private ranges by default is worse for a CI server than for most: jobs and runners often share the server's private network, and a job could then claim any IP.

**PROXY protocol.** HAProxy's protocol carries the client address ahead of the TLS bytes, for TCP load balancers (AWS NLB, HAProxy in TCP mode) in front of a server that ends TLS itself. In Rust: `ppp`, `proxy-protocol-rs`. Left for later, in its own issue (KIL-188).

**Rust crates.** axum-client-ip (takes the rightmost entry only, so it assumes exactly one proxy), tower-real-ip 0.1, real-ip 0.1, and framework-bound layers (modo, rustango; modo takes the leftmost entry). None is both mature and right for a chain of proxies, and the logic is short, so Hod writes its own, with `ipnet` (already in the dependency tree through reqwest) for CIDRs.

### Decisions (2026-12-02)

1. **`X-Forwarded-For`, walked from the right, by default.** A setting can name one header instead, which the edge always overwrites (`CF-Connecting-IP`, `X-Real-IP`, `Fly-Client-IP`). `Forwarded` is not read.
2. **No proxy is trusted by default.** The admin lists them as addresses and CIDRs. The keyword `private_ranges` stands for the loopback and private ranges, so Docker and Kubernetes setups take one line, as in Caddy.
3. **PROXY protocol later**, in KIL-188.
4. **Recorded in the audit log and in request log spans.** Not on sessions, tokens or login attempts.

### Settings

| Variable | File | Default | |
|---|---|---|---|
| `HOD_TRUSTED_PROXIES` | `trusted_proxies = [...]` | none | Addresses and CIDRs of proxies whose client-IP header is believed, comma-separated in the variable; `private_ranges` adds `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `::1/128`, `fc00::/7` |
| `HOD_CLIENT_IP_HEADER` | `client_ip_header` | `X-Forwarded-For` | The header a trusted proxy puts the client's address in. Any other name means a header holding one address |

- Setting `client_ip_header` without `trusted_proxies` is a start-up error: it would do nothing.
- A bad address or CIDR is a start-up error naming it.
- At start the server logs which proxies it trusts and which header it reads, or that it reads the peer address only.

### How the address is found

`client_ip(peer, headers, config) -> IpAddr`, a pure function:

1. Normalize the peer: an IPv4-mapped IPv6 address (`::ffff:192.0.2.1`, as a dual-stack socket reports IPv4 peers) becomes the IPv4 address. Every address below is normalized the same way.
2. If the peer isn't trusted, the answer is the peer. Headers are ignored.
3. **`X-Forwarded-For`:** join every instance of the header in order (RFC 9110: repeated fields are one comma-separated list) and split on commas. Walk the entries from the right:
   - an entry that parses and is trusted: keep walking;
   - an entry that parses and isn't trusted: that's the client;
   - an empty entry (`a,,b`, a trailing comma): skip it, as RFC 9110 says list recipients must;
   - an entry that doesn't parse (`unknown`, garbage, an obfuscated name): stop; the client is the last address walked, or the peer if none was. Everything to its left was written by someone Hod can't vouch for.
   - every entry trusted: the leftmost one (nginx does the same).
   - no header: the peer.

   An entry may be an IPv4 address, an IPv6 address, either with a port (`192.0.2.1:4711`, `[2001:db8::1]:4711`, as Azure sends), or a bracketed IPv6 address.
4. **A one-address header:** exactly one instance holding one address (port allowed, as above). Missing, repeated or unparseable: the peer. A proxy that always overwrites the header never sends it twice.

The answer is one `IpAddr`, never a list or a string from the request.

### Where it's computed and used

- **Peer address:** the server is made with `into_make_service_with_connect_info::<SocketAddr>()`, for http and https alike (axum_server passes the peer to it for both).
- **A middleware, outermost in `lib.rs::router`,** computes the address once and puts `ClientIp(IpAddr)` in the request's extensions. Requests with no `ConnectInfo` (router tests that call the service directly) get none, and code treats the IP as unknown.
- **Request spans:** the `TraceLayer` span gets a `client_ip` field next to the method and path. Logs go to stdout only; Hod stores nothing.
- **Audit log:** migration adding `ip inet` (nullable) to `audit_events`. `NewAuditEvent` and `AuditEvent` get `ip: Option<IpAddr>`. `Caller` carries the request's IP (its extractor reads the extension; `ui.rs`'s direct call passes it), and `Caller::audit` records it. `api/tokens.rs` builds a `NewAuditEvent` itself and fills it too. `GET /orgs/{org}/audit` returns `ip` (absent when unknown), and the web UI's audit table shows it. Regenerate `.sqlx/` and `api/openapi.json`.
- **Rate limiting (KIL-180)** will read the same extension.

### Personal data

An IP address is personal data under the GDPR (Art. 4, Recital 49). Recording it in a security audit log rests on legitimate interest, and its retention should be bounded and written down. Audit rows are kept forever today, with no retention. The docs say the audit log holds IPs. Audit retention is its own issue (KIL-189), not part of this one.

### Tests

- **Unit tests, table-driven,** in `client_ip/tests.rs`:
  - an untrusted peer with an `X-Forwarded-For`: the peer;
  - a trusted proxy with a spoofed entry on the left: the proxy's appended entry wins;
  - a chain of two trusted proxies;
  - every entry trusted;
  - unparseable entries in the middle;
  - ports and brackets;
  - IPv4-mapped peers and entries;
  - repeated header lines;
  - one-address mode with missing, repeated and garbage values;
  - parsing `private_ranges`.
- **Property tests:** with the peer untrusted, the result is always the peer. With the peer trusted, the result is the peer or an address found in the header, never another string. Whatever a client puts left of the proxy's appended entry can't change the result.
- **Fuzz target** (`client_ip`): arbitrary header bytes never panic.
- **Config tests:** both settings, the `private_ranges` keyword, the start-up errors.
- **Integration test:** a server started with `trusted_proxies = ["127.0.0.1"]` gets a request carrying `X-Forwarded-For: 198.51.100.7`, which changes something audited; the audit row's `ip` is `198.51.100.7`. Without the setting, it's `127.0.0.1`.

### Docs

- `docs/content/self-hosting/configuration.md`: both variables.
- A short note on the TLS page and in the deployment examples: behind a proxy, set `HOD_TRUSTED_PROXIES`. The full exposure guide is KIL-187.
- The audit log page: it records the client's IP.

### Not in this issue

- PROXY protocol (KIL-188).
- IPs on sessions, tokens or login attempts.
- Audit log retention (KIL-189).
- Using the IP for anything but logs and the audit log (rate limiting is KIL-180).

### Sources

- [MDN: X-Forwarded-For](https://developer.mozilla.org/docs/Web/HTTP/Headers/X-Forwarded-For)
- [Adam Pritchard: The perils of the "real" client IP](https://engineered.at/articles/the-perils-of-the-real-client-ip), [realclientip-go](https://pkg.go.dev/github.com/realclientip/realclientip-go)
- [Gitea: reverse proxies](https://docs.gitea.com/usage/reverse-proxies), [GitLab trusted_proxies](https://docs.gitlab.com/omnibus/settings/nginx/), [Rails RemoteIp](https://edgeapi.rubyonrails.org/classes/ActionDispatch/RemoteIp.html)
- [Caddy global options (trusted_proxies)](https://caddyserver.com/docs/caddyfile/options), [Keycloak reverse proxy](https://www.keycloak.org/26.6/server/reverseproxy), [Nextcloud reverse proxy](https://docs.nextcloud.com/server/stable/admin_manual/configuration_server/reverse_proxy_configuration.html), [Mastodon config](https://docs.joinmastodon.org/admin/config/)
- [RFC 7239](https://datatracker.ietf.org/doc/html/rfc7239), [nginx on Forwarded](https://mailman.nginx.org/pipermail/nginx-devel/2017-August/010367.html)
- [axum-client-ip](https://docs.rs/axum-client-ip), [tower-real-ip](https://docs.rs/tower-real-ip), [proxy-protocol-rs](https://docs.rs/crate/proxy-protocol-rs/0.8.0), [ppp](https://docs.rs/crate/ppp/latest)
