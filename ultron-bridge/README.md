# Ultron Bridge

Ask Grok Bot or OpenAI Dot "Where did we leave Minotaur?" and get the last decision, blocker and next step that Bryan approved for sharing, with the time it was observed. The bridge never opens a desktop session to answer, and it never reports live status.

It has been tested only with local stand-ins for the OAuth issuer, Grok and Dot. No account is connected, and both client files ship disabled.

That is the default mode. [Live workstation mode](#live-workstation-mode) is a separate choice with wider access.

## What decides an answer

A caller gets project data only when all of these hold on that call:

1. The OAuth token is valid for the issuer, audience, subject and client in an enabled client file.
2. A local grant for that client and subject covers the project and source, and has not expired.
3. The conversation is paired: its code is listed in that grant.

Any other conversation gets example data. A project outside the grant gets the same answer as one that does not exist.

Grok sends a conversation ID with each call but does not say whether the chat is private. So you decide: an unpaired chat is shown a pairing code, and you add that code to a grant only if the chat is private. Never pair a shared chat. If a paired chat is shared later, revoke the grant.

## Share a project

Run these in `ultron-bridge/`. Records are kept in `~/.local/state/ultron-bridge/`, readable only by you. Use `--state-dir` before the command to choose another place.

```sh
uv sync
uv run python bridge.py publish draft.json                      # shows the text and its digest
uv run python bridge.py publish draft.json --approve <digest>
uv run python bridge.py grant grok minotaur --subject <subject> --source desk-a \
    --conversation <pairing code> --action observe --days 30
uv run python bridge.py revoke grok minotaur
```

A draft holds these fields and no others:

```json
{
  "classification": "personal",
  "project": "minotaur",
  "source": "desk-a",
  "observed_at": "2026-12-24T10:00:00+04:00",
  "facts": ["The maze solver passes its tests"],
  "decision": "Keep the breadth-first solver",
  "blocker": null,
  "next_step": "Generate large mazes"
}
```

Text that looks like a secret or a session ID is refused, but patterns cannot catch everything, and the bridge cannot tell whether a project belongs to your company. Read the text before you approve it. A snapshot observed more than 24 hours ago is labelled stale.

## Run the server

Copy a file from `clients/`, fill it in outside the repository, set `enabled = true`, then:

```sh
uv run python server.py --client ~/.config/ultron-bridge/grok.toml
```

It listens on `127.0.0.1:8791` only. Reaching it from Grok or Dot needs an HTTPS address or tunnel and an OAuth issuer, neither of which is included. The server needs to write only `requests/` in the state directory; mount the rest read-only if you isolate it. It shares no code, port or credential with `grokbot-mcp`.

## Fork a session on request

This is off unless the server runs with `--allow-tasks`, and it needs a grant with `--action fork`. A client can ask for a fork and read the state of its own request. Only these local commands can approve or start one:

```sh
uv run python bridge.py source minotaur desk-a <session id> <session directory>
uv run python bridge.py tasks
uv run python bridge.py approve <receipt id> <digest>           # valid for 15 minutes
uv run python bridge.py dispatch <receipt id>
uv run python bridge.py reconcile <receipt id>                  # after an unknown outcome
```

The fork is a named, idle copy of the session. It receives no prompt, so nothing the client wrote reaches it. The approval covers one request, one revision and one session; if any of them changes, the dispatch is refused. If a dispatch is interrupted, its outcome is `unknown` until `reconcile` looks for the fork by name. It is never started a second time.

Continue is refused. Ultron's `agent_settled` event carries no request ID, so during a simultaneous desktop turn the bridge could not tell whose result it had.

## Live workstation mode

`--live` replaces the snapshot tools with live ones:

```sh
uv run python server.py --client ~/.config/ultron-bridge/grok.toml --live
```

| Tool | What it does |
| --- | --- |
| `observe_workstream` | Lists open terminals, Ultron instances, recent sessions and recent jobs. `project` filters the terminals. |
| `read_terminal` | Reads the last 1 to 300 lines of one terminal. |
| `ask_ultron` | Starts Ultron on a prompt in a directory and waits up to 25 seconds for the result. |
| `check_job` | Reads one job's state and output, or lists the last ten jobs. |

Every call still needs a valid ES256 token for an enabled client. Nothing else is checked: there are no snapshots, grants, pairing codes or approvals. Any conversation of that client can read your terminals and have Ultron change files and run commands as you, so enable only a client you trust with that.

The tools run `hc`, `ultron` and `ultron-s`, looked up in `~/.local/bin`, `~/.cargo/bin` and then `PATH`. If one fails, `observe_workstream` names it in `errors` and returns the rest. Job records and output are kept in `jobs/` in the state directory, readable only by you, until you delete them. After a server restart, a job that was still running is reported as failed, although its process may still be working.

`--live` cannot be combined with `--allow-tasks`.

## Undo

- One client: `revoke` its grants, or set `enabled = false` and restart the server.
- All reads: stop the server.
- Live tools: restart the server without `--live`. Ultron jobs already started may keep running.
- Forks: restart the server without `--allow-tasks`. Keep the receipts for `reconcile`.

## Test

```sh
uv run pytest -s        # -s shows the measured times
uv run ruff check . && uv run ruff format --check .
```

The live and dispatch-speed tests need the installed `ultron` command. They run it in a temporary home with an unreachable model address, and never open your sessions.
