//! `ultron telemetry ...`: sync this machine's session journals into the telemetry store (`agent_telemetry`) and
//! query it for repeated work, tool friction, timelines, cost and frozen scopes.

use crate::Env;
use telemetry::query::{self, CostGroupBy, QueryFilter};
use telemetry::{
    ActionRow, CostReport, ExportReport, PatternRow, ScopeRow, SessionRow, SummaryReport, SyncReport,
};
use std::io::Write;
use std::path::PathBuf;
use ultron_json::JsonEncode;
use ultron_sqlite::Connection;

const USAGE: &str = "Usage: ultron telemetry <command> [options]

Commands:
  sync                     Project changed session files into the store
  summary                  Sessions, actions, errors, tokens, cost and top tools
  sessions                 Sessions, newest first
  actions                  Tool calls and rlm operations
  action <id>              One action in full
  timeline <session id>    A session's actions in order
  patterns                 Repeated commands, grouped by their normalized form
  cost                     Tokens and cost by model or session
  scope freeze|list|show|delete [name]
                           Frozen scopes pin later queries to what they saw
  export --atel <path>     Write the actions as an Atel events table

Options:
  --json             JSON output
  --days N           Only the last N days
  --scope NAME       Only what the frozen scope NAME saw
  --all              Every project, not only the current directory
  --limit N          At most N rows
  --min-count N      patterns: the fewest repeats shown (default 2)
  --search TEXT      Actions whose command, input or output contains TEXT
  --tool NAME        Actions of tool NAME
  --kind tool|rlm_op Actions of one kind
  --failed           Failed actions only
  --session ID       Only session ID
  --by model|session cost: the grouping (default model)
  --no-sync          Query the store as it is, without syncing first
  --db PATH          The store (default <agent dir>/telemetry.sqlite)";

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, PartialEq)]
enum Sub {
    Help,
    Sync,
    Summary,
    Sessions,
    Actions,
    Action(String),
    Timeline(String),
    Patterns,
    Cost,
    ScopeFreeze(String),
    ScopeList,
    ScopeShow(String),
    ScopeDelete(String),
    Export(PathBuf),
}

#[derive(Debug, PartialEq)]
struct Options {
    sub: Sub,
    json: bool,
    days: Option<u32>,
    scope: Option<String>,
    all: bool,
    limit: Option<usize>,
    min_count: u32,
    search: Option<String>,
    tool: Option<String>,
    kind: Option<String>,
    failed: bool,
    session: Option<String>,
    by: CostGroupBy,
    no_sync: bool,
    db: Option<PathBuf>,
    atel: Option<PathBuf>,
}

fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// `ultron telemetry ...`; `None` when `args` is not a telemetry command (a prompt that starts with "telemetry").
pub fn run(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Option<Result<i32, String>> {
    const COMMANDS: &[&str] = &[
        "help", "-h", "--help", "sync", "summary", "sessions", "actions", "action", "timeline", "patterns", "cost",
        "scope", "export",
    ];
    if args.first().is_some_and(|first| !COMMANDS.contains(&first.as_str())) {
        return None;
    }
    Some(match parse(args) {
        Ok(options) if options.sub == Sub::Help => writeln!(out, "{USAGE}").map(|()| 0).map_err(io),
        Ok(options) => execute(&options, env, out),
        Err(message) => writeln!(err, "Error: {message}\n\n{USAGE}").map(|()| 2).map_err(io),
    })
}

impl Default for Options {
    fn default() -> Options {
        Options {
            sub: Sub::Help,
            json: false,
            days: None,
            scope: None,
            all: false,
            limit: None,
            min_count: 2,
            search: None,
            tool: None,
            kind: None,
            failed: false,
            session: None,
            by: CostGroupBy::Model,
            no_sync: false,
            db: None,
            atel: None,
        }
    }
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut words: Vec<&str> = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Options::default()),
            flag if flag.starts_with("--") => options.flag(flag, || rest.next().cloned())?,
            word => words.push(word),
        }
    }
    options.sub = subcommand(&words, options.atel.take())?;
    Ok(options)
}

impl Options {
    fn flag(&mut self, flag: &str, next: impl FnOnce() -> Option<String>) -> Result<(), String> {
        match flag {
            "--json" => self.json = true,
            "--all" => self.all = true,
            "--failed" => self.failed = true,
            "--no-sync" => self.no_sync = true,
            _ if VALUED.contains(&flag) => {
                return self.valued(flag, next().ok_or_else(|| format!("{flag} needs a value"))?);
            }
            _ => return Err(format!("Unknown option {flag}")),
        }
        Ok(())
    }

    fn valued(&mut self, flag: &str, value: String) -> Result<(), String> {
        match flag {
            "--days" => self.days = Some(number(&value, flag)?),
            "--limit" => self.limit = Some(number(&value, flag)?),
            "--min-count" => self.min_count = number(&value, flag)?,
            "--scope" => self.scope = Some(value),
            "--search" => self.search = Some(value),
            "--tool" => self.tool = Some(value),
            "--session" => self.session = Some(value),
            "--db" => self.db = Some(PathBuf::from(value)),
            "--atel" => self.atel = Some(PathBuf::from(value)),
            "--kind" if value == "tool" || value == "rlm_op" => self.kind = Some(value),
            "--kind" => return Err(format!("--kind is tool or rlm_op, not {value}")),
            "--by" if value == "model" => self.by = CostGroupBy::Model,
            "--by" if value == "session" => self.by = CostGroupBy::Session,
            _ => return Err(format!("--by is model or session, not {value}")),
        }
        Ok(())
    }
}

const VALUED: &[&str] = &[
    "--days",
    "--limit",
    "--min-count",
    "--scope",
    "--search",
    "--tool",
    "--session",
    "--db",
    "--atel",
    "--kind",
    "--by",
];

fn subcommand(words: &[&str], atel: Option<PathBuf>) -> Result<Sub, String> {
    let owned = |s: &str| s.to_string();
    Ok(match (words, atel) {
        ([] | ["help"], None) => Sub::Help,
        (["sync"], None) => Sub::Sync,
        (["summary"], None) => Sub::Summary,
        (["sessions"], None) => Sub::Sessions,
        (["actions"], None) => Sub::Actions,
        (["action", id], None) => Sub::Action(owned(id)),
        (["timeline", id], None) => Sub::Timeline(owned(id)),
        (["patterns"], None) => Sub::Patterns,
        (["cost"], None) => Sub::Cost,
        (["scope", "freeze", name], None) => Sub::ScopeFreeze(owned(name)),
        (["scope", "list"], None) => Sub::ScopeList,
        (["scope", "show", name], None) => Sub::ScopeShow(owned(name)),
        (["scope", "delete", name], None) => Sub::ScopeDelete(owned(name)),
        (["export"], Some(path)) => Sub::Export(path),
        (["export"], None) => return Err("export needs --atel <path>".into()),
        (_, Some(_)) => return Err("--atel belongs to export".into()),
        (words, None) => return Err(format!("Unknown telemetry command: {}", words.join(" "))),
    })
}

fn number<T: std::str::FromStr>(text: &str, flag: &str) -> Result<T, String> {
    text.parse()
        .map_err(|_| format!("{flag} needs a non-negative number, not {text}"))
}

/// The open store and what every query of one run shares.
struct Store {
    conn: Connection,
    now: i64,
    /// The cwd queries and syncs are limited to; `None` with `--all`.
    cwd: Option<String>,
}

impl Store {
    fn open(options: &Options, env: &Env) -> Result<Store, String> {
        let db = options
            .db
            .clone()
            .unwrap_or_else(|| env.agent_dir().join("telemetry.sqlite"));
        Ok(Store {
            conn: telemetry::open(&db)?,
            now: jsrt::date::now_ms(),
            cwd: (!options.all).then(|| env.cwd.to_string_lossy().into_owned()),
        })
    }

    fn sync(&mut self, env: &Env) -> Result<SyncReport, String> {
        let agent_dir = env.agent_dir();
        let session_dir = crate::instance(env, false).default_session_dir(&agent_dir);
        let roots = session_core::compose::store_roots(&agent_dir, &env.home, session_dir.parent());
        telemetry::sync(&mut self.conn, &roots, self.cwd.as_deref(), None, self.now)
    }

    fn filter(&self, options: &Options) -> QueryFilter {
        QueryFilter {
            search: options.search.clone(),
            tool: options.tool.clone(),
            kind: options.kind.clone(),
            status: None,
            failed_only: options.failed,
            session_id: options.session.clone(),
            scope: options.scope.clone(),
            cwd: self.cwd.clone(),
            since_ms: options.days.map(|days| self.now - i64::from(days) * DAY_MS),
            limit: options.limit,
        }
    }
}

fn execute(options: &Options, env: &Env, out: &mut dyn Write) -> Result<i32, String> {
    let mut store = Store::open(options, env)?;
    let syncs = match options.sub {
        Sub::Sync => true,
        Sub::ScopeList | Sub::ScopeShow(_) | Sub::ScopeDelete(_) => false,
        _ => !options.no_sync,
    };
    let report = if syncs { Some(store.sync(env)?) } else { None };
    if let (Sub::Sync, Some(report)) = (&options.sub, report) {
        return emit(out, options.json, &report);
    }
    query_command(options, &store, out)
}

fn query_command(options: &Options, store: &Store, out: &mut dyn Write) -> Result<i32, String> {
    let (conn, filter, json) = (&store.conn, store.filter(options), options.json);
    match &options.sub {
        Sub::Summary => emit(out, json, &query::summary(conn, &filter)?),
        Sub::Sessions => emit(out, json, &query::sessions(conn, &filter)?),
        Sub::Actions => emit(out, json, &query::actions(conn, &filter)?),
        Sub::Timeline(id) => emit(out, json, &query::timeline(conn, id, options.limit)?),
        Sub::Action(id) => emit(
            out,
            json,
            &query::action(conn, id)?.ok_or_else(|| format!("No action {id}"))?,
        ),
        Sub::Patterns => emit(
            out,
            json,
            &query::patterns(conn, &filter, i64::from(options.min_count))?,
        ),
        Sub::Cost => emit(out, json, &query::cost(conn, &filter, options.by)?),
        Sub::ScopeFreeze(name) => emit(
            out,
            json,
            &query::scope_freeze(conn, name, store.cwd.as_deref(), store.now)?,
        ),
        Sub::ScopeList => emit(out, json, &query::scope_list(conn)?),
        Sub::ScopeShow(name) => emit(
            out,
            json,
            &query::scope_show(conn, name)?.ok_or_else(|| format!("No scope {name}"))?,
        ),
        Sub::ScopeDelete(name) if query::scope_delete(conn, name)? => {
            emit(out, json, &Deleted { deleted: name.clone() })
        }
        Sub::ScopeDelete(name) => Err(format!("No scope {name}")),
        Sub::Export(path) => emit(out, json, &telemetry::export_atel(conn, path, &filter)?),
        Sub::Help | Sub::Sync => unreachable!("answered before querying"),
    }
}

/// The human-readable form of a command's answer; `--json` prints the value itself.
trait Human {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()>;
}

fn emit<T: JsonEncode + Human>(out: &mut dyn Write, json: bool, value: &T) -> Result<i32, String> {
    if json {
        let text = ultron_json::to_json_string_pretty(value);
        writeln!(out, "{text}").map_err(io)?;
    } else {
        value.human(out).map_err(io)?;
    }
    Ok(0)
}

struct Deleted {
    deleted: String,
}

impl JsonEncode for Deleted {
    fn to_json(&self) -> ultron_json::JsonValue {
        json!({ "deleted": self.deleted })
    }
}

impl Human for Deleted {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        writeln!(w, "Deleted scope {}", self.deleted)
    }
}

impl Human for SyncReport {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        writeln!(
            w,
            "Scanned {}, ingested {}, unchanged {}, errors {}",
            self.scanned,
            self.ingested,
            self.skipped,
            self.errors.len()
        )?;
        self.errors.iter().try_for_each(|e| writeln!(w, "  {e}"))
    }
}

impl Human for ExportReport {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        writeln!(w, "Exported {} events to {}", self.exported_events, self.target_path)
    }
}

impl Human for SummaryReport {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        writeln!(w, "Sessions  {}", self.sessions)?;
        writeln!(w, "Actions   {} ({} rlm ops)", self.actions, self.rlm_ops)?;
        writeln!(w, "Errors    {}", self.errors)?;
        writeln!(w, "Pending   {}", self.pending)?;
        writeln!(w, "Tokens    {}", self.total_tokens)?;
        writeln!(w, "Cost      ${:.4}", self.total_cost)?;
        if self.top_tools.is_empty() {
            return Ok(());
        }
        writeln!(w)?;
        table_of(w, &["TOOL", "COUNT", "ERRORS"], &self.top_tools, |t| {
            vec![t.tool_name.clone(), t.count.to_string(), t.error_count.to_string()]
        })
    }
}

impl Human for CostReport {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let key = match self.group_by {
            CostGroupBy::Model => "MODEL",
            CostGroupBy::Session => "SESSION",
        };
        table_of(w, &[key, "MESSAGES", "TOKENS", "COST"], &self.rows, |r| {
            vec![
                r.key.clone(),
                r.messages.to_string(),
                r.total_tokens.to_string(),
                format!("${:.4}", r.total_cost),
            ]
        })?;
        writeln!(w, "Total: {} tokens, ${:.4}", self.total_tokens, self.total_cost)
    }
}

impl Human for Vec<ScopeRow> {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        table_of(w, &["NAME", "CREATED", "SESSIONS", "CWD"], self, |s| {
            vec![
                s.name.clone(),
                jsrt::date::iso_string(s.created_at),
                s.session_ids.len().to_string(),
                s.cwd.clone().unwrap_or_else(|| "(all)".into()),
            ]
        })
    }
}

impl Human for ScopeRow {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        writeln!(w, "Scope    {}", self.name)?;
        writeln!(w, "Created  {}", jsrt::date::iso_string(self.created_at))?;
        writeln!(w, "Cwd      {}", self.cwd.as_deref().unwrap_or("(all)"))?;
        let sessions: Vec<_> = self.max_seq.iter().collect();
        writeln!(w)?;
        table_of(w, &["SESSION", "MAX SEQ"], &sessions, |(id, seq)| {
            vec![id.to_string(), seq.to_string()]
        })
    }
}

impl Human for Vec<SessionRow> {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let headers = ["ID", "MODIFIED", "MODEL", "ACTIONS", "ERRORS", "TOKENS", "COST", "NAME"];
        table_of(w, &headers, self, |s| {
            vec![
                s.id.clone(),
                jsrt::date::iso_string(s.modified_at),
                s.model.clone().unwrap_or_default(),
                s.action_count.to_string(),
                s.error_count.to_string(),
                s.total_tokens.to_string(),
                format!("${:.4}", s.total_cost),
                cell(s.name.as_deref().unwrap_or(&s.cwd)),
            ]
        })
    }
}

impl Human for Vec<ActionRow> {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        table_of(w, &["ID", "TOOL", "STATUS", "EXIT", "TIME", "COMMAND"], self, |a| {
            vec![
                a.id.clone(),
                a.tool_name.clone(),
                a.status.clone(),
                a.exit_code.map_or_else(String::new, |c| c.to_string()),
                a.duration_ms.map_or_else(String::new, |d| format!("{d}ms")),
                cell(a.command.as_deref().or(a.input_preview.as_deref()).unwrap_or("")),
            ]
        })
    }
}

impl Human for ActionRow {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let fields = [
            ("id", Some(self.id.clone())),
            ("session", Some(self.session_id.clone())),
            ("seq", Some(self.seq.to_string())),
            ("parent", self.parent_action_id.clone()),
            ("kind", Some(self.kind.clone())),
            ("tool", Some(self.tool_name.clone())),
            ("status", Some(self.status.clone())),
            ("exit code", self.exit_code.map(|c| c.to_string())),
            ("duration", self.duration_ms.map(|d| format!("{d}ms"))),
            ("started", Some(jsrt::date::iso_string(self.started_at))),
            ("span", Some(self.span.clone())),
            ("command", self.command.clone()),
            ("normalized", self.normalized_command.clone()),
        ];
        for (label, value) in fields.iter().filter_map(|(l, v)| Some((l, v.as_ref()?))) {
            writeln!(w, "{label:<11}{value}")?;
        }
        let blocks = [
            ("Input", &self.input_preview),
            ("Output", &self.output_preview),
            ("Error", &self.error_text),
        ];
        for (label, value) in blocks.iter().filter_map(|(l, v)| Some((l, v.as_ref()?))) {
            writeln!(w, "\n{label}:\n{value}")?;
        }
        Ok(())
    }
}

impl Human for Vec<PatternRow> {
    fn human(&self, w: &mut dyn Write) -> std::io::Result<()> {
        table_of(w, &["COUNT", "ERRORS", "AVG", "TOOL", "PATTERN"], self, |p| {
            vec![
                p.count.to_string(),
                p.error_count.to_string(),
                p.avg_duration_ms.map_or_else(String::new, |d| format!("{d:.0}ms")),
                p.tool_name.clone(),
                cell(&p.normalized_command),
            ]
        })
    }
}

const CELL_CHARS: usize = 60;

fn cell(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= CELL_CHARS {
        line
    } else {
        let mut cut: String = line.chars().take(CELL_CHARS - 1).collect();
        cut.push('…');
        cut
    }
}

fn table_of<T>(
    w: &mut dyn Write,
    headers: &[&str],
    items: &[T],
    row: impl Fn(&T) -> Vec<String>,
) -> std::io::Result<()> {
    let rows: Vec<Vec<String>> = items.iter().map(row).collect();
    if rows.is_empty() {
        return writeln!(w, "(none)");
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (width, value) in widths.iter_mut().zip(row) {
            *width = (*width).max(value.chars().count());
        }
    }
    let line = |w: &mut dyn Write, values: &mut dyn Iterator<Item = &str>| {
        let cells: Vec<String> = values
            .zip(&widths)
            .map(|(value, width)| format!("{value:<width$}"))
            .collect();
        writeln!(w, "{}", cells.join("  ").trim_end())
    };
    line(w, &mut headers.iter().copied())?;
    rows.iter()
        .try_for_each(|row| line(w, &mut row.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultron_json::JsonValue as Value;
    use session_journal::{SessionRepo, TestClock};
    use std::path::Path;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn parse_reads_subcommands_and_flags() {
        let options = parse(&args(
            "actions --json --days 3 --scope s --all --limit 5 --search git --tool bash --kind rlm_op --failed \
             --session x --no-sync --db /d.sqlite",
        ))
        .unwrap();
        assert_eq!(
            options,
            Options {
                sub: Sub::Actions,
                json: true,
                days: Some(3),
                scope: Some("s".into()),
                all: true,
                limit: Some(5),
                search: Some("git".into()),
                tool: Some("bash".into()),
                kind: Some("rlm_op".into()),
                failed: true,
                session: Some("x".into()),
                no_sync: true,
                db: Some("/d.sqlite".into()),
                ..Options::default()
            }
        );
        assert_eq!(parse(&args("patterns")).unwrap().min_count, 2, "default min count");
        assert_eq!(parse(&args("cost --by session")).unwrap().by, CostGroupBy::Session);
        assert_eq!(
            parse(&args("scope freeze q1")).unwrap().sub,
            Sub::ScopeFreeze("q1".into())
        );
        assert_eq!(parse(&args("timeline abc")).unwrap().sub, Sub::Timeline("abc".into()));
        assert_eq!(
            parse(&args("export --atel out.db")).unwrap().sub,
            Sub::Export("out.db".into())
        );
        for help in ["", "help", "--help", "summary -h"] {
            assert_eq!(parse(&args(help)).unwrap().sub, Sub::Help, "{help:?}");
        }
        for (line, message) in [
            ("export", "export needs --atel"),
            ("summary --atel x", "--atel belongs to export"),
            ("actions --kind bogus", "--kind is tool or rlm_op"),
            ("cost --by day", "--by is model or session"),
            ("summary --days", "--days needs a value"),
            ("summary --days -1", "--days needs a non-negative number"),
            ("summary --wat", "Unknown option --wat"),
            ("scope freeze", "Unknown telemetry command: scope freeze"),
        ] {
            let error = parse(&args(line)).unwrap_err();
            assert!(error.contains(message), "{line}: {error}");
        }
    }

    fn run_line(env: &Env, line: &str) -> (Option<i32>, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args(line), env, &mut out, &mut err).map(Result::unwrap);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    fn json_of(env: &Env, line: &str) -> Value {
        let (code, out, err) = run_line(env, line);
        assert_eq!(code, Some(0), "{line}: {err}");
        ultron_json::from_json_str(&out).unwrap_or_else(|e| panic!("{line}: {e}: {out}"))
    }

    fn call(id: &str, command: &str) -> Value {
        json!({"role": "assistant", "model": "m1",
               "content": [{"type": "toolCall", "id": id, "name": "bash", "arguments": {"command": command}}],
               "usage": {"totalTokens": 10, "cost": {"total": 0.5}}})
    }

    fn result(id: &str, text: &str, is_error: bool) -> Value {
        json!({"role": "toolResult", "toolCallId": id, "toolName": "bash",
               "content": [{"type": "text", "text": text}], "isError": is_error})
    }

    /// A session in `cwd` under the agent dir's session store: one failing `cargo test` and three `git show <sha>`.
    fn write_session(agent_dir: &Path, cwd: &str, id: &str) {
        let repo = SessionRepo::new(&agent_dir.join("sessions"), TestClock::shared(jsrt::date::now_ms(), 10));
        let mut session = repo.create(cwd, Some(id), None).unwrap();
        session
            .commit(&[session_journal::Write::set("ultron.branch.tip", "main", Value::Null)])
            .unwrap();
        let mut messages = vec![
            call("t", "cargo test -p x"),
            result("t", "failed\n[exit code 101]", true),
        ];
        for (index, sha) in ["3f2a9c1d", "4e5b6c7d", "8a9b0c1d"].iter().enumerate() {
            let call_id = format!("g{index}");
            messages.push(call(&call_id, &format!("git show {sha} --stat")));
            messages.push(result(&call_id, "ok", false));
        }
        for message in messages {
            session.append_message("main", message).unwrap();
        }
    }

    #[test]
    fn telemetry_cli_syncs_queries_scopes_and_exports() {
        let dir = crate::test_temp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let (home, project) = (dir.path().join("home"), dir.path().join("project"));
        std::fs::create_dir_all(&project).unwrap();
        let agent_dir = dir.path().join("agent");
        let agent = agent_dir.to_string_lossy().into_owned();
        let env = Env {
            cwd: project.clone(),
            home,
            var: std::sync::Arc::new(move |k| (k == config::paths::ENV_AGENT_DIR).then(|| agent.clone())),
            package: dir.path().to_path_buf(),
        };
        let cwd = project.to_string_lossy();
        write_session(&agent_dir, &cwd, "s1");
        write_session(&agent_dir, "/elsewhere", "s2");
        let db = dir.path().join("t.sqlite");
        let db = db.display();

        use crate::json_ext::JsonExt;
        let sync = json_of(&env, &format!("sync --json --db {db}"));
        assert_eq!(
            (sync.at("scanned").as_i64(), sync.at("ingested").as_i64()),
            (Some(1), Some(1)),
            "{sync}"
        );
        let again = json_of(&env, &format!("sync --json --all --db {db}"));
        assert_eq!(
            (again.at("ingested").as_i64(), again.at("skipped").as_i64()),
            (Some(1), Some(1)),
            "{again}"
        );

        let summary = json_of(&env, &format!("summary --json --no-sync --db {db}"));
        assert_eq!(
            (summary.at("sessions").as_i64(), summary.at("actions").as_i64()),
            (Some(1), Some(4)),
            "{summary}"
        );
        assert_eq!(summary.at("errors").as_i64(), Some(1), "{summary}");
        let everywhere = json_of(&env, &format!("summary --json --all --db {db}"));
        assert_eq!(
            everywhere.at("sessions").as_i64(),
            Some(2),
            "--all spans projects: {everywhere}"
        );

        let failed = json_of(&env, &format!("actions --failed --json --db {db}"));
        let failed = failed.as_array().unwrap();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].at("id").as_str(), Some("s1:t"));
        assert_eq!(failed[0].at("exit_code").as_i64(), Some(101));

        let patterns = json_of(&env, &format!("patterns --json --db {db}"));
        assert_eq!(patterns.idx(0).at("normalized_command").as_str(), Some("git show <hex> --stat"), "{patterns}");
        assert_eq!(patterns.idx(0).at("count").as_i64(), Some(3));
        let rare = json_of(&env, &format!("patterns --json --min-count 4 --db {db}"));
        assert_eq!(rare, json!([]));

        let (code, text, _) = run_line(&env, &format!("actions --tool bash --limit 2 --db {db}"));
        assert_eq!(code, Some(0));
        assert!(text.starts_with("ID"), "a table with a header: {text}");
        assert_eq!(text.lines().count(), 3, "header and two rows: {text}");
        let (_, cost, _) = run_line(&env, &format!("cost --db {db}"));
        assert!(
            cost.contains("m1") && cost.contains("Total: 40 tokens, $2.0000"),
            "{cost}"
        );

        let frozen = json_of(&env, &format!("scope freeze q1 --json --db {db}"));
        assert_eq!(frozen.at("session_ids"), &json!(["s1"]), "{frozen}");
        let listed = json_of(&env, &format!("scope list --json --db {db}"));
        assert_eq!(listed.idx(0).at("name").as_str(), Some("q1"));
        let shown = json_of(&env, &format!("scope show q1 --json --db {db}"));
        assert_eq!(shown, frozen);
        let scoped = json_of(&env, &format!("summary --json --all --scope q1 --db {db}"));
        assert_eq!(scoped.at("sessions").as_i64(), Some(1), "{scoped}");
        let (code, text, _) = run_line(&env, &format!("scope delete q1 --db {db}"));
        assert_eq!((code, text.as_str()), (Some(0), "Deleted scope q1\n"));
        assert_eq!(json_of(&env, &format!("scope list --json --db {db}")), json!([]));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let missing = run(&args(&format!("scope show q1 --db {db}")), &env, &mut out, &mut err).unwrap();
        assert_eq!(missing, Err("No scope q1".into()));

        let atel = dir.path().join("out/atel.sqlite");
        let export = json_of(&env, &format!("export --atel {} --json --db {db}", atel.display()));
        assert_eq!(export.at("exported_events").as_i64(), Some(4), "{export}");
        let events: i64 = Connection::open(&atel)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM events", &[], |row| row.get(0))
            .unwrap()
            .expect("count row");
        assert_eq!(events, 4);
    }

    #[test]
    fn telemetry_cli_help_and_foreign_lines() {
        let dir = crate::test_temp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let env = Env {
            cwd: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            var: std::sync::Arc::new(|_| None),
            package: dir.path().to_path_buf(),
        };
        let (code, out, _) = run_line(&env, "--help");
        assert_eq!(code, Some(0));
        assert!(out.starts_with("Usage: ultron telemetry"), "{out}");
        let (code, _, err) = run_line(&env, "export");
        assert_eq!(code, Some(2));
        assert!(err.contains("export needs --atel"), "{err}");
        assert_eq!(
            run_line(&env, "what happened yesterday").0,
            None,
            "a prompt, not a command"
        );
        assert!(!dir.path().join(".ultron").exists(), "help and refusals open no store");
    }
}
