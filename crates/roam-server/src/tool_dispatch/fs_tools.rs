//! Work-gated filesystem coding tools (`read`, `write`, `edit`) with binary detection,
//! multibyte UTF-8 safe offsets, atomic sibling-temp rename (`rustix::fs::rename`),
//! exact patch matching, stale-edit conflict rejection, and structured diff cards.

use super::CodingToolLimits;
use super::gate::{AuthorizedWorkTarget, ToolDispatchError, ToolWorkGate, WorkGateOperation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use tokio::sync::watch;

const BINARY_SNIFF_BYTES: usize = 8192;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadToolInput {
    pub path: String,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub byte_offset: Option<usize>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadCard {
    pub kind: String,
    pub path: String,
    pub is_binary: bool,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub start_line: usize,
    pub shown_lines: usize,
    pub byte_offset: usize,
    pub bytes_returned: usize,
    pub truncated: bool,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteToolInput {
    pub path: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteCard {
    pub kind: String,
    pub path: String,
    pub created: bool,
    pub bytes_written: usize,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditToolInput {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditDiffLine {
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditDiffCard {
    pub kind: String,
    pub path: String,
    pub replacements: usize,
    pub additions: usize,
    pub deletions: usize,
    pub before_sha256: String,
    pub after_sha256: String,
    pub diff: String,
    pub lines: Vec<EditDiffLine>,
}

struct ReadContext<'a> {
    path: &'a str,
    text: &'a str,
    total_bytes: usize,
    sha256: String,
    max_bytes: usize,
}

pub fn execute_read(
    target: &AuthorizedWorkTarget,
    input: &ReadToolInput,
    limits: CodingToolLimits,
) -> Result<ReadCard, ToolDispatchError> {
    let bytes = fs::read(&target.resolved_path).map_err(|err| map_fs_err(&input.path, &err))?;
    let sha = file_sha256_hex(&bytes);
    if is_probably_binary(&bytes) {
        return Ok(ReadCard {
            kind: "read".to_owned(),
            path: input.path.clone(),
            is_binary: true,
            total_bytes: bytes.len(),
            total_lines: 0,
            start_line: 0,
            shown_lines: 0,
            byte_offset: 0,
            bytes_returned: 0,
            truncated: !bytes.is_empty(),
            sha256: sha,
            content: None,
        });
    }

    let text = String::from_utf8_lossy(&bytes);
    let ctx = ReadContext {
        path: &input.path,
        text: &text,
        total_bytes: bytes.len(),
        sha256: sha,
        max_bytes: input.max_bytes.unwrap_or(limits.max_bytes).min(limits.max_bytes).max(1),
    };
    if let Some(raw_byte_offset) = input.byte_offset {
        return Ok(read_by_byte_offset(ctx, raw_byte_offset));
    }

    let max_lines = input.limit.unwrap_or(limits.max_lines).min(limits.max_lines).max(1);
    let start_line = input.offset.unwrap_or(1).max(1);
    Ok(read_by_lines(ctx, start_line, max_lines))
}

fn read_by_byte_offset(ctx: ReadContext<'_>, raw_offset: usize) -> ReadCard {
    let start = ceil_char_boundary(ctx.text, raw_offset.min(ctx.text.len()));
    let tail = &ctx.text[start..];
    let end = floor_char_boundary(tail, ctx.max_bytes.min(tail.len()));
    let window = &tail[..end];
    ReadCard {
        kind: "read".to_owned(),
        path: ctx.path.to_owned(),
        is_binary: false,
        total_bytes: ctx.total_bytes,
        total_lines: count_lines(ctx.text),
        start_line: 1,
        shown_lines: count_lines(window),
        byte_offset: start,
        bytes_returned: window.len(),
        truncated: start + end < ctx.text.len(),
        sha256: ctx.sha256,
        content: Some(window.to_owned()),
    }
}

fn read_by_lines(ctx: ReadContext<'_>, start_line: usize, max_lines: usize) -> ReadCard {
    let all_lines: Vec<&str> = ctx.text.split_inclusive('\n').collect();
    let start_idx = start_line.saturating_sub(1).min(all_lines.len());
    let (out, shown_lines, mut truncated) = collect_bounded_lines(&all_lines[start_idx..], max_lines, ctx.max_bytes);
    if start_idx + shown_lines < all_lines.len() {
        truncated = true;
    }
    ReadCard {
        kind: "read".to_owned(),
        path: ctx.path.to_owned(),
        is_binary: false,
        total_bytes: ctx.total_bytes,
        total_lines: all_lines.len(),
        start_line,
        shown_lines,
        byte_offset: 0,
        bytes_returned: out.len(),
        truncated,
        sha256: ctx.sha256,
        content: Some(out),
    }
}

fn collect_bounded_lines(lines: &[&str], max_lines: usize, max_bytes: usize) -> (String, usize, bool) {
    let mut out = String::new();
    let mut shown = 0usize;
    for line in lines {
        if shown >= max_lines {
            return (out, shown, true);
        }
        if out.len() + line.len() > max_bytes {
            let cut = floor_char_boundary(line, max_bytes.saturating_sub(out.len()));
            out.push_str(&line[..cut]);
            shown += usize::from(cut > 0);
            return (out, shown, true);
        }
        out.push_str(line);
        shown += 1;
    }
    (out, shown, false)
}

pub fn execute_write(
    gate: &ToolWorkGate,
    target: &AuthorizedWorkTarget,
    input: &WriteToolInput,
    cancel: &watch::Receiver<bool>,
) -> Result<WriteCard, ToolDispatchError> {
    let created = !target.resolved_path.exists();
    let bytes = input.content.as_bytes();
    atomic_write_verified(gate, target, WorkGateOperation::Write, bytes, cancel, &input.path)?;
    Ok(WriteCard {
        kind: "write".to_owned(),
        path: input.path.clone(),
        created,
        bytes_written: bytes.len(),
        sha256: file_sha256_hex(bytes),
    })
}

pub fn execute_edit(
    gate: &ToolWorkGate,
    target: &AuthorizedWorkTarget,
    input: &EditToolInput,
    cancel: &watch::Receiver<bool>,
) -> Result<EditDiffCard, ToolDispatchError> {
    if input.old_text.is_empty() {
        return Err(ToolDispatchError::InvalidRequest {
            message: "edit requires non-empty `oldText`".to_owned(),
        });
    }
    let (current, before_sha) =
        read_editable_text(&target.resolved_path, &input.path, input.expected_sha256.as_deref())?;
    let (updated, replacements) = apply_exact_patch(&current, input)?;
    atomic_write_verified(
        gate,
        target,
        WorkGateOperation::Edit,
        updated.as_bytes(),
        cancel,
        &input.path,
    )?;
    let (diff, lines, additions, deletions) = build_edit_diff(&current, &updated, &input.path);
    Ok(EditDiffCard {
        kind: "edit".to_owned(),
        path: input.path.clone(),
        replacements,
        additions,
        deletions,
        before_sha256: before_sha,
        after_sha256: file_sha256_hex(updated.as_bytes()),
        diff,
        lines,
    })
}

fn read_editable_text(
    resolved: &Path,
    display_path: &str,
    expected_sha: Option<&str>,
) -> Result<(String, String), ToolDispatchError> {
    let raw = fs::read(resolved).map_err(|err| map_fs_err(display_path, &err))?;
    let make_binary = || ToolDispatchError::BinaryFile {
        path: display_path.to_owned(),
    };
    if is_probably_binary(&raw) {
        return Err(make_binary());
    }
    let actual_sha = file_sha256_hex(&raw);
    if let Some(expected) = expected_sha
        && expected != actual_sha
    {
        return Err(ToolDispatchError::StaleEdit {
            path: display_path.to_owned(),
            message: "file changed since last read".to_owned(),
            expected_sha256: Some(expected.to_owned()),
            actual_sha256: actual_sha,
        });
    }
    let text = String::from_utf8(raw).map_err(|_| make_binary())?;
    Ok((text, actual_sha))
}

fn apply_exact_patch(current: &str, input: &EditToolInput) -> Result<(String, usize), ToolDispatchError> {
    let matches = current.matches(&input.old_text).count();
    if matches == 0 {
        return Err(ToolDispatchError::PatchMismatch {
            path: input.path.clone(),
            message: "oldText was not found in target file".to_owned(),
            occurrences: 0,
        });
    }
    if matches > 1 && !input.replace_all {
        return Err(ToolDispatchError::PatchMismatch {
            path: input.path.clone(),
            message: format!("oldText matched {matches} locations; pass replaceAll or more context"),
            occurrences: matches,
        });
    }
    if input.replace_all {
        Ok((current.replace(&input.old_text, &input.new_text), matches))
    } else {
        Ok((current.replacen(&input.old_text, &input.new_text, 1), 1))
    }
}

/// Writes `bytes` to a sibling temp file, fsyncs, re-checks the live `Work` grant and
/// cancellation signal, then atomically renames via `rustix::fs::rename`.
/// Any error drops the `NamedTempFile` before rename so zero partial writes are ever visible.
pub fn atomic_write_verified(
    gate: &ToolWorkGate,
    target: &AuthorizedWorkTarget,
    op: WorkGateOperation,
    bytes: &[u8],
    cancel: &watch::Receiver<bool>,
    display_path: &str,
) -> Result<(), ToolDispatchError> {
    if *cancel.borrow() {
        return Err(ToolDispatchError::Cancelled {
            message: format!("refused write to `{display_path}` after cancellation"),
        });
    }
    let staged = stage_sibling_temp(target, bytes, display_path)?;
    if *cancel.borrow() {
        return Err(ToolDispatchError::Cancelled {
            message: format!("refused atomic rename for `{display_path}` after cancellation"),
        });
    }
    gate.recheck_active(&target.session_id, op, Some(&target.grant_id))?;
    rustix::fs::rename(&*staged, &target.resolved_path).map_err(|err| ToolDispatchError::Io {
        message: format!("atomic rename for `{display_path}` failed: {err}"),
    })
}

fn stage_sibling_temp(
    target: &AuthorizedWorkTarget,
    bytes: &[u8],
    display_path: &str,
) -> Result<tempfile::TempPath, ToolDispatchError> {
    let parent = target
        .resolved_path
        .parent()
        .ok_or_else(|| ToolDispatchError::InvalidRequest {
            message: format!("target path `{display_path}` has no parent directory"),
        })?;
    if target.protected_paths.is_protected(parent) {
        return Err(ToolDispatchError::ProtectedPath {
            path: display_path.to_owned(),
        });
    }
    fs::create_dir_all(parent).map_err(|err| map_fs_err(display_path, &err))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".roam-tool-tmp-")
        .tempfile_in(parent)
        .map_err(|err| map_fs_err(display_path, &err))?;
    tmp.as_file_mut()
        .write_all(bytes)
        .and_then(|()| tmp.as_file_mut().sync_all())
        .map_err(|err| map_fs_err(display_path, &err))?;
    Ok(tmp.into_temp_path())
}

pub fn is_probably_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    if sample.is_empty() {
        return false;
    }
    if sample.contains(&0) {
        return true;
    }
    let control_count = sample.iter().filter(|&&b| b < 0x09 || (b > 0x0d && b < 0x20)).count();
    control_count * 100 / sample.len() > 15
}

pub fn file_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

pub fn count_lines(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.split_inclusive('\n').count()
    }
}

pub fn build_edit_diff(before: &str, after: &str, path: &str) -> (String, Vec<EditDiffLine>, usize, usize) {
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let prefix = old_lines
        .iter()
        .zip(new_lines.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let max_suffix = old_lines.len().min(new_lines.len()).saturating_sub(prefix);
    let suffix = old_lines
        .iter()
        .rev()
        .zip(new_lines.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let mut diff_text = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@\n",
        prefix + 1,
        old_mid.len(),
        prefix + 1,
        new_mid.len()
    );
    let mut diff_lines = Vec::with_capacity(old_mid.len() + new_mid.len());
    for line in old_mid {
        diff_text.push('-');
        diff_text.push_str(line);
        diff_text.push('\n');
        diff_lines.push(EditDiffLine {
            kind: "remove".to_owned(),
            text: (*line).to_owned(),
        });
    }
    for line in new_mid {
        diff_text.push('+');
        diff_text.push_str(line);
        diff_text.push('\n');
        diff_lines.push(EditDiffLine {
            kind: "add".to_owned(),
            text: (*line).to_owned(),
        });
    }
    (diff_text, diff_lines, new_mid.len(), old_mid.len())
}

fn map_fs_err(path: &str, err: &std::io::Error) -> ToolDispatchError {
    if err.kind() == std::io::ErrorKind::NotFound {
        ToolDispatchError::NotFound { path: path.to_owned() }
    } else {
        ToolDispatchError::Io {
            message: format!("{path}: {err}"),
        }
    }
}
