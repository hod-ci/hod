# Public exposure: design

Hod's server is meant to face the internet. This doc covers the hardening that needs, one Linear issue at a time, under KIL-176. Each section is written once its issue's choices are made; until then the issue holds the gap analysis.

| Section | Issue | State |
|---|---|---|
| 1. The client's IP address | KIL-177 | built 2026-12-02 |
| 2. Connection limits | KIL-178 | built 2026-12-03 |
| 3. Request limits | KIL-179 | built 2026-12-03 |
| 4. Rate limits | KIL-180 | built 2026-12-03 |
| 5. Stream caps | KIL-181 | built 2026-12-03 |
| 6. Security headers | KIL-182 | built 2026-12-03 |
| 7. Outbound SSRF guard | KIL-183 | built 2026-12-03 |
| Per-org quotas | KIL-184 | not designed |
| Metrics | KIL-185 | not designed |
| 8. Security policy | KIL-186 | built 2026-12-03 |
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

## 2. Connection limits (KIL-178)

### The problem

The server accepts connections with `axum_server`'s defaults (`serve_with`, `lib.rs`) and sets no limits of its own. Cheap attacks hold its sockets and tasks without ever sending a full request. Most self-hosters won't have a proxy in front, so the server must protect itself.

### What the libraries do today

Read from the source of the versions in `Cargo.lock` (axum-server 0.8.0, hyper 1.12.0, hyper-util 0.1.21, h2 0.4.20):

| Concern | Today |
|---|---|
| TLS handshake | 10 s timeout, already on (`RustlsAcceptor`; 1 s under `cfg(test)`) |
| HTTP/1 header read | hyper's default is 30 s, but it is **silently off**: axum_server builds hyper-util's `auto::Builder` without a timer, and hyper drops a default timeout when there is no timer (a configured one without a timer panics) |
| HTTP/1 idle keep-alive | The same timer: a server reads first, so hyper arms the header timer while the connection waits for its next request. With a timer, the header timeout is also the idle timeout |
| Protocol sniff | **No timeout at all.** The auto builder reads up to 24 bytes to tell HTTP/1 from the HTTP/2 preface before hyper's timer exists. A client that sends nothing, or a prefix of `PRI * HTTP/2.0`, holds the connection forever, with or without TLS. Open upstream as hyperium/hyper#3962 |
| HTTP/2 idle | hyper has no idle timeout for HTTP/2. Keep-alive pings are off |
| HTTP/2 streams | 200 concurrent streams (hyper), 20 pending-accept resets (h2), 1024 local error resets, a 16 KiB header list, CONTINUATION frames capped from the header list size. The Rapid Reset (CVE-2023-44487) and CONTINUATION flood fixes are in these versions |
| HTTP/1 headers | 100 headers, a read buffer of about 400 KiB |
| Connection count | No cap. `Handle::connection_count()` only reports |

Nothing of Hod's needs cleartext HTTP/2: browsers use HTTP/2 only over TLS (ALPN offers `h2, http/1.1`), and the runner's plaintext client is hyper-util's legacy client, which speaks HTTP/1.1.

### Prior art

| | Header read | Idle | Write | HTTP/2 streams |
|---|---|---|---|---|
| nginx | `client_header_timeout 60s` | `keepalive_timeout 75s` | `send_timeout 60s` between writes | `http2_max_concurrent_streams 128` |
| Caddy | `read_header` 1 min | `idle` 5 min | none | Go's 250 |
| Go `net/http` | `ReadHeaderTimeout` (none by default; gosec flags it) | `IdleTimeout` (sends GOAWAY on HTTP/2) | `WriteTimeout` (whole response, breaks streaming) | 250 |
| Envoy (edge guide) | `request_headers_timeout` | `idle_timeout` 1 h, only with no streams open | stream timeouts off for streaming | 100 |

Go also raises the soft `RLIMIT_NOFILE` to the hard limit at start-up (since 1.19), so a server isn't capped at 1024 sockets by an old default.

### Decisions (2026-12-03)

1. **Keep axum_server and add a guard acceptor.** Our own `Accept` wraps the TLS one (`Server::map`). It takes a connection-cap permit before the handshake, then wraps the stream and the per-connection service. Owning the accept loop instead (ALPN picks the protocol, so there is no sniff) would still need custom HTTP/2 idle code, plus taking over graceful shutdown and certificate reload.
2. **Turn on hyper's timers** (`TokioTimer`) and set every HTTP/1 and HTTP/2 value explicitly, even where it equals the default, so it is written down and tested.
3. **The cap is configurable; the protocol values are documented constants**, as in Caddy and Go.

### Settings

| Variable | File | Default | |
|---|---|---|---|
| `HOD_MAX_CONNECTIONS` | `max_connections` | `4096` | Open connections, TLS handshakes included. Past it, a new connection is closed at once |

Constants:

| What | Value |
|---|---|
| TLS handshake | 10 s |
| First bytes: from accept until the bytes stop matching the HTTP/2 preface, or all 24 match | 30 s |
| HTTP/1 request head; also how long an idle HTTP/1 connection stays open | 30 s |
| Idle connection, nothing in flight (in practice HTTP/2, since HTTP/1 hits the header timer first) | 60 s |
| HTTP/2 keep-alive ping | every 30 s, 20 s to answer |
| HTTP/2 concurrent streams | 100 |
| HTTP/2 header list, pending-accept resets, local error resets | 16 KiB, 20, 1024 |
| Write stall: no write progress for this long closes the connection | 60 s |

At start-up the server raises its soft `RLIMIT_NOFILE` to the hard limit. If that is still below `max_connections + 256`, it lowers the cap to fit and logs a warning.

### How it works

`limits/conn.rs`:

- **`Guard<A>`** runs inside axum_server's per-connection task. It takes a permit from a semaphore without waiting; when there is none, it returns an error, so the socket closes (logged at most once a minute). Then it runs the inner acceptor (TLS) and returns the wrapped stream and service.
- **`Guarded<IO>`** holds the permit and the connection's shared state:
  - the **first-bytes deadline**, until the protocol sniff is decided;
  - the **idle deadline**, checked on read, since hyper always has a read pending on an idle connection: no request in flight for 60 s, and the read fails with `TimedOut`;
  - the **write stall**, armed when a write or flush is pending and cleared on progress. A client that stops reading an event stream is cut off the same way.
- **`Tracked<S>`** counts requests in flight on the connection, from `call` until the response body ends or is dropped. That count is what keeps a connection carrying an event stream from looking idle.
- `serve_with` configures `http_builder()` with the timer and the values above.

### Tests

- Unit: the preface matcher (bytes one at a time, a full match, a mismatch, a prefix), config tests.
- Integration, over real TCP, with ms-scale limits through `TestOptions`:
  - a silent connection is closed, with and without TLS;
  - a partial HTTP/2 preface is closed;
  - a header trickle (slowloris) is closed;
  - an idle HTTP/1 keep-alive connection is closed;
  - an idle cleartext HTTP/2 connection is closed;
  - **an event stream outlives the idle and header limits, on HTTP/1 and on HTTP/2**;
  - with a cap of 2, a third connection is closed, and a new one works once one ends;
  - a client that never reads a large blob download is cut off after the write stall.

### Docs

`docs/content/self-hosting/configuration.md`: the variable, and a short "Limits" section listing the constants and what a client sees (a closed connection).

### Not in this issue

- Connections per IP (KIL-180).
- PROXY protocol (KIL-188).
- GOAWAY when an idle HTTP/2 connection closes. The guard fails the connection's read, so a request sent just as it closes is reset rather than refused cleanly; a clean close needs hyper's graceful shutdown per connection, which axum-server doesn't expose (KIL-217).
- `TCP_USER_TIMEOUT` for peers that vanish under a quiet stream; the HTTP/2 ping covers HTTP/2, and the event streams' 15 s keep-alives eventually fill the send buffer on HTTP/1.

### Sources

- [hyperium/hyper#3962: a timeout on ReadVersion](https://github.com/hyperium/hyper/issues/3962)
- [Envoy: configuring Envoy as an edge proxy](https://envoyproxy.io/docs/envoy/latest/configuration/best_practices/edge)
- [Caddy: HTTP server timeouts](https://caddyserver.com/api/docs/config/apps/http/servers)
- [nginx core module](https://nginx.org/en/docs/http/ngx_http_core_module.html), [nginx HTTP/2 module](https://nginx.org/en/docs/http/ngx_http_v2_module.html)
- [Go net/http Server](https://pkg.go.dev/net/http#Server)

## 3. Request limits (KIL-179)

### The problem

Once a request is in, nothing bounds it:

- no time limit, so a request stuck on a slow forge, IdP or database holds its task and a database connection;
- no cap on requests in flight, so under overload latency grows for everyone and the database pool (16 connections, 10 s acquire timeout) runs dry;
- no time limit on reading a body, so a client can trickle a 5 MiB webhook a byte at a time;
- size limits only on the API router.

### What the routes do

| Route | Answers when |
|---|---|
| API, UI, auth, OIDC | after the work is done; `get_log` buffers the whole log first |
| Event streams (`events`, `log/stream`, `rows/stream`), blob GET, runner downloads | headers at once, then a stream |
| Blob PUT | after the whole upload (capped by the signed size) |
| Git proxy | after the forge answers, which for a push is after the whole pack (the forge client: 10 s connect, 300 s read, no overall limit) |
| Runner `Sync` | a 30 s long poll; every runner always holds one |
| Webhooks | after storing the delivery (inside the API router, `Bytes`, 5 MiB) |

### Prior art

tower and tower-http: `TimeoutLayer` (empty-bodied 408 by default), `ConcurrencyLimitLayer` + `LoadShedLayer`, `RequestBodyTimeoutLayer` (idle between frames). Go's `http.TimeoutHandler` answers 503. Envoy's overload manager sheds with 503, with per-route timeouts that streaming routes turn off.

### Decisions (2026-12-03)

1. **Three in-flight pools:** the runner protocol, forge webhooks, and everything else. A webhook flood or a busy UI can't stop jobs from moving, and runners can't starve the UI.
2. **The deadline runs until the response headers,** so event streams and downloads aren't cut, and their slot is freed once headers go out. Blob uploads and git are exempt: they are bounded by the body idle timeout instead. The runner protocol has no deadline (review, 2026-12-03): a deadline drops the handler where it is, and a `Sync` dropped after it leased a job would lose the lease until it expires. Its long poll ends by itself, and the runner times out its own calls. Elsewhere a timed-out request is like a dropped connection: writes run in transactions, but one that committed may still answer 503.
3. **503 problem+json for both,** with `code` `overloaded` (and `Retry-After: 1`) or `timeout`, as Go and Envoy do. Not 408, which blames the client.
4. **The deadline and the caps are configurable;** the body idle timeout and size limits are constants.

### Settings

| Variable | File | Default | |
|---|---|---|---|
| `HOD_REQUEST_TIMEOUT` | `request_timeout` | `30s` | How long an ordinary request may take to answer. Not blob uploads, git or the runner protocol |
| `HOD_MAX_REQUESTS` | `max_requests` | `256` | Requests in flight for the API, UI, auth and OIDC |
| `HOD_MAX_RUNNER_REQUESTS` | `max_runner_requests` | `512` | The same for the runner protocol; each connected runner holds one during its long poll |
| `HOD_MAX_WEBHOOK_REQUESTS` | `max_webhook_requests` | `64` | The same for forge webhooks |

Constants:

| What | Value |
|---|---|
| Request body idle, between frames, every route | 30 s |
| API bodies (`DefaultBodyLimit`) | 5 MiB |
| Runner messages and bodies (connectrpc `Limits`, set explicitly) | 4 MiB |
| Blob uploads | the signed size |
| Git pushes | the forge's own limit |

### How it works

`limits/request.rs`:

- `classify(method, path)`: the runner service's path is **runner**; `POST` to `/api/v1/orgs/{org}/webhooks/{github,gitlab,forgejo}` is **webhook**; `/blobs/`, `/git/`, `/healthz` and `/readyz` are **exempt**; everything else is **general**.
- One middleware, inside `client_ip` and the trace layer, so rejections are logged with the address. It takes a permit from the class's semaphore without waiting (503 `overloaded` if none), then runs the request under the class's deadline (503 `timeout`).
- `ApiError` gains an optional `Retry-After` and an `unavailable` constructor.
- `QuietBody` wraps every request body: it fails after the body idle timeout without a frame, its clock running only while the body is read, so backpressure from the forge during a push doesn't trip it. It is tower-http's `TimeoutBody`, but passing on the body's size and end, which `TimeoutBody` hides.

### Tests

- Unit: the `classify` table; the middleware on a test router (a sleeping handler gives 503 `timeout`; with every permit held, 503 `overloaded` with `Retry-After`); config tests for each variable.
- Integration:
  - a stalled upload ends after the body idle timeout;
  - a runner long poll still completes;
  - a runner message over 4 MiB gives `resource_exhausted`;
  - an API body over 5 MiB gives 413.

### Docs

`docs/content/self-hosting/configuration.md`: the four variables, and what a client sees (503, `Retry-After`) in the "Limits" section.

### Not in this issue

- Limits per IP, user or token (KIL-180).
- Caps on event-stream subscribers (KIL-181).
- Metrics for rejections (KIL-185).
- A size cap on git pushes.

### Sources

- [tower-http timeout](https://docs.rs/tower-http/latest/tower_http/timeout/index.html), [tower limit](https://docs.rs/tower/latest/tower/limit/index.html), [tower load_shed](https://docs.rs/tower/latest/tower/load_shed/index.html)
- [Go http.TimeoutHandler](https://pkg.go.dev/net/http#TimeoutHandler)
- [Envoy overload manager](https://www.envoyproxy.io/docs/envoy/latest/configuration/operations/overload_manager/overload_manager)
- [RFC 9110 Retry-After](https://www.rfc-editor.org/rfc/rfc9110#field.retry-after), [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457)

## 4. Rate limits (KIL-180)

### The problem

Nothing ever answers 429. The in-flight pools (section 3) stop the server from drowning, but a single client may still use all of a pool, and slowly enough it may repeat anything forever:

- anonymous routes cost something: `GET /login/{provider}` writes a `login_attempts` row, its callback calls the IdP, `POST /api/v1/sessions` and `POST /api/v1/tokens/exchange` check credentials;
- a signed-in caller (or a leaked token) can trigger, search and list without limit;
- every git proxy request goes on to the forge, so a leaked job credential spends Hod's forge quota (GitHub: 5,000 an hour per App installation).

### Prior art

| | Counts kept | On by default | Client sees |
|---|---|---|---|
| GitHub | shared | always: 60/h anonymous per IP, 5,000/h per user, secondary limits (100 concurrent, 900 points/min) | 403 or 429, `x-ratelimit-*` on every response, `retry-after` on secondary limits |
| GitLab | Redis | sign-in and other protected paths only (10/min per IP); API and web limits off (defaults 3,600/h per IP, 7,200/h per user once on) | 429 `Retry later`, `RateLimit-*` on every response, `Retry-After` on 429; bypass header for a load balancer |
| Buildkite | shared | always: 50/min per user, 200/min per org | 429 with headers |
| Forgejo, Woodpecker | none | | a proxy in front, by the docs |
| tower_governor | memory, per key, `retain_recent` to prune | | 429 with `retry-after`, `x-ratelimit-after` |

The IETF `RateLimit` and `RateLimit-Policy` fields are still a draft (draft-12, November 2026). Their parameter names changed in 2025.

### Decisions (2026-12-03)

1. **Counts in memory, per server.** No database round trip per request. With several servers (ADR-0011), a client gets up to the limit times the server count. The docs say so.
2. **All limits on by default, set high enough that the UI and CLI never meet them.** A strict per-IP limit on signing in, generous per-IP limits on anonymous traffic, and per-user limits on signed-in traffic. Each limit can be changed, and 0 turns it off.
3. **The git proxy is limited per job, and runners aren't limited.** The runner token is a machine Hod trusts, and the runner pool already caps it. Forge webhooks aren't limited either: they come from the forges' shared addresses in bursts, are checked by signature, and have their own pool.
4. **429 problem+json with the code `rate_limited` and `Retry-After`.** No `RateLimit` fields until they are an RFC.

### The limits

Each limit is one number, N per minute, and all N may come at once: a bucket of N that fills again at N a minute (GCRA).

| Limit | Keyed by | Counts | Default |
|---|---|---|---|
| sign-in | IP | `GET /login/{provider}`, `POST /api/v1/sessions`, `POST /api/v1/tokens/exchange` | 10 |
| anonymous | IP | the UI, OIDC discovery and JWKS, the OpenAPI document, and API requests without credentials or with credentials that fail | 300 |
| caller | user (the admin token is one key) | API requests with good credentials: a user's tokens and sessions share one bucket, as on GitHub and Buildkite | 1,200 |
| git | job | git proxy requests with a good job credential | 120 |

Not limited: `/healthz`, `/readyz`, the UI's hashed static files (`/assets/`), blobs (signed URLs, bounded by their size), the runner protocol and forge webhooks. The sign-in callback counts as anonymous traffic: refusing it would waste the provider's one-time code, and a sign-in is counted once, at its start.

An IPv6 address counts by its /64, since one host usually holds a whole /64. Behind a proxy Hod doesn't trust (section 1), every anonymous client shares the proxy's address and its bucket. The self-hosting docs say to set `trusted_proxies`.

### Settings

| Variable | File | Default |
|---|---|---|
| `HOD_RATE_LIMIT_SIGN_IN` | `rate_limit_sign_in` | `10` |
| `HOD_RATE_LIMIT_ANONYMOUS` | `rate_limit_anonymous` | `300` |
| `HOD_RATE_LIMIT_CALLER` | `rate_limit_caller` | `1200` |
| `HOD_RATE_LIMIT_GIT` | `rate_limit_git` | `120` |

Requests per minute; `0` turns the limit off. Per-org limits by plan come with KIL-184.

### How it works

Review changes (2026-12-03): failed or unchecked credentials count per address in a bucket of their own, the anonymous limit's size ("unchecked"). The middleware and the git proxy look at it before any credentials are checked, so once it runs out, a flood of made-up tokens costs no lookups. The price is that good credentials from that address wait too, for up to a minute. A stored arrival time is read as at most an empty bucket, so a wall clock that steps back locks no one out. A good caller over their limit still costs one token or session lookup before the 429: who they are is known only after it.

`limits/rate.rs`:

- `Gcra`: a sharded map from key to the instant the bucket is full again (the "theoretical arrival time"), read through the server's `Clock`, so tests move time by hand. `check(key)` either allows and moves the instant on, or answers how long until one request is allowed. It is about 60 lines of our own code: `governor` would add a second clock and `dashmap`'s API for no gain. A sweep every minute drops keys whose bucket is full again, which is the same as not being there, so memory holds only the keys active in the last minute.
- `classify(method, path)` gives **sign-in**, **ip** (always counted by address), **caller** (counted once the caller is known), **git** or **exempt**.
- One middleware, outside the in-flight pools so a flood doesn't take permits, and inside `client_ip` and the trace layer. It counts sign-in and ip requests, and caller requests that carry neither a bearer token nor a session cookie, by address. A caller request with credentials whose handler never checks them is counted against its address once answered, and the answer becomes a 429 once that runs out.
- The `Caller` extractor counts a caller request once its credentials check out, against the user's bucket. If they fail, it counts against the address's anonymous bucket before answering 401, so made-up tokens don't escape the limit.
- The git proxy counts against the job's bucket after the job credential checks out. A request refused for its credentials (or for a job that doesn't exist) counts against the address. Other refusals, such as a repository on no forge, don't. A stranger can't spend a real job's budget.
- A refusal is `ApiError::rate_limited(retry_after)`: 429, `rate_limited`, `Retry-After` in whole seconds (at least 1). The git proxy answers git's plain-text 429. A refusal is logged at most once a minute per limit, with the key's address or user (as for full pools, 4e79f71).

### Tests

- The test harness turns rate limits off unless a test sets `TestOptions::rate_limits`.
- Unit: `Gcra` with a test clock (N at once, then refused with the right wait, then one more after 60/N seconds, `0` never refuses); the /64 key; the sweep; the `classify` table; config for each variable.
- Integration:
  - the 11th sign-in start in a minute gets 429 with `Retry-After`;
  - anonymous requests run out per address, and a signed-in user from the same address doesn't;
  - made-up bearer tokens count against the address;
  - two users don't share a bucket, and two tokens of one user do;
  - a job's git requests run out, and another job's don't;
  - webhooks, runner calls and `/healthz` are never refused.

### Docs

`docs/content/self-hosting/configuration.md`, "Limits": the four variables, what a client sees (429, `Retry-After`), that counts are per server, and why `trusted_proxies` matters for them. ### Clients

- The CLI (`crates/hod`) sends a GET answered 429 or 503 once more after `Retry-After`, when that is 10 s or less. Otherwise it shows the server's message, which for a 429 says how long to wait.
- The UI shows the problem's message ("Too many requests, try again in N s") as it shows any other error.

### Not in this issue

- Limits per org and plan (KIL-184), and on run triggers as "writes" (GitHub's content-creation limit).
- Metrics for refusals (KIL-185).
- The IETF `RateLimit` fields, once they are an RFC.
- Counts shared across servers.
- Locking an account after failed sign-ins: Hod has no passwords, and its tokens can't be guessed.

### Sources

- [GitHub REST rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)
- [GitLab user and IP rate limits](https://docs.gitlab.com/administration/settings/user_and_ip_rate_limits/), [protected paths](https://docs.gitlab.com/administration/settings/protected_paths/), [rate limits](https://docs.gitlab.com/security/rate_limits/)
- [Buildkite REST API limits](https://buildkite.com/docs/apis/rest-api/limits)
- [Forgejo config cheat sheet](https://forgejo.org/docs/latest/admin/config-cheat-sheet/), [Woodpecker server config](https://woodpecker-ci.org/docs/administration/configuration/server)
- [tower_governor](https://docs.rs/tower_governor/latest/tower_governor/), [governor](https://docs.rs/governor/latest/governor/)
- [draft-ietf-httpapi-ratelimit-headers](https://datatracker.ietf.org/doc/html/draft-ietf-httpapi-ratelimit-headers)
- [RFC 6585 (429)](https://www.rfc-editor.org/rfc/rfc6585#section-4)

## 5. Stream caps (KIL-181)

### The problem

The event, log and rows streams (`events.rs`, `log_stream.rs`, `rows_stream.rs`) stay open as long as the client wants. Each one holds a connection or an HTTP/2 stream, a task, a channel, and a subscription to the org's broadcast or the log hub. A log or rows stream with no live chunk for a second reads the database, which happens whenever the job's runner talks to another server or the job is quiet. So a thousand open log streams can cost about a thousand queries a second against a 16-connection pool.

Nothing bounds how many a caller opens:

- the in-flight pools (section 3) let go of a stream once its headers are sent;
- the caller rate limit (section 4) still lets one user open 1,200 streams a minute;
- HTTP/2 allows 100 streams on each connection, and the connection cap is 4,096.

Real use is small. A UI tab holds one `/events` stream (`$org.tsx`), plus one rows stream on a job page. `hod run`'s view holds one or two. Ten tabs and a terminal come to about 25. The exception is `hod logs -f` on a run, which holds one stream per running job.

### Prior art

| | Per caller | Per address | Per server | Past the cap |
|---|---|---|---|---|
| Mercure hub (`subscription_limits`) | per token | per source IP | total | 429 with `Retry-After` 5–10 s; all off by default |
| Centrifugo | `user_connection_limit`: per user, all their connections, per node | | `connection_limit` | refused; client SDKs reconnect. Off by default |
| Grafana Live | | | `max_connections` 100 | not documented |
| GitHub | secondary limit: 100 concurrent requests, REST and GraphQL together | | | 403 or 429 |
| Gitea, Forgejo | one notifications stream per browser: a SharedWorker shares it across tabs | | | |

Nobody closes a caller's oldest stream to make room: two tabs would keep closing each other's streams.

### Decisions (2026-12-03)

1. **Counted per user,** as the caller rate limit is (section 4). A user's sessions and tokens share one count, the admin token is one key, and anonymous callers count by address (IPv6 by its /64). New tokens don't buy more streams.
2. **On by default: 64 per user, 32 per anonymous address, 1,024 per server.** Each is a setting, and 0 turns it off.
3. **Past a cap, 429** problem+json with the code `too_many_streams` and `Retry-After: 5`. Open streams are never closed to make room.
4. **Counts are per server,** in memory, as for rate limits. With several servers a client may hold up to the caps times the server count.

### Settings

| Variable | File | Default | |
|---|---|---|---|
| `HOD_MAX_STREAMS` | `max_streams` | `1024` | Open event, log and rows streams on this server |
| `HOD_MAX_STREAMS_PER_USER` | `max_streams_per_user` | `64` | The same for one user (all their sessions and tokens), or for the admin token |
| `HOD_MAX_STREAMS_PER_ADDRESS` | `max_streams_per_address` | `32` | The same for anonymous callers from one address |

`0` turns a cap off.

### How it works

`limits/streams.rs`:

- `StreamCaps`: a total count, and a map from `rate::Key` (`User`, `Admin`, `Ip`) to a count, under one mutex. `take(key)` checks the key's cap and then the total cap, and either raises both counts and returns a `StreamPermit`, or says which cap is full. Dropping the permit lowers both counts and removes a key whose count reaches 0, so the map holds only callers with streams open.
- `StreamGate::open` takes the caller's key and a permit before anything else, and the returned `StreamEnd` holds the permit. A stream gives back its place however it ends: the client goes away, access changes, the session ends, or the server stops. A stream that is refused after `open` (its session check fails) drops its `StreamEnd` and gives the place back at once.
- `Caller::stream_end` builds the key from the principal, or from the address for an anonymous caller. An anonymous caller with no known address (no `ConnectInfo`, only in tests) counts toward the server cap only.
- A refusal (`too_many_streams` in `limits/streams.rs`) is 429, `too_many_streams`, `Retry-After: 5`, with a message naming which cap was hit ("too many open streams for this user" / "on this server"). It is logged at most once a minute per cap, as for rate limits.

Clients:

- the UI's event stream (`events/stream.ts`) and rows stream (`log/controller.ts`) already treat any non-401 failure, 429 included, as a reason to reconnect with backoff;
- `hod logs -f` streams outside the CLI's one-retry path (section 4), and gave up on any 4xx. It follows every started job at once, so a large run can pass the per-user cap. Now a 429 makes it wait out `Retry-After` and reconnect, without counting as a failure, so the rest of the jobs follow as places come free. Its 30 failures are now counted in a row, reset once a stream makes progress (review, 2026-12-03);
- `hod run`'s live view falls back to polling when its event stream is refused, as it does for any refusal.

### Tests

- The test harness keeps the defaults (check that no existing test opens more than 32 anonymous streams from one address). `TestOptions` can set lower caps.
- Unit: `StreamCaps` (the key's cap, then the total cap, 0 for off, dropping a permit frees the place and removes an empty key); config for each variable.
- Integration, with caps of 2:
  - a user's third stream gets 429 `too_many_streams` with `Retry-After`, across two tokens and a session;
  - once one stream closes, a new one opens;
  - another user, and an anonymous caller, are not affected;
  - anonymous streams count per address;
  - the server cap refuses everyone once it is reached;
  - a stream ended by an access change gives its place back.

### Docs

`docs/content/self-hosting/configuration.md`, "Limits": the three variables, what a client sees (429, `Retry-After`), and that counts are per server.

### Not in this issue

- One shared event stream across a browser's tabs (a SharedWorker, as Gitea and Forgejo do), which would make the per-user cap even harder to reach.
- Making a quiet log stream cheaper than a database read a second.
- Per-org caps by plan (KIL-184), and metrics for refusals (KIL-185).

### Sources

- [Mercure hub configuration](https://mercure.rocks/docs/hub/config)
- [Centrifugo server configuration](https://centrifugal.dev/docs/server/configuration)
- [Grafana Live set-up](https://grafana.com/docs/grafana/latest/setup-grafana/set-up-grafana-live/)
- [GitHub REST rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)
- [Gitea: move EventSource to a SharedWorker (#12095)](https://github.com/go-gitea/gitea/pull/12095)

## 6. Security headers (KIL-182)

### The problem

Security headers are set piecemeal, by the handlers that thought of them:

| Route | CSP | nosniff | Referrer-Policy | Cache-Control | Framing |
|---|---|---|---|---|---|
| UI pages (`ui.rs` `secure`) | strict | ✓ | `same-origin` | `no-cache` | `DENY` and `frame-ancestors 'none'` |
| UI hashed files | | ✓ | | `immutable` | |
| Login pages (`auth/login.rs`) | `default-src 'none'` | | `no-referrer` | `no-store` | through the CSP |
| API JSON | | | | `no-store` only on `/sessions` and the event streams | |
| Blob GET (`blobs.rs`) | | | | | |
| OIDC discovery and JWKS | | | | `public, max-age` | |

HSTS is sent nowhere, even when the server serves https itself.

Some API answers show a secret once (a new token, a CLI sign-in code), and nothing stops the browser's or a shared cache from keeping them. Run and log URLs name orgs, projects and branches, and nothing stops a browser from sending them to other sites as the `Referer`.

Blob downloads send no `Content-Type` and no `nosniff`, so a browser would sniff the bytes, and a blob that looks like HTML would run as a page on the server's origin, with the signed-in user's cookies. Only runners get blob URLs today, so this can't be exploited yet. It can the day job files are downloadable in a browser.

Nothing in Hod is meant to be embedded or opened by another site: there are no badges, sign-in uses redirects, and the UI's only `window.open` uses `noopener`.

### Prior art

| | HSTS | Referrer-Policy | API Cache-Control |
|---|---|---|---|
| GitHub | 1 year, `includeSubdomains; preload` | `origin-when-cross-origin`, stricter on some pages | `private` or `no-cache` |
| GitLab (Omnibus NGINX) | on with https: 2 years, `includeSubdomains` off; `hsts_max_age = 0` turns it off | `strict-origin-when-cross-origin` | `no-store` on the API |
| Grafana | off by default; 1 day when on; only over https | none | none |
| Gitea, Forgejo | left to the proxy | none | `no-store` on private pages |
| OWASP REST cheat sheet | | | `no-store` on every API response, plus `nosniff` and `frame-ancestors 'none'` |

GitLab's docs warn that a proxy adding its own HSTS next to GitLab's sends two headers; turning GitLab's off is the fix. Browsers ignore HSTS over plain http (RFC 6797, section 8.1), so the public scheme is enough to decide.

### Decisions (2026-12-03)

1. **HSTS whenever `HOD_PUBLIC_URL` is https**, so it also covers TLS that ends at a proxy, with `max-age=31536000` (1 year). No `includeSubDomains` or `preload`: a self-hosted server shouldn't decide for other hosts on its domain, and an operator who wants them sets them at their proxy.
2. **`Cache-Control: no-store` on all of `/api`**, unless the response set its own.
3. **`Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Resource-Policy: same-origin`** on every response.
4. **On every response:** `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin`, `Content-Security-Policy: default-src 'none'; frame-ancestors 'none'` and `X-Frame-Options: DENY`. A header the handler already set is kept, so the UI's and the login pages' CSPs, the login pages' `no-referrer`, and the OIDC and UI-file cache headers win.
5. **Blobs** are served as `application/octet-stream`, with `Content-Disposition: attachment` and `Content-Security-Policy: sandbox`.

### Settings

| Variable | File | Default | |
|---|---|---|---|
| `HOD_HSTS_MAX_AGE` | `hsts_max_age` | `365d` | HSTS `max-age`, a duration such as `30d`; `0` turns HSTS off. Sent only when `HOD_PUBLIC_URL` is https |

### How it works

`headers.rs`:

- `Headers::new(public_url, max_age)` builds the HSTS value once: `max-age=N` when the public URL is https and the age isn't 0, else none.
- `layer`, an axum middleware like `limits::rate::layer`, notes whether the path starts with `/api/`, runs the request, and adds each header to the response with `entry(..).or_insert(..)`, so a handler's own value stays. `/api/` responses also get `no-store`.
- In `lib.rs::router` it sits outside the rate limit and the request limits, so their 429s and 503s get the headers too, and inside the trace span.
- `ui.rs` `secure` also sets COOP itself, next to its CSP.
- The hod-runner download (`/api/v1/runner-downloads/{target}`) is public and changes only with the server, so it sets `public, max-age=300` instead of the API's `no-store` (review, 2026-12-03).
- In the file, `hsts_max_age` takes a bare `0` as well as a duration string.
- `blobs::get` sets the three blob headers, its CSP as `sandbox` plus the default one, and `Cache-Control: private, no-store` (a signed URL is for one caller). Runners ignore them. S3 blobs are fetched from the bucket directly and never pass through the server, so they aren't covered: the bucket's own settings decide.

### Tests

- Unit (`headers.rs`): `Headers::new` with an https URL, an http URL and an age of 0; the layer on a small router: an `/api/` response gets every header and `no-store`, any other gets them without `no-store`, a handler's own CSP and `Cache-Control` stay, HSTS only when set.
- Config: the default, `0`, other durations, a bad value naming the variable, the file value.
- Integration (`tests/it/server.rs`), one table over every route group: health check, an API answer, a 401, an unknown API path, a UI page, the OIDC discovery document, a blob with a bad signature, and a 429 from the rate limit. Each has nosniff, Referrer-Policy, COOP, CORP and `frame-ancestors 'none'`; the API ones have `no-store`; the UI page keeps its own CSP, and OIDC its `public, max-age`.
- Over TLS, HSTS is `max-age=31536000`; over plain http there is none.
- A blob download is `application/octet-stream`, `attachment`, `sandbox`.

### Docs

`docs/content/self-hosting/configuration.md`: `HOD_HSTS_MAX_AGE`, and a "Security headers" section with what every response carries, and that a proxy in front shouldn't add its own HSTS as well, or else set `HOD_HSTS_MAX_AGE=0`.

### Not in this issue

- A tighter, per-route CSP for the UI: it already has its own.
- `includeSubDomains` and `preload`: a choice for the operator's proxy.
- `Cross-Origin-Embedder-Policy`: it would break nothing today, but adds nothing without a need for cross-origin isolation.
- Status badges, which other sites embed: a badge route will set CORP `cross-origin` itself.
- Headers on S3 blob downloads.

### Sources

- [OWASP HTTP Headers Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/HTTP_Headers_Cheat_Sheet.html)
- [OWASP REST Security Cheat Sheet: security headers](https://cheatsheetseries.owasp.org/cheatsheets/REST_Security_Cheat_Sheet.html#security-headers)
- [OWASP Secure Headers Project](https://owasp.org/www-project-secure-headers/)
- [GitLab: NGINX settings (HSTS, Referrer-Policy)](https://docs.gitlab.com/omnibus/settings/nginx.html)
- [Grafana: configuration, `[security]`](https://grafana.com/docs/grafana/latest/setup-grafana/configure-grafana/#security)
- [RFC 6797: HTTP Strict Transport Security](https://www.rfc-editor.org/rfc/rfc6797)
- [web.dev: security headers quick reference](https://web.dev/articles/security-headers)

## 7. Outbound SSRF guard (KIL-183)

### The problem

The server makes requests of its own. Most go to URLs an admin set, but one goes wherever an org member says:

| Outbound call | Who sets the URL | At risk |
|---|---|---|
| **Repository fetch** (`git/fetch.rs`, gix): the pipeline file, when a run is triggered or a schedule fires | **any org Member**: `POST /api/v1/orgs/{org}/runs` with any `repo_url` creates the project and fetches it; schedules re-fetch the stored URL | **yes** |
| Forge APIs (GitHub, Forgejo, GitLab) | admin config | not yet: per-org forges come with KIL-44 |
| OIDC and GitHub sign-in | admin config | not yet: per-org IdPs come with KIL-44 |
| Git proxy upstream | the job's `repo_url`, only when it starts with a configured forge's URL | no |
| Component registries (`hod-oci`) | only repositories the policy's `sources` allow (admin) | no |
| Sigstore trust root | fixed URLs | no |

Fetch errors go back to the caller verbatim, in the 422. So a member can point a trigger at `https://10.0.0.5:6443/x`, or any address and port, and read the answer: "connection refused", a TLS error and a timeout each read differently, which makes a port scanner of the server's network. Only https is allowed by default (`HOD_GIT_PROTOCOLS`) and gix refuses https→http redirects, so plain-http services such as cloud metadata are hard to reach, but internal https services (the Kubernetes API, Vault) are not. And gix follows the first redirect under its own policy.

### Prior art

| | Default | Refused | Exceptions | Redirects, DNS rebinding, proxies |
|---|---|---|---|---|
| GitLab (webhooks and integrations) | local network blocked | "Private network addresses, including `127.0.0.1`, `::1`, `0.0.0.0`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, and IPv6 site-local (`fec0::/10`)", and the instance's own address. **Cloud metadata is always blocked**, even with the local network allowed, and "cannot be lifted through the allowlist" (since 19.5): `169.254.169.254` (`metadata.google.internal`), `fd00:ec2::254`, `100.100.100.200`, `192.0.0.192` | an allowlist of IPs, CIDRs and domains, with ports, no wildcards; optionally "block all requests, except for" the allowlist | rebinding protection on by default |
| Forgejo `[webhook] ALLOWED_HOST_LIST` | `external`: "A valid non-private unicast IP" | anything not listed | keywords `loopback` (`127.0.0.0/8`, `::1/128`, `localhost`), `private` (RFC 1918, `FC00::/7`, `100.64.0.0/10`), `external`, `*`; CIDRs; wildcard hosts (`*.example.com`) | |
| Forgejo `[migrations]` (also pull and push mirrors) | public only | private addresses, unless `ALLOW_LOCALNETWORKS` | `ALLOWED_DOMAINS`, `BLOCKED_DOMAINS` (wildcards); `ALLOW_LOCALNETWORKS` "will be ignored" for an allowed domain | |
| Gitea `[security] ALLOWED_HOST_LIST`, `EGRESS_MODE` | `lax`: "requires addresses to be allowed only if they are in private ranges, it allows all public ones"; `strict` "requires an explicit allow of all addresses" | "Reserved addresses like link-local and cloud metadata are denied" | keywords `loopback`, `private` (RFC 1918, `FC00::/7`, CGNAT); CIDRs; names match the host and its subdomains; ports. `[migrations]` (migrations and mirrors) has its own `ALLOWED_HOST_LIST` and `BLOCKED_HOST_LIST` | "enforced on direct connections only. When an HTTP proxy is configured, restricting the proxied target is the proxy server's responsibility" |
| Mastodon | private blocked | its own list | `ALLOWED_PRIVATE_ADDRESSES` | four CVEs in 2026, each a missed form of a private address: an incomplete list (CVE-2026-22245, CVE-2026-46348), IPv4-mapped addresses on old Rubies (CVE-2026-47389), IPv4-compatible addresses (CVE-2026-72916); `::` was reported too |
| GitBucket (CVE-2026-13540) | clone URLs fetched internal addresses | fixed with "Block sending to private addresses" | an IP allowlist | |
| Smokescreen (Stripe's egress proxy) | public addresses only | `deny-range` adds | `allow-range` | two deny-list bypass CVEs (CVE-2022-24825, CVE-2022-29188) |

The lessons:

- **Check the address connected to, not the URL.** A name checked once and resolved again at connect time can resolve differently the second time (DNS rebinding).
- **Check every form of an address.** Mastodon's CVEs all came from forms its list missed: `::`, IPv4-mapped, IPv4-compatible, and ranges left out. The safe list is the IANA special-purpose registries' "globally reachable: false", with the IPv4 inside every IPv6 form that embeds one.
- **Redirects are new URLs.** A check on the first URL alone is undone by a client that follows a redirect. A redirect to an IP literal also skips any check done in the resolver (below).
- **Metadata is never wanted.** GitLab refuses it even when the admin allowed the local network.
- **With a proxy, the proxy decides** (Gitea): the client only sees the proxy's address.

### Decisions (2026-12-03)

1. **Member-supplied URLs only.** Today that's the repository fetch, for URLs not under a configured forge's URL. The guard is a crate of its own, so KIL-44's per-org forges and IdPs can use it. Admin-set URLs stay trusted.
2. **One allowlist setting**, empty by default: `HOD_OUTBOUND_ALLOW`, with CIDRs, addresses, host names and the keyword `private_ranges` (the one `HOD_TRUSTED_PROXIES` takes: loopback, RFC 1918, `fc00::/7`; not link-local, CGNAT or metadata). Repositories under a configured forge's URL are always allowed. Cloud metadata is always refused, as in GitLab: `169.254.169.254`, `fd00:ec2::254`, `100.100.100.200`, `192.0.0.192`.
3. **No redirects** on guarded fetches.
4. **A fixed text for refusals.** Other fetch errors keep their detail: with non-public addresses refused, they only describe public hosts.

### Settings

| Variable | File | Default | |
|---|---|---|---|
| `HOD_OUTBOUND_ALLOW` | `outbound_allow = [...]` | none | Addresses, CIDRs and host names that member-supplied repository URLs may reach although they aren't public, comma-separated in the variable; `private_ranges` adds `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `::1/128`, `fc00::/7` |

- A host name matches exactly, ignoring case; no wildcards. Its addresses then pass, whatever they are, except metadata.
- A bad entry is a start-up error naming the variable and the entry.

### How it works

A new crate, `hod-egress` (Apache-2.0: hod-git, which the CLI links, depends on it):

- `is_global(IpAddr)`: false for every range the IANA IPv4 and IPv6 special-purpose registries mark "globally reachable: false", and for `0.0.0.0/8`, `::`, `::1`, multicast, broadcast, CGNAT `100.64.0.0/10`, benchmarking `198.18.0.0/15`, the documentation ranges, `240.0.0.0/4`, `fe80::/10`, `fc00::/7` and `fec0::/10`. The IPv4 inside IPv4-mapped `::ffff:0:0/96`, IPv4-compatible `::/96`, NAT64 `64:ff9b::/96` and `64:ff9b:1::/48`, 6to4 `2002::/16` and Teredo `2001::/32` is taken out and checked too.
- `METADATA`, refused in every form, allowlisted or not.
- `Policy`: the parsed setting. `allows_addr(ip)`: never metadata; otherwise global or in an allowed CIDR. `allows_host(name)`: an allowlisted name.
- `Refusal`, whose text is fixed: "`{host}` resolves to an address Hod doesn't fetch from (private, loopback or link-local); see HOD_OUTBOUND_ALLOW".
- `Guard`: a `Policy` and a note of the last refusal, cheap to clone.
  - `check_url(&Url)`: an IP-literal host must pass `allows_addr`. hyper-util skips the resolver for IP literals, so they're checked here. `url::Url` normalizes `2130706433`, `0x7f.1` and the like to `127.0.0.1`, as reqwest sees them.
  - `impl reqwest::dns::Resolve`: looks the name up and keeps only the addresses the policy allows (an allowlisted name keeps all but metadata). With none left it notes the refusal and fails. reqwest connects to exactly the addresses returned, so the address checked is the address used, and rebinding gains nothing.

In hod-git, `Http` gets an optional guard. With one, gix's reqwest client gets it as its `dns_resolver` (through `configure_client`), and redirects are off (`FollowRedirects::None`): gix puts its own redirect policy back after `configure_client`, so it has to be set in gix's options.

In `git/fetch.rs`, `Git::guarded(guard)` sets it, and `trigger.rs` passes one when the URL isn't on a configured forge (`on_forge` is `None`), for runs and for schedule checks. `check_url` runs the guard's `check_url` on http(s) URLs. Each fetch gets a fresh guard, so its refusal note is its own; when a connect, ref listing or fetch fails and the guard noted a refusal, the error is the refusal's fixed text, not gix's.

With `HTTPS_PROXY` set, the resolver sees the proxy's name, not the target's, so the proxy decides, as in Gitea. reqwest resolves the proxy's name through the guard too, so config adds the names in `HTTPS_PROXY`, `HTTP_PROXY` and `ALL_PROXY` (either case) to the policy's allowed names; an IP-literal proxy skips the resolver (review, 2026-12-03). The docs say so.

`file://` URLs, which only `HOD_GIT_PROTOCOLS=file` allows (tests use it), run git-upload-pack on the server and aren't guarded; the docs warn against allowing `file` on a shared server.

### Tests

- Unit (`hod-egress`): an address table with one sample per registry range; the Mastodon forms `::`, `::ffff:127.0.0.1`, `::127.0.0.1`, `64:ff9b::7f00:1`, `2002:7f00:1::`; Teredo around a private address; `0.0.0.0`, `100.64.0.1`, `198.18.0.1`, `169.254.169.254`; public samples pass. Metadata refused with `0.0.0.0/0` or `private_ranges` allowed. Allowlist CIDR, address and name matches. A proptest: an IPv4 address, IPv4-mapped and in NAT64, is global in all three or none. `check_url` on `https://2130706433/`, `https://[::ffff:7f00:1]/`, `https://0x7f.1/`. The resolver refuses `localhost` and notes it, and resolves it with `127.0.0.0/8` allowed.
- Unit (`fetch.rs`): a guarded `Git` with an empty policy gets the fixed text for `https://127.0.0.1:<port>/x` (the literal check) and `http://localhost:<port>/x` (the resolver).
- Config: the default is empty; CIDRs, names, `private_ranges`; a bad entry names the variable; the file value.
- Integration (`tests/it/`): a trigger at a local http repository with no allowlist is a 422 with the fixed text, and the repository's server sees no connection; with `127.0.0.0/8` allowed it is fetched; a `302` to another local URL fails, and the second server sees no request. The test harness allows `127.0.0.0/8` and `::1` by default, since tests fetch from local servers that aren't configured forges.

### Docs

`docs/content/self-hosting/configuration.md`: `HOD_OUTBOUND_ALLOW`, and an "Outbound requests" section: repository URLs not on a configured forge must resolve to public addresses and follow no redirects; metadata is never fetched; how to allow a LAN git host (`HOD_OUTBOUND_ALLOW=git.lan,10.1.0.0/16`, or `private_ranges`); with `HTTPS_PROXY` set, the proxy decides.

### Not in this issue

- Guarding admin-set clients (forges, sign-in, registries, Sigstore).
- A strict mode, where only the allowlist may be reached (Gitea's `EGRESS_MODE=strict`).
- Outbound webhooks: Hod has none yet.
- Runners' own clones: they run on the runner's network, which the job already reaches.
- KIL-44's per-org forges and IdPs using the guard: a follow-up on that issue.

### Sources

- [GitLab: Filtering outbound requests](https://docs.gitlab.com/security/webhooks/)
- [Forgejo: configuration cheat sheet, `[webhook]` and `[migrations]`](https://forgejo.org/docs/latest/admin/config-cheat-sheet/)
- [Gitea: configuration cheat sheet, `[security]` and `[migrations]`](https://docs.gitea.com/administration/config-cheat-sheet)
- [Mastodon CVE-2026-22245](https://osv.dev/vulnerability/CVE-2026-22245), [CVE-2026-72916](https://osv.dev/vulnerability/CVE-2026-72916), [CVE-2026-47389](https://osv.dev/vulnerability/CVE-2026-47389)
- [GitBucket CVE-2026-13540](https://www.sentinelone.com/vulnerability-database/cve-2026-13540/)
- [Smokescreen](https://github.com/stripe/smokescreen)
- [IANA IPv4 special-purpose address registry](https://www.iana.org/assignments/iana-ipv4-special-registry/iana-ipv4-special-registry.xhtml), [IPv6](https://www.iana.org/assignments/iana-ipv6-special-registry/iana-ipv6-special-registry.xhtml)
- [RFC 6890: special-purpose IP address registries](https://www.rfc-editor.org/rfc/rfc6890)

## 8. Security policy (KIL-186)

### The problem

Someone who finds a vulnerability in Hod has no private way to report it: there's no `SECURITY.md` in the repository and no `security.txt` on Hod's sites. Reports would arrive as public issues, or not at all. Both are expected of a public server project, and the repository goes public soon.

### Prior art

| | Channel | Times promised | Supported | security.txt |
|---|---|---|---|---|
| Gitea | GitHub private advisories only; "reports sent by mail are not accepted" | none | the latest major release and `main` | gitea.com: Contact and Policy point at SECURITY.md, no Expires (not valid RFC 9116) |
| Forgejo / Codeberg | `security@forgejo.org`, PGP key | | | codeberg.org: PGP-signed, Contact, Encryption, Policy, Expires; comments send instance problems to its admins |
| Tokio | `security@tokio.rs`, then a GitHub advisory and RustSec | none | | |
| github.com | HackerOne | | | Contact, Policy, Canonical, Expires about a year ahead |
| OpenSSF maintainer guide | private reporting on the forge **and** an email address; link SECURITY.md from the README | acknowledge in 1–2 days; disclosure deadlines are a starting point (CERT/CC 45 days, Google 90) | | |

RFC 9116: `Contact` and `Expires` are required. `Expires` should be less than a year ahead. The file lives at `/.well-known/security.txt` over HTTPS as `text/plain; charset=utf-8`, applies to that host only, and is recommended to be OpenPGP-signed with a `Canonical` field.

### Decisions (2026-12-03)

1. **Two channels:** GitHub private vulnerability reporting first, `security@hod.sh` as the fallback for reporters without a GitHub account (OpenSSF). The mailbox is Cloudflare Email Routing to the maintainer.
2. **Times:** acknowledge within 3 working days, and fix and publish a GitHub Security Advisory (CVE from GitHub's CNA) within 90 days. Hard cases can agree a different date. The reporter is credited unless they decline. One maintainer can't promise OpenSSF's 1–2 days.
3. **security.txt on docs.hod.sh, generated at build time** (`docs/scripts/security-txt.mjs`), with `Expires` 180 days after the build. Every deploy renews it. A site that goes 6 months without a deploy lets it lapse, which honestly says nobody is looking after it. Not signed: renewing on every build would need the signing key in the build.
4. **Self-hosted servers serve no security.txt.** Their admin is the contact for their install. The docs say so, and admins can serve their own at the proxy.
5. **No bounty, no PGP key.** Good-faith research that follows the policy is welcome.

### Built

- `SECURITY.md` at the root, linked from the README and the self-hosting quick start.
- `docs/scripts/security-txt.mjs`, run after `rspress build`, writes `doc_build/.well-known/security.txt`. `headers.mjs` gives it `text/plain; charset=utf-8`.

### Not in this issue

- hod.sh's own security.txt: it comes with the landing page.
- app.hod.sh's: it comes when that server goes up.
- Turning on private vulnerability reporting for hod-ci/hod, and the `security@hod.sh` route: settings, done by hand once the repository is transferred.

### Sources

- [RFC 9116: security.txt](https://www.rfc-editor.org/rfc/rfc9116)
- [OpenSSF: guide to coordinated vulnerability disclosure for open source maintainers](https://github.com/ossf/oss-vulnerability-guide/blob/main/maintainer-guide.md)
- [GitHub: configuring private vulnerability reporting for a repository](https://docs.github.com/en/code-security/security-advisories/working-with-repository-security-advisories/configuring-private-vulnerability-reporting-for-a-repository)
- [Gitea SECURITY.md](https://github.com/go-gitea/gitea/blob/main/SECURITY.md), [gitea.com security.txt](https://gitea.com/.well-known/security.txt)
- [Codeberg security.txt](https://codeberg.org/.well-known/security.txt)
- [Tokio SECURITY.md](https://github.com/tokio-rs/tokio/blob/master/SECURITY.md)
- [github.com security.txt](https://github.com/.well-known/security.txt)
