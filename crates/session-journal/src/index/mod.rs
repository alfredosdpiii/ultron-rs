//! Persistent two-tier session index and bounded parallel scanner.
//!
//! Tier 1 (`MetaIndex`): compact per-store index of every directory fingerprint, distinct cwds,
//! and a length-prefixed `files_blob` so cold directories are skipped in O(1).
//! Tier 2 (`details`): per-directory sidecar storing `SessionDetails`.

mod details;
mod layout;

pub(crate) use details::list_details;

use crate::catalog::{self, session_directory_name, sort_newest};
use crate::index_codec::{self, persist_atomic};
use crate::names::SessionBrief;
use crate::repo::Metadata;
use crate::scan::{self, SummaryFields};
use layout::{
    CacheLayout, RACY_WINDOW_NS, canonical_root_key, dir_fingerprint, file_fingerprint, is_racy,
    now_ns, run_parallel,
};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub mtime_ns: i128,
    pub size_bytes: u64,
    pub ino: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirFingerprint {
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CachedHeader {
    pub id: String,
    pub created_at: i64,
    pub storage_version: i64,
    pub cwd: String,
    pub parent_session_id: Option<String>,
    pub legacy_parent_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CachedSummary {
    pub name: Option<String>,
    pub automatic_name: bool,
    pub first_message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CachedFile {
    pub file_name: String,
    pub fp: FileFingerprint,
    pub modified_at_ms: f64,
    pub header: Option<CachedHeader>,
    pub summary: Option<CachedSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DirFiles {
    Decoded(Vec<CachedFile>),
    Raw { start: usize, len: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CachedDir {
    pub dir_name: String,
    pub fp: DirFingerprint,
    pub has_empty_negative: bool,
    pub cwds: Vec<String>,
    pub files: DirFiles,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MetaIndex {
    pub saved_at_ns: i128,
    pub root_path: String,
    pub dirs: Vec<CachedDir>,
    pub backing: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CachedDetailsEntry {
    pub file_name: String,
    pub fp: FileFingerprint,
    pub name: Option<String>,
    pub automatic_name: bool,
    pub first_message: String,
    pub message_count: usize,
    pub all_messages_text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DetailsIndex {
    pub saved_at_ns: i128,
    pub dir_name: String,
    pub entries: Vec<CachedDetailsEntry>,
}

impl From<Metadata> for CachedHeader {
    fn from(m: Metadata) -> Self {
        Self {
            id: m.id,
            created_at: m.created_at,
            storage_version: m.storage_version,
            cwd: m.cwd,
            parent_session_id: m.parent_session_id,
            legacy_parent_path: m.legacy_parent_session_path,
        }
    }
}

impl CachedHeader {
    fn into_metadata(self, path: PathBuf, modified_at: f64) -> Metadata {
        Metadata {
            id: self.id,
            created_at: self.created_at,
            storage_version: self.storage_version,
            cwd: self.cwd,
            path,
            modified_at,
            parent_session_id: self.parent_session_id,
            legacy_parent_session_path: self.legacy_parent_path,
        }
    }
}

impl From<SummaryFields> for CachedSummary {
    fn from(s: SummaryFields) -> Self {
        Self {
            name: s.name,
            automatic_name: s.automatic_name,
            first_message: s.first_message,
        }
    }
}

impl CachedDir {
    fn refresh_summary_flags(&mut self) {
        let DirFiles::Decoded(files) = &self.files else {
            return;
        };
        let mut cwds = BTreeSet::new();
        let mut has_empty = false;
        for f in files {
            match &f.header {
                Some(h) => {
                    cwds.insert(h.cwd.as_str());
                }
                None if f.fp.size_bytes == 0 => has_empty = true,
                None => {}
            }
        }
        self.has_empty_negative = has_empty;
        self.cwds = cwds.into_iter().map(str::to_string).collect();
    }

    fn into_decoded_files(self) -> Vec<CachedFile> {
        match self.files {
            DirFiles::Decoded(files) => files,
            DirFiles::Raw { .. } => Vec::new(),
        }
    }
}

/// Path to the persistent Tier 1 metadata/summary index for `root` (for diagnostics and tests).
pub fn meta_index_path(root: &Path) -> PathBuf {
    let key = canonical_root_key(root);
    CacheLayout::resolve(root, &key).meta_path()
}

/// Path to the persistent Tier 2 per-directory details sidecar for `dir_name` under `root`.
pub fn details_index_path(root: &Path, dir_name: &str) -> PathBuf {
    let key = canonical_root_key(root);
    CacheLayout::resolve(root, &key).details_path(dir_name)
}

enum MetaQuery<'a> {
    AllCwds,
    Cwd {
        target: &'a str,
        expected_dir: String,
        want_summary: bool,
    },
    FindId(&'a str),
}

impl<'a> MetaQuery<'a> {
    fn for_opt_cwd(cwd: Option<&'a str>, want_summary: bool) -> Self {
        match cwd {
            Some(target) => Self::Cwd {
                target,
                expected_dir: session_directory_name(target),
                want_summary,
            },
            None => Self::AllCwds,
        }
    }

    fn dir_is_hot(
        &self,
        dir_name: &str,
        cached: &CachedDir,
        fp: DirFingerprint,
        prev_saved_at: i128,
        backing: &[u8],
    ) -> bool {
        let cutoff = prev_saved_at.saturating_sub(RACY_WINDOW_NS);
        if cached.fp != fp
            || fp.mtime_ns >= cutoff
            || fp.ctime_ns >= cutoff
            || cached.has_empty_negative
        {
            return true;
        }
        match self {
            Self::AllCwds => true,
            Self::Cwd {
                target,
                expected_dir,
                ..
            } => dir_name == expected_dir || cached.cwds.iter().any(|c| c == target),
            Self::FindId(id) => match &cached.files {
                DirFiles::Decoded(files) => {
                    files.iter().any(|f| f.header.as_ref().is_some_and(|h| h.id == *id))
                }
                DirFiles::Raw { start, len } => backing
                    .get(*start..*start + *len)
                    .is_none_or(|blob| scan::contains_bytes(blob, id.as_bytes())),
            },
        }
    }

    fn summary_target(&self) -> Option<&'a str> {
        match self {
            Self::Cwd {
                target,
                want_summary: true,
                ..
            } => Some(target),
            _ => None,
        }
    }
}

struct LiveDir {
    dir_name: String,
    path: PathBuf,
    fp: DirFingerprint,
}

struct LiveFile {
    file_name: String,
    path: PathBuf,
    fp: FileFingerprint,
    modified_at_ms: f64,
}

struct MetaScanJob {
    dir_idx: usize,
    file: LiveFile,
    existing_header: Option<CachedHeader>,
    previous_racy: Option<CachedFile>,
}

fn read_session_dirs(root: &Path) -> Vec<LiveDir> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        dirs.push(LiveDir {
            dir_name: entry.file_name().to_string_lossy().into_owned(),
            path,
            fp: dir_fingerprint(&meta),
        });
    }
    dirs
}

fn read_dir_jsonl_files(dir_path: &Path) -> Vec<LiveFile> {
    let Ok(entries) = fs::read_dir(dir_path) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if !file_name.ends_with(".jsonl") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let (fp, modified_at_ms) = file_fingerprint(&meta);
        files.push(LiveFile {
            file_name,
            path,
            fp,
            modified_at_ms,
        });
    }
    files
}

fn unpack_dir_files(files: DirFiles, backing: &[u8]) -> Option<Vec<CachedFile>> {
    match files {
        DirFiles::Decoded(v) => Some(v),
        DirFiles::Raw { start, len } => {
            index_codec::decode_dir_files(backing.get(start..start + len)?)
        }
    }
}

struct MetaRefresh {
    prev_saved_at: i128,
    dirty: bool,
    any_racy_recheck: bool,
    dirs: Vec<CachedDir>,
    jobs: Vec<MetaScanJob>,
}

impl MetaRefresh {
    fn push_job(
        &mut self,
        dir_idx: usize,
        file: LiveFile,
        existing_header: Option<CachedHeader>,
        previous_racy: Option<CachedFile>,
    ) {
        self.jobs.push(MetaScanJob {
            dir_idx,
            file,
            existing_header,
            previous_racy,
        });
    }

    fn plan_new_dir(&mut self, dir: LiveDir) {
        self.dirty = true;
        let live_files = read_dir_jsonl_files(&dir.path);
        let dir_idx = self.dirs.len();
        self.dirs.push(CachedDir {
            dir_name: dir.dir_name,
            fp: dir.fp,
            has_empty_negative: false,
            cwds: Vec::new(),
            files: DirFiles::Decoded(Vec::with_capacity(live_files.len())),
        });
        for file in live_files {
            self.push_job(dir_idx, file, None, None);
        }
    }

    fn plan_file(
        &mut self,
        dir_idx: usize,
        file: LiveFile,
        cached: Option<CachedFile>,
        summary_cwd: Option<&str>,
    ) -> Option<CachedFile> {
        let Some(cached) = cached else {
            self.dirty = true;
            self.push_job(dir_idx, file, None, None);
            return None;
        };
        if cached.fp == file.fp && !is_racy(file.fp.mtime_ns, self.prev_saved_at) {
            let need_summary = summary_cwd.is_some_and(|cwd| {
                cached.summary.is_none() && cached.header.as_ref().is_some_and(|h| h.cwd == cwd)
            });
            if !need_summary {
                return Some(cached);
            }
            self.dirty = true;
            self.push_job(dir_idx, file, cached.header, None);
            return None;
        }
        let previous_racy = if cached.fp == file.fp {
            self.any_racy_recheck = true;
            Some(cached)
        } else {
            self.dirty = true;
            None
        };
        self.push_job(dir_idx, file, None, previous_racy);
        None
    }

    fn visit_hot_dir(
        &mut self,
        dir: LiveDir,
        prev_fp: DirFingerprint,
        prev_list: Vec<CachedFile>,
        summary_cwd: Option<&str>,
    ) {
        let cutoff = self.prev_saved_at.saturating_sub(RACY_WINDOW_NS);
        if prev_fp != dir.fp {
            self.dirty = true;
        } else if dir.fp.mtime_ns >= cutoff || dir.fp.ctime_ns >= cutoff {
            self.any_racy_recheck = true;
        }
        let mut prev_files: HashMap<String, CachedFile> =
            prev_list.into_iter().map(|f| (f.file_name.clone(), f)).collect();
        let dir_idx = self.dirs.len();
        let mut kept = Vec::new();
        for file in read_dir_jsonl_files(&dir.path) {
            let cached = prev_files.remove(&file.file_name);
            if let Some(hit) = self.plan_file(dir_idx, file, cached, summary_cwd) {
                kept.push(hit);
            }
        }
        if !prev_files.is_empty() {
            self.dirty = true;
        }
        self.dirs.push(CachedDir {
            dir_name: dir.dir_name,
            fp: dir.fp,
            has_empty_negative: false,
            cwds: Vec::new(),
            files: DirFiles::Decoded(kept),
        });
    }

    fn visit_dir(
        &mut self,
        dir: LiveDir,
        prev_dir: Option<CachedDir>,
        query: &MetaQuery<'_>,
        backing: &[u8],
    ) {
        let Some(prev_dir) = prev_dir else {
            self.plan_new_dir(dir);
            return;
        };
        if !query.dir_is_hot(&dir.dir_name, &prev_dir, dir.fp, self.prev_saved_at, backing) {
            self.dirs.push(prev_dir);
            return;
        }
        let prev_fp = prev_dir.fp;
        match unpack_dir_files(prev_dir.files, backing) {
            Some(files) => self.visit_hot_dir(dir, prev_fp, files, query.summary_target()),
            None => self.plan_new_dir(dir),
        }
    }

    fn apply_scanned(&mut self, summary_cwd: Option<&str>) {
        let jobs = std::mem::take(&mut self.jobs);
        let results = run_parallel(jobs, |job, buf| execute_meta_job(job, summary_cwd, buf));
        for (dir_idx, changed, file) in results {
            self.dirty |= changed;
            if let DirFiles::Decoded(files) = &mut self.dirs[dir_idx].files {
                files.push(file);
            }
        }
        for dir in &mut self.dirs {
            dir.refresh_summary_flags();
        }
    }
}

fn build_scanned_file(
    file: &LiveFile,
    header: Option<CachedHeader>,
    summary: Option<CachedSummary>,
) -> CachedFile {
    CachedFile {
        file_name: file.file_name.clone(),
        fp: file.fp,
        modified_at_ms: file.modified_at_ms,
        header,
        summary,
    }
}

fn execute_meta_job(
    job: &MetaScanJob,
    summary_cwd: Option<&str>,
    buf: &mut Vec<u8>,
) -> (usize, bool, CachedFile) {
    if let Some(header) = &job.existing_header {
        let summary = CachedSummary::from(scan::scan_file_summary(&job.file.path, buf));
        return (
            job.dir_idx,
            true,
            build_scanned_file(&job.file, Some(header.clone()), Some(summary)),
        );
    }
    let entry = match scan::scan_header_and_optional_summary(
        &job.file.path,
        job.file.modified_at_ms,
        |meta| summary_cwd.is_some_and(|cwd| meta.cwd == cwd),
        buf,
    ) {
        Some((meta, sum)) => build_scanned_file(
            &job.file,
            Some(CachedHeader::from(meta)),
            sum.map(CachedSummary::from),
        ),
        None => build_scanned_file(&job.file, None, None),
    };
    let changed = job.previous_racy.as_ref().is_none_or(|prev| *prev != entry);
    (job.dir_idx, changed, entry)
}

struct PrevMeta {
    saved_at_ns: i128,
    had_prev: bool,
    dirs: HashMap<String, CachedDir>,
    backing: Vec<u8>,
}

fn load_prev_meta(meta_path: &Path, root_key: &str) -> PrevMeta {
    let prev = fs::read(meta_path)
        .ok()
        .and_then(|bytes| index_codec::decode_meta(bytes, root_key));
    let Some(meta) = prev else {
        return PrevMeta {
            saved_at_ns: i128::MIN,
            had_prev: false,
            dirs: HashMap::new(),
            backing: Vec::new(),
        };
    };
    PrevMeta {
        saved_at_ns: meta.saved_at_ns,
        had_prev: true,
        dirs: meta.dirs.into_iter().map(|d| (d.dir_name.clone(), d)).collect(),
        backing: meta.backing,
    }
}

fn refresh_meta_index(root: &Path, query: &MetaQuery<'_>) -> Option<(MetaIndex, CacheLayout)> {
    if !root.is_dir() {
        return None;
    }
    let root_key = canonical_root_key(root);
    let layout = CacheLayout::resolve(root, &root_key);
    let scan_started_ns = now_ns();
    let mut prev = load_prev_meta(&layout.meta_path(), &root_key);

    let mut plan = MetaRefresh {
        prev_saved_at: prev.saved_at_ns,
        dirty: !prev.had_prev,
        any_racy_recheck: false,
        dirs: Vec::new(),
        jobs: Vec::new(),
    };
    for dir in read_session_dirs(root) {
        let prev_dir = prev.dirs.remove(&dir.dir_name);
        plan.visit_dir(dir, prev_dir, query, &prev.backing);
    }
    if !prev.dirs.is_empty() {
        plan.dirty = true;
    }
    plan.apply_scanned(query.summary_target());
    if plan.any_racy_recheck && scan_started_ns > prev.saved_at_ns.saturating_add(RACY_WINDOW_NS) {
        plan.dirty = true;
    }

    let index = MetaIndex {
        saved_at_ns: if plan.dirty {
            scan_started_ns
        } else {
            prev.saved_at_ns
        },
        root_path: root_key,
        dirs: plan.dirs,
        backing: prev.backing,
    };
    if plan.dirty {
        persist_atomic(&layout.meta_path(), &index_codec::encode_meta(&index));
    }
    Some((index, layout))
}

fn compare_metadata(l: &Metadata, r: &Metadata) -> std::cmp::Ordering {
    r.modified_at
        .total_cmp(&l.modified_at)
        .then(r.created_at.cmp(&l.created_at))
        .then_with(|| jsrt::collate::locale_compare(&l.id, &r.id))
}

/// Indexed `catalog::list`: sessions under `root` for `cwd` (or all cwds when `None`), newest
/// first.
pub(crate) fn list_metadata(root: &Path, cwd: Option<&str>) -> Vec<Metadata> {
    let cwd = cwd.map(catalog::absolute);
    let query = MetaQuery::for_opt_cwd(cwd.as_deref(), false);
    let Some((index, _)) = refresh_meta_index(root, &query) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for dir in index.dirs {
        let dir_path = root.join(&dir.dir_name);
        for file in dir.into_decoded_files() {
            if let Some(header) = file.header
                && cwd.as_deref().is_none_or(|c| c == header.cwd)
            {
                let path = dir_path.join(&file.file_name);
                found.push(header.into_metadata(path, file.modified_at_ms));
            }
        }
    }
    sort_newest(&mut found);
    found
}

fn find_in_dir(
    dir_path: &Path,
    files: Vec<CachedFile>,
    id: &str,
    matched: &mut Option<Metadata>,
) -> Result<(), String> {
    for file in files {
        let Some(header) = file.header else {
            continue;
        };
        if header.id != id {
            continue;
        }
        if matched.is_some() {
            return Err(format!(
                "Session {id} is ambiguous: more than one session file has this id"
            ));
        }
        let path = dir_path.join(&file.file_name);
        *matched = Some(header.into_metadata(path, file.modified_at_ms));
    }
    Ok(())
}

/// Indexed `catalog::find`: locate a unique session by `id`, or return an ambiguity error.
pub(crate) fn find_metadata(root: &Path, id: &str) -> Result<Option<Metadata>, String> {
    let Some((index, _)) = refresh_meta_index(root, &MetaQuery::FindId(id)) else {
        return Ok(None);
    };
    let mut matched = None;
    for dir in index.dirs {
        let dir_path = root.join(&dir.dir_name);
        find_in_dir(&dir_path, dir.into_decoded_files(), id, &mut matched)?;
    }
    Ok(matched)
}

fn brief_from_file(dir_path: &Path, file: CachedFile, target: &str) -> Option<SessionBrief> {
    let header = file.header?;
    if header.cwd != target {
        return None;
    }
    let summary = file.summary.unwrap_or(CachedSummary {
        name: None,
        automatic_name: false,
        first_message: String::new(),
    });
    let path = dir_path.join(&file.file_name);
    Some(SessionBrief {
        metadata: header.into_metadata(path, file.modified_at_ms),
        name: summary.name,
        automatic_name: summary.automatic_name,
        first_message: summary.first_message,
    })
}

/// Indexed `names::list_briefs`: metadata + name + automatic_name + first_message for `cwd`.
pub(crate) fn list_briefs(root: &Path, cwd: &str) -> Vec<SessionBrief> {
    let target = catalog::absolute(cwd);
    let query = MetaQuery::for_opt_cwd(Some(&target), true);
    let Some((index, _)) = refresh_meta_index(root, &query) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for dir in index.dirs {
        let dir_path = root.join(&dir.dir_name);
        for file in dir.into_decoded_files() {
            if let Some(brief) = brief_from_file(&dir_path, file, &target) {
                found.push(brief);
            }
        }
    }
    found.sort_by(|l, r| compare_metadata(&l.metadata, &r.metadata));
    found
}
