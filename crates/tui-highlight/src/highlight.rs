//! Pure-Rust syntax highlighting mapped to the theme's 11 syntax categories.
//!
//! Each colored run ends with `ESC[39m` and never spans across a newline, so every output line is
//! self-contained. [`HighlightStream`] preserves multiline string, template, and block-comment
//! state across line-terminated chunks so streamed output matches [`highlight_code`] identically.

use std::sync::atomic::{AtomicBool, Ordering};

use theme::{Fg, Theme};

static WARMED: AtomicBool = AtomicBool::new(false);

/// Pre-warms the syntax highlighting tables and `hljs` Python grammar.
pub fn warm() {
    let _ = crate::hljs::highlight("def f(x: int = 1) -> str:\n    return f\"{x}\"\n", "python");
    WARMED.store(true, Ordering::Release);
}

/// Returns `true` once [`warm`] has completed.
pub fn warmed() -> bool {
    WARMED.load(Ordering::Acquire)
}

/// ANSI color sequences for each of the 11 syntax highlighting categories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HighlightColors {
    pub comment: String,
    pub keyword: String,
    pub function: String,
    pub variable: String,
    pub string: String,
    pub number: String,
    pub r#type: String,
    pub operator: String,
    pub punctuation: String,
    pub inserted: String,
    pub deleted: String,
}

impl HighlightColors {
    /// Builds a palette from the theme's `syntax*` and diff foreground colors.
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            comment: theme.fg_ansi(Fg::SyntaxComment),
            keyword: theme.fg_ansi(Fg::SyntaxKeyword),
            function: theme.fg_ansi(Fg::SyntaxFunction),
            variable: theme.fg_ansi(Fg::SyntaxVariable),
            string: theme.fg_ansi(Fg::SyntaxString),
            number: theme.fg_ansi(Fg::SyntaxNumber),
            r#type: theme.fg_ansi(Fg::SyntaxType),
            operator: theme.fg_ansi(Fg::SyntaxOperator),
            punctuation: theme.fg_ansi(Fg::SyntaxPunctuation),
            inserted: theme.fg_ansi(Fg::ToolDiffAdded),
            deleted: theme.fg_ansi(Fg::ToolDiffRemoved),
        }
    }

    fn color(&self, category: Category) -> &str {
        match category {
            Category::Comment => &self.comment,
            Category::Keyword => &self.keyword,
            Category::Function => &self.function,
            Category::Variable => &self.variable,
            Category::String => &self.string,
            Category::Number => &self.number,
            Category::Type => &self.r#type,
            Category::Operator => &self.operator,
            Category::Punctuation => &self.punctuation,
            Category::Inserted => &self.inserted,
            Category::Deleted => &self.deleted,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Category {
    Comment,
    Keyword,
    Function,
    Variable,
    String,
    Number,
    Type,
    Operator,
    Punctuation,
    Inserted,
    Deleted,
}

const LANG_ALIASES: &[(&[&str], &str)] = &[
    (&["ts", "mts", "cts", "typescript"], "TypeScript"),
    (&["tsx"], "TypeScriptReact"),
    (&["js", "jsx", "javascript", "mjs", "cjs"], "JavaScript"),
    (&["py", "python"], "Python"),
    (&["rb", "ruby"], "Ruby"),
    (&["nix"], "Nix"),
    (&["rs", "rust"], "Rust"),
    (&["go", "golang"], "Go"),
    (&["java"], "Java"),
    (&["kt", "kotlin"], "Java"),
    (&["swift"], "Objective-C"),
    (&["c", "h"], "C"),
    (&["cpp", "cc", "cxx", "c++", "hpp", "hxx", "hh"], "C++"),
    (&["cs", "csharp"], "C#"),
    (&["php"], "PHP"),
    (&["sh", "bash", "zsh", "shell"], "Bash"),
    (&["ps1", "powershell"], "PowerShell"),
    (&["html", "htm", "vue", "svelte"], "HTML"),
    (&["css"], "CSS"),
    (&["scss"], "SCSS"),
    (&["sass"], "Sass"),
    (&["less"], "LESS"),
    (&["json"], "JSON"),
    (&["yaml", "yml"], "YAML"),
    (&["toml"], "TOML"),
    (&["xml"], "XML"),
    (&["md", "markdown"], "Markdown"),
    (&["sql"], "SQL"),
    (&["lua"], "Lua"),
    (&["r"], "R"),
    (&["scala"], "Scala"),
    (&["clj", "clojure"], "Clojure"),
    (&["el", "elisp", "emacs-lisp", "emacslisp"], "Lisp"),
    (&["ex", "exs", "elixir"], "Ruby"),
    (&["erl", "erlang"], "Erlang"),
    (&["hs", "haskell"], "Haskell"),
    (&["ml", "ocaml"], "OCaml"),
    (&["vim"], "VimL"),
    (&["graphql", "gql"], "GraphQL"),
    (&["proto", "protobuf"], "Protocol Buffers"),
    (&["tf", "hcl", "terraform"], "Terraform"),
    (&["dockerfile", "docker", "containerfile"], "Dockerfile"),
    (&["makefile", "make", "just", "justfile"], "Makefile"),
    (&["cmake", "cmakelists"], "CMake"),
    (&["ini", "cfg", "conf", "config", "properties"], "INI"),
    (&["diff", "patch"], "Diff"),
    (&["gitignore", "gitattributes", "gitmodules"], "Git Ignore"),
];

fn resolve_lang(lang: &str) -> Option<&'static str> {
    if let Some((_, canonical)) = LANG_ALIASES
        .iter()
        .find(|(aliases, _)| aliases.iter().any(|alias| lang.eq_ignore_ascii_case(alias)))
    {
        return Some(canonical);
    }
    LANG_ALIASES
        .iter()
        .find(|(_, canonical)| lang.eq_ignore_ascii_case(canonical))
        .map(|(_, canonical)| *canonical)
}

/// Returns `true` if `lang` resolves to a supported syntax grammar.
pub fn supports_language(lang: &str) -> bool {
    resolve_lang(lang).is_some()
}

#[derive(Clone, Copy)]
struct LangSpec {
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    fn_introducers: &'static [&'static str],
    type_introducers: &'static [&'static str],
    line_comment: Option<&'static str>,
    block_comment: Option<(&'static str, &'static str)>,
    triple_quotes: bool,
    backtick_strings: bool,
    single_quote_strings: bool,
    diff_mode: bool,
    case_insensitive_keywords: bool,
}

const PY_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "match", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
    "True", "False", "None",
];

const PY_TYPES: &[&str] = &[
    "int", "float", "str", "bool", "bytes", "list", "dict", "set", "tuple", "object", "type",
];

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "bool", "char", "str", "i8", "i16", "i32", "i64", "i128",
    "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64",
];

const JS_KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "of",
    "package",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

const JS_TYPES: &[&str] = &[
    "string", "number", "boolean", "unknown", "never", "any", "object", "symbol", "bigint",
    "Record", "Promise", "Array", "Map", "Set", "Partial", "Required", "Readonly",
];

const NIX_KEYWORDS: &[&str] = &[
    "assert", "else", "if", "import", "in", "inherit", "let", "or", "rec", "then", "with", "true",
    "false", "null",
];

const BASH_KEYWORDS: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in", "local",
    "return", "select", "then", "until", "while", "export", "readonly", "unset",
];

const SQL_KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE",
    "TABLE", "DROP", "ALTER", "INDEX", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "ON", "AS",
    "AND", "OR", "NOT", "NULL", "ORDER", "BY", "GROUP", "HAVING", "LIMIT", "OFFSET", "DISTINCT",
    "UNION", "ALL", "CASE", "WHEN", "THEN", "ELSE", "END", "IN", "IS", "LIKE", "BETWEEN",
];

const C_FAMILY_KEYWORDS: &[&str] = &[
    "auto",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "else",
    "enum",
    "extern",
    "false",
    "final",
    "finally",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "inline",
    "interface",
    "namespace",
    "new",
    "nil",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "range",
    "return",
    "select",
    "sizeof",
    "static",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typedef",
    "typename",
    "union",
    "using",
    "var",
    "virtual",
    "void",
    "volatile",
    "while",
    "int",
    "long",
    "short",
    "char",
    "float",
    "double",
    "bool",
    "unsigned",
    "signed",
    "size_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
];

const JSON_KEYWORDS: &[&str] = &["true", "false", "null"];

const HASH_SCRIPT_KEYWORDS: &[&str] = &[
    "def", "end", "class", "module", "if", "elsif", "else", "unless", "while", "until", "for",
    "in", "do", "return", "yield", "begin", "rescue", "ensure", "true", "false", "nil",
];

fn spec_for(canonical: &str) -> LangSpec {
    match canonical {
        "Python" => LangSpec {
            keywords: PY_KEYWORDS,
            types: PY_TYPES,
            fn_introducers: &["def"],
            type_introducers: &["class"],
            line_comment: Some("#"),
            block_comment: None,
            triple_quotes: true,
            backtick_strings: false,
            single_quote_strings: true,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        "Rust" => LangSpec {
            keywords: RUST_KEYWORDS,
            types: &[],
            fn_introducers: &["fn"],
            type_introducers: &["struct", "enum", "trait", "type"],
            line_comment: Some("//"),
            block_comment: Some(("/*", "*/")),
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: false,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        "TypeScript" | "TypeScriptReact" | "JavaScript" => LangSpec {
            keywords: JS_KEYWORDS,
            types: JS_TYPES,
            fn_introducers: &["function"],
            type_introducers: &["class", "interface", "type", "enum"],
            line_comment: Some("//"),
            block_comment: Some(("/*", "*/")),
            triple_quotes: false,
            backtick_strings: true,
            single_quote_strings: true,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        "Nix" => LangSpec {
            keywords: NIX_KEYWORDS,
            types: &[],
            fn_introducers: &[],
            type_introducers: &[],
            line_comment: Some("#"),
            block_comment: Some(("/*", "*/")),
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: false,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        "Bash" | "PowerShell" | "Dockerfile" | "Makefile" | "CMake" => LangSpec {
            keywords: BASH_KEYWORDS,
            types: &[],
            fn_introducers: &["function"],
            type_introducers: &[],
            line_comment: Some("#"),
            block_comment: None,
            triple_quotes: false,
            backtick_strings: true,
            single_quote_strings: true,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        "SQL" => LangSpec {
            keywords: SQL_KEYWORDS,
            types: &[],
            fn_introducers: &[],
            type_introducers: &[],
            line_comment: Some("--"),
            block_comment: Some(("/*", "*/")),
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: true,
            diff_mode: false,
            case_insensitive_keywords: true,
        },
        "JSON" => LangSpec {
            keywords: JSON_KEYWORDS,
            types: &[],
            fn_introducers: &[],
            type_introducers: &[],
            line_comment: None,
            block_comment: None,
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: false,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        "Diff" => LangSpec {
            keywords: &[],
            types: &[],
            fn_introducers: &[],
            type_introducers: &[],
            line_comment: None,
            block_comment: None,
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: false,
            diff_mode: true,
            case_insensitive_keywords: false,
        },
        "Ruby" | "YAML" | "TOML" | "INI" | "R" | "Git Ignore" => LangSpec {
            keywords: HASH_SCRIPT_KEYWORDS,
            types: &[],
            fn_introducers: &["def"],
            type_introducers: &["class", "module"],
            line_comment: Some("#"),
            block_comment: None,
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: true,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
        _ => LangSpec {
            keywords: C_FAMILY_KEYWORDS,
            types: &[],
            fn_introducers: &["func", "fn", "def"],
            type_introducers: &["struct", "class", "enum", "interface", "type"],
            line_comment: Some("//"),
            block_comment: Some(("/*", "*/")),
            triple_quotes: false,
            backtick_strings: false,
            single_quote_strings: true,
            diff_mode: false,
            case_insensitive_keywords: false,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LexState {
    Normal,
    BlockComment(&'static str),
    TripleString(&'static str),
    TemplateString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectIdent {
    None,
    Function,
    Type,
}

struct Tokenizer {
    spec: LangSpec,
    state: LexState,
}

impl Tokenizer {
    fn new(spec: LangSpec) -> Self {
        Self {
            spec,
            state: LexState::Normal,
        }
    }

    fn highlight_chunk(&mut self, chunk: &str, colors: &HighlightColors, out: &mut String) {
        for piece in split_lines_keeping_endings(chunk) {
            let (body, ending) = split_line_ending(piece);
            if self.spec.diff_mode {
                self.highlight_diff_line(body, colors, out);
            } else {
                self.highlight_code_line(body, colors, out);
            }
            out.push_str(ending);
        }
    }

    fn highlight_diff_line(&self, line: &str, colors: &HighlightColors, out: &mut String) {
        if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("@@ ") {
            emit(line, Category::Keyword, colors, out);
        } else if line.starts_with('+') {
            emit(line, Category::Inserted, colors, out);
        } else if line.starts_with('-') {
            emit(line, Category::Deleted, colors, out);
        } else {
            out.push_str(line);
        }
    }

    fn highlight_code_line(&mut self, line: &str, colors: &HighlightColors, out: &mut String) {
        let mut cursor = 0;
        let mut expect = ExpectIdent::None;

        while cursor < line.len() {
            match self.state {
                LexState::BlockComment(close) => {
                    cursor = self.consume_block_comment(line, cursor, close, colors, out);
                }
                LexState::TripleString(delim) => {
                    cursor = self.consume_triple_string(line, cursor, delim, colors, out);
                }
                LexState::TemplateString => {
                    cursor = self.consume_template_string(line, cursor, colors, out);
                }
                LexState::Normal => {
                    cursor = self.consume_normal(line, cursor, &mut expect, colors, out);
                }
            }
        }
    }

    fn consume_block_comment(
        &mut self,
        line: &str,
        start: usize,
        close: &'static str,
        colors: &HighlightColors,
        out: &mut String,
    ) -> usize {
        if let Some(rel) = line[start..].find(close) {
            let end = start + rel + close.len();
            emit(&line[start..end], Category::Comment, colors, out);
            self.state = LexState::Normal;
            end
        } else {
            emit(&line[start..], Category::Comment, colors, out);
            line.len()
        }
    }

    fn consume_triple_string(
        &mut self,
        line: &str,
        start: usize,
        delim: &'static str,
        colors: &HighlightColors,
        out: &mut String,
    ) -> usize {
        if let Some(rel) = find_unescaped(&line[start..], delim) {
            let body_end = start + rel;
            if body_end > start {
                emit(&line[start..body_end], Category::String, colors, out);
            }
            emit(delim, Category::Punctuation, colors, out);
            self.state = LexState::Normal;
            body_end + delim.len()
        } else {
            emit(&line[start..], Category::String, colors, out);
            line.len()
        }
    }

    fn consume_template_string(
        &mut self,
        line: &str,
        start: usize,
        colors: &HighlightColors,
        out: &mut String,
    ) -> usize {
        let bytes = line.as_bytes();
        let mut cursor = start;

        while cursor < bytes.len() {
            if bytes[cursor] == b'\\' && cursor + 1 < bytes.len() {
                cursor += 2;
                continue;
            }
            if bytes[cursor] == b'`' {
                emit(&line[start..cursor], Category::String, colors, out);
                emit("`", Category::Punctuation, colors, out);
                self.state = LexState::Normal;
                return cursor + 1;
            }
            if bytes[cursor] == b'$' && bytes.get(cursor + 1) == Some(&b'{') {
                emit(&line[start..cursor], Category::String, colors, out);
                emit("${", Category::Punctuation, colors, out);
                return self.consume_interpolation(line, cursor + 2, colors, out);
            }
            cursor += next_char_len(line, cursor);
        }

        if cursor > start {
            emit(&line[start..cursor], Category::String, colors, out);
        }
        cursor
    }

    fn consume_interpolation(
        &mut self,
        line: &str,
        start: usize,
        colors: &HighlightColors,
        out: &mut String,
    ) -> usize {
        let mut cursor = start;
        let mut depth = 1usize;
        let mut expect = ExpectIdent::None;

        while cursor < line.len() && depth > 0 {
            let byte = line.as_bytes()[cursor];
            if byte == b'{' {
                depth += 1;
                emit("{", Category::Punctuation, colors, out);
                cursor += 1;
                continue;
            }
            if byte == b'}' {
                depth -= 1;
                emit("}", Category::Punctuation, colors, out);
                cursor += 1;
                continue;
            }
            cursor = self.consume_normal(line, cursor, &mut expect, colors, out);
        }
        cursor
    }

    fn consume_normal(
        &mut self,
        line: &str,
        start: usize,
        expect: &mut ExpectIdent,
        colors: &HighlightColors,
        out: &mut String,
    ) -> usize {
        let rest = &line[start..];

        if let Some(prefix) = self.spec.line_comment
            && rest.starts_with(prefix)
        {
            emit(rest, Category::Comment, colors, out);
            return line.len();
        }

        if let Some((open, close)) = self.spec.block_comment
            && rest.starts_with(open)
        {
            self.state = LexState::BlockComment(close);
            let after_open = start + open.len();
            if let Some(rel) = line[after_open..].find(close) {
                let end = after_open + rel + close.len();
                emit(&line[start..end], Category::Comment, colors, out);
                self.state = LexState::Normal;
                return end;
            }
            emit(rest, Category::Comment, colors, out);
            return line.len();
        }

        if self.spec.triple_quotes
            && let Some(delim) = ["\"\"\"", "'''"].into_iter().find(|d| rest.starts_with(d))
        {
            emit(delim, Category::Punctuation, colors, out);
            self.state = LexState::TripleString(delim);
            return start + delim.len();
        }

        let first = rest.as_bytes()[0];

        if first == b'"' || (first == b'\'' && self.spec.single_quote_strings) {
            return consume_quoted_string(line, start, first, colors, out);
        }

        if first == b'`' && self.spec.backtick_strings {
            emit("`", Category::Punctuation, colors, out);
            self.state = LexState::TemplateString;
            return start + 1;
        }

        if first.is_ascii_whitespace() {
            let end = start + rest.bytes().take_while(u8::is_ascii_whitespace).count();
            out.push_str(&line[start..end]);
            return end;
        }

        if first.is_ascii_digit() {
            *expect = ExpectIdent::None;
            let end = scan_number_end(line, start);
            emit(&line[start..end], Category::Number, colors, out);
            return end;
        }

        if is_ident_start(first) {
            return self.consume_identifier(line, start, expect, colors, out);
        }

        *expect = ExpectIdent::None;
        let char_len = next_char_len(line, start);
        let token = &line[start..start + char_len];
        let category = if is_operator_byte(first) {
            Category::Operator
        } else {
            Category::Punctuation
        };
        emit(token, category, colors, out);
        start + char_len
    }

    fn consume_identifier(
        &self,
        line: &str,
        start: usize,
        expect: &mut ExpectIdent,
        colors: &HighlightColors,
        out: &mut String,
    ) -> usize {
        let end = scan_ident_end(line, start);
        let ident = &line[start..end];
        let prev_expect = *expect;
        *expect = ExpectIdent::None;

        if self.is_keyword(ident) {
            emit(ident, Category::Keyword, colors, out);
            if self.spec.fn_introducers.contains(&ident) {
                *expect = ExpectIdent::Function;
            } else if self.spec.type_introducers.contains(&ident) {
                *expect = ExpectIdent::Type;
            }
            return end;
        }

        if prev_expect == ExpectIdent::Function {
            emit(ident, Category::Function, colors, out);
            return end;
        }

        if prev_expect == ExpectIdent::Type || self.spec.types.contains(&ident) {
            emit(ident, Category::Type, colors, out);
            return end;
        }

        if line[end..].starts_with('(') {
            emit(ident, Category::Function, colors, out);
            return end;
        }

        if ident.as_bytes()[0].is_ascii_uppercase()
            && ident.bytes().any(|byte| byte.is_ascii_lowercase())
        {
            emit(ident, Category::Type, colors, out);
            return end;
        }

        emit(ident, Category::Variable, colors, out);
        end
    }

    fn is_keyword(&self, ident: &str) -> bool {
        if self.spec.case_insensitive_keywords {
            self.spec
                .keywords
                .iter()
                .any(|kw| ident.eq_ignore_ascii_case(kw))
        } else {
            self.spec.keywords.contains(&ident)
        }
    }
}

fn consume_quoted_string(
    line: &str,
    start: usize,
    quote: u8,
    colors: &HighlightColors,
    out: &mut String,
) -> usize {
    let bytes = line.as_bytes();
    let quote_str = &line[start..start + 1];
    emit(quote_str, Category::Punctuation, colors, out);

    let mut cursor = start + 1;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\\' && cursor + 1 < bytes.len() {
            cursor += 2;
            continue;
        }
        if bytes[cursor] == quote {
            if cursor > start + 1 {
                emit(&line[start + 1..cursor], Category::String, colors, out);
            }
            emit(quote_str, Category::Punctuation, colors, out);
            return cursor + 1;
        }
        cursor += next_char_len(line, cursor);
    }

    if cursor > start + 1 {
        emit(&line[start + 1..cursor], Category::String, colors, out);
    }
    cursor
}

fn find_unescaped(text: &str, needle: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = text[from..].find(needle) {
        let pos = from + rel;
        let backslashes = text.as_bytes()[..pos]
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count();
        if backslashes % 2 == 0 {
            return Some(pos);
        }
        from = pos + 1;
    }
    None
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn scan_ident_end(line: &str, start: usize) -> usize {
    let rest = &line.as_bytes()[start..];
    start
        + rest
            .iter()
            .take_while(|&&byte| byte.is_ascii_alphanumeric() || byte == b'_')
            .count()
}

fn scan_number_end(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut cursor = start;
    if bytes.get(cursor) == Some(&b'0')
        && matches!(
            bytes.get(cursor + 1),
            Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
        )
    {
        cursor += 2;
    }
    while cursor < bytes.len() {
        let byte = bytes[cursor];
        if byte.is_ascii_hexdigit() || byte == b'_' || byte == b'.' {
            cursor += 1;
        } else {
            break;
        }
    }
    cursor
}

fn is_operator_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'='
            | b'!'
            | b'<'
            | b'>'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b'?'
    )
}

fn next_char_len(text: &str, pos: usize) -> usize {
    text[pos..].chars().next().map_or(1, char::len_utf8)
}

fn emit(text: &str, category: Category, colors: &HighlightColors, out: &mut String) {
    if text.is_empty() {
        return;
    }
    let color = colors.color(category);
    if color.is_empty() {
        out.push_str(text);
        return;
    }
    out.push_str(color);
    out.push_str(text);
    out.push_str("\x1b[39m");
}

fn split_lines_keeping_endings(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            lines.push(&text[start..=idx]);
            start = idx + 1;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

/// Highlights `code` for `lang`; unknown or missing languages return `code` unchanged.
pub fn highlight_code(code: &str, lang: Option<&str>, colors: &HighlightColors) -> String {
    let Some(canonical) = lang.and_then(resolve_lang) else {
        return code.to_string();
    };
    let mut tokenizer = Tokenizer::new(spec_for(canonical));
    let mut out = String::with_capacity(code.len() * 2);
    tokenizer.highlight_chunk(code, colors, &mut out);
    out
}

/// Returns one highlighted string per line of `code`.
pub fn highlight_lines(code: &str, lang: Option<&str>, colors: &HighlightColors) -> Vec<String> {
    highlight_code(code, lang, colors)
        .split('\n')
        .map(str::to_string)
        .collect()
}

/// Incremental highlighter for streamed code; newline-terminated chunks match [`highlight_code`].
pub struct HighlightStream {
    tokenizer: Option<Tokenizer>,
    colors: HighlightColors,
}

impl HighlightStream {
    /// Creates a new stream for `lang` with the given `colors`.
    pub fn new(lang: Option<&str>, colors: HighlightColors) -> Self {
        let tokenizer = lang
            .and_then(resolve_lang)
            .map(|canonical| Tokenizer::new(spec_for(canonical)));
        Self { tokenizer, colors }
    }

    /// Returns `true` if `lang` resolved to a supported grammar.
    pub fn supported(&self) -> bool {
        self.tokenizer.is_some()
    }

    /// Highlights the next newline-terminated chunk (only the last chunk may omit `\n`).
    pub fn push(&mut self, chunk: &str) -> String {
        let Some(tokenizer) = self.tokenizer.as_mut() else {
            return chunk.to_string();
        };
        let mut out = String::with_capacity(chunk.len() * 2);
        tokenizer.highlight_chunk(chunk, &self.colors, &mut out);
        out
    }
}
