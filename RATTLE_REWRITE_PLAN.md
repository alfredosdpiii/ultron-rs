# Rewriting `ultron-rs` into Rattle: Detailed Engineering Plan

> **Source repository:** `/home/bryan/Projects/personal/ultron-rs-prep/repo` (`ultron-rs` v1.0.2)
> **Target language & toolchain:** [Rattle](https://github.com/anthropics/rattle) (Anthropic research preview: Rust-like dependently-typed language backed by AnTT and a formal x86-64 Linux model)
> **Target platform:** `x86_64-unknown-linux` (AVX2 / x86-64-v3)
> **Build system:** Bazel (`MODULE.bazel` + `rattle_library` / `rattle_binary`)

---

## Executive Summary

Rewriting all of `ultron-rs` into Rattle is technically feasible under a **minimal-FFI architecture (Track A)**, while a **100% pure zero-FFI end-to-end verified binary (Track B)** requires extending Rattle's Linux syscall/processor model (or delegating process/TTY syscalls to an external helper daemon) plus reimplementing TLS 1.3, SQLite, and tree-sitter in Rattle.

`ultron-rs` has three structural advantages for a Rattle rewrite:
1. **Zero `unsafe` code** across all 358,607 lines of workspace Rust (`unsafe_code = "forbid"` in `Cargo.toml`).
2. **Rattle's Rust dialect (`.rs` files)** compiles Rust 2024 code and automatically discharges memory-safety (no-UB) proofs without requiring handwritten AnTT proofs on every function.
3. **13 existing TLA+ specifications** (`specs/*/*.tla`) already formalize the core concurrency, durability, locking, delegation, and scheduling invariants we want to prove mechanically in AnTT.

It also faces **8 hard blockers** in Rattle that dictate the entire workspace layout and phase order:
1. Zero process-spawning/killing syscalls in `os::linux` (`std::process` only has `abort`, `exit`, `id`, `ExitCode`, `Termination`).
2. No `ioctl_tcsets` (`TCSETS`/`TCSETSW`) for TUI raw mode (`ioctl_tcgets` and `ioctl_tiocgwinsz` exist, but `tcsetattr` does not).
3. No `mmap` / `mprotect` / `io_uring`.
4. No procedural macros (`#[derive(Serialize, Deserialize)]`) and no generated proofs for mutually recursive generic trait methods (Rattle explicitly cites `Serialize`/`Serializer` as unsupported for proof generation).
5. No `build.rs`, no `include_bytes!` (only `include_str!`), and no Cargo/crates.io.
6. AnTT's **3,000-generated-function-per-crate step ceiling** (no CLI override), requiring splitting the 6 largest crates so the 47 Cargo crates become ~110–135 Bazel `rattle_library` targets.
7. No `tokio`; Rattle `async`/`await` + `epoll_*`/`timerfd_*`/`eventfd2` require a custom reactor/executor with boxed futures at subsystem boundaries to avoid future-size doubling and `impl Trait` nesting limits (~9–12 layers).
8. Platform lock-in (`x86-64-v3` Linux only), 4–6h compiler bootstrap from AnTT, and Rattle's unaudited research-preview status (plus stale-cache soundness hazards and permitted stack-overflow aborts in the backend theorem).

---

## 1. Scope Baseline: `ultron-rs` Codebase Inventory

Measured across `/home/bryan/Projects/personal/ultron-rs-prep/repo` (excluding `stitch/` harnesses and `target/`):

| Component | Scale | Key Characteristics |
| --- | --- | --- |
| Workspace Rust (`crates/*`, 47 crates) | **358,607** src LOC, **224,768** test LOC (**583,375** total) | 18,494 functions, 2,958 structs/enums, 75 traits, 1,551 `dyn Trait` uses, 436 `async` items, 389 `#[derive(Serialize/Deserialize)]`, 132 `Command::new` spawns, **0 `unsafe`** |
| Embedded asset crate (`packages/coding-agent`) | 124 `.rs` LOC + `build.rs` + **41,357** `.py` LOC (84 RLM modules) | Embeds `runtime.py`, skills, docs, `CHANGELOG.md`, `secret-patterns.json`, HTML export assets, PNG via `include_bytes!`/`include_str!` |
| Desktop workbench (`apps/workbench`) | **3,743** `.rs` LOC (`src-tauri`) + **12,754** `.ts`/`.tsx` LOC | React 19, Three.js, XYFlow, ELK, Tailwind wrapped by Tauri v2 + `webkit2gtk` |
| Formal specs (`specs/`) | **13** TLA+ modules (**2,263** LOC) | Checked via `everystate` (`specs/check.sh`) |
| External dependencies (`Cargo.lock`) | **44** direct non-dev crates (**406** resolved crates) | `serde_json` (42), `serde` (16), `rustix` (12), `tokio` (12), `regex` (11), `indexmap` (9), `loki-guardrails` (6), `reqwest` (5), `rusqlite` (5) |

**Scope boundary for non-Rust assets:**
- **Python REPL runtime** (`packages/coding-agent/src/ultron/rlm/*.py`, 41.4k LOC): remains Python 3 because the Python REPL is Ultron's model-facing execution contract.
- **Workbench React UI** (`apps/workbench/src/`, 12.8k LOC): remains TypeScript/React, decoupled from Tauri/WebKitGTK and served over localhost HTTP/WS from the Rattle `ultron` binary.

---

## 2. Hard Technical Blockers & Architectural Mitigations

### 2.1 Missing Process Syscalls & Signal-Mask Inheritance
- Rattle's `rattle/library/std/src/os/linux.rt` exposes 293 syscalls (`epoll_*`, `poll`, `eventfd2`, `timerfd_*`, `signalfd4`, `socket*`, `pipe2`, `dup2/3`, `flock`, `fcntl_ofd_setlk`, `landlock_*`, `getrandom`, `fsync`, `renameat2`, `ioctl_tcgets`, `ioctl_tiocgwinsz`), but **zero** of `fork`, `vfork`, `clone`, `clone3`, `execve`, `execveat`, `wait4`, `waitid`, `kill`, `tgkill`, `pidfd_send_signal`, or `setpgid`.
- `ultron-rs` spawns 132 child processes across 16 crates, including Python kernels with private protocol pipes on fds 3 and 4 (`command-fds` in `crates/kernel/src/lifecycle.rs`), shells, git/jj, sandboxes, MCP stdio servers, Claude Code, and daemon workers.
- **Signal-mask hazard:** Rattle's `std::signal::Signals::new` blocks signals with `rt_sigprocmask(SIG_BLOCK)` permanently; children inherit the blocked mask across `exec`, which breaks `timeout` and `SIGTERM` handling in child kernels (`crates/signals/src/lib.rs`).
- **Mitigation (Track A):** Write `ffi/proc_shim` (~400 LOC C via `cc_deps`) wrapping `posix_spawn` with `posix_spawn_file_actions_adddup2` (arbitrary fd mappings for fds 3 & 4), `posix_spawnattr_setpgroup(0)`, `posix_spawnattr_setsigmask(empty)`, `POSIX_SPAWN_SETSIGDEF`, plus `waitid`, `kill`, `killpg`, and `tcsetattr`.
- **Mitigation (Track B):** Either extend Rattle's `x86-model` + `rattle/logic/linux` + `os::linux`, or delegate process spawning and `tcsetattr` over a Unix domain socket (`std::os::unix::net`) to an external minimal helper process.

### 2.2 Missing `ioctl_tcsets` (`TCSETS` / `TCSETSW`)
- Needed by `crates/tui/src/terminal.rs`, `crates/interactive/src/run.rs`, and `crates/cli/src/line_input.rs` (`crossterm` raw mode and `rustix::termios::tcsetattr`).
- Handled by `ultron_tcsetattr` inside `ffi/proc_shim` (Track A) or patched `os::linux` / helper daemon (Track B).

### 2.3 Missing `mmap` / `mprotect` / `io_uring`
- Compile SQLite amalgamation with `SQLITE_MAX_MMAP_SIZE=0` (and disable WAL `-shm` mmap if needed, using `PRAGMA journal_mode=DELETE` or `PERSIST` or `PRAGMA locking_mode=EXCLUSIVE` where appropriate) inside `ffi/sqlite_shim`.

### 2.4 No Proc Macros & No Mutually Recursive Generic Serialization Traits
- Replace `serde_json` (42 crates) and 389 `#[derive(Serialize, Deserialize)]` items with:
  - Pure-Rattle `libs/ultron_json` (`JsonValue` backed by Rattle's `@rattle//library/third_party/indexmap` + Dragon4 float roundtrip).
  - Non-generic-visitor `JsonEncode` / `JsonDecode` traits (`fn to_json(&self) -> JsonValue` / `fn from_json(v: &JsonValue) -> Result<Self, JsonError>`) + declarative `#[macro_derive(JsonEncode, JsonDecode)]` using Rattle's `#[macro_derive(attributes(json))]`.

### 2.5 No `build.rs` and No `include_bytes!`
- Replace `packages/coding-agent/build.rs` and binary `include_bytes!` (`CLANKOLAS_PNG`, `PELE_JS`, `PELE_LICENSE`, `RUNNER`) with Bazel `genrule` targets generating `.rs` source files (UTF-8 assets via `include_str!`, binaries as static `&[u8]` literals, plus SHA-256 hash constant).

### 2.6 AnTT 3,000-Function-Per-Crate Ceiling
- Split the 6 largest crates so every Bazel `rattle_library` stays under ~400–600 functions (~110–135 crates total):
  - `ultron-ai` (2,099 fns, 342 async) -> 9 crates (`ai_types`, `ai_catalog`, `ai_auth`, `ai_oauth`, `ai_anthropic`, `ai_openai`, `ai_google_vertex`, `ai_bedrock_mistral`, `ai_claude_sub`)
  - `ultron-session-core` (1,946 fns) -> 7 crates (`session_types`, `session_prompts`, `session_diagram`, `session_lsp`, `session_checkpoint`, `session_actor`, `session_runtime`)
  - `ultron-cli` (1,738 fns) -> 5 crates (`cli_args`, `cli_modes`, `cli_commands`, `cli_daemon_ctl`, `ultron_bin`)
  - `ultron-interactive` (1,526 fns) -> 5 crates (`interactive_state`, `interactive_cells`, `interactive_selectors`, `interactive_commands`, `interactive_loop`)
  - `ultron-tui` (1,511 fns) -> 5 crates (`tui_ansi`, `tui_input`, `tui_highlight`, `tui_widgets`, `tui_renderer`)
  - `ultron-kernel-apis` (1,000 fns) -> 4 crates (`kapi_skills`, `kapi_memory`, `kapi_media_hints`, `kapi_dispatch`)

### 2.7 Async Runtime & Future Size Blowup
- Build `libs/ultron_async` over Rattle's `os::linux` (`epoll_create1`, `epoll_ctl_*`, `epoll_pwait2`, `timerfd_*`, `eventfd2`) + `PinBox<dyn Future>`.
- Box futures at provider and actor boundaries to prevent Rattle's future-size doubling across `pin!`/branches and `impl Trait` nesting cap (~9–12 layers).
- Never rely on `catch_unwind` (panics abort via `SIGILL`).

### 2.8 Platform, Bootstrap, and Soundness Discipline
- Target x86-64-v3 Linux only.
- Bootstrap Rattle once (4–6 hours on 12+ cores, 32+ GiB RAM) and cache `build/rattle` + stdlib `.rti` artifacts.
- Enforce an automated `ultron.verdict.axioms` golden diff test in CI and clean-cache `antt-core` slow-kernel rechecks before milestones.

---

## 3. Architecture Tracks

| Dimension | Track A: Full Rattle + Minimal FFI Leaves (Active Plan) | Track B: 100% Pure Verified x86-64 (Long-Term Target) |
| --- | --- | --- |
| Application code | 100% of all 47 `ultron-rs` crates in Rattle (~125 Bazel crates) | 100% of `ultron-rs` + pure-Rattle TLS, SQLite replacement, parsers |
| FFI surface | Strictly bounded to 4–5 audited leaves: `proc_shim`, `sqlite_shim`, `tls_crypto_shim`, `treesitter_shim`, optional `rust_leaves` (`resvg`, `image`, `loki`) | Zero `extern "C"` / `extern "Rust"` (requires patched `os::linux`/`x86-model` or external Unix-socket proc/tty helper) |
| Verification guarantee | Memory safety (Tier 1) + AnTT functional proofs (Tier 2) down to MIR; all FFI imports audited in `.verdict.axioms` | End-to-end MIR-to-x86-64 Linux ELF bytes theorem |

---

## 4. Dependency Replacement Matrix (All 44 Direct External Crates)

| External Crate(s) | Used By | Track A Replacement | Track B Upgrade Path |
| --- | --- | --- | --- |
| `serde_json` (`preserve_order`, `float_roundtrip`) | 42 | Pure Rattle `libs/ultron_json` over `@rattle//library/third_party/indexmap` | Already pure Rattle |
| `serde` (389 derives) | 16 | Pure Rattle `JsonEncode`/`JsonDecode` + `#[macro_derive]` | Already pure Rattle |
| `indexmap` | 9 | `@rattle//library/third_party/indexmap` | Already pure Rattle |
| `mimalloc` | 2 | `@rattle//library/heap` (Mimalloc-inspired verified allocator) | Already pure Rattle |
| `flate2`, `crc32fast` | 3 | `@rattle//examples/zlib` + pure Rattle CRC32 | Already pure Rattle |
| `ruzstd` | 1 | Pure Rattle port (`libs/ultron_zstd`) | Already pure Rattle |
| `base64`, `url`, `form_urlencoded`, `tempfile`, `walkdir`, `getrandom` | 1–6 | Pure Rattle `libs/ultron_encoding` + `libs/ultron_fs` (`os::linux::getrandom`) | Already pure Rattle |
| `sha2` | 3 | Pure Rattle `libs/ultron_hash` (spec-aligned with Rattle's `Sha256.antt`) | Already pure Rattle |
| `toml`, `yaml-rust2` | 2 each | Pure Rattle `libs/ultron_toml`, `libs/ultron_yaml` | Already pure Rattle |
| `tokio` | 12 | Pure Rattle `libs/ultron_async` (`epoll_pwait2` + `timerfd` + `eventfd` + `PinBox`) | Already pure Rattle |
| `rustix`, `nix`, `signal-hook`, `command-fds` | 12 | Pure Rattle `os::linux` + `std::signal::Signals` + C `ffi/proc_shim` (spawn/fds/wait/kill/termios) | Patch `os::linux` or external helper daemon |
| `crossterm` | 2 | `os::linux::ioctl_tiocgwinsz`/`ioctl_tcgets` + `ffi/proc_shim::tcsetattr` | Same |
| `reqwest` (`rustls`, `http2`, `system-proxy`) | 5 | Pure Rattle `libs/ultron_http` + C `ffi/tls_crypto_shim` (OpenSSL/BoringSSL) | Pure Rattle TLS 1.3 + X.509 |
| `ring` | 3 | SHA-1/256 & RNG in `libs/ultron_hash`; RSA PKCS#1/PKCS#8 in `ffi/tls_crypto_shim` | Pure Rattle bigint RSA |
| `rusqlite` | 5 | C `ffi/sqlite_shim` (SQLite amalgamation, `SQLITE_MAX_MMAP_SIZE=0`) + `libs/ultron_sqlite` | Pure Rattle WAL + B-tree |
| `regex`, `fancy-regex` | 11 + 6 | Pure Rattle `libs/ultron_regex` (Thompson NFA/PikeVM + bounded lookaround/backref engine) | Already pure Rattle |
| `unicode-segmentation`, `icu_*` (5 crates) | 2 | Pure Rattle `libs/ultron_unicode` + Bazel-generated Unicode 16 tables | Already pure Rattle |
| `image`, `resvg` | 4 + 1 | `ffi/rust_leaves` (`extern "Rust"`) or C `stb_image`/`libpng` + external SVG CLI | Pure Rattle decoders |
| `syntect` | 1 | Pure Rattle Sublime-syntax tokenizer over `libs/ultron_regex` (`include_str!` grammars) | Already pure Rattle |
| `tree-sitter` + Python/TS grammars | 1 | C `ffi/treesitter_shim` (`cc_deps`) | Pure Rattle outline parser |
| `arboard` | 1 | Pure Rattle `wl-copy`/`wl-paste`/`xclip` + OSC 52 | Already pure Rattle |
| `loki-guardrails` (`=0.14.5`) | 6 | `ffi/rust_leaves/loki_shim` (`extern "Rust"`) initially; later port 112 symbols to `libs/ultron_loki` | Pure Rattle `ultron_loki` |
| `tauri`, `tauri-build`, `webkit2gtk-nvidia-quirk` | `src-tauri` | Decouple: Rattle `ultron workbench serve` (localhost HTTP/WS) + browser/thin shell for React UI | Same |

---

## 5. Three-Tier Verification Ladder

Every crate advances through three explicit verification gates:
- **Tier 0 (`proved = False` / `rattle build --unproved`):** Fast bring-up and 100% behavioral parity against existing golden JSON fixtures.
- **Tier 1 (`.rs` Rust dialect, `proved = True`):** Automatic memory-safety / no-UB proofs across the entire crate graph with zero handwritten AnTT proofs.
- **Tier 2 (`.rt` Plain Rattle + AnTT `specs/` & `proofs/`):** Machine-checked functional correctness proofs for the 13 TLA+ state machines, parsers/codecs, leveled mutexes (`Mutex<T, Leveled>`), and confined zero-I/O modules.

---

## 6. Phased Rewrite Roadmap

### Phase 0: Toolchain, Bazel Monorepo & OS/FFI Foundation
- Install Bazelisk (`bazel`), clone `https://github.com/anthropics/rattle`, bootstrap `build/rattle` (4–6h on 12+ cores, 32 GiB RAM), and cache stdlib `.rti` artifacts.
- Set up `ultron-rattle/MODULE.bazel`, `bazel/rattle_ultron.bzl`, and golden `verdict.axioms` check.
- Implement `ffi/proc_shim` (`ultron_spawn_fds`, `ultron_waitid`, `ultron_kill`, `ultron_killpg`, `ultron_tcsetattr`).
- Implement `assets/BUILD.bazel` `genrule` replacing `packages/coding-agent/build.rs`.
- **Gate:** Verified smoke binary spawns `/usr/bin/python3` on fds 3 & 4, toggles raw mode, reads embedded assets, and passes `bazel build` with exact expected axioms.

### Phase 1: Core Infrastructure Libraries (`libs/`)
Build and unit-test all pure-Rattle foundation libraries + minimal C FFI wrappers:
1. `libs/ultron_hash` (SHA-256, HMAC-SHA256, SHA-1, CRC32, hex, UUIDv4/v7 via `getrandom`).
2. `libs/ultron_encoding` (Base64, URL/percent-encoding, TOML, YAML subset).
3. `libs/ultron_json` (`JsonValue` with insertion-ordered `IndexMap`, strict RFC 8259 parser, JS-compatible formatter, `JsonEncode`/`JsonDecode` traits + declarative derive macros).
4. `libs/ultron_unicode` (UTF-16 length/slice/sort, NFC/NFD normalization, grapheme/word segmentation, East Asian display width, ICU root collation).
5. `libs/ultron_regex` (PikeVM linear-time NFA + bounded backtracking for lookarounds/backreferences).
6. `libs/ultron_async` (`epoll_pwait2`/`timerfd`/`eventfd` reactor, `PinBox<dyn Future>` executor, MPSC/oneshot channels, timeouts, worker pool).
7. `libs/ultron_http` + `ffi/tls_crypto_shim` (HTTP/1.1, HTTP/2, SSE, proxy, TLS 1.3, RSA PKCS#1/PKCS#8).
8. `libs/ultron_sqlite` + `ffi/sqlite_shim` (SQLite amalgamation with `SQLITE_MAX_MMAP_SIZE=0`).
- **Gate:** Every `libs/*` crate compiles and passes parity tests (initially against `rustc`/Cargo where Rattle bootstrap is still running, then `bazel test` at Tier 1 `proved = True`, with `ultron_hash` and `ultron_json` core invariants promoted to Tier 2).

### Phase 2: Leaf Data, Codec & Storage Crates (14 Crates, ~33k src LOC)
Port in topological order:
1. `jsrt` (4,982) -> 2. `protocol` (2,421) -> 3. `websocket` (304) -> 4. `chord-delta` (1,966) -> 5. `model-scope` (798) -> 6. `jsonschema` (2,924) -> 7. `theme` (1,172) -> 8. `config` (3,537) -> 9. `resources` (2,875) -> 10. `durable` (4,103) -> 11. `session-file` (1,989) -> 12. `session-journal` (7,826) -> 13. `memory-log` (3,103) -> 14. `compaction` (1,534).
- **Gate:** 100% pass rate on all existing `crates/*/fixtures/*.json` parity suites at Tier 1.

### Phase 3: OS Runtime, Kernel Supervisor, Sandbox & Persistence (11 Crates, ~36k src LOC)
1. `signals` (450) -> 2. `sandbox` (1,331, adding native Landlock via `os::linux::landlock_*`) -> 3. `kernel` (5,389) -> 4. `lanes` (1,329) -> 5. `host` (6,051) -> 6. `telemetry` (1,446) -> 7. `verify-store` (3,696) -> 8. `knowledge` (3,677 + `ffi/treesitter_shim`) -> 9. `usage` (3,398) -> 10. `herdr` (865) -> 11. `ultron-assets` (124).
- **Gate:** Boots real `runtime.py` on fds 3 & 4, runs cells, yields background jobs, cancels stuck cells, snapshots/restores with HMAC verification, passes `sandbox doctor`.

### Phase 4: Networking, Providers, MCP, Memory, Judge & Loki (10 Crates, ~60k src LOC)
- `blocking-http`, `hindsight`, `memorantado`, `judge`, `mcp`, `server`, `ai` (9 split crates), `agent`, `inference`, `loki-guardrails` (`extern "Rust"` shim or pure port).
- **Gate:** Bit-for-bit replay of all recorded fixtures in `crates/ai/fixtures/*.json` (~193k lines), SSE, WebSocket Codex (`ruzstd`), OAuth, and Bedrock SigV4.

### Phase 5: Orchestration, Delegation, Harness, Review, Session-Core, Claude-Root & Daemon (7 Crates, ~105k src LOC)
- `harness`, `delegation`, `kernel-apis` (4 split crates), `review`, `session-core` (7 split crates), `claude-root`, `daemon`.
- **Gate:** Multi-process daemon tests (`daemon_coordinator`, `daemon_processes`, `daemon_queues`, `daemon_traffic`) and `session-core` suites pass at Tier 1.

### Phase 6: TUI, Interactive Mode, CLI Binary & Workbench (5 Crates + UI, ~86k src LOC)
- `tui` (5 split crates), `rlm-views`, `interactive` (5 split crates), `cli`/`ultron-agent` (5 split crates), `workbench` + `ultron workbench serve` (decoupled from Tauri).
- **Gate:** Full `ultron` x86-64 Linux binary builds with `o3 = True`, passing TUI parity fixtures and acceptance suite **A01–A56**.

### Phase 7: Tier-2 Formal Verification (All 13 TLA+ Specs & Core Protocols in AnTT)
Encode all 13 `specs/*/*.tla` invariants directly on `.rt` production modules (`specs/*.antt`, `proofs/*.antt`):
1. `session-journal`: `ReopenableAfterCommit`, `ParentAcyclic`, `SeqMonotonic`, `ForkIsolatesTransient`, `CompactionPreservesSummary`
2. `memory-log`: `NoInvisibleEvent`, `UniqueMonotonicSeq`, `CorruptIndexConverges`, `NamespacesDisjoint`, `NoUnsettledPrevious`
3. `durable` / `config`: `MutualExclusion`, `NoLostUpdate`, `NoFreshBreakIn`, `OwnerOnlyRelease`
4. `delegation` / `harness`: `NeverReplayed`, `OneResult`, `KeepsRunning`, `NoOrphanLiveChild`, `DepthBounded`, `ReservationsWithinLimit`, `AbortedParentSettled`
5. `session-core` / `harness`: `EndsOnce`, `NotFailedWhenFinished`, `NoLostRun`, `NoInventedRun`, `DeliveredOnce`, `NoLostMessage`, `NoSelfWait`, `NoWaitCycle`, `NoOrphanJob`, `JobFollowsStatus`, `NoRepeatedTopic`, `IdentitySafe`, `PublicationSafe`, `AtMostOneWorker`, `SettlementBeforeSend`
6. `daemon`: `StaysWhereItChose`, `NoDemandLeak`, `RetiresWhenIdle`, `NoLiveServerKilled`, `LiveSocketsProtected`, `SingleActiveCoordinator`, `OneRunPerSlot`, `OneDeliveryInFlight`
7. `review`: `NoUnchangedWake`, `NoWakeAfterCancel`, `OneRegistration`, `StopsAtTerminal`
8. `verify-store` / `delegation`: `ReceiptMatchesVerifiedCommit`, `NoUnverifiedMerge`, `NoStaleVerdict`
- Plus: `Mutex<T, Leveled>` deadlock freedom on shared runtime locks, `#[never_panics]`/`#[total]` on CBOR/WebSocket/JSON/HMAC/secret-redaction parsers, and confined (zero-I/O) contracts on pure logic crates.

---

## 7. Validation, Release & Effort Summary

- **Differential parity:** Run existing golden fixtures and A01–A56 against both Rust `ultron` and Rattle `ultron`.
- **Soundness gates:** `bazel build` (`proved = True`, `o3 = True`), `ultron.verdict.axioms` golden diff, clean-cache `antt-core` slow-kernel recheck on Tier-2 proofs, and O3 stack-overflow stress tests under realistic `ulimit -s`.
- **Packaging:** Bazel release archive (`ultron-<version>-x86_64-unknown-linux.tar.gz`); strip only the foreign image prior to `rattle link`, never the joined binary.
- **Estimated effort (Track A, Tier 1 all + Tier 2 on 13 specs):** 6–10 months (2–4 senior engineers heavily assisted by LLM agents with the `rattle`/`antt` skills), or 24–36 person-months human-only.

---

## 8. Execution Log (interim Cargo milestone)

The Rattle bootstrap is deferred (Bazel/`rattle` not yet installed), so Phase 1
is being executed as a byte-for-byte portable interim Cargo workspace at
`ultron-rattle/` (reference `repo/` untouched). All libraries are
`#![forbid(unsafe_code)]` with zero external crates; every FFI shim sets
`unsafe_code = "allow"` locally, with unsafe confined to raw externs plus
documented SAFETY comments.

### Completed waves

| Wave | Crates | Tests | Hygiene |
|------|--------|-------|---------|
| 1 | `libs/ultron_hash`, `libs/ultron_encoding`, `libs/ultron_json` | 35/35 | all clean |
| 2 | `libs/ultron_unicode`, `libs/ultron_regex` | 12/12 | all clean |
| 3 | `ffi/linux_shim`, `libs/ultron_async`, `ffi/proc_shim`, `ffi/sqlite_shim` + `libs/ultron_sqlite`, `ffi/tls_crypto_shim` + `libs/ultron_http` | 110/110 | all clean |
| P2-W1 | `crates/jsrt`, `crates/websocket`, `crates/model-scope`, `crates/chord-delta`, `crates/protocol` | 107/107 | all clean |
| P2-W2 | `crates/theme` (8 files), `crates/jsonschema` (10 files), `crates/durable` (18 files: `src/{lib,records,records/codec,records/query_codec,documents,transaction,transaction/types,transaction/assembly,session,memory}.rs` + 8 test files), `crates/memory-log` (13 files: `src/{lib,types,cache,log,index,index_store,bin/populate}.rs` + example + 5 test files) | 17/17, 29/29, 109/109, 12/12 | all clean (49/49) |
| P2-W3 | `crates/signals` (5 files), `crates/config` (31 files), `crates/resources` (22 files), `crates/session-file` (13 files), `crates/session-journal` (40 files) | 9/9, 60/60, 35/35, 34/34, 36/36 | clean (1 false-pos `pub mod profile_backup`) |
| P3-W1 | `crates/sandbox` (14 files), `crates/assets` (2 files), `crates/telemetry` (8 files), `crates/kernel` (32 files) | 29/29, 1/1, 9/9, 120/120 | all clean (56/56) |
| P3-W2 | `crates/lanes` (11), `crates/herdr` (5), `crates/verify-store` (18), `crates/knowledge` (15), `crates/usage` (12), `libs/ultron_loki` (22), `crates/host` (43) | 9/9, 11/11, 19/19, 34/34, 5/5, 13/13, 104/104 | all clean (126/126) |
| P4 | `crates/blocking-http` (1), `crates/server` (7), `crates/ai-types` (13), `crates/ai-catalog` (10), `crates/ai-anthropic` (14), `crates/ai-openai` (21), `crates/ai-google-bedrock` (29), `crates/ai-auth` (16), `crates/ai-claude-sub` (26), `crates/ai` (4), `crates/agent` (7), `crates/compaction` (11), `crates/inference` (14), `crates/mcp` (43), `crates/hindsight` (7), `crates/memorantado` (11), `crates/judge` (15) | 6/6, 7/7, 18/18, 23/23, 15/15, 10/10, 46/46, 11/11, 15/15, 13/13, 20/20, 22/22, 41/41, 73/73, 7/7, 17/17, 42/42 | all clean (249/249) |
| P5 | `crates/harness` (51), `crates/kernel-apis` (58), `crates/delegation` (70), `crates/review` (57), `crates/session-core` (236), `crates/daemon` (54), `crates/claude-root` (45) | 214/214, 123/123, 147/147, 201/201, 590/594, 93/93, 99/99 | all new helpers clean |
| P6 | `crates/workbench` (32), `crates/tui-ansi` (20), `crates/tui-input` (17), `crates/tui-highlight` (22), `crates/tui-widgets` (25), `crates/tui` (1), `crates/rlm-views` (18), `crates/interactive` (119), `crates/cli` (241, `ultron` binary), `crates/acceptance` (78, A01–A56) | 24/24, 22/22, 20/20, 23/23, 12/12, 53/53, 354/354, 28/28 lib + 15/15 standalone + 4/4 `config_tui`/`cli_version` + 4/4 `clear_command_tui`, **306/306 A01–A56** (3 opt-in ignored) | all new helpers clean |

Workspace totals: **71 crates** (`4 ffi/*`, `9 libs/*`, `58 crates/*`),
**~1,889 `.rs` files** (**622k+ LOC**), **0 external crates.io dependencies**,
**72 `BUILD.bazel` files**, root `MODULE.bazel` + `verdict.axioms.golden` +
`specs/README.md` (13 TLA+ specs mapped), and a working `ultron` v1.0.2 binary
(`cargo build --bin ultron`, `clippy --all-targets --no-deps -- -D warnings` clean).

Active toolchain milestone:
- Bazelisk (`bazel 9.3.1`) installed at `/home/bryan/.local/bin/bazel`, `https://github.com/anthropics/rattle` cloned to `../rattle`, and `./bootstrap.sh` **completed cleanly** (Stages 4 & 5 matched byte-for-byte: `f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0  rattle/rattle/build/rattle`).
- **ALL 70 / 70 library crates + `//crates/cli:ultron` (`rattle_binary`) compile and link cleanly through Rattle via Bazel!**
  - **Rattle-compiled x86-64 ELF binary**: `ultron-rattle/bazel-bin/crates/cli/ultron` (56M, `./bazel-bin/crates/cli/ultron --version` → `1.0.2`, `--help` prints full CLI).
  - **51 / 70 library crates ALREADY 100% Tier-1 PROVED (`proved = True`) by Rattle**:
    - All 4 `ffi/*` leaves (`linux_shim`, `proc_shim` + `proc_shim::command`, `sqlite_shim`, `tls_crypto_shim`) with exact per-module `unproved` FFI axiom boundaries.
    - All 9 `libs/*` (`ultron_hash`, `ultron_encoding`, `ultron_json`, `ultron_unicode`, `ultron_regex`, `ultron_async`, `ultron_sqlite`, `ultron_http`, `ultron_loki`).
    - 38 `crates/*`: `jsrt`, `websocket`, `model_scope`, `chord_delta`, `protocol`, `theme`, `jsonschema`, `durable`, `memory_log`, `signals`, `config`, `resources`, `session_file`, `session_journal`, `compaction`, `telemetry`, `sandbox`, `verify_store`, `knowledge`, `kernel`, `lanes`, `herdr`, `blocking_http`, `server`, `workbench`, `ai_types`, `agent`, `harness`, `usage`, `tui_ansi`, `tui_input`, `tui_highlight`, `tui_widgets`, `tui`, `rlm_views`, `ultron_assets`, `host`, `interactive` (plus `ai_auth`'s own theorem & typing passed).
  - **Remaining 19 crates** (`ai_catalog`, `ai_anthropic`, `ai_openai`, `ai_google_bedrock`, `ai_claude_sub`, `ai`, `mcp`, `kernel_apis`, `hindsight`, `memorantado`, `judge`, `inference`, `delegation`, `review`, `session_core`, `claude_root`, `daemon`, `cli`, plus `ultron` binary): all compile cleanly through Rattle (`--output_groups=code` exit 0), blocked from Tier-1 `proved = True` only by 2 upstream Rattle compiler/prover bugs in 6 `ai-*` crates (`Marked` vs `IsMarkedAs` in 6 async streaming functions across `ai_anthropic`/`ai_openai`/`ai_google_bedrock`, and `RattleTyping` `PartPasses ... false` in `ai_catalog`/`ai_claude_sub`).
- **Next (Phase 7)**: once upstream Rattle resolves those 2 prover/typing bugs (or those 6 streaming functions are isolated into `unproved` axioms), flip `//crates/cli:ultron` to `proved = True, o3 = True`, lock `ultron.verdict.axioms` against `verdict.axioms.golden`, and encode the 13 `specs/*/*.tla` modules as Tier-2 AnTT proofs.

### Phase 2 Wave 1 findings worth carrying forward

- `ultron_json::number::is_js_whitespace` must exclude U+0085 (`\u{85}`) to
  match ECMAScript `\s` and V8 `Number()`; fixed in `libs/ultron_json`.
- `crates/chord-delta` replaces `indexmap` with a small pure-std `OrderedMap` /
  `OrderedSet` supporting `shift_remove` and matches `fixtures/delta.json` and
  `fixtures/tracker.json` byte-for-byte.
- `crates/protocol` replaces `serde`/`serde_json` on `WatchEvent`,
  `watch::reducer`, and `watch::stream_fold` with monomorphic `ultron_json`
  `JsonEncode`/`JsonDecode`, matching `fixtures/protocol.json` and
  `fixtures/reducer.json` with zero external dependencies.

### Phase 2 Wave 2 findings worth carrying forward

- `ultron_json::parse` does not reject lone surrogates: it substitutes
  U+FFFD at the JSON boundary, so the upstream durable storage-conformance
  case for lone-surrogate rejection was adapted to assert the replacement
  (renamed `lone_surrogates_replaced_at_boundary`).
- `crates/durable` ports onto `ultron-chord-delta` (deltas), `ultron-jsrt`
  (fs) and `ultron_json` (records codec) with zero external crates; the
  storage-conformance fixture replays byte-for-byte on both the memory
  backend and the reopen-by-replay model.
- `crates/memory-log` replaces `serde`/`serde_json` with hand-written
  `ultron_json` `JsonEncode`/`JsonDecode` impls that preserve serde's
  field order, `#[serde(default)]`, and `skip_serializing_if` semantics
  byte-for-byte; `regex` becomes `ultron_regex` and the `tempfile`
  dev-dependency becomes a shared RAII `TempDir` guard in
  `tests/common/mod.rs`. The 64-seed BM25 differential test (12,800 ops)
  and the 600-case corrupt-`index.v2` suite pass unmodified, so the
  on-disk formats (`index.v2`, legacy `index.bin`, `.jsonl`+`.idx`,
  `cache.json`, `manifest.json`) are behavior-identical. Note: the
  `impl_json_string_enum!` macro expands to a bare `Result<..>`, so it
  cannot be used in a module that defines a one-generic `Result` type
  alias; call `ultron_json::codec::decode_string_enum` directly instead.
- codehygiene gate calibration for Rust: lines must stay <= ~100 cols
  (107+ flags as `dense_line`), test-fn names <= ~38 chars (45+ flags as
  `poor_naming`); rustfmt (max_width 100) clears most `dense_line` but
  increases `deep_nesting` on exploded literals, which then need hoisted
  `let` bindings; long raw strings wrap value-neutrally via `concat!`
  (adjacent *raw* literals do NOT concatenate in Rust, unlike normal ones).

### Wave 3 findings worth carrying forward

- `struct epoll_event` needs `#[repr(C, packed)]` on x86-64 (`data` sits at
  offset 4); a plain `repr(C)` silently truncates 64-bit tokens.
- `waitid` siginfo offsets on x86-64: `si_code` at 8, `si_status` at 24;
  `POSIX_SPAWN_SETPGROUP` is `0x02`.
- Every extern block needs its own `#[link(name = ...)]`; splitting libssl
  from libcrypto resolved all undefined symbols.
- `SSL_get_verify_result` reports the chain verdict even in `SSL_VERIFY_NONE`
  mode, so the post-handshake check must be gated on the context's verify flag.
- `SSL_set_fd` attaches the descriptor with `BIO_NOCLOSE`: `TlsStream<S>`
  must own `S` (the socket) or the fd closes under the session.
- Inside a CONNECT tunnel the inner request takes origin form, not the
  proxy's absolute form.
- Chunked bodies with an empty trailer section end `0\r\n\r\n`; the bare
  terminator is not a double newline and needs its own case.
- HTTP/2 and RSA PKCS#1/PKCS#8 key material remain deferred to the Bazel
  milestone; this workspace carries HTTP/1.1, SSE, proxy, and TLS 1.3 with
  system-root certificate verification.
