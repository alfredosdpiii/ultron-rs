# ultron-rs

- Verify with `./scripts/verify.sh`; run tests with `./scripts/nextest.sh` (CPU-capped; never uncapped `cargo test`).
- Live `ultron` runs must set private temp `ULTRON_SERVER_DIR` and `ULTRON_CODING_AGENT_DIR`. Never run paid model calls unless asked, and never commit secrets.
- Shared checkout: stage explicit paths, no `Co-Authored-By`, never destructive git commands (`reset --hard`, `checkout .`, `clean -fd`, `stash`, `add -A`, force-push).
- Do not regenerate frozen fixtures under `crates/*/fixtures/`.
