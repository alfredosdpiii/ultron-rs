# ultron-rattle

Clean-room rewrite of `ultron-rs` targeting [Anthropic Rattle](https://github.com/anthropics/rattle)
(x86-64-v3 Linux, Rust-dialect `.rs` sources for automatic memory-safety proofs plus `.rt` / AnTT
proof modules for critical state machines).

See `../RATTLE_REWRITE_PLAN.md` for the full 7-phase architecture, dependency replacement matrix,
and verification plan.

## Workspace Rules

Every library under `libs/` adheres to strict Rattle Rust-dialect compatibility:

1. `#![forbid(unsafe_code)]` across all pure-Rattle crates.
2. Zero external Cargo dependencies (`std` and workspace sibling crates only).
3. Zero procedural macros, zero `build.rs`, zero `include_bytes!`.
4. Zero mutually recursive generic trait methods (e.g., `JsonEncode`/`JsonDecode` instead of `serde`).
5. Under 400 functions per crate to stay far below AnTT's 3,000-generated-function ceiling.

## Running Tests Today (Rust 2024 Dev Harness)

Each Phase 1 library ships with both a Rattle `BUILD.bazel` target and a zero-dependency `Cargo.toml`
so tests and behavioral parity checks run immediately:

```bash
cargo test
```

## Building & Verifying with Rattle + Bazel

Once `bazelisk` (Bazel 9.3.1) and a bootstrapped checkout of `anthropics/rattle` exist at `../rattle`:

```bash
# One-time Rattle bootstrap (requires ~12+ cores, 32 GiB RAM, 4-6 hours)
git clone https://github.com/anthropics/rattle ../rattle
(cd ../rattle && ./bootstrap.sh)

# Fast compile & test
bazel test --config=fast //libs/...

# Full AnTT safety proof generation & verification
bazel build --config=verify //libs/...
```
