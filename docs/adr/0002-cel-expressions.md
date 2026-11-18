# 0002. CEL is the expression language

**Status:** Accepted · **Date:** 2026-11-18

## Context
Pipelines need conditions (`if:`) and computed values. GitHub's `${{ }}` language is the most-cited pain in GitHub Actions: a one-off syntax with no real ternary, no list operations, no ahead-of-time type checking, and a script-injection hole when values are pasted into shell text. The candidates were GitHub-style expressions, CEL, expr-lang and Starlark.

## Decision
- Expressions are [CEL](https://github.com/google/cel-go) with the `strings` and `bindings` extensions.
- `if:` and `vars:` are always CEL; other fields use `${{ ... }}`.
- Contexts (`event`, `jobs`, `matrix`, `vars`) are protobuf types, so expressions are type-checked when the pipeline compiles.
- Evaluation has a cost limit.
- `${{ }}` is not allowed inside `run:` text. Values reach scripts only through `env:`.

## Consequences
- Typos and type errors fail before a run starts. `kiln plan` can show which jobs would run for an event without executing anything.
- CEL has a spec and conformance tests, so the TypeScript SDK and the UI can evaluate expressions like the Go server does.
- Untrusted PR configs can be evaluated safely on the server.
- CEL is already the policy language in Kubernetes, Envoy and Kyverno, which keeps the option of using it for Kiln policies too.
- Costs: strict numeric types, no string interpolation, unfamiliar macro syntax (`list.exists(x, ...)`). We offset these with the extensions, good errors and editor support.
- Rejected: expr-lang (nicer syntax, but Go-only, no spec, and a second type model next to the proto IR); Starlark (too much power for conditions; real logic belongs in the SDK).

See [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 2 and 3.
