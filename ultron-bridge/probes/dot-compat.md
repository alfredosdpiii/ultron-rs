# Can Dot use the bridge?

Not established yet. No Dot account has been connected, so `clients/dot.toml` stays disabled and Dot support (PR-04) is blocked until the live check below passes.

## What OpenAI documents

Read on 2026-12-24:

- Custom MCP servers are described for ChatGPT Business, Enterprise and Edu workspaces. The page does not mention dots. [Connecting custom MCP servers](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt)
- A server needs a public HTTPS address or OpenAI's Secure MCP Tunnel. (Same page.)
- Plugin connections are shared across dots, ChatGPT, ChatGPT Work and Codex. A grant to the `dot` client may therefore serve all of them. [Dots FAQ](https://help.openai.com/en/articles/20001529-dots-privacy-security-and-safety-faqs)
- Dots keep context from plugins, and share memory with ChatGPT unless Memory is off. Revoking a grant stops new reads but does not remove what was already read. (Same FAQ.)
- Neither page says that a call identifies its conversation, or whether that conversation is shared.

## Live check

This needs Bryan: it connects an account and opens a public address.

1. Copy `clients/dot.toml` outside the repository, fill it in and set `enabled = true`.
2. Run `uv run python -m probes.dot_probe --client <file>` behind an HTTPS address or tunnel, and add it as a custom MCP server. The tool returns a fixed dummy text and reads no data.
3. Call `bridge_probe` twice from a private Dot conversation and once from a shared one.
4. Read the log. For each call it lists the names of the metadata that arrived, each with a short code derived from the value. The values themselves are not logged.

The check passes only if Dot can call the tool and some name has the same code in both private calls and a different code in the shared call. Names that change on every call identify the call, not the conversation. Put the name that passes in `conversation_key`.

If the check fails, leave Dot disabled. Bryan can paste approved text into Dot by hand.

Afterwards, remove the server from Plugins and revoke its OAuth client.
