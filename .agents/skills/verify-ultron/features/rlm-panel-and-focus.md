# Feature: RLM Side Pane & Focus Panel Navigation

## Entry point
- `crates/rlm-views/src/focus.rs` (`RlmGraphFocus`)
- `crates/rlm-views/src/pane/{mod,render}.rs` (`RlmPane`)
- `crates/interactive/src/app/{mod,render,services}.rs`

## Happy path
1. Opening `/rlm` (`Panel::RlmFocus`) does NOT let `fullscreen_input` steal arrows, `j`/`k`, `PgUp`/`PgDn`, or SGR mouse events.
2. Clicking a row in `RlmGraphFocus` or `RlmPane` selects that item; clicking the already-selected row toggles details/fold; wheel up/down scrolls.
3. Clicking inside the right-hand `RlmPane` auto-focuses it; clicking outside unfocuses it back to the editor.

## Edge states
- Wide terminals where `rlm_pane_left_col > 0` translate screen X/Y coordinates accurately relative to pane origin.
- Empty or collapsed trees ignore out-of-range clicks without panicking.

## Assertions
- `cargo test -p ultron-rlm-views` passes (including `focus_handles_sgr_click_and_wheel`).
- `cargo test -p ultron-interactive --lib rlm` passes.
