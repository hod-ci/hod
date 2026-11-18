# 0001. Protobuf for the IR and API, with Buf and Connect

**Status:** Accepted · **Date:** 2026-11-18

## Context
Every pipeline source (YAML, the TypeScript SDK) compiles to one IR that the engine, cache, UI, AI layer and policy checks consume. The CLI, runners and UI also need a typed API. The expression language ([0002](0002-cel-expressions.md)) needs a type system to check against.

Alternatives considered: JSON Schema with hand-written types, REST + OpenAPI, TypeSpec, Smithy, and plain `protoc`. Smithy and the OpenAPI-based options lose CEL's native type checking, which works on protobuf types. Plain `protoc` has no lint or breaking-change checks.

## Decision
- The IR and the API are defined in protobuf (`proto/kiln/v1/`).
- **Buf CLI** for code generation, lint, formatting and breaking-change detection, with **local plugins only**. No Buf Schema Registry or remote plugins, so builds work offline. Rust code comes from `protoc-gen-buffa` and `protoc-gen-connect-rust`, pinned like the other dev tools.
- **Connect** for RPC: `connectrpc` (connect-rust) on the server, runner and CLI, `connect-es` in TypeScript ([0007](0007-rust.md)). Connect also speaks gRPC and gRPC-Web, and its unary calls work with curl and plain HTTP tools.
- **protovalidate** for validation rules on IR and API messages. Its rules are CEL, the same language as pipeline expressions. In Rust this is not settled: Buf has no Rust release yet, so the choice is between the community `protovalidate-buffa` (which fits connect-rust's buffa) and waiting for Buf's own.
- **protobuf-es** for TypeScript types in the SDK and UI.
- CI runs `buf lint`, `buf format` and `buf breaking --against '.git#branch=main'`.

## Consequences
- CEL type-checks expressions directly against the proto types, using the descriptor image from `buf build`. The IR stores each expression's source and result type ([0002](0002-cel-expressions.md)).
- Breaking changes to the IR or runner protocol are caught before merge, which matters because servers and runners will run mixed versions.
- The same validation rules run in Rust and TypeScript, once a Rust protovalidate implementation is chosen.
- Buf is a single vendor, but lock-in is low: `.proto` files are standard, Buf supports `protoc` as a compiler, and we don't use the BSR.
- The public API is RPC-style (Connect), not resource-oriented REST. If users ask for REST, generate OpenAPI from the protos rather than switching schema languages.
- JSON Schema for editor support has to be generated from the protos.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), section 2.
