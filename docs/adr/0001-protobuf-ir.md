# 0001. The pipeline IR is protobuf

**Status:** Accepted · **Date:** 2026-11-18

## Context
Every pipeline source (YAML, the TypeScript SDK) compiles to one IR that the engine, cache, UI, AI layer and policy checks consume. The IR could be protobuf or Go structs described by JSON Schema. The expression language ([0002](0002-cel-expressions.md)) needs a type system to check against.

## Decision
The IR is defined in protobuf (`proto/kiln/v1/`), versioned like the rest of the API.

## Consequences
- CEL type-checks expressions directly against the proto types, and checked expressions are stored in the IR as `CheckedExpr` protos.
- The TypeScript SDK and the UI get generated types for free.
- Schema changes follow protobuf compatibility rules, which is stricter than JSON but safer for a versioned format.
- JSON Schema for editor support has to be generated from the protos rather than hand-written.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), section 2.
