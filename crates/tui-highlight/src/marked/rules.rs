use std::sync::LazyLock;

use ultron_regex::Regex;

use super::re;

const PS: &str = concat!(
    r##"!"#$%&'()*+,\-./:;<=>?@\[\]\\^_`{|}~"##,
    "\u{00A1}-\u{00BF}\u{2010}-\u{206F}\u{20A0}-\u{20CF}",
    "\u{2100}-\u{27BF}\u{3001}-\u{303F}\u{FF01}-\u{FF65}"
);

const HTML_BLOCK_TAGS: &str = concat!(
    "address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|",
    "dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|",
    "frameset|h[1-6]|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|meta|",
    "nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|",
    "tfoot|th|thead|title|tr|track|ul"
);

const HR_PAT: &str = r" {0,3}((?:-[\t ]*){3,}|(?:_[ \t]*){3,}|(?:\*[ \t]*){3,})(?:\n+|$)";

const FENCE_OPEN: &str = r" {0,3}(?:`{3,}(?=[^`\n]*(?:\n|$))|~~~)[^\n]*(?:\n|$)";

pub(super) static NEWLINE: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[ \t]*(?:\n|$))+"));

pub(super) static CODE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^((?: {4}| {0,3}\t)[^\n]+(?:\n(?:[ \t]*(?:\n|$))*)?)+"));

pub(super) static FENCES: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"^ {0,3}(`{3,}(?=[^`\n]*(?:\n|$))|~{3,})([^\n]*)(?:\n|$)",
        r"(?:|([\s\S]*?)(?:\n|$))(?: {0,3}\1[~`]* *(?=\n|$)|$)",
    ))
});

pub(super) static HR: LazyLock<Regex> = LazyLock::new(|| re(&format!("^{HR_PAT}")));

pub(super) static HEADING: LazyLock<Regex> =
    LazyLock::new(|| re(r"^ {0,3}(#{1,6})(?=\s|$)(.*)(?:\n+|$)"));

pub(super) static BLOCKQUOTE: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^( {{0,3}}> ?(([^\n]+(?:\n(?!{hr}| {{0,3}}#{{1,6}}(?:\s|$)| {{0,3}}>|",
            r"{fence}| {{0,3}}(?:[*+-]|\d{{1,9}}[.)])(?:[ \t]|\n|$)|",
            r"</?(?:{tags})(?: +|\n|/?>)|<(?:script|pre|style|textarea|!--)|",
            r"[ \t]+\n)[^\n]+)*)|[^\n]*)(?:\n|$))+"
        ),
        hr = HR_PAT,
        fence = FENCE_OPEN,
        tags = HTML_BLOCK_TAGS,
    ))
});

pub(super) static LIST: LazyLock<Regex> =
    LazyLock::new(|| re(r"^( {0,3}(?:[*+-]|\d{1,9}[.)]))([ \t][^\n]*?)?(?:\n|$)"));

pub(super) static HTML: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r#"(?i)^ {{0,3}}(?:<(script|pre|style|textarea)[\s>][\s\S]*?(?:</\1>[^\n]*\n*|$)|"#,
            r#"<!--(?:-?>|[\s\S]*?(?:-->|$))[^\n]*(\n+|$)|"#,
            r#"<\?[\s\S]*?(?:\?>[^\n]*\n*|$)|<![A-Z][\s\S]*?(?:>[^\n]*\n*|$)|"#,
            r#"<!\[CDATA\[[\s\S]*?(?:\]\]>[^\n]*\n*|$)|"#,
            r#"</?({tags})(?: +|\n|/?>)[\s\S]*?(?:(?:\n[ \t]*)+\n|$)|"#,
            r#"<(?!script|pre|style|textarea)([a-z][A-Za-z0-9_-]*)"#,
            r#"(?: +[a-zA-Z:_][A-Za-z0-9_.:-]*"#,
            r#"(?: *= *"[^"\n]*"| *= *'[^'\n]*'| *= *[^\s"'=<>`]+)?)*? */?>"#,
            r#"(?=[ \t]*(?:\n|$))[\s\S]*?(?:(?:\n[ \t]*)+\n|$)|"#,
            r#"</(?!script|pre|style|textarea)[a-z][A-Za-z0-9_-]*\s*>"#,
            r#"(?=[ \t]*(?:\n|$))[\s\S]*?(?:(?:\n[ \t]*)+\n|$))"#,
        ),
        tags = HTML_BLOCK_TAGS,
    ))
});

const TITLE_DQ: &str = "\"(?:\\\\\"?|[^\"\\\\])*\"";

const TITLE_SQ: &str = r"\x27(?:\\\x27?|[^\x27\\])*\x27";

pub(super) static DEF: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^ {{0,3}}\[((?!\s*\])(?:\\[\s\S]|[^\[\]\\])+)\]: *(?:\n[ \t]*)?",
            r"([^<\s][^\s]*|<.*?>)(?:(?: +(?:\n[ \t]*)?| *\n[ \t]*)",
            r"(({dq}|'[^'\n]*(?:\n[^'\n]+)*\n?'|\([^()]*\))))? *(?:\n+|$)",
        ),
        dq = TITLE_DQ,
    ))
});

fn table_body_pattern() -> String {
    format!(
        concat!(
            r" *([^\n ].*)\n {{0,3}}((?:\| *)?:?-+:? *(?:\| *:?-+:? *)*(?:\| *)?)",
            r"(?:\n((?:(?! *\n|{hr}| {{0,3}}#{{1,6}}(?:\s|$)| {{0,3}}>|",
            r"(?: {{4}}| {{0,3}}\t)[^\n]|{fence}| {{0,3}}(?:[*+-]|1[.)])[ \t]|",
            r"</?(?:{tags})(?: +|\n|/?>)|<(?:script|pre|style|textarea|!--))",
            r".+(?:\n|$))*)\n*|$)"
        ),
        hr = HR_PAT,
        fence = FENCE_OPEN,
        tags = HTML_BLOCK_TAGS,
    )
}

pub(super) static TABLE: LazyLock<Regex> =
    LazyLock::new(|| re(&format!("^{}", table_body_pattern())));

pub(super) static LHEADING: LazyLock<Regex> = LazyLock::new(|| {
    let stop = concat!(
        r" {0,3}(?:[*+-]|\d{1,9}[.)]) |(?: {4}| {0,3}\t)| {0,3}(?:`{3,}|~{3,})|",
        r" {0,3}>| {0,3}#{1,6}(?:\s|$)| {0,3}<[^\n>]+>\n| {0,3}\|?(?:[:\- ]*\|)+[\:\- ]*\n",
    );
    re(&format!(
        r"^(?!{stop})((?:.|\n(?!\s*?\n|{stop}))+?)\n {{0,3}}(=+|-+) *(?:\n+|$)"
    ))
});

pub(super) static PARAGRAPH: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^([^\n]+(?:\n(?!{hr}| {{0,3}}#{{1,6}}(?:\s|$)| {{0,3}}>|{fence}|",
            r" {{0,3}}(?:[*+-]|1[.)])[ \t]+[^ \t\n]|",
            r"</?(?:{tags})(?: +|\n|/?>)|<(?:script|pre|style|textarea|!--)|",
            r"{table}|[ \t]+\n)[^\n]+)*)"
        ),
        hr = HR_PAT,
        fence = FENCE_OPEN,
        tags = HTML_BLOCK_TAGS,
        table = table_body_pattern(),
    ))
});

pub(super) static TEXT: LazyLock<Regex> = LazyLock::new(|| re(r"^[^\n]+"));

pub(super) static ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| re(r##"^\\([!"#$%&'()*+,\-./:;<=>?@\[\]\\^_`{|}~])"##));

pub(super) static TAG: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"^<!--(?:-?>|[\s\S]*?-->)|^</[a-zA-Z][A-Za-z0-9_:-]*\s*>|"#,
        r#"^<[a-zA-Z][A-Za-z0-9_-]*(?:\s+[a-zA-Z:_][A-Za-z0-9_.:-]*"#,
        r#"(?:\s*=\s*"[^"]*"|\s*=\s*'[^']*'|\s*=\s*[^\s"'=<>`]+)?)*?\s*/?>|"#,
        r#"^<\?[\s\S]*?\?>|^<![a-zA-Z]+\s[\s\S]*?>|^<!\[CDATA\[[\s\S]*?\]\]>"#,
    ))
});

const LINK_LABEL: &str =
    r"(?:\[(?:\\[\s\S]|[^\[\]\\])*\]|\\[\s\S]|`+(?!`)[^`]*?`+(?!`)|``+(?=\])|[^\[\]\\`])*?";

pub(super) static LINK: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^!?\[({label})\]\(\s*(<(?:\\.|[^\n<>\\])+>|[^ \t\n\x00-\x1f]+|(?=\)))",
            r"(?:(?:[ \t]+(?:\n[ \t]*)?|\n[ \t]*)",
            r"({dq}|{sq}|\((?:\\\)?|[^)\\])*\)))?\s*\)",
        ),
        label = LINK_LABEL,
        dq = TITLE_DQ,
        sq = TITLE_SQ,
    ))
});

pub(super) static REFLINK: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^!?\[({LINK_LABEL})\]\[((?!\s*\])(?:\\[\s\S]|[^\[\]\\])+)\]"
    ))
});

pub(super) static NOLINK: LazyLock<Regex> =
    LazyLock::new(|| re(r"^!?\[((?!\s*\])(?:\\[\s\S]|[^\[\]\\])+)\](?:\[\])?"));

pub(super) static REFLINK_SEARCH: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"!?\[({label})\]\[((?!\s*\])(?:\\[\s\S]|[^\[\]\\])+)\]|",
            r"!?\[((?!\s*\])(?:\\[\s\S]|[^\[\]\\])+)\](?:\[\])?(?!\()",
        ),
        label = LINK_LABEL,
    ))
});

pub(super) static BLOCK_SKIP: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"\[(?:[^\[\]`]|(`+)[^`]+\1(?!`))*?\]",
        r"\((?:\\[\s\S]|[^\\\(\)]|\((?:\\[\s\S]|[^\\\(\)])*\))*\)|",
        r"(?<!`)(`+)[^`]+\2(?!`)|<(?! )[^<>]*?>",
    ))
});

pub(super) static ANY_PUNCT: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"\\([{PS}])")));

pub(super) static EM_L: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^(?:\*+(?:((?!\*)(?!~)[{ps}])|([^\s*]))?)|",
            r"^_+(?:((?!_)(?!~)[{ps}])|([^\s_]))?"
        ),
        ps = PS,
    ))
});

pub(super) static EM_R_AST_SKIP: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[^_*]*?__[^_*]*?\*[^_*]*?(?=__)"));

pub(super) static EM_R_UND_SKIP: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[^_*]*?\*\*[^_*]*?_[^_*]*?(?=\*\*)"));

pub(super) static PUNCT_OR_SYMBOL: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"[{PS}]")));

#[cfg(test)]
pub(super) static EM_R_AST: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^[^_*]*?__[^_*]*?\*[^_*]*?(?=__)|[^*]+(?=[^*])|",
            r"(?!\*)(?!~)[{ps}](\*+)(?=[\s]|$)|",
            r"(?:[^\s{ps}]|~)(\*+)(?!\*)(?=(?!~)[\s{ps}]|$)|",
            r"(?!\*)(?!~)[\s{ps}](\*+)(?=(?:[^\s{ps}]|~))|",
            r"[\s](\*+)(?!\*)(?=(?!~)[{ps}])|",
            r"(?!\*)(?!~)[{ps}](\*+)(?!\*)(?=(?!~)[{ps}])|",
            r"(?:[^\s{ps}]|~)(\*+)(?=(?:[^\s{ps}]|~))"
        ),
        ps = PS,
    ))
});

#[cfg(test)]
pub(super) static EM_R_UND: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        concat!(
            r"^[^_*]*?\*\*[^_*]*?_[^_*]*?(?=\*\*)|[^_]+(?=[^_])|",
            r"(?!_)[{ps}](_+)(?=[\s]|$)|",
            r"[^\s{ps}](_+)(?!_)(?=[\s{ps}]|$)|",
            r"(?!_)[\s{ps}](_+)(?=[^\s{ps}])|",
            r"[\s](_+)(?!_)(?=[{ps}])|",
            r"(?!_)[{ps}](_+)(?!_)(?=[{ps}])"
        ),
        ps = PS,
    ))
});

pub(super) static CODESPAN: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)"));

pub(super) static BR: LazyLock<Regex> = LazyLock::new(|| re(r"^( {2,}|\\)\n(?!\s*$)"));

pub(super) static AUTOLINK: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"^<([a-zA-Z][a-zA-Z0-9+.-]{1,31}:[^\s\x00-\x1f<>]*|",
        r"[a-zA-Z0-9.!#$%&'*+/=?_`{|}~-]+(@)",
        r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?",
        r"(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)+(?![-_]))>",
    ))
});

pub(super) static URL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"^((?:[hH][tT][tT][pP][sS]?|[fF][tT][pP])://|www\.)",
        r"(?:[a-zA-Z0-9\-]+\.?)+[^\s<]*|",
        r"^[A-Za-z0-9._+-]+(@)[a-zA-Z0-9-_]+",
        r"(?:\.[a-zA-Z0-9-_]*[a-zA-Z0-9])+(?![-_])",
    ))
});

pub(super) static BACKPEDAL: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"(?:[^?!.,:;*_'"~()&]+|\([^)]*\)|&(?![a-zA-Z0-9]+;$)|[?!.,:;*_'"~)]+(?!$))+"#)
});

#[cfg(test)]
pub(super) static INLINE_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"^(`+|~+|[^`~])(?:(?=[`~])|(?= {2,}\n)|",
        r"(?=[a-zA-Z0-9.!#$%&'*+/=?_`{\|}~-]+@)|",
        r"[\s\S]*?(?:(?=[\\<!\[`*~_]|(?<![A-Za-z0-9_])_|",
        r"[hH][tT][tT][pP][sS]?|[fF][tT][pP]://|www\.|$)|",
        r"[^ ](?= {2,}\n)|",
        r"[^a-zA-Z0-9.!#$%&'*+/=?_`{\|}~-](?=[a-zA-Z0-9.!#$%&'*+/=?_`{\|}~-]+@)))",
    ))
});

pub(super) static PUNCT: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^((?![*_])[\s{PS}])")));

pub(super) static BULLET_DEPTH: LazyLock<Regex> = LazyLock::new(|| re(r"^\[[ xX]\] +\S"));

pub(super) static TASK: LazyLock<Regex> = LazyLock::new(|| re(r"^\[[ xX]\] +"));

pub(super) static CHECKBOX: LazyLock<Regex> = LazyLock::new(|| re(r"\[[ xX]\]"));

pub(super) static BQ_START: LazyLock<Regex> = LazyLock::new(|| re(r"^ {0,3}>"));

pub(super) static BQ_SETEXT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\n {0,3}((?:=+|-+) *)(?=\n|$)"));

pub(super) static BQ_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^ {0,3}>[ \t]?"));

pub(super) static DOUBLE_BLANK: LazyLock<Regex> = LazyLock::new(|| re(r"\n[ \t]*\n[ \t]*$"));

pub(super) static ANY_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"\n.*\n"));

pub(super) static INDENT_COMP: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s+)(?:```)"));

pub(super) static CODE_INDENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^(?: {1,4}| {0,3}\t)"));

pub(super) static STRICT_DEL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(~~)(?=[^\s~])((?:\\.|[^\\])*?(?:\\.|[^\s~\\]))\1(?=[^~]|$)"));

pub(super) static LATEX_BLOCK_AT_START: LazyLock<Regex> =
    LazyLock::new(|| re(r"^ {0,3}(?:\$\$|\\\[)"));

pub(super) static LATEX_BLOCK_AFTER_NEWLINE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\n {0,3}(?:\$\$|\\\[)"));

pub(super) static LATEX_DOLLAR: LazyLock<Regex> =
    LazyLock::new(|| re(r"^ {0,3}\$\$[ \t]*(?:\n)?([\s\S]*?)\$\$[ \t]*(?:\n|$)"));

pub(super) static LATEX_BRACKET: LazyLock<Regex> =
    LazyLock::new(|| re(r"^ {0,3}\\\[[ \t]*(?:\n)?([\s\S]*?)\\\][ \t]*(?:\n|$)"));

pub(super) static LATEX_PENDING_BRACKET: LazyLock<Regex> =
    LazyLock::new(|| re(r"^ {0,3}\\\[[ \t]*(?:\n)?([\s\S]*)$"));

pub(super) static LATEX_PENDING_DOLLAR: LazyLock<Regex> =
    LazyLock::new(|| re(r"^ {0,3}\$\$[ \t]*(?:\n)?([\s\S]*)$"));

pub(super) static PENDING_MATH: LazyLock<Regex> =
    LazyLock::new(|| re(r"\\[A-Za-z]+|[_^=+*/<>()\[\]|±≤≥≠≈∈→⇒∞∫∑√-]"));

pub(super) static ENV_LIKE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Z_][A-Z0-9_]*(?:[^A-Za-z0-9_\s])?$"));

pub(super) static IDENT_START: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z_][A-Za-z0-9_]*"));

pub(super) static ALNUM: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}]"));

/// A list's item rule per bullet (`*`, `+`, `-`, `1.`, `1)`), compiled once instead of per list.
pub(super) static LIST_ITEM: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [r"\*", r"\+", r"\-", r"\d{1,9}\.", r"\d{1,9}\)"]
        .map(|bullet| re(&format!(r"^( {{0,3}}{bullet})((?:[\t ][^\n]*)?(?:\n|$))")))
});

/// The lines that end a list item, for an item indent `lim + 1` (`lim` 0..=3).
pub(super) struct ItemEnds {
    pub next_bullet: Regex,
    pub hr: Regex,
    pub fences: Regex,
    pub heading: Regex,
    pub html: Regex,
    pub quote: Regex,
}

/// [`ItemEnds`] per `lim`, compiled once instead of per list item.
pub(super) static LIST_ITEM_ENDS: LazyLock<[ItemEnds; 4]> = LazyLock::new(|| {
    [0, 1, 2, 3].map(|lim| ItemEnds {
        next_bullet: re(&format!(
            r"^ {{0,{lim}}}(?:[*+-]|\d{{1,9}}[.)])((?:[ \t][^\n]*)?(?:\n|$))"
        )),
        hr: re(&format!(
            r"^ {{0,{lim}}}((?:- *){{3,}}|(?:_ *){{3,}}|(?:\* *){{3,}})(?:\n+|$)"
        )),
        fences: re(&format!(r"^ {{0,{lim}}}(?:```|~~~)")),
        heading: re(&format!(r"^ {{0,{lim}}}#")),
        html: re(&format!(r"(?i)^ {{0,{lim}}}<(?:[a-z].*>|!--)")),
        quote: re(&format!(r"^ {{0,{lim}}}>")),
    })
});
