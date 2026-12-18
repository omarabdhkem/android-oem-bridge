# Testing Guide

This document describes how to validate `android-oem-bridge` locally.

## Validation gate (required before commit)

Run these commands from the workspace root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo bench --no-run
```

If a command cannot run, report the exact blocker and the closest validation performed (per `AGENTS.md`).

## What the tests cover

### `crates/translation-core`
- Unit tests for the ARM64 reference decoder (`arm64`), reference backend (`backend`), executable memory/W^X (`exec_mem`), persistent code cache (`code_cache`), SIMD/copy/CRC primitives (`simd_bridge`), and x86_64 emission (`x86_64`).
- Criterion benchmarks (compile-check via `cargo bench --no-run`): `translation_bench`.

### `crates/proxy-bridge`
- Unit tests for exported C ABI callback prototype (`oem_bridge_*`).
- NativeBridge ABI/ITF tests and an end-to-end NativeBridge load/translate/execute test (`tests/e2e_native_bridge.rs`).

## Useful commands

```sh
# Build
make build

# Format check
make fmt

# Lint (warnings denied)
make lint

# Tests
make test

# Bench compile-check
make bench

# Docs build
make doc

# Packaging input/layout check
make package-check
```
