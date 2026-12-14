export interface CodeToken {
  text: string;
  className: string;
}

const KEYWORDS = new Set([
  // TS / JS
  "import", "export", "from", "default", "const", "let", "var", "function", "return", "async", "await",
  "if", "else", "for", "while", "switch", "case", "break", "continue", "try", "catch", "finally", "throw",
  "new", "typeof", "interface", "type", "extends", "implements", "class", "null", "undefined", "true", "false",
  // Rust
  "fn", "pub", "mod", "use", "struct", "enum", "trait", "impl", "match", "mut", "ref", "where", "crate",
  "self", "Self", "super", "in", "as", "loop", "move", "unsafe", "static", "Some", "None", "Ok", "Err",
  // Elixir
  "defmodule", "def", "defp", "defstruct", "do", "end", "alias", "require", "when", "with", "cond", "nil",
  // Python / Go / SQL
  "from", "class", "pass", "yield", "lambda", "None", "True", "False", "package", "func", "defer", "go",
  "SELECT", "FROM", "WHERE", "INSERT", "UPDATE", "DELETE", "CREATE", "TABLE", "JOIN", "ON", "AND", "OR",
]);

const TOKEN_RE =
  /(\/\/.*$|#.*$|--.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|:[a-zA-Z_][a-zA-Z0-9_]*|@[a-zA-Z_][a-zA-Z0-9_]*|\b\d+(?:\.\d+)?\b|\b[A-Z][A-Za-z0-9_]*\b|\b[a-zA-Z_][a-zA-Z0-9_]*\b(?=\s*\()|\b[a-zA-Z_][a-zA-Z0-9_]*\b)/g;

export function tokenizeLine(line: string, filePath: string): CodeToken[] {
  const isHashComment =
    filePath.endsWith(".ex") ||
    filePath.endsWith(".exs") ||
    filePath.endsWith(".py") ||
    filePath.endsWith(".toml") ||
    filePath.endsWith(".sh");
  const isSqlComment = filePath.endsWith(".sql");

  const tokens: CodeToken[] = [];
  let cursor = 0;
  TOKEN_RE.lastIndex = 0;

  for (const match of line.matchAll(TOKEN_RE)) {
    const idx = match.index ?? 0;
    const raw = match[0];

    // Skip `#` or `--` comment matches in languages where those aren't comments.
    if (raw.startsWith("#") && !isHashComment) {
      continue;
    }
    if (raw.startsWith("--") && !isSqlComment) {
      continue;
    }

    if (idx > cursor) {
      tokens.push({ text: line.slice(cursor, idx), className: "text-[#b8b3aa]" });
    }
    tokens.push({ text: raw, className: classifyToken(raw, line, idx) });
    cursor = idx + raw.length;
  }

  if (cursor < line.length) {
    tokens.push({ text: line.slice(cursor), className: "text-[#b8b3aa]" });
  }
  return tokens;
}

function classifyToken(raw: string, line: string, idx: number): string {
  if (raw.startsWith("//") || raw.startsWith("#") || raw.startsWith("--")) {
    return "text-[#6b675f] italic";
  }
  if (raw.startsWith('"') || raw.startsWith("'") || raw.startsWith("`")) {
    return "text-[#92d1a3]";
  }
  if (raw.startsWith(":")) {
    return "text-[#c4b5fd]";
  }
  if (raw.startsWith("@")) {
    return "text-[#f3c669]";
  }
  if (/^\d/.test(raw)) {
    return "text-[#f09a7a]";
  }
  if (KEYWORDS.has(raw)) {
    return "text-[#e5b567]";
  }
  const after = line.slice(idx + raw.length);
  if (/^\s*\(/.test(after)) {
    return "text-[#7aa2f7]";
  }
  if (/^[A-Z]/.test(raw)) {
    return "text-[#7dd3fc]";
  }
  return "text-[#e5e1d8]";
}
