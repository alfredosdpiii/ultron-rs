# Ultron Roam Operations, Upgrade & Rollback Guide

## Upgrade Procedure

Running `install.sh --prefix <prefix>` against an existing installation automatically:

1. Captures a versioned pre-upgrade snapshot under `<prefix>/share/ultron-roam/snapshots/<prev-version>-<timestamp>-<pid>` containing the previous `bin/ultron`, `bin/ultron-roam`, `web-dist`, `roam-sdk`, `schemas`, `docs`, `licenses`, `parity-ledger.json`, and `release-manifest.json`.
2. Records the snapshot identifier in `<prefix>/share/ultron-roam/snapshots/latest`.
3. Atomically replaces the binaries via temporary files + rename so running processes keep their open file descriptors cleanly.
4. Verifies every installed artifact against the new `release-manifest.json` SHA-256 digests.

## Handling Active Browser Tabs Across Upgrades

When the server restarts on a new build generation, existing browser tabs detect the generation skew via the Chord/WebSocket bootstrap metadata and prompt or reload onto the updated `web-dist` bundle rather than mixing stale client assets with a newer server schema.

## Rollback Drill

To revert immediately to the previous installed snapshot:

```sh
"<prefix>/share/ultron-roam/rollback.sh" --prefix "<prefix>"
```

Rollback atomically restores the snapshot binaries, `web-dist`, `roam-sdk`, schemas, licenses, and `release-manifest.json`, then runs `verify-bundle.py --prefix "<prefix>"` to verify every restored SHA-256 checksum before returning exit code `0`.

## Recovery & Maintenance Commands

- `ultron-roam config check --json`: validate active configuration and detect policy/path errors.
- `ultron-roam restore --from <backup>`: restore a backed-up Roam profile into a clean directory.
- `ultron-roam migrate --dry-run`: preview explicit opt-in import from a legacy `pi.json` / Pi directory without mutating the source.
- `ultron-roam plugin list --json` / `plugin check --json`: audit all 44 built-in facets and any installed third-party v1 JS/TS plugins.

## Security & Redaction Boundaries

- Logs, traces, and diagnostic exports redact bearer tokens, owner link tokens, vault secrets, and ephemeral temp paths idempotently.
- HTML widgets run behind single-origin one-time tokens with dual `<iframe sandbox="allow-scripts allow-modals">` and HTTP `CSP: sandbox allow-scripts allow-modals; frame-ancestors 'self'` + `X-Frame-Options: SAMEORIGIN`.
- Embedded `quickjs-wasi` (`3.6.2`) is verified against its pinned SHA-256 digest before compilation.

## Operator Release Sign-Off Checklist

- [ ] Differential parity ledger reports `44/44` plugins, `25/25` CLI commands, `22/22` CLI flags, `58/58` TLA+ specs, and `0` open Phase 1 blockers.
- [ ] Reproducible tarball SHA-256 matches across repeated `package.sh` builds with fixed `SOURCE_DATE_EPOCH`.
- [ ] Clean-room install, upgrade, and rollback drills pass outside any repository checkout.
- [ ] Live Chromium E2E verifies signed-in Home, PWA metadata, locale switch, HTML widget bridge, clean shutdown, and cold-launch p95 <= 4000 ms.
- [ ] Windows support (`ERNDL-1059`) remains tracked in the post-Linux/macOS follow-up milestone.
- [ ] Any external publication, spending, or production deployment receives separate explicit operator authorization.
