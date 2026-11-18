# 0001. Protobuf for the IR and API, with Buf and Connect

**Status:** Accepted · **Date:** 2026-11-18

## Context
Every pipeline source (YAML, the TypeScript SDK) compiles to one IR that the engine, cache, UI, AI layer and policy checks consume. The CLI, runners and UI also need a typed API. The expression language ([0002](0002-cel-expressions.md)) needs a type system to check against.

Alternatives considered: JSON Schema with Go structs, REST + OpenAPI (Huma, oapi-codegen), TypeSpec, Smithy, and plain `protoc`. Smithy was ruled out because its Go server side is unimplemented. OpenAPI-based options lose CEL's native type checking. Plain `protoc` has no lint or breaking-change checks.

## Decision
- The IR and the API are defined in protobuf (`proto/kiln/v1/`).
- **Buf CLI** for code generation, lint, formatting and breaking-change detection, with **local plugins only**. No Buf Schema Registry or remote plugins, so builds work offline.
- **Connect** for RPC: `connect-go` on the server, `connect-es` in TypeScript. Connect also speaks gRPC and gRPC-Web, and its unary calls work with curl and plain HTTP tools.
- **protovalidate** for validation rules on IR and API messages. Its rules are CEL, the same language as pipeline expressions.
- **protobuf-es** for TypeScript types in the SDK and UI.
- CI runs `buf lint`, `buf format` and `buf breaking --against '.git#branch=main'`.

## Consequences
- CEL type-checks expressions directly against the proto types; checked expressions are stored in the IR as `CheckedExpr` protos.
- Breaking changes to the IR or runner protocol are caught before merge, which matters because servers and runners will run mixed versions.
- The same validation rules run in Go and TypeScript.
- Buf is a single vendor, but lock-in is low: `.proto` files are standard, Buf supports `protoc` as a compiler, and we don't use the BSR.
- The public API is RPC-style (Connect), not resource-oriented REST. If users ask for REST, generate OpenAPI from the protos rather than switching schema languages.
- JSON Schema for editor support has to be generated from the protos.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), section 2.
