use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::discover::{DiscoveredComponent, DiscoveredFile, DiscoveredGraph};
use crate::model::{Error, InvariantItem, SymbolEntry};
use crate::spec::ArchitectureSpec;

pub const AEL_SPEC_REL_PATH: &str = ".ultron/spec.ael";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AelPillar {
    Intent,
    Architecture,
    Reasoning,
}

impl AelPillar {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::Architecture => "architecture",
            Self::Reasoning => "reasoning",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AelEntityKind {
    Invariant,
    Constraint,
    Requirement,
    Assumption,
    Measure,
    Component,
    State,
    Interface,
    Operation,
    Flow,
    Config,
    Decision,
    Tradeoff,
}

impl AelEntityKind {
    #[must_use]
    pub fn pillar(self) -> AelPillar {
        match self {
            Self::Invariant | Self::Constraint | Self::Requirement | Self::Assumption | Self::Measure => {
                AelPillar::Intent
            }
            Self::Component | Self::State | Self::Interface | Self::Operation | Self::Flow | Self::Config => {
                AelPillar::Architecture
            }
            Self::Decision | Self::Tradeoff => AelPillar::Reasoning,
        }
    }

    #[must_use]
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Invariant => "Invariant",
            Self::Constraint => "Constraint",
            Self::Requirement => "Requirement",
            Self::Assumption => "Assumption",
            Self::Measure => "Measure",
            Self::Component => "Component",
            Self::State => "State",
            Self::Interface => "Interface",
            Self::Operation => "Operation",
            Self::Flow => "Flow",
            Self::Config => "Config",
            Self::Decision => "Decision",
            Self::Tradeoff => "Tradeoff",
        }
    }

    #[must_use]
    pub fn ref_kind(self) -> &'static str {
        match self {
            Self::Invariant => "invariant",
            Self::Constraint => "constraint",
            Self::Requirement => "requirement",
            Self::Assumption => "assumption",
            Self::Measure => "measure",
            Self::Component => "component",
            Self::State => "state",
            Self::Interface => "interface",
            Self::Operation => "operation",
            Self::Flow => "flow",
            Self::Config => "config",
            Self::Decision => "decision",
            Self::Tradeoff => "tradeoff",
        }
    }

    #[must_use]
    pub fn from_keyword(name: &str) -> Option<Self> {
        match name {
            "Invariant" => Some(Self::Invariant),
            "Constraint" => Some(Self::Constraint),
            "Requirement" => Some(Self::Requirement),
            "Assumption" => Some(Self::Assumption),
            "Measure" => Some(Self::Measure),
            "Component" => Some(Self::Component),
            "State" => Some(Self::State),
            "Interface" => Some(Self::Interface),
            "Operation" => Some(Self::Operation),
            "Flow" => Some(Self::Flow),
            "Config" => Some(Self::Config),
            "Decision" => Some(Self::Decision),
            "Tradeoff" => Some(Self::Tradeoff),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_ref_kind(name: &str) -> Option<Self> {
        match name {
            "invariant" => Some(Self::Invariant),
            "constraint" => Some(Self::Constraint),
            "requirement" => Some(Self::Requirement),
            "assumption" => Some(Self::Assumption),
            "measure" => Some(Self::Measure),
            "component" => Some(Self::Component),
            "state" => Some(Self::State),
            "interface" => Some(Self::Interface),
            "operation" => Some(Self::Operation),
            "flow" => Some(Self::Flow),
            "config" => Some(Self::Config),
            "decision" => Some(Self::Decision),
            "tradeoff" => Some(Self::Tradeoff),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AelRef {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub member: Option<String>,
}

impl AelRef {
    #[must_use]
    pub fn new(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            id: id.into(),
            member: None,
        }
    }

    #[must_use]
    pub fn render(&self) -> String {
        let base = format!("ref.{}({})", self.kind, quote_str(&self.id));
        match &self.member {
            Some(mem) => match mem.split_once(':') {
                Some((mk, mv)) => format!("{base}.{mk}({})", quote_str(mv)),
                None => format!("{base}.{mem}"),
            },
            None => base,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelUseRule {
    pub target: AelRef,
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub via: Vec<AelRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelForbidRule {
    pub target: AelRef,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelGlobBind {
    pub pattern: String,
    #[serde(default)]
    pub purpose: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelSymbolBind {
    pub symbol: String,
    pub file: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelCodeBinding {
    pub target: AelRef,
    #[serde(default)]
    pub owns: Vec<AelGlobBind>,
    #[serde(default)]
    pub code: Vec<AelSymbolBind>,
    #[serde(default)]
    pub verified_by: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelEntity {
    pub id: String,
    pub kind: AelEntityKind,
    pub pillar: AelPillar,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub statement: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub scope: Vec<AelRef>,
    #[serde(default)]
    pub governs: Vec<AelRef>,
    #[serde(default)]
    pub assumes: Vec<AelRef>,
    #[serde(default)]
    pub implements: Vec<AelRef>,
    #[serde(default)]
    pub uses: Vec<AelUseRule>,
    #[serde(default)]
    pub forbids: Vec<AelForbidRule>,
    #[serde(default)]
    pub when_conditions: Vec<String>,
}

impl AelEntity {
    #[must_use]
    pub fn new(id: impl Into<String>, kind: AelEntityKind) -> Self {
        Self {
            id: id.into(),
            kind,
            pillar: kind.pillar(),
            title: String::new(),
            category: None,
            statement: String::new(),
            description: String::new(),
            rationale: String::new(),
            scope: Vec::new(),
            governs: Vec::new(),
            assumes: Vec::new(),
            implements: Vec::new(),
            uses: Vec::new(),
            forbids: Vec::new(),
            when_conditions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelSpec {
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub entities: Vec<AelEntity>,
    #[serde(default)]
    pub bindings: Vec<AelCodeBinding>,
}

fn default_engine() -> String {
    "builtin".to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AelDiagnosticKind {
    UnownedFile,
    DanglingRef,
    ContradictoryBoundary,
    MissingBindingTarget,
    UnverifiedInvariant,
    CliRule,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelDiagnostic {
    pub kind: AelDiagnosticKind,
    pub severity: String,
    pub entity_id: Option<String>,
    pub path: Option<String>,
    pub message: String,
    #[serde(default)]
    pub rule: Option<String>,
    #[serde(default)]
    pub line: Option<usize>,
    #[serde(default)]
    pub fix_in_code: Option<String>,
    #[serde(default)]
    pub escalate_hint: Option<String>,
    #[serde(default)]
    pub doc: Option<String>,
}

impl AelDiagnostic {
    #[must_use]
    pub fn builtin(
        kind: AelDiagnosticKind,
        severity: impl Into<String>,
        entity_id: Option<String>,
        path: Option<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            severity: severity.into(),
            entity_id,
            path,
            message: message.into(),
            rule: None,
            line: None,
            fix_in_code: None,
            escalate_hint: None,
            doc: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelAuditSummary {
    pub spec_present: bool,
    pub spec_path: String,
    pub entity_counts: BTreeMap<String, usize>,
    pub owned_files: usize,
    pub total_files: usize,
    pub unowned_files: Vec<String>,
    pub owned_public_symbols: usize,
    pub total_public_symbols: usize,
    pub diagnostics: Vec<AelDiagnostic>,
    pub entities: Vec<AelEntity>,
    pub bindings: Vec<AelCodeBinding>,
    pub raw_source: String,
    #[serde(default = "default_engine")]
    pub engine: String,
    #[serde(default)]
    pub cli_available: bool,
    #[serde(default)]
    pub cli_version: Option<String>,
    #[serde(default)]
    pub lock_status: Option<String>,
    #[serde(default)]
    pub coverage_label: Option<String>,
    #[serde(default)]
    pub spec_files: Vec<String>,
}

impl Default for AelAuditSummary {
    fn default() -> Self {
        Self {
            spec_present: false,
            spec_path: String::new(),
            entity_counts: BTreeMap::new(),
            owned_files: 0,
            total_files: 0,
            unowned_files: Vec::new(),
            owned_public_symbols: 0,
            total_public_symbols: 0,
            diagnostics: Vec::new(),
            entities: Vec::new(),
            bindings: Vec::new(),
            raw_source: String::new(),
            engine: default_engine(),
            cli_available: false,
            cli_version: None,
            lock_status: None,
            coverage_label: None,
            spec_files: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelFileContract {
    pub path: String,
    pub available: bool,
    pub owners: Vec<String>,
    pub forbids: Vec<String>,
    pub invariants: Vec<String>,
    pub verifiers: Vec<String>,
    pub raw_markdown: String,
    pub error: Option<String>,
}

#[must_use]
pub fn ael_spec_path(repo_root: &Path) -> PathBuf {
    repo_root.join(AEL_SPEC_REL_PATH)
}

pub fn load_ael_spec(repo_root: &Path) -> Result<Option<(AelSpec, String)>, Error> {
    let path = ael_spec_path(repo_root);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)?;
    let mut spec = parse_ael(&raw)?;
    spec.source_path = Some(AEL_SPEC_REL_PATH.to_string());
    Ok(Some((spec, raw)))
}

pub fn save_ael_spec(repo_root: &Path, spec: &AelSpec) -> Result<(PathBuf, String), Error> {
    let path = ael_spec_path(repo_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = render_ael(spec);
    jsrt::fs::atomic_write(&path, body.as_bytes()).map_err(|err| Error(format!("write spec.ael: {err}")))?;
    Ok((path, body))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    Str(String),
    Number(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Equals,
    Colon,
    Semicolon,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
}

struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
}

impl Lexer {
    fn new(src: &str) -> Self {
        Self {
            chars: src.chars().collect(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_trivia(&mut self) -> Result<(), Error> {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
            if self.peek() == Some('#') || (self.peek() == Some('/') && self.peek_at(1) == Some('/')) {
                while self.bump().is_some_and(|c| c != '\n') {}
                continue;
            }
            if self.peek() == Some('/') && self.peek_at(1) == Some('*') {
                self.skip_block_comment()?;
                continue;
            }
            return Ok(());
        }
    }

    fn skip_block_comment(&mut self) -> Result<(), Error> {
        let start_line = self.line;
        self.bump();
        self.bump();
        while let Some(c) = self.bump() {
            if c == '*' && self.peek() == Some('/') {
                self.bump();
                return Ok(());
            }
        }
        Err(Error(format!("unterminated block comment at line {start_line}")))
    }

    fn tokenize(mut self) -> Result<Vec<Token>, Error> {
        let mut tokens = Vec::new();
        loop {
            self.skip_trivia()?;
            let Some(ch) = self.peek() else {
                return Ok(tokens);
            };
            tokens.push(self.next_token(ch)?);
        }
    }

    fn next_token(&mut self, ch: char) -> Result<Token, Error> {
        let (line, col) = (self.line, self.col);
        let kind = if ch == '"' || ch == '\'' {
            TokenKind::Str(self.read_string(ch)?)
        } else if ch.is_ascii_alphabetic() || ch == '_' {
            TokenKind::Ident(self.read_ident())
        } else if ch.is_ascii_digit() || (ch == '-' && self.peek_at(1).is_some_and(|c| c.is_ascii_digit())) {
            TokenKind::Number(self.read_number())
        } else {
            self.read_punct(ch, line, col)?
        };
        Ok(Token { kind, line, col })
    }

    fn read_ident(&mut self) -> String {
        let mut ident = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' {
                ident.push(c);
                self.bump();
            } else {
                break;
            }
        }
        ident
    }

    fn read_number(&mut self) -> String {
        let mut num = String::new();
        if let Some(first) = self.bump() {
            num.push(first);
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '.' {
                num.push(c);
                self.bump();
            } else {
                break;
            }
        }
        num
    }

    fn read_punct(&mut self, ch: char, line: usize, col: usize) -> Result<TokenKind, Error> {
        let kind = match ch {
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '.' => TokenKind::Dot,
            ',' => TokenKind::Comma,
            '=' => TokenKind::Equals,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semicolon,
            other => {
                return Err(Error(format!(
                    "unexpected character `{other}` at line {line}, col {col}"
                )));
            }
        };
        self.bump();
        Ok(kind)
    }

    fn read_string(&mut self, quote: char) -> Result<String, Error> {
        if self.peek_at(1) == Some(quote) && self.peek_at(2) == Some(quote) {
            return self.read_triple_string(quote);
        }
        let start_line = self.line;
        self.bump();
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote {
                return Ok(out);
            }
            out.push(if ch == '\\' { self.read_escape(start_line)? } else { ch });
        }
        Err(Error(format!("unterminated string literal at line {start_line}")))
    }

    fn read_triple_string(&mut self, quote: char) -> Result<String, Error> {
        let start_line = self.line;
        self.bump();
        self.bump();
        self.bump();
        if self.peek() == Some('\r') && self.peek_at(1) == Some('\n') {
            self.bump();
            self.bump();
        } else if self.peek() == Some('\n') {
            self.bump();
        }
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if ch == quote && self.peek_at(1) == Some(quote) && self.peek_at(2) == Some(quote) {
                self.bump();
                self.bump();
                self.bump();
                return Ok(out.trim_end_matches('\n').to_string());
            }
            self.bump();
            out.push(if ch == '\\' { self.read_escape(start_line)? } else { ch });
        }
        Err(Error(format!("unterminated triple-quoted string at line {start_line}")))
    }

    fn read_escape(&mut self, start_line: usize) -> Result<char, Error> {
        let Some(esc) = self.bump() else {
            return Err(Error(format!("unterminated string escape at line {start_line}")));
        };
        Ok(match esc {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '\\' => '\\',
            '"' => '"',
            '\'' => '\'',
            other => other,
        })
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn err_here(&self, msg: &str) -> Error {
        match self.peek() {
            Some(tok) => Error(format!("{msg} at line {}, col {}", tok.line, tok.col)),
            None => Error(format!("{msg} at end of input")),
        }
    }

    fn expect_kind(&mut self, expected: TokenKind, label: &str) -> Result<(), Error> {
        match self.peek() {
            Some(tok) if tok.kind == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(self.err_here(&format!("expected {label}"))),
        }
    }

    fn expect_ident(&mut self, label: &str) -> Result<String, Error> {
        match self.peek() {
            Some(Token {
                kind: TokenKind::Ident(s),
                ..
            }) => {
                let out = s.clone();
                self.pos += 1;
                Ok(out)
            }
            _ => Err(self.err_here(&format!("expected {label}"))),
        }
    }

    fn expect_str(&mut self, label: &str) -> Result<String, Error> {
        match self.peek() {
            Some(Token {
                kind: TokenKind::Str(s),
                ..
            }) => {
                let out = s.clone();
                self.pos += 1;
                Ok(out)
            }
            _ => Err(self.err_here(&format!("expected {label}"))),
        }
    }

    fn expect_qualified(&mut self, expected_ns: &str, expected_fn: &str) -> Result<(), Error> {
        let ns = self.expect_ident(expected_ns)?;
        if ns != expected_ns {
            return Err(Error(format!(
                "expected `{expected_ns}.{expected_fn}(...)`, found `{ns}`"
            )));
        }
        self.expect_kind(TokenKind::Dot, "`.`")?;
        let func = self.expect_ident(expected_fn)?;
        if func != expected_fn {
            return Err(Error(format!(
                "expected `{expected_ns}.{expected_fn}(...)`, found `{ns}.{func}`"
            )));
        }
        Ok(())
    }

    fn eat(&mut self, expected: &TokenKind) -> bool {
        if self.peek().is_some_and(|t| &t.kind == expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn is_str_next(&self) -> bool {
        matches!(
            self.peek(),
            Some(Token {
                kind: TokenKind::Str(_),
                ..
            })
        )
    }

    fn parse_spec(&mut self) -> Result<AelSpec, Error> {
        let mut spec = AelSpec::default();
        while self.peek().is_some() {
            if self.eat(&TokenKind::Semicolon) {
                continue;
            }
            let ns = self.expect_ident("top-level namespace (`ael` or `impl`)")?;
            self.expect_kind(TokenKind::Dot, "`.` after namespace")?;
            let head = self.expect_ident("declaration kind")?;
            match (ns.as_str(), head.as_str()) {
                ("ael", kind_name) => {
                    let kind = AelEntityKind::from_keyword(kind_name)
                        .ok_or_else(|| Error(format!("unknown AEL entity kind `ael.{kind_name}`")))?;
                    spec.entities.push(self.parse_entity(kind)?);
                }
                ("impl", "Bind") => spec.bindings.push(self.parse_binding()?),
                _ => return Err(Error(format!("unsupported top-level declaration `{ns}.{head}`"))),
            }
        }
        Ok(spec)
    }

    fn parse_entity(&mut self, kind: AelEntityKind) -> Result<AelEntity, Error> {
        self.expect_kind(TokenKind::LParen, "`(` before entity id")?;
        let id = self.expect_str("entity id string")?;
        self.expect_kind(TokenKind::RParen, "`)` after entity id")?;
        self.expect_kind(TokenKind::LBrace, "`{` before entity body")?;

        let mut entity = AelEntity::new(id, kind);
        while !self.eat(&TokenKind::RBrace) {
            if self.peek().is_none() {
                return Err(Error("unterminated entity block `{`".to_string()));
            }
            if self.eat(&TokenKind::Comma) || self.eat(&TokenKind::Semicolon) {
                continue;
            }
            let field = self.expect_ident("field name")?;
            self.expect_kind(TokenKind::Equals, "`=` after field name")?;
            self.parse_entity_field(&field, &mut entity)?;
            let _ = self.eat(&TokenKind::Comma) || self.eat(&TokenKind::Semicolon);
        }
        Ok(entity)
    }

    fn parse_entity_field(&mut self, field: &str, entity: &mut AelEntity) -> Result<(), Error> {
        match field {
            "title" => entity.title = self.expect_str("title string")?,
            "category" => entity.category = Some(self.expect_str("category string")?),
            "statement" => entity.statement = self.expect_str("statement string")?,
            "description" => entity.description = self.expect_str("description string")?,
            "rationale" => entity.rationale = self.expect_str("rationale string")?,
            "scope" => entity.scope = self.parse_list(Self::parse_ref)?,
            "governs" => entity.governs = self.parse_list(Self::parse_ref)?,
            "assumes" => entity.assumes = self.parse_list(Self::parse_ref)?,
            "implements" => entity.implements = self.parse_list(Self::parse_ref)?,
            "uses" => entity.uses = self.parse_list(Self::parse_use_rule)?,
            "forbids" => entity.forbids = self.parse_list(Self::parse_forbid_rule)?,
            "when" | "when_conditions" => {
                entity.when_conditions = self.parse_list(|p| p.expect_str("condition"))?;
            }
            _ => self.skip_value()?,
        }
        Ok(())
    }

    fn parse_binding(&mut self) -> Result<AelCodeBinding, Error> {
        self.expect_kind(TokenKind::LParen, "`(` before bind target")?;
        let target = self.parse_ref()?;
        self.expect_kind(TokenKind::RParen, "`)` after bind target")?;
        self.expect_kind(TokenKind::LBrace, "`{` before bind body")?;

        let mut binding = AelCodeBinding {
            target,
            owns: Vec::new(),
            code: Vec::new(),
            verified_by: Vec::new(),
        };
        while !self.eat(&TokenKind::RBrace) {
            if self.peek().is_none() {
                return Err(Error("unterminated `impl.Bind` block".to_string()));
            }
            if self.eat(&TokenKind::Comma) || self.eat(&TokenKind::Semicolon) {
                continue;
            }
            let field = self.expect_ident("binding field name")?;
            self.expect_kind(TokenKind::Equals, "`=` after binding field")?;
            match field.as_str() {
                "owns" => binding.owns = self.parse_list(Self::parse_glob_bind)?,
                "code" => binding.code = self.parse_list(Self::parse_symbol_bind)?,
                "verified_by" => binding.verified_by = self.parse_list(Self::parse_verified_file)?,
                _ => self.skip_value()?,
            }
            let _ = self.eat(&TokenKind::Comma) || self.eat(&TokenKind::Semicolon);
        }
        Ok(binding)
    }

    fn parse_ref(&mut self) -> Result<AelRef, Error> {
        let prefix = self.expect_ident("`ref`")?;
        if prefix != "ref" {
            return Err(Error(format!("expected `ref.<kind>(...)`, found `{prefix}`")));
        }
        self.expect_kind(TokenKind::Dot, "`.` after `ref`")?;
        let kind = self.expect_ident("ref kind")?;
        self.expect_kind(TokenKind::LParen, "`(` after ref kind")?;
        let id = self.expect_str("ref id string")?;
        self.expect_kind(TokenKind::RParen, "`)` after ref id")?;

        let member = if self.eat(&TokenKind::Dot) {
            let mem_kind = self.expect_ident("ref member name")?;
            if self.eat(&TokenKind::LParen) {
                let mem_arg = self.expect_str("ref member argument")?;
                self.expect_kind(TokenKind::RParen, "`)` after ref member argument")?;
                Some(format!("{mem_kind}:{mem_arg}"))
            } else {
                Some(mem_kind)
            }
        } else {
            None
        };
        Ok(AelRef { kind, id, member })
    }

    fn parse_list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T, Error>) -> Result<Vec<T>, Error> {
        self.expect_kind(TokenKind::LBracket, "`[` to start list")?;
        let mut items = Vec::new();
        while !self.eat(&TokenKind::RBracket) {
            if self.peek().is_none() {
                return Err(Error("unterminated list `[`".to_string()));
            }
            items.push(item(self)?);
            if !self.eat(&TokenKind::Comma) && self.peek().is_some_and(|t| t.kind != TokenKind::RBracket) {
                return Err(self.err_here("expected `,` or `]` in list"));
            }
        }
        Ok(items)
    }

    fn parse_use_rule(&mut self) -> Result<AelUseRule, Error> {
        self.expect_qualified("ael", "Use")?;
        self.expect_kind(TokenKind::LParen, "`(` after `ael.Use`")?;
        let target = self.parse_ref()?;
        let mut purpose = String::new();
        let mut via = Vec::new();
        while self.eat(&TokenKind::Comma) && self.peek().is_some_and(|t| t.kind != TokenKind::RParen) {
            if self.is_str_next() && purpose.is_empty() {
                purpose = self.expect_str("use purpose")?;
                continue;
            }
            let kw = self.expect_ident("`purpose` or `via`")?;
            self.expect_kind(TokenKind::Equals, "`=` after keyword arg")?;
            match kw.as_str() {
                "purpose" => purpose = self.expect_str("purpose string")?,
                "via" => via = self.parse_list(Self::parse_ref)?,
                _ => self.skip_value()?,
            }
        }
        self.expect_kind(TokenKind::RParen, "`)` after `ael.Use`")?;
        Ok(AelUseRule { target, purpose, via })
    }

    fn parse_forbid_rule(&mut self) -> Result<AelForbidRule, Error> {
        self.expect_qualified("ael", "Forbid")?;
        self.expect_kind(TokenKind::LParen, "`(` after `ael.Forbid`")?;
        let target = self.parse_ref()?;
        let reason = self.parse_optional_string_kwarg("reason")?;
        self.expect_kind(TokenKind::RParen, "`)` after `ael.Forbid`")?;
        Ok(AelForbidRule { target, reason })
    }

    fn parse_glob_bind(&mut self) -> Result<AelGlobBind, Error> {
        if self.is_str_next() {
            return Ok(AelGlobBind {
                pattern: self.expect_str("glob pattern")?,
                purpose: String::new(),
            });
        }
        self.expect_qualified("impl", "Glob")?;
        self.expect_kind(TokenKind::LParen, "`(` after `impl.Glob`")?;
        let pattern = self.expect_str("glob pattern string")?;
        let purpose = self.parse_optional_string_kwarg("purpose")?;
        self.expect_kind(TokenKind::RParen, "`)` after `impl.Glob`")?;
        Ok(AelGlobBind { pattern, purpose })
    }

    fn parse_symbol_bind(&mut self) -> Result<AelSymbolBind, Error> {
        self.expect_qualified("impl", "Symbol")?;
        self.expect_kind(TokenKind::LParen, "`(` after `impl.Symbol`")?;
        let symbol = self.expect_str("symbol name")?;
        let file = self.parse_optional_string_kwarg("file")?;
        self.expect_kind(TokenKind::RParen, "`)` after `impl.Symbol`")?;
        Ok(AelSymbolBind { symbol, file })
    }

    fn parse_optional_string_kwarg(&mut self, key: &str) -> Result<String, Error> {
        let mut value = String::new();
        while self.eat(&TokenKind::Comma) && self.peek().is_some_and(|t| t.kind != TokenKind::RParen) {
            if self.is_str_next() && value.is_empty() {
                value = self.expect_str(key)?;
                continue;
            }
            let kw = self.expect_ident(key)?;
            self.expect_kind(TokenKind::Equals, "`=` after keyword arg")?;
            if kw == key {
                value = self.expect_str(key)?;
            } else {
                self.skip_value()?;
            }
        }
        Ok(value)
    }

    fn parse_verified_file(&mut self) -> Result<String, Error> {
        if self.is_str_next() {
            return self.expect_str("verified_by file path");
        }
        self.expect_qualified("impl", "File")?;
        self.expect_kind(TokenKind::LParen, "`(` after `impl.File`")?;
        let file = self.expect_str("file path")?;
        self.expect_kind(TokenKind::RParen, "`)` after `impl.File`")?;
        Ok(file)
    }

    fn skip_value(&mut self) -> Result<(), Error> {
        let Some(tok) = self.bump().cloned() else {
            return Err(Error("unexpected end of input while parsing value".to_string()));
        };
        match tok.kind {
            TokenKind::Str(_) | TokenKind::Number(_) => Ok(()),
            TokenKind::LBracket => self.skip_delimited(TokenKind::RBracket),
            TokenKind::LBrace => self.skip_delimited(TokenKind::RBrace),
            TokenKind::LParen => self.skip_delimited(TokenKind::RParen),
            TokenKind::Ident(_) => loop {
                if self.eat(&TokenKind::Dot) {
                    let _ = self.expect_ident("member identifier")?;
                } else if self.eat(&TokenKind::LParen) {
                    self.skip_delimited(TokenKind::RParen)?;
                } else {
                    return Ok(());
                }
            },
            _ => Err(Error(format!(
                "unexpected token in value at line {}, col {}",
                tok.line, tok.col
            ))),
        }
    }

    fn skip_delimited(&mut self, closing: TokenKind) -> Result<(), Error> {
        while let Some(tok) = self.peek().cloned() {
            self.pos += 1;
            if tok.kind == closing {
                return Ok(());
            }
            match tok.kind {
                TokenKind::LBracket => self.skip_delimited(TokenKind::RBracket)?,
                TokenKind::LBrace => self.skip_delimited(TokenKind::RBrace)?,
                TokenKind::LParen => self.skip_delimited(TokenKind::RParen)?,
                _ => {}
            }
        }
        Err(Error("unterminated delimiter in AEL value".to_string()))
    }
}

pub fn parse_ael(source: &str) -> Result<AelSpec, Error> {
    let tokens = Lexer::new(source).tokenize()?;
    Parser::new(tokens).parse_spec()
}

mod render_audit;
pub(crate) use render_audit::is_public_symbol;
use render_audit::quote_str;
pub use render_audit::{audit_ael, draft_ael_from_scan, render_ael};
