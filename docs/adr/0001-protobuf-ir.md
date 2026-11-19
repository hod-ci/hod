# 0001. Protobuf for the IR and the runner protocol; REST for the public API

**Status:** Accepted · **Date:** 2026-11-18 (last changed 2026-11-19: the public API is REST)

## Context
Every pipeline source (YAML, the TypeScript SDK) compiles to one IR that the engine, cache, UI, AI layer and policy checks consume. The CLI, runners and UI also need a typed API. For the API between the server and runners we considered tonic (gRPC), which needs HTTP/2 end to end. For the public API we first used Connect, then moved to REST before anything depended on it (2026-11-19). The expression language ([0002](0002-cel-expressions.md)) needs a type system to check against.

Alternatives considered for the IR: JSON Schema with hand-written types, REST + OpenAPI, TypeSpec, Smithy, and plain `protoc`. Smithy and the OpenAPI-based options lose CEL's native type checking, which works on protobuf types. Plain `protoc` has no lint or breaking-change checks.

## Decision
- The IR, the event and the runner protocol are defined in protobuf (`proto/kiln/v1/`).
- **The public API is REST and JSON, not protobuf** ([docs/design/rest-api.md](../design/rest-api.md)). It is what people and their scripts call, and the CI systems they know (GitHub, GitLab, Buildkite) and Rust infrastructure projects (Qdrant, Quickwit, Meilisearch, Restate) do the same: REST for the public API, protobuf between machines. The OpenAPI document is generated from the Rust handlers and types with utoipa, committed as `api/openapi.json`, and checked for breaking changes with `oasdiff`.
- **Buf CLI** for code generation, lint, formatting and breaking-change detection, with **local plugins only**. No Buf Schema Registry or remote plugins, so builds work offline. Rust code comes from `protoc-gen-buffa` and `protoc-gen-connect-rust`, pinned like the other dev tools.
- **Connect** for the runner protocol: `connectrpc` (connect-rust) on the server and runner ([0007](0007-rust.md)). Its unary calls run over HTTP/1.1, so runners work through corporate proxies, which tonic's gRPC (HTTP/2 only) would not.
- **protovalidate** for validation rules on IR and API messages. Its rules are CEL, the same language as pipeline expressions. In Rust this is not settled: Buf has no Rust release yet, so the choice is between the community `protovalidate-buffa` (which fits connect-rust's buffa) and waiting for Buf's own.
- **protobuf-es** for TypeScript types of the IR in the SDK. The UI gets API types from the OpenAPI document.
- CI runs `buf lint`, `buf format` and `buf breaking`, and `oasdiff breaking` for the REST API.

## Consequences
- CEL type-checks expressions directly against the proto types, using the descriptor image from `buf build`. The IR stores each expression's source and result type ([0002](0002-cel-expressions.md)).
- Breaking changes to the IR or runner protocol are caught before merge, which matters because servers and runners will run mixed versions.
- The same validation rules run in Rust and TypeScript, once a Rust protovalidate implementation is chosen.
- Buf is a single vendor, but lock-in is low: `.proto` files are standard, Buf supports `protoc` as a compiler, and we don't use the BSR.
- Two schema languages: protobuf for the IR and runner protocol, OpenAPI (from Rust types) for the public API. They meet where the API returns protobuf data, such as the event or IR, which it embeds as protobuf JSON.
- The young Connect crates are confined to the runner protocol, where we control both ends. If they disappoint, Connect's unary protocol is simple enough to serve from plain axum handlers.
- JSON Schema for editor support has to be generated from the protos.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), section 2.
