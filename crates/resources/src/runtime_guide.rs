//! The runtime guide: the system prompt section that tells the model how to work in the RLM REPL.
//! Port of `packages/coding-agent/src/ultron/rlm/prompt.ts` (`rlmRuntimePrompt`,
//! `extensionToolsPrompt`, `rlmToolGuidelines`).

/// Native Pi tools that the REPL replaces by default.
pub const NATIVE_FILE_TOOLS: [&str; 4] = ["read", "edit", "write", "bash"];

/// At most this many extension tools are listed by name in the guide.
pub const EXTENSION_TOOLS_LISTED: usize = 12;

/// How detached work's completions reach the root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventDelivery {
    Wake,
    NextCall,
    Off,
}

/// Who reads the guide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuideReader {
    #[default]
    Root,
    /// A subagent: its reply ends its run and nothing wakes it after it, so it awaits what its
    /// answer needs; it has no `schedule` (the root's only). `swarm`: persistent children,
    /// `swarm`, `board` and `notes` work for it.
    Subagent { swarm: bool },
}

/// How much the guide says about memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryGuidance {
    /// What memory is for, and nothing on how to go about it.
    #[default]
    Purpose,
    /// The purpose and the procedural line.
    PurposeAndProcedure,
}

/// An extension tool as the guide lists it.
#[derive(Clone, Debug)]
pub struct ExtensionToolSummary {
    pub name: String,
    pub description: String,
}

/// Options of `rlmRuntimePrompt`. `hints` is explicit: the TS default reads `ULTRON_HINTS`.
#[derive(Clone, Debug)]
pub struct RuntimeGuideOptions {
    pub delivery: EventDelivery,
    pub external_root: bool,
    pub hints: bool,
    pub extension_tools: Vec<ExtensionToolSummary>,
    pub mcp_servers: Vec<String>,
    pub native_extension_tools: Vec<String>,
    /// The host serves the Rust session runtime's APIs that TS lacks.
    pub durable_apis: bool,
    pub reader: GuideReader,
    /// With [`EventDelivery::Wake`]: host waits for subagents between turns.
    pub host_waits: bool,
    /// With the durable APIs: whether the memory line adds the procedural steering.
    pub memory: MemoryGuidance,
    /// With the durable APIs: memory is on memorantado, whose dreaming writes topic pages.
    pub memory_topics: bool,
    /// With the durable APIs: each REPL result ends with a `[t+... ctx ...]` footer.
    pub result_footer: bool,
}

impl Default for RuntimeGuideOptions {
    fn default() -> Self {
        Self {
            delivery: EventDelivery::Wake,
            external_root: false,
            hints: false,
            extension_tools: Vec::new(),
            mcp_servers: Vec::new(),
            native_extension_tools: Vec::new(),
            durable_apis: false,
            reader: GuideReader::Root,
            host_waits: false,
            memory: MemoryGuidance::Purpose,
            memory_topics: false,
            result_footer: false,
        }
    }
}

const BASH_SKILL: &str = concat!(
    r"- `out = await bash('''cmd''')` (always triple-quoted, even for one line; ",
    r"the text reaches bash as written, backslashes included) returns stdout and stderr ",
    r"as a str, with `[exit code N]` appended on failure (`out.ok`, `out.exit_code`). ",
    r"Prefer `rg -n`, `sed -n 'A,Bp'`, `head` over whole files. A command still running ",
    r"after 30 s continues as a job (`out.job`; its end arrives as an event); ",
    r"`yield_after=0` starts a suite or build you know takes minutes as a job at once. ",
    r"`help(bash)`."
);
const BASH_SKILL_WITH_TOOL: &str = concat!(
    r"- Inside rlm you can also run shell with `out = await bash('''command''')`: ",
    r"it returns the output as a string (`[exit code N]` appended on failure; `out.ok`; ",
    r"a command still running after 30 s continues as a job, `out.job`), ",
    r"useful when mixing shell and Python in one cell."
);
const READ_SKILL: &str = concat!(
    r"- `await read(path)` returns a file's text (a ContextHandle over 256 KiB); ",
    r"`await view_image(path)` shows you an image."
);
const EDIT_SKILL: &str = concat!(
    r"- `await edit(path=..., old_str=..., new_str=...)` replaces exactly one occurrence ",
    r"and raises ValueError when old_str is absent or ambiguous: read first, copy old_str ",
    r"exactly, several hunks in one cell. Create files with `await write(path, text)`."
);
const EDIT_SKILL_WITH_TOOL: &str = concat!(
    r"- The native edit tool and the `edit` skill both replace exactly one occurrence ",
    r"of old text (the skill raises ValueError when old_str is absent or ambiguous); ",
    r"use either."
);
const PROJECT_ENV: &str = concat!(
    r"- The kernel is the system Python without the project's packages: run all project ",
    r"code (tests, repros, builds, imports) through `bash` with the project's own ",
    r"interpreter and toolchain (`.venv/bin/python -m pytest -q`, `npm test`). Work on ",
    r"data files in the cell itself, not in a `python - <<EOF` heredoc through `bash`, ",
    r"and write the requested output in the cell that computes it."
);
const RUNTIME: &str = concat!(
    "## Runtime\n",
    "Each rlm call runs a cell in your lane's persistent kernel: program over files, shell ",
    "and agents, keep data in variables and print only what the next step needs. Output ",
    "over ~20 KB is cut in the middle (the marker names a file with all of it) and a large ",
    "value is shown by reference; `preview(x)` gives a bounded view. APIs are pre-imported ",
    "and async; check `help(obj)` before guessing.\n",
    "A turn ends when you reply without calling rlm; that reply is your answer. Never end ",
    "a turn with a promise (\"I'll check next\"): do the work now. An exception ends the ",
    "cell after what it printed: fix the cause, do not rerun: its writes and started agents ",
    "may already have happened. Subagents, tasks and jobs survive a kernel restart, and so ",
    "does `state` (a dict); re-create imports and functions."
);
const HINTS_LINE: &str =
    r"Act on a trailing `[hint:<tag>]` line (`await hints.mute(tag)` once understood).";
const ASYNC_EVENTS: &str = concat!(
    r"Nothing needs polling: a job, tool call, subagent or task that ends while you are ",
    r"not waiting sends a `<runtime_event kind=... id=... status=... fetch=...>` message, ",
    r"which starts a new turn if yours ended. Start long work and do the rest meanwhile; ",
    r"never sleep, poll or loop waiting, and if only that result is left, await it ",
    r"(`await job.result()`). Run independent operations together with `asyncio.gather`."
);
const ASYNC_EVENTS_NEXT_CALL: &str = concat!(
    r"Nothing needs polling: a job, tool call, subagent or task that ends while you are ",
    r"not waiting on it is reported as a `<runtime_event kind=... id=... status=... ",
    r"fetch=...>` line at the top of your next rlm result (after you reply, with the ",
    r"user's next message). Nothing wakes you after you reply, so before ending your turn ",
    r"await what the answer still needs (`await rlm.collect(hs)`, `await job.result()`; ",
    r"waiting costs no model turns). Start long work and do the rest meanwhile; never ",
    r"sleep, poll or loop checking. Run independent operations together with `asyncio.gather`."
);
const ASYNC_EVENTS_SUBAGENT: &str = concat!(
    r"Nothing needs polling, and nothing wakes you: your reply ends your run. Before ",
    r"replying, await what your answer still needs (`await rlm.collect(hs)` waits for ",
    r"your subagents, `await job.result()` for a job; waiting costs no model turns). A ",
    r"job, tool call or subagent that ends while you work may reach you as a ",
    r"`<runtime_event kind=... id=... status=... fetch=...>` message. Start long work ",
    r"and do the rest meanwhile; never sleep, poll or loop checking. Run independent ",
    r"operations together with `asyncio.gather`."
);
const BASH_SKILL_SUBAGENT: &str = concat!(
    r"- `out = await bash('''cmd''')` (always triple-quoted, even for one line; ",
    r"the text reaches bash as written, backslashes included) returns stdout and stderr ",
    r"as a str, with `[exit code N]` appended on failure (`out.ok`, `out.exit_code`). ",
    r"Prefer `rg -n`, `sed -n 'A,Bp'`, `head` over whole files. A command still running ",
    r"after 30 s continues as a job (`out.job`; `await out.job.result()` waits for it); ",
    r"`yield_after=0` starts a suite or build you know takes minutes as a job at once. ",
    r"`help(bash)`."
);
const ASYNC_EVENTS_OFF: &str = concat!(
    r"Completions are not announced in this session (ULTRON_ASYNC_EVENTS=off): when you ",
    r"need a result, wait for it with `await job.result()`, `await rlm.collect(...)` or ",
    r"`await agents.result(id)`. Run independent operations together with `asyncio.gather`."
);
const SEARCH_FIRST: &str = concat!(
    "## Search before delegating\n",
    "For many files or a large input, narrow with code first: 1. search the concept and ",
    "its synonyms (`re`, `h.search`, `rg -il`) and count hits; 2. print one compact line ",
    "per candidate (id and matching sentence); 3. read the deciding passages of unclear ",
    "candidates and judge them yourself. Use `rlm.map` only for candidates a line or two ",
    "cannot settle, or text over ~100 KB, one passage per frame. Do not spawn subagents ",
    "to read or classify documents: each re-sends this prompt and its transcript every turn."
);
const MEMORY: &str = concat!(
    r"- `memory.prepare(query)` recalls long-term memory, ",
    r"`memory.propose(text, evidence)` keeps a fact; neither runs on its own."
);
const MEMORY_RUST: &str = concat!(
    r"- Long-term memory is for what you cannot see next time: unwritten conventions, ",
    r"gotchas and their fixes, the user's preferences and decisions, theories you tested; ",
    r"not what the repo, git or a command already shows. Keep something when the user asks ",
    r"or it is clearly worth it. `memory.prepare(query)` recalls it, ",
    r"`memory.propose(text, evidence)` keeps a fact. When automatic memory is on, a ",
    r"`[memory]` message before a user message is what was recalled for it, and summaries ",
    r"are kept for you; call these for anything else."
);
const MEMORY_PROCEDURE: &str = concat!(
    r" Before answering about a topic, check memory for it (`memory.prepare`); ",
    r"test a theory before you keep it."
);
const MEMORY_TOPICS: &str = concat!(
    r" `memory.topic()` lists the topic pages dreaming wrote, ",
    r"`memory.topic(name)` reads one."
);
const INFERENCE_PROMPT: &str = concat!(
    "Large inputs stay out of your context as handles; examples: `help(rlm.load)`, ",
    "`help(rlm.map)`.\n",
    "- `h = await rlm.load(path_or_text)`: `h.search(regex)`, `h.count(regex)`, ",
    "`h.lines(a, b)`, `h.chunks(n)`; views print their text.\n",
    "- `await rlm.infer(task, context=[views], contract=T, ",
    "budget=Budget(calls, tokens, depth))`: one private sub-model call (no transcript, ",
    "no tools), contract-validated and re-asked; running out returns a falsy `Incomplete`.\n",
    "- `await rlm.map(task, items, contract=T)`: one frame per item, in order, under one ",
    "shared budget (`budget=Budget(tokens=...)` caps it).\n",
    "- Every frame is a model request: filter with code first, give each frame only the ",
    "passage it must judge, and compute exact numbers in Python."
);
const CONTEXT_PROMPT: &str = concat!(
    r"- `ctx` edits your view of your own context (`ctx.history()`, `ctx.forget`, ",
    r"`ctx.summarize`, `ctx.pin`, `ctx.note`); a seen task result collapses to one line ",
    r"(`await agents.result(id)`). A `[context: ...]` line on a result means your context ",
    r"nears its limit: free space with `ctx` then. `help(ctx)`."
);
const CODE_SKILLS_PROMPT: &str = concat!(
    r"- Save a working procedure that will recur as a tested code skill ",
    r"(`await skills.propose_code(...)`); reuse one with `from code_skills import <name>`. ",
    r"`help(skills)`."
);
const AGENT_CLASS_PROMPT: &str = concat!(
    r"- `@agent` classes: docstring-only async methods are typed model calls, ",
    r"annotated fields durable state. `help(agent)`."
);
const EXT_INTRO: &str = concat!(
    "Tools from Pi extensions are pre-imported async skills in the REPL, not separate ",
    "tools. `r = await tools.call(\"name\", {\"key\": value})` or `await tools.<name>(key=value)` ",
    "runs one in the host with its real context and returns a ToolResult: the text as a ",
    "string (kept whole up to 256 KiB, so keep it in a variable and print only what you ",
    "need), `.details` (structured, or None) and `.json()` to parse a JSON reply; a ",
    "failing tool raises ToolError. `await tools.list()` and `await tools.describe(name)` ",
    "give names, descriptions and JSON-schema parameters. "
);
const MCP_TAIL: &str = concat!(
    "are reached through the `mcp` namespace: `await mcp.servers()`, ",
    "`await mcp.tools(\"server\")` (tool names), `await mcp.describe(\"tool\")` ",
    "(its parameters), `await mcp.search(\"query\")`, and ",
    "`r = await mcp.call(\"tool\", key=value, ...)`, whose keyword arguments are the MCP ",
    "tool's arguments (or `await mcp.<server>.<tool>(...)`, with `-` in the server name ",
    "written as `_`). Gateway errors (unknown tool, server not connected, auth required) ",
    "raise McpError."
);
const SLOW_HEAD: &str = concat!(
    "Slow calls never hold you: a plain call still running after 30 s keeps running in ",
    "the host (`r.running` True, `r.call` its ToolCall) and its completion arrives as a ",
    "`<runtime_event kind=\"tool_done\">`"
);
const SLOW_BODY: &str = concat!(
    " whose fetch returns the result (`await tools.result(id)`). `yield_after=0` returns ",
    "a ToolCall handle at once (`await call.result()` waits, `await call.cancel()` stops ",
    "it); `yield_after=None` waits however long it takes. Run independent calls together ",
    "in one cell with `asyncio.gather` and keep ids and results in variables. For a ",
    "start-run/wait-run pair (such as Exa's `exa_agent_create_run` and ",
    "`exa_agent_wait_run`), start every run in one cell, then leave the waits running as ",
    "calls instead of blocking the turn:\n",
    "```python\n",
    "queries = [\"first question\", \"second question\"]\n",
    "runs = await asyncio.gather(*(mcp.call(\"exa-agent_exa_agent_create_run\", ",
    "query=q, effort=\"medium\") for q in queries))\n",
    "run_ids = [r.json()[\"id\"] for r in runs]  # the id field as the reply names it: ",
    "print(runs[0]) once if unsure\n",
    "waits = await asyncio.gather(*(mcp.call(\"exa-agent_exa_agent_wait_run\", ",
    "run_id=i, yield_after=0) for i in run_ids))\n",
    "```\n"
);
const DELEGATION_HEAD: &str = concat!(
    "## Delegation\n",
    "`h = await rlm.spawn(brief, name=...)` starts a subagent (own REPL, your tools and ",
    "files, not your chat). Spawn only for independent multi-step work, with a ",
    "self-contained brief (goal, paths, constraints, what to return), several at once; ",
    "`depth=N` lets a child delegate too (≤3 levels). Children editing files: ",
    "`worktree=True` each (coupled work in one brief), then `await rlm.merge(hs)`; ",
    "`cwd=dir` starts a child in another directory, and its worktree branches from the ",
    "repository there. Then do only work no child owns; never check on children's files, ",
    "logs or progress: results come to you. With nothing of your own left, "
);
const DELEGATION_TAIL: &str = concat!(
    ". Trust only verdicts whose `check.outcome` is \"verified\"; re-check the rest. ",
    "`help(rlm.spawn)`.\n",
    "If you are a subagent, do the brief yourself (spawn only if given depth), then ",
    "`await rlm.finish(status, summary, evidence=[...], changed_files=[...])` and reply ",
    "briefly with paths and uncertainties.\n",
    "Typed agents, graphs, jobs: `help(agents)`, `help(workflows)`, `help(background)`."
);

const TYPED_MEMORY: &str = concat!(
    " A fact tied to files can be typed: `memory.propose(text, evidence, type=\"pitfall\", ",
    "situation=\"...\", path_globs=[\"src/**\"])`; a `[memory] <id> <type>: <situation>` ",
    "line on a result points at one matching a file you changed (`await memory.get(id)`). ",
    "Quote the file in the evidence (`{\"ref\": \"src/a.rs:12\", \"quote\": \"<its text>\"}) ",
    "and recall marks the memory stale once that text is gone."
);
const IMAGES_PROMPT: &str = concat!(
    "- `await rlm.images.generate(prompt, size=\"16:9\")` makes an image and saves it to ",
    "a file: `{\"paths\": [...], \"model\": ...}` (`help(rlm.images)`)."
);
const SCHEDULE_PROMPT: &str = concat!(
    "- Interpret explicit requests like \"keep watching\", \"babysit this PR\", ",
    "\"loop this every 5 minutes\", \"stop watching\" or \"cancel the loop\" via ",
    "`help(schedule)` (Opening a PR alone never requests monitoring). Use ",
    "`schedule.watch_pr` (after `gh pr view --json number,url`) or `schedule.loop` ",
    "(or `await schedule.every(\"1h\", prompt)` / `schedule.at`), and stop with ",
    "`schedule.list()` + `schedule.cancel(id_or_name)`.\n",
    "- Bounds & safety: unchanged polls do not wake a model; Closed/merged ends both; ",
    "three consecutive failures stop; capped at 24h and 100 model wakes. Never merge ",
    "without separate authorization; permission to monitor never grants permission for ",
    "unrelated outward actions."
);
const DIAGRAM_PROMPT: &str = concat!(
    "- `await diagram.mermaid(text)` renders Mermaid to an SVG and PNG in your theme ",
    "and shows the user the PNG; you get its path (`help(diagram)`)."
);
const PERSISTENT_PROMPT: &str = concat!(
    "Persistent agents: `h = await rlm.spawn(brief, name=..., keep=True)` stays alive ",
    "across restarts; `await rlm.ask(h, question)` asks a follow-up without re-reading ",
    "its files. `await swarm.route(question)` finds agents with matching context; ",
    "`swarm.send`/`swarm.inbox`, `board` (exclusive claims) and `notes` are shared ",
    "durable records."
);
const DELEGATION_RUST: &str = concat!(
    "`context=\"retrieve\"` lets a fresh child look up this session's log instead of ",
    "re-sending your transcript (`context=\"fork\"`). `await rlm.progress()` forecasts ",
    "running children (never poll). Subagents report leftover work via ",
    "`rlm.finish(..., left=[...])` for the root to settle. `await budget.estimate(plan)` ",
    "prices planned work before starting (`help(budget.estimate)`)."
);
const PROCEDURE_SKILLS_PROMPT: &str = concat!(
    "- Procedure skills (`procedure:`): walk with `run = await skills.run(name, input={...})` ",
    "and verify each segment via `await run.check()` (`help(skills.run)`)."
);
const SESSIONS_PROMPT: &str = concat!(
    "- `await sessions.search(\"regex\", days=7)` searches stored sessions; read hits ",
    "with `await sessions.read(span, around=5)` and cite by span (`help(sessions)`)."
);
const JUDGE_PROMPT: &str = concat!(
    "- `await judge.decide(state, questions, kind=...)` runs closed-form checks ",
    "(`expect={...}` escalates disputes) for batch/background verification (`help(judge)`)."
);
const RELATIONS_PROMPT: &str = concat!(
    "- Before changing a config key, route, table or tests, run ",
    "`await knowledge.relations(paths=[...])` to check cached repo dependencies; in repos ",
    "with `.ael/`, also run `await knowledge.contract(paths=[...])` (`help(knowledge)`)."
);
const RESULT_FOOTER: &str = concat!(
    "Each rlm result ends with `[t+<time since the session started> ",
    "ctx <tokens of the request that ran it>]`."
);
const CONTRACTS_PROMPT: &str = concat!(
    "Contracts: `rlm.spawn(brief, name=..., contract={\"checks\": ",
    "[{\"run\": \"cargo test -q\"}, {\"changed_files_within\": [\"src/**\"]}]}, ",
    "hop={\"retry\": 1})` makes the host run the checks itself when the child ends, and ",
    "its result's `check[\"contract\"][\"verdict\"]` is \"verified\" or \"contract_failed\" ",
    "(`help(rlm.spawn)`)."
);
const RLM_ERGONOMICS_PROMPT: &str = concat!(
    "- Batch concurrent awaits with `await rlm.gather(coros, limit=8)` (or `tools.batch`); ",
    "spilled cell stdout is auto-bound as `last_output`, and `await ctx.export()` loads ",
    "your active branch as a handle."
);

/// Guideline bullets for the `rlm` tool, depending on whether native file tools are active too.
pub fn rlm_tool_guidelines(active_tools: &[&str]) -> Vec<String> {
    let native = NATIVE_FILE_TOOLS
        .iter()
        .any(|name| active_tools.contains(name));
    let bullet = if native {
        concat!(
            "Use the rlm tool for multi-step or data-heavy work: load and process data ",
            "in Python, keep it in variables across calls, and print only what you need"
        )
    } else {
        concat!(
            "Do all work through the rlm tool; batch related steps into one cell ",
            "and keep intermediate results in variables"
        )
    };
    vec![bullet.to_string()]
}

/// Flattened and cut to 120 characters with an ellipsis, like the TS `slice(0, 119) + "…"`.
fn one_line(text: &str) -> String {
    let flat = jsrt::string::flatten(text);
    if flat.chars().count() > 120 {
        format!("{}…", flat.chars().take(119).collect::<String>())
    } else {
        flat
    }
}

/// How to call extension tools (and MCP servers through `mcp`) from Python; `None` without tools.
pub fn extension_tools_prompt(
    tools: &[ExtensionToolSummary],
    mcp_servers: &[String],
    native: &[String],
    delivery: EventDelivery,
) -> Option<String> {
    let repl: Vec<&ExtensionToolSummary> = tools
        .iter()
        .filter(|tool| !native.contains(&tool.name))
        .collect();
    if repl.is_empty() {
        return None;
    }
    let mut listed: Vec<String> = repl
        .iter()
        .take(EXTENSION_TOOLS_LISTED)
        .map(|tool| {
            let line = one_line(&tool.description);
            let line = if line.is_empty() {
                "(no description)".to_string()
            } else {
                line
            };
            format!("- {}: {line}", tool.name)
        })
        .collect();
    if repl.len() > EXTENSION_TOOLS_LISTED {
        listed.push(format!(
            "- … {} more: `await tools.list()`",
            repl.len() - EXTENSION_TOOLS_LISTED
        ));
    }
    let mut parts = vec![
        "## Extension tools".to_string(),
        format!("{EXT_INTRO}Available:\n{}", listed.join("\n")),
    ];
    if repl.iter().any(|tool| tool.name == "mcp") {
        let servers: Vec<&str> = mcp_servers.iter().take(12).map(String::as_str).collect();
        let named = if servers.is_empty() {
            String::new()
        } else {
            format!(" ({})", servers.join(", "))
        };
        parts.push(format!("MCP servers{named} {MCP_TAIL}"));
    }
    let next_call = delivery == EventDelivery::NextCall;
    let suffix = if next_call {
        " (at the top of your next rlm result)"
    } else {
        ""
    };
    let tail = if next_call {
        concat!(
            "Then do other work: each wait's completion arrives as a runtime event with ",
            "a later rlm result; await the ones your answer needs before replying."
        )
    } else {
        "Then do other work or end your turn: each wait's completion arrives as a runtime event."
    };
    parts.push(format!("{SLOW_HEAD}{suffix}{SLOW_BODY}{tail}"));
    Some(parts.join("\n\n"))
}

fn delegation_prompt(delivery: EventDelivery, host_waits: bool) -> String {
    let wait = match (delivery, host_waits) {
        (EventDelivery::Wake, true) => concat!(
            "end your turn: each end arrives as a `child_done` event, and ",
            "`await rlm.collect(hs)` then returns the results ",
            "(it does not wait: while a selected child runs it raises)"
        ),
        (EventDelivery::Wake, false) => {
            "`await rlm.collect(hs)` (free), or end your turn: each end arrives as a `child_done` event"
        }
        _ => "`await rlm.collect(hs)` (free)",
    };
    format!("{DELEGATION_HEAD}{wait}{DELEGATION_TAIL}")
}

fn effective_delivery(delivery: EventDelivery, subagent: bool) -> EventDelivery {
    match delivery {
        EventDelivery::Wake if subagent => EventDelivery::NextCall,
        other => other,
    }
}

fn skills_section(active_tools: &[&str], subagent: bool) -> String {
    let bash = if active_tools.contains(&"bash") {
        BASH_SKILL_WITH_TOOL
    } else if subagent {
        BASH_SKILL_SUBAGENT
    } else {
        BASH_SKILL
    };
    let edit = if active_tools.contains(&"edit") {
        EDIT_SKILL_WITH_TOOL
    } else {
        EDIT_SKILL
    };
    ["## Skills", bash, READ_SKILL, edit, PROJECT_ENV].join("\n")
}

fn runtime_section(
    options: &RuntimeGuideOptions,
    delivery: EventDelivery,
    subagent: bool,
) -> String {
    let events = match delivery {
        EventDelivery::Off => ASYNC_EVENTS_OFF,
        _ if subagent => ASYNC_EVENTS_SUBAGENT,
        EventDelivery::NextCall => ASYNC_EVENTS_NEXT_CALL,
        EventDelivery::Wake => ASYNC_EVENTS,
    };
    let mut runtime = if options.hints {
        RUNTIME.replacen("before guessing.", &format!("before guessing. {HINTS_LINE}"), 1)
    } else {
        RUNTIME.to_string()
    };
    if options.durable_apis && options.result_footer {
        runtime.push('\n');
        runtime.push_str(RESULT_FOOTER);
    }
    format!("{runtime}\n{events}")
}

fn delegation_section(
    options: &RuntimeGuideOptions,
    delivery: EventDelivery,
    persistent: bool,
    swarm: bool,
) -> String {
    let delegation = delegation_prompt(delivery, options.host_waits);
    if persistent {
        format!(
            "{delegation}\n{PERSISTENT_PROMPT} {CONTRACTS_PROMPT} `help(swarm)`.\n{DELEGATION_RUST}"
        )
    } else if options.durable_apis && swarm {
        format!("{delegation}\n{CONTRACTS_PROMPT}\n{DELEGATION_RUST}")
    } else if options.durable_apis {
        format!("{delegation}\n{DELEGATION_RUST}")
    } else {
        delegation
    }
}

fn other_apis_section(options: &RuntimeGuideOptions, persistent: bool, subagent: bool) -> String {
    let context = if options.external_root {
        format!("## Other APIs\n{CODE_SKILLS_PROMPT}\n{AGENT_CLASS_PROMPT}")
    } else {
        format!("## Other APIs\n{CONTEXT_PROMPT}\n{CODE_SKILLS_PROMPT}\n{AGENT_CLASS_PROMPT}")
    };
    if !options.durable_apis {
        return format!("{context}\n{MEMORY}");
    }
    let schedule = if persistent && !subagent {
        format!("\n{SCHEDULE_PROMPT}")
    } else {
        String::new()
    };
    let procedure = match options.memory {
        MemoryGuidance::Purpose => "",
        MemoryGuidance::PurposeAndProcedure => MEMORY_PROCEDURE,
    };
    let topics = if options.memory_topics {
        MEMORY_TOPICS
    } else {
        ""
    };
    format!(
        "{context}\n{RLM_ERGONOMICS_PROMPT}\n{PROCEDURE_SKILLS_PROMPT}\n\
         {MEMORY_RUST}{procedure}{TYPED_MEMORY}{topics}\n\
         {SESSIONS_PROMPT}\n{JUDGE_PROMPT}\n{RELATIONS_PROMPT}\n\
         {IMAGES_PROMPT}{schedule}\n{DIAGRAM_PROMPT}"
    )
}

/// The runtime guide for the system prompt when `rlm` is among the active tools.
pub fn rlm_runtime_prompt(active_tools: &[&str], options: &RuntimeGuideOptions) -> Option<String> {
    if !active_tools.contains(&"rlm") {
        return None;
    }
    let subagent = matches!(options.reader, GuideReader::Subagent { .. });
    let delivery = effective_delivery(options.delivery, subagent);
    let extension_tools = extension_tools_prompt(
        &options.extension_tools,
        &options.mcp_servers,
        &options.native_extension_tools,
        delivery,
    );
    let swarm = options.reader != GuideReader::Subagent { swarm: false };
    let persistent = options.durable_apis && swarm && !(options.external_root && subagent);
    let mut parts = vec![
        runtime_section(options, delivery, subagent),
        skills_section(active_tools, subagent),
        SEARCH_FIRST.to_string(),
        format!("## Bounded inference\n{INFERENCE_PROMPT}"),
    ];
    parts.extend(extension_tools);
    parts.push(delegation_section(options, delivery, persistent, swarm));
    parts.push(other_apis_section(options, persistent, subagent));
    Some(parts.join("\n\n"))
}
