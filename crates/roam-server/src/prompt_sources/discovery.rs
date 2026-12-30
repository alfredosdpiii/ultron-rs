use super::frontmatter::parse_frontmatter;
use super::types::{MachineTarget, PromptDiagnostic, PromptSourceKind, PromptSwitches, SkippedReason, TrustLabel};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const AGENTS_FILENAMES: &[&str] = &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];
pub const SKILL_FILENAME: &str = "SKILL.md";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedTextFile {
    pub path: PathBuf,
    pub content: String,
    pub revision: String,
    pub bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadSourceError {
    Unreadable(String),
    NonUtf8,
    ExcessiveSize { bytes: u64, max_bytes: usize },
}

pub fn file_stat_revision(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(format!("m{modified_ns}:b{}", meta.len()))
}

pub fn content_revision(bytes: &[u8], stat_rev: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let hex_short = hex_prefix(&hasher.finalize(), 8);
    match stat_rev {
        Some(s) => format!("{s}:h{hex_short}"),
        None => format!("h{hex_short}"),
    }
}

pub fn hex_prefix(bytes: &[u8], take: usize) -> String {
    let mut out = String::with_capacity(take * 2);
    for b in bytes.iter().take(take) {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn read_utf8_source(path: &Path, max_bytes: usize) -> Result<LoadedTextFile, ReadSourceError> {
    let meta = fs::metadata(path).map_err(|e| ReadSourceError::Unreadable(e.to_string()))?;
    if !meta.is_file() {
        return Err(ReadSourceError::Unreadable("path is not a regular file".to_owned()));
    }
    if meta.len() as usize > max_bytes {
        return Err(ReadSourceError::ExcessiveSize {
            bytes: meta.len(),
            max_bytes,
        });
    }
    let mut file = fs::File::open(path).map_err(|e| ReadSourceError::Unreadable(e.to_string()))?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| ReadSourceError::Unreadable(e.to_string()))?;
    if buf.len() > max_bytes {
        return Err(ReadSourceError::ExcessiveSize {
            bytes: buf.len() as u64,
            max_bytes,
        });
    }
    let content = String::from_utf8(buf).map_err(|_| ReadSourceError::NonUtf8)?;
    let stat_rev = file_stat_revision(path);
    let revision = content_revision(content.as_bytes(), stat_rev.as_deref());
    let bytes = content.len();
    Ok(LoadedTextFile {
        path: path.to_path_buf(),
        content,
        revision,
        bytes,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredAgentsFile {
    pub path: PathBuf,
    pub trust: TrustLabel,
    pub content: String,
    pub revision: String,
    pub bytes: usize,
}

pub fn ancestor_dirs_root_to_leaf(working_dir: &Path, stop_root: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut cur = Some(working_dir);
    while let Some(dir) = cur {
        dirs.push(dir.to_path_buf());
        if stop_root.is_some_and(|root| dir == root) {
            break;
        }
        cur = dir.parent();
    }
    dirs.reverse();
    dirs
}

pub fn project_trust_for(target: &MachineTarget) -> TrustLabel {
    if target.project_trusted {
        TrustLabel::ProjectTrusted
    } else {
        TrustLabel::ProjectUntrusted
    }
}

pub fn home_trust_for(target: &MachineTarget) -> TrustLabel {
    if target.is_remote {
        TrustLabel::MachineGlobal
    } else {
        TrustLabel::GlobalUser
    }
}

pub fn sorted_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    entries
}

struct ScanRoot {
    dir: PathBuf,
    trust: TrustLabel,
    enabled: bool,
}

struct DiscoveryCtx<'a> {
    switches: &'a PromptSwitches,
    max_file_bytes: usize,
    diagnostics: Vec<PromptDiagnostic>,
}

impl<'a> DiscoveryCtx<'a> {
    fn new(switches: &'a PromptSwitches, max_file_bytes: usize) -> Self {
        Self {
            switches,
            max_file_bytes,
            diagnostics: Vec::new(),
        }
    }

    fn diag(
        &mut self,
        kind: PromptSourceKind,
        source_id: &str,
        path: Option<&str>,
        reason: SkippedReason,
        detail: String,
    ) {
        push_diag(&mut self.diagnostics, kind, source_id, path, reason, detail);
    }

    fn read_err(&mut self, kind: PromptSourceKind, path_str: &str, err: ReadSourceError) {
        push_read_error_diag(kind, path_str, err, &mut self.diagnostics);
    }
}

pub fn discover_agents_files(
    target: &MachineTarget,
    switches: &PromptSwitches,
    max_file_bytes: usize,
) -> (Vec<DiscoveredAgentsFile>, Vec<PromptDiagnostic>) {
    let mut ctx = DiscoveryCtx::new(switches, max_file_bytes);
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for root in agents_scan_roots(target, switches) {
        scan_agents_dir(&root, &mut ctx, &mut seen, &mut out);
    }
    (out, ctx.diagnostics)
}

fn agents_scan_roots(target: &MachineTarget, switches: &PromptSwitches) -> Vec<ScanRoot> {
    let server_pi = target.server_home.join(".config/pi");
    let machine_pi = target.machine_home.join(".config/pi");
    let mut roots = vec![ScanRoot {
        dir: server_pi.clone(),
        trust: TrustLabel::GlobalUser,
        enabled: switches.agents_server_home_enabled,
    }];
    if machine_pi != server_pi || target.is_remote {
        roots.push(ScanRoot {
            dir: machine_pi,
            trust: TrustLabel::MachineGlobal,
            enabled: switches.agents_machine_home_enabled,
        });
    }
    roots.extend(
        ancestor_dirs_root_to_leaf(&target.working_dir, target.git_root.as_deref())
            .into_iter()
            .map(|dir| ScanRoot {
                dir,
                trust: project_trust_for(target),
                enabled: switches.agents_project_ancestors_enabled,
            }),
    );
    roots
}

fn scan_agents_dir(
    root: &ScanRoot,
    ctx: &mut DiscoveryCtx<'_>,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<DiscoveredAgentsFile>,
) {
    let mut matched = false;
    for filename in AGENTS_FILENAMES {
        let candidate = root.dir.join(filename);
        if !candidate.exists() || !seen.insert(candidate.clone()) {
            continue;
        }
        let path_str = candidate.to_string_lossy().into_owned();
        if matched {
            ctx.diag(
                PromptSourceKind::AgentsFile,
                &path_str,
                Some(&path_str),
                SkippedReason::Overridden,
                format!(
                    "overridden by higher-precedence instructions file in {}",
                    root.dir.display()
                ),
            );
            continue;
        }
        matched = true;
        if !root.enabled || ctx.switches.disabled_sources.contains(&path_str) {
            ctx.diag(
                PromptSourceKind::AgentsFile,
                &path_str,
                Some(&path_str),
                SkippedReason::Disabled,
                "agents file disabled by prompt switches".to_owned(),
            );
            continue;
        }
        match read_utf8_source(&candidate, ctx.max_file_bytes) {
            Ok(loaded) => out.push(DiscoveredAgentsFile {
                path: loaded.path,
                trust: root.trust,
                content: loaded.content,
                revision: loaded.revision,
                bytes: loaded.bytes,
            }),
            Err(err) => ctx.read_err(PromptSourceKind::AgentsFile, &path_str, err),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSkill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub trust: TrustLabel,
    pub disable_model_invocation: bool,
    pub body: String,
    pub revision: String,
    pub bytes: usize,
}

pub fn skill_search_roots(target: &MachineTarget, switches: &PromptSwitches) -> Vec<(PathBuf, TrustLabel, bool)> {
    let proj_trust = project_trust_for(target);
    let mut roots = vec![(
        target.working_dir.join(".pi").join("skills"),
        proj_trust,
        switches.skills_project_enabled,
    )];
    let mut cur = Some(target.working_dir.as_path());
    while let Some(dir) = cur {
        roots.push((
            dir.join(".agents").join("skills"),
            proj_trust,
            switches.skills_project_enabled,
        ));
        if target.git_root.as_deref().is_some_and(|root| dir == root) {
            break;
        }
        cur = dir.parent();
    }
    let home_trust = home_trust_for(target);
    roots.push((
        target.machine_home.join(".config").join("pi").join("skills"),
        home_trust,
        switches.skills_home_enabled,
    ));
    roots.push((
        target.machine_home.join(".agents").join("skills"),
        home_trust,
        switches.skills_home_enabled,
    ));
    roots
}

pub fn discover_skills(
    target: &MachineTarget,
    switches: &PromptSwitches,
    max_file_bytes: usize,
) -> (Vec<DiscoveredSkill>, Vec<PromptDiagnostic>) {
    let mut ctx = DiscoveryCtx::new(switches, max_file_bytes);
    let mut chosen: BTreeMap<String, DiscoveredSkill> = BTreeMap::new();
    for (dir, trust, enabled) in skill_search_roots(target, switches) {
        let root = ScanRoot { dir, trust, enabled };
        for entry_dir in sorted_dir_entries(&root.dir) {
            load_skill_entry(&entry_dir, &root, &mut ctx, &mut chosen);
        }
    }
    (chosen.into_values().collect(), ctx.diagnostics)
}

fn load_skill_entry(
    entry_dir: &Path,
    root: &ScanRoot,
    ctx: &mut DiscoveryCtx<'_>,
    chosen: &mut BTreeMap<String, DiscoveredSkill>,
) {
    let skill_file = entry_dir.join("SKILL.md");
    if !skill_file.exists() {
        return;
    }
    let path_str = skill_file.to_string_lossy().into_owned();
    let folder = entry_dir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned();
    if !root.enabled || ctx.switches.disabled_sources.contains(&path_str) {
        ctx.diag(
            PromptSourceKind::SkillCatalog,
            &folder,
            Some(&path_str),
            SkippedReason::Disabled,
            "skill disabled by prompt switches".to_owned(),
        );
        return;
    }
    let loaded = match read_utf8_source(&skill_file, ctx.max_file_bytes) {
        Ok(l) => l,
        Err(err) => {
            ctx.read_err(PromptSourceKind::SkillCatalog, &path_str, err);
            return;
        }
    };
    let fm = parse_frontmatter(&loaded.content);
    let name = fm
        .fields
        .get("name")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or(folder);
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        ctx.diag(
            PromptSourceKind::SkillCatalog,
            &name,
            Some(&path_str),
            SkippedReason::InvalidName,
            "skill name is empty or contains invalid characters".to_owned(),
        );
        return;
    }
    if ctx.switches.disabled_skills.contains(&name) || ctx.switches.disabled_sources.contains(&name) {
        ctx.diag(
            PromptSourceKind::SkillCatalog,
            &name,
            Some(&path_str),
            SkippedReason::Disabled,
            "skill explicitly disabled".to_owned(),
        );
        return;
    }
    let description = fm.fields.get("description").map_or_default(|s| s.trim().to_owned());
    if description.is_empty() {
        ctx.diag(
            PromptSourceKind::SkillCatalog,
            &name,
            Some(&path_str),
            SkippedReason::MissingDescription,
            "skill SKILL.md missing required frontmatter description".to_owned(),
        );
        return;
    }
    if let Some(existing) = chosen.get(&name) {
        ctx.diag(
            PromptSourceKind::SkillCatalog,
            &name,
            Some(&path_str),
            SkippedReason::Collision,
            format!("shadowed by higher-precedence skill at {}", existing.path.display()),
        );
        return;
    }
    let disable_model_invocation = fm
        .fields
        .get("disable-model-invocation")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    chosen.insert(
        name.clone(),
        DiscoveredSkill {
            name,
            description,
            path: loaded.path,
            trust: root.trust,
            disable_model_invocation,
            body: fm.body,
            revision: loaded.revision,
            bytes: loaded.bytes,
        },
    );
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredTemplate {
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    pub path: PathBuf,
    pub trust: TrustLabel,
    pub body: String,
    pub revision: String,
    pub bytes: usize,
}

pub fn discover_templates(
    target: &MachineTarget,
    switches: &PromptSwitches,
    max_file_bytes: usize,
) -> (Vec<DiscoveredTemplate>, Vec<PromptDiagnostic>) {
    let roots = [
        ScanRoot {
            dir: target.working_dir.join(".pi").join("prompts"),
            trust: project_trust_for(target),
            enabled: switches.templates_project_enabled,
        },
        ScanRoot {
            dir: target.machine_home.join(".config").join("pi").join("prompts"),
            trust: home_trust_for(target),
            enabled: switches.templates_home_enabled,
        },
    ];
    let mut ctx = DiscoveryCtx::new(switches, max_file_bytes);
    let mut chosen: BTreeMap<String, DiscoveredTemplate> = BTreeMap::new();
    for root in roots {
        for path in sorted_dir_entries(&root.dir) {
            load_template_entry(&path, &root, &mut ctx, &mut chosen);
        }
    }
    (chosen.into_values().collect(), ctx.diagnostics)
}

fn load_template_entry(
    path: &Path,
    root: &ScanRoot,
    ctx: &mut DiscoveryCtx<'_>,
    chosen: &mut BTreeMap<String, DiscoveredTemplate>,
) {
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        return;
    }
    let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
        return;
    };
    let path_str = path.to_string_lossy().into_owned();
    if !root.enabled
        || ctx.switches.disabled_sources.contains(&path_str)
        || ctx.switches.disabled_sources.contains(&name)
    {
        ctx.diag(
            PromptSourceKind::PromptTemplate,
            &name,
            Some(&path_str),
            SkippedReason::Disabled,
            "prompt template disabled by prompt switches".to_owned(),
        );
        return;
    }
    if name.is_empty() || name.chars().any(char::is_whitespace) || name.contains('/') {
        ctx.diag(
            PromptSourceKind::PromptTemplate,
            &name,
            Some(&path_str),
            SkippedReason::InvalidName,
            "template name cannot contain whitespace or slashes".to_owned(),
        );
        return;
    }
    let loaded = match read_utf8_source(path, ctx.max_file_bytes) {
        Ok(l) => l,
        Err(err) => {
            ctx.read_err(PromptSourceKind::PromptTemplate, &path_str, err);
            return;
        }
    };
    let fm = parse_frontmatter(&loaded.content);
    let description = fm
        .fields
        .get("description")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            fm.body
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_owned()
        });
    let argument_hint = fm
        .fields
        .get("argument-hint")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(existing) = chosen.get(&name) {
        ctx.diag(
            PromptSourceKind::PromptTemplate,
            &name,
            Some(&path_str),
            SkippedReason::Collision,
            format!("shadowed by higher-precedence template at {}", existing.path.display()),
        );
        return;
    }
    chosen.insert(
        name.clone(),
        DiscoveredTemplate {
            name,
            description,
            argument_hint,
            path: loaded.path,
            trust: root.trust,
            body: fm.body,
            revision: loaded.revision,
            bytes: loaded.bytes,
        },
    );
}

pub fn push_diag(
    diagnostics: &mut Vec<PromptDiagnostic>,
    kind: PromptSourceKind,
    source_id: &str,
    path: Option<&str>,
    reason: SkippedReason,
    detail: String,
) {
    diagnostics.push(PromptDiagnostic {
        kind,
        source_id: source_id.to_owned(),
        path: path.map(str::to_owned),
        reason,
        detail,
    });
}

fn push_read_error_diag(
    kind: PromptSourceKind,
    path_str: &str,
    err: ReadSourceError,
    diagnostics: &mut Vec<PromptDiagnostic>,
) {
    let (reason, detail) = match err {
        ReadSourceError::Unreadable(msg) => (SkippedReason::Unreadable, msg),
        ReadSourceError::NonUtf8 => (
            SkippedReason::NonUtf8,
            "file is not valid UTF-8 and was refused".to_owned(),
        ),
        ReadSourceError::ExcessiveSize { bytes, max_bytes } => (
            SkippedReason::ExcessiveSize,
            format!("file size {bytes} exceeds limit {max_bytes}"),
        ),
    };
    push_diag(diagnostics, kind, path_str, Some(path_str), reason, detail);
}
