# Ultron Roam Standalone Installation

Ultron Roam ships as a self-contained installation providing both `ultron roam` and `ultron-roam` alongside all 44 in-process built-in Rust facets, built web/PWA assets, the pinned Node SDK for third-party v1 JS/TS plugins, the embedded `quickjs-wasi` (`3.6.2`) WASM runtime, JSON schemas, and license notices.

## Installing from a Release Bundle

Unpack the release archive and run the installer with your target prefix:

```sh
tar -xzf ultron-roam-<version>-<triple>.tar.gz
cd ultron-roam-<version>-<triple>
./verify-bundle.sh --bundle .
./install.sh --prefix "$HOME/.local"
```

Verify the installed prefix offline at any time:

```sh
"$HOME/.local/share/ultron-roam/verify-bundle.sh" --prefix "$HOME/.local"
```

## Installed Layout

```text
<prefix>/
  bin/
    ultron
    ultron-roam
    ultron-s -> ultron
  share/ultron-roam/
    web-dist/              # Built apps/roam-web PWA assets
    roam-sdk/              # Pinned Node SDK & guest-host.mjs for v1 JS/TS plugins
    schemas/               # Bridge, Chord v6, Ports, and v1 inventory JSON schemas
    docs/                  # Operator README, OPERATIONS, and PARITY-LEDGER
    licenses/              # LICENSE, NOTICE, THIRD_PARTY_LICENSES.txt
    parity-ledger.json     # Verified Phase 1 differential parity ledger
    release-manifest.json  # SHA-256 manifest for all bundled artifacts
    install.sh
    rollback.sh
    verify-bundle.sh
    verify-bundle.py
```

## Clean-Room Execution Outside Any Checkout

Both entrypoints work from any empty directory without a git checkout or extra environment variables:

```sh
ultron roam paths --json
ultron-roam status
ultron-roam config check --json
ultron-roam plugin list --json
```

When `ROAM_WEB_DIST_DIR` is unset, `ultron-roam` automatically discovers `<exe_dir>/../share/ultron-roam/web-dist` (installed prefix) or `<exe_dir>/share/ultron-roam/web-dist` (unpacked bundle). Likewise, third-party v1 JS/TS plugin loading automatically resolves `<exe_dir>/../share/ultron-roam/roam-sdk/src/node/guest-host.mjs` ahead of development paths.

## Environment Variables

| Variable | Purpose |
| --- | --- |
| `ROAM_WEB_DIST_DIR` | Override bundled web/PWA asset directory |
| `ULTRON_ROAM_GUEST_HOST` | Override `guest-host.mjs` path for third-party v1 plugins |
| `ULTRON_ROAM_TRUSTED_PLUGINS` | Colon-separated list of trusted third-party plugin directories |
| `ULTRON_PYTHON` | Optional Python 3 executable for REPL/kernel hooks and offline verification |
| `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` | Isolate Roam data, state, and runtime sockets per profile |

## Coexistence Guarantees

- Ordinary `ultron` commands and `ultron --version` remain unchanged.
- `apps/workbench` is completely independent and unaffected by Roam installation or runtime state.
- Roam stores state under parallel OS roots (`ultron/roam/...`) and never modifies live upstream `ultron-roam` directories unless `ultron-roam migrate` is explicitly invoked.
