use super::markdown::{doc_title_and_summary, extract_outline, extract_section};
use super::types::{
    DEFAULT_MAX_DOC_BYTES, DocError, DocOutline, DocReadResult, DocScope, DocSectionResult, DocSummary, PluginDocSource,
};
use crate::prompt_sources::discovery::{content_revision, file_stat_revision, sorted_dir_entries};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

pub const BUILTIN_DOC_IDS: &[&str] = &[
    "ultron:ultron-roam",
    "pi:prompt",
    "pi:docs",
    "pi:plugins",
    "pi:sessions",
    "pi:machines",
    "pi:recipe/prompt-assembly",
    "pi:recipe/docs-lookup",
    "pi:recipe/plugin-authoring",
];

struct BuiltinDoc {
    id: &'static str,
    scope: DocScope,
    content: &'static str,
}

const BUILTIN_DOCS: &[BuiltinDoc] = &[
    BuiltinDoc {
        id: "ultron:ultron-roam",
        scope: DocScope::BuiltinTopic,
        content: "# Ultron Roam Overview\n\nUltron Roam runs persistent sessions across local and remote machines with plugin capabilities.\n\n## Architecture\n\nServer facets coordinate state, auth, and routing while worker facets execute tools.\n\n## Docs Navigation\n\nStart with `docs_list`, inspect headings with `docs_outline`, and fetch focused sections with `docs_section`.\n",
    },
    BuiltinDoc {
        id: "pi:prompt",
        scope: DocScope::BuiltinTopic,
        content: "# Effective Prompt Assembly\n\nAssembles system instructions, workspace instructions, AGENTS.md ancestors, skills, and plugin guidance in deterministic golden order.\n\n## Golden Order\n\n1. System instruction\n2. Workspace instructions\n3. AGENTS.md chain (server global, machine global, root-to-leaf)\n4. Skills catalog and invoked skills\n5. Active plugin guidance\n\n## Caching and Disabling\n\nDisabled or unreadable sources are explicitly omitted and reported in diagnostics. File edits invalidate the cache immediately.\n",
    },
    BuiltinDoc {
        id: "pi:docs",
        scope: DocScope::BuiltinTopic,
        content: "# Docs Index\n\nServes built-in `pi:` topics, recipes, and installed plugin README and topic markdown files.\n\n## Operations\n\nSupports `list`, `read`, `outline`, and `section` lookup with strict path traversal prevention.\n\n## Freshness\n\nFile revision changes and newly activated plugins are reflected immediately on the next call.\n",
    },
    BuiltinDoc {
        id: "pi:plugins",
        scope: DocScope::BuiltinTopic,
        content: "# Plugins\n\nBuilt-in and installed plugins expose server and worker facets, guidance, and documentation.\n\n## Plugin Docs\n\nEach plugin may provide `README.md` (id `<plugin>`) and `docs/<topic>.md` (id `<plugin>:<topic>`).\n",
    },
    BuiltinDoc {
        id: "pi:sessions",
        scope: DocScope::BuiltinTopic,
        content: "# Sessions\n\nFirst-class sessions bind a conversation to a machine, folder, access policy, and turn harness.\n\n## Lifecycle\n\nCreate, resume, fork, archive, restore, and move sessions across folders.\n",
    },
    BuiltinDoc {
        id: "pi:machines",
        scope: DocScope::BuiltinTopic,
        content: "# Machines\n\nMachines provide safe filesystem, shell environment, and process execution scoped by work leases.\n\n## Remote Home\n\nRemote machines resolve their own `~/.config/pi` separately from the server host home.\n",
    },
    BuiltinDoc {
        id: "pi:recipe/prompt-assembly",
        scope: DocScope::BuiltinRecipe,
        content: "# Recipe: Prompt Assembly\n\nStep-by-step recipe for inspecting effective prompt origins and diagnosing skipped sources.\n\n## Steps\n\n1. Call `prompt_preview` with target machine and working folder.\n2. Inspect `segments[*].origin` for trust labels and revisions.\n3. Check `diagnostics` for disabled, overridden, or non-UTF8 files.\n",
    },
    BuiltinDoc {
        id: "pi:recipe/docs-lookup",
        scope: DocScope::BuiltinRecipe,
        content: "# Recipe: Docs Lookup\n\nHow to discover and read a specific section without loading entire documents.\n\n## Steps\n\n1. Call `docs_list` to find doc IDs.\n2. Call `docs_outline` on the target doc ID.\n3. Call `docs_section` with the heading title, slug, or key.\n",
    },
    BuiltinDoc {
        id: "pi:recipe/plugin-authoring",
        scope: DocScope::BuiltinRecipe,
        content: "# Recipe: Plugin Authoring\n\nHow to add documentation and guidance to a Roam plugin.\n\n## Layout\n\nPlace `README.md` at the plugin root and topic files under `docs/<topic>.md`.\n",
    },
];

#[derive(Clone)]
struct CachedDoc {
    revision: String,
    title: String,
    content: String,
    total_bytes: u64,
}

#[derive(Default)]
struct DocIndexState {
    plugins: BTreeMap<String, PluginDocSource>,
    cache: BTreeMap<String, CachedDoc>,
}

pub struct DocIndex {
    state: RwLock<DocIndexState>,
    max_doc_bytes: usize,
}

impl Default for DocIndex {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_DOC_BYTES)
    }
}

impl DocIndex {
    pub fn new(max_doc_bytes: usize) -> Self {
        Self {
            state: RwLock::new(DocIndexState::default()),
            max_doc_bytes: max_doc_bytes.max(1024),
        }
    }

    pub fn max_doc_bytes(&self) -> usize {
        self.max_doc_bytes
    }

    pub fn register_plugin(&self, source: PluginDocSource) {
        if let Ok(mut guard) = self.state.write() {
            let id = source.plugin_id.clone();
            guard.plugins.insert(id.clone(), source);
            evict_plugin_cache(&mut guard.cache, &id);
        }
    }

    pub fn set_plugin_active(&self, plugin_id: &str, active: bool) -> bool {
        if let Ok(mut guard) = self.state.write()
            && let Some(src) = guard.plugins.get_mut(plugin_id)
        {
            src.active = active;
            evict_plugin_cache(&mut guard.cache, plugin_id);
            return true;
        }
        false
    }

    pub fn unregister_plugin(&self, plugin_id: &str) -> bool {
        if let Ok(mut guard) = self.state.write() {
            let removed = guard.plugins.remove(plugin_id).is_some();
            if removed {
                evict_plugin_cache(&mut guard.cache, plugin_id);
            }
            return removed;
        }
        false
    }

    pub fn list(&self, prefix: Option<&str>, include_inactive: bool) -> Vec<DocSummary> {
        let mut summaries = Vec::new();
        for doc in BUILTIN_DOCS {
            if prefix.is_some_and(|p| !doc.id.starts_with(p)) {
                continue;
            }
            let (title, summary) = doc_title_and_summary(doc.content, doc.id);
            summaries.push(DocSummary {
                id: doc.id.to_owned(),
                scope: doc.scope,
                title,
                summary,
                plugin_id: None,
                active: true,
                bytes: doc.content.len() as u64,
                revision: content_revision(doc.content.as_bytes(), None),
                oversized: doc.content.len() > self.max_doc_bytes,
            });
        }
        let plugins = self.snapshot_plugins(include_inactive);
        for plugin in &plugins {
            if let Some(readme) = plugin_readme_summary(plugin, prefix, self.max_doc_bytes) {
                summaries.push(readme);
            }
            summaries.extend(plugin_topic_summaries(plugin, prefix, self.max_doc_bytes));
        }
        summaries
    }

    fn snapshot_plugins(&self, include_inactive: bool) -> Vec<PluginDocSource> {
        let Ok(guard) = self.state.read() else {
            return Vec::new();
        };
        guard
            .plugins
            .values()
            .filter(|p| include_inactive || p.active)
            .cloned()
            .collect()
    }

    pub fn read(&self, doc_id: &str, max_bytes_override: Option<usize>) -> Result<DocReadResult, DocError> {
        validate_doc_id(doc_id)?;
        let (doc, cache_hit) = self.load_doc_cached(doc_id)?;
        let cap = max_bytes_override.unwrap_or(self.max_doc_bytes);
        let (content, truncated) = cap_utf8(&doc.content, cap);
        Ok(DocReadResult {
            id: doc_id.to_owned(),
            title: doc.title,
            revision: doc.revision,
            bytes: content.len(),
            content,
            total_bytes: doc.total_bytes,
            truncated,
            cache_hit,
        })
    }

    pub fn outline(&self, doc_id: &str) -> Result<DocOutline, DocError> {
        validate_doc_id(doc_id)?;
        let (doc, _) = self.load_doc_cached(doc_id)?;
        Ok(DocOutline {
            id: doc_id.to_owned(),
            title: doc.title,
            revision: doc.revision,
            headings: extract_outline(&doc.content),
            total_bytes: doc.total_bytes,
        })
    }

    pub fn section(&self, doc_id: &str, section_query: &str) -> Result<DocSectionResult, DocError> {
        validate_doc_id(doc_id)?;
        let (doc, _) = self.load_doc_cached(doc_id)?;
        let (heading, content) = extract_section(doc_id, &doc.content, section_query)?;
        Ok(DocSectionResult {
            id: doc_id.to_owned(),
            heading,
            revision: doc.revision,
            content,
            truncated: false,
        })
    }

    fn load_doc_cached(&self, doc_id: &str) -> Result<(CachedDoc, bool), DocError> {
        if let Some(builtin) = BUILTIN_DOCS.iter().find(|d| d.id == doc_id) {
            let (title, _) = doc_title_and_summary(builtin.content, builtin.id);
            return Ok((
                CachedDoc {
                    revision: content_revision(builtin.content.as_bytes(), None),
                    title,
                    content: builtin.content.to_owned(),
                    total_bytes: builtin.content.len() as u64,
                },
                true,
            ));
        }

        let (path, fallback_title) = self.resolve_plugin_doc_path(doc_id)?;
        let stat_rev = file_stat_revision(&path).ok_or_else(|| DocError::NotFound { id: doc_id.to_owned() })?;

        if let Ok(guard) = self.state.read()
            && let Some(cached) = guard.cache.get(doc_id)
            && cached.revision.starts_with(&stat_rev)
        {
            return Ok((cached.clone(), true));
        }

        let loaded = read_doc_file(doc_id, &path, self.max_doc_bytes, &fallback_title, &stat_rev)?;
        if let Ok(mut guard) = self.state.write() {
            guard.cache.insert(doc_id.to_owned(), loaded.clone());
        }
        Ok((loaded, false))
    }

    fn resolve_plugin_doc_path(&self, doc_id: &str) -> Result<(PathBuf, String), DocError> {
        let (plugin_id, topic_opt) = match doc_id.split_once(':') {
            Some((p, t)) => (p, Some(t)),
            None => (doc_id, None),
        };
        let plugin = self
            .state
            .read()
            .ok()
            .and_then(|g| g.plugins.get(plugin_id).cloned())
            .filter(|p| p.active)
            .ok_or_else(|| DocError::NotFound { id: doc_id.to_owned() })?;

        let (base_dir, candidate, fallback_title) = match topic_opt {
            None => (plugin.root_dir.clone(), plugin.root_dir.join("README.md"), plugin.title),
            Some(topic) => {
                validate_topic_segment(doc_id, topic)?;
                let docs_dir = plugin.root_dir.join("docs");
                let file = docs_dir.join(format!("{topic}.md"));
                (docs_dir, file, topic.to_owned())
            }
        };

        ensure_contained_within(doc_id, &base_dir, &candidate)?;
        Ok((candidate, fallback_title))
    }
}

fn evict_plugin_cache(cache: &mut BTreeMap<String, CachedDoc>, plugin_id: &str) {
    let prefix = format!("{plugin_id}:");
    cache.retain(|k, _| k != plugin_id && !k.starts_with(&prefix));
}

fn cap_utf8(text: &str, cap: usize) -> (String, bool) {
    if text.len() <= cap {
        return (text.to_owned(), false);
    }
    let mut cut = cap;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    (text[..cut].to_owned(), true)
}

fn invalid_topic(doc_id: &str, reason: &str) -> DocError {
    DocError::InvalidTopicPath {
        topic: doc_id.to_owned(),
        reason: reason.to_owned(),
    }
}

/// Rejects traversal attempts, absolute paths, NUL bytes, backslashes, and encoded dots.
pub fn validate_doc_id(doc_id: &str) -> Result<(), DocError> {
    let lower = doc_id.to_ascii_lowercase();
    let has_forbidden = doc_id.is_empty()
        || doc_id.starts_with(['/', '.'])
        || doc_id.contains(['\0', '\\'])
        || doc_id.contains("..")
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c");
    if has_forbidden {
        return Err(invalid_topic(doc_id, "forbidden or traversal sequence rejected"));
    }
    if let Some(rest) = doc_id.strip_prefix("pi:") {
        if rest.is_empty() || rest.starts_with('/') || rest.ends_with('/') {
            return Err(invalid_topic(doc_id, "invalid built-in pi: topic"));
        }
        return Ok(());
    }
    match doc_id.split_once(':') {
        Some((plugin_id, topic)) => {
            if plugin_id.is_empty() || plugin_id.contains('/') {
                return Err(invalid_topic(doc_id, "invalid plugin id in doc id"));
            }
            validate_topic_segment(doc_id, topic)
        }
        None if doc_id.contains('/') => Err(invalid_topic(doc_id, "unexpected path separator in plugin doc id")),
        None => Ok(()),
    }
}

fn validate_topic_segment(doc_id: &str, topic: &str) -> Result<(), DocError> {
    let valid = !topic.is_empty()
        && !topic.contains('/')
        && !topic.starts_with('.')
        && topic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        return Err(invalid_topic(doc_id, "topic must be a single safe filename segment"));
    }
    Ok(())
}

fn ensure_contained_within(doc_id: &str, base_dir: &Path, candidate: &Path) -> Result<(), DocError> {
    let Ok(canon_base) = fs::canonicalize(base_dir) else {
        return Err(DocError::NotFound { id: doc_id.to_owned() });
    };
    let Ok(canon_target) = fs::canonicalize(candidate) else {
        return Err(DocError::NotFound { id: doc_id.to_owned() });
    };
    if !canon_target.starts_with(&canon_base) {
        return Err(invalid_topic(doc_id, "symlink or path escapes plugin docs root"));
    }
    Ok(())
}

fn read_doc_file(
    doc_id: &str,
    path: &Path,
    max_bytes: usize,
    fallback_title: &str,
    stat_rev: &str,
) -> Result<CachedDoc, DocError> {
    let meta = fs::metadata(path).map_err(|e| DocError::Unreadable {
        id: doc_id.to_owned(),
        detail: e.to_string(),
    })?;
    if !meta.is_file() {
        return Err(DocError::NotFound { id: doc_id.to_owned() });
    }
    let total_bytes = meta.len();
    if total_bytes as usize > max_bytes {
        return Err(DocError::ExcessiveSize {
            id: doc_id.to_owned(),
            bytes: total_bytes,
            max_bytes,
        });
    }
    let mut buf = Vec::with_capacity(total_bytes as usize);
    fs::File::open(path)
        .and_then(|mut f| f.read_to_end(&mut buf))
        .map_err(|e| DocError::Unreadable {
            id: doc_id.to_owned(),
            detail: e.to_string(),
        })?;
    let content = String::from_utf8(buf).map_err(|_| DocError::NonUtf8 { id: doc_id.to_owned() })?;
    let (title, _) = doc_title_and_summary(&content, fallback_title);
    Ok(CachedDoc {
        revision: content_revision(content.as_bytes(), Some(stat_rev)),
        title,
        content,
        total_bytes,
    })
}

fn plugin_readme_summary(plugin: &PluginDocSource, prefix: Option<&str>, max_doc_bytes: usize) -> Option<DocSummary> {
    if prefix.is_some_and(|p| !plugin.plugin_id.starts_with(p)) {
        return None;
    }
    let readme = plugin.root_dir.join("README.md");
    ensure_contained_within(&plugin.plugin_id, &plugin.root_dir, &readme).ok()?;
    let meta = fs::metadata(&readme).ok().filter(fs::Metadata::is_file)?;
    Some(DocSummary {
        id: plugin.plugin_id.clone(),
        scope: DocScope::PluginReadme,
        title: plugin.title.clone(),
        summary: plugin.description.clone(),
        plugin_id: Some(plugin.plugin_id.clone()),
        active: plugin.active,
        bytes: meta.len(),
        revision: file_stat_revision(&readme).unwrap_or_default(),
        oversized: meta.len() as usize > max_doc_bytes,
    })
}

fn plugin_topic_summaries(plugin: &PluginDocSource, prefix: Option<&str>, max_doc_bytes: usize) -> Vec<DocSummary> {
    let docs_dir = plugin.root_dir.join("docs");
    let mut out = Vec::new();
    for path in sorted_dir_entries(&docs_dir) {
        if let Some(summary) = single_topic_summary(plugin, &docs_dir, &path, prefix, max_doc_bytes) {
            out.push(summary);
        }
    }
    out
}

fn single_topic_summary(
    plugin: &PluginDocSource,
    docs_dir: &Path,
    path: &Path,
    prefix: Option<&str>,
    max_doc_bytes: usize,
) -> Option<DocSummary> {
    let is_md = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if !is_md {
        return None;
    }
    let stem = path.file_stem().and_then(|s| s.to_str())?;
    let doc_id = format!("{}:{stem}", plugin.plugin_id);
    if prefix.is_some_and(|p| !doc_id.starts_with(p)) {
        return None;
    }
    ensure_contained_within(&doc_id, docs_dir, path).ok()?;
    let meta = fs::metadata(path).ok()?;
    let (title, summary) = fs::read_to_string(path).map_or_else(
        |_| (stem.to_owned(), String::new()),
        |txt| doc_title_and_summary(&txt, stem),
    );
    Some(DocSummary {
        id: doc_id,
        scope: DocScope::PluginTopic,
        title,
        summary,
        plugin_id: Some(plugin.plugin_id.clone()),
        active: plugin.active,
        bytes: meta.len(),
        revision: file_stat_revision(path).unwrap_or_default(),
        oversized: meta.len() as usize > max_doc_bytes,
    })
}
