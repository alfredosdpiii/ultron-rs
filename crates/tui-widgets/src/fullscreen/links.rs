//! OSC 8 hyperlinks and plain-text URLs on a painted row, plus hover underlining.

use tui_ansi::utils::{TARGET_PARAMS, ansi_len, clean_link_url, grapheme_width};
use ultron_unicode::graphemes;

const TAB_DISPLAY_WIDTH: usize = 3;

enum Piece<'a> {
    Code(&'a str),
    Cell { text: &'a str, col: usize, width: usize },
}

fn pieces(line: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut col = 0;
    let mut idx = 0;

    while idx < line.len() {
        if let Some(len) = ansi_len(line, idx) {
            out.push(Piece::Code(&line[idx..idx + len]));
            idx += len;
            continue;
        }
        let mut end = idx;
        while end < line.len() && ansi_len(line, end).is_none() {
            end += line[end..].chars().next().map_or(1, char::len_utf8);
        }
        for text in graphemes(&line[idx..end]) {
            let width = if text == "\t" {
                TAB_DISPLAY_WIDTH
            } else {
                grapheme_width(text)
            };
            out.push(Piece::Cell { text, col, width });
            col += width;
        }
        idx = end;
    }

    out
}

struct Cell<'a> {
    text: &'a str,
    col: usize,
    width: usize,
    link: Option<&'a str>,
    target: bool,
}

fn update_osc8_state<'a>(code: &'a str, active: &mut Option<&'a str>, target: &mut bool) {
    let Some((params, url)) = osc8_parts(code) else {
        return;
    };
    *active = (!url.is_empty() && clean_link_url(url)).then_some(url);
    *target = params == TARGET_PARAMS;
}

fn cells(line: &str) -> Vec<Cell<'_>> {
    let mut active = None;
    let mut target = false;
    let mut out = Vec::new();

    for piece in pieces(line) {
        match piece {
            Piece::Code(code) => update_osc8_state(code, &mut active, &mut target),
            Piece::Cell { text, col, width } => out.push(Cell {
                text,
                col,
                width,
                link: active,
                target: active.is_some() && target,
            }),
        }
    }

    out
}

fn osc8_parts(code: &str) -> Option<(&str, &str)> {
    let body = code.strip_prefix("\x1b]8;")?;
    let body = body.strip_suffix('\x07').or_else(|| body.strip_suffix("\x1b\\"))?;
    let (params, url) = body.split_once(';')?;
    (!params.contains(';') && !url.contains(['\x07', '\x1b'])).then_some((params, url))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RowLink {
    pub(super) url: String,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) target: bool,
}

fn cell_at(cells: &[Cell<'_>], column: usize) -> Option<usize> {
    cells
        .iter()
        .position(|cell| column >= cell.col && column < cell.col + cell.width)
}

fn osc8_link(cells: &[Cell<'_>], column: usize) -> Option<RowLink> {
    let at = cell_at(cells, column)?;
    let url = cells[at].link?;
    let first = cells[..at]
        .iter()
        .rposition(|cell| cell.link != Some(url))
        .map_or(0, |pos| pos + 1);
    let last = cells[at..]
        .iter()
        .position(|cell| cell.link != Some(url))
        .map_or(cells.len(), |pos| at + pos);
    Some(RowLink {
        url: url.to_string(),
        start: cells[first].col,
        end: cells[last - 1].col + cells[last - 1].width,
        target: cells[at].target,
    })
}

fn is_url_char(text: &str) -> bool {
    text.len() == 1 && text.as_bytes()[0].is_ascii_graphic() && !"<>\"`".contains(text)
}

fn url_len(text: &str, quoted: bool) -> usize {
    let mut open = [0usize; 3];
    let mut end = text.len();
    for (idx, ch) in text.char_indices() {
        let (kind, opens) = match ch {
            '(' => (0, true),
            ')' => (0, false),
            '[' => (1, true),
            ']' => (1, false),
            '{' => (2, true),
            '}' => (2, false),
            '\'' if quoted => {
                end = idx;
                break;
            }
            _ => continue,
        };
        if opens {
            open[kind] += 1;
        } else if open[kind] == 0 {
            end = idx;
            break;
        } else {
            open[kind] -= 1;
        }
    }
    text[..end]
        .trim_end_matches(['.', ',', ';', ':', '!', '?', '\''])
        .len()
}

fn plain_url(cells: &[Cell<'_>], column: usize) -> Option<RowLink> {
    let at = cell_at(cells, column)?;
    if !is_url_char(cells[at].text) {
        return None;
    }
    let first = cells[..at]
        .iter()
        .rposition(|cell| !is_url_char(cell.text))
        .map_or(0, |pos| pos + 1);
    let last = cells[at..]
        .iter()
        .position(|cell| !is_url_char(cell.text))
        .map_or(cells.len(), |pos| at + pos);
    let token: String = cells[first..last].iter().map(|cell| cell.text).collect();
    let clicked = at - first;

    (0..=clicked).find_map(|start| {
        let rest = &token[start..];
        let starts_with = |scheme: &str| {
            rest.get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
        };
        let scheme_len = ["https://", "http://"]
            .into_iter()
            .find(|scheme| starts_with(scheme))?
            .len();
        let len = url_len(rest, token[..start].ends_with('\''));
        (len > scheme_len && clicked < start + len).then(|| RowLink {
            url: rest[..len].to_string(),
            start: cells[first + start].col,
            end: cells[first + start].col + len,
            target: false,
        })
    })
}

pub(super) fn link_at(line: &str, column: usize, plain: bool) -> Option<RowLink> {
    let cells = cells(line);
    osc8_link(&cells, column)
        .filter(|link| openable_url(&link.url) && (plain || !link.target))
        .or_else(|| plain.then(|| plain_url(&cells, column)).flatten())
}

/// Returns true if `url` is a clean `http://`, `https://`, or `mailto:` URL safe to open.
pub fn openable_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    let valid_target = if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        rest.strip_prefix("//")
            .is_some_and(|after| !after.is_empty() && !after.starts_with('/'))
    } else if scheme.eq_ignore_ascii_case("mailto") {
        !rest.is_empty()
    } else {
        false
    };
    valid_target && clean_link_url(url)
}

/// Returns the OSC 8 hyperlink covering visible `column` of `line`.
pub fn osc8_link_at_column(line: &str, column: usize) -> Option<String> {
    osc8_link(&cells(line), column).map(|link| link.url)
}

/// Returns the plain-text `http://` or `https://` URL covering visible `column` of `line`.
pub fn plain_url_at_column(line: &str, column: usize) -> Option<String> {
    plain_url(&cells(line), column).map(|link| link.url)
}

fn push_underlined_piece(
    out: &mut String,
    open: &mut bool,
    piece: Piece<'_>,
    start: usize,
    end: usize,
) {
    match piece {
        Piece::Code(code) => {
            out.push_str(code);
            if *open && code.ends_with('m') {
                out.push_str("\x1b[4m");
            }
        }
        Piece::Cell { text, col, width } => {
            if !*open && col >= start && col < end {
                out.push_str("\x1b[4m");
                *open = true;
            }
            out.push_str(text);
            if *open && col + width >= end {
                out.push_str("\x1b[24m");
                *open = false;
            }
        }
    }
}

pub(super) fn underline_columns(line: &str, start: usize, end: usize) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let mut open = false;

    for piece in pieces(line) {
        push_underlined_piece(&mut out, &mut open, piece, start, end);
    }

    if open {
        out.push_str("\x1b[24m");
    }
    out
}
