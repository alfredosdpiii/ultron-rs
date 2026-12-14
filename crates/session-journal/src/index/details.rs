//! Tier 2 per-directory `DetailsIndex` sidecar for full `SessionListing` queries (`all_messages_text`, `message_count`).

use super::layout::{CacheLayout, RACY_WINDOW_NS, is_racy, now_ns, run_parallel};
use super::{
    CachedDetailsEntry, CachedDir, CachedFile, CachedHeader, DetailsIndex, DirFiles, FileFingerprint, MetaQuery,
    compare_metadata, refresh_meta_index,
};
use crate::catalog;
use crate::index_codec::{self, persist_atomic};
use crate::names::{SessionDetails, SessionListing};
use crate::repo::Metadata;
use crate::scan;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

struct DetailsJob {
    dir_idx: usize,
    file_name: String,
    fp: FileFingerprint,
    metadata: Metadata,
}

enum PlannedDetails {
    Hit(SessionListing),
    Miss(DetailsJob),
}

struct ScannedDetails {
    dir_idx: usize,
    file_name: String,
    fp: FileFingerprint,
    metadata: Metadata,
    details: SessionDetails,
}

struct DirDetailsState {
    dir_name: String,
    details_path: PathBuf,
    prev_saved_at: i128,
    dirty: bool,
    any_racy_recheck: bool,
    entries: HashMap<String, CachedDetailsEntry>,
}

fn filter_live_entries(
    raw: Vec<CachedDetailsEntry>,
    files: &[CachedFile],
) -> (HashMap<String, CachedDetailsEntry>, bool) {
    let live: HashSet<&str> = files.iter().map(|f| f.file_name.as_str()).collect();
    let raw_len = raw.len();
    let kept: HashMap<String, CachedDetailsEntry> = raw
        .into_iter()
        .filter(|e| live.contains(e.file_name.as_str()))
        .map(|e| (e.file_name.clone(), e))
        .collect();
    let pruned = kept.len() != raw_len;
    (kept, pruned)
}

impl DirDetailsState {
    fn load(layout: &CacheLayout, dir_name: &str, files: &[CachedFile]) -> Self {
        let details_path = layout.details_path(dir_name);
        let decoded = fs::read(&details_path)
            .ok()
            .and_then(|bytes| index_codec::decode_details(&bytes, dir_name));
        let (prev_saved_at, dirty, entries) = match decoded {
            None => (i128::MIN, true, HashMap::new()),
            Some(prev) => {
                let (entries, pruned) = filter_live_entries(prev.entries, files);
                (prev.saved_at_ns, pruned, entries)
            }
        };
        Self {
            dir_name: dir_name.to_string(),
            details_path,
            prev_saved_at,
            dirty,
            any_racy_recheck: false,
            entries,
        }
    }

    fn plan_file(
        &mut self,
        dir_idx: usize,
        dir_path: &Path,
        file: &CachedFile,
        header: &CachedHeader,
    ) -> PlannedDetails {
        let metadata = header
            .clone()
            .into_metadata(dir_path.join(&file.file_name), file.modified_at_ms);
        if let Some(cached) = self.entries.get(&file.file_name) {
            if cached.fp == file.fp && !is_racy(file.fp.mtime_ns, self.prev_saved_at) {
                return PlannedDetails::Hit(SessionListing {
                    metadata,
                    name: cached.name.clone(),
                    automatic_name: cached.automatic_name,
                    first_message: cached.first_message.clone(),
                    all_messages_text: cached.all_messages_text.clone(),
                    message_count: cached.message_count,
                });
            }
            if cached.fp == file.fp {
                self.any_racy_recheck = true;
            } else {
                self.dirty = true;
            }
        } else {
            self.dirty = true;
        }
        PlannedDetails::Miss(DetailsJob {
            dir_idx,
            file_name: file.file_name.clone(),
            fp: file.fp,
            metadata,
        })
    }

    fn record_scanned(&mut self, item: ScannedDetails) -> SessionListing {
        let entry = CachedDetailsEntry {
            file_name: item.file_name.clone(),
            fp: item.fp,
            name: item.details.name.clone(),
            automatic_name: item.details.automatic_name,
            first_message: item.details.first_message.clone(),
            message_count: item.details.message_count,
            all_messages_text: item.details.all_messages_text.clone(),
        };
        if self.entries.get(&item.file_name) != Some(&entry) {
            self.dirty = true;
        }
        self.entries.insert(item.file_name, entry);
        SessionListing {
            metadata: item.metadata,
            name: item.details.name,
            automatic_name: item.details.automatic_name,
            first_message: item.details.first_message,
            all_messages_text: item.details.all_messages_text,
            message_count: item.details.message_count,
        }
    }

    fn persist_if_dirty(mut self, scan_started_ns: i128) {
        if self.any_racy_recheck && scan_started_ns > self.prev_saved_at.saturating_add(RACY_WINDOW_NS) {
            self.dirty = true;
        }
        if !self.dirty {
            return;
        }
        let index = DetailsIndex {
            saved_at_ns: scan_started_ns,
            dir_name: self.dir_name,
            entries: self.entries.into_values().collect(),
        };
        persist_atomic(&self.details_path, &index_codec::encode_details(&index));
    }
}

#[derive(Default)]
struct DetailsBatch {
    states: Vec<DirDetailsState>,
    jobs: Vec<DetailsJob>,
    listings: Vec<SessionListing>,
}

impl DetailsBatch {
    fn add_dir(&mut self, root: &Path, layout: &CacheLayout, dir: &CachedDir, cwd: Option<&str>) {
        let DirFiles::Decoded(files) = &dir.files else {
            return;
        };
        let matching: Vec<(&CachedFile, &CachedHeader)> = files
            .iter()
            .filter_map(|f| {
                let h = f.header.as_ref()?;
                cwd.is_none_or(|c| c == h.cwd).then_some((f, h))
            })
            .collect();
        if matching.is_empty() {
            return;
        }
        let mut state = DirDetailsState::load(layout, &dir.dir_name, files);
        let dir_idx = self.states.len();
        let dir_path = root.join(&dir.dir_name);
        for (file, header) in matching {
            match state.plan_file(dir_idx, &dir_path, file, header) {
                PlannedDetails::Hit(hit) => self.listings.push(hit),
                PlannedDetails::Miss(job) => self.jobs.push(job),
            }
        }
        self.states.push(state);
    }
}

/// Indexed `names::list_sessions` / `names::list_all_sessions`: full `SessionListing` via Tier 2 sidecars.
pub(crate) fn list_details(root: &Path, cwd: Option<&str>) -> Vec<SessionListing> {
    let cwd = cwd.map(catalog::absolute);
    let query = MetaQuery::for_opt_cwd(cwd.as_deref(), false);
    let Some((index, layout)) = refresh_meta_index(root, &query) else {
        return Vec::new();
    };
    let scan_started_ns = now_ns();
    let mut batch = DetailsBatch::default();
    for dir in &index.dirs {
        batch.add_dir(root, &layout, dir, cwd.as_deref());
    }
    let scanned = run_parallel(batch.jobs, |job, buf| ScannedDetails {
        dir_idx: job.dir_idx,
        file_name: job.file_name.clone(),
        fp: job.fp,
        metadata: job.metadata.clone(),
        details: scan::scan_file_details(&job.metadata.path, buf),
    });
    for item in scanned {
        let dir_idx = item.dir_idx;
        batch.listings.push(batch.states[dir_idx].record_scanned(item));
    }
    for state in batch.states {
        state.persist_if_dirty(scan_started_ns);
    }
    batch
        .listings
        .sort_by(|l, r| compare_metadata(&l.metadata, &r.metadata));
    batch.listings
}
