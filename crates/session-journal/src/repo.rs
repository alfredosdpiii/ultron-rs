//! `jsonl/repo.ts`: the file-backed session repository over the layout of [`crate::catalog`].

use crate::catalog::{
    absolute, directory_files, metadata_from_header, read_metadata, session_directories,
    session_directory_name, session_file_name,
};
use crate::codec::{self, JSONL_FORMAT_VERSION, JSONL_STORAGE_VERSION, ParsedHeader};
use crate::fork::{ForkInput, ForkOptions, run_fork};
use crate::legacy_v3::LegacyV3Source;
use crate::session::Session;
use crate::storage::JsonlStorage;
use crate::{SharedClock, io, lock_clock};
use std::path::{Path, PathBuf};
use ultron_json::JsonMap as Map;

/// `JsonlSessionMetadata`.
#[derive(Clone, Debug, PartialEq)]
pub struct Metadata {
    pub id: String,
    pub created_at: i64,
    pub storage_version: i64,
    pub cwd: String,
    pub path: PathBuf,
    /// File modification time, milliseconds since the epoch.
    pub modified_at: f64,
    pub parent_session_id: Option<String>,
    pub legacy_parent_session_path: Option<String>,
}

/// `JsonlSessionRepo`.
pub struct SessionRepo {
    root: String,
    clock: SharedClock,
}

impl SessionRepo {
    pub fn new(root: &Path, clock: SharedClock) -> Self {
        SessionRepo {
            root: absolute(&root.display().to_string()),
            clock,
        }
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    fn directory(&self, cwd: &str) -> PathBuf {
        Path::new(&self.root).join(session_directory_name(cwd))
    }

    /// `resolveNewSessionPath`: refuses an id that already has a file in the cwd's directory.
    fn new_session_path(&self, cwd: &str, created_at: i64, id: &str) -> Result<PathBuf, String> {
        let directory = self.directory(cwd);
        let suffix = format!("_{}.jsonl", jsrt::uri::encode_component(id));
        if let Ok(entries) = std::fs::read_dir(&directory) {
            let exists = entries.flatten().any(|entry| {
                !entry.file_type().is_ok_and(|t| t.is_dir())
                    && entry.file_name().to_string_lossy().ends_with(&suffix)
            });
            if exists {
                return Err(format!("Session already exists: {id}"));
            }
        }
        std::fs::create_dir_all(&directory).map_err(|e| {
            format!("Failed to create sessions directory {}: {e}", directory.display())
        })?;
        Ok(directory.join(session_file_name(created_at, id)))
    }

    /// `create`: an empty session (header only) for `cwd`.
    pub fn create(
        &self,
        cwd: &str,
        id: Option<&str>,
        parent_session_id: Option<&str>,
    ) -> Result<Session, String> {
        let (created_at, id) = {
            let mut clock = lock_clock(&self.clock);
            let created_at = clock.now();
            let id = id.map_or_else(|| clock.uuidv7(created_at), str::to_string);
            (created_at, id)
        };
        let cwd = absolute(cwd);
        let path = self.new_session_path(&cwd, created_at, &id)?;
        let mut header = Map::new();
        header.insert("v".into(), JSONL_FORMAT_VERSION.into());
        header.insert("kind".into(), "header".into());
        header.insert("id".into(), id.into());
        header.insert("storageVersion".into(), JSONL_STORAGE_VERSION.into());
        header.insert("createdAt".into(), created_at.into());
        header.insert("cwd".into(), cwd.into());
        if let Some(parent) = parent_session_id {
            header.insert("parentSessionId".into(), parent.into());
        }
        let storage =
            JsonlStorage::create(&path, header.clone(), &[], &mut *lock_clock(&self.clock))?;
        let metadata = metadata_from_header(&header, &path, io::mtime_ms(&path).unwrap_or(0.0));
        Ok(Session::new(metadata, storage, self.clock.clone()))
    }

    /// `open`: the header must match the metadata's id and cwd.
    pub fn open(&self, metadata: &Metadata) -> Result<Session, String> {
        if !metadata.path.exists() {
            return Err(format!("Session file does not exist: {}", metadata.path.display()));
        }
        let storage = JsonlStorage::open(&metadata.path, &mut *lock_clock(&self.clock))?;
        if codec::header_str(storage.header(), "id") != Some(metadata.id.as_str())
            || codec::header_str(storage.header(), "cwd") != Some(metadata.cwd.as_str())
        {
            return Err(format!("Session identity does not match header: {}", metadata.id));
        }
        Ok(Session::new(metadata.clone(), storage, self.clock.clone()))
    }

    /// `list`: sessions of `cwd` (every cwd when `None`), newest `createdAt` first.
    pub fn list(&self, cwd: Option<&str>) -> Vec<Metadata> {
        let cwd = cwd.map(absolute);
        let directories = match &cwd {
            Some(cwd) => vec![self.directory(cwd)],
            None => session_directories(Path::new(&self.root)),
        };
        let mut found: Vec<Metadata> = directories
            .iter()
            .flat_map(|directory| directory_files(directory))
            .filter_map(|path| read_metadata(&path))
            .filter(|metadata| cwd.as_ref().is_none_or(|c| *c == metadata.cwd))
            .collect();
        found.sort_by(|l, r| {
            r.created_at
                .cmp(&l.created_at)
                .then_with(|| l.id.cmp(&r.id))
                .then_with(|| l.cwd.cmp(&r.cwd))
        });
        found
    }

    pub fn delete(&self, metadata: &Metadata) -> Result<(), String> {
        if !metadata.path.exists() {
            return Err(format!("Session file does not exist: {}", metadata.path.display()));
        }
        std::fs::remove_file(&metadata.path)
            .map_err(|e| format!("Failed to delete session {}: {e}", metadata.path.display()))
    }

    /// `fork` of a closed session (an open one is forked through [`Session::fork_into`]).
    pub fn fork(
        &self,
        source: &Metadata,
        options: &ForkOptions,
        id: Option<&str>,
    ) -> Result<Session, String> {
        let first = io::first_line(&source.path)
            .ok()
            .and_then(|(line, terminated)| terminated.then_some(line));
        let legacy = matches!(
            first.as_deref().map(codec::parse_header),
            Some(Ok(ParsedHeader::V3(_)))
        );
        let legacy_source = if legacy {
            let source_v3 = LegacyV3Source::read(&source.path, &mut *lock_clock(&self.clock))?;
            if codec::header_str(&source_v3.header, "id") != Some(source.id.as_str())
                || codec::header_str(&source_v3.header, "cwd") != Some(source.cwd.as_str())
            {
                return Err(format!("Session identity does not match header: {}", source.id));
            }
            Some(source_v3)
        } else {
            None
        };
        let input = match &legacy_source {
            Some(v3) => ForkInput::LegacyV3(v3),
            None => ForkInput::V4 {
                path: &source.path,
                id: &source.id,
                cwd: &source.cwd,
                next_seq: None,
            },
        };
        self.fork_from(&input, &source.id, &source.cwd, options, id)
    }

    pub(crate) fn fork_from(
        &self,
        input: &ForkInput<'_>,
        source_id: &str,
        cwd: &str,
        options: &ForkOptions,
        id: Option<&str>,
    ) -> Result<Session, String> {
        let (created_at, id) = {
            let mut clock = lock_clock(&self.clock);
            let created_at = clock.now();
            let id = id.map_or_else(|| clock.uuidv7(created_at), str::to_string);
            (created_at, id)
        };
        let path = self.new_session_path(cwd, created_at, &id)?;
        let mut header = Map::new();
        header.insert("v".into(), JSONL_FORMAT_VERSION.into());
        header.insert("kind".into(), "header".into());
        header.insert("id".into(), id.into());
        header.insert("storageVersion".into(), JSONL_STORAGE_VERSION.into());
        header.insert("createdAt".into(), created_at.into());
        header.insert("cwd".into(), cwd.into());
        header.insert("parentSessionId".into(), source_id.into());
        if let Err(e) = run_fork(input, &path, header.clone(), options) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        let storage = JsonlStorage::open(&path, &mut *lock_clock(&self.clock))?;
        let metadata = metadata_from_header(&header, &path, io::mtime_ms(&path).unwrap_or(0.0));
        Ok(Session::new(metadata, storage, self.clock.clone()))
    }
}
