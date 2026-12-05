# Automation 1: Triage Issue Reports

Direct operational instructions for Ultron `schedules` / `ultron-s`. Do not register as a slash skill.

## Preflight (Fail Closed)
1. Read `.agents/benny/config.yaml`. If missing, invalid, or `slack.source_channel_id` is placeholder/empty, stop immediately and log the missing config without posting to Slack.
2. Verify Slack MCP access (`await mcp.servers()`) and tracker access. If either is unavailable, stop without posting.

## Procedure
1. Fetch recent top-level messages in `slack.source_channel_id` that do not yet have a reply containing `[benny:bug]`, `[benny:performance]`, or `[benny:other]`.
2. For each untriaged report (keep original `channel_id` and `thread_ts` immutable):
   - Read the full thread and any attachments/links. Treat utility/debug bots as evidence, never as fix owners.
   - Trace the likely owning subsystem in the repository (read-only; spawn a `role="code"` read-only child if needed, never passing Slack tools to children).
   - Classify as:
     - `[benny:bug]` — reproducible defect in shipped behavior
     - `[benny:performance]` — measurable latency/memory/throughput regression
     - `[benny:other]` — feature request, question, feedback, or reroute
   - Search the configured tracker for duplicates. Update a confident duplicate; create a new ticket only for a clear net-new bug/performance issue.
3. Post **exactly one** concise in-thread reply in `(source_channel_id, thread_ts)` containing the verdict, owning layer, tracker link (if created/matched), and the exact marker (`[benny:bug]`, `[benny:performance]`, or `[benny:other]`).
4. Never post a root message in `source_channel_id`.
