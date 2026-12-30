use super::types::{DocError, OutlineHeading};

pub fn heading_slug(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    slug.trim_end_matches('-').to_owned()
}

/// Extracts ATX headings while ignoring lines inside fenced code blocks.
pub fn extract_outline(text: &str) -> Vec<OutlineHeading> {
    let mut headings = Vec::new();
    let mut in_fence: Option<char> = None;
    let mut offset = 0usize;

    for (idx, raw_line) in text.split_inclusive('\n').enumerate() {
        let trimmed = raw_line.trim_end_matches(['\r', '\n']).trim_start();
        if let Some(ch) = detect_fence_char(trimmed) {
            in_fence = next_fence_state(in_fence, ch);
        } else if in_fence.is_none()
            && let Some((level, title)) = parse_atx_heading(trimmed)
        {
            headings.push(OutlineHeading {
                key: format!("h{}", headings.len() + 1),
                level,
                slug: heading_slug(title),
                title: title.to_owned(),
                line: idx + 1,
                byte_offset: offset,
            });
        }
        offset += raw_line.len();
    }
    headings
}

fn next_fence_state(current: Option<char>, marker: char) -> Option<char> {
    match current {
        Some(open) if open == marker => None,
        Some(open) => Some(open),
        None => Some(marker),
    }
}

fn detect_fence_char(trimmed: &str) -> Option<char> {
    if trimmed.starts_with("```") {
        Some('`')
    } else if trimmed.starts_with("~~~") {
        Some('~')
    } else {
        None
    }
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    (!title.is_empty()).then_some((hashes as u8, title))
}

pub fn doc_title_and_summary(text: &str, fallback_title: &str) -> (String, String) {
    let title = text
        .lines()
        .find_map(|l| parse_atx_heading(l.trim()).map(|(_, h)| h.to_owned()))
        .unwrap_or_else(|| fallback_title.to_owned());

    let mut summary = String::new();
    for trimmed in text.lines().map(str::trim) {
        if trimmed.is_empty() {
            if !summary.is_empty() {
                break;
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if !summary.is_empty() {
            summary.push(' ');
        }
        summary.push_str(trimmed);
        if summary.len() >= 180 {
            break;
        }
    }
    (title, summary)
}

/// Extracts the exact section matching heading key (`h1`), case-insensitive title, or slug.
pub fn extract_section(doc_id: &str, text: &str, query: &str) -> Result<(OutlineHeading, String), DocError> {
    let headings = extract_outline(text);
    let needle = query.trim();
    let needle_slug = heading_slug(needle);

    let found_idx = headings.iter().position(|h| {
        h.key.eq_ignore_ascii_case(needle)
            || h.title.eq_ignore_ascii_case(needle)
            || (!needle_slug.is_empty() && h.slug == needle_slug)
    });

    let Some(idx) = found_idx else {
        return Err(DocError::MissingHeading {
            id: doc_id.to_owned(),
            section: needle.to_owned(),
            available: headings.iter().map(|h| h.title.clone()).collect(),
        });
    };

    let target = headings[idx].clone();
    let end_offset = headings[idx + 1..]
        .iter()
        .find(|next| next.level <= target.level)
        .map_or(text.len(), |next| next.byte_offset);

    let slice = text[target.byte_offset..end_offset].trim_end().to_owned();
    Ok((target, slice))
}
