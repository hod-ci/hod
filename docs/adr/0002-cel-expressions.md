# 0002. CEL is the expression language

**Status:** Accepted · **Date:** 2026-11-18

## Context
Pipelines need conditions (`if:`) and computed values. GitHub's `${{ }}` language is the most-cited pain in GitHub Actions: a one-off syntax with no real ternary, no list operations, no ahead-of-time type checking, and a script-injection hole when values are pasted into shell text. The candidates were GitHub-style expressions, CEL, expr-lang and Starlark.

Kiln is written in Rust ([0007](0007-rust.md)). The Rust CEL crate (`cel`, cel-rust 0.16) parses and evaluates spec-conformant CEL, with the `strings` and `bindings` extensions and evaluation limits. It has no type checker, though: it declares almost no result types, declares no operators, and can't read protobuf types. We built both alternatives in a proof of concept (`poc/cel-check`, removed once `kiln-cel` replaced it; last present at commit bf1f131). One was a checker written in Rust on cel-rust's syntax tree. The other was cel-go's checker compiled to WebAssembly and run in `wasmtime`. Both caught the same 14 planted mistakes and gave the same types for every example expression.

## Decision
- Expressions are [CEL](https://github.com/cel-expr/cel-spec) with the `strings` and `bindings` extensions. We use only the spec and those standard extensions, with no implementation-specific functions or behaviour, so every CEL implementation agrees on Kiln expressions.
- `if:` and `vars:` are always CEL; other fields use `${{ ... }}`.
- Contexts (`event`, `jobs`, `matrix`, `vars`) are protobuf types, so expressions are type-checked when the pipeline compiles.
- **Checking:** cel-go's checker, compiled to WASI (`GOOS=wasip1`) and run in `wasmtime`. It loads Kiln's protobuf descriptors and returns each expression's result type, its errors and a cost estimate. The server and the CLI (`kiln validate`, `kiln plan`) are the only places that type-check.
- **Evaluation:** cel-rust, with an iteration limit and a deadline per evaluation.
- Pipelines are rejected at compile time when an expression's estimated cost is too high. Evaluation is also bounded at run time.
- `${{ }}` is not allowed inside `run:` text. Values reach scripts only through `env:`.
- The IR stores each expression's source text and checked result type (`Expr.source`, `Expr.result_type`), not cel-go's `CheckedExpr`, because cel-rust evaluates from source.

## Consequences
- Typos and type errors fail before a run starts, using Google's reference checker. `kiln plan` can show which jobs would run for an event without executing anything.
- The TypeScript SDK and the UI evaluate expressions with a JS CEL implementation but don't type-check. They get diagnostics from the server's API, so they never accept what the server rejects.
- Untrusted PR configs can be evaluated safely on the server.
- CEL is already the policy language in Kubernetes, Envoy and Kyverno, which keeps the option of using it for Kiln policies too.
- Checking and evaluation use different implementations, so they can disagree. We run the cel-spec conformance suite against cel-rust and report gaps upstream. Sticking to standard CEL keeps the shared surface small.
- The checker module (18.7 MB) is embedded uncompressed in every binary that compiles pipelines; binary size matters less than build and start time. wasmtime compiles it on first use (about 2 s) and caches the result in the user's cache directory; after that it loads in about 1 ms, starts in about 8 ms, and checks an expression in about 1 ms. Building it needs Go, or a prebuilt module in `KILN_CELCHECK_WASM`.
- The cost limit is 1,000,000 cel-go cost units, with lists and maps assumed to hold up to 10,000 items and strings up to 64 KiB. Events with larger values must be rejected before evaluation.
- cel-rust has no partial evaluation. Conditions are evaluated with `jobs` undeclared; because CEL's `&&` and `||` absorb errors, a result that depends on `jobs` comes back as an undeclared reference, which Kiln reads as "unknown until the job finishes".
- In-process fallback: if the module becomes a problem, the Rust checker from the proof of concept (about 640 lines) covers the same checks, with better error messages but no cost estimate.
- Costs: strict numeric types, no string interpolation, unfamiliar macro syntax (`list.exists(x, ...)`). We offset these with the extensions, good errors and editor support.
- Rejected: expr-lang (nicer syntax, but Go-only, no spec, and a second type model next to the proto IR); Starlark (too much power for conditions; real logic belongs in the SDK); `cel-cxx` (Google's C++ checker through FFI, which brings a C++ toolchain into every build); cgo bindings to cel-go (two runtimes in one process, and cross-compiling with both toolchains); Cedar (type-checked against a schema, but built around authorization requests, not general conditions); Rego (no static types).

See [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 2 and 3.
